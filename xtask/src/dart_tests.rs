// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use crate::native_sdk_test_support::{
    build_native_test_artifacts, checked, stage_and_verify_standalone_sdk, BuiltNativeTestArtifacts,
};
use crate::util::build_command;
use std::collections::HashSet;
#[cfg(any(not(windows), test))]
use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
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
    check_example_execution(&dart_pkg, &root.join("example-out"), cli)
}

struct ExampleServerGuard {
    child: Child,
    reaped: bool,
}

impl ExampleServerGuard {
    fn new(child: Child) -> Self {
        Self {
            child,
            reaped: false,
        }
    }

    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        let status = self.child.try_wait()?;
        if status.is_some() {
            self.reaped = true;
        }
        Ok(status)
    }

    #[cfg(unix)]
    #[allow(unsafe_code)]
    fn send_sigint(&self) {
        if self.reaped {
            return;
        }
        let Ok(pid) = libc::pid_t::try_from(self.child.id()) else {
            return;
        };
        if pid <= 1 {
            return;
        }
        // SAFETY: `self.child` is a direct single-process compiled binary that
        // has not yet been reaped (`!self.reaped`), so `pid` cannot have been
        // recycled by the kernel.
        unsafe {
            libc::kill(pid, libc::SIGINT);
        }
    }

    fn kill_and_wait(&mut self) {
        if self.reaped {
            return;
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.reaped = true;
    }
}

impl Drop for ExampleServerGuard {
    fn drop(&mut self) {
        self.kill_and_wait();
    }
}

fn check_example_execution(dart_pkg: &Path, example_out: &Path, cli: &Path) -> Result<(), String> {
    checked(
        Command::new(cli)
            .args(["build", "example/src", "--plugin", "webui", "--out", "dist"])
            .current_dir(dart_pkg),
        "compile Dart example/src templates",
    )?;
    let example_out_str = example_out
        .to_str()
        .ok_or("Example CLI output path must be valid UTF-8")?;
    checked(
        build_command(
            "dart",
            &[
                "build",
                "cli",
                "-t",
                "example/main.dart",
                "-o",
                example_out_str,
            ],
        )
        .current_dir(dart_pkg),
        "compile Dart example/main.dart CLI binary",
    )?;
    let binary_name = if cfg!(windows) { "main.exe" } else { "main" };
    let compiled_example = example_out.join("bundle/bin").join(binary_name);

    let (mut guard, port, stderr_handle) = spawn_example_server(dart_pkg, &compiled_example)?;
    if let Err(error) = verify_example_routes(port) {
        drop(guard);
        let err_out = stderr_handle.join().unwrap_or_default();
        return if err_out.trim().is_empty() {
            Err(error)
        } else {
            Err(format!("{error}\nexample server stderr:\n{err_out}"))
        };
    }
    shutdown_example_server(&mut guard, stderr_handle)
}

