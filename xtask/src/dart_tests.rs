// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use crate::native_sdk_test_support::{
    build_native_test_artifacts, checked, stage_and_verify_standalone_sdk, BuiltNativeTestArtifacts,
};
use crate::process::{spawn_managed_piped, ManagedChild};
use crate::util::build_command;
#[cfg(any(not(windows), test))]
use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{ChildStdout, Command};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

const MIN_DART_MAJOR: u64 = 3;
const MIN_DART_MINOR: u64 = 14;

pub(crate) fn available() -> Result<bool, String> {
    let output = match build_command("dart", &["--version"]).output() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("Cannot run dart --version: {error}")),
        Ok(output) => output,
    };
    if !output.status.success() {
        // On Windows `cmd.exe /c dart` exits non-zero when `dart` is absent on PATH.
        if cfg!(windows) && locate_dart_executable().is_none() {
            return Ok(false);
        }
        return Err(format!(
            "dart --version failed ({}):\n{}{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ));
    }
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(parse_dart_version(&combined)
        .is_some_and(|(major, minor)| (major, minor) >= (MIN_DART_MAJOR, MIN_DART_MINOR)))
}

pub(crate) fn run() -> Result<(), String> {
    if !available()? {
        return Err("Dart binding tests require Dart 3.14+ on PATH".into());
    }
    run_suite()
}

pub(crate) fn run_suite() -> Result<(), String> {
    check_formatting()?;

    let BuiltNativeTestArtifacts { cli, library } = build_native_test_artifacts("Dart")?;
    let temporary = tempfile::Builder::new()
        .prefix("webui-dart-tests-")
        .tempdir()
        .map_err(|error| error.to_string())?;
    let root = if cfg!(windows) {
        temporary.path().to_path_buf()
    } else {
        temporary
            .path()
            .canonicalize()
            .map_err(|error| error.to_string())?
    };

    let protocol = root.join("protocol.bin");
    checked(
        Command::new(&cli)
            .args(["build", "dart/testdata/src", "--plugin", "webui", "--out"])
            .arg(&root),
        "compile Dart testdata fixture",
    )?;

    let workspace = std::env::current_dir().map_err(|error| error.to_string())?;
    check_package_tests(&workspace, &root, &cli, &library, &protocol)?;
    check_external_consumer(&workspace, &root, &cli, &library, &protocol)
}

fn check_formatting() -> Result<(), String> {
    checked(
        &mut build_command(
            "dart",
            &[
                "format",
                "--output=none",
                "--set-exit-if-changed",
                "dart",
                "xtask/src/dart_consumer.dart",
            ],
        ),
        "check Dart formatting",
    )
}

fn check_package_tests(
    workspace: &Path,
    root: &Path,
    cli: &Path,
    library: &Path,
    protocol: &Path,
) -> Result<(), String> {
    let dart_pkg = root.join("dart-pkg");
    copy_dart_package_tree(&workspace.join("dart"), &dart_pkg)?;

    let library_json = json_quoted_path(library)?;
    let pubspec_path = dart_pkg.join("pubspec.yaml");
    let mut pubspec = fs::read_to_string(&pubspec_path).map_err(|error| error.to_string())?;
    pubspec.push_str(&format!(
        "\nhooks:\n  user_defines:\n    microsoft_webui:\n      lib_path: {library_json}\n"
    ));
    fs::write(&pubspec_path, pubspec).map_err(|error| error.to_string())?;

    resolve_dart_packages(&dart_pkg)?;

    if let Some(libclang_path) = find_host_libclang() {
        let generated_out = root.join("webui_ffi.g.dart");
        let header_path = workspace.join("crates/webui-ffi/include/webui_ffi.h");
        let header_str = header_path
            .to_str()
            .ok_or("FFI header path must be valid UTF-8")?;
        let out_str = generated_out
            .to_str()
            .ok_or("Temporary ffigen output path must be valid UTF-8")?;
        let libclang_str = libclang_path
            .to_str()
            .ok_or("Resolved libclang path must be valid UTF-8")?;
        checked(
            build_command(
                "dart",
                &[
                    "run",
                    "tool/ffigen.dart",
                    "--header",
                    header_str,
                    "--output",
                    out_str,
                    "--libclang",
                    libclang_str,
                ],
            )
            .current_dir(&dart_pkg),
            "regenerate Dart FFI bindings for freshness check",
        )?;

        let committed_path = workspace.join("dart/lib/src/third_party/webui_ffi.g.dart");
        let committed = normalize_newlines(
            &fs::read_to_string(&committed_path).map_err(|error| error.to_string())?,
        );
        let regenerated = normalize_newlines(
            &fs::read_to_string(&generated_out).map_err(|error| error.to_string())?,
        );
        if committed != regenerated {
            return Err(
                "dart/lib/src/third_party/webui_ffi.g.dart is out of date with \
                 crates/webui-ffi/include/webui_ffi.h; run `dart run tool/ffigen.dart` in dart/"
                    .into(),
            );
        }
    }

    checked(
        build_command("dart", &["analyze", "--fatal-infos"]).current_dir(&dart_pkg),
        "run dart analyze --fatal-infos",
    )?;
    checked(
        build_command("dart", &["test"])
            .current_dir(&dart_pkg)
            .env("WEBUI_DART_TEST_PROTOCOL", protocol),
        "run dart test suite",
    )?;
    check_example_execution(&dart_pkg, cli)
}

struct ManagedServerGuard(ManagedChild);

impl Drop for ManagedServerGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn check_example_execution(dart_pkg: &Path, cli: &Path) -> Result<(), String> {
    checked(
        Command::new(cli)
            .args(["build", "example/src", "--plugin", "webui", "--out", "dist"])
            .current_dir(dart_pkg),
        "compile Dart example/src templates",
    )?;
    let (mut guard, port, stderr_handle) = spawn_example_server(dart_pkg)?;
    verify_example_routes(port)?;
    shutdown_example_server(&mut guard, stderr_handle)
}

fn spawn_example_server(
    dart_pkg: &Path,
) -> Result<(ManagedServerGuard, u16, JoinHandle<String>), String> {
    let mut command = build_command("dart", &["run", "example/main.dart"]);
    command
        .current_dir(dart_pkg)
        .env_remove("WEBUI_PROTOCOL")
        .env("PORT", "0");
    let (managed, stdout, stderr) = spawn_managed_piped(&mut command)
        .map_err(|error| format!("cannot spawn dart example/main.dart: {error}"))?;
    let guard = ManagedServerGuard(managed);

    let port_rx = spawn_listening_port_reader(stdout);
    let stderr_handle = std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = BufReader::new(stderr).read_to_string(&mut buf);
        buf
    });

    match port_rx.recv_timeout(Duration::from_secs(30)) {
        Ok(Ok(port)) => Ok((guard, port, stderr_handle)),
        Ok(Err(error)) => {
            drop(guard);
            let err_out = stderr_handle.join().unwrap_or_default();
            Err(format!("{error}\n{err_out}"))
        }
        Err(_) => {
            drop(guard);
            let err_out = stderr_handle.join().unwrap_or_default();
            Err(format!(
                "timed out waiting 30s for dart example/main.dart to start listening:\n{err_out}"
            ))
        }
    }
}

