// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Bounded Oxc pre-scan for non-sibling custom-element `.define('tag')`
//! registrations in local application scripts.
//!
//! Enables compile-time Light-DOM leaf inlining (`#762`) during split
//! `prepare_build()` workflows without sacrificing standalone templates when a
//! component class is registered in a shared module instead of a sibling file.

use std::fs;
use std::path::Path;

use webui_projection::StaticImportScanner;

const MAX_SCAN_FILES: usize = 2_048;
const MAX_SCAN_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Scan script files under `app_dir` (and any local `components` directories)
/// for literal `Class.define('tag')` / `customElements.define('tag', ...)`
/// registrations.
///
/// Returns `None` if the directory walk encounters a symlink, I/O error, or
/// exceeds safety bounds so callers can conservatively skip implicit leaf
/// inlining.
pub(crate) fn scan_local_defined_tags(
    app_dir: &Path,
    component_sources: &[String],
) -> Option<Vec<String>> {
    let mut scanner = StaticImportScanner::new();
    let mut tags = Vec::new();
    let mut scanned_files = 0usize;

    scan_dir(app_dir, &mut scanner, &mut tags, &mut scanned_files)?;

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
        scan_dir(&resolved, &mut scanner, &mut tags, &mut scanned_files)?;
    }

    tags.sort_unstable();
    tags.dedup();
    Some(tags)
}

fn scan_dir(
    root: &Path,
    scanner: &mut StaticImportScanner,
    tags: &mut Vec<String>,
    scanned_files: &mut usize,
) -> Option<()> {
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let entries = fs::read_dir(&dir).ok()?;
        for entry in entries {
            let entry = entry.ok()?;
            let file_type = entry.file_type().ok()?;
            if file_type.is_symlink() {
                return None;
            }
            let path = entry.path();
            if file_type.is_dir() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if !name.starts_with('.') && name != "node_modules" && name != "dist" {
                    dirs.push(path);
                }
                continue;
            }
            if !file_type.is_file() || !is_script_path(&path) {
                continue;
            }
            *scanned_files += 1;
            if *scanned_files > MAX_SCAN_FILES {
                return None;
            }
            let meta = fs::metadata(&path).ok()?;
            if meta.len() > MAX_SCAN_FILE_BYTES {
                return None;
            }
            let text = fs::read_to_string(&path).ok()?;
            if !scanner.scan_defined_tags(&path, &text, tags) {
                return None;
            }
        }
    }
    Some(())
}

fn is_script_path(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("ts" | "tsx" | "js" | "jsx" | "mjs" | "mts" | "cjs" | "cts")
    )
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
}
