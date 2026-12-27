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
use webui_protocol::html_scan::{
    find_cdata_end, find_comment_end, find_raw_text_close, find_tag_close, is_raw_text_element,
    parse_html_tag, ForeignNamespaceStack, HtmlAttrs,
};

use crate::bundler::{
    has_allowed_extension, resolve_existing_path, PageBundleEntry, RootBundleEntry, ScriptSource,
};

/// HTML inputs split by whether `<pre>` blocks are protected at compile time
/// (`build.rs::protect_pre_blocks` protects only markdown `page_contents`).
#[derive(Clone, Copy, Default)]
pub(crate) struct PressHtmlInputs<'a> {
    pub(crate) template_and_regions: &'a [&'a str],
    pub(crate) page_contents: &'a [&'a str],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HtmlScanKind {
    Component,
    TemplateOrRegion,
    PageContent,
}

const MAX_FEATURE_SCAN_FILES: usize = 2_048;
const MAX_FEATURE_SCAN_BYTES: u64 = 2 * 1024 * 1024;

const FEATURE_SCAN_SCRIPT_EXTENSIONS: &[&str] =
    &["tsx", "ts", "mts", "cts", "jsx", "js", "mjs", "cjs"];
const FEATURE_SCAN_NON_SCRIPT_EXTENSIONS: &[&str] = &[
    "css", "html", "json", "svg", "png", "jpg", "jpeg", "webp", "gif", "woff", "woff2", "txt",
];

const ALL_HTML_FEATURE_BITS: u32 = webui::FEATURE_FOR
    | webui::FEATURE_RAW_HTML
    | webui::FEATURE_CLIENT_MOUNT
    | webui::FEATURE_STREAMING
    | webui::FEATURE_CONDITIONS
    | webui::FEATURE_FORMS
    | webui::FEATURE_LAZY
    | webui::FEATURE_WORK_POLICY;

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
        // Fail closed when a directory contains (or cannot be checked for)
        // `package.json`, since Rolldown resolves `browser`/`module`/`main`
        // before falling back to `index.*`.
        if !matches!(target.join("package.json").try_exists(), Ok(false)) {
            return None;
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

fn apply_tag_attr_features(tag: &str, attrs: &str, mask: &mut u32) {
    const ATTR_BITS: u32 = webui::FEATURE_CONDITIONS
        | webui::FEATURE_CLIENT_MOUNT
        | webui::FEATURE_FORMS
        | webui::FEATURE_LAZY
        | webui::FEATURE_WORK_POLICY;
    if (*mask & ATTR_BITS) == ATTR_BITS {
        return;
    }
    let is_if = tag.eq_ignore_ascii_case("if");
    for attr in HtmlAttrs::new(attrs) {
        let name = attr.name;
        if is_if && name.eq_ignore_ascii_case("lazy") {
            *mask |= webui::FEATURE_CONDITIONS | webui::FEATURE_CLIENT_MOUNT | webui::FEATURE_LAZY;
        } else if name.eq_ignore_ascii_case("w-hydrate") || name.eq_ignore_ascii_case("w-render") {
            *mask |= webui::FEATURE_WORK_POLICY;
        } else if name.starts_with('?') {
            *mask |= webui::FEATURE_CONDITIONS | webui::FEATURE_CLIENT_MOUNT;
        } else if name.starts_with(':') {
            if name.eq_ignore_ascii_case(":checked")
                || name.eq_ignore_ascii_case(":indeterminate")
                || name.eq_ignore_ascii_case(":selected")
            {
                *mask |=
                    webui::FEATURE_CONDITIONS | webui::FEATURE_CLIENT_MOUNT | webui::FEATURE_FORMS;
            } else if name.eq_ignore_ascii_case(":disabled")
                || name.eq_ignore_ascii_case(":readonly")
                || name.eq_ignore_ascii_case(":read-only")
                || name.eq_ignore_ascii_case(":multiple")
            {
                *mask |= webui::FEATURE_CONDITIONS | webui::FEATURE_CLIENT_MOUNT;
            } else if name.eq_ignore_ascii_case(":value") {
                *mask |= webui::FEATURE_FORMS;
            }
        }
        if (*mask & ATTR_BITS) == ATTR_BITS {
            return;
        }
    }
}

fn apply_tag_name_features(tag: &str, kind: HtmlScanKind, mask: &mut u32) {
    if tag.eq_ignore_ascii_case("for") {
        *mask |= webui::FEATURE_FOR | webui::FEATURE_CLIENT_MOUNT;
    } else if tag.eq_ignore_ascii_case("if") {
        *mask |= webui::FEATURE_CONDITIONS | webui::FEATURE_CLIENT_MOUNT;
    } else if tag.eq_ignore_ascii_case("boundary") {
        *mask |= webui::FEATURE_STREAMING;
    } else if tag.eq_ignore_ascii_case("input")
        || tag.eq_ignore_ascii_case("textarea")
        || tag.eq_ignore_ascii_case("select")
        || tag.eq_ignore_ascii_case("option")
    {
        *mask |= webui::FEATURE_FORMS;
    } else if kind == HtmlScanKind::Component
        && (tag
            .as_bytes()
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"link"))
            || tag
                .as_bytes()
                .get(..5)
                .is_some_and(|p| p.eq_ignore_ascii_case(b"style")))
    {
        *mask |= webui::FEATURE_CLIENT_MOUNT;
    }
}

