// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Conservative `__WEBUI_FEATURES__` derivation for Press site bundles.
//!
//! Uses `webui_projection::StaticImportScanner::scan_ownership()` to walk
//! transitive relative script import/re-export/require graphs and fails closed
//! to [`webui::FEATURE_ALL`] whenever external component packages, dynamic
//! loads/registrations, parse errors, or ambiguous module resolution occur.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use webui_projection::StaticImportScanner;

use crate::bundler::{
    has_allowed_extension, resolve_existing_path, PageBundleEntry, RootBundleEntry, ScriptSource,
};

const MAX_FEATURE_SCAN_FILES: usize = 2_048;
const MAX_FEATURE_SCAN_BYTES: u64 = 2 * 1024 * 1024;

const FEATURE_SCAN_SCRIPT_EXTENSIONS: &[&str] =
    &["tsx", "ts", "mts", "cts", "jsx", "js", "mjs", "cjs"];
const FEATURE_SCAN_NON_SCRIPT_EXTENSIONS: &[&str] = &[
    "css", "html", "json", "svg", "png", "jpg", "jpeg", "webp", "gif", "woff", "woff2", "txt",
];

fn contains_ascii_tag(text: &str, tag: &[u8]) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() <= tag.len() + 1 {
        return false;
    }
    let mut i = 0;
    while i + tag.len() + 1 < bytes.len() {
        if bytes[i] == b'<'
            && bytes[i + 1..i + 1 + tag.len()]
                .iter()
                .zip(tag)
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
        {
            let next = bytes[i + 1 + tag.len()];
            if next.is_ascii_whitespace() || next == b'>' || next == b'/' {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn contains_ascii_ci(text: &str, needle: &[u8]) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() < needle.len() {
        return false;
    }
    let mut i = 0;
    while i + needle.len() <= bytes.len() {
        if bytes[i..i + needle.len()]
            .iter()
            .zip(needle)
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
        {
            return true;
        }
        i += 1;
    }
    false
}

fn contains_ascii_ws_prefix(text: &str, ch: u8) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i].is_ascii_whitespace() && bytes[i + 1] == ch {
            return true;
        }
        i += 1;
    }
    false
}

fn is_non_runtime_script_name(name: &str) -> bool {
    name.ends_with(".d.ts")
        || name.ends_with(".d.mts")
        || name.ends_with(".d.cts")
        || name.contains(".test.")
        || name.contains(".spec.")
}

fn resolve_press_script_specifier(dir: &Path, specifier: &str) -> Option<PathBuf> {
    let target = dir.join(specifier);
    if let Ok(resolved) = resolve_existing_path(&target) {
        if resolved.is_file() {
            return Some(resolved);
        }
    }
    let ext = target.extension().and_then(|e| e.to_str());
    // Match Rolldown's extension_alias order (`.ts` before `.tsx` for both `.js` and `.jsx`).
    let fallbacks: &[&str] = match ext {
        Some("js" | "jsx") => &["ts", "tsx"],
        Some("mjs") => &["mts"],
        Some("cjs") => &["cts"],
        _ => &[],
    };
    for replacement in fallbacks {
        let candidate = target.with_extension(replacement);
        if let Ok(resolved) = resolve_existing_path(&candidate) {
            if resolved.is_file() {
                return Some(resolved);
            }
        }
    }
    if ext.is_none() || !FEATURE_SCAN_SCRIPT_EXTENSIONS.contains(&ext.unwrap_or("")) {
        let base = target.as_os_str();
        let mut matched: Option<PathBuf> = None;
        for suffix in FEATURE_SCAN_SCRIPT_EXTENSIONS {
            let mut candidate = base.to_os_string();
            candidate.push(".");
            candidate.push(suffix);
            if let Ok(resolved) = resolve_existing_path(Path::new(&candidate)) {
                if resolved.is_file() {
                    if matched.is_some() {
                        return None;
                    }
                    matched = Some(resolved);
                }
            }
        }
        if matched.is_some() {
            return matched;
        }
        for suffix in FEATURE_SCAN_SCRIPT_EXTENSIONS {
            let candidate = target.join(format!("index.{suffix}"));
            if let Ok(resolved) = resolve_existing_path(&candidate) {
                if resolved.is_file() {
                    if matched.is_some() {
                        return None;
                    }
                    matched = Some(resolved);
                }
            }
        }
        return matched;
    }
    None
}