fn spawn_example_server(
    dart_pkg: &Path,
    compiled_example: &Path,
) -> Result<(ExampleServerGuard, u16, JoinHandle<String>), String> {
    let mut child = Command::new(compiled_example)
        .current_dir(dart_pkg)
        .env_remove("WEBUI_PROTOCOL")
        .env("PORT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot spawn compiled dart example/main.dart: {error}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or("missing piped stdout on compiled dart example")?;
    let stderr = child
        .stderr
        .take()
        .ok_or("missing piped stderr on compiled dart example")?;
    let guard = ExampleServerGuard::new(child);

    let port_rx = spawn_listening_port_reader(stdout);
    let stderr_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = BufReader::new(stderr).read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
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
    for (method, path, expected_fragments) in [
        (
            "GET",
            "/",
            &[
                "HTTP/1.1 200",
                "<title>Hello from Dart</title>",
                "Rendered natively through Rust FFI",
                "home-route",
                "WebUI Card",
            ][..],
        ),
        ("GET", "/about", &["HTTP/1.1 200", "about-route"][..]),
        ("HEAD", "/stream", &["HTTP/1.1 200", "text/html"][..]),
        ("GET", "/missing", &["HTTP/1.1 404", "Not Found"][..]),
        (
            "POST",
            "/",
            &["HTTP/1.1 405", "allow: GET, HEAD", "Method Not Allowed"][..],
        ),
    ] {
        let raw = http_request_loopback(port, method, path)?;
        let response = String::from_utf8_lossy(&raw);
        for expected in expected_fragments {
            if !response.contains(expected) {
                return Err(format!(
                    "dart example/main.dart response for {method} {path} missing `{expected}`:\n{response}"
                ));
            }
        }
    }

    verify_example_stream_route(port)
}

fn verify_example_stream_route(port: u16) -> Result<(), String> {
    let mut stream = connect_example_loopback(port)?;
    let request =
        format!("GET /stream HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(request.as_bytes())
        .map_err(|error| format!("failed sending GET /stream: {error}"))?;

    let mut reader = BufReader::new(stream);
    let raw_headers = read_http_headers(&mut reader)?;
    if !raw_headers.starts_with("HTTP/1.1 200") {
        return Err(format!(
            "expected HTTP/1.1 200 for /stream, got:\n{raw_headers}"
        ));
    }
    if !raw_headers
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        return Err(format!(
            "expected chunked transfer-encoding on /stream, got headers:\n{raw_headers}"
        ));
    }

    // Read chunk 0 off the live socket while async `<boundary>` callbacks are pending.
    let first_chunk_bytes =
        read_next_http_chunk(&mut reader)?.ok_or("GET /stream returned 0 HTTP chunks")?;
    let first_chunk = String::from_utf8_lossy(&first_chunk_bytes);
    for shell_expected in [
        "<title>Streaming</title>",
        "Streamed progressively through Rust FFI",
        "Live Feed",
    ] {
        if !first_chunk.contains(shell_expected) {
            return Err(format!(
                "initial flushed chunk for /stream missing `{shell_expected}`:\n{first_chunk}"
            ));
        }
    }
    for deferred_fragment in [
        "Resolved feed",
        "Resolved user-card",
        "Resolved rank-slot",
        "stream-tail",
    ] {
        if first_chunk.contains(deferred_fragment) {
            return Err(format!(
                "initial chunk for /stream unexpectedly buffered `{deferred_fragment}` before boundary flush:\n{first_chunk}"
            ));
        }
    }

    let mut all_chunks = vec![first_chunk_bytes];
    while let Some(chunk) = read_next_http_chunk(&mut reader)? {
        all_chunks.push(chunk);
    }
    if all_chunks.len() < 2 {
        return Err(format!(
            "expected progressive multi-chunk response on /stream, got {} chunk(s)",
            all_chunks.len()
        ));
    }
    let assembled_bytes = all_chunks.concat();
    let assembled = String::from_utf8(assembled_bytes)
        .map_err(|error| format!("invalid UTF-8 in assembled /stream response: {error}"))?;
    for expected in [
        "Resolved feed",
        "Resolved user-card",
        "Resolved rank-slot",
        "stream-tail",
    ] {
        if !assembled.contains(expected) {
            return Err(format!(
                "assembled /stream body missing `{expected}`:\n{assembled}"
            ));
        }
    }
    Ok(())
}

fn read_http_headers<R: BufRead>(reader: &mut R) -> Result<String, String> {
    let mut headers = Vec::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = reader
            .read_until(b'\n', &mut line)
            .map_err(|error| format!("failed reading HTTP headers: {error}"))?;
        if read == 0 {
            return Err("unexpected EOF before end of HTTP headers".into());
        }
        if line == b"\r\n" {
            break;
        }
        headers.extend_from_slice(&line);
    }
    Ok(String::from_utf8_lossy(&headers).into_owned())
}

