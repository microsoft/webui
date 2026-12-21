// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Registry and runner for `@microsoft/webui-framework` browser benchmarks.
//!
//! Adding a new browser benchmark suite under `packages/webui-framework/benchmarks/`:
//! 1. Build on the shared `benchmarks/lib/index.mjs` kit (workspace bundling,
//!    COOP/COEP server, CDP forced-GC heap, stats/tables).
//! 2. Add a single entry to [`SUITES`] below so `cargo xtask bench <name>`
//!    discovers and runs it consistently.

use crate::node_addons::{self, Addons};
use crate::util::{build_command, run_command_quiet, workspace_root};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

pub(crate) struct FrameworkBench {
    pub(crate) name: &'static str,
    pub(crate) script: &'static str,
    pub(crate) description: &'static str,
    pub(crate) needs_native_addons: bool,
    pub(crate) supports_baselines: bool,
}

pub(crate) const SUITES: &[FrameworkBench] = &[
    FrameworkBench {
        name: "dom-ops",
        script: "benchmarks/dom-ops/cli.mjs",
        description: "19 keyed DOM-ops + CDP 3x-GC heap (webui-light vs vanilla; --fast/--js-only)",
        needs_native_addons: true,
        supports_baselines: true,
    },
    FrameworkBench {
        name: "runtime",
        script: "benchmarks/runtime-microbench.mjs",
        description: "ABBA hydration, keyed <for> mutations, and bulk unmount microbenchmark",
        needs_native_addons: false,
        supports_baselines: false,
    },
    FrameworkBench {
        name: "conditions",
        script: "benchmarks/conditions.mjs",
        description: "Compiled <if> condition plan vs direct check microbenchmark",
        needs_native_addons: false,
        supports_baselines: false,
    },
    FrameworkBench {
        name: "virtualization",
        script: "benchmarks/virtualization.mjs",
        description: "Virtual list, grid, and rail memory and frame-time benchmark",
        needs_native_addons: false,
        supports_baselines: false,
    },
];

pub(crate) fn find(name: &str) -> Option<&'static FrameworkBench> {
    SUITES.iter().find(|suite| suite.name == name)
}

pub(crate) fn print_list() -> ExitCode {
    eprintln!(
        "{} Framework browser benchmarks (`cargo xtask bench <name> [-- <args>]`):",
        console::style("▸").cyan().bold()
    );
    for suite in SUITES {
        eprintln!(
            "  {:<18} {}",
            console::style(suite.name).bold(),
            suite.description
        );
    }
    eprintln!();
    eprintln!(
        "{} Rust Criterion benchmarks:",
        console::style("▸").cyan().bold()
    );
    eprintln!("  parser, handler, protocol, expressions, state, contact-book, streaming, all");
    eprintln!();
    eprintln!(
        "{} Integration benchmarks:",
        console::style("▸").cyan().bold()
    );
    eprintln!(
        "  node-addon, streaming-resource, streaming-e2e-ttfb, streaming-browser, lazy-hydration, full"
    );
    ExitCode::SUCCESS
}

struct BaselineArgs<'a> {
    save: Option<&'a str>,
    compare: Option<&'a str>,
}

fn validate_baselines(suite: &FrameworkBench, baselines: &BaselineArgs<'_>) -> Result<(), String> {
    if !suite.supports_baselines && (baselines.save.is_some() || baselines.compare.is_some()) {
        return Err(format!(
            "{} bench does not support --save-baseline or --baseline (pass suite-specific options after `--` instead)",
            suite.name
        ));
    }
    Ok(())
}

pub(crate) fn run(
    suite: &FrameworkBench,
    extra_args: &[&str],
    save_baseline: Option<String>,
    compare_baseline: Option<String>,
) -> ExitCode {
    let baselines = BaselineArgs {
        save: save_baseline.as_deref(),
        compare: compare_baseline.as_deref(),
    };
    if let Err(message) = validate_baselines(suite, &baselines) {
        eprintln!("{message}");
        return ExitCode::FAILURE;
    }

    let root = match workspace_root() {
        Ok(path) => path,
        Err(message) => {
            eprintln!("{} bench: {message}", suite.name);
            return ExitCode::FAILURE;
        }
    };

    let (rebuild, forwarded) = split_rebuild_flag(extra_args);
    let addons = if suite.needs_native_addons {
        match ensure_local_webui_ready(&root, rebuild) {
            Ok(addons) => Some(addons),
            Err(message) => {
                eprintln!("{} bench: {message}", suite.name);
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };

    let mut command = build_suite_command(&root, suite, &forwarded, &baselines, addons.as_ref());

    match command.status() {
        Ok(status) if status.success() => ExitCode::SUCCESS,
        Ok(status) => {
            eprintln!("{} bench exited with {status}", suite.name);
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("{} bench: failed to spawn node: {error}", suite.name);
            ExitCode::FAILURE
        }
    }
}

fn split_rebuild_flag<'a>(extra_args: &[&'a str]) -> (bool, Vec<&'a str>) {
    let mut rebuild = false;
    let mut forwarded = Vec::with_capacity(extra_args.len());
    for &arg in extra_args {
        if arg == "--rebuild" {
            rebuild = true;
        } else if arg != "--" {
            forwarded.push(arg);
        }
    }
    (rebuild, forwarded)
}