fn scan_press_html_features(text: &str, mask: &mut u32) {
    if contains_ascii_tag(text, b"for") {
        *mask |= webui::FEATURE_FOR | webui::FEATURE_CLIENT_MOUNT;
    }
    if text.contains("{{{") {
        *mask |= webui::FEATURE_RAW_HTML;
    }
    if contains_ascii_tag(text, b"if")
        || contains_ascii_ws_prefix(text, b'?')
        || contains_ascii_ci(text, b":checked")
        || contains_ascii_ci(text, b":indeterminate")
        || contains_ascii_ci(text, b":selected")
        || contains_ascii_ci(text, b":disabled")
        || contains_ascii_ci(text, b":readonly")
        || contains_ascii_ci(text, b":read-only")
        || contains_ascii_ci(text, b":multiple")
    {
        *mask |= webui::FEATURE_CONDITIONS | webui::FEATURE_CLIENT_MOUNT;
    }
    if contains_ascii_tag(text, b"boundary") {
        *mask |= webui::FEATURE_STREAMING;
    }
    if contains_ascii_tag(text, b"input")
        || contains_ascii_tag(text, b"textarea")
        || contains_ascii_tag(text, b"select")
        || contains_ascii_tag(text, b"option")
        || contains_ascii_ci(text, b":value")
        || contains_ascii_ci(text, b":checked")
        || contains_ascii_ci(text, b":selected")
        || contains_ascii_ci(text, b":indeterminate")
    {
        *mask |= webui::FEATURE_FORMS;
    }
}

fn is_known_internal_package(specifier: &str) -> bool {
    specifier == "@microsoft/webui-framework"
        || specifier.starts_with("@microsoft/webui-framework/")
        || specifier == "@microsoft/webui-press"
        || specifier.starts_with("@microsoft/webui-press/")
        || specifier == "@microsoft/webui-delivery"
        || specifier.starts_with("@microsoft/webui-delivery/")
}

fn read_feature_scan_file(path: &Path, scanned: &mut usize) -> Option<String> {
    *scanned += 1;
    if *scanned > MAX_FEATURE_SCAN_FILES {
        return None;
    }
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_FEATURE_SCAN_BYTES {
        return None;
    }
    fs::read_to_string(path).ok()
}

/// Scan script text using `StaticImportScanner::scan_ownership()`, returning
/// `false` when it must fail closed to `FEATURE_ALL` (dynamic template/asset
/// registration, external npm component imports, parse errors, or computed
/// `import()`/`require()`/`.define()`) and queuing relative dependency edges
/// for bounded transitive inspection.
fn scan_press_script_text(
    scanner: &mut StaticImportScanner,
    path: &Path,
    text: &str,
    mask: &mut u32,
    pending_scripts: &mut Vec<PathBuf>,
) -> bool {
    if text.contains("registerTemplate") || text.contains("defineComponentAsset") {
        return false;
    }
    if text.contains("createElement")
        || text.contains("@microsoft/webui-delivery")
        || text.contains("@microsoft/webui-framework/lazy")
        || text.contains("@microsoft/webui-framework/virtual/")
        || text.contains("lazy.webui")
    {
        *mask |= webui::FEATURE_CLIENT_MOUNT;
    }
    if text.contains("@microsoft/webui-framework/streaming") {
        *mask |= webui::FEATURE_STREAMING;
    }
    if text.contains("@microsoft/webui-framework/form") || text.contains("WebUIFormElement") {
        *mask |= webui::FEATURE_FORMS;
    }
    let mut defined_tags = Vec::new();
    let Some(specifiers) = scanner.scan_ownership(path, text, &mut defined_tags) else {
        return false;
    };
    let owner_dir = path.parent();
    for specifier in specifiers {
        if specifier.starts_with('.') {
            let Some(dir) = owner_dir else {
                return false;
            };
            let Some(resolved) = resolve_press_script_specifier(dir, &specifier) else {
                return false;
            };
            pending_scripts.push(resolved);
        } else if !is_known_internal_package(&specifier) {
            // External npm package or alias may register arbitrary WebUI components.
            return false;
        }
    }
    true
}

fn scan_press_dir_features(
    root: &Path,
    mask: &mut u32,
    scanned: &mut usize,
    pending_scripts: &mut Vec<PathBuf>,
) -> bool {
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            return false;
        };
        for entry in entries {
            let Ok(entry) = entry else { return false };
            let Ok(ft) = entry.file_type() else {
                return false;
            };
            if ft.is_symlink() {
                return false;
            }
            let path = entry.path();
            if ft.is_dir() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if !name.starts_with('.') && name != "node_modules" {
                    dirs.push(path);
                }
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            if ext == "html" {
                let Some(text) = read_feature_scan_file(&path, scanned) else {
                    return false;
                };
                scan_press_html_features(&text, mask);
            } else if FEATURE_SCAN_SCRIPT_EXTENSIONS.contains(&ext) {
                let name = entry.file_name();
                if !is_non_runtime_script_name(&name.to_string_lossy()) {
                    pending_scripts.push(path);
                }
            }
        }
    }
    true
}