/// Single-pass HTML5 scanner reusing `webui_protocol::html_scan` (with
/// `ForeignNamespaceStack` for `<svg>`/`<math>` integration points and
/// `find_raw_text_close` for double-escaped `<script>`), exiting immediately
/// once all HTML-derivable feature bits are already set.
fn scan_press_html_features(text: &str, kind: HtmlScanKind, mask: &mut u32) {
    if (*mask & ALL_HTML_FEATURE_BITS) == ALL_HTML_FEATURE_BITS {
        return;
    }
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut ns = ForeignNamespaceStack::new();
    while i < bytes.len() {
        if (*mask & ALL_HTML_FEATURE_BITS) == ALL_HTML_FEATURE_BITS {
            return;
        }
        if bytes[i] == b'{'
            && (*mask & webui::FEATURE_RAW_HTML) == 0
            && bytes[i..].starts_with(b"{{{")
        {
            *mask |= webui::FEATURE_RAW_HTML;
            i += 3;
            continue;
        }
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"<!--") {
            i = find_comment_end(bytes, i + 4);
            continue;
        }
        if !ns.is_html_context() && bytes[i..].starts_with(b"<![CDATA[") {
            i = find_cdata_end(bytes, i + 9);
            continue;
        }
        if bytes[i..].starts_with(b"<!") {
            i = find_tag_close(bytes, i).map_or(bytes.len(), |c| c + 1);
            continue;
        }
        let Some(tag) = parse_html_tag(text, i) else {
            i += 1;
            continue;
        };
        let tag_open = i;
        i = tag.end;
        if tag.closing {
            ns.exit_tag(tag.name);
            continue;
        }
        let in_html = ns.is_html_context();
        apply_tag_name_features(tag.name, kind, mask);
        if !tag.attrs.is_empty() {
            apply_tag_attr_features(tag.name, tag.attrs, mask);
        }
        if !tag.self_closing && in_html {
            if is_raw_text_element(tag.name) {
                let close_end = find_raw_text_close(bytes, i, tag.name);
                if (*mask & webui::FEATURE_RAW_HTML) == 0 && text[i..close_end].contains("{{{") {
                    *mask |= webui::FEATURE_RAW_HTML;
                }
                i = close_end;
                continue;
            }
            // Match `build.rs::protect_pre_blocks` exactly: only lowercase
            // `<pre>` with a matching lowercase `</pre>` in markdown
            // `page_contents` is protected from compilation.
            if kind == HtmlScanKind::PageContent
                && tag.name == "pre"
                && matches!(
                    bytes.get(tag_open + 4),
                    Some(b'>' | b' ' | b'\t' | b'\n' | b'\r')
                )
            {
                if let Some(rel_end) = text[tag_open..].find("</pre>") {
                    i = tag_open + rel_end + "</pre>".len();
                    continue;
                }
            }
        }
        ns.enter_tag(tag.name, tag.attrs, tag.self_closing);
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

/// Return true if `text` contains a `\u` Unicode escape outside string
/// literals, template text, and comments (which can obscure identifier names
/// such as `regis\u0074erTemplateData`).
fn has_escaped_identifier(text: &str) -> bool {
    if !text.contains("\\u") {
        return false;
    }
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'`' => return true,
            b'\'' | b'"' => {
                let q = bytes[i];
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(bytes.len());
                        continue;
                    }
                    if bytes[i] == q {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = bytes[i + 2..]
                    .windows(2)
                    .position(|w| w == b"*/")
                    .map_or(bytes.len(), |pos| i + 2 + pos + 2);
            }
            b'\\' if bytes.get(i + 1) == Some(&b'u') => return true,
            _ => i += 1,
        }
    }
    false
}