fn native_addon_filename() -> &'static str {
    if cfg!(windows) {
        "webui_node.dll"
    } else if cfg!(target_os = "macos") {
        "libwebui_node.dylib"
    } else {
        "libwebui_node.so"
    }
}

fn resolve_existing_file(root: &Path, raw: &Path) -> Option<PathBuf> {
    let candidate = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        root.join(raw)
    };
    if !candidate.is_file() {
        return None;
    }
    std::fs::canonicalize(&candidate).ok().or(Some(candidate))
}

fn resolve_env_override(root: &Path, var_name: &str) -> Result<Option<PathBuf>, String> {
    let Ok(raw) = std::env::var(var_name) else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Ok(None);
    }
    resolve_existing_file(root, Path::new(&raw))
        .map(Some)
        .ok_or_else(|| format!("{var_name} does not point to an existing file: {raw}"))
}

fn resolve_addons_with(
    root: &Path,
    runtime_override: Option<PathBuf>,
    builder_override: Option<PathBuf>,
    force_rebuild: bool,
    build_missing: impl FnOnce() -> Result<Addons, String>,
) -> Result<Addons, String> {
    let mut runtime = runtime_override;
    let mut builder = builder_override;

    if !force_rebuild && (runtime.is_none() || builder.is_none()) {
        if let Ok(target_dir) = node_addons::target_directory(root) {
            let filename = native_addon_filename();
            if runtime.is_none() {
                runtime = resolve_existing_file(root, &target_dir.join("release").join(filename));
            }
            if builder.is_none() {
                builder = resolve_existing_file(
                    root,
                    &target_dir.join("node-build").join("release").join(filename),
                );
            }
        }
    }

    if let (Some(runtime), Some(builder)) = (runtime.as_ref(), builder.as_ref()) {
        return Ok(Addons {
            runtime: runtime.clone(),
            builder: builder.clone(),
        });
    }

    let built = build_missing()?;
    Ok(Addons {
        runtime: runtime.unwrap_or(built.runtime),
        builder: builder.unwrap_or(built.builder),
    })
}

fn ensure_local_webui_ready(root: &Path, force_rebuild: bool) -> Result<Addons, String> {
    let runtime_override = resolve_env_override(root, "WEBUI_ADDON_PATH")?;
    let builder_override = resolve_env_override(root, "WEBUI_BUILD_ADDON_PATH")?;

    let addons = resolve_addons_with(
        root,
        runtime_override,
        builder_override,
        force_rebuild,
        || {
            if force_rebuild {
                eprintln!(
                    "  {} rebuilding release Node addons",
                    console::style("•").dim()
                );
            } else {
                eprintln!(
                    "  {} building release Node addons (use --rebuild after Rust edits)",
                    console::style("•").dim()
                );
            }
            node_addons::build(true)
        },
    )?;

    let webui_dist = root.join("packages").join("webui").join("dist");
    let has_dist = webui_dist.join("index.js").is_file() && webui_dist.join("build.js").is_file();
    if force_rebuild || !has_dist {
        eprintln!(
            "  {} building @microsoft/webui workspace package",
            console::style("•").dim()
        );
        run_command_quiet("pnpm", &["--filter", "@microsoft/webui", "build"], None)
            .map_err(|error| format!("@microsoft/webui build failed:\n{error}"))?;
    }

    Ok(addons)
}

fn resolve_baseline_arg(suite_name: &str, value: &str) -> String {
    if value.contains('/') || value.contains('\\') || value.ends_with(".json") {
        value.to_string()
    } else {
        format!("benchmarks/{suite_name}/results/{value}.json")
    }
}

fn build_suite_command(
    root: &Path,
    suite: &FrameworkBench,
    forwarded_args: &[&str],
    baselines: &BaselineArgs<'_>,
    addons: Option<&Addons>,
) -> Command {
    let framework_dir = root.join("packages").join("webui-framework");
    let mut command = build_command("node", &[suite.script]);
    command.current_dir(&framework_dir);

    if let Some(addons) = addons {
        addons.apply(&mut command);
    }

    if suite.supports_baselines {
        if let Some(name) = baselines.save {
            command
                .arg("--save-baseline")
                .arg(resolve_baseline_arg(suite.name, name));
        }
        if let Some(name) = baselines.compare {
            command
                .arg("--compare")
                .arg(resolve_baseline_arg(suite.name, name));
        }
    }

    command.args(forwarded_args);
    command
}

#[cfg(test)]
mod tests {
    use super::{
        build_suite_command, find, resolve_addons_with, resolve_baseline_arg,
        resolve_existing_file, split_rebuild_flag, validate_baselines, Addons, BaselineArgs,
        SUITES,
    };
    use std::ffi::OsStr;
    use std::path::Path;