fn read_next_http_chunk<R: BufRead>(reader: &mut R) -> Result<Option<Vec<u8>>, String> {
    let mut size_buf = Vec::new();
    let read = reader
        .read_until(b'\n', &mut size_buf)
        .map_err(|error| format!("failed reading HTTP chunk size line: {error}"))?;
    if read == 0 {
        return Err("truncated HTTP chunk stream before 0-length terminator".into());
    }
    let Some(size_line_bytes) = size_buf.strip_suffix(b"\r\n") else {
        return Err("HTTP chunk size line missing CRLF terminator".into());
    };
    let size_line = std::str::from_utf8(size_line_bytes)
        .map_err(|error| format!("non-ASCII HTTP chunk size line: {error}"))?;
    let size_hex = size_line.split(';').next().unwrap_or("").trim();
    if size_hex.is_empty() || !size_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("invalid HTTP chunk size `{size_hex}`"));
    }
    let size = usize::from_str_radix(size_hex, 16)
        .map_err(|error| format!("invalid HTTP chunk size `{size_hex}`: {error}"))?;
    if size == 0 {
        loop {
            let mut trailer = Vec::new();
            let n = reader
                .read_until(b'\n', &mut trailer)
                .map_err(|error| format!("failed reading HTTP chunk trailer: {error}"))?;
            if n == 0 {
                return Err("missing final CRLF after 0-length HTTP chunk".into());
            }
            if trailer == b"\r\n" {
                return Ok(None);
            }
            if !trailer.ends_with(b"\r\n") {
                return Err("malformed HTTP chunk trailer missing CRLF".into());
            }
        }
    }

    let mut payload = vec![0u8; size];
    reader
        .read_exact(&mut payload)
        .map_err(|error| format!("truncated {size}-byte HTTP chunk payload: {error}"))?;
    let mut crlf = [0u8; 2];
    reader
        .read_exact(&mut crlf)
        .map_err(|error| format!("missing CRLF terminator after HTTP chunk payload: {error}"))?;
    if &crlf != b"\r\n" {
        return Err("missing CRLF terminator after HTTP chunk payload".into());
    }
    Ok(Some(payload))
}

#[cfg(test)]
fn parse_http_chunked_frames(mut body: &[u8]) -> Result<Vec<Vec<u8>>, String> {
    let mut chunks = Vec::new();
    while let Some(chunk) = read_next_http_chunk(&mut body)? {
        chunks.push(chunk);
    }
    Ok(chunks)
}

fn shutdown_example_server(
    guard: &mut ExampleServerGuard,
    stderr_handle: JoinHandle<String>,
) -> Result<(), String> {
    #[cfg(unix)]
    {
        guard.send_sigint();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut exit_status = None;
        while Instant::now() < deadline {
            if let Some(status) = guard
                .try_wait()
                .map_err(|error| format!("failed polling dart example/main.dart exit: {error}"))?
            {
                exit_status = Some(status);
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }

        let Some(status) = exit_status else {
            guard.kill_and_wait();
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
        if let Some(status) = guard
            .try_wait()
            .map_err(|error| format!("failed polling dart example/main.dart exit: {error}"))?
        {
            let err_out = stderr_handle.join().unwrap_or_default();
            return Err(format!(
                "dart example/main.dart exited unexpectedly ({status}) before shutdown:\n{err_out}"
            ));
        }
        guard.kill_and_wait();
        let _ = stderr_handle.join();
    }

    Ok(())
}

fn connect_example_loopback(port: u16) -> Result<TcpStream, String> {
    let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).map_err(|error| {
        format!("cannot connect to dart example server on 127.0.0.1:{port}: {error}")
    })?;
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .map_err(|error| error.to_string())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(15)))
        .map_err(|error| error.to_string())?;
    Ok(stream)
}

fn http_request_loopback(port: u16, method: &str, path: &str) -> Result<Vec<u8>, String> {
    let mut stream = connect_example_loopback(port)?;
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|error| format!("failed sending {method} {path}: {error}"))?;
    let mut bytes = Vec::new();
    stream
        .read_to_end(&mut bytes)
        .map_err(|error| format!("failed reading {method} {path} response: {error}"))?;
    Ok(bytes)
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

    // Run `dart pub --verbose publish --dry-run` on an unmodified copy of `dart/`
    // first, then materialize `dart-published` strictly from the emitted `.tar.gz`
    // entry list so the Tier 3 `.webui/sdk` consumer builds against the exact
    // `.pubignore`-filtered package that `pub.dev` consumers receive.
    let workspace_dart = workspace.join("dart");
    let dart_clean = root.join("dart-clean");
    copy_dart_package_tree(&workspace_dart, &dart_clean)?;
    let published_entries = check_publish_dry_run(&dart_clean)?;
    let dart_published = root.join("dart-published");
    stage_published_package(&workspace_dart, &dart_published, &published_entries)?;

    let bin_dir = consumer_dir.join("bin");
    fs::create_dir_all(&bin_dir).map_err(|error| error.to_string())?;

    let dart_published_json = json_quoted_path(&dart_published)?;
    let consumer_pubspec = format!(
        "name: dart_consumer_smoke\n\
         publish_to: none\n\n\
         environment:\n  \
           sdk: ^3.14.0\n\n\
         dependencies:\n  \
           microsoft_webui:\n    \
             path: {dart_published_json}\n"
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

    Ok(())
}