fn is_dynamic_registration_specifier(specifier: &str) -> bool {
    specifier.starts_with("@microsoft/webui-framework/template-registry")
        || specifier.starts_with("@microsoft/webui-framework/component-asset-runtime")
}

fn apply_internal_specifier_features(specifier: &str, mask: &mut u32) {
    if specifier == "@microsoft/webui-delivery"
        || specifier.starts_with("@microsoft/webui-delivery/")
        || specifier.starts_with("@microsoft/webui-framework/lazy")
        || specifier.starts_with("@microsoft/webui-framework/virtual/")
    {
        *mask |= webui::FEATURE_CLIENT_MOUNT;
    }
    if specifier.starts_with("@microsoft/webui-framework/streaming") {
        *mask |= webui::FEATURE_STREAMING;
    }
    if specifier.starts_with("@microsoft/webui-framework/form") {
        *mask |= webui::FEATURE_FORMS;
    }
}

struct ScriptWorklist {
    pending: Vec<PathBuf>,
    queued: HashSet<PathBuf>,
}

impl ScriptWorklist {
    fn new() -> Self {
        Self {
            pending: Vec::new(),
            queued: HashSet::new(),
        }
    }

    /// Deduplicate on enqueue and bound queued work to `MAX_FEATURE_SCAN_FILES`.
    fn enqueue(&mut self, path: PathBuf) -> bool {
        if !self.queued.insert(path.clone()) {
            return true;
        }
        if self.queued.len() > MAX_FEATURE_SCAN_FILES {
            return false;
        }
        self.pending.push(path);
        true
    }
}

