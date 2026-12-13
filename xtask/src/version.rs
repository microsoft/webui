// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Atomic version bumping and drift verification across workspace manifests and bindings.
//!
//! The pipeline has two phases:
//!
//! 1. **Discovery** – [`discover_targets`] walks the workspace and collects
//!    every file whose version must be synchronized into a `Vec<VersionTarget>`.
//! 2. **Execution** – [`run`] either updates every target or checks for drift
//!    against `[workspace.package].version` via [`execute_update`].

use crate::release_version::ReleaseVersion;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const PYTHON_CARGO_PACKAGE: &str = "microsoft-webui-python";

// ── Target model ────────────────────────────────────────────────────

#[derive(Clone, Copy)]
enum VersionFormat {
    Release,
    Python,
    PythonCargo,
    Dart,
}

struct VersionValues {
    release: String,
    python: String,
    python_cargo: String,
    dart: String,
    npm_dist_tag: String,
}

impl VersionValues {
    fn new(parsed: ReleaseVersion) -> Self {
        Self {
            release: parsed.to_string(),
            python: parsed.python_version(),
            python_cargo: parsed.python_cargo_version(),
            dart: parsed.dart_version(),
            npm_dist_tag: parsed.npm_dist_tag(),
        }
    }

    fn get(&self, format: VersionFormat) -> &str {
        match format {
            VersionFormat::Release => &self.release,
            VersionFormat::Python => &self.python,
            VersionFormat::PythonCargo => &self.python_cargo,
            VersionFormat::Dart => &self.dart,
        }
    }
}

/// How to update the version inside a given file.
enum UpdateStrategy {
    /// Replace `version = "..."` inside a TOML `[section]`.
    TomlSection {
        section: &'static str,
        format: VersionFormat,
    },
    /// Replace `"version"` (and `@microsoft/webui-*` optional deps) in a
    /// `package.json`.
    PackageJson,
    /// Replace first-party package versions in `Cargo.lock`.
    CargoLock,
    /// Update one crate manifest's package and first-party dependency versions.
    CrateManifest {
        package_format: Option<VersionFormat>,
    },
    /// Replace `<Version>…</Version>` in a .NET `Directory.Build.props`.
    DotnetProps,
    /// Replace PEP 621 project version metadata in `pyproject.toml`.
    Pyproject(VersionFormat),
    /// Replace a string constant in a Rust source file.
    RustConst {
        name: &'static str,
        format: VersionFormat,
    },
    /// Replace the public Go binding's release version.
    GoVersion,
    /// Replace column-0 `version:` in `dart/pubspec.yaml`.
    DartPubspec(VersionFormat),
    /// Replace `webuiSdkVersion` in `dart/lib/src/version.dart`.
    DartVersionConst,
}

/// A single file whose version must be updated.
struct VersionTarget {
    path: PathBuf,
    strategy: UpdateStrategy,
    /// When `true`, an `Ok(false)` result (no version field found) is treated
    /// as an error rather than a silent skip.
    required: bool,
}

/// Collect every file in the workspace that contains a version to bump.
fn discover_targets(root: &Path) -> Vec<VersionTarget> {
    let mut targets = Vec::new();

    // Workspace Cargo.toml (must contain [workspace.package].version)
    targets.push(VersionTarget {
        path: root.join("Cargo.toml"),
        strategy: UpdateStrategy::TomlSection {
            section: "[workspace.package]",
            format: VersionFormat::Release,
        },
        required: true,
    });

    // Root package.json
    targets.push(VersionTarget {
        path: root.join("package.json"),
        strategy: UpdateStrategy::PackageJson,
        required: false,
    });

    // Cargo.lock first-party package versions
    let cargo_lock = root.join("Cargo.lock");
    if cargo_lock.exists() {
        targets.push(VersionTarget {
            path: cargo_lock,
            strategy: UpdateStrategy::CargoLock,
            required: true,
        });
    }

    // dotnet/Directory.Build.props (only if present)
    let dotnet_props = root.join("dotnet").join("Directory.Build.props");
    if dotnet_props.exists() {
        targets.push(VersionTarget {
            path: dotnet_props,
            strategy: UpdateStrategy::DotnetProps,
            required: true,
        });
    }

    // Python uses a PEP 440 post release for SemVer hotfix prereleases.
    let pyproject = root
        .join("crates")
        .join("webui-python")
        .join("pyproject.toml");
    if pyproject.exists() {
        targets.push(VersionTarget {
            path: pyproject,
            strategy: UpdateStrategy::Pyproject(VersionFormat::Python),
            required: true,
        });
    }
    let python_version_source = root
        .join("crates")
        .join("webui-python")
        .join("src")
        .join("version.rs");
    if python_version_source.exists() {
        targets.push(VersionTarget {
            path: python_version_source,
            strategy: UpdateStrategy::RustConst {
                name: "PYTHON_PACKAGE_VERSION",
                format: VersionFormat::Python,
            },
            required: true,
        });
    }

    // crates/*/Cargo.toml - inter-crate dependencies and Python package metadata.
    let go_version = root.join("go/version.go");
    if go_version.exists() {
        targets.push(VersionTarget {
            path: go_version,
            strategy: UpdateStrategy::GoVersion,
            required: true,
        });
    }

    let dart_pubspec = root.join("dart/pubspec.yaml");
    if dart_pubspec.exists() {
        targets.push(VersionTarget {
            path: dart_pubspec,
            strategy: UpdateStrategy::DartPubspec(VersionFormat::Dart),
            required: true,
        });
    }

    let dart_version = root.join("dart/lib/src/version.dart");
    if dart_version.exists() {
        targets.push(VersionTarget {
            path: dart_version,
            strategy: UpdateStrategy::DartVersionConst,
            required: true,
        });
    }

    let python_cargo_manifest = root.join("crates").join("webui-python").join("Cargo.toml");
    for toml in find_crate_cargo_tomls(root) {
        let package_format = (toml == python_cargo_manifest).then_some(VersionFormat::PythonCargo);
        targets.push(VersionTarget {
            path: toml,
            strategy: UpdateStrategy::CrateManifest { package_format },
            required: false,
        });
    }

    // packages/**/package.json
    for pkg in find_package_jsons(root) {
        targets.push(VersionTarget {
            path: pkg,
            strategy: UpdateStrategy::PackageJson,
            required: false,
        });
    }

    targets
}

/// Whether target inspection modifies files on disk or only checks for drift.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunMode {
    Write,
    Check,
}

/// Outcome of inspecting or updating a single [`VersionTarget`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TargetOutcome {
    /// Whether at least one version/tag field managed by this target existed.
    matched: bool,
    /// Whether one or more managed fields differed from the expected values.
    drifted: bool,
}

fn detect_newline(content: &str) -> &'static str {
    if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

