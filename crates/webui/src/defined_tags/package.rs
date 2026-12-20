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
    fail_scan, is_executable_script_path, is_html_path, join_relative_specifier,
    resolve_relative_script_candidates, resolves_to_declaration_only,
    strip_specifier_query_and_hash, PendingScript, ScanFilter, ScanRoot,
};

/// Package containment boundary for one resolved npm `--components` package.
pub(super) struct PackageScope {
    pub(super) root: PathBuf,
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

#[derive(Clone, Copy)]
struct TargetPolicy {
    require_existing: bool,
    allow_declaration_only: bool,
}

#[derive(Clone, Copy)]
pub(super) struct SubpathScope<'a> {
    pub(super) imports_pkg_root: &'a Path,
    pub(super) containment_root: &'a Path,
    pub(super) origin_package: Option<usize>,
}

/// Populate scan roots, entry scripts, and containment boundaries for one
/// resolved npm `--components` package.
///
/// Returns `Err(reason)` if package metadata contains invalid, boundary-escaping,
/// or missing declared runtime entry paths so callers fail closed with an
/// actionable diagnostic.
pub(super) fn collect_package_targets(
    pkg: &webui_discovery::ResolvedPackageRoots,
    out: &mut PackageTargetCollector<'_>,
) -> Result<(), String> {
    let pkg_root = &pkg.package_root;
    let manifest = pkg
        .manifest
        .as_object()
        .ok_or_else(|| fail_scan(format!("invalid package.json in '{}'", pkg_root.display())))?;
    let pkg_idx = out.packages.len();
    if let Some(imports) = manifest.get("imports") {
        if !imports.is_null() && !imports.is_object() {
            return Err(fail_scan(format!(
                "invalid `imports` field in '{}'",
                pkg_root.join("package.json").display()
            )));
        }
    }
    out.packages.push(PackageScope {
        root: pkg_root.clone(),
    });
    out.boundary_roots.push(pkg_root.clone());

    for catalog_root in &pkg.catalog_roots {
        let canonical = fs::canonicalize(catalog_root).map_err(|_| {
            fail_scan(format!(
                "cannot resolve component catalog '{}'",
                catalog_root.display()
            ))
        })?;
        if !canonical.starts_with(pkg_root) || !canonical.is_dir() {
            return Err(fail_scan(format!(
                "component catalog '{}' escapes package '{}'",
                catalog_root.display(),
                pkg_root.display()
            )));
        }
        out.scan_roots.push(ScanRoot {
            dir: canonical.clone(),
            lexical_dir: canonical,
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
            lexical_dir: pkg_root.clone(),
            boundary: pkg_root.clone(),
            origin_package: Some(pkg_idx),
            skip_dist: false,
            filter: ScanFilter::Discoverable,
        });
        collect_legacy_entry_scripts(pkg_root, pkg_idx, manifest, true, out)?;
    }
    Ok(())
}

/// Resolve a `#subpath` import against a package's `"imports"` map.
///
/// Returns `Err(reason)` if the specifier has no matching entry, escapes
/// `containment_root`, or maps to a missing runtime script target.
pub(super) fn resolve_subpath_import(
    scope: SubpathScope<'_>,
    imports_map: &Map<String, Value>,
    specifier: &str,
    pending_scripts: &mut Vec<PendingScript>,
) -> Result<(), String> {
    let clean = strip_specifier_query_and_hash(specifier);
    let (target_value, matched_subpath) =
        match_imports_key(imports_map, clean).ok_or_else(|| {
            fail_scan(format!(
                "unresolved `#subpath` import `{specifier}` in '{}'",
                scope.imports_pkg_root.join("package.json").display()
            ))
        })?;
    let mut stack = vec![target_value];
    let mut resolved_any = false;
    let mut saw_missing = false;
    let policy = TargetPolicy {
        require_existing: false,
        allow_declaration_only: false,
    };

    while let Some(node) = stack.pop() {
        match node {
            Value::Null => {}
            Value::String(raw) => {
                let substituted = substitute_wildcard(raw, matched_subpath);
                let target = strip_specifier_query_and_hash(&substituted);
                if target.starts_with("./") {
                    match queue_concrete_package_script(scope, target, policy, pending_scripts)? {
                        TargetOutcome::Collected | TargetOutcome::NonScript => {
                            resolved_any = true;
                        }
                        TargetOutcome::Missing => {
                            saw_missing = true;
                        }
                    }
                } else if !target.starts_with('/') && !target.starts_with('.') && !target.is_empty()
                {
                    // Bare package target inside `imports` (e.g. `"#dep": "pkg"`).
                    resolved_any = true;
                } else {
                    return Err(fail_scan(format!(
                        "invalid `#subpath` target `{target}` for `{specifier}` in '{}'",
                        scope.imports_pkg_root.display()
                    )));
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
            Value::Bool(_) | Value::Number(_) => {
                return Err(fail_scan(format!(
                    "invalid `#subpath` mapping for `{specifier}` in '{}'",
                    scope.imports_pkg_root.display()
                )));
            }
        }
    }

    if (saw_missing && !resolved_any) || !resolved_any {
        return Err(fail_scan(format!(
            "missing target for `#subpath` import `{specifier}` in '{}'",
            scope.imports_pkg_root.display()
        )));
    }
    Ok(())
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
) -> Result<(), String> {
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
            Value::Bool(_) | Value::Number(_) => {
                return Err(fail_scan(format!(
                    "invalid `exports` entry in '{}'",
                    pkg_root.join("package.json").display()
                )));
            }
        }
    }
    Ok(())
}

