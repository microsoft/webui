// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Resolve scan targets (catalog roots, exported entry scripts, wildcard and
//! folder export directories, and `#subpath` package `imports`) for npm
//! `--components` packages without traversing unrelated dev/test/config files
//! in workspace packages.

use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value};

use super::{
    is_executable_script_path, is_html_path, join_relative_specifier, resolve_relative_script,
    resolves_to_declaration_only, strip_specifier_query_and_hash, PendingScript, ScanFilter,
    ScanRoot,
};

fn join_package_path(pkg_root: &Path, rel: &str) -> PathBuf {
    join_relative_specifier(pkg_root, rel)
}

/// Package containment boundary and optional `"imports"` alias map.
pub(super) struct PackageScope {
    pub(super) root: PathBuf,
    pub(super) imports: Option<Map<String, Value>>,
}

/// Output collections populated while resolving npm `--components` packages.
pub(super) struct PackageTargetCollector<'a> {
    pub(super) scan_roots: &'a mut Vec<ScanRoot>,
    pub(super) pending_scripts: &'a mut Vec<PendingScript>,
    pub(super) boundary_roots: &'a mut Vec<PathBuf>,
    pub(super) packages: &'a mut Vec<PackageScope>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TargetOutcome {
    Collected,
    NonScript,
    Missing,
}

/// Populate scan roots, entry scripts, and containment boundaries for one
/// resolved npm `--components` package.
///
/// Returns `None` if package metadata contains invalid, boundary-escaping, or
/// missing declared runtime entry paths so callers fail closed.
pub(super) fn collect_package_targets(
    pkg: &webui_discovery::ResolvedPackageRoots,
    out: &mut PackageTargetCollector<'_>,
) -> Option<()> {
    let pkg_root = &pkg.package_root;
    let manifest = pkg.manifest.as_object()?;
    let pkg_idx = out.packages.len();
    let imports = match manifest.get("imports") {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => Some(map.clone()),
        Some(_) => return None,
    };
    out.packages.push(PackageScope {
        root: pkg_root.clone(),
        imports,
    });
    out.boundary_roots.push(pkg_root.clone());

    for catalog_root in &pkg.catalog_roots {
        let canonical = fs::canonicalize(catalog_root).ok()?;
        if !canonical.starts_with(pkg_root) || !canonical.is_dir() {
            return None;
        }
        out.scan_roots.push(ScanRoot {
            dir: canonical,
            boundary: pkg_root.clone(),
            origin_package: Some(pkg_idx),
            skip_dist: false,
            filter: ScanFilter::Discoverable,
        });
    }

    // Node treats a top-level `"exports": null` the same as an absent field.
    let exports = manifest.get("exports").filter(|v| !v.is_null());
    if let Some(exports) = exports {
        collect_exports_targets(pkg_root, pkg_idx, exports, out)?;
        collect_legacy_entry_scripts(pkg_root, pkg_idx, manifest, false, out)?;
    } else {
        // Without an `exports` map, any runtime file under the package root can
        // be imported by consumers; scan the full package root (including `dist`)
        // AND explicitly declared legacy entries (even if dev-named).
        out.scan_roots.push(ScanRoot {
            dir: pkg_root.clone(),
            boundary: pkg_root.clone(),
            origin_package: Some(pkg_idx),
            skip_dist: false,
            filter: ScanFilter::Discoverable,
        });
        collect_legacy_entry_scripts(pkg_root, pkg_idx, manifest, true, out)?;
    }
    Some(())
}

