// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Bounded Oxc pre-scan for non-sibling custom-element `.define('tag')`
//! registrations in local application scripts.
//!
//! Enables compile-time Light-DOM leaf inlining (`#762`) during split
//! `prepare_build()` workflows without sacrificing standalone templates when a
//! component class is registered in a shared module instead of a sibling file.

use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use webui_projection::StaticImportScanner;

const MAX_SCAN_FILES: usize = 2_048;
const MAX_SCAN_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Scan script files and executable inline HTML `<script>` blocks under
/// `app_dir` (and any local `components` directories, plus followed local
/// relative imports) for literal `Class.define('tag')` /
/// `customElements.define('tag', ...)` registrations.
///
/// Returns `None` if scanning encounters a symlink that could hide scripts, an
/// unscannable package component source, a dynamic/computed `.define(...)`, an
/// I/O error, or exceeds safety bounds so callers fail closed.
pub(crate) fn scan_local_defined_tags(
    app_dir: &Path,
    component_sources: &[String],
) -> Option<Vec<String>> {
    let anchored_app = anchor_and_normalize(app_dir);
    let mut roots = vec![anchored_app.clone()];
    for source in component_sources {
        if !webui_discovery::is_local_source(source) {
            // Non-path component sources (e.g. npm/scoped packages such as
            // `@scope/ui-kit`) cannot be scanned locally; fail closed unless a
            // projection manifest pins class ownership.
            return None;
        }
        let candidate = Path::new(source);
        let resolved = if candidate.is_absolute() {
            normalize_lexical(candidate)
        } else {
            normalize_lexical(&anchored_app.join(candidate))
        };
        if !resolved.is_dir() {
            return None;
        }
        roots.push(resolved);
    }

    let mut state = LocalTagScan {
        scanner: StaticImportScanner::new(),
        tags: Vec::new(),
        scanned_files: 0,
        visited_scripts: HashSet::new(),
        pending_external_scripts: Vec::new(),
        roots,
    };

    let root_list = state.roots.clone();
    for root in &root_list {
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
    visited_scripts: HashSet<PathBuf>,
    pending_external_scripts: Vec<PathBuf>,
    roots: Vec<PathBuf>,
}

impl LocalTagScan {
    fn scan_dir(&mut self, root: &Path) -> Option<()> {
        let mut dirs = vec![root.to_path_buf()];
        while let Some(dir) = dirs.pop() {
            let entries = fs::read_dir(&dir).ok()?;
            for entry in entries {
                let entry = entry.ok()?;
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if is_ignored_dir_name(&name_str) {
                    continue;
                }
                let file_type = entry.file_type().ok()?;
                let path = entry.path();
                if file_type.is_symlink() {
                    if symlink_could_hide_code(&path) {
                        return None;
                    }
                    continue;
                }
                if file_type.is_dir() {
                    dirs.push(path);
                    continue;
                }
                if !file_type.is_file() {
                    continue;
                }
                if is_script_path(&path) {
                    self.scan_script_file(&path)?;
                } else if is_html_path(&path) {
                    self.scan_html_inline_scripts(&path)?;
                }
            }
        }
        Some(())
    }

    fn scan_script_file(&mut self, path: &Path) -> Option<()> {
        let normalized = normalize_lexical(path);
        if !self.visited_scripts.insert(normalized.clone()) {
            return Some(());
        }
        if fs::symlink_metadata(&normalized)
            .ok()
            .is_some_and(|m| m.file_type().is_symlink())
        {
            return None;
        }
        self.bump_and_check_limit(&normalized)?;
        let text = fs::read_to_string(&normalized).ok()?;
        if !self
            .scanner
            .scan_defined_tags(&normalized, &text, &mut self.tags)
        {
            return None;
        }
        let parent = normalized.parent()?;
        self.queue_relative_imports(parent, &normalized, &text)?;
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
        let target = resolve_relative_script(parent, specifier);
        let Some(resolved) = target else {
            let probe = normalize_lexical(&parent.join(specifier));
            // Exclude existing non-code asset imports (e.g. `../package.json`, `../theme.css`).
            if probe.is_file() && !is_script_path(&probe) && !is_html_path(&probe) {
                return Some(());
            }
            if specifier.starts_with("../") && !self.is_inside_roots(&probe) {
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
        self.bump_and_check_limit(path)?;
        let text = fs::read_to_string(path).ok()?;
        if !contains_ascii_icase(&text, b"<script") {
            return Some(());
        }
        let html_parent = normalize_lexical(path).parent()?.to_path_buf();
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

    fn bump_and_check_limit(&mut self, path: &Path) -> Option<()> {
        self.scanned_files += 1;
        if self.scanned_files > MAX_SCAN_FILES {
            return None;
        }
        let meta = fs::metadata(path).ok()?;
        if meta.len() > MAX_SCAN_FILE_BYTES {
            return None;
        }
        Some(())
    }

    fn is_inside_roots(&self, path: &Path) -> bool {
        self.roots.iter().any(|root| path.starts_with(root))
    }
}

fn is_ignored_dir_name(name: &str) -> bool {
    name.starts_with('.') || name == "node_modules" || name == "dist"
}

fn symlink_could_hide_code(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(meta) if meta.is_dir() => true,
        Ok(meta) if meta.is_file() => is_script_path(path) || is_html_path(path),
        // Broken symlink: fail closed if it has no extension (possible dir) or a code extension.
        Err(_) => path.extension().is_none() || is_script_path(path) || is_html_path(path),
        Ok(_) => true,
    }
}

fn is_script_path(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("ts" | "tsx" | "js" | "jsx" | "mjs" | "mts" | "cjs" | "cts")
    )
}

fn is_html_path(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("html" | "htm")
    )
}

fn anchor_and_normalize(path: &Path) -> PathBuf {
    if path.is_absolute() {
        normalize_lexical(path)
    } else if let Ok(cwd) = std::env::current_dir() {
        normalize_lexical(&cwd.join(path))
    } else {
        normalize_lexical(path)
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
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

fn resolve_relative_script(parent: &Path, specifier: &str) -> Option<PathBuf> {
    let base = normalize_lexical(&parent.join(specifier));
    if base.is_file() && is_script_path(&base) {
        return Some(base);
    }
    // Map TypeScript ESM `.js`/`.mjs`/`.cjs` specifiers to `.ts`/`.tsx`/`.mts`/`.cts` too.
    if let Some(ext) = base.extension().and_then(|e| e.to_str()) {
        let alts: &[&str] = match ext {
            "js" => &["ts", "tsx", "jsx"],
            "mjs" => &["mts"],
            "cjs" => &["cts"],
            _ => &[],
        };
        for alt in alts {
            let candidate = base.with_extension(alt);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    for ext in ["ts", "tsx", "js", "jsx", "mjs", "mts", "cjs", "cts"] {
        let candidate = base.with_extension(ext);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    for index in ["index.ts", "index.tsx", "index.js", "index.mjs"] {
        let candidate = base.join(index);
        if candidate.is_file() {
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
}