fn spawn_listening_port_reader(stdout: ChildStdout) -> mpsc::Receiver<Result<u16, String>> {
    const MAX_CAPTURED_STDOUT_BYTES: usize = 8 * 1024;
    let (port_tx, port_rx) = mpsc::channel::<Result<u16, String>>();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let mut captured = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => {
                    let detail = if captured.trim().is_empty() {
                        String::new()
                    } else {
                        format!(":\n{}", captured.trim_end())
                    };
                    let _ = port_tx.send(Err(format!(
                        "dart example/main.dart exited before printing listening URL{detail}"
                    )));
                    break;
                }
                Ok(_) => {
                    if let Some(rest) = line.trim().strip_prefix("Listening on http://127.0.0.1:") {
                        let parsed = rest.parse::<u16>().map_err(|error| {
                            format!("invalid example server port `{rest}`: {error}")
                        });
                        let _ = port_tx.send(parsed);
                        // Drain remaining stdout without allocating so the child never blocks.
                        let _ = std::io::copy(&mut reader, &mut std::io::sink());
                        break;
                    }
                    for ch in line.chars() {
                        if captured.len() + ch.len_utf8() > MAX_CAPTURED_STDOUT_BYTES {
                            break;
                        }
                        captured.push(ch);
                    }
                }
                Err(error) => {
                    let _ = port_tx.send(Err(format!(
                        "failed reading dart example/main.dart stdout: {error}"
                    )));
                    break;
                }
            }
        }
    });
    port_rx
}