fn check_publish_dry_run(dart_clean: &Path) -> Result<Vec<String>, String> {
    // Note: `dart pub publish --dry-run` queries `pub.dev` online to validate
    // package metadata and existing published versions. Stamp an unpublished
    // synthetic version on the staged `dart-clean` copy (real `dart/pubspec.yaml`
    // and `dart/CHANGELOG.md` are gated by `cargo xtask version --check`) so
    // `--dry-run` never trips `pub.dev`'s "version was already published" check
    // once `microsoft_webui` is live on `pub.dev` (`dart-lang/pub#3619`).
    const DRY_RUN_VERSION: &str = "99999.0.0";
    let pubspec_path = dart_clean.join("pubspec.yaml");
    let pubspec = fs::read_to_string(&pubspec_path).map_err(|error| error.to_string())?;
    let changelog_path = dart_clean.join("CHANGELOG.md");
    let changelog = fs::read_to_string(&changelog_path).map_err(|error| error.to_string())?;
    let (updated_pubspec, updated_changelog) =
        stamp_dry_run_package_metadata(&pubspec, &changelog, DRY_RUN_VERSION)?;
    fs::write(&pubspec_path, updated_pubspec).map_err(|error| error.to_string())?;
    fs::write(&changelog_path, updated_changelog).map_err(|error| error.to_string())?;

    // Materialize `pubspec.lock`, `build/`, `coverage/`, `dist/`, and `doc/`
    // artifacts on disk so `dart/.pubignore` exclusions are verified during `--dry-run`.
    resolve_dart_packages(dart_clean)?;
    for rel_artifact in [
        "build/ignored_build_artifact.txt",
        "coverage/ignored_coverage.lcov",
        "dist/ignored_protocol.bin",
        "doc/api/ignored_doc.html",
    ] {
        let artifact_path = dart_clean.join(rel_artifact);
        if let Some(parent) = artifact_path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        fs::write(artifact_path, b"ignored").map_err(|error| error.to_string())?;
    }

    let output = build_command("dart", &["pub", "--verbose", "publish", "--dry-run"])
        .current_dir(dart_clean)
        .output()
        .map_err(|error| format!("cannot run dart pub --verbose publish --dry-run: {error}"))?;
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

    let tar_entries = parse_publish_tar_entries(&combined)?;
    verify_publish_tar_entries(dart_clean, &tar_entries)?;
    Ok(tar_entries)
}

fn is_safe_relative_archive_path(rel: &str) -> bool {
    !rel.is_empty()
        && rel
            .split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != ".." && !seg.contains(':'))
}

fn parse_publish_tar_entries(output: &str) -> Result<Vec<String>, String> {
    const MARKER: &str = "FINE: Creating .tar.gz stream containing:";
    let mut lines = output.lines();
    if !lines.any(|line| line.trim_end() == MARKER) {
        return Err(format!(
            "dart pub --verbose publish --dry-run did not emit `{MARKER}`:\n{output}"
        ));
    }
    let Some(first_line) = lines.next() else {
        return Err("missing archive root line after tar.gz stream marker".into());
    };
    let Some(raw_root) = first_line.trim().strip_prefix("| ") else {
        return Err(format!(
            "unexpected archive root line `{first_line}` after tar.gz stream marker"
        ));
    };
    let trimmed_root = raw_root
        .strip_suffix("/.")
        .or_else(|| raw_root.strip_suffix("\\."))
        .unwrap_or(raw_root);
    let root = trimmed_root.trim_end_matches(['/', '\\']);
    if root.is_empty() {
        return Err("archive root path in tar.gz stream listing cannot be empty".into());
    }

    let mut entries = Vec::new();
    for line in lines {
        let Some(raw_entry) = line.trim().strip_prefix("| ") else {
            break;
        };
        entries.push(normalize_archive_entry(raw_entry, root)?);
    }
    if entries.is_empty() {
        return Err("parsed zero entries from tar.gz stream listing".into());
    }
    Ok(entries)
}

