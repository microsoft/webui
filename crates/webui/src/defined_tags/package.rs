// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Resolve scan targets (catalog roots, exported entry scripts, and wildcard
//! export directories) for npm `--components` packages without traversing
//! unrelated dev/test/config files in workspace packages.

use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use super::{is_executable_script_path, resolve_relative_script, ScanRoot};

/// Populate scan roots, entry scripts, and containment boundaries for one
/// resolved npm `--components` package.
///
/// Returns `None` if package metadata contains invalid or boundary-escaping
/// paths so callers fail closed.
pub(super) fn collect_package_targets(
    pkg: &webui_discovery::ResolvedPackageRoots,
    scan_roots: &mut Vec<ScanRoot>,
    pending_scripts: &mut Vec<PathBuf>,
    boundary_roots: &mut Vec<PathBuf>,
) -> Option<()> {
    let pkg_root = &pkg.package_root;
    boundary_roots.push(pkg_root.clone());

    for catalog_root in &pkg.catalog_roots {
        let canonical = fs::canonicalize(catalog_root).ok()?;
        if !canonical.starts_with(pkg_root) || !canonical.is_dir() {
            return None;
        }
        scan_roots.push(ScanRoot {
            dir: canonical,
            boundary: pkg_root.clone(),
            skip_dist: false,
        });
    }

    let manifest = pkg.manifest.as_object()?;
    if let Some(exports) = manifest.get("exports") {
        collect_exports_targets(pkg_root, exports, scan_roots, pending_scripts)?;
        collect_legacy_entry_scripts(pkg_root, manifest, pending_scripts)?;
    } else {
        // Without an `exports` map, any runtime file under the package root can
        // be imported by consumers; scan the full package root (including `dist`).
        scan_roots.push(ScanRoot {
            dir: pkg_root.clone(),
            boundary: pkg_root.clone(),
            skip_dist: false,
        });
    }
    Some(())
}

fn collect_exports_targets(
    pkg_root: &Path,
    exports: &Value,
    scan_roots: &mut Vec<ScanRoot>,
    pending_scripts: &mut Vec<PathBuf>,
) -> Option<()> {
    let mut stack = vec![exports];
    while let Some(node) = stack.pop() {
        match node {
            Value::Null => {}
            Value::String(target) => {
                add_export_target(pkg_root, target, scan_roots, pending_scripts)?;
            }
            Value::Array(items) => {
                for item in items {
                    stack.push(item);
                }
            }
            Value::Object(map) => {
                for (key, value) in map {
                    if key == "types" {
                        continue;
                    }
                    stack.push(value);
                }
            }
            Value::Bool(_) | Value::Number(_) => return None,
        }
    }
    Some(())
}

fn collect_legacy_entry_scripts(
    pkg_root: &Path,
    manifest: &serde_json::Map<String, Value>,
    pending_scripts: &mut Vec<PathBuf>,
) -> Option<()> {
    for field in ["main", "module"] {
        if let Some(Value::String(entry)) = manifest.get(field) {
            add_manifest_entry_script(pkg_root, entry, pending_scripts)?;
        }
    }
    match manifest.get("browser") {
        Some(Value::String(entry)) => {
            add_manifest_entry_script(pkg_root, entry, pending_scripts)?;
        }
        Some(Value::Object(map)) => {
            for value in map.values() {
                if let Value::String(entry) = value {
                    if entry.starts_with("./") || entry.starts_with("../") {
                        add_manifest_entry_script(pkg_root, entry, pending_scripts)?;
                    }
                }
            }
        }
        _ => {}
    }
    Some(())
}