    #[test]
    fn registry_exposes_dom_ops_and_core_framework_suites() {
        assert!(find("dom-ops").is_some());
        assert!(find("runtime").is_some());
        assert!(find("conditions").is_some());
        assert!(find("virtualization").is_some());
        assert!(find("render-completion").is_none());
        assert!(find("unknown").is_none());
        assert!(SUITES.len() >= 4);
    }

    #[test]
    fn resolves_bare_baseline_names_into_suite_results_and_preserves_paths() {
        assert_eq!(
            resolve_baseline_arg("dom-ops", "before"),
            "benchmarks/dom-ops/results/before.json"
        );
        assert_eq!(
            resolve_baseline_arg("dom-ops", "custom/ref.json"),
            "custom/ref.json"
        );
        assert_eq!(resolve_baseline_arg("dom-ops", "out.json"), "out.json");
    }

    #[test]
    fn splits_rebuild_flag_and_builds_command_with_addons_and_baselines() {
        let (rebuild, forwarded) = split_rebuild_flag(&["--", "--fast", "--rebuild", "--json"]);
        assert!(rebuild);
        assert_eq!(forwarded, vec!["--fast", "--json"]);

        let suite = match find("dom-ops") {
            Some(suite) => suite,
            None => panic!("dom-ops suite should be registered"),
        };
        let addons = Addons {
            runtime: "target/release/webui_node.dll".into(),
            builder: "target/node-build/release/webui_node.dll".into(),
        };
        let baselines = BaselineArgs {
            save: Some("before"),
            compare: Some("after.json"),
        };
        let command = build_suite_command(
            Path::new("/repo"),
            suite,
            &forwarded,
            &baselines,
            Some(&addons),
        );
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            args,
            vec![
                OsStr::new("benchmarks/dom-ops/cli.mjs"),
                OsStr::new("--save-baseline"),
                OsStr::new("benchmarks/dom-ops/results/before.json"),
                OsStr::new("--compare"),
                OsStr::new("after.json"),
                OsStr::new("--fast"),
                OsStr::new("--json"),
            ]
        );
        assert!(command
            .get_envs()
            .any(|(k, v)| k == "WEBUI_ADDON_PATH" && v == Some(addons.runtime.as_os_str())));
        assert!(command
            .get_envs()
            .any(|(k, v)| k == "WEBUI_BUILD_ADDON_PATH" && v == Some(addons.builder.as_os_str())));
    }

    #[test]
    fn rejects_baseline_flags_for_unsupported_suites() {
        let Some(runtime_suite) = find("runtime") else {
            panic!("runtime suite should be registered");
        };
        let Some(dom_ops_suite) = find("dom-ops") else {
            panic!("dom-ops suite should be registered");
        };
        let none = BaselineArgs {
            save: None,
            compare: None,
        };
        let save = BaselineArgs {
            save: Some("before"),
            compare: None,
        };
        let compare = BaselineArgs {
            save: None,
            compare: Some("before"),
        };

        assert!(validate_baselines(runtime_suite, &none).is_ok());
        assert!(validate_baselines(runtime_suite, &save).is_err());
        assert!(validate_baselines(runtime_suite, &compare).is_err());
        assert!(validate_baselines(dom_ops_suite, &save).is_ok());
        assert!(validate_baselines(dom_ops_suite, &compare).is_ok());
    }

    #[test]
    fn resolves_relative_addon_paths_to_absolute_files() {
        let Ok(tmp) = tempfile::tempdir() else {
            panic!("failed to create tempdir");
        };
        let nested = tmp.path().join("custom-target").join("release");
        assert!(std::fs::create_dir_all(&nested).is_ok());
        let addon = nested.join("webui_node.dll");
        assert!(std::fs::write(&addon, b"stub").is_ok());

        let resolved = resolve_existing_file(
            tmp.path(),
            Path::new("custom-target/release/webui_node.dll"),
        );
        let Some(resolved) = resolved else {
            panic!("expected relative addon path to resolve");
        };
        assert!(resolved.is_absolute());
        assert!(resolved.is_file());
        assert!(resolve_existing_file(tmp.path(), Path::new("missing.dll")).is_none());
    }

    #[test]
    fn preserves_single_sided_addon_override_when_building_missing_counterpart() {
        let Ok(tmp) = tempfile::tempdir() else {
            panic!("failed to create tempdir");
        };
        let custom_runtime = tmp.path().join("custom-runtime.node");
        let built_runtime = tmp.path().join("built-runtime.node");
        let built_compiler = tmp.path().join("built-compiler.node");

        let resolved =
            resolve_addons_with(tmp.path(), Some(custom_runtime.clone()), None, true, || {
                Ok(Addons {
                    runtime: built_runtime.clone(),
                    builder: built_compiler.clone(),
                })
            });
        let Ok(addons) = resolved else {
            panic!("expected single-sided override to succeed");
        };
        assert_eq!(addons.runtime, custom_runtime);
        assert_eq!(addons.builder, built_compiler);
    }
}
