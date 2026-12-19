// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Bounded Oxc pre-scan for non-sibling custom-element `.define('tag')`
//! registrations in local application scripts and resolved `--components`
//! sources.
//!
//! Enables compile-time Light-DOM leaf inlining (`#762`) and `<template w-inline>`
//! scriptless-ownership verification without sacrificing standalone templates
//! when a component class is registered in a shared module instead of a sibling
//! file.

mod package;

use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use webui_projection::StaticImportScanner;

const MAX_SCAN_FILES: usize = 2_048;
const MAX_SCAN_DIRS: usize = 4_096;
const MAX_SCAN_FILE_BYTES: u64 = 2 * 1024 * 1024;

pub(super) struct ScanRoot {
    pub(super) dir: PathBuf,
    pub(super) boundary: PathBuf,
    pub(super) skip_dist: bool,
}

/// Scan runtime script files and executable inline HTML `<script>` blocks under
/// `app_dir` (and any local or resolved npm package `--components` sources,
/// plus followed local relative imports) for literal `Class.define('tag')` /
/// `customElements.define('tag', ...)` registrations.
///
/// Non-runtime test, spec, story, and TypeScript declaration files
/// (`*.test.*`, `*.spec.*`, `*.stories.*`, `*.d.ts`/`*.d.mts`/`*.d.cts`, and
/// `__tests__`/`__mocks__`/`__snapshots__`) are skipped during directory walks.
///
/// Returns `None` if scanning encounters an escaping/broken code symlink, an
/// unresolved package component source, a dynamic/computed `.define(...)`, an
/// I/O error, or exceeds safety bounds so callers fail closed.
pub(crate) fn scan_local_defined_tags(
    app_dir: &Path,
    component_sources: &[String],
) -> Option<Vec<String>> {
    let canonical_app = fs::canonicalize(app_dir).ok()?;
    if !canonical_app.is_dir() {
        return None;
    }

    let mut scan_roots = vec![ScanRoot {
        dir: canonical_app.clone(),
        boundary: canonical_app.clone(),
        skip_dist: true,
    }];
    let mut boundary_roots = vec![canonical_app];
    let mut pending_external_scripts = Vec::new();

    for source in component_sources {
        if webui_discovery::is_local_source(source) {
            let candidate = Path::new(source);
            let raw = if candidate.is_absolute() {
                candidate.to_path_buf()
            } else {
                app_dir.join(candidate)
            };
            let canonical = fs::canonicalize(&raw).ok()?;
            if !canonical.is_dir() {
                return None;
            }
            boundary_roots.push(canonical.clone());
            scan_roots.push(ScanRoot {
                dir: canonical.clone(),
                boundary: canonical,
                skip_dist: true,
            });
        } else {
            let packages = webui_discovery::resolve_npm_package_roots(source, app_dir).ok()?;
            for pkg in &packages {
                package::collect_package_targets(
                    pkg,
                    &mut scan_roots,
                    &mut pending_external_scripts,
                    &mut boundary_roots,
                )?;
            }
        }
    }

    let mut state = LocalTagScan {
        scanner: StaticImportScanner::new(),
        tags: Vec::new(),
        scanned_files: 0,
        visited_dirs: HashSet::new(),
        visited_scripts: HashSet::new(),
        visited_html: HashSet::new(),
        pending_external_scripts,
        boundary_roots,
    };

    for root in &scan_roots {
        state.scan_dir(root)?;
    }
    while let Some(ext_script) = state.pending_external_scripts.pop() {
        state.scan_script_file(&ext_script)?;
    }

    state.tags.sort_unstable();
    state.tags.dedup();
    Some(state.tags)
}

struct LocalTagScan {
    scanner: StaticImportScanner,
    tags: Vec<String>,
    scanned_files: usize,
    visited_dirs: HashSet<PathBuf>,
    visited_scripts: HashSet<PathBuf>,
    visited_html: HashSet<PathBuf>,
    pending_external_scripts: Vec<PathBuf>,
    boundary_roots: Vec<PathBuf>,
}