/// Dispatch a version inspection or update to the right updater function.
fn execute_update(
    target: &VersionTarget,
    versions: &VersionValues,
    mode: RunMode,
) -> Result<TargetOutcome, String> {
    match &target.strategy {
        UpdateStrategy::TomlSection { section, format } => {
            update_toml_section_version(&target.path, section, versions.get(*format), mode)
        }
        UpdateStrategy::PackageJson => update_package_json(
            &target.path,
            &versions.release,
            &versions.npm_dist_tag,
            mode,
        ),
        UpdateStrategy::CargoLock => update_cargo_lock_versions(
            &target.path,
            &versions.release,
            &versions.python_cargo,
            mode,
        ),
        UpdateStrategy::CrateManifest { package_format } => update_crate_manifest(
            &target.path,
            package_format.map(|format| versions.get(format)),
            &versions.release,
            mode,
        ),
        UpdateStrategy::DotnetProps => update_dotnet_version(&target.path, &versions.release, mode),
        UpdateStrategy::Pyproject(format) => {
            update_pyproject_version(&target.path, versions.get(*format), mode)
        }
        UpdateStrategy::RustConst { name, format } => {
            update_rust_string_const(&target.path, name, versions.get(*format), mode)
        }
        UpdateStrategy::GoVersion => update_quoted_const(
            &target.path,
            "const Version = \"",
            '"',
            &versions.release,
            mode,
        ),
        UpdateStrategy::DartPubspec(format) => {
            update_dart_pubspec_version(&target.path, versions.get(*format), mode)
        }
        UpdateStrategy::DartVersionConst => update_quoted_const(
            &target.path,
            "const String webuiSdkVersion = '",
            '\'',
            &versions.release,
            mode,
        ),
    }
}

fn apply_update(
    result: Result<TargetOutcome, String>,
    target: &VersionTarget,
) -> Result<TargetOutcome, String> {
    match result {
        Ok(outcome) if !outcome.matched && target.required => Err(format!(
            "No version field found in {}",
            target.path.display()
        )),
        other => other,
    }
}

/// Update `version = "..."` inside a specific TOML section of a file.
fn update_toml_section_version(
    path: &Path,
    section: &str,
    version: &str,
    mode: RunMode,
) -> Result<TargetOutcome, String> {
    let content =
        fs::read_to_string(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    let newline = detect_newline(&content);

    let mut result = String::with_capacity(content.len());
    let mut in_section = false;
    let mut matched = false;
    let mut drifted = false;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed == section {
            in_section = true;
        } else if trimmed.starts_with('[') {
            in_section = false;
        }
        if in_section && trimmed.starts_with("version") && trimmed.contains('=') && !matched {
            matched = true;
            let expected_line = format!("version = \"{version}\"");
            if line != expected_line {
                drifted = true;
            }
            result.push_str(&expected_line);
            result.push_str(newline);
        } else {
            result.push_str(line);
            result.push_str(newline);
        }
    }

    if mode == RunMode::Write && matched && drifted {
        fs::write(path, &result).map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    }

    Ok(TargetOutcome { matched, drifted })
}

/// Update first-party package versions in `Cargo.lock`.
fn update_cargo_lock_versions(
    path: &Path,
    release_version: &str,
    python_cargo_version: &str,
    mode: RunMode,
) -> Result<TargetOutcome, String> {
    let content =
        fs::read_to_string(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    let newline = detect_newline(&content);
    let mut result = String::with_capacity(content.len());
    let mut package_version = None;
    let mut matched = false;
    let mut drifted = false;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed == "[[package]]" {
            package_version = None;
        } else if let Some(name) = trimmed
            .strip_prefix("name = \"")
            .and_then(|value| value.strip_suffix('"'))
        {
            package_version = match name {
                PYTHON_CARGO_PACKAGE => Some(python_cargo_version),
                _ if name.starts_with("microsoft-webui") => Some(release_version),
                _ => None,
            };
        }

        if let Some(version) = package_version.filter(|_| trimmed.starts_with("version = \"")) {
            if let Some(new_line) = replace_inline_version(line, version) {
                matched = true;
                if new_line != line {
                    drifted = true;
                }
                result.push_str(&new_line);
                result.push_str(newline);
                continue;
            }
        }
        result.push_str(line);
        result.push_str(newline);
    }

    if mode == RunMode::Write && drifted {
        fs::write(path, result).map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    }

    Ok(TargetOutcome { matched, drifted })
}

/// Update `version = "..."` in `[workspace.package]` of root Cargo.toml.
///
/// Used by tests only — production code goes through [`execute_update`].
#[cfg(test)]
fn update_cargo_workspace_version(root: &Path, version: &str) -> Result<(), String> {
    let cargo_path = root.join("Cargo.toml");
    if !update_toml_section_version(&cargo_path, "[workspace.package]", version, RunMode::Write)?
        .matched
    {
        return Err("Could not find version in [workspace.package]".to_string());
    }
    Ok(())
}

/// Replace the `version = "..."` portion of a dependency line.
fn replace_inline_version(line: &str, new_version: &str) -> Option<String> {
    let version_key = "version = \"";
    let start = line.find(version_key)?;
    let value_start = start + version_key.len();
    let end = line[value_start..].find('"')?;

    let mut result = String::with_capacity(line.len());
    result.push_str(&line[..value_start]);
    result.push_str(new_version);
    result.push_str(&line[value_start + end..]);
    Some(result)
}

/// Find all `Cargo.toml` files under `crates/`.
fn find_crate_cargo_tomls(root: &Path) -> Vec<PathBuf> {
    let crates_dir = root.join("crates");
    let mut results = Vec::new();

    if !crates_dir.exists() {
        return results;
    }

    if let Ok(entries) = fs::read_dir(&crates_dir) {
        for entry in entries.flatten() {
            let toml = entry.path().join("Cargo.toml");
            if toml.is_file() {
                results.push(toml);
            }
        }
    }

    results.sort();
    results
}

/// Update `version = "..."` in inter-crate dependency lines of a crate's Cargo.toml.
fn update_crate_dep_versions(
    path: &Path,
    version: &str,
    mode: RunMode,
) -> Result<TargetOutcome, String> {
    let release = ReleaseVersion::parse(version)
        .ok_or_else(|| format!("Invalid release version for {}: {version}", path.display()))?;
    let exact_version = (!release.is_stable()).then(|| format!("={version}"));
    let dependency_version = exact_version.as_deref().unwrap_or(version);
    let content =
        fs::read_to_string(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    let newline = detect_newline(&content);

    let mut result = String::with_capacity(content.len());
    let mut matched = false;
    let mut drifted = false;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("microsoft-webui")
            && trimmed.contains("path")
            && trimmed.contains("version")
        {
            if let Some(new_line) = replace_inline_version(line, dependency_version) {
                matched = true;
                if new_line != line {
                    drifted = true;
                }
                result.push_str(&new_line);
                result.push_str(newline);
                continue;
            }
        }
        result.push_str(line);
        result.push_str(newline);
    }

    if mode == RunMode::Write && drifted {
        fs::write(path, result).map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    }

    Ok(TargetOutcome { matched, drifted })
}