/// Resolve a `#subpath` import against a package's `"imports"` map.
///
/// Returns `None` if the specifier has no matching entry, escapes the package
/// boundary, or maps to a missing runtime script target.
pub(super) fn resolve_subpath_import(
    pkg_root: &Path,
    imports_map: &Map<String, Value>,
    origin_package: Option<usize>,
    specifier: &str,
    pending_scripts: &mut Vec<PendingScript>,
) -> Option<()> {
    let clean = strip_specifier_query_and_hash(specifier);
    let (target_value, matched_subpath) = match_imports_key(imports_map, clean)?;
    let mut stack = vec![target_value];
    let mut resolved_any = false;
    let mut saw_missing = false;

    while let Some(node) = stack.pop() {
        match node {
            Value::Null => {}
            Value::String(raw) => {
                let substituted = substitute_wildcard(raw, matched_subpath);
                let target = strip_specifier_query_and_hash(&substituted);
                if target.starts_with("./") {
                    match queue_concrete_package_script(
                        pkg_root,
                        origin_package,
                        target,
                        false,
                        pending_scripts,
                    )? {
                        TargetOutcome::Collected | TargetOutcome::NonScript => {
                            resolved_any = true;
                        }
                        TargetOutcome::Missing => {
                            saw_missing = true;
                        }
                    }
                } else if !target.starts_with('/') && !target.starts_with('.') && !target.is_empty()
                {
                    // Bare package target inside `imports` (e.g. `"#dep": "pkg"`):
                    // outside the local/component package boundary.
                    resolved_any = true;
                } else {
                    return None;
                }
            }
            Value::Array(items) => {
                for item in items.iter().rev() {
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

    if saw_missing && !resolved_any {
        return None;
    }
    resolved_any.then_some(())
}

fn match_imports_key<'a>(
    imports_map: &'a Map<String, Value>,
    specifier: &'a str,
) -> Option<(&'a Value, &'a str)> {
    if let Some(exact) = imports_map.get(specifier) {
        return Some((exact, ""));
    }
    let mut best: Option<(usize, usize, &'a Value, &'a str)> = None;
    for (key, value) in imports_map {
        let Some((prefix, suffix)) = key.split_once('*') else {
            continue;
        };
        if suffix.contains('*') {
            continue;
        }
        if specifier.len() < prefix.len() + suffix.len()
            || !specifier.starts_with(prefix)
            || !specifier.ends_with(suffix)
        {
            continue;
        }
        let sub = &specifier[prefix.len()..specifier.len() - suffix.len()];
        let replace = match best {
            None => true,
            Some((best_pre, best_suf, _, _)) => {
                prefix.len() > best_pre || (prefix.len() == best_pre && suffix.len() > best_suf)
            }
        };
        if replace {
            best = Some((prefix.len(), suffix.len(), value, sub));
        }
    }
    best.map(|(_, _, val, sub)| (val, sub))
}

fn substitute_wildcard(template: &str, matched: &str) -> String {
    if !template.contains('*') {
        return template.to_owned();
    }
    template.replace('*', matched)
}

fn collect_exports_targets(
    pkg_root: &Path,
    pkg_idx: usize,
    exports: &Value,
    out: &mut PackageTargetCollector<'_>,
) -> Option<()> {
    let mut stack = vec![exports];
    while let Some(node) = stack.pop() {
        match node {
            Value::Null => {}
            Value::String(target) => {
                add_export_target(pkg_root, pkg_idx, target, true, out)?;
            }
            Value::Array(items) => {
                collect_export_fallback_array(pkg_root, pkg_idx, items, out)?;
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

fn collect_export_fallback_array(
    pkg_root: &Path,
    pkg_idx: usize,
    items: &[Value],
    out: &mut PackageTargetCollector<'_>,
) -> Option<()> {
    let mut stack: Vec<&Value> = items.iter().rev().collect();
    let mut any_resolved = false;
    let mut any_missing = false;

    while let Some(node) = stack.pop() {
        match node {
            Value::Null => {}
            Value::String(target) => {
                match add_export_target(pkg_root, pkg_idx, target, false, out)? {
                    TargetOutcome::Collected | TargetOutcome::NonScript => {
                        any_resolved = true;
                    }
                    TargetOutcome::Missing => {
                        any_missing = true;
                    }
                }
            }
            Value::Array(nested) => {
                for item in nested.iter().rev() {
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
    if any_missing && !any_resolved {
        return None;
    }
    Some(())
}

fn collect_legacy_entry_scripts(
    pkg_root: &Path,
    pkg_idx: usize,
    manifest: &Map<String, Value>,
    require_existing: bool,
    out: &mut PackageTargetCollector<'_>,
) -> Option<()> {
    for field in ["main", "module"] {
        if let Some(Value::String(entry)) = manifest.get(field) {
            add_manifest_entry_script(pkg_root, pkg_idx, entry, require_existing, out)?;
        }
    }
    match manifest.get("browser") {
        Some(Value::String(entry)) => {
            add_manifest_entry_script(pkg_root, pkg_idx, entry, require_existing, out)?;
        }
        Some(Value::Object(map)) => {
            for value in map.values() {
                if let Value::String(entry) = value {
                    if entry.starts_with("./") || entry.starts_with("../") {
                        add_manifest_entry_script(pkg_root, pkg_idx, entry, require_existing, out)?;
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
    pkg_idx: usize,
    raw_target: &str,
    require_existing: bool,
    out: &mut PackageTargetCollector<'_>,
) -> Option<TargetOutcome> {
    let clean = strip_specifier_query_and_hash(raw_target);
    if !clean.starts_with("./") || !is_safe_package_relative_path(clean) {
        return None;
    }
    if clean.ends_with('/') {
        add_package_dir_root(
            pkg_root,
            pkg_idx,
            join_package_path(pkg_root, clean),
            ScanFilter::AllExecutable,
            out,
        )?;
        return Some(TargetOutcome::Collected);
    }
    if let Some((prefix, _)) = clean.split_once('*') {
        let pattern = clean.strip_prefix("./").unwrap_or(clean);
        if !wildcard_pattern_can_match_script(pattern) {
            return Some(TargetOutcome::NonScript);
        }
        let dir = if prefix.ends_with('/') {
            join_package_path(pkg_root, prefix)
        } else {
            join_package_path(pkg_root, prefix).parent()?.to_path_buf()
        };
        add_package_dir_root(
            pkg_root,
            pkg_idx,
            dir,
            ScanFilter::Wildcard(pattern.to_owned()),
            out,
        )?;
        return Some(TargetOutcome::Collected);
    }
    queue_concrete_package_script(
        pkg_root,
        Some(pkg_idx),
        clean,
        require_existing,
        out.pending_scripts,
    )
}

fn queue_concrete_package_script(
    pkg_root: &Path,
    origin_package: Option<usize>,
    clean_target: &str,
    require_existing: bool,
    pending_scripts: &mut Vec<PendingScript>,
) -> Option<TargetOutcome> {
    if !is_safe_package_relative_path(clean_target) {
        return None;
    }
    let candidate = join_package_path(pkg_root, clean_target);
    if is_executable_script_path(&candidate) {
        return match fs::symlink_metadata(&candidate) {
            Err(err) if err.kind() == ErrorKind::NotFound => {
                if let Some(resolved) = resolve_relative_script(pkg_root, clean_target) {
                    let canonical = fs::canonicalize(&resolved).ok()?;
                    if !canonical.starts_with(pkg_root) || !canonical.is_file() {
                        return None;
                    }
                    pending_scripts.push(PendingScript::new(resolved, origin_package));
                    return Some(TargetOutcome::Collected);
                }
                if resolves_to_declaration_only(&candidate) {
                    return Some(TargetOutcome::NonScript);
                }
                if require_existing {
                    None
                } else {
                    Some(TargetOutcome::Missing)
                }
            }
            Err(_) => None,
            Ok(_) => {
                let canonical = fs::canonicalize(&candidate).ok()?;
                if !canonical.starts_with(pkg_root) || !canonical.is_file() {
                    return None;
                }
                pending_scripts.push(PendingScript::new(candidate, origin_package));
                Some(TargetOutcome::Collected)
            }
        };
    }

    if candidate.extension().is_none() {
        return queue_extensionless_package_target(
            pkg_root,
            origin_package,
            clean_target,
            require_existing,
            pending_scripts,
        );
    }

    if is_html_path(&candidate) {
        return Some(TargetOutcome::NonScript);
    }
    Some(TargetOutcome::NonScript)
}

fn queue_extensionless_package_target(
    pkg_root: &Path,
    origin_package: Option<usize>,
    clean_target: &str,
    require_existing: bool,
    pending_scripts: &mut Vec<PendingScript>,
) -> Option<TargetOutcome> {
    let candidate = join_package_path(pkg_root, clean_target);
    match fs::symlink_metadata(&candidate) {
        Ok(_) => {
            let canonical = fs::canonicalize(&candidate).ok()?;
            if !canonical.starts_with(pkg_root) {
                return None;
            }
            if canonical.is_file() {
                pending_scripts.push(PendingScript::new(candidate, origin_package));
                return Some(TargetOutcome::Collected);
            }
            if canonical.is_dir() {
                if let Some(resolved) = resolve_relative_script(pkg_root, clean_target) {
                    let canonical_entry = fs::canonicalize(&resolved).ok()?;
                    if !canonical_entry.starts_with(pkg_root) {
                        return None;
                    }
                    pending_scripts.push(PendingScript::new(resolved, origin_package));
                    return Some(TargetOutcome::Collected);
                }
                if resolves_to_declaration_only(&candidate) {
                    return Some(TargetOutcome::NonScript);
                }
                return if require_existing {
                    None
                } else {
                    Some(TargetOutcome::Missing)
                };
            }
            None
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            if let Some(resolved) = resolve_relative_script(pkg_root, clean_target) {
                let canonical = fs::canonicalize(&resolved).ok()?;
                if !canonical.starts_with(pkg_root) {
                    return None;
                }
                pending_scripts.push(PendingScript::new(resolved, origin_package));
                return Some(TargetOutcome::Collected);
            }
            if resolves_to_declaration_only(&candidate) {
                return Some(TargetOutcome::NonScript);
            }
            if require_existing {
                None
            } else {
                Some(TargetOutcome::Missing)
            }
        }
        Err(_) => None,
    }
}

fn add_package_dir_root(
    pkg_root: &Path,
    pkg_idx: usize,
    dir: PathBuf,
    filter: ScanFilter,
    out: &mut PackageTargetCollector<'_>,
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
                out.scan_roots.push(ScanRoot {
                    dir: canonical,
                    boundary: pkg_root.to_path_buf(),
                    origin_package: Some(pkg_idx),
                    skip_dist: false,
                    filter,
                });
            }
            Some(())
        }
    }
}

fn add_manifest_entry_script(
    pkg_root: &Path,
    pkg_idx: usize,
    raw_entry: &str,
    require_existing: bool,
    out: &mut PackageTargetCollector<'_>,
) -> Option<()> {
    let clean = strip_specifier_query_and_hash(raw_entry).trim();
    if clean.is_empty() || !is_safe_package_relative_path(clean) {
        return None;
    }
    let candidate = join_package_path(pkg_root, clean);
    if candidate.extension().is_none() && fs::symlink_metadata(&candidate).is_ok() {
        let canonical = fs::canonicalize(&candidate).ok()?;
        if !canonical.starts_with(pkg_root) {
            return None;
        }
        if canonical.is_dir() {
            // Legacy `main: "./dist"` can resolve to `./dist/index.js` or expose a directory.
            if let Some(resolved) = resolve_relative_script(pkg_root, clean) {
                let canonical_entry = fs::canonicalize(&resolved).ok()?;
                if !canonical_entry.starts_with(pkg_root) {
                    return None;
                }
                out.pending_scripts
                    .push(PendingScript::new(resolved, Some(pkg_idx)));
                return Some(());
            }
            return (!require_existing).then_some(());
        }
        if canonical.is_file() {
            out.pending_scripts
                .push(PendingScript::new(candidate, Some(pkg_idx)));
            return Some(());
        }
        return None;
    }
    queue_concrete_package_script(
        pkg_root,
        Some(pkg_idx),
        clean,
        require_existing,
        out.pending_scripts,
    )
    .map(|_| ())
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

/// Returns `true` unless the wildcard pattern's literal extension suffix
/// provably matches only non-script assets (such as `.css`, `.json`, or `.d.ts`).
///
/// Patterns containing wildcards inside the final extension (such as
/// `dist/*/index.*`) return `true` conservatively so executable runtime targets
/// are never skipped.
fn wildcard_pattern_can_match_script(pattern: &str) -> bool {
    let final_segment = pattern.rsplit('/').next().unwrap_or(pattern);
    let literal_tail = match final_segment.rfind('*') {
        Some(idx) => &final_segment[idx + 1..],
        None => final_segment,
    };
    if literal_tail.is_empty() || !literal_tail.contains('.') {
        return true;
    }
    let mut probe = String::with_capacity(1 + literal_tail.len());
    probe.push('x');
    probe.push_str(literal_tail);
    is_executable_script_path(Path::new(&probe))
}

/// Iterative, zero-regex `*`-glob matcher used to filter wildcard `exports`
/// targets against `/`-normalized package-relative paths.
pub(super) fn wildcard_matches(pattern: &str, text: &str) -> bool {
    let p = pattern.as_bytes();
    let t = text.as_bytes();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && p[pi] == b'*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            star_ti += 1;
            ti = star_ti;
            pi = sp + 1;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}