impl LocalTagScan {
    fn visit_dir(&mut self, dir: PathBuf, dirs: &mut Vec<PathBuf>) -> Option<()> {
        if self.visited_dirs.insert(dir.clone()) {
            if self.visited_dirs.len() > MAX_SCAN_DIRS {
                return None;
            }
            dirs.push(dir);
        }
        Some(())
    }

    fn scan_dir(&mut self, root: &ScanRoot) -> Option<()> {
        let mut dirs = Vec::new();
        self.visit_dir(root.dir.clone(), &mut dirs)?;
        while let Some(dir) = dirs.pop() {
            let entries = fs::read_dir(&dir).ok()?;
            for entry in entries {
                let entry = entry.ok()?;
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if is_ignored_dir_name(&name_str, root.skip_dist) {
                    continue;
                }
                let file_type = entry.file_type().ok()?;
                let path = entry.path();
                if file_type.is_symlink() {
                    self.handle_dir_symlink(&path, &root.boundary, &mut dirs)?;
                    continue;
                }
                if file_type.is_dir() {
                    self.visit_dir(path, &mut dirs)?;
                    continue;
                }
                if !file_type.is_file() {
                    continue;
                }
                if is_discoverable_script_path(&path) {
                    self.scan_script_file(&path)?;
                } else if is_html_path(&path) {
                    self.scan_html_inline_scripts(&path)?;
                }
            }
        }
        Some(())
    }

    fn handle_dir_symlink(
        &mut self,
        path: &Path,
        boundary: &Path,
        dirs: &mut Vec<PathBuf>,
    ) -> Option<()> {
        match fs::canonicalize(path) {
            Ok(target) if target.starts_with(boundary) => {
                if target.is_dir() {
                    self.visit_dir(target, dirs)?;
                } else if target.is_file() {
                    if is_discoverable_script_path(path) || is_discoverable_script_path(&target) {
                        self.scan_script_file(&target)?;
                    } else if is_html_path(path) || is_html_path(&target) {
                        self.scan_html_inline_scripts(&target)?;
                    }
                }
                Some(())
            }
            Ok(outside) => {
                if outside.is_dir()
                    || (outside.is_file()
                        && (is_discoverable_script_path(path)
                            || is_discoverable_script_path(&outside)
                            || is_html_path(path)
                            || is_html_path(&outside)))
                {
                    return None;
                }
                Some(())
            }
            // Broken symlink or symlink loop (`ELOOP`): fail closed if it has
            // no extension (possible directory) or a runtime code extension.
            Err(_) => {
                if path.extension().is_none()
                    || is_discoverable_script_path(path)
                    || is_html_path(path)
                {
                    return None;
                }
                Some(())
            }
        }
    }

    fn scan_script_file(&mut self, path: &Path) -> Option<()> {
        let normalized = normalize_lexical(path);
        let sym_meta = fs::symlink_metadata(&normalized).ok()?;
        let (effective_path, file_len) = if sym_meta.file_type().is_symlink() {
            let canonical = fs::canonicalize(&normalized).ok()?;
            if !self.is_inside_roots(&canonical) {
                return None;
            }
            let target_meta = fs::metadata(&canonical).ok()?;
            if !target_meta.is_file() {
                return None;
            }
            (canonical, target_meta.len())
        } else {
            (normalized, sym_meta.len())
        };
        if !self.visited_scripts.insert(effective_path.clone()) {
            return Some(());
        }
        self.bump_and_check_size(file_len)?;
        let text = fs::read_to_string(&effective_path).ok()?;
        if !self
            .scanner
            .scan_defined_tags(&effective_path, &text, &mut self.tags)
        {
            return None;
        }
        let parent = effective_path.parent()?;
        self.queue_relative_imports(parent, &effective_path, &text)?;
        Some(())
    }