fn update_crate_manifest(
    path: &Path,
    package_version: Option<&str>,
    dependency_version: &str,
    mode: RunMode,
) -> Result<TargetOutcome, String> {
    let package_outcome = match package_version {
        Some(version) => {
            let outcome = update_toml_section_version(path, "[package]", version, mode)?;
            if !outcome.matched {
                return Err(format!(
                    "Could not find [package].version in {}",
                    path.display()
                ));
            }
            outcome
        }
        None => TargetOutcome {
            matched: false,
            drifted: false,
        },
    };
    let dependencies_outcome = update_crate_dep_versions(path, dependency_version, mode)?;
    Ok(TargetOutcome {
        matched: package_outcome.matched || dependencies_outcome.matched,
        drifted: package_outcome.drifted || dependencies_outcome.drifted,
    })
}

/// Replace the value of the first occurrence of a JSON field in raw content.
///
/// Finds `"field": "old"` and produces `"field": "new"`, preserving all formatting.
fn replace_first_json_field(content: &str, field: &str, new_value: &str) -> Option<String> {
    let key = format!("\"{field}\"");
    let key_pos = content.find(&key)?;
    let after_key = key_pos + key.len();

    let colon_offset = content[after_key..].find(':')?;
    let after_colon = after_key + colon_offset + 1;

    let open_quote = content[after_colon..].find('"')?;
    let value_start = after_colon + open_quote + 1;

    let close_quote = content[value_start..].find('"')?;
    let value_end = value_start + close_quote;

    let mut result = String::with_capacity(content.len());
    result.push_str(&content[..value_start]);
    result.push_str(new_value);
    result.push_str(&content[value_end..]);
    Some(result)
}

fn replace_json_object_string_field(
    content: &str,
    object: &str,
    field: &str,
    new_value: &str,
) -> Option<String> {
    let object_key = format!("\"{object}\"");
    let object_start = content.find(&object_key)?;
    let updated_suffix = replace_first_json_field(&content[object_start..], field, new_value)?;
    let mut result =
        String::with_capacity(content.len() - content[object_start..].len() + updated_suffix.len());
    result.push_str(&content[..object_start]);
    result.push_str(&updated_suffix);
    Some(result)
}

/// Update version in a package.json file. Also updates optionalDependencies
/// that reference @microsoft/webui-* packages and the registry dist-tag for
/// public WebUI packages.
///
/// Uses serde_json to read the structure, then performs surgical string
/// replacement so only the version values change — all formatting is preserved.
fn update_package_json(
    path: &Path,
    version: &str,
    npm_dist_tag: &str,
    mode: RunMode,
) -> Result<TargetOutcome, String> {
    let content = match fs::read_to_string(path) {
        Ok(c) => c,
        Err(_) => {
            return Ok(TargetOutcome {
                matched: false,
                drifted: false,
            })
        }
    };

    let value: serde_json::Value = serde_json::from_str(&content)
        .map_err(|e| format!("Invalid JSON in {}: {e}", path.display()))?;
    let obj = value
        .as_object()
        .ok_or_else(|| format!("{} is not a JSON object", path.display()))?;

    let mut result = content;
    let mut matched = false;
    let mut drifted = false;

    // Inspect/replace top-level "version" field value
    if let Some(current_val) = obj.get("version") {
        let current = current_val
            .as_str()
            .ok_or_else(|| format!("Non-string version in {}", path.display()))?;
        matched = true;
        if current != version {
            result = replace_first_json_field(&result, "version", version)
                .ok_or_else(|| format!("Could not update version in {}", path.display()))?;
            drifted = true;
        }
    }

    // Inspect/replace @microsoft/webui-* version values in optionalDependencies.
    // Skip workspace: protocol values (pnpm resolves them at publish time).
    if let Some(deps) = obj.get("optionalDependencies").and_then(|v| v.as_object()) {
        for (key, val) in deps {
            if key.starts_with("@microsoft/webui") {
                let current = val.as_str().unwrap_or_default();
                if !current.starts_with("workspace:") {
                    matched = true;
                    if current != version {
                        if let Some(updated) = replace_first_json_field(&result, key, version) {
                            result = updated;
                            drifted = true;
                        }
                    }
                }
            }
        }
    }

    let is_public_webui_package = obj
        .get("name")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|name| name.starts_with("@microsoft/webui"))
        && obj.get("private").and_then(serde_json::Value::as_bool) != Some(true);
    if is_public_webui_package {
        let configured_tag = obj
            .get("publishConfig")
            .and_then(serde_json::Value::as_object)
            .and_then(|config| config.get("tag"))
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                format!(
                    "{} must define a string publishConfig.tag so hotfixes cannot acquire the \
                     latest npm dist-tag",
                    path.display()
                )
            })?;
        matched = true;
        if configured_tag != npm_dist_tag {
            result =
                replace_json_object_string_field(&result, "publishConfig", "tag", npm_dist_tag)
                    .ok_or_else(|| {
                        format!("Could not update publishConfig.tag in {}", path.display())
                    })?;
            drifted = true;
        }
    }

    if mode == RunMode::Write && drifted {
        fs::write(path, &result).map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    }

    Ok(TargetOutcome { matched, drifted })
}