fn collect_export_fallback_array(
    pkg_root: &Path,
    pkg_idx: usize,
    items: &[Value],
    out: &mut PackageTargetCollector<'_>,
) -> Result<(), String> {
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
            Value::Bool(_) | Value::Number(_) => {
                return Err(fail_scan(format!(
                    "invalid `exports` fallback array in '{}'",
                    pkg_root.join("package.json").display()
                )));
            }
        }
    }
    if any_missing && !any_resolved {
        return Err(fail_scan(format!(
            "missing runtime target in `exports` fallback array in '{}'",
            pkg_root.join("package.json").display()
        )));
    }
    Ok(())
}

fn collect_legacy_entry_scripts(
    pkg_root: &Path,
    pkg_idx: usize,
    manifest: &Map<String, Value>,
    require_existing: bool,
    out: &mut PackageTargetCollector<'_>,
) -> Result<(), String> {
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
    Ok(())
}

fn add_export_target(
    pkg_root: &Path,
    pkg_idx: usize,
    raw_target: &str,
    require_existing: bool,
    out: &mut PackageTargetCollector<'_>,
) -> Result<TargetOutcome, String> {
    let clean = strip_specifier_query_and_hash(raw_target);
    if !clean.starts_with("./") || !is_safe_package_relative_path(clean) {
        return Err(fail_scan(format!(
            "unsafe `exports` target `{raw_target}` in '{}'",
            pkg_root.join("package.json").display()
        )));
    }
    if clean.ends_with('/') {
        add_package_dir_root(
            pkg_root,
            pkg_idx,
            join_package_path(pkg_root, clean),
            ScanFilter::AllExecutable,
            out,
        )?;
        return Ok(TargetOutcome::Collected);
    }
    if let Some((prefix, _)) = clean.split_once('*') {
        let pattern = clean.strip_prefix("./").unwrap_or(clean);
        if !wildcard_pattern_can_match_script(pattern) {
            return Ok(TargetOutcome::NonScript);
        }
        let lexical_dir = if prefix.ends_with('/') {
            join_package_path(pkg_root, prefix)
        } else {
            join_package_path(pkg_root, prefix)
                .parent()
                .ok_or_else(|| {
                    fail_scan(format!(
                        "invalid wildcard `exports` target `{raw_target}` in '{}'",
                        pkg_root.display()
                    ))
                })?
                .to_path_buf()
        };
        add_package_dir_root(
            pkg_root,
            pkg_idx,
            lexical_dir,
            ScanFilter::Wildcard(pattern.to_owned()),
            out,
        )?;
        return Ok(TargetOutcome::Collected);
    }
    queue_concrete_package_script(
        SubpathScope {
            imports_pkg_root: pkg_root,
            containment_root: pkg_root,
            origin_package: Some(pkg_idx),
        },
        clean,
        TargetPolicy {
            require_existing,
            allow_declaration_only: false,
        },
        out.pending_scripts,
    )
}