fn verify_example_routes(port: u16) -> Result<(), String> {
    for (path, expected_fragments) in [
        (
            "/",
            &[
                "HTTP/1.1 200",
                "<title>Hello from Dart</title>",
                "Rendered natively through Rust FFI",
                "home-route",
                "WebUI Card",
            ][..],
        ),
        ("/about", &["HTTP/1.1 200", "about-route"][..]),
        (
            "/stream",
            &[
                "HTTP/1.1 200",
                "Live Feed",
                "Resolved feed",
                "Resolved user-card",
                "Resolved rank-slot",
                "stream-tail",
            ][..],
        ),
    ] {
        let response = http_get_loopback(port, path)?;
        for expected in expected_fragments {
            if !response.contains(expected) {
                return Err(format!(
                    "dart example/main.dart response for {path} missing `{expected}`:\n{response}"
                ));
            }
        }
    }
    Ok(())
}

fn shutdown_example_server(
    guard: &mut ManagedServerGuard,
    stderr_handle: JoinHandle<String>,
) -> Result<(), String> {
    #[cfg(unix)]
    {
        guard.0.send_sigint();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut exit_status = None;
        while Instant::now() < deadline {
            if let Some(status) = guard
                .0
                .try_wait()
                .map_err(|error| format!("failed polling dart example/main.dart exit: {error}"))?
            {
                exit_status = Some(status);
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }

        let Some(status) = exit_status else {
            let _ = guard.0.kill();
            let _ = guard.0.wait();
            let err_out = stderr_handle.join().unwrap_or_default();
            return Err(format!(
                "dart example/main.dart did not exit within 10s after SIGINT:\n{err_out}"
            ));
        };
        let err_out = stderr_handle.join().unwrap_or_default();
        if !status.success() {
            return Err(format!(
                "dart example/main.dart exited with {status} after SIGINT:\n{err_out}"
            ));
        }
    }

    #[cfg(windows)]
    {
        let _ = guard.0.kill();
        let _ = guard.0.wait();
        let _ = stderr_handle.join();
    }

    Ok(())
}

fn http_get_loopback(port: u16, path: &str) -> Result<String, String> {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).map_err(|error| {
        format!("cannot connect to dart example server on 127.0.0.1:{port}: {error}")
    })?;
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .map_err(|error| error.to_string())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(15)))
        .map_err(|error| error.to_string())?;
    let request =
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(request.as_bytes())
        .map_err(|error| format!("failed sending GET {path}: {error}"))?;
    let mut bytes = Vec::new();
    stream
        .read_to_end(&mut bytes)
        .map_err(|error| format!("failed reading GET {path} response: {error}"))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn check_external_consumer(
    workspace: &Path,
    root: &Path,
    cli: &Path,
    library: &Path,
    protocol: &Path,
) -> Result<(), String> {
    let library_dir = library.parent().ok_or("FFI artifact has no directory")?;
    let consumer_dir = root.join("consumer with spaces");
    let sdk_dir = consumer_dir.join(".webui/sdk");
    stage_and_verify_standalone_sdk(workspace, &root.join("release"), &sdk_dir, cli, library_dir)?;

    // Stage an unmodified copy of `dart/` with zero `hooks.user_defines` so Tier 3
    // `<workspace_root>/.webui/sdk` discovery executes under the real hooks_runner.
    let dart_clean = root.join("dart-clean");
    copy_dart_package_tree(&workspace.join("dart"), &dart_clean)?;

    let bin_dir = consumer_dir.join("bin");
    fs::create_dir_all(&bin_dir).map_err(|error| error.to_string())?;

    let dart_clean_json = json_quoted_path(&dart_clean)?;
    let consumer_pubspec = format!(
        "name: dart_consumer_smoke\n\
         publish_to: none\n\n\
         environment:\n  \
           sdk: ^3.14.0\n\n\
         dependencies:\n  \
           microsoft_webui:\n    \
             path: {dart_clean_json}\n"
    );
    fs::write(consumer_dir.join("pubspec.yaml"), consumer_pubspec)
        .map_err(|error| error.to_string())?;
    fs::copy(
        workspace.join("xtask/src/dart_consumer.dart"),
        bin_dir.join("dart_consumer.dart"),
    )
    .map_err(|error| error.to_string())?;

    let (isolated_dart, minimal_build_path) = stage_isolated_dart_shim(&root.join("bin"))?;

    checked(
        isolated_dart_command(&isolated_dart, &["pub", "get", "--offline"])
            .current_dir(&consumer_dir)
            .env("PATH", &minimal_build_path),
        "resolve external Dart consumer dependencies offline",
    )?;

    let consumer_out = root.join("consumer-out");
    let consumer_out_str = consumer_out
        .to_str()
        .ok_or("Consumer output path must be valid UTF-8")?;
    checked(
        isolated_dart_command(
            &isolated_dart,
            &[
                "build",
                "cli",
                "-t",
                "bin/dart_consumer.dart",
                "-o",
                consumer_out_str,
            ],
        )
        .current_dir(&consumer_dir)
        .env("PATH", &minimal_build_path),
        "compile external Dart CLI consumer via Tier 3 .webui/sdk",
    )?;

    let binary_name = if cfg!(windows) {
        "dart_consumer.exe"
    } else {
        "dart_consumer"
    };
    let compiled_binary = consumer_out.join("bundle/bin").join(binary_name);
    let runtime_path = minimal_system_path();
    let output = Command::new(&compiled_binary)
        .arg("--protocol")
        .arg(protocol)
        .current_dir(&consumer_dir)
        .env("PATH", runtime_path)
        .output()
        .map_err(|error| format!("cannot run compiled Dart consumer: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "compiled external Dart consumer failed ({}):\n{}{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !stdout.contains("external Dart consumer:") {
        return Err(format!(
            "unexpected output from compiled Dart consumer:\n{stdout}"
        ));
    }

    check_publish_dry_run(&dart_clean)
}

fn check_publish_dry_run(dart_clean: &Path) -> Result<(), String> {
    // Note: `dart pub publish --dry-run` queries `pub.dev` online to validate
    // package metadata and existing published versions. Stamp an unpublished
    // synthetic version on the staged `dart-clean` copy (real `dart/pubspec.yaml`
    // and `dart/CHANGELOG.md` are gated by `cargo xtask version --check`) so
    // `--dry-run` never trips `pub.dev`'s "version was already published" check
    // once `microsoft_webui` is live on `pub.dev` (`dart-lang/pub#3619`).
    const DRY_RUN_VERSION: &str = "99999.0.0";
    let pubspec_path = dart_clean.join("pubspec.yaml");
    let pubspec = fs::read_to_string(&pubspec_path).map_err(|error| error.to_string())?;
    let mut updated_pubspec = String::with_capacity(pubspec.len() + 16);
    let mut replaced_version = false;
    for line in pubspec.lines() {
        if !replaced_version && line.starts_with("version:") {
            updated_pubspec.push_str(&format!("version: {DRY_RUN_VERSION}\n"));
            replaced_version = true;
        } else {
            updated_pubspec.push_str(line);
            updated_pubspec.push('\n');
        }
    }
    if !replaced_version {
        return Err("missing top-level `version:` in dart/pubspec.yaml".into());
    }
    fs::write(&pubspec_path, updated_pubspec).map_err(|error| error.to_string())?;

    let changelog_path = dart_clean.join("CHANGELOG.md");
    let changelog = fs::read_to_string(&changelog_path).map_err(|error| error.to_string())?;
    let updated_changelog = changelog.replacen(
        "# Changelog",
        &format!("# Changelog\n\n## {DRY_RUN_VERSION}\n\n- Dry-run packaging check."),
        1,
    );
    if updated_changelog == changelog {
        return Err("missing `# Changelog` heading in dart/CHANGELOG.md".into());
    }
    fs::write(&changelog_path, updated_changelog).map_err(|error| error.to_string())?;

    // Materialize `pubspec.lock`, `build/`, `dist/`, and `doc/` artifacts on disk
    // so `dart/.pubignore` exclusions are actively verified during `--dry-run`.
    resolve_dart_packages(dart_clean)?;
    let ignored_build = dart_clean.join("build");
    let ignored_dist = dart_clean.join("dist");
    let ignored_doc = dart_clean.join("doc/api");
    fs::create_dir_all(&ignored_build).map_err(|error| error.to_string())?;
    fs::create_dir_all(&ignored_dist).map_err(|error| error.to_string())?;
    fs::create_dir_all(&ignored_doc).map_err(|error| error.to_string())?;
    fs::write(ignored_build.join("ignored_build_artifact.txt"), b"ignored")
        .map_err(|error| error.to_string())?;
    fs::write(ignored_dist.join("ignored_protocol.bin"), b"ignored")
        .map_err(|error| error.to_string())?;
    fs::write(ignored_doc.join("ignored_doc.html"), b"ignored")
        .map_err(|error| error.to_string())?;

    let output = build_command("dart", &["pub", "publish", "--dry-run"])
        .current_dir(dart_clean)
        .output()
        .map_err(|error| format!("cannot run dart pub publish --dry-run: {error}"))?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if !output.status.success() {
        return Err(format!(
            "dart pub publish --dry-run failed ({}):\n{combined}",
            output.status
        ));
    }

    // Note: `dart pub publish --dry-run` elides directory listings in stdout
    // once a single directory exceeds 10 entries (`ascii_tree` default limit).
    for required_entry in [
        "CHANGELOG.md",
        "LICENSE",
        "README.md",
        "main.dart",
        "index.html",
        "home-page.html",
        "about-page.html",
        "stream-page.html",
        "greeting-card.html",
        "build.dart",
        "webui_ffi.g.dart",
        "pubspec.yaml",
    ] {
        if !combined.contains(required_entry) {
            return Err(format!(
                "dart pub publish --dry-run archive is missing `{required_entry}`:\n{combined}"
            ));
        }
    }
    for forbidden_entry in [
        "pubspec.lock",
        "ignored_build_artifact.txt",
        "ignored_protocol.bin",
        "ignored_doc.html",
        "renderer_test.dart",
        "render_bench.dart",
        "ffigen.dart",
        "testdata",
    ] {
        if combined.contains(forbidden_entry) {
            return Err(format!(
                "dart pub publish --dry-run archive unexpectedly included `{forbidden_entry}`:\n{combined}"
            ));
        }
    }
    Ok(())
}

fn resolve_dart_packages(pkg_dir: &Path) -> Result<(), String> {
    let offline = build_command("dart", &["pub", "get", "--offline"])
        .current_dir(pkg_dir)
        .output()
        .map_err(|error| format!("cannot run dart pub get --offline: {error}"))?;
    if offline.status.success() {
        return Ok(());
    }
    checked(
        build_command("dart", &["pub", "get"]).current_dir(pkg_dir),
        "resolve Dart package dependencies",
    )
}

fn copy_dart_package_tree(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|error| error.to_string())?;
    for entry in fs::read_dir(src).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        if matches!(
            name.as_ref(),
            ".dart_tool"
                | "build"
                | "dist"
                | "doc"
                | ".webui"
                | "pubspec.lock"
                | "pubspec_overrides.yaml"
        ) {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(&file_name);
        let file_type = entry.file_type().map_err(|error| error.to_string())?;
        if file_type.is_dir() {
            copy_dart_package_tree(&src_path, &dst_path)?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dst_path).map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

fn json_quoted_path(path: &Path) -> Result<String, String> {
    let raw = path
        .to_str()
        .ok_or_else(|| format!("Path must be valid UTF-8: {}", path.display()))?;
    serde_json::to_string(raw).map_err(|error| error.to_string())
}

fn normalize_newlines(input: &str) -> String {
    input.replace("\r\n", "\n")
}

fn parse_dart_version(text: &str) -> Option<(u64, u64)> {
    let marker = "Dart SDK version:";
    let after = text.split_once(marker)?.1.trim_start();
    let version_token = after.split_whitespace().next()?;
    let core = version_token.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    Some((major, minor))
}

fn locate_dart_executable() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        which::which("dart").ok()
    }
    #[cfg(not(windows))]
    {
        let path_var = std::env::var_os("PATH")?;
        locate_executable_in_path("dart", &path_var)
    }
}

#[cfg(any(not(windows), test))]
fn locate_executable_in_path(executable: &str, path_var: &OsStr) -> Option<PathBuf> {
    for dir in std::env::split_paths(path_var) {
        let candidate = dir.join(executable);
        if candidate.is_file() {
            return std::path::absolute(&candidate).ok();
        }
    }
    None
}

fn stage_isolated_dart_shim(bin_dir: &Path) -> Result<(PathBuf, OsString), String> {
    fs::create_dir_all(bin_dir).map_err(|error| error.to_string())?;
    let resolved_dart =
        locate_dart_executable().ok_or("Could not locate `dart` executable on PATH")?;

    #[cfg(windows)]
    let shim_path = {
        let shim = bin_dir.join("dart.cmd");
        let dart_str = resolved_dart
            .to_str()
            .ok_or("Resolved Dart path must be valid UTF-8")?;
        fs::write(&shim, format!("@echo off\r\n\"{dart_str}\" %*\r\n"))
            .map_err(|error| error.to_string())?;
        shim
    };

    #[cfg(not(windows))]
    let shim_path = {
        let shim = bin_dir.join("dart");
        std::os::unix::fs::symlink(&resolved_dart, &shim).map_err(|error| error.to_string())?;
        shim
    };

    let mut path_entries = vec![bin_dir.to_path_buf()];
    path_entries.extend(std::env::split_paths(&minimal_system_path()));
    let joined_path = std::env::join_paths(path_entries).map_err(|error| error.to_string())?;
    Ok((shim_path, joined_path))
}

fn isolated_dart_command(shim_path: &Path, args: &[&str]) -> Command {
    #[cfg(windows)]
    {
        let mut command = Command::new("cmd.exe");
        command.arg("/c").arg(shim_path).args(args);
        command
    }
    #[cfg(not(windows))]
    {
        let mut command = Command::new(shim_path);
        command.args(args);
        command
    }
}

fn minimal_system_path() -> OsString {
    #[cfg(windows)]
    {
        let system_root =
            std::env::var_os("SystemRoot").unwrap_or_else(|| OsString::from(r"C:\Windows"));
        let root_path = PathBuf::from(&system_root);
        std::env::join_paths([root_path.join("System32"), root_path])
            .unwrap_or_else(|_| OsString::from(r"C:\Windows\System32;C:\Windows"))
    }
    #[cfg(not(windows))]
    {
        OsString::from("/usr/bin:/bin")
    }
}

fn find_host_libclang() -> Option<PathBuf> {
    let dylib_name = if cfg!(windows) {
        "libclang.dll"
    } else if cfg!(target_os = "macos") {
        "libclang.dylib"
    } else {
        "libclang.so"
    };

    for var in ["LIBCLANG_PATH", "LLVM_PATH"] {
        if let Some(raw) = std::env::var_os(var) {
            let p = PathBuf::from(raw);
            for candidate in [
                p.clone(),
                p.join(dylib_name),
                p.join("lib").join(dylib_name),
                p.join("bin").join(dylib_name),
            ] {
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    if cfg!(target_os = "linux") {
        for candidate in [
            "/usr/lib/libclang.so",
            "/usr/lib/llvm/lib/libclang.so",
            "/usr/lib64/libclang.so",
            "/usr/lib/x86_64-linux-gnu/libclang.so",
            "/usr/lib/aarch64-linux-gnu/libclang.so",
        ] {
            if Path::new(candidate).is_file() {
                return Some(PathBuf::from(candidate));
            }
        }
        if let Ok(out) = Command::new("ldconfig").arg("-p").output() {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                for line in text.lines() {
                    if let Some(path) = ldconfig_line_c_api_libclang_path(line) {
                        if Path::new(path).is_file() {
                            return Some(PathBuf::from(path));
                        }
                    }
                }
            }
        }
    } else if cfg!(target_os = "macos") {
        for candidate in [
            "/Library/Developer/CommandLineTools/usr/lib/libclang.dylib",
            "/opt/homebrew/opt/llvm/lib/libclang.dylib",
            "/usr/local/opt/llvm/lib/libclang.dylib",
        ] {
            if Path::new(candidate).is_file() {
                return Some(PathBuf::from(candidate));
            }
        }
        if let Ok(out) = Command::new("xcode-select").arg("-print-path").output() {
            if out.status.success() {
                let xcode = String::from_utf8_lossy(&out.stdout);
                let candidate = Path::new(xcode.trim())
                    .join("Toolchains/XcodeDefault.xctoolchain/usr/lib/libclang.dylib");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    } else if cfg!(windows) {
        for candidate in [
            r"C:\Program Files\LLVM\bin\libclang.dll",
            r"C:\Program Files\Microsoft Visual Studio\2022\Enterprise\VC\Tools\Llvm\x64\bin\libclang.dll",
            r"C:\Program Files\Microsoft Visual Studio\2022\Enterprise\VC\Tools\Llvm\ARM64\bin\libclang.dll",
        ] {
            if Path::new(candidate).is_file() {
                return Some(PathBuf::from(candidate));
            }
        }
    }

    if let Ok(out) = Command::new("clang")
        .arg(format!("-print-file-name={dylib_name}"))
        .output()
    {
        if out.status.success() {
            let printed = String::from_utf8_lossy(&out.stdout);
            let candidate = Path::new(printed.trim());
            if candidate.is_file() {
                return Some(candidate.to_path_buf());
            }
        }
    }

    None
}

/// Extract the resolved library path from an `ldconfig -p` line only when the
/// entry's soname is the `libclang` C API (`libclang.so*` or `libclang-<ver>.so*`),
/// excluding C++ or compiler-rt libraries such as `libclang-cpp.so*` and `libclang_rt*`.
fn ldconfig_line_c_api_libclang_path(line: &str) -> Option<&str> {
    let (lhs, rhs) = line.split_once(" => ")?;
    let soname = lhs
        .trim_start()
        .split(|ch: char| ch.is_whitespace() || ch == '(')
        .next()?;
    is_c_api_libclang_soname(soname).then(|| rhs.trim())
}

fn is_c_api_libclang_soname(soname: &str) -> bool {
    if soname == "libclang.so" || soname.starts_with("libclang.so.") {
        return true;
    }
    let Some(rest) = soname.strip_prefix("libclang-") else {
        return false;
    };
    let Some((version_part, so_tail)) = rest.split_once(".so") else {
        return false;
    };
    !version_part.is_empty()
        && version_part
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.')
        && version_part.bytes().any(|byte| byte.is_ascii_digit())
        && (so_tail.is_empty() || so_tail.starts_with('.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dart_sdk_version_output() {
        assert_eq!(
            parse_dart_version(
                "Dart SDK version: 3.14.0 (stable) (Tue Nov 10 10:00:00 2026) on \"linux_x64\""
            ),
            Some((3, 14))
        );
        assert_eq!(
            parse_dart_version("Dart SDK version: 3.15.0-12.0.dev (dev)"),
            Some((3, 15))
        );
        assert_eq!(
            parse_dart_version("Dart SDK version: 3.13.4 (stable)"),
            Some((3, 13))
        );
        assert_eq!(parse_dart_version("unrelated output"), None);
    }

    #[test]
    fn missing_dart_skips_gate_checks_but_not_explicit_checks() -> Result<(), String> {
        const CHILD: &str = "WEBUI_TEST_MISSING_DART";
        if std::env::var_os(CHILD).is_none() {
            let empty = tempfile::tempdir().map_err(|error| error.to_string())?;
            let output = Command::new(std::env::current_exe().map_err(|error| error.to_string())?)
                .args([
                    "--exact",
                    "dart_tests::tests::missing_dart_skips_gate_checks_but_not_explicit_checks",
                    "--nocapture",
                ])
                .current_dir(empty.path())
                .env(CHILD, "1")
                .env("PATH", empty.path())
                .output()
                .map_err(|error| error.to_string())?;
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return Ok(());
        }
        assert!(!available()?);
        assert!(
            run().is_err(),
            "explicit Dart checks must still require Dart 3.14+"
        );
        Ok(())
    }

    #[test]
    fn ldconfig_probe_accepts_only_libclang_c_api_sonames() {
        assert_eq!(
            ldconfig_line_c_api_libclang_path(
                "\tlibclang.so.1 (libc6,x86-64) => /usr/lib/llvm-18/lib/libclang.so.1"
            ),
            Some("/usr/lib/llvm-18/lib/libclang.so.1")
        );
        assert_eq!(
            ldconfig_line_c_api_libclang_path(
                "\tlibclang.so (libc6,x86-64) => /usr/lib/x86_64-linux-gnu/libclang.so"
            ),
            Some("/usr/lib/x86_64-linux-gnu/libclang.so")
        );
        assert_eq!(
            ldconfig_line_c_api_libclang_path(
                "\tlibclang-18.so.18 (libc6,x86-64) => /usr/lib/x86_64-linux-gnu/libclang-18.so.18"
            ),
            Some("/usr/lib/x86_64-linux-gnu/libclang-18.so.18")
        );
        assert_eq!(
            ldconfig_line_c_api_libclang_path(
                "\tlibclang-18.1.so.1 (libc6,x86-64) => /usr/lib/llvm-18/lib/libclang-18.1.so.1"
            ),
            Some("/usr/lib/llvm-18/lib/libclang-18.1.so.1")
        );

        // Must reject C++ frontend and compiler-rt libraries.
        assert_eq!(
            ldconfig_line_c_api_libclang_path(
                "\tlibclang-cpp.so.18.1 (libc6,x86-64) => /usr/lib/llvm-18/lib/libclang-cpp.so.18.1"
            ),
            None
        );
        assert_eq!(
            ldconfig_line_c_api_libclang_path(
                "\tlibclang-18-cpp.so (libc6,x86-64) => /usr/lib/llvm-18/lib/libclang-18-cpp.so"
            ),
            None
        );
        assert_eq!(
            ldconfig_line_c_api_libclang_path(
                "\tlibclang_rt.asan-x86_64.so (libc6,x86-64) => /usr/lib/clang/18/lib/linux/libclang_rt.asan-x86_64.so"
            ),
            None
        );
        assert_eq!(
            ldconfig_line_c_api_libclang_path(
                "\tlibclangFormat.so.18 (libc6,x86-64) => /usr/lib/libclangFormat.so.18"
            ),
            None
        );
    }

    #[test]
    fn relative_path_entry_resolves_to_absolute_executable_path() -> Result<(), String> {
        const CHILD: &str = "WEBUI_TEST_RELATIVE_DART_PATH";
        if std::env::var_os(CHILD).is_none() {
            let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
            let rel_bin = temp.path().join("rel-tools").join("bin");
            fs::create_dir_all(&rel_bin).map_err(|error| error.to_string())?;
            let fake_dart = rel_bin.join(if cfg!(windows) { "dart.exe" } else { "dart" });
            fs::write(&fake_dart, b"#!/bin/sh\nexit 0\n").map_err(|error| error.to_string())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&fake_dart, fs::Permissions::from_mode(0o755))
                    .map_err(|error| error.to_string())?;
            }

            let output = Command::new(std::env::current_exe().map_err(|error| error.to_string())?)
                .args([
                    "--exact",
                    "dart_tests::tests::relative_path_entry_resolves_to_absolute_executable_path",
                    "--nocapture",
                ])
                .current_dir(temp.path())
                .env(CHILD, "1")
                .env("PATH", "rel-tools/bin")
                .output()
                .map_err(|error| error.to_string())?;
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return Ok(());
        }

        let exe_name = if cfg!(windows) { "dart.exe" } else { "dart" };
        let resolved = locate_executable_in_path(exe_name, OsStr::new("rel-tools/bin"))
            .ok_or("expected relative PATH entry to resolve fake dart executable")?;
        assert!(
            resolved.is_absolute(),
            "resolved executable path must be absolute, got {}",
            resolved.display()
        );
        assert!(resolved.is_file());

        let shim_temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let (shim_path, _) = stage_isolated_dart_shim(&shim_temp.path().join("bin"))?;
        assert!(
            shim_path.is_file(),
            "isolated shim must resolve to an existing file (not a broken relative symlink): {}",
            shim_path.display()
        );
        #[cfg(unix)]
        {
            let link_target = fs::read_link(&shim_path).map_err(|error| error.to_string())?;
            assert!(
                link_target.is_absolute(),
                "Unix shim symlink target must be absolute, got {}",
                link_target.display()
            );
        }
        Ok(())
    }
}