fn normalize_archive_entry(raw_entry: &str, root: &str) -> Result<String, String> {
    let rel = if root == "." {
        raw_entry
            .strip_prefix("./")
            .or_else(|| raw_entry.strip_prefix(".\\"))
            .unwrap_or(raw_entry)
            .replace('\\', "/")
    } else {
        let Some(suffix) = raw_entry.strip_prefix(root) else {
            return Err(format!(
                "tar.gz entry `{raw_entry}` is outside archive root `{root}`"
            ));
        };
        if !suffix.starts_with(['/', '\\']) {
            return Err(format!(
                "tar.gz entry `{raw_entry}` does not sit beneath archive root `{root}`"
            ));
        }
        suffix.trim_start_matches(['/', '\\']).replace('\\', "/")
    };
    if !is_safe_relative_archive_path(&rel) {
        return Err(format!("invalid relative tar.gz entry `{rel}`"));
    }
    Ok(rel)
}

fn collect_relative_files(base: &Path, subdirs: &[&str]) -> Result<Vec<String>, String> {
    let mut files = Vec::new();
    let mut stack: Vec<PathBuf> = subdirs.iter().map(|subdir| base.join(subdir)).collect();
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)
            .map_err(|error| format!("failed reading {}: {error}", dir.display()))?
        {
            let entry = entry.map_err(|error| error.to_string())?;
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let path = entry.path();
            let file_type = entry.file_type().map_err(|error| error.to_string())?;
            if file_type.is_dir() {
                stack.push(path);
            } else if file_type.is_file() {
                let rel = path
                    .strip_prefix(base)
                    .map_err(|error| error.to_string())?
                    .to_str()
                    .ok_or_else(|| format!("non-UTF-8 Dart package path: {}", path.display()))?
                    .replace('\\', "/");
                files.push(rel);
            }
        }
    }
    files.sort();
    Ok(files)
}

fn verify_publish_tar_entries(package_dir: &Path, entries: &[String]) -> Result<(), String> {
    let entry_set: HashSet<&str> = entries.iter().map(String::as_str).collect();
    for required_meta in ["CHANGELOG.md", "LICENSE", "README.md", "pubspec.yaml"] {
        if !entry_set.contains(required_meta) {
            return Err(format!(
                "dart pub publish --dry-run archive is missing `{required_meta}`:\n{entries:?}"
            ));
        }
    }
    for required_source in collect_relative_files(package_dir, &["lib", "hook", "example"])? {
        if !entry_set.contains(required_source.as_str()) {
            return Err(format!(
                "dart pub publish --dry-run archive is missing `{required_source}`:\n{entries:?}"
            ));
        }
    }
    const FORBIDDEN_TOP_LEVEL: &[&str] = &[
        "benchmark",
        "build",
        "coverage",
        "dist",
        "doc",
        "pubspec.lock",
        "pubspec_overrides.yaml",
        "test",
        "testdata",
        "tool",
    ];
    for entry in entries {
        let top_level = entry.split('/').next().unwrap_or(entry.as_str());
        if FORBIDDEN_TOP_LEVEL.contains(&top_level) {
            return Err(format!(
                "dart pub publish --dry-run archive unexpectedly included `{entry}`"
            ));
        }
    }
    Ok(())
}

fn stage_published_package(
    workspace_dart: &Path,
    dst: &Path,
    entries: &[String],
) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|error| error.to_string())?;
    for rel in entries {
        let src = workspace_dart.join(rel);
        let target = dst.join(rel);
        let metadata = fs::symlink_metadata(&src).map_err(|error| {
            format!(
                "published tar.gz entry `{rel}` missing from {}: {error}",
                workspace_dart.display()
            )
        })?;
        if metadata.is_dir() {
            fs::create_dir_all(&target).map_err(|error| error.to_string())?;
        } else if metadata.is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
            fs::copy(&src, &target).map_err(|error| error.to_string())?;
        } else {
            return Err(format!(
                "unsupported file type for published tar.gz entry `{rel}`"
            ));
        }
    }
    Ok(())
}