fn queue_concrete_package_script(
    scope: SubpathScope<'_>,
    clean_target: &str,
    policy: TargetPolicy,
    pending_scripts: &mut Vec<PendingScript>,
) -> Result<TargetOutcome, String> {
    let pkg_root = scope.imports_pkg_root;
    let containment_root = scope.containment_root;
    let origin_package = scope.origin_package;
    if !is_safe_package_relative_path(clean_target) {
        return Err(fail_scan(format!(
            "unsafe package target `{clean_target}` in '{}'",
            pkg_root.display()
        )));
    }
    let candidate = join_package_path(pkg_root, clean_target);
    if is_executable_script_path(&candidate) {
        return match fs::symlink_metadata(&candidate) {
            Err(err) if err.kind() == ErrorKind::NotFound => {
                let alts = resolve_relative_script_candidates(pkg_root, clean_target);
                if !alts.is_empty() {
                    queue_validated_candidates(
                        containment_root,
                        origin_package,
                        alts,
                        pending_scripts,
                    )?;
                    return Ok(TargetOutcome::Collected);
                }
                if policy.allow_declaration_only && resolves_to_declaration_only(&candidate) {
                    return Ok(TargetOutcome::NonScript);
                }
                if policy.require_existing {
                    Err(fail_scan(format!(
                        "missing declared runtime target `{clean_target}` in '{}'",
                        pkg_root.display()
                    )))
                } else {
                    Ok(TargetOutcome::Missing)
                }
            }
            Err(_) => Err(fail_scan(format!(
                "cannot inspect runtime target `{clean_target}` in '{}'",
                pkg_root.display()
            ))),
            Ok(_) => {
                let canonical = fs::canonicalize(&candidate).map_err(|_| {
                    fail_scan(format!(
                        "broken symlink at runtime target `{clean_target}` in '{}'",
                        pkg_root.display()
                    ))
                })?;
                if !canonical.starts_with(containment_root) || !canonical.is_file() {
                    return Err(fail_scan(format!(
                        "runtime target `{clean_target}` escapes package '{}'",
                        containment_root.display()
                    )));
                }
                pending_scripts.push(PendingScript::new(candidate, origin_package));
                Ok(TargetOutcome::Collected)
            }
        };
    }

    if candidate.extension().is_none() {
        return queue_extensionless_package_target(scope, clean_target, policy, pending_scripts);
    }

    // Legacy CJS entries such as `"main": "./dist/register.test"` have a
    // non-script dot suffix that still resolves to `register.test.js`.
    if !is_html_path(&candidate) {
        let probed = resolve_relative_script_candidates(pkg_root, clean_target);
        if !probed.is_empty() {
            queue_validated_candidates(containment_root, origin_package, probed, pending_scripts)?;
            return Ok(TargetOutcome::Collected);
        }
    }
    Ok(TargetOutcome::NonScript)
}

fn queue_validated_candidates(
    containment_root: &Path,
    origin_package: Option<usize>,
    candidates: Vec<PathBuf>,
    pending_scripts: &mut Vec<PendingScript>,
) -> Result<(), String> {
    for resolved in candidates {
        let canonical = fs::canonicalize(&resolved).map_err(|_| {
            fail_scan(format!(
                "cannot resolve package script '{}'",
                resolved.display()
            ))
        })?;
        if !canonical.starts_with(containment_root) || !canonical.is_file() {
            return Err(fail_scan(format!(
                "package script '{}' escapes '{}'",
                resolved.display(),
                containment_root.display()
            )));
        }
        pending_scripts.push(PendingScript::new(resolved, origin_package));
    }
    Ok(())
}

fn queue_extensionless_package_target(
    scope: SubpathScope<'_>,
    clean_target: &str,
    policy: TargetPolicy,
    pending_scripts: &mut Vec<PendingScript>,
) -> Result<TargetOutcome, String> {
    let pkg_root = scope.imports_pkg_root;
    let containment_root = scope.containment_root;
    let origin_package = scope.origin_package;
    let candidate = join_package_path(pkg_root, clean_target);
    match fs::symlink_metadata(&candidate) {
        Ok(_) => {
            let canonical = fs::canonicalize(&candidate).map_err(|_| {
                fail_scan(format!(
                    "broken symlink at `{clean_target}` in '{}'",
                    pkg_root.display()
                ))
            })?;
            if !canonical.starts_with(containment_root) {
                return Err(fail_scan(format!(
                    "runtime target `{clean_target}` escapes package '{}'",
                    containment_root.display()
                )));
            }
            if canonical.is_file() {
                pending_scripts.push(PendingScript::new(candidate, origin_package));
                return Ok(TargetOutcome::Collected);
            }
            if canonical.is_dir() {
                let resolved = resolve_relative_script_candidates(pkg_root, clean_target);
                if !resolved.is_empty() {
                    queue_validated_candidates(
                        containment_root,
                        origin_package,
                        resolved,
                        pending_scripts,
                    )?;
                    return Ok(TargetOutcome::Collected);
                }
                if policy.allow_declaration_only && resolves_to_declaration_only(&candidate) {
                    return Ok(TargetOutcome::NonScript);
                }
                return if policy.require_existing {
                    Err(fail_scan(format!(
                        "missing index script for `{clean_target}` in '{}'",
                        pkg_root.display()
                    )))
                } else {
                    Ok(TargetOutcome::Missing)
                };
            }
            Err(fail_scan(format!(
                "unsupported file type for `{clean_target}` in '{}'",
                pkg_root.display()
            )))
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let resolved = resolve_relative_script_candidates(pkg_root, clean_target);
            if !resolved.is_empty() {
                queue_validated_candidates(
                    containment_root,
                    origin_package,
                    resolved,
                    pending_scripts,
                )?;
                return Ok(TargetOutcome::Collected);
            }
            if policy.allow_declaration_only && resolves_to_declaration_only(&candidate) {
                return Ok(TargetOutcome::NonScript);
            }
            if policy.require_existing {
                Err(fail_scan(format!(
                    "missing declared runtime target `{clean_target}` in '{}'",
                    pkg_root.display()
                )))
            } else {
                Ok(TargetOutcome::Missing)
            }
        }
        Err(_) => Err(fail_scan(format!(
            "cannot inspect `{clean_target}` in '{}'",
            pkg_root.display()
        ))),
    }
}