    fn queue_relative_imports(
        &mut self,
        parent: &Path,
        source_path: &Path,
        text: &str,
    ) -> Option<()> {
        for edge in self.scanner.scan(source_path, text) {
            if !edge.specifier.starts_with("./") && !edge.specifier.starts_with("../") {
                continue;
            }
            self.queue_relative_specifier(parent, &edge.specifier)?;
        }
        Some(())
    }

    fn queue_relative_specifier(&mut self, parent: &Path, specifier: &str) -> Option<()> {
        let clean = strip_specifier_query_and_hash(specifier);
        if clean.is_empty() {
            return Some(());
        }
        let target = resolve_relative_script(parent, clean);
        let Some(resolved) = target else {
            let probe = normalize_lexical(&parent.join(clean));
            // Exclude existing non-code asset imports (e.g. `../package.json`,
            // `../theme.css`, `../types.d.ts`) and declaration-only TS modules.
            if (probe.is_file() && !is_executable_script_path(&probe) && !is_html_path(&probe))
                || resolves_to_declaration_only(&probe)
            {
                return Some(());
            }
            if clean.starts_with("../") && !self.is_inside_roots(&probe) {
                return None;
            }
            return Some(());
        };
        if !self.visited_scripts.contains(&resolved) {
            self.pending_external_scripts.push(resolved);
        }
        Some(())
    }

    fn scan_html_inline_scripts(&mut self, path: &Path) -> Option<()> {
        let normalized = normalize_lexical(path);
        if !self.visited_html.insert(normalized.clone()) {
            return Some(());
        }
        let meta = fs::metadata(&normalized).ok()?;
        self.bump_and_check_size(meta.len())?;
        let text = fs::read_to_string(&normalized).ok()?;
        if !contains_ascii_icase(&text, b"<script") {
            return Some(());
        }
        let html_parent = normalized.parent()?.to_path_buf();
        let bytes = text.as_bytes();
        let mut cursor = 0usize;
        while let Some(rel) = find_ascii_icase(&text[cursor..], b"<script") {
            let start = cursor + rel;
            let after_name = start + b"<script".len();
            if bytes
                .get(after_name)
                .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
            {
                cursor = after_name;
                continue;
            }
            let Some(tag_end) = webui_protocol::html_scan::find_tag_close(bytes, after_name) else {
                break;
            };
            let open_attrs = &text[after_name..tag_end];
            let body_start = tag_end + 1;
            let Some(close_rel) = find_ascii_icase(&text[body_start..], b"</script") else {
                break;
            };
            let body = &text[body_start..body_start + close_rel];
            cursor = body_start + close_rel + b"</script".len();
            let (is_exec, src_attr) = parse_script_open_attrs(open_attrs);
            if !is_exec {
                continue;
            }
            if let Some(src) = src_attr {
                if src.starts_with("./") || src.starts_with("../") {
                    self.queue_relative_specifier(&html_parent, src)?;
                }
                continue;
            }
            if !body.trim().is_empty() {
                let inline_path = Path::new("inline-script.js");
                if !self
                    .scanner
                    .scan_defined_tags(inline_path, body, &mut self.tags)
                {
                    return None;
                }
                self.queue_relative_imports(&html_parent, inline_path, body)?;
            }
        }
        Some(())
    }

    fn bump_and_check_size(&mut self, file_len: u64) -> Option<()> {
        self.scanned_files += 1;
        if self.scanned_files > MAX_SCAN_FILES || file_len > MAX_SCAN_FILE_BYTES {
            return None;
        }
        Some(())
    }

    fn is_inside_roots(&self, path: &Path) -> bool {
        self.boundary_roots
            .iter()
            .any(|root| path.starts_with(root))
    }
}

fn is_ignored_dir_name(name: &str, skip_dist: bool) -> bool {
    name.starts_with('.')
        || name == "node_modules"
        || name == "__tests__"
        || name == "__mocks__"
        || name == "__snapshots__"
        || (skip_dist && name == "dist")
}