fn stamp_dry_run_package_metadata(
    pubspec: &str,
    changelog: &str,
    dry_run_version: &str,
) -> Result<(String, String), String> {
    let pubspec_nl = if pubspec.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut updated_pubspec = String::with_capacity(pubspec.len() + 16);
    let mut replaced_version = false;
    for line in pubspec.lines() {
        if !replaced_version && line.starts_with("version:") {
            updated_pubspec.push_str(&format!("version: {dry_run_version}{pubspec_nl}"));
            replaced_version = true;
        } else {
            updated_pubspec.push_str(line);
            updated_pubspec.push_str(pubspec_nl);
        }
    }
    if !replaced_version {
        return Err("missing top-level `version:` in dart/pubspec.yaml".into());
    }

    let changelog_nl = if changelog.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let changelog_body = changelog.strip_prefix('\u{feff}').unwrap_or(changelog);
    if changelog_body
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        != Some("# Changelog")
    {
        return Err("missing `# Changelog` heading in dart/CHANGELOG.md".into());
    }
    let mut updated_changelog = String::with_capacity(changelog.len() + 64);
    if changelog.starts_with('\u{feff}') {
        updated_changelog.push('\u{feff}');
    }
    let mut inserted_heading = false;
    for line in changelog_body.lines() {
        updated_changelog.push_str(line);
        updated_changelog.push_str(changelog_nl);
        if !inserted_heading && line.trim() == "# Changelog" {
            updated_changelog.push_str(&format!(
                "{changelog_nl}## {dry_run_version}{changelog_nl}{changelog_nl}- Dry-run packaging check."
            ));
            updated_changelog.push_str(changelog_nl);
            inserted_heading = true;
        }
    }
    Ok((updated_pubspec, updated_changelog))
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
                | "coverage"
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

    #[test]
    fn stamps_dry_run_metadata_preserving_crlf_and_nested_versions() {
        let pubspec = "name: microsoft_webui\r\nversion: 3.5.1\r\ndependencies:\r\n  hooks:\r\n    version: ^1.0.0\r\n";
        let changelog = "# Changelog\r\n\r\n## 3.5.1\r\n\r\n- Initial release.\r\n";

        let (stamped_pubspec, stamped_changelog) =
            stamp_dry_run_package_metadata(pubspec, changelog, "99999.0.0").unwrap();
        assert_eq!(
            stamped_pubspec,
            "name: microsoft_webui\r\nversion: 99999.0.0\r\ndependencies:\r\n  hooks:\r\n    version: ^1.0.0\r\n"
        );
        assert_eq!(
            stamped_changelog,
            "# Changelog\r\n\r\n## 99999.0.0\r\n\r\n- Dry-run packaging check.\r\n\r\n## 3.5.1\r\n\r\n- Initial release.\r\n"
        );

        let missing_version = stamp_dry_run_package_metadata(
            "name: microsoft_webui\ndependencies:\n  hooks:\n    version: ^1.0.0\n",
            changelog,
            "99999.0.0",
        )
        .unwrap_err();
        assert!(missing_version.contains("missing top-level `version:`"));

        let missing_heading =
            stamp_dry_run_package_metadata(pubspec, "## 3.5.1\n", "99999.0.0").unwrap_err();
        assert!(missing_heading.contains("missing `# Changelog` heading"));

        assert!(
            stamp_dry_run_package_metadata(pubspec, "# Changelog Extra\n", "99999.0.0").is_err(),
            "whole-line `# Changelog` title check must reject `# Changelog Extra`"
        );
        assert!(
            stamp_dry_run_package_metadata(pubspec, "## 3.5.1\n\n# Changelog\n", "99999.0.0")
                .is_err(),
            "`# Changelog` below a release section must be rejected"
        );
    }

    #[test]
    fn parses_http_chunked_frames_across_utf8_boundaries_and_rejects_malformed_frames() {
        // Multi-byte UTF-8 (`🚀` = F0 9F 9A 80) split directly across two chunk frames.
        let mut wire = Vec::new();
        wire.extend_from_slice(b"9;ext=1\r\nhello \xF0\x9F\x9A\r\n");
        wire.extend_from_slice(b"2\r\n\x80!\r\n");
        wire.extend_from_slice(b"0\r\n\r\n");
        let parsed = parse_http_chunked_frames(&wire).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(
            String::from_utf8(parsed.concat()).unwrap(),
            "hello \u{1F680}!"
        );

        // Reject leading `+` in hex size, missing payload CRLF, and truncated `0\r\n` without final `\r\n`.
        assert!(parse_http_chunked_frames(b"+4\r\ntest\r\n0\r\n\r\n").is_err());
        assert!(parse_http_chunked_frames(b"4\r\ntestXX0\r\n\r\n").is_err());
        assert!(parse_http_chunked_frames(b"4\r\ntest\r\n0\r\n").is_err());
    }

    #[test]
    fn parses_and_verifies_verbose_publish_tar_entries_across_platforms() {
        let win_verbose = concat!(
            "FINE: Pub 3.14.0\r\n",
            "FINE: Creating .tar.gz stream containing:\r\n",
            "    | C:\\Users\\RUNNER~1\\Temp\\dart-clean\r\n",
            "    | C:\\Users\\RUNNER~1\\Temp\\dart-clean\\lib\r\n",
            "    | C:\\Users\\RUNNER~1\\Temp\\dart-clean\\lib\\microsoft_webui.dart\r\n",
            "    | C:\\Users\\RUNNER~1\\Temp\\dart-clean\\lib\\src\\renderer.dart\r\n",
            "    | C:\\Users\\RUNNER~1\\Temp\\dart-clean\\hook\\build.dart\r\n",
            "    | C:\\Users\\RUNNER~1\\Temp\\dart-clean\\hook\\src\\sdk_resolver.dart\r\n",
            "    | C:\\Users\\RUNNER~1\\Temp\\dart-clean\\example\\main.dart\r\n",
            "    | C:\\Users\\RUNNER~1\\Temp\\dart-clean\\CHANGELOG.md\r\n",
            "    | C:\\Users\\RUNNER~1\\Temp\\dart-clean\\LICENSE\r\n",
            "    | C:\\Users\\RUNNER~1\\Temp\\dart-clean\\README.md\r\n",
            "    | C:\\Users\\RUNNER~1\\Temp\\dart-clean\\pubspec.yaml\r\n",
            "MSG : Total compressed archive size: 36 KB.\r\n",
        );
        let entries = parse_publish_tar_entries(win_verbose).unwrap();
        assert!(entries.contains(&"lib/src/renderer.dart".to_string()));
        assert!(entries.contains(&"hook/src/sdk_resolver.dart".to_string()));

        // `dart pub --verbose publish --dry-run` run from `current_dir` emits `./.` / `.\.` as root.
        let cwd_unix = concat!(
            "FINE: Creating .tar.gz stream containing:\n",
            "    | ./.\n",
            "    | ./lib/microsoft_webui.dart\n",
            "    | ./hook/build.dart\n",
        );
        assert_eq!(
            parse_publish_tar_entries(cwd_unix).unwrap(),
            vec!["lib/microsoft_webui.dart", "hook/build.dart"]
        );
        let cwd_win = concat!(
            "FINE: Creating .tar.gz stream containing:\r\n",
            "    | .\\.\r\n",
            "    | .\\lib\\microsoft_webui.dart\r\n",
            "    | .\\hook\\build.dart\r\n",
        );
        assert_eq!(
            parse_publish_tar_entries(cwd_win).unwrap(),
            vec!["lib/microsoft_webui.dart", "hook/build.dart"]
        );

        let pkg = tempfile::tempdir().unwrap();
        for rel in [
            "CHANGELOG.md",
            "LICENSE",
            "README.md",
            "pubspec.yaml",
            "lib/microsoft_webui.dart",
            "lib/src/renderer.dart",
            "hook/build.dart",
            "hook/src/sdk_resolver.dart",
            "example/main.dart",
        ] {
            let path = pkg.path().join(rel);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(path, b"stub").unwrap();
        }
        verify_publish_tar_entries(pkg.path(), &entries).unwrap();

        // Missing any source file under `lib/` or `hook/` fails verification.
        let without_renderer: Vec<String> = entries
            .iter()
            .filter(|entry| entry.as_str() != "lib/src/renderer.dart")
            .cloned()
            .collect();
        let missing_err = verify_publish_tar_entries(pkg.path(), &without_renderer).unwrap_err();
        assert!(missing_err.contains("lib/src/renderer.dart"));

        // Any forbidden `.pubignore` path fails verification.
        let mut with_forbidden = entries;
        with_forbidden.push("test/renderer_test.dart".into());
        assert!(verify_publish_tar_entries(pkg.path(), &with_forbidden).is_err());

        // Path traversal or prefix mismatch in tar stream output is rejected.
        let traversal = concat!(
            "FINE: Creating .tar.gz stream containing:\n",
            "    | /tmp/dart-clean\n",
            "    | /tmp/dart-clean/../outside.dart\n",
        );
        assert!(parse_publish_tar_entries(traversal).is_err());
        let sibling_prefix = concat!(
            "FINE: Creating .tar.gz stream containing:\n",
            "    | /tmp/dart-clean\n",
            "    | /tmp/dart-clean-other/lib/microsoft_webui.dart\n",
        );
        assert!(parse_publish_tar_entries(sibling_prefix).is_err());
    }
}