fn add_package_dir_root(
    pkg_root: &Path,
    pkg_idx: usize,
    lexical_dir: PathBuf,
    filter: ScanFilter,
    out: &mut PackageTargetCollector<'_>,
) -> Result<(), String> {
    match fs::symlink_metadata(&lexical_dir) {
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(_) => Err(fail_scan(format!(
            "cannot inspect export directory '{}'",
            lexical_dir.display()
        ))),
        Ok(_) => {
            let canonical = fs::canonicalize(&lexical_dir).map_err(|_| {
                fail_scan(format!(
                    "broken symlink at export directory '{}'",
                    lexical_dir.display()
                ))
            })?;
            if !canonical.starts_with(pkg_root) {
                return Err(fail_scan(format!(
                    "export directory '{}' escapes package '{}'",
                    lexical_dir.display(),
                    pkg_root.display()
                )));
            }
            if canonical.is_dir() {
                out.scan_roots.push(ScanRoot {
                    dir: canonical,
                    lexical_dir,
                    boundary: pkg_root.to_path_buf(),
                    origin_package: Some(pkg_idx),
                    skip_dist: false,
                    filter,
                });
            }
            Ok(())
        }
    }
}

fn add_manifest_entry_script(
    pkg_root: &Path,
    pkg_idx: usize,
    raw_entry: &str,
    require_existing: bool,
    out: &mut PackageTargetCollector<'_>,
) -> Result<(), String> {
    let clean = strip_specifier_query_and_hash(raw_entry).trim();
    if clean.is_empty() || !is_safe_package_relative_path(clean) {
        return Err(fail_scan(format!(
            "unsafe package entry `{raw_entry}` in '{}'",
            pkg_root.join("package.json").display()
        )));
    }
    queue_concrete_package_script(
        SubpathScope {
            imports_pkg_root: pkg_root,
            containment_root: pkg_root,
            origin_package: Some(pkg_idx),
        },
        clean,
        TargetPolicy {
            require_existing,
            allow_declaration_only: false,
        },
        out.pending_scripts,
    )
    .map(|_| ())
}

fn join_package_path(pkg_root: &Path, rel: &str) -> PathBuf {
    join_relative_specifier(pkg_root, rel)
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

/// Zero-allocation, O(N) matcher for npm `exports` wildcard targets where every
/// `*` in `pattern` expands to the same captured subpath string (per Node's
/// `PACKAGE_TARGET_RESOLVE`).
pub(super) fn wildcard_matches(pattern: &str, text: &str) -> bool {
    let Some((first_prefix, rest)) = pattern.split_once('*') else {
        return pattern == text;
    };
    if !rest.contains('*') {
        return text.len() >= first_prefix.len() + rest.len()
            && text.starts_with(first_prefix)
            && text.ends_with(rest);
    }
    let Some(after_prefix) = text.strip_prefix(first_prefix) else {
        return false;
    };
    let mut star_count = 0usize;
    let mut literal_len = 0usize;
    for part in pattern.split('*') {
        literal_len += part.len();
        star_count += 1;
    }
    star_count -= 1;
    if text.len() < literal_len || !(text.len() - literal_len).is_multiple_of(star_count) {
        return false;
    }
    let sub_len = (text.len() - literal_len) / star_count;
    if !after_prefix.is_char_boundary(sub_len) {
        return false;
    }
    let sub = &after_prefix[..sub_len];
    let mut cursor = first_prefix.len();
    for part in pattern.split('*').skip(1) {
        if !text[cursor..].starts_with(sub) {
            return false;
        }
        cursor += sub.len();
        if !text[cursor..].starts_with(part) {
            return false;
        }
        cursor += part.len();
    }
    cursor == text.len()
}