fn script_extension(path: &Path) -> Option<&str> {
    path.extension().and_then(|ext| ext.to_str()).filter(|ext| {
        ext.eq_ignore_ascii_case("ts")
            || ext.eq_ignore_ascii_case("tsx")
            || ext.eq_ignore_ascii_case("js")
            || ext.eq_ignore_ascii_case("jsx")
            || ext.eq_ignore_ascii_case("mjs")
            || ext.eq_ignore_ascii_case("mts")
            || ext.eq_ignore_ascii_case("cjs")
            || ext.eq_ignore_ascii_case("cts")
    })
}

fn has_ascii_icase_suffix(value: &str, suffix: &str) -> bool {
    value.len() >= suffix.len()
        && value.is_char_boundary(value.len() - suffix.len())
        && value[value.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

/// TypeScript declaration files (`*.d.ts`, `*.d.mts`, `*.d.cts`) contain no
/// executable runtime code and are never bundled into the browser.
fn is_declaration_script(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|ext| ext.to_str()) else {
        return false;
    };
    if !(ext.eq_ignore_ascii_case("ts")
        || ext.eq_ignore_ascii_case("mts")
        || ext.eq_ignore_ascii_case("cts"))
    {
        return false;
    }
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(|stem| has_ascii_icase_suffix(stem, ".d"))
}

/// Co-located test, spec, and Storybook files (`*.test.*`, `*.spec.*`,
/// `*.stories.*`) are skipped during automatic directory walks. Explicit
/// imports from runtime scripts still resolve them via
/// [`is_executable_script_path`].
fn is_dev_only_script(path: &Path) -> bool {
    if script_extension(path).is_none() {
        return false;
    }
    let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
        return false;
    };
    (stem.len() > ".test".len() && has_ascii_icase_suffix(stem, ".test"))
        || (stem.len() > ".spec".len() && has_ascii_icase_suffix(stem, ".spec"))
        || (stem.len() > ".stories".len() && has_ascii_icase_suffix(stem, ".stories"))
}

pub(super) fn is_executable_script_path(path: &Path) -> bool {
    script_extension(path).is_some() && !is_declaration_script(path)
}

fn is_discoverable_script_path(path: &Path) -> bool {
    is_executable_script_path(path) && !is_dev_only_script(path)
}

fn is_html_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm"))
}

fn strip_specifier_query_and_hash(specifier: &str) -> &str {
    specifier.split(['?', '#']).next().unwrap_or(specifier)
}

fn append_extension(base: &Path, ext: &str) -> PathBuf {
    let mut os = base.as_os_str().to_os_string();
    os.push(".");
    os.push(ext);
    PathBuf::from(os)
}