/// Update `<Version>...</Version>` in a .NET `Directory.Build.props` file.
fn update_dotnet_version(
    path: &Path,
    version: &str,
    mode: RunMode,
) -> Result<TargetOutcome, String> {
    let content =
        fs::read_to_string(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;

    let Some(start) = content.find("<Version>") else {
        return Err(format!(
            "Could not find <Version> tag in {}",
            path.display()
        ));
    };
    let tag_value_start = start + "<Version>".len();
    let Some(end) = content[tag_value_start..].find("</Version>") else {
        return Err(format!(
            "Could not find closing </Version> tag in {}",
            path.display()
        ));
    };

    let old_version = &content[tag_value_start..tag_value_start + end];
    let drifted = old_version != version;
    if mode == RunMode::Write && drifted {
        let mut result = String::with_capacity(content.len());
        result.push_str(&content[..tag_value_start]);
        result.push_str(version);
        result.push_str(&content[tag_value_start + end..]);
        fs::write(path, result).map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    }

    Ok(TargetOutcome {
        matched: true,
        drifted,
    })
}

/// Update the PEP 621 version in the Python package's `pyproject.toml`.
fn update_pyproject_version(
    path: &Path,
    version: &str,
    mode: RunMode,
) -> Result<TargetOutcome, String> {
    let content =
        fs::read_to_string(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    let newline = detect_newline(&content);
    let mut result = String::with_capacity(content.len());
    let mut in_project = false;
    let mut matched = false;
    let mut drifted = false;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed == "[project]" {
            in_project = true;
        } else if trimmed.starts_with('[') {
            in_project = false;
        }

        if in_project
            && !matched
            && (trimmed.starts_with("version = ") || trimmed == r#"dynamic = ["version"]"#)
        {
            matched = true;
            let expected_line = format!("version = \"{version}\"");
            if line != expected_line {
                drifted = true;
            }
            result.push_str(&expected_line);
            result.push_str(newline);
        } else {
            result.push_str(line);
            result.push_str(newline);
        }
    }

    if mode == RunMode::Write && matched && drifted {
        fs::write(path, result).map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    }

    Ok(TargetOutcome { matched, drifted })
}

/// Update a `pub(crate) const NAME: &str = "value";` declaration.
fn update_rust_string_const(
    path: &Path,
    name: &str,
    version: &str,
    mode: RunMode,
) -> Result<TargetOutcome, String> {
    let prefix = format!("pub(crate) const {name}: &str = \"");
    update_quoted_const(path, &prefix, '"', version, mode)
}

fn update_quoted_const(
    path: &Path,
    prefix: &str,
    quote: char,
    version: &str,
    mode: RunMode,
) -> Result<TargetOutcome, String> {
    let content =
        fs::read_to_string(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    let Some(start) = content.find(prefix) else {
        return Ok(TargetOutcome {
            matched: false,
            drifted: false,
        });
    };
    let value_start = start + prefix.len();
    let Some(end) = content[value_start..].find(quote) else {
        return Err(format!(
            "Could not find the closing quote for {prefix} in {}",
            path.display()
        ));
    };

    let drifted = &content[value_start..value_start + end] != version;
    if mode == RunMode::Write && drifted {
        let mut result = String::with_capacity(content.len());
        result.push_str(&content[..value_start]);
        result.push_str(version);
        result.push_str(&content[value_start + end..]);
        fs::write(path, result).map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    }

    Ok(TargetOutcome {
        matched: true,
        drifted,
    })
}

/// Update column-0 `version: <semver>` in `dart/pubspec.yaml`.
fn update_dart_pubspec_version(
    path: &Path,
    version: &str,
    mode: RunMode,
) -> Result<TargetOutcome, String> {
    let content =
        fs::read_to_string(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    let newline = detect_newline(&content);
    let mut result = String::with_capacity(content.len());
    let mut matched = false;
    let mut drifted = false;

    for line in content.lines() {
        if !matched && line.starts_with("version:") {
            matched = true;
            let expected_line = format!("version: {version}");
            let current = line["version:".len()..].trim();
            if current != version || line != expected_line {
                drifted = true;
            }
            result.push_str(&expected_line);
            result.push_str(newline);
        } else {
            result.push_str(line);
            result.push_str(newline);
        }
    }

    if mode == RunMode::Write && matched && drifted {
        fs::write(path, result).map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    }

    Ok(TargetOutcome { matched, drifted })
}

/// Find all package.json files under `packages/`.
fn find_package_jsons(root: &Path) -> Vec<PathBuf> {
    let packages_dir = root.join("packages");
    let mut results = Vec::new();

    if packages_dir.exists() {
        let mut stack = vec![packages_dir];
        while let Some(dir) = stack.pop() {
            let entries = match fs::read_dir(&dir) {
                Ok(e) => e,
                Err(_) => continue,
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    let name = entry.file_name();
                    if name == "node_modules" || name == ".git" {
                        continue;
                    }
                    stack.push(path);
                } else if path.file_name().is_some_and(|n| n == "package.json") {
                    results.push(path);
                }
            }
        }
    }

    results.sort();
    results
}

/// Read the current workspace version from root `Cargo.toml`.
///
/// Parses `[workspace.package].version` and returns the semver string.
pub fn read_version() -> Result<String, String> {
    let root = crate::util::workspace_root()?;
    workspace_package_version(&root)
}

pub(crate) fn workspace_package_version(root: &Path) -> Result<String, String> {
    let cargo_path = root.join("Cargo.toml");
    read_toml_section_version(&cargo_path, "[workspace.package]")
}

fn read_toml_section_version(path: &Path, section: &str) -> Result<String, String> {
    let content =
        fs::read_to_string(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;

    let mut in_section = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed == section {
            in_section = true;
        } else if trimmed.starts_with('[') {
            in_section = false;
        }
        if in_section {
            if let Some(version) = quoted_assignment(trimmed, "version") {
                return Ok(version.to_string());
            }
        }
    }

    Err(format!(
        "Could not find version in {section} of {}",
        path.display()
    ))
}

/// Return the PEP 440 package version after verifying Python metadata is synchronized.
pub(crate) fn python_package_version(root: &Path, release_version: &str) -> Result<String, String> {
    let release = ReleaseVersion::parse(release_version)
        .ok_or_else(|| format!("Unsupported release version `{release_version}`"))?;
    let expected = release.python_version();
    let expected_cargo = release.python_cargo_version();
    let cargo_path = root.join("crates").join("webui-python").join("Cargo.toml");
    let cargo_version = read_toml_section_version(&cargo_path, "[package]")?;
    if cargo_version != expected_cargo {
        return Err(format!(
            "{} has version {cargo_version}, expected {expected_cargo}.\n  help: run `cargo xtask \
             version {release_version}`",
            cargo_path.display()
        ));
    }

    let pyproject_path = root
        .join("crates")
        .join("webui-python")
        .join("pyproject.toml");
    let configured = read_pyproject_version(&pyproject_path)?;
    if configured != expected {
        return Err(format!(
            "{} has version {configured}, expected {expected}.\n  help: run `cargo xtask version \
             {release_version}`",
            pyproject_path.display()
        ));
    }

    let source_path = root
        .join("crates")
        .join("webui-python")
        .join("src")
        .join("version.rs");
    let exposed = read_rust_string_const(&source_path, "PYTHON_PACKAGE_VERSION")?;
    if exposed != expected {
        return Err(format!(
            "{} exposes version {exposed}, expected {expected}.\n  help: run `cargo xtask version \
             {release_version}`",
            source_path.display()
        ));
    }
    Ok(expected)
}

fn read_pyproject_version(path: &Path) -> Result<String, String> {
    let content =
        fs::read_to_string(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    let mut in_project = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed == "[project]" {
            in_project = true;
        } else if trimmed.starts_with('[') {
            in_project = false;
        } else if in_project {
            if let Some(value) = quoted_assignment(trimmed, "version") {
                return Ok(value.to_string());
            }
        }
    }
    Err(format!(
        "Could not find [project].version in {}",
        path.display()
    ))
}

fn read_rust_string_const(path: &Path, name: &str) -> Result<String, String> {
    let content =
        fs::read_to_string(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    let prefix = format!("pub(crate) const {name}: &str = \"");
    let Some(start) = content.find(&prefix) else {
        return Err(format!("Could not find {name} in {}", path.display()));
    };
    let value_start = start + prefix.len();
    let Some(end) = content[value_start..].find('"') else {
        return Err(format!(
            "Could not find the closing quote for {name} in {}",
            path.display()
        ));
    };
    Ok(content[value_start..value_start + end].to_string())
}

fn quoted_assignment<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let remainder = line.strip_prefix(name)?.trim_start();
    let remainder = remainder.strip_prefix('=')?.trim_start();
    remainder.strip_prefix('"')?.strip_suffix('"')
}

/// Update every workspace version target and return the matched paths.
pub(crate) fn update_workspace(root: &Path, version: &str) -> Result<Vec<PathBuf>, String> {
    let release = ReleaseVersion::parse(version).ok_or_else(|| {
        format!(
            "Invalid release version: {version}. Expected major.minor.patch or \
             major.minor.patch-hotfix.number"
        )
    })?;
    let versions = VersionValues::new(release);
    let targets = discover_targets(root);

    // Preflight every target in `RunMode::Check` before modifying any file on
    // disk so a malformed manifest or missing required version anchor aborts
    // without leaving the workspace partially updated.
    for target in &targets {
        apply_update(execute_update(target, &versions, RunMode::Check), target)?;
    }

    let mut updated = Vec::with_capacity(targets.len());

    for target in &targets {
        let outcome = apply_update(execute_update(target, &versions, RunMode::Write), target)?;
        if outcome.matched {
            updated.push(target.path.clone());
        }
    }

    Ok(updated)
}

/// Verify that every discovered workspace version target matches `[workspace.package].version`
/// without modifying any files on disk.
pub(crate) fn check_workspace(root: &Path) -> Result<String, String> {
    let raw_version = workspace_package_version(root)?;
    let release = ReleaseVersion::parse(&raw_version).ok_or_else(|| {
        format!(
            "Invalid workspace release version in Cargo.toml: {raw_version}. Expected \
             major.minor.patch or major.minor.patch-hotfix.number"
        )
    })?;
    let versions = VersionValues::new(release);
    let targets = discover_targets(root);
    let mut drifted = Vec::new();

    for target in &targets {
        let outcome = apply_update(execute_update(target, &versions, RunMode::Check), target)?;
        if outcome.drifted {
            let relative = target
                .path
                .strip_prefix(root)
                .unwrap_or(&target.path)
                .to_string_lossy()
                .replace('\\', "/");
            drifted.push(relative);
        }
    }

    if !drifted.is_empty() {
        return Err(format!(
            "Version drift detected against workspace version {raw_version} in {} — run `cargo xtask version {raw_version}`",
            drifted.join(", ")
        ));
    }

    Ok(raw_version)
}

/// Read-only `Step` entry point verifying workspace version synchronization.
pub fn check() -> Result<(), String> {
    let root = crate::util::workspace_root()?;
    check_workspace(&root).map(|_| ())
}

pub fn run(version: Option<&str>) -> ExitCode {
    let Some(version) = version else {
        eprintln!(
            "  {} Usage: cargo xtask version (<release-version> | --check)",
            console::style("✘").red().bold()
        );
        eprintln!("  Examples: cargo xtask version 0.2.0");
        eprintln!("            cargo xtask version 0.2.0-hotfix.1");
        eprintln!("            cargo xtask version --check");
        return ExitCode::FAILURE;
    };

    let root = match std::env::current_dir() {
        Ok(p) => p,
        Err(e) => {
            eprintln!(
                "  {} Failed to read current directory: {e}",
                console::style("✘").red().bold()
            );
            return ExitCode::FAILURE;
        }
    };

    if version == "--check" {
        return match check_workspace(&root) {
            Ok(release) => {
                eprintln!(
                    "  {} Workspace version targets synchronized at {}",
                    console::style("✔").green(),
                    console::style(release).bold(),
                );
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("  {} {error}", console::style("✘").red().bold());
                ExitCode::FAILURE
            }
        };
    }

    if ReleaseVersion::parse(version).is_none() {
        eprintln!(
            "  {} Invalid release version: {version}",
            console::style("✘").red().bold()
        );
        eprintln!(
            "  {} Expected major.minor.patch or major.minor.patch-hotfix.number",
            console::style("help:").yellow()
        );
        return ExitCode::FAILURE;
    }

    eprintln!(
        "\n  {} Updating workspace to {}\n",
        console::style("⚡").cyan().bold(),
        console::style(version).bold()
    );

    let updated = match update_workspace(&root, version) {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("  {} {error}", console::style("✘").red().bold());
            return ExitCode::FAILURE;
        }
    };
    for path in &updated {
        let relative = path.strip_prefix(&root).unwrap_or(path).display();
        eprintln!("  {} {relative}", console::style("✔").green());
    }

    eprintln!(
        "\n  {} Updated {} file{}\n",
        console::style("✨").green(),
        console::style(updated.len()).bold(),
        if updated.len() == 1 { "" } else { "s" }
    );

    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_invalid_release_versions() {
        assert!(ReleaseVersion::parse("").is_none());
        assert!(ReleaseVersion::parse("1.0").is_none());
        assert!(ReleaseVersion::parse("1.0.0.0").is_none());
        assert!(ReleaseVersion::parse("abc").is_none());
        assert!(ReleaseVersion::parse("1.0.beta").is_none());
        assert!(ReleaseVersion::parse("v1.0.0").is_none());
        assert!(ReleaseVersion::parse("1.0.0-hotfix.0").is_none());
    }

    #[test]
    fn test_update_package_json_optional_deps() {
        let dir = tempfile::TempDir::new().unwrap();
        let pkg = dir.path().join("package.json");
        fs::write(
            &pkg,
            r#"{"name":"test","version":"0.0.1","optionalDependencies":{"@microsoft/webui-darwin-arm64":"0.0.1","unrelated-pkg":"3.0.0"}}"#,
        )
        .unwrap();

        update_package_json(&pkg, "2.0.0", "latest", RunMode::Write).unwrap();

        let content = fs::read_to_string(&pkg).unwrap();
        let val: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert_eq!(val["version"], "2.0.0");
        assert_eq!(
            val["optionalDependencies"]["@microsoft/webui-darwin-arm64"],
            "2.0.0"
        );
        // Non-webui deps should be untouched
        assert_eq!(val["optionalDependencies"]["unrelated-pkg"], "3.0.0");
    }

    #[test]
    fn test_update_package_json_missing_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let result = update_package_json(
            &dir.path().join("nope.json"),
            "1.0.0",
            "latest",
            RunMode::Write,
        );
        assert!(matches!(result, Ok(TargetOutcome { matched: false, .. })));
    }

    #[test]
    fn test_update_package_json_preserves_formatting() {
        let dir = tempfile::TempDir::new().unwrap();
        let pkg = dir.path().join("package.json");
        let original =
            "{\n  \"name\": \"webui\",\n  \"version\": \"1.0.0\",\n  \"private\": true\n}\n";
        fs::write(&pkg, original).unwrap();

        update_package_json(&pkg, "2.0.0", "latest", RunMode::Write).unwrap();

        let content = fs::read_to_string(&pkg).unwrap();
        let expected =
            "{\n  \"name\": \"webui\",\n  \"version\": \"2.0.0\",\n  \"private\": true\n}\n";
        assert_eq!(content, expected, "only version value should change");
    }

    #[test]
    fn test_update_public_package_json_uses_release_line_hotfix_tag() {
        let dir = tempfile::TempDir::new().unwrap();
        let pkg = dir.path().join("package.json");
        fs::write(
            &pkg,
            "{\n  \"name\": \"@microsoft/webui-delivery\",\n  \"version\": \"1.2.3\",\n  \
             \"publishConfig\": {\n    \"tag\": \"latest\"\n  }\n}\n",
        )
        .unwrap();

        update_package_json(&pkg, "1.2.3-hotfix.4", "hotfix-1.2.3", RunMode::Write).unwrap();

        let content = fs::read_to_string(&pkg).unwrap();
        let value: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert_eq!(value["version"], "1.2.3-hotfix.4");
        assert_eq!(value["publishConfig"]["tag"], "hotfix-1.2.3");

        update_package_json(&pkg, "1.2.4", "latest", RunMode::Write).unwrap();
        let content = fs::read_to_string(&pkg).unwrap();
        let value: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert_eq!(value["version"], "1.2.4");
        assert_eq!(value["publishConfig"]["tag"], "latest");
    }

    #[test]
    fn test_update_public_package_json_requires_dist_tag_policy() {
        let dir = tempfile::TempDir::new().unwrap();
        let pkg = dir.path().join("package.json");
        fs::write(
            &pkg,
            r#"{"name":"@microsoft/webui-delivery","version":"1.2.3"}"#,
        )
        .unwrap();

        let error = update_package_json(&pkg, "1.2.3-hotfix.1", "hotfix-1.2.3", RunMode::Write)
            .unwrap_err();

        assert!(error.contains("must define a string publishConfig.tag"));
    }

    #[test]
    fn test_update_cargo_workspace_version() {
        let dir = tempfile::TempDir::new().unwrap();
        fs::write(
            dir.path().join("Cargo.toml"),
            "[workspace]\nmembers = []\n\n[workspace.package]\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace.dependencies]\nserde = \"1.0\"\n",
        )
        .unwrap();

        update_cargo_workspace_version(dir.path(), "3.0.0").unwrap();

        let content = fs::read_to_string(dir.path().join("Cargo.toml")).unwrap();
        assert!(content.contains("version = \"3.0.0\""));
        assert!(content.contains("edition = \"2021\""));
        // non-webui deps should be untouched
        assert!(content.contains("serde = \"1.0\""));
    }

    #[test]
    fn test_update_cargo_lock_versions() {
        let dir = tempfile::TempDir::new().unwrap();
        let lock = dir.path().join("Cargo.lock");
        fs::write(
            &lock,
            r#"[[package]]
name = "microsoft-webui"
version = "0.0.1"

[[package]]
name = "serde"
version = "1.0.0"

[[package]]
name = "xtask"
version = "0.1.0"

[[package]]
name = "microsoft-webui-handler"
version = "0.0.1"

[[package]]
name = "microsoft-webui-python"
version = "0.0.1"
"#,
        )
        .unwrap();

        assert!(
            update_cargo_lock_versions(&lock, "0.0.1-hotfix.1", "0.0.1-post.1", RunMode::Write)
                .unwrap()
                .matched
        );

        let content = fs::read_to_string(&lock).unwrap();
        assert_eq!(content.matches("version = \"0.0.1-hotfix.1\"").count(), 2);
        assert!(content.contains("name = \"microsoft-webui-python\"\nversion = \"0.0.1-post.1\""));
        assert!(content.contains("name = \"serde\"\nversion = \"1.0.0\""));
        assert!(content.contains("name = \"xtask\"\nversion = \"0.1.0\""));
    }

    #[test]
    fn test_update_crate_dep_versions() {
        let dir = tempfile::TempDir::new().unwrap();
        let toml = dir.path().join("Cargo.toml");
        fs::write(
            &toml,
            r#"[package]
name = "test"
version = "0.0.1"

[dependencies]
microsoft-webui-protocol = { path = "../webui-protocol", version = "0.0.1" }
serde = { workspace = true }
microsoft-webui-handler = { path = "../webui-handler", version = "0.0.1" }

[dev-dependencies]
microsoft-webui-test-utils = { path = "../webui-test-utils", version = "0.0.1" }
"#,
        )
        .unwrap();

        let changed = update_crate_dep_versions(&toml, "2.0.0", RunMode::Write)
            .unwrap()
            .matched;
        assert!(changed);

        let content = fs::read_to_string(&toml).unwrap();
        // Package-level version should be untouched
        assert!(content.contains("version = \"0.0.1\""));
        // But all microsoft-webui dep versions should be updated
        assert!(!content.contains(
            r#"microsoft-webui-protocol = { path = "../webui-protocol", version = "0.0.1" }"#
        ));
        assert!(content.contains(
            r#"microsoft-webui-protocol = { path = "../webui-protocol", version = "2.0.0" }"#
        ));
        assert!(content.contains(
            r#"microsoft-webui-handler = { path = "../webui-handler", version = "2.0.0" }"#
        ));
        assert!(content.contains(
            r#"microsoft-webui-test-utils = { path = "../webui-test-utils", version = "2.0.0" }"#
        ));
        // workspace deps should be untouched
        assert!(content.contains("serde = { workspace = true }"));
    }

    #[test]
    fn desktop_package_assets_and_local_fixture_rules_survive_release_update() {
        let dir = tempfile::TempDir::new().unwrap();
        let toml = dir.path().join("Cargo.toml");
        fs::write(&toml, include_str!("../../crates/webui-desktop/Cargo.toml")).unwrap();

        assert!(
            update_crate_dep_versions(&toml, "0.0.30", RunMode::Write)
                .unwrap()
                .matched
        );
        let content = fs::read_to_string(&toml).unwrap();
        assert!(
            content.contains(r#"microsoft-webui-test-utils = { path = "../webui-test-utils" }"#)
        );
        assert!(content.contains(r#""/assets/ipc/**","#));
        assert!(!content.contains(r#""tests/fixtures/native-ipc/**""#));
        assert!(content.contains(
            r#"microsoft-webui-handler = { path = "../webui-handler", version = "0.0.30" }"#
        ));
    }

    #[test]
    fn test_update_dotnet_version() {
        let dir = tempfile::TempDir::new().unwrap();
        let dotnet_dir = dir.path().join("dotnet");
        fs::create_dir_all(&dotnet_dir).unwrap();
        let props = dotnet_dir.join("Directory.Build.props");
        fs::write(
            &props,
            "<Project>\n  <PropertyGroup>\n    <Version>0.0.1</Version>\n  </PropertyGroup>\n</Project>\n",
        )
        .unwrap();

        let changed = update_dotnet_version(&props, "1.2.3", RunMode::Write)
            .unwrap()
            .matched;
        assert!(changed);

        let content = fs::read_to_string(&props).unwrap();
        assert!(content.contains("<Version>1.2.3</Version>"));
        assert!(!content.contains("<Version>0.0.1</Version>"));
    }

    #[test]
    fn test_update_dotnet_version_missing_dir() {
        let dir = tempfile::TempDir::new().unwrap();
        // File doesn't exist — should error
        let result = update_dotnet_version(&dir.path().join("nope.props"), "1.0.0", RunMode::Write);
        assert!(result.is_err());
    }

    #[test]
    fn test_update_pyproject_version_replaces_dynamic_version() {
        let dir = tempfile::TempDir::new().unwrap();
        let pyproject = dir.path().join("pyproject.toml");
        fs::write(
            &pyproject,
            "[build-system]\nrequires = []\n\n[project]\nname = \"test\"\ndynamic = [\"version\"]\n",
        )
        .unwrap();

        assert!(
            update_pyproject_version(&pyproject, "1.2.3.post4", RunMode::Write)
                .unwrap()
                .matched
        );

        let content = fs::read_to_string(&pyproject).unwrap();
        assert!(content.contains("version = \"1.2.3.post4\""));
        assert!(!content.contains("dynamic = [\"version\"]"));
    }

    #[test]
    fn bumps_the_go_binding_with_the_workspace_release_version() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        fs::create_dir(root.join("go")).unwrap();
        fs::write(
            root.join("go/version.go"),
            "// Keep package release identity aligned.\npackage webui\n\nconst Version = \"3.1.2\"\n",
        )
        .unwrap();
        let target = discover_targets(root)
            .into_iter()
            .find(|target| target.path.ends_with("go/version.go"))
            .unwrap();
        let versions = VersionValues::new(ReleaseVersion::parse("3.1.3-hotfix.1").unwrap());
        assert!(
            execute_update(&target, &versions, RunMode::Write)
                .unwrap()
                .matched
        );
        let content = fs::read_to_string(root.join("go/version.go")).unwrap();
        assert!(content.contains("const Version = \"3.1.3-hotfix.1\""));
        assert!(content.starts_with("// Keep package release identity aligned."));
        fs::write(root.join("go/version.go"), "package webui\n").unwrap();
        assert!(apply_update(execute_update(&target, &versions, RunMode::Write), &target).is_err());
    }

    #[test]
    fn bumps_dart_pubspec_and_sdk_version_with_hotfix_and_idempotency() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        fs::create_dir_all(root.join("dart/lib/src")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = []\n\n[workspace.package]\nversion = \"3.5.0\"\n",
        )
        .unwrap();
        fs::write(
            root.join("dart/pubspec.yaml"),
            "name: microsoft_webui\nversion: 3.5.0\ndependencies:\n  foo:\n    version: ^1.0.0\n",
        )
        .unwrap();
        fs::write(
            root.join("dart/lib/src/version.dart"),
            "// Copyright (c) Microsoft Corporation.\n// Licensed under the MIT license.\n\nconst String webuiSdkVersion = '3.5.0';\n",
        )
        .unwrap();

        let updated = update_workspace(root, "3.6.0-hotfix.2").unwrap();
        assert_eq!(updated.len(), 3);
        let pubspec = fs::read_to_string(root.join("dart/pubspec.yaml")).unwrap();
        assert!(pubspec.contains("\nversion: 3.6.0+hotfix.2\n"));
        // Nested indented `version:` keys must not be touched.
        assert!(pubspec.contains("    version: ^1.0.0\n"));
        let dart_ver = fs::read_to_string(root.join("dart/lib/src/version.dart")).unwrap();
        assert!(dart_ver.contains("const String webuiSdkVersion = '3.6.0-hotfix.2';"));

        // Re-running the same version must succeed idempotently (`Ok(true)`).
        let idempotent = update_workspace(root, "3.6.0-hotfix.2").unwrap();
        assert!(idempotent.iter().any(|p| p.ends_with("dart/pubspec.yaml")));
        assert!(idempotent
            .iter()
            .any(|p| p.ends_with("dart/lib/src/version.dart")));

        // Missing column-0 `version:` in pubspec must fail closed (`required: true`).
        fs::write(root.join("dart/pubspec.yaml"), "name: microsoft_webui\n").unwrap();
        assert!(update_workspace(root, "3.6.1").is_err());
    }

    #[test]
    fn test_update_workspace_maps_python_hotfix_version() {
        let dir = tempfile::TempDir::new().unwrap();
        let python_root = dir.path().join("crates").join("webui-python");
        let press_root = dir.path().join("packages").join("webui-press");
        let npm_root = dir.path().join("packages").join("webui-delivery");
        fs::create_dir_all(python_root.join("src")).unwrap();
        fs::create_dir_all(&press_root).unwrap();
        fs::create_dir_all(&npm_root).unwrap();
        fs::write(
            dir.path().join("Cargo.toml"),
            "[workspace]\nmembers = []\n\n[workspace.package]\nversion = \"1.2.3\"\n",
        )
        .unwrap();
        fs::write(
            python_root.join("pyproject.toml"),
            "[project]\nname = \"test\"\nversion = \"1.2.3\"\n",
        )
        .unwrap();
        fs::write(
            python_root.join("Cargo.toml"),
            "[package]\nname = \"microsoft-webui-python\"\nversion = \"1.2.3\"\n\n[dependencies]\n\
             microsoft-webui-handler = { path = \"../webui-handler\", version = \"1.2.3\" }\n",
        )
        .unwrap();
        fs::write(
            python_root.join("src").join("version.rs"),
            "pub(crate) const PYTHON_PACKAGE_VERSION: &str = \"1.2.3\";\n",
        )
        .unwrap();
        fs::write(
            press_root.join("package.json"),
            r#"{"name":"@microsoft/webui-press","version":"1.2.3","publishConfig":{"tag":"latest"}}"#,
        )
        .unwrap();
        fs::write(
            npm_root.join("package.json"),
            r#"{"name":"@microsoft/webui-delivery","version":"1.2.3","publishConfig":{"tag":"latest"}}"#,
        )
        .unwrap();

        let updated = update_workspace(dir.path(), "1.2.3-hotfix.4").unwrap();

        assert_eq!(updated.len(), 6);
        assert!(fs::read_to_string(dir.path().join("Cargo.toml"))
            .unwrap()
            .contains("version = \"1.2.3-hotfix.4\""));
        let python_cargo = fs::read_to_string(python_root.join("Cargo.toml")).unwrap();
        assert!(python_cargo.contains("version = \"1.2.3-post.4\""));
        assert!(python_cargo.contains(r#"version = "=1.2.3-hotfix.4""#));
        assert!(fs::read_to_string(python_root.join("pyproject.toml"))
            .unwrap()
            .contains("version = \"1.2.3.post4\""));
        assert!(
            fs::read_to_string(python_root.join("src").join("version.rs"))
                .unwrap()
                .contains("PYTHON_PACKAGE_VERSION: &str = \"1.2.3.post4\"")
        );
        let npm: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(npm_root.join("package.json")).unwrap())
                .unwrap();
        assert_eq!(npm["version"], "1.2.3-hotfix.4");
        assert_eq!(npm["publishConfig"]["tag"], "hotfix-1.2.3");
        let press_npm: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(press_root.join("package.json")).unwrap())
                .unwrap();
        assert_eq!(press_npm["version"], "1.2.3-hotfix.4");
        assert_eq!(press_npm["publishConfig"]["tag"], "hotfix-1.2.3");
        assert_eq!(
            python_package_version(dir.path(), "1.2.3-hotfix.4"),
            Ok("1.2.3.post4".to_string())
        );
    }

    #[test]
    fn public_npm_packages_follow_release_dist_tag_policy() {
        let root = crate::util::workspace_root().unwrap();
        let release = ReleaseVersion::parse(&read_version().unwrap()).unwrap();
        let expected_tag = release.npm_dist_tag();
        for path in find_package_jsons(&root) {
            let content = fs::read_to_string(&path).unwrap();
            let package: serde_json::Value = serde_json::from_str(&content).unwrap();
            let is_public = package["name"]
                .as_str()
                .is_some_and(|name| name.starts_with("@microsoft/webui"))
                && package["private"].as_bool() != Some(true);
            if is_public {
                assert_eq!(
                    package["publishConfig"]["tag"],
                    expected_tag,
                    "{} must use the dist-tag for the current release",
                    path.display()
                );
            }
        }
    }

    #[test]
    fn test_python_package_version_rejects_mismatched_metadata() {
        let dir = tempfile::TempDir::new().unwrap();
        let python_root = dir.path().join("crates").join("webui-python");
        fs::create_dir_all(python_root.join("src")).unwrap();
        fs::write(
            python_root.join("pyproject.toml"),
            "[project]\nversion = \"1.2.3\"\n",
        )
        .unwrap();
        fs::write(
            python_root.join("Cargo.toml"),
            "[package]\nversion = \"1.2.3-post.1\"\n",
        )
        .unwrap();
        fs::write(
            python_root.join("src").join("version.rs"),
            "pub(crate) const PYTHON_PACKAGE_VERSION: &str = \"1.2.3\";\n",
        )
        .unwrap();

        let error = python_package_version(dir.path(), "1.2.3-hotfix.1").unwrap_err();
        assert!(error.contains("run `cargo xtask version 1.2.3-hotfix.1`"));
    }

    #[test]
    fn check_workspace_detects_drift_across_bindings_without_mutating_files() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("dart/lib/src")).unwrap();
        fs::create_dir_all(root.join("go")).unwrap();
        fs::create_dir_all(root.join("dotnet")).unwrap();
        fs::create_dir_all(root.join("crates/webui-python/src")).unwrap();
        fs::create_dir_all(root.join("packages/webui-delivery")).unwrap();

        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\r\nmembers = []\r\n\r\n[workspace.package]\r\nversion = \"3.5.1\"\r\n",
        )
        .unwrap();
        fs::write(
            root.join("Cargo.lock"),
            "[[package]]\r\nname = \"microsoft-webui\"\r\nversion = \"3.5.1\"\r\n",
        )
        .unwrap();
        fs::write(
            root.join("dart/pubspec.yaml"),
            "name: microsoft_webui\r\nversion: 3.5.1\r\n",
        )
        .unwrap();
        fs::write(
            root.join("dart/lib/src/version.dart"),
            "const String webuiSdkVersion = '3.5.1';\r\n",
        )
        .unwrap();
        fs::write(
            root.join("go/version.go"),
            "package webui\n\nconst Version = \"3.5.1\"\n",
        )
        .unwrap();
        fs::write(
            root.join("dotnet/Directory.Build.props"),
            "<Project><PropertyGroup><Version>3.5.1</Version></PropertyGroup></Project>\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/webui-python/pyproject.toml"),
            "[project]\nname = \"microsoft-webui\"\nversion = \"3.5.1\"\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/webui-python/Cargo.toml"),
            "[package]\nname = \"microsoft-webui-python\"\nversion = \"3.5.1\"\n\n[dependencies]\nmicrosoft-webui-handler = { path = \"../webui-handler\", version = \"3.5.1\" }\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/webui-python/src/version.rs"),
            "pub(crate) const PYTHON_PACKAGE_VERSION: &str = \"3.5.1\";\n",
        )
        .unwrap();
        fs::write(
            root.join("packages/webui-delivery/package.json"),
            r#"{"name":"@microsoft/webui-delivery","version":"3.5.1","publishConfig":{"tag":"latest"}}"#,
        )
        .unwrap();

        // Synchronized workspace (including CRLF files) passes check_workspace cleanly.
        assert_eq!(check_workspace(root), Ok("3.5.1".to_string()));

        // Introduce version drift in Dart files; check_workspace must list both without modifying them.
        let stale_pubspec = "name: microsoft_webui\r\nversion: 3.5.0\r\n";
        let stale_dart_ver = "const String webuiSdkVersion = '3.5.0';\r\n";
        fs::write(root.join("dart/pubspec.yaml"), stale_pubspec).unwrap();
        fs::write(root.join("dart/lib/src/version.dart"), stale_dart_ver).unwrap();

        let err = check_workspace(root).unwrap_err();
        assert!(err.contains("dart/pubspec.yaml"), "unexpected error: {err}");
        assert!(
            err.contains("dart/lib/src/version.dart"),
            "unexpected error: {err}"
        );
        assert!(
            err.contains("run `cargo xtask version 3.5.1`"),
            "unexpected error: {err}"
        );
        assert_eq!(
            fs::read_to_string(root.join("dart/pubspec.yaml")).unwrap(),
            stale_pubspec
        );
        assert_eq!(
            fs::read_to_string(root.join("dart/lib/src/version.dart")).unwrap(),
            stale_dart_ver
        );

        // Hotfix bump synchronizes every ecosystem format (+hotfix.N, .postN, -post.N, hotfix-X.Y.Z).
        update_workspace(root, "3.5.1-hotfix.2").unwrap();
        assert_eq!(check_workspace(root), Ok("3.5.1-hotfix.2".to_string()));
    }

    #[test]
    fn update_workspace_aborts_without_partial_writes_when_later_target_fails() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("dart/lib/src")).unwrap();
        fs::create_dir_all(root.join("packages/broken")).unwrap();

        let initial_cargo_toml =
            "[workspace]\nmembers = []\n\n[workspace.package]\nversion = \"3.5.1\"\n";
        let initial_cargo_lock = "[[package]]\nname = \"microsoft-webui\"\nversion = \"3.5.1\"\n";
        let initial_pubspec = "name: microsoft_webui\nversion: 3.5.1\n";
        let initial_dart_version = "const String webuiSdkVersion = '3.5.1';\n";
        let malformed_package_json = "{ malformed json";

        fs::write(root.join("Cargo.toml"), initial_cargo_toml).unwrap();
        fs::write(root.join("Cargo.lock"), initial_cargo_lock).unwrap();
        fs::write(root.join("dart/pubspec.yaml"), initial_pubspec).unwrap();
        fs::write(root.join("dart/lib/src/version.dart"), initial_dart_version).unwrap();
        fs::write(
            root.join("packages/broken/package.json"),
            malformed_package_json,
        )
        .unwrap();

        let err = update_workspace(root, "3.6.0").unwrap_err();
        assert!(
            err.contains("package.json"),
            "expected failure on malformed package.json, got: {err}"
        );

        // Earlier targets discovered before packages/**/package.json must remain untouched.
        assert_eq!(
            fs::read_to_string(root.join("Cargo.toml")).unwrap(),
            initial_cargo_toml
        );
        assert_eq!(
            fs::read_to_string(root.join("Cargo.lock")).unwrap(),
            initial_cargo_lock
        );
        assert_eq!(
            fs::read_to_string(root.join("dart/pubspec.yaml")).unwrap(),
            initial_pubspec
        );
        assert_eq!(
            fs::read_to_string(root.join("dart/lib/src/version.dart")).unwrap(),
            initial_dart_version
        );
    }
}