/// Conservatively derive `__WEBUI_FEATURES__` for a Press site build.
///
/// Always retains [`webui::FEATURE_HYDRATE`], walks transitive relative script
/// import, re-export, and `require()` graphs within file-count and byte limits,
/// fails closed to [`webui::FEATURE_ALL`] when external npm component packages,
/// dynamic template/asset registration, or unreadable/unparseable/oversized
/// scripts are present, and still allows explicit `bundler.define` overrides in
/// `config.json`.
pub(crate) fn derive_press_runtime_features(
    component_sources: &[String],
    root_bundle: Option<&RootBundleEntry>,
    page_bundles: &[PageBundleEntry],
    extra_html: &[&str],
    config_dir: &Path,
) -> u32 {
    let mut mask = webui::FEATURE_HYDRATE;
    let mut scanned = 0_usize;
    let mut pending_scripts: Vec<PathBuf> = Vec::new();
    let mut scanner = StaticImportScanner::new();

    for html in extra_html {
        scan_press_html_features(html, &mut mask);
    }

    for source in component_sources {
        let path = Path::new(source);
        if !path.is_dir()
            || !scan_press_dir_features(path, &mut mask, &mut scanned, &mut pending_scripts)
        {
            return webui::FEATURE_ALL;
        }
    }

    if let Some(root) = root_bundle {
        if let Some(script) = &root.script_path {
            pending_scripts.push(script.clone());
        }
        pending_scripts.extend(root.component_scripts.iter().cloned());
    }

    let inline_path = config_dir.join("<inline-script>.ts");
    for page in page_bundles {
        pending_scripts.extend(page.component_scripts.iter().cloned());
        for script in &page.explicit_scripts {
            match script {
                ScriptSource::Inline(code) => {
                    if !scan_press_script_text(
                        &mut scanner,
                        &inline_path,
                        code,
                        &mut mask,
                        &mut pending_scripts,
                    ) {
                        return webui::FEATURE_ALL;
                    }
                }
                ScriptSource::File(rel) => {
                    pending_scripts.push(config_dir.join(rel));
                }
            }
        }
    }

    let mut visited_scripts: HashSet<PathBuf> = HashSet::with_capacity(pending_scripts.len());
    while let Some(path) = pending_scripts.pop() {
        let Ok(resolved) = resolve_existing_path(&path) else {
            return webui::FEATURE_ALL;
        };
        if !visited_scripts.insert(resolved.clone()) {
            continue;
        }
        if has_allowed_extension(&resolved, FEATURE_SCAN_NON_SCRIPT_EXTENSIONS) {
            continue;
        }
        if !has_allowed_extension(&resolved, FEATURE_SCAN_SCRIPT_EXTENSIONS) {
            return webui::FEATURE_ALL;
        }
        let Some(text) = read_feature_scan_file(&resolved, &mut scanned) else {
            return webui::FEATURE_ALL;
        };
        if !scan_press_script_text(
            &mut scanner,
            &resolved,
            &text,
            &mut mask,
            &mut pending_scripts,
        ) {
            return webui::FEATURE_ALL;
        }
    }

    mask
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn derive_press_runtime_features_drops_unused_bits_and_fails_closed_for_npm() -> TestResult {
        let dir = tempfile::tempdir()?;
        fs::create_dir_all(dir.path().join("my-card"))?;
        fs::write(
            dir.path().join("my-card/my-card.html"),
            "<section><if condition=\"open\"><p>{{title}}</p></if></section>",
        )?;
        fs::write(dir.path().join("my-card/my-card.ts"), "export {};")?;

        let local = derive_press_runtime_features(
            &[dir.path().to_string_lossy().into_owned()],
            None,
            &[],
            &[],
            dir.path(),
        );
        assert_eq!(
            local,
            webui::FEATURE_HYDRATE | webui::FEATURE_CONDITIONS | webui::FEATURE_CLIENT_MOUNT
        );
        assert_eq!(local & webui::FEATURE_STREAMING, 0);
        assert_eq!(local & webui::FEATURE_FOR, 0);
        assert_eq!(local & webui::FEATURE_RAW_HTML, 0);

        // External npm component package fails closed to FEATURE_ALL.
        let with_npm = derive_press_runtime_features(
            &[
                dir.path().to_string_lossy().into_owned(),
                "@mai-ui/button".to_string(),
            ],
            None,
            &[],
            &[],
            dir.path(),
        );
        assert_eq!(with_npm, webui::FEATURE_ALL);

        // External npm import inside a page script also fails closed to FEATURE_ALL.
        let with_npm_script = derive_press_runtime_features(
            &[dir.path().to_string_lossy().into_owned()],
            None,
            &[PageBundleEntry {
                id: 0,
                page_path: "/".to_string(),
                component_scripts: Vec::new(),
                explicit_scripts: vec![ScriptSource::Inline(
                    "import '@mai-ui/button/define.js';".to_string(),
                )],
            }],
            &[],
            dir.path(),
        );
        assert_eq!(with_npm_script, webui::FEATURE_ALL);

        // Non-ASCII JS, sibling .js -> .ts imports, unbundled .test.ts files, and boolean :prop bindings.
        let rich = tempfile::tempdir()?;
        fs::create_dir_all(rich.path().join("my-btn"))?;
        fs::create_dir_all(rich.path().join("helper"))?;
        fs::write(
            rich.path().join("my-btn/my-btn.html"),
            "<button :disabled=\"{{busy}}\">Go</button>",
        )?;
        fs::write(
            rich.path().join("my-btn/my-btn.ts"),
            "const café = 1;\nimport '../helper/util.js';\nexport { café };\n",
        )?;
        fs::write(
            rich.path().join("helper/util.ts"),
            "export const ok = true;",
        )?;
        fs::write(
            rich.path().join("my-btn/my-btn.test.ts"),
            "import { test } from '@playwright/test';\nexport { test };\n",
        )?;
        let rich_mask = derive_press_runtime_features(
            &[rich.path().to_string_lossy().into_owned()],
            None,
            &[],
            &[],
            rich.path(),
        );
        assert_eq!(
            rich_mask,
            webui::FEATURE_HYDRATE | webui::FEATURE_CONDITIONS | webui::FEATURE_CLIENT_MOUNT
        );

        // Re-export barrels, defineComponentAsset, and .mts/.cjs dependencies fail closed appropriately.
        let barrel = tempfile::tempdir()?;
        fs::write(
            barrel.path().join("entry.ts"),
            "export { Widget } from './reexport.mts';\n",
        )?;
        fs::write(
            barrel.path().join("reexport.mts"),
            "export * from '@vendor/widgets';\n",
        )?;
        assert_eq!(
            derive_press_runtime_features(
                &[],
                Some(&RootBundleEntry {
                    script_path: Some(barrel.path().join("entry.ts")),
                    component_scripts: Vec::new(),
                }),
                &[],
                &[],
                barrel.path(),
            ),
            webui::FEATURE_ALL
        );

        assert_eq!(
            derive_press_runtime_features(
                &[dir.path().to_string_lossy().into_owned()],
                None,
                &[PageBundleEntry {
                    id: 0,
                    page_path: "/".to_string(),
                    component_scripts: Vec::new(),
                    explicit_scripts: vec![ScriptSource::Inline(
                        "import { defineComponentAsset } from '@microsoft/webui-framework/component-asset-runtime.js'; defineComponentAsset(a);".to_string(),
                    )],
                }],
                &[],
                dir.path(),
            ),
            webui::FEATURE_ALL
        );

        // Carriage-return/form-feed before `?attr` and components inside `dist/` are scanned.
        let cr_dist = tempfile::tempdir()?;
        fs::create_dir_all(cr_dist.path().join("dist/cr-btn"))?;
        fs::write(
            cr_dist.path().join("dist/cr-btn/cr-btn.html"),
            "<button\r?disabled=\"{{busy}}\">Go</button>",
        )?;
        assert_eq!(
            derive_press_runtime_features(
                &[cr_dist.path().to_string_lossy().into_owned()],
                None,
                &[],
                &[],
                cr_dist.path(),
            ),
            webui::FEATURE_HYDRATE | webui::FEATURE_CONDITIONS | webui::FEATURE_CLIENT_MOUNT
        );

        // Semicolonless consecutive imports, commented `from` / `export /* ... */`,
        // CommonJS `require(...)`, computed/concatenated `import(...)`/`require(...)`,
        // template `${...}` imports, regex literals containing quotes, and non-ASCII
        // ECMAScript whitespace (U+00A0, U+2028, U+2029) all fail closed.
        for script in [
            "import { A } from '@vendor/a'\nimport { B } from '@microsoft/webui-framework'\n",
            "import { A } from /* vendor */ '@vendor/a';\n",
            "export /* shared */ { Widget } from /* vendor */ '@vendor/widgets';\n",
            "const w = require('@vendor/widgets');\n",
            "const dyn = import(`./chunks/${name}.js`);\n",
            "const concatImp = import('./my-card/my-card' + '.runtime.js');\n",
            "const concatReq = require('./my-card/my-card' + '.runtime.js');\n",
            "const tpl = `prefix ${await import('@vendor/widgets')} suffix`;\n",
            "const re = /'/; import '@vendor/widgets';\n",
            "const re2 = /[/*]/; import '@vendor/widgets';\n",
            "const re3 = /\\'/; import '@vendor/widgets';\n",
            "import { export as x, from as y } from '@vendor/widgets';\n",
            "if (ready) /'/.test(label); import '@vendor/widgets';\n",
            "n++ / 2; import '@vendor/widgets';\n",
            "// comment\rimport '@vendor/widgets';\n",
            "// comment\u{2028}import '@vendor/widgets';\n",
            "// comment\u{2029}import '@vendor/widgets';\n",
            "import\u{00A0}'@vendor/widgets';\n",
            "import\u{2028}'@vendor/widgets';\n",
            "import\u{00A0}{ A }\u{00A0}from\u{00A0}'@vendor/widgets';\n",
            "import\u{2028}{ A }\u{2028}from\u{2028}'@vendor/widgets';\n",
            "export\u{00A0}*\u{00A0}from\u{00A0}'@vendor/widgets';\n",
            "export\u{2028}{ A }\u{2028}from\u{2028}'@vendor/widgets';\n",
        ] {
            assert_eq!(
                derive_press_runtime_features(
                    &[dir.path().to_string_lossy().into_owned()],
                    None,
                    &[PageBundleEntry {
                        id: 0,
                        page_path: "/".to_string(),
                        component_scripts: Vec::new(),
                        explicit_scripts: vec![ScriptSource::Inline(script.to_string())],
                    }],
                    &[],
                    dir.path(),
                ),
                webui::FEATURE_ALL,
                "expected FEATURE_ALL fail-closed for script: {script}"
            );
        }

        // Ambiguous extensionless candidates (both .ts and .js) fail closed, and
        // actual bundled component_scripts (even named *.test.ts) are always seeded.
        let ambig = tempfile::tempdir()?;
        fs::write(ambig.path().join("entry.ts"), "import './dup';\n")?;
        fs::write(ambig.path().join("dup.js"), "export const a = 1;\n")?;
        fs::write(ambig.path().join("dup.ts"), "import '@vendor/widgets';\n")?;
        assert_eq!(
            derive_press_runtime_features(
                &[],
                Some(&RootBundleEntry {
                    script_path: Some(ambig.path().join("entry.ts")),
                    component_scripts: Vec::new(),
                }),
                &[],
                &[],
                ambig.path(),
            ),
            webui::FEATURE_ALL
        );

        let bundled_test = tempfile::tempdir()?;
        let test_comp_script = bundled_test.path().join("my-card.test.ts");
        fs::write(&test_comp_script, "import '@vendor/widgets';\n")?;
        assert_eq!(
            derive_press_runtime_features(
                &[bundled_test.path().to_string_lossy().into_owned()],
                Some(&RootBundleEntry {
                    script_path: None,
                    component_scripts: vec![test_comp_script],
                }),
                &[],
                &[],
                bundled_test.path(),
            ),
            webui::FEATURE_ALL
        );
        Ok(())
    }

    #[test]
    fn explicit_js_and_jsx_specifiers_prefer_ts_before_tsx_matching_rolldown() -> TestResult {
        for ext in ["js", "jsx"] {
            let dir = tempfile::tempdir()?;
            fs::write(
                dir.path().join("entry.ts"),
                format!("import './helper.{ext}';\n"),
            )?;
            fs::write(dir.path().join("helper.ts"), "import '@vendor/widgets';\n")?;
            fs::write(
                dir.path().join("helper.tsx"),
                "export const benign = true;\n",
            )?;

            let mask = derive_press_runtime_features(
                &[],
                Some(&RootBundleEntry {
                    script_path: Some(dir.path().join("entry.ts")),
                    component_scripts: Vec::new(),
                }),
                &[],
                &[],
                dir.path(),
            );
            assert_eq!(
                mask,
                webui::FEATURE_ALL,
                "explicit .{ext} import must resolve .ts before .tsx"
            );
        }
        Ok(())
    }
}