fn resolves_to_declaration_only(probe: &Path) -> bool {
    if let Some(ext) = probe.extension().and_then(|ext| ext.to_str()) {
        let decl_ext = if ext.eq_ignore_ascii_case("js") {
            Some("d.ts")
        } else if ext.eq_ignore_ascii_case("mjs") {
            Some("d.mts")
        } else if ext.eq_ignore_ascii_case("cjs") {
            Some("d.cts")
        } else {
            None
        };
        if let Some(decl_ext) = decl_ext {
            if probe.with_extension(decl_ext).is_file() {
                return true;
            }
        }
    }
    for decl_ext in ["d.ts", "d.mts", "d.cts"] {
        if append_extension(probe, decl_ext).is_file() {
            return true;
        }
    }
    for index in ["index.d.ts", "index.d.mts", "index.d.cts"] {
        if probe.join(index).is_file() {
            return true;
        }
    }
    false
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !matches!(
                    out.components().next_back(),
                    Some(Component::RootDir | Component::Prefix(_))
                ) {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

pub(super) fn resolve_relative_script(parent: &Path, specifier: &str) -> Option<PathBuf> {
    let base = normalize_lexical(&parent.join(specifier));
    if base.is_file() && is_executable_script_path(&base) {
        return Some(base);
    }
    // Map TypeScript ESM `.js`/`.mjs`/`.cjs` specifiers to `.ts`/`.tsx`/`.mts`/`.cts` too.
    if let Some(ext) = base.extension().and_then(|e| e.to_str()) {
        let alts: &[&str] = if ext.eq_ignore_ascii_case("js") {
            &["ts", "tsx", "jsx"]
        } else if ext.eq_ignore_ascii_case("mjs") {
            &["mts"]
        } else if ext.eq_ignore_ascii_case("cjs") {
            &["cts"]
        } else {
            &[]
        };
        for alt in alts {
            let candidate = base.with_extension(alt);
            if candidate.is_file() && is_executable_script_path(&candidate) {
                return Some(candidate);
            }
        }
    }
    for ext in ["ts", "tsx", "js", "jsx", "mjs", "mts", "cjs", "cts"] {
        let candidate = append_extension(&base, ext);
        if candidate.is_file() && is_executable_script_path(&candidate) {
            return Some(candidate);
        }
    }
    for index in [
        "index.ts",
        "index.tsx",
        "index.js",
        "index.jsx",
        "index.mjs",
        "index.mts",
        "index.cjs",
        "index.cts",
    ] {
        let candidate = base.join(index);
        if candidate.is_file() && is_executable_script_path(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn contains_ascii_icase(haystack: &str, needle_lower: &[u8]) -> bool {
    find_ascii_icase(haystack, needle_lower).is_some()
}

fn find_ascii_icase(haystack: &str, needle_lower: &[u8]) -> Option<usize> {
    let bytes = haystack.as_bytes();
    if bytes.len() < needle_lower.len() {
        return None;
    }
    bytes
        .windows(needle_lower.len())
        .position(|w| w.eq_ignore_ascii_case(needle_lower))
}

/// Parse `<script ...>` opening tag attributes with real HTML attribute
/// boundaries (never mistaking `data-type` or quoted attribute values for
/// `type` or `src`), returning `(is_executable_js, optional_src)`.
fn parse_script_open_attrs(attrs: &str) -> (bool, Option<&str>) {
    let bytes = attrs.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut is_exec = true;
    let mut src: Option<&str> = None;

    while i < len {
        while i < len && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= len {
            break;
        }
        let name_start = i;
        while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b'/' {
            i += 1;
        }
        let name = &attrs[name_start..i];
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let value = if i < len && bytes[i] == b'=' {
            i += 1;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < len && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let val_start = i;
                while i < len && bytes[i] != q {
                    i += 1;
                }
                let v = &attrs[val_start..i];
                if i < len {
                    i += 1;
                }
                Some(v)
            } else {
                let val_start = i;
                while i < len && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                Some(&attrs[val_start..i])
            }
        } else {
            None
        };

        if name.eq_ignore_ascii_case("type") {
            if let Some(v) = value {
                let mime = v.split(';').next().unwrap_or("").trim();
                is_exec = mime.is_empty()
                    || mime.eq_ignore_ascii_case("module")
                    || mime.eq_ignore_ascii_case("text/javascript")
                    || mime.eq_ignore_ascii_case("application/javascript")
                    || mime.eq_ignore_ascii_case("text/ecmascript")
                    || mime.eq_ignore_ascii_case("application/ecmascript");
            }
        } else if name.eq_ignore_ascii_case("src") {
            if let Some(v) = value {
                let trimmed = v.trim();
                if !trimmed.is_empty() {
                    src = Some(trimmed);
                }
            }
        }
    }
    (is_exec, src)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn non_path_component_source_fails_closed() {
        let dir = TempDir::new().unwrap();
        // Even if a matching directory `@scope/ui-kit` exists under `app_dir`,
        // `is_local_source` classifies it as an npm package and fails closed.
        fs::create_dir_all(dir.path().join("@scope/ui-kit")).unwrap();
        assert!(scan_local_defined_tags(dir.path(), &[]).is_some());
        assert!(scan_local_defined_tags(dir.path(), &["@scope/ui-kit".to_string()]).is_none());
    }

    #[test]
    fn normalize_dot_does_not_return_empty_path() {
        assert_eq!(normalize_lexical(Path::new(".")), PathBuf::from("."));
    }

    #[test]
    fn scans_inline_html_scripts_data_type_src_hidden_imports_and_non_code_assets() {
        let root = TempDir::new().unwrap();
        let app_dir = root.path().join("src");
        fs::create_dir_all(app_dir.join(".generated")).unwrap();
        fs::write(root.path().join("package.json"), r#"{"name":"demo"}"#).unwrap();
        fs::write(
            root.path().join("shared.ts"),
            "export const ok = true;\nSharedLeaf.define('parent-shared');\n",
        )
        .unwrap();
        fs::write(
            root.path().join("html-src.js"),
            "HtmlSrcLeaf.define('html-src-leaf');\n",
        )
        .unwrap();
        fs::write(
            root.path().join("inline-dep.js"),
            "InlineDepLeaf.define('inline-dep-leaf');\n",
        )
        .unwrap();
        fs::write(
            app_dir.join(".generated/reg.js"),
            "GenLeaf.define('hidden-gen-leaf');\n",
        )
        .unwrap();
        fs::write(
            app_dir.join("entry.ts"),
            concat!(
                "import { ok } from '../shared.js';\n",
                "import pkg from '../package.json' with { type: 'json' };\n",
                "import './.generated/reg.js';\n",
                "console.log(ok, pkg);\n",
            ),
        )
        .unwrap();
        fs::write(
            app_dir.join("index.html"),
            concat!(
                "<script type=\"application/json\">{\"define\":\"not-js\"}</script>",
                "<script data-type=\"application/json\">customElements.define('inline-chip', Chip);</script>",
                "<script data-note=\">\" src=\"../html-src.js\"></script>",
                "<script type=\"module\">import '../inline-dep.js';</script>",
            ),
        )
        .unwrap();
        let tags = scan_local_defined_tags(&app_dir, &[]).unwrap();
        assert_eq!(
            tags,
            [
                "hidden-gen-leaf",
                "html-src-leaf",
                "inline-chip",
                "inline-dep-leaf",
                "parent-shared"
            ]
        );
    }

    #[test]
    fn skips_dev_only_scripts_and_declarations_unless_explicitly_imported_at_runtime() {
        let root = TempDir::new().unwrap();
        let app_dir = root.path().join("src");
        fs::create_dir_all(app_dir.join("__tests__")).unwrap();
        fs::create_dir_all(app_dir.join("__mocks__")).unwrap();
        fs::create_dir_all(root.path().join("shared")).unwrap();

        fs::write(root.path().join("theme.css"), ".x { color: red; }").unwrap();
        fs::write(root.path().join("types.d.ts"), "export type Id = string;\n").unwrap();
        fs::write(
            root.path().join("shared/ui.helper.ts"),
            "export const helper = 1;\nUiHelper.define('dotted-helper');\n",
        )
        .unwrap();

        // Dev-only files that should be ignored during directory walk.
        fs::write(
            app_dir.join("card.test.ts"),
            "import '../../../missing/helper';\nconst t = 'x'; El.define(t);\n",
        )
        .unwrap();
        fs::write(
            app_dir.join("card.spec.tsx"),
            "import '../../../missing/spec';\n",
        )
        .unwrap();
        fs::write(
            app_dir.join("card.stories.js"),
            "import '../../../missing/story';\n",
        )
        .unwrap();
        fs::write(app_dir.join("card.d.ts"), "export declare const x: 1;\n").unwrap();
        fs::write(app_dir.join("card.d.mts"), "export declare const y: 2;\n").unwrap();
        fs::write(app_dir.join("card.d.cts"), "export declare const z: 3;\n").unwrap();
        fs::write(
            app_dir.join("__tests__/setup.ts"),
            "const t = 'y'; customElements.define(t, class extends HTMLElement {});\n",
        )
        .unwrap();
        fs::write(
            app_dir.join("__mocks__/dom.js"),
            "import '../../../missing/mock';\n",
        )
        .unwrap();

        // Explicitly imported `.test.js` from a real runtime script MUST still be scanned.
        fs::write(
            app_dir.join("explicit.test.js"),
            "ExplicitEl.define('explicit-test-tag');\n",
        )
        .unwrap();
        fs::write(
            app_dir.join("entry.ts"),
            concat!(
                "import { helper } from '../shared/ui.helper';\n",
                "import css from '../theme.css?raw';\n",
                "import '../types';\n",
                "import './explicit.test.js';\n",
                "console.log(helper, css);\n",
            ),
        )
        .unwrap();

        let tags = scan_local_defined_tags(&app_dir, &[]).unwrap();
        assert_eq!(tags, ["dotted-helper", "explicit-test-tag"]);
    }

    #[test]
    fn resolves_scoped_and_open_npm_packages_including_wildcard_and_folder_exports() {
        let root = TempDir::new().unwrap();
        let app_dir = root.path().join("app");
        fs::create_dir_all(&app_dir).unwrap();

        // 1. WebUI package in `@scope` with wildcard + folder exports + dev config outside exports.
        let ui_pkg = root.path().join("node_modules/@scope/ui-kit");
        fs::create_dir_all(ui_pkg.join("components/kit-badge")).unwrap();
        fs::create_dir_all(ui_pkg.join("dist")).unwrap();
        fs::create_dir_all(ui_pkg.join("extra")).unwrap();
        fs::write(
            ui_pkg.join("package.json"),
            r#"{
  "name": "@scope/ui-kit",
  "exports": {
    ".": { "types": "./dist/index.d.ts", "import": "./dist/index.js" },
    "./*": "./dist/*.js",
    "./types/*": "./dist/*.d.ts",
    "./extra/": "./extra/",
    "./styles.css": "./styles.css"
  },
  "webui": { "components": ["./components"] }
}"#,
        )
        .unwrap();
        fs::write(
            ui_pkg.join("components/kit-badge/kit-badge.html"),
            "<template w-inline><span>Badge</span></template>",
        )
        .unwrap();
        fs::write(
            ui_pkg.join("dist/index.js"),
            "KitMain.define('kit-main');\n",
        )
        .unwrap();
        fs::write(
            ui_pkg.join("dist/index.d.ts"),
            "export declare const x: string;\n",
        )
        .unwrap();
        fs::write(ui_pkg.join("dist/sub.js"), "KitWild.define('kit-wild');\n").unwrap();
        fs::write(
            ui_pkg.join("extra/reg.js"),
            "KitFolder.define('kit-folder');\n",
        )
        .unwrap();
        // Unexported workspace dev script with dynamic define must NOT poison the scan.
        fs::write(
            ui_pkg.join("vitest.config.ts"),
            "const d = 'x'; customElements.define(d, class extends HTMLElement {});\n",
        )
        .unwrap();

        // 2. Unrelated non-WebUI package in same `@scope` (no templates) with dynamic `.define`.
        let tools_pkg = root.path().join("node_modules/@scope/build-tools");
        fs::create_dir_all(&tools_pkg).unwrap();
        fs::write(
            tools_pkg.join("package.json"),
            r#"{"name":"@scope/build-tools"}"#,
        )
        .unwrap();
        fs::write(
            tools_pkg.join("index.js"),
            "export function def(t, c) { customElements.define(t, c); }\n",
        )
        .unwrap();

        let scope_tags = scan_local_defined_tags(&app_dir, &["@scope/*".to_string()]).unwrap();
        assert_eq!(scope_tags, ["kit-folder", "kit-main", "kit-wild"]);

        // 3. Open npm package (no `exports` field) must still scan `dist/`.
        let open_pkg = root.path().join("node_modules/open-kit");
        fs::create_dir_all(open_pkg.join("components/open-chip")).unwrap();
        fs::create_dir_all(open_pkg.join("dist")).unwrap();
        fs::write(open_pkg.join("package.json"), r#"{"name":"open-kit"}"#).unwrap();
        fs::write(
            open_pkg.join("components/open-chip/open-chip.html"),
            "<template w-inline><span>Open</span></template>",
        )
        .unwrap();
        fs::write(
            open_pkg.join("dist/register.js"),
            "OpenChip.define('open-chip');\n",
        )
        .unwrap();

        let open_tags = scan_local_defined_tags(&app_dir, &["open-kit".to_string()]).unwrap();
        assert_eq!(open_tags, ["open-chip"]);

        // 4. Escaping export path must fail closed.
        let bad_pkg = root.path().join("node_modules/bad-kit");
        fs::create_dir_all(&bad_pkg).unwrap();
        fs::write(
            bad_pkg.join("package.json"),
            r#"{"name":"bad-kit","exports":{"." : "../outside.js"}}"#,
        )
        .unwrap();
        assert!(scan_local_defined_tags(&app_dir, &["bad-kit".to_string()]).is_none());
    }

    #[test]
    fn pnpm_symlinked_package_and_symlink_cycle_or_escape_safety() {
        #[cfg(unix)]
        fn link_dir(target: &Path, link: &Path) -> std::io::Result<()> {
            std::os::unix::fs::symlink(target, link)
        }
        #[cfg(windows)]
        fn link_dir(target: &Path, link: &Path) -> std::io::Result<()> {
            std::os::windows::fs::symlink_dir(target, link)
        }
        #[cfg(unix)]
        fn link_file(target: &Path, link: &Path) -> std::io::Result<()> {
            std::os::unix::fs::symlink(target, link)
        }
        #[cfg(windows)]
        fn link_file(target: &Path, link: &Path) -> std::io::Result<()> {
            std::os::windows::fs::symlink_file(target, link)
        }

        let root = TempDir::new().unwrap();
        let app_dir = root.path().join("app");
        let sub_dir = app_dir.join("sub");
        fs::create_dir_all(&sub_dir).unwrap();

        // Simulate pnpm store layout:
        // node_modules/@scope/pnpm-kit -> node_modules/.pnpm/@scope+pnpm-kit@1.0.0/node_modules/@scope/pnpm-kit
        let store_pkg = root
            .path()
            .join("node_modules/.pnpm/@scope+pnpm-kit@1.0.0/node_modules/@scope/pnpm-kit");
        fs::create_dir_all(store_pkg.join("components/pnpm-tag")).unwrap();
        fs::write(
            store_pkg.join("package.json"),
            r#"{"name":"@scope/pnpm-kit","webui":{"components":["./components"]}}"#,
        )
        .unwrap();
        fs::write(
            store_pkg.join("components/pnpm-tag/pnpm-tag.html"),
            "<span>hi</span>",
        )
        .unwrap();
        fs::write(
            store_pkg.join("components/pnpm-tag/pnpm-tag.ts"),
            "PnpmTag.define('pnpm-tag');\n",
        )
        .unwrap();

        let scope_nm = root.path().join("node_modules/@scope");
        fs::create_dir_all(&scope_nm).unwrap();
        if link_dir(&store_pkg, &scope_nm.join("pnpm-kit")).is_err() {
            // Unprivileged Windows environments cannot create symlinks.
            return;
        }

        // In-boundary directory cycle inside app_dir must terminate cleanly.
        link_dir(&sub_dir, &sub_dir.join("loop")).unwrap();

        let tags = scan_local_defined_tags(&app_dir, &["@scope/pnpm-kit".to_string()]).unwrap();
        assert_eq!(tags, ["pnpm-tag"]);

        // Escaping script symlink inside app_dir must fail closed.
        let outside = root.path().join("outside.js");
        fs::write(&outside, "OutsideEl.define('outside-el');\n").unwrap();
        if link_file(&outside, &app_dir.join("escape.js")).is_ok() {
            assert!(scan_local_defined_tags(&app_dir, &[]).is_none());
        }
    }
}
