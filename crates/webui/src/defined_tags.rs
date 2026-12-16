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
    let mut roots = vec![normalize_lexical(app_dir)];
    for source in component_sources {
        let candidate = Path::new(source);
        let resolved = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else if source.starts_with('.') || source.contains('/') || source.contains('\\') {
            app_dir.join(candidate)
        } else {
            // Non-path component sources (e.g. npm/scoped packages) cannot be
            // scanned locally; fail closed unless a projection manifest pins
            // class ownership.
            return None;
        };
        if !resolved.is_dir() {
            return None;
        }
        roots.push(normalize_lexical(&resolved));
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
        for edge in self.scanner.scan(&normalized, &text) {
            if !edge.specifier.starts_with("./") && !edge.specifier.starts_with("../") {
                continue;
            }
            let target = resolve_relative_script(parent, &edge.specifier);
            let Some(resolved) = target else {
                // Only fail closed when an unresolvable relative import leaves
                // the scanned roots (`../`); in-root missing files are already
                // walked if present or handled by the bundler.
                if edge.specifier.starts_with("../") {
                    let probe = normalize_lexical(&parent.join(&edge.specifier));
                    if !self.is_inside_roots(&probe) {
                        return None;
                    }
                }
                continue;
            };
            if !self.is_inside_roots(&resolved) && !self.visited_scripts.contains(&resolved) {
                self.pending_external_scripts.push(resolved);
            }
        }
        Some(())
    }

    fn scan_html_inline_scripts(&mut self, path: &Path) -> Option<()> {
        self.bump_and_check_limit(path)?;
        let text = fs::read_to_string(path).ok()?;
        if !contains_ascii_icase(&text, b"<script") {
            return Some(());
        }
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
            let Some(tag_end_rel) = text[after_name..].find('>') else {
                break;
            };
            let open_attrs = &text[after_name..after_name + tag_end_rel];
            let body_start = after_name + tag_end_rel + 1;
            let Some(close_rel) = find_ascii_icase(&text[body_start..], b"</script") else {
                break;
            };
            let body = &text[body_start..body_start + close_rel];
            cursor = body_start + close_rel + b"</script".len();
            if !body.trim().is_empty()
                && is_executable_script_attrs(open_attrs)
                && !self.scanner.scan_defined_tags(
                    Path::new("inline-script.js"),
                    body,
                    &mut self.tags,
                )
            {
                return None;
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

fn is_executable_script_attrs(attrs: &str) -> bool {
    let Some(rel) = find_ascii_icase(attrs, b"type") else {
        return true;
    };
    let rest = attrs[rel + 4..].trim_start();
    let Some(after_eq) = rest.strip_prefix('=') else {
        return true;
    };
    let val_raw = after_eq.trim_start();
    let val = if let Some(inner) = val_raw.strip_prefix('"') {
        inner.split('"').next().unwrap_or("")
    } else if let Some(inner) = val_raw.strip_prefix('\'') {
        inner.split('\'').next().unwrap_or("")
    } else {
        val_raw.split_whitespace().next().unwrap_or("")
    };
    let mime = val.split(';').next().unwrap_or("").trim();
    mime.is_empty()
        || mime.eq_ignore_ascii_case("module")
        || mime.eq_ignore_ascii_case("text/javascript")
        || mime.eq_ignore_ascii_case("application/javascript")
        || mime.eq_ignore_ascii_case("text/ecmascript")
        || mime.eq_ignore_ascii_case("application/ecmascript")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn non_path_component_source_fails_closed() {
        let dir = TempDir::new().unwrap();
        assert!(scan_local_defined_tags(dir.path(), &[]).is_some());
        assert!(scan_local_defined_tags(dir.path(), &["@scope/ui-kit".to_string()]).is_none());
    }

    #[test]
    fn scans_inline_html_scripts_and_relative_imports_outside_app_dir() {
        let root = TempDir::new().unwrap();
        let app_dir = root.path().join("src");
        fs::create_dir_all(&app_dir).unwrap();
        fs::write(
            root.path().join("shared.ts"),
            "export const ok = true;\nSharedLeaf.define('parent-shared');\n",
        )
        .unwrap();
        fs::write(
            app_dir.join("entry.ts"),
            "import { ok } from '../shared.js';\nconsole.log(ok);\n",
        )
        .unwrap();
        fs::write(
            app_dir.join("index.html"),
            concat!(
                "<script type=\"application/json\">{\"define\":\"not-js\"}</script>",
                "<script>customElements.define('inline-chip', Chip);</script>",
            ),
        )
        .unwrap();
        let tags = scan_local_defined_tags(&app_dir, &[]).unwrap();
        assert_eq!(tags, ["inline-chip", "parent-shared"]);
    }
}