/// Scan script text using `StaticImportScanner::scan_ownership()`, returning
/// `false` when it must fail closed to `FEATURE_ALL` (dynamic template/asset
/// registration, escaped identifiers, external npm component imports, parse
/// errors, or computed `import()`/`require()`/`.define()`) and queuing relative
/// dependency edges for bounded transitive inspection.
fn scan_press_script_text(
    scanner: &mut StaticImportScanner,
    path: &Path,
    text: &str,
    mask: &mut u32,
    worklist: &mut ScriptWorklist,
) -> bool {
    if text.contains("registerTemplate")
        || text.contains("defineComponentAsset")
        || has_escaped_identifier(text)
    {
        return false;
    }
    if text.contains("createElement") || text.contains("lazy.webui") {
        *mask |= webui::FEATURE_CLIENT_MOUNT;
    }
    if text.contains("WebUIFormElement") {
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
            if !worklist.enqueue(resolved) {
                return false;
            }
        } else if is_dynamic_registration_specifier(&specifier) {
            return false;
        } else if is_known_internal_package(&specifier) {
            apply_internal_specifier_features(&specifier, mask);
        } else {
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
    worklist: &mut ScriptWorklist,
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
                scan_press_html_features(&text, HtmlScanKind::Component, mask);
            } else if FEATURE_SCAN_SCRIPT_EXTENSIONS.contains(&ext) {
                let name = entry.file_name();
                if !is_non_runtime_script_name(&name.to_string_lossy()) {
                    let Ok(resolved) = resolve_existing_path(&path) else {
                        return false;
                    };
                    if *scanned + worklist.queued.len() >= MAX_FEATURE_SCAN_FILES
                        || !worklist.enqueue(resolved)
                    {
                        return false;
                    }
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
    html_inputs: PressHtmlInputs<'_>,
    config_dir: &Path,
) -> u32 {
    let mut mask = webui::FEATURE_HYDRATE;
    let mut scanned = 0_usize;
    let mut worklist = ScriptWorklist::new();
    let mut scanner = StaticImportScanner::new();

    for html in html_inputs.template_and_regions {
        scan_press_html_features(html, HtmlScanKind::TemplateOrRegion, &mut mask);
    }
    for html in html_inputs.page_contents {
        scan_press_html_features(html, HtmlScanKind::PageContent, &mut mask);
    }

    for source in component_sources {
        let path = Path::new(source);
        if !path.is_dir() || !scan_press_dir_features(path, &mut mask, &mut scanned, &mut worklist)
        {
            return webui::FEATURE_ALL;
        }
    }

    if let Some(root) = root_bundle {
        if let Some(script) = &root.script_path {
            let Ok(resolved) = resolve_existing_path(script) else {
                return webui::FEATURE_ALL;
            };
            if !worklist.enqueue(resolved) {
                return webui::FEATURE_ALL;
            }
        }
        for script in &root.component_scripts {
            let Ok(resolved) = resolve_existing_path(script) else {
                return webui::FEATURE_ALL;
            };
            if !worklist.enqueue(resolved) {
                return webui::FEATURE_ALL;
            }
        }
    }

    let inline_path = config_dir.join("<inline-script>.ts");
    for page in page_bundles {
        for script in &page.component_scripts {
            let Ok(resolved) = resolve_existing_path(script) else {
                return webui::FEATURE_ALL;
            };
            if !worklist.enqueue(resolved) {
                return webui::FEATURE_ALL;
            }
        }
        for script in &page.explicit_scripts {
            match script {
                ScriptSource::Inline(code) => {
                    scanned += 1;
                    if scanned > MAX_FEATURE_SCAN_FILES
                        || (code.len() as u64) > MAX_FEATURE_SCAN_BYTES
                        || !scan_press_script_text(
                            &mut scanner,
                            &inline_path,
                            code,
                            &mut mask,
                            &mut worklist,
                        )
                    {
                        return webui::FEATURE_ALL;
                    }
                }
                ScriptSource::File(rel) => {
                    let Ok(resolved) = resolve_existing_path(&config_dir.join(rel)) else {
                        return webui::FEATURE_ALL;
                    };
                    if !worklist.enqueue(resolved) {
                        return webui::FEATURE_ALL;
                    }
                }
            }
        }
    }

    while let Some(resolved) = worklist.pending.pop() {
        if has_allowed_extension(&resolved, FEATURE_SCAN_NON_SCRIPT_EXTENSIONS) {
            continue;
        }
        if !has_allowed_extension(&resolved, FEATURE_SCAN_SCRIPT_EXTENSIONS) {
            return webui::FEATURE_ALL;
        }
        let Some(text) = read_feature_scan_file(&resolved, &mut scanned) else {
            return webui::FEATURE_ALL;
        };
        if !scan_press_script_text(&mut scanner, &resolved, &text, &mut mask, &mut worklist) {
            return webui::FEATURE_ALL;
        }
    }

    mask
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

    fn html<'a>(template_and_regions: &'a [&'a str]) -> PressHtmlInputs<'a> {
        PressHtmlInputs {
            template_and_regions,
            page_contents: &[],
        }
    }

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
            PressHtmlInputs::default(),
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
            PressHtmlInputs::default(),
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
            PressHtmlInputs::default(),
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
            PressHtmlInputs::default(),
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
                PressHtmlInputs::default(),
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
                PressHtmlInputs::default(),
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
                PressHtmlInputs::default(),
                cr_dist.path(),
            ),
            webui::FEATURE_HYDRATE | webui::FEATURE_CONDITIONS | webui::FEATURE_CLIENT_MOUNT
        );

        // Semicolonless consecutive imports, commented `from` / `export /* ... */`,
        // CommonJS `require(...)`, computed/concatenated `import(...)`/`require(...)`,
        // template `${...}` imports, regex literals containing quotes, non-ASCII
        // ECMAScript whitespace (U+00A0, U+2028, U+2029), escaped registration
        // identifiers, and template-registry imports all fail closed.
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
            "import * as runtime from '@microsoft/webui-framework'; runtime.regis\\u0074erTemplateData({});\n",
            "import * as runtime from '@microsoft/webui-framework'; const s = `${runtime.regis\\u0074erTemplateData({})}`;\n",
            "import '@microsoft/webui-framework/template-registry.js';\n",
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
                    PressHtmlInputs::default(),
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
                PressHtmlInputs::default(),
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
                PressHtmlInputs::default(),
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
                PressHtmlInputs::default(),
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

    #[test]
    fn directory_import_with_package_json_fails_closed() -> TestResult {
        let dir = tempfile::tempdir()?;
        fs::create_dir_all(dir.path().join("helpers"))?;
        fs::write(dir.path().join("entry.ts"), "import './helpers';\n")?;
        fs::write(
            dir.path().join("helpers/package.json"),
            r#"{"main":"./alt.js"}"#,
        )?;
        fs::write(
            dir.path().join("helpers/index.ts"),
            "export const ok = 1;\n",
        )?;
        fs::write(
            dir.path().join("helpers/alt.js"),
            "import '@vendor/widgets';\n",
        )?;

        let mask = derive_press_runtime_features(
            &[],
            Some(&RootBundleEntry {
                script_path: Some(dir.path().join("entry.ts")),
                component_scripts: Vec::new(),
            }),
            &[],
            PressHtmlInputs::default(),
            dir.path(),
        );
        assert_eq!(mask, webui::FEATURE_ALL);
        Ok(())
    }

    #[test]
    fn component_style_or_link_enables_client_mount_while_prose_and_code_blocks_stay_pruned(
    ) -> TestResult {
        // Prose question marks and protected markdown `<pre>` blocks in page_contents stay pruned.
        let page_only = derive_press_runtime_features(
            &[],
            None,
            &[],
            PressHtmlInputs {
                template_and_regions: &[
                    "<html><head><link rel=\"stylesheet\" href=\"/site.css\"></head><body>{{{page.content}}}</body></html>",
                ],
                page_contents: &[
                    "<p>Why ?</p><pre><code>input:checked { color: red; }\n{{{raw}}}\n</code></pre>",
                ],
            },
            Path::new("."),
        );
        assert_eq!(page_only, webui::FEATURE_HYDRATE | webui::FEATURE_RAW_HTML);

        let page_content_only = derive_press_runtime_features(
            &[],
            None,
            &[],
            PressHtmlInputs {
                template_and_regions: &[
                    "<html><head><link rel=\"stylesheet\" href=\"/site.css\"></head><body></body></html>",
                ],
                page_contents: &[
                    "<p>Why ?</p><pre><code>input:checked { color: red; }\n{{{raw}}}\n</code></pre>",
                ],
            },
            Path::new("."),
        );
        assert_eq!(page_content_only, webui::FEATURE_HYDRATE);

        // Uppercase `<PRE>` or mixed-case `</PRE>` in page_contents is NOT protected by
        // `build.rs::protect_pre_blocks`, so live directives inside it must still be scanned.
        for snippet in [
            "<PRE><for each=\"x in xs\"><span>{{x}}</span></for></PRE>",
            "<pre><for each=\"x in xs\"><span>{{x}}</span></for></PRE>",
        ] {
            let uppercase_pre = derive_press_runtime_features(
                &[],
                None,
                &[],
                PressHtmlInputs {
                    template_and_regions: &[],
                    page_contents: &[snippet],
                },
                Path::new("."),
            );
            assert_eq!(
                uppercase_pre,
                webui::FEATURE_HYDRATE | webui::FEATURE_FOR | webui::FEATURE_CLIENT_MOUNT,
                "unprotected {snippet} must retain repeat bits"
            );
        }

        // Live `<for>` inside a region `<pre>` is NOT protected by `protect_pre_blocks` and must retain repeat bits.
        let region_pre = derive_press_runtime_features(
            &[],
            None,
            &[],
            html(&["<pre><for each=\"line in lines\"><span>{{line}}</span></for></pre>"]),
            Path::new("."),
        );
        assert_eq!(
            region_pre,
            webui::FEATURE_HYDRATE | webui::FEATURE_FOR | webui::FEATURE_CLIENT_MOUNT
        );

        // Component templates with <style>, <link>, or <link-*> / <style-*> prefix tags keep client HTML.
        for snippet in [
            "<style>.card { color: red; }</style><div class=\"card\">{{title}}</div>",
            "<link rel=\"stylesheet\" href=\"./card.css\"><div>{{title}}</div>",
            "<link-button>{{title}}</link-button>",
        ] {
            let dir = tempfile::tempdir()?;
            fs::create_dir_all(dir.path().join("styled-card"))?;
            fs::write(dir.path().join("styled-card/styled-card.html"), snippet)?;
            fs::write(
                dir.path().join("styled-card/styled-card.ts"),
                "export class StyledCard {}\n",
            )?;
            let mask = derive_press_runtime_features(
                &[dir.path().to_string_lossy().into_owned()],
                None,
                &[],
                PressHtmlInputs::default(),
                dir.path(),
            );
            assert_eq!(
                mask,
                webui::FEATURE_HYDRATE | webui::FEATURE_CLIENT_MOUNT,
                "component template with style/link must retain FEATURE_CLIENT_MOUNT: {snippet}"
            );
        }
        Ok(())
    }

    #[test]
    fn raw_text_elements_custom_tag_delimiters_escaped_specifiers_and_inline_limits() -> TestResult
    {
        // `<script>` inside `<textarea>` is RCDATA text, `</textarea/>` closes raw text,
        // and double-escaped `<script><!-- <script></script><textarea></script>` stays inside script.
        for snippet in [
            "<textarea><script></textarea><for each=\"x in xs\"><li>{{x}}</li></for>",
            "<textarea></textarea/><for each=\"x in xs\"><li>{{x}}</li></for>",
        ] {
            let rcdata_mask =
                derive_press_runtime_features(&[], None, &[], html(&[snippet]), Path::new("."));
            assert_eq!(
                rcdata_mask,
                webui::FEATURE_HYDRATE
                    | webui::FEATURE_FORMS
                    | webui::FEATURE_FOR
                    | webui::FEATURE_CLIENT_MOUNT,
                "unexpected mask for {snippet}"
            );
        }

        let double_escaped_script = derive_press_runtime_features(
            &[],
            None,
            &[],
            html(&[
                "<script><!-- <script></script><textarea></script><for each=\"x in xs\"><li>{{x}}</li></for>",
            ]),
            Path::new("."),
        );
        assert_eq!(
            double_escaped_script,
            webui::FEATURE_HYDRATE | webui::FEATURE_FOR | webui::FEATURE_CLIENT_MOUNT
        );

        // Raw bindings (`{{{...}}}`) inside raw-text elements like `<style>` must still set FEATURE_RAW_HTML.
        let raw_in_style = derive_press_runtime_features(
            &[],
            None,
            &[],
            html(&["<style>.x { color: {{{color}}} }</style>"]),
            Path::new("."),
        );
        assert_eq!(
            raw_in_style,
            webui::FEATURE_HYDRATE | webui::FEATURE_RAW_HTML
        );

        // Foreign SVG/MathML `<textarea>` and `<noscript>` are not HTML raw-text elements,
        // while `<svg><foreignObject>` returns to HTML context where `<textarea>` IS RCDATA.
        let svg_mask = derive_press_runtime_features(
            &[],
            None,
            &[],
            html(&["<svg><textarea><if condition=\"show\"><g /></if></textarea></svg>"]),
            Path::new("."),
        );
        assert_ne!(svg_mask & webui::FEATURE_CONDITIONS, 0);
        assert_ne!(svg_mask & webui::FEATURE_CLIENT_MOUNT, 0);

        let foreign_object_mask = derive_press_runtime_features(
            &[],
            None,
            &[],
            html(&[
                "<svg><foreignObject><textarea></svg><style></textarea><for each=\"x in xs\"><li>{{x}}</li></for></foreignObject></svg>",
            ]),
            Path::new("."),
        );
        assert_ne!(foreign_object_mask & webui::FEATURE_FOR, 0);
        assert_ne!(foreign_object_mask & webui::FEATURE_CLIENT_MOUNT, 0);

        let math_mask = derive_press_runtime_features(
            &[],
            None,
            &[],
            html(&["<math><noscript><for each=\"x in xs\"><mi>{{x}}</mi></for></noscript></math>"]),
            Path::new("."),
        );
        assert_ne!(math_mask & webui::FEATURE_FOR, 0);
        assert_ne!(math_mask & webui::FEATURE_CLIENT_MOUNT, 0);

        // In HTML context (and SVG `<foreignObject>` HTML integration points), `<![CDATA[` is
        // parsed as a declaration ending at the first unquoted `>` (matching `html_parser.rs`),
        // whereas foreign content (`<svg>`) skips CDATA through `]]>`.
        for html_cdata in [
            "<![CDATA[><for each=\"item in items\"><span>{{item}}</span></for>]]>",
            "<svg><foreignObject><![CDATA[><for each=\"item in items\"><span>{{item}}</span></for>]]></foreignObject></svg>",
        ] {
            let html_cdata_mask =
                derive_press_runtime_features(&[], None, &[], html(&[html_cdata]), Path::new("."));
            assert_eq!(
                html_cdata_mask,
                webui::FEATURE_HYDRATE | webui::FEATURE_FOR | webui::FEATURE_CLIENT_MOUNT,
                "HTML-context declaration boundary must scan live <for> in: {html_cdata}"
            );
        }
        let svg_cdata_mask = derive_press_runtime_features(
            &[],
            None,
            &[],
            html(&[
                "<svg><![CDATA[><for each=\"item in items\"><span>{{item}}</span></for>]]></svg>",
            ]),
            Path::new("."),
        );
        assert_eq!(svg_cdata_mask, webui::FEATURE_HYDRATE);

        // Custom elements starting with `script` or `style` (e.g. `_`/`.` in tag name) must not skip bodies.
        let custom_tag_mask = derive_press_runtime_features(
            &[],
            None,
            &[],
            html(&[
                "<script_box-widget></script_box-widget><for each=\"x in xs\"><li>{{x}}</li></for><style.box-widget></style.box-widget><if condition=\"ok\"><p>hi</p></if>",
            ]),
            Path::new("."),
        );
        assert_eq!(
            custom_tag_mask,
            webui::FEATURE_HYDRATE
                | webui::FEATURE_FOR
                | webui::FEATURE_CONDITIONS
                | webui::FEATURE_CLIENT_MOUNT
        );

        // Unicode-escaped internal package specifiers must still enable their feature bits.
        let dir = tempfile::tempdir()?;
        let escaped_mask = derive_press_runtime_features(
            &[],
            None,
            &[PageBundleEntry {
                id: 0,
                page_path: "/".to_string(),
                component_scripts: Vec::new(),
                explicit_scripts: vec![ScriptSource::Inline(
                    "import '@microsoft/webui-framework/\\u0073treaming-runtime.js';\nimport '@microsoft/webui-framework/\\u0066orm.js';\nimport '@microsoft/webui-\\u0064elivery/router.js';\n"
                        .to_string(),
                )],
            }],
            PressHtmlInputs::default(),
            dir.path(),
        );
        assert_eq!(
            escaped_mask,
            webui::FEATURE_HYDRATE
                | webui::FEATURE_STREAMING
                | webui::FEATURE_FORMS
                | webui::FEATURE_CLIENT_MOUNT
        );

        // Oversized inline scripts fail closed to FEATURE_ALL before parsing.
        let oversized = "a".repeat((MAX_FEATURE_SCAN_BYTES as usize) + 1);
        let oversized_mask = derive_press_runtime_features(
            &[],
            None,
            &[PageBundleEntry {
                id: 0,
                page_path: "/".to_string(),
                component_scripts: Vec::new(),
                explicit_scripts: vec![ScriptSource::Inline(oversized)],
            }],
            PressHtmlInputs::default(),
            dir.path(),
        );
        assert_eq!(oversized_mask, webui::FEATURE_ALL);

        // Repeated shared imports across a fan-out chain are deduplicated on enqueue
        // so `pending` stays bounded by unique files rather than multiplying quadratically.
        let fanout = tempfile::tempdir()?;
        fs::write(fanout.path().join("leaf.ts"), "export const leaf = 1;\n")?;
        for idx in 0..8 {
            let mut src = String::new();
            for _ in 0..50 {
                src.push_str("import './leaf.js';\n");
            }
            if idx + 1 < 8 {
                src.push_str(&format!("import './node-{}.js';\n", idx + 1));
            }
            fs::write(fanout.path().join(format!("node-{idx}.ts")), src)?;
        }
        let fanout_mask = derive_press_runtime_features(
            &[],
            Some(&RootBundleEntry {
                script_path: Some(fanout.path().join("node-0.ts")),
                component_scripts: Vec::new(),
            }),
            &[],
            PressHtmlInputs::default(),
            fanout.path(),
        );
        assert_eq!(fanout_mask, webui::FEATURE_HYDRATE);
        Ok(())
    }
}