fn add_export_target(
    pkg_root: &Path,
    target: &str,
    scan_roots: &mut Vec<ScanRoot>,
    pending_scripts: &mut Vec<PathBuf>,
) -> Option<()> {
    if !target.starts_with("./") || !is_safe_package_relative_path(target) {
        return None;
    }
    if target.ends_with('/') {
        return add_package_dir_root(pkg_root, pkg_root.join(target), scan_roots);
    }
    if let Some((prefix, rest)) = target.split_once('*') {
        if !wildcard_suffix_can_match_script(rest) {
            return Some(());
        }
        let dir = if prefix.ends_with('/') {
            pkg_root.join(prefix)
        } else {
            pkg_root.join(prefix).parent()?.to_path_buf()
        };
        return add_package_dir_root(pkg_root, dir, scan_roots);
    }
    let candidate = pkg_root.join(target);
    if !is_executable_script_path(&candidate) {
        if candidate.extension().is_none() {
            if candidate.is_dir() {
                return add_package_dir_root(pkg_root, candidate, scan_roots);
            }
            return add_manifest_entry_script(pkg_root, target, pending_scripts);
        }
        return Some(());
    }
    match fs::symlink_metadata(&candidate) {
        Err(err) if err.kind() == ErrorKind::NotFound => Some(()),
        Err(_) => None,
        Ok(_) => {
            let canonical = fs::canonicalize(&candidate).ok()?;
            if !canonical.starts_with(pkg_root) {
                return None;
            }
            if canonical.is_file() && is_executable_script_path(&canonical) {
                pending_scripts.push(canonical);
            }
            Some(())
        }
    }
}

fn add_package_dir_root(
    pkg_root: &Path,
    dir: PathBuf,
    scan_roots: &mut Vec<ScanRoot>,
) -> Option<()> {
    match fs::symlink_metadata(&dir) {
        Err(err) if err.kind() == ErrorKind::NotFound => Some(()),
        Err(_) => None,
        Ok(_) => {
            let canonical = fs::canonicalize(&dir).ok()?;
            if !canonical.starts_with(pkg_root) {
                return None;
            }
            if canonical.is_dir() {
                scan_roots.push(ScanRoot {
                    dir: canonical,
                    boundary: pkg_root.to_path_buf(),
                    skip_dist: false,
                });
            }
            Some(())
        }
    }
}

fn add_manifest_entry_script(
    pkg_root: &Path,
    entry: &str,
    pending_scripts: &mut Vec<PathBuf>,
) -> Option<()> {
    if entry.trim().is_empty() || !is_safe_package_relative_path(entry) {
        return None;
    }
    if let Some(resolved) = resolve_relative_script(pkg_root, entry) {
        let canonical = fs::canonicalize(&resolved).ok()?;
        if !canonical.starts_with(pkg_root) {
            return None;
        }
        pending_scripts.push(canonical);
        return Some(());
    }
    let raw = pkg_root.join(entry);
    match fs::symlink_metadata(&raw) {
        Err(err) if err.kind() == ErrorKind::NotFound => Some(()),
        Err(_) => None,
        Ok(meta) if meta.file_type().is_symlink() => None,
        Ok(_) => Some(()),
    }
}

fn is_safe_package_relative_path(rel: &str) -> bool {
    if rel.contains('\\') || has_encoded_path_separator(rel) {
        return false;
    }
    let path = Path::new(rel);
    if path.is_absolute() {
        return false;
    }
    for comp in path.components() {
        match comp {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return false,
            Component::Normal(seg) if seg == "node_modules" => return false,
            Component::CurDir | Component::Normal(_) => {}
        }
    }
    true
}

fn has_encoded_path_separator(value: &str) -> bool {
    value.as_bytes().windows(3).any(|w| {
        w[0] == b'%'
            && ((w[1] == b'2' && w[2].eq_ignore_ascii_case(&b'f'))
                || (w[1] == b'5' && w[2].eq_ignore_ascii_case(&b'c')))
    })
}

fn wildcard_suffix_can_match_script(suffix: &str) -> bool {
    let trimmed = suffix.trim_start_matches('*');
    if trimmed.is_empty() || !trimmed.contains('.') {
        return true;
    }
    let mut probe = String::with_capacity(1 + trimmed.len());
    probe.push('x');
    probe.push_str(trimmed);
    is_executable_script_path(Path::new(&probe))
}
