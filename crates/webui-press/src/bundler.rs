// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! JavaScript bundling, local component script discovery, and script injection.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Instant;

use webui_dev_server::browser_build as webui_client_build;

use crate::error::{Error, Result};
use crate::types::BundlerConfig;

static BUNDLE_REBUILD_NONCE: AtomicU64 = AtomicU64::new(0);
const APPEARANCE_MODULE: &str = "\0webui-press:appearance.ts";
const WEBUI_TSCONFIG: &str =
    r#"{"compilerOptions":{"experimentalDecorators":true,"useDefineForClassFields":false}}"#;

/// Resolve a configured component source for the per-page builds.
///
/// Local paths are made absolute against `cwd` (the project root) because
/// `webui-discovery` resolves relative paths against the synthesized per-page
/// app directory, not the project. npm package names and scopes (e.g.
/// `@mai-ui`) are left bare so discovery resolves them from `node_modules`.
pub(crate) fn resolve_config_component_source(source: &str, cwd: &Path) -> String {
    if webui_discovery::is_local_source(source) {
        cwd.join(source).to_string_lossy().to_string()
    } else {
        source.to_string()
    }
}

const BUNDLE_SCRIPT_EXTENSIONS: &[&str] = &["js", "mjs", "jsx", "ts", "tsx"];
const SCRIPT_GRAPH_EXTENSIONS: &[&str] = &["js", "mjs", "jsx", "ts", "tsx"];

/// A page-level browser entry generated from local component scripts and
/// explicit `<script bundle>` sources.
#[derive(Debug, Clone)]
pub(crate) struct PageBundleEntry {
    /// Unique numeric ID used in the generated output filename.
    pub(crate) id: usize,
    /// The page path this bundle belongs to (retained for diagnostics).
    pub(crate) page_path: String,
    /// Local component scripts used by this page.
    pub(crate) component_scripts: Vec<PathBuf>,
    /// Explicit scripts from `<script bundle>` tags or custom page `scriptFile`.
    pub(crate) explicit_scripts: Vec<ScriptSource>,
}

/// Root browser entry for template chrome scripts shared by every page.
#[derive(Debug, Clone)]
pub(crate) struct RootBundleEntry {
    /// Template-level script such as `template/index.ts`.
    pub(crate) script_path: Option<PathBuf>,
    /// Local component scripts used by the template chrome.
    pub(crate) component_scripts: Vec<PathBuf>,
}

/// Local component script discovered from a component HTML file and optional
/// sibling TypeScript file.
#[derive(Debug, Clone)]
pub(crate) struct ComponentScript {
    html_content: String,
    script_path: PathBuf,
}

struct TempDirGuard {
    path: PathBuf,
}

pub(crate) struct BundleThread {
    handle: Option<std::thread::JoinHandle<Result<BundleResult>>>,
}

impl BundleThread {
    pub(crate) fn spawn<F>(build: F) -> Self
    where
        F: FnOnce() -> Result<BundleResult> + Send + 'static,
    {
        Self {
            handle: Some(std::thread::spawn(build)),
        }
    }

    pub(crate) fn join(mut self) -> Result<BundleResult> {
        let Some(handle) = self.handle.take() else {
            return Err(Error::Build("Bundle thread already joined".to_string()));
        };
        handle
            .join()
            .map_err(|_| Error::Build("Bundle thread panicked".to_string()))?
    }
}

impl Drop for BundleThread {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl TempDirGuard {
    fn new(path: PathBuf) -> Self {
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.path).ok();
    }
}

/// Source of a bundleable script.
#[derive(Debug, Clone)]
pub(crate) enum ScriptSource {
    /// Inline script content to bundle.
    Inline(String),
    /// A `src` attribute path (resolved relative to the config dir).
    File(String),
}

fn is_component_html_file(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == "html")
        && path
            .file_stem()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.contains('-'))
}

/// Discover local component scripts from component sources.
///
/// A script is considered the client entry for a component when a
/// `tag-name.html` file has a sibling `tag-name.ts` file. npm component
/// sources are skipped here because package custom-element imports are
/// explicit page script responsibility.
pub(crate) fn discover_component_scripts(
    component_sources: &[String],
) -> Result<BTreeMap<String, ComponentScript>> {
    let mut scripts = BTreeMap::new();
    for source in component_sources {
        let root = Path::new(source);
        if !root.is_dir() {
            continue;
        }
        collect_component_scripts(root, &mut scripts)?;
    }
    Ok(scripts)
}

/// Collect component script pairs from a directory tree (iterative).
fn collect_component_scripts(
    dir: &Path,
    scripts: &mut BTreeMap<String, ComponentScript>,
) -> Result<()> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let entries = fs::read_dir(&d)
            .map_err(|e| Error::Io(format!("Cannot read component dir {}: {e}", d.display())))?;
        for entry in entries {
            let entry = entry.map_err(|e| Error::Io(e.to_string()))?;
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if is_component_html_file(&path) {
                let Some(tag) = path.file_stem().and_then(|name| name.to_str()) else {
                    continue;
                };
                let script_path = path.with_extension("ts");
                if script_path.exists() {
                    let script_path = script_path.canonicalize().unwrap_or(script_path);
                    let html_content = fs::read_to_string(&path).map_err(|e| {
                        Error::Io(format!(
                            "Cannot read component template {}: {e}",
                            path.display()
                        ))
                    })?;
                    scripts.entry(tag.to_string()).or_insert(ComponentScript {
                        html_content,
                        script_path,
                    });
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn collect_component_scripts_for_html(
    html_fragments: &[&str],
    component_scripts: &BTreeMap<String, ComponentScript>,
) -> Result<Vec<PathBuf>> {
    if component_scripts.is_empty() {
        return Ok(Vec::new());
    }

    let mut pending = Vec::new();
    for html in html_fragments {
        push_custom_element_tags(html, component_scripts, &mut pending);
    }

    let mut seen_tags = HashSet::with_capacity(pending.len());
    let mut script_paths = Vec::new();
    let mut cursor = 0;
    while cursor < pending.len() {
        let tag = pending[cursor].clone();
        cursor += 1;
        if !seen_tags.insert(tag.clone()) {
            continue;
        }
        let Some(component) = component_scripts.get(&tag) else {
            continue;
        };
        script_paths.push(component.script_path.clone());
        push_custom_element_tags(&component.html_content, component_scripts, &mut pending);
    }

    Ok(script_paths)
}

pub(crate) fn page_bundle_signature(
    component_scripts: &[PathBuf],
    explicit_scripts: &[ScriptSource],
    config_dir: &Path,
) -> String {
    let mut signature =
        String::with_capacity(component_scripts.len() * 96 + explicit_scripts.len() * 96);
    let mut component_paths: Vec<String> = component_scripts
        .iter()
        .map(|path| path_for_js(path))
        .collect();
    component_paths.sort();
    component_paths.dedup();
    for path in component_paths {
        signature.push_str("component:");
        signature.push_str(&path);
        signature.push('\n');
    }
    for source in explicit_scripts {
        match source {
            ScriptSource::Inline(code) => {
                signature.push_str("inline:");
                signature.push_str(&format!("{:x}", fxhash_bytes(code.as_bytes())));
                signature.push('\n');
            }
            ScriptSource::File(path) => {
                let resolved = config_dir.join(path);
                let resolved = resolved.canonicalize().unwrap_or(resolved);
                signature.push_str("file:");
                signature.push_str(&path_for_js(&resolved));
                signature.push('\n');
            }
        }
    }
    signature
}

fn push_custom_element_tags(
    html: &str,
    component_scripts: &BTreeMap<String, ComponentScript>,
    tags: &mut Vec<String>,
) {
    let bytes = html.as_bytes();
    let mut cursor = 0;
    while cursor < bytes.len() {
        let Some(rel) = html[cursor..].find('<') else {
            break;
        };
        let tag_start = cursor + rel;
        let name_start = tag_start + 1;
        let Some(&first) = bytes.get(name_start) else {
            break;
        };

        if first == b'!' {
            if bytes.get(name_start + 1) == Some(&b'-') && bytes.get(name_start + 2) == Some(&b'-')
            {
                if let Some(end_rel) = html[name_start + 3..].find("-->") {
                    cursor = name_start + 3 + end_rel + 3;
                    continue;
                }
                break;
            }
            cursor = name_start + 1;
            continue;
        }

        if matches!(first, b'/' | b'?') {
            cursor = name_start + 1;
            continue;
        }

        let mut name_end = name_start;
        let mut has_hyphen = false;
        while name_end < bytes.len() && is_tag_name_byte(bytes[name_end]) {
            if bytes[name_end] == b'-' {
                has_hyphen = true;
            }
            name_end += 1;
        }

        if name_end == name_start {
            cursor = name_start + 1;
            continue;
        }

        let tag = &html[name_start..name_end];
        if tag == "script" || tag == "style" {
            let close = if tag == "script" {
                "</script>"
            } else {
                "</style>"
            };
            if let Some(end_rel) = html[name_end..].find(close) {
                cursor = name_end + end_rel + close.len();
                continue;
            }
            break;
        }

        if has_hyphen && component_scripts.contains_key(tag) {
            tags.push(tag.to_string());
        }

        cursor = name_end;
    }
}

fn is_tag_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-'
}

/// Bundle result returned by [`bundle_assets`].
pub(crate) struct BundleResult {
    /// Root script shared by every page, when the template has browser code.
    pub(crate) root_script: Option<String>,
    /// Number of local component scripts imported by page entries.
    pub(crate) component_count: usize,
    /// Number of page-specific import groups bundled.
    pub(crate) page_entry_count: usize,
    /// Map from page-bundle ID to relative output paths.
    ///
    /// Import-only entry wrappers are flattened to the chunks they
    /// import so pages do not pay a request for a `page-N.js` file that only
    /// forwards to shared chunks.
    pub(crate) script_map: HashMap<usize, Vec<String>>,
    /// Projection metadata validated once against the completed bundle.
    pub(crate) projection: webui::PreparedProjectionManifests,
    /// Exact generated-entry identities and served output URLs.
    pub(crate) preloads: BundlePreloadMap,
    /// Wall time spent producing and validating the client bundle.
    pub(crate) duration: std::time::Duration,
    /// Plain, typed native advisories from this bundle invocation.
    pub(crate) warnings: Vec<webui_client_build::BuildWarning>,
}

#[derive(Clone)]
pub(crate) struct BundlePreloadMap {
    projection: webui::PreparedProjectionManifests,
    root_entry: Option<PathBuf>,
    page_entries: HashMap<usize, PathBuf>,
    output_urls: Arc<BTreeMap<PathBuf, String>>,
}

impl BundlePreloadMap {
    fn empty(projection: webui::PreparedProjectionManifests) -> Self {
        Self {
            projection,
            root_entry: None,
            page_entries: HashMap::new(),
            output_urls: Arc::new(BTreeMap::new()),
        }
    }

    pub(crate) fn resolve(
        &self,
        existing_hrefs: &[String],
        page_entry_id: Option<usize>,
    ) -> (Vec<String>, Vec<webui::Diagnostic>) {
        let page_entry = page_entry_id.and_then(|id| self.page_entries.get(&id));
        match (self.root_entry.as_deref(), page_entry.map(PathBuf::as_path)) {
            (Some(root), Some(page)) => webui::resolve_generated_module_preloads(
                &self.projection,
                existing_hrefs,
                &[root, page],
                &self.output_urls,
            ),
            (Some(root), None) => webui::resolve_generated_module_preloads(
                &self.projection,
                existing_hrefs,
                &[root],
                &self.output_urls,
            ),
            (None, Some(page)) => webui::resolve_generated_module_preloads(
                &self.projection,
                existing_hrefs,
                &[page],
                &self.output_urls,
            ),
            (None, None) => (existing_hrefs.to_vec(), Vec::new()),
        }
    }
}

/// Configuration for the [`bundle_assets`] function.
pub(crate) struct BundleOptions<'a> {
    pub(crate) site_dir: &'a Path,
    pub(crate) base_path: &'a str,
    pub(crate) node_modules: Option<&'a Path>,
    pub(crate) root_bundle: Option<&'a RootBundleEntry>,
    pub(crate) page_bundles: &'a [PageBundleEntry],
    pub(crate) bundler_config: Option<&'a BundlerConfig>,
    pub(crate) dev_mode: bool,
    pub(crate) config_dir: &'a Path,
    pub(crate) content_dir: &'a Path,
    pub(crate) runtime_features: Option<u32>,
}

const MAX_FEATURE_SCAN_FILES: usize = 2_048;
const MAX_FEATURE_SCAN_BYTES: u64 = 2 * 1024 * 1024;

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

const FEATURE_SCAN_SCRIPT_EXTENSIONS: &[&str] =
    &["tsx", "ts", "mts", "cts", "jsx", "js", "mjs", "cjs"];
const FEATURE_SCAN_NON_SCRIPT_EXTENSIONS: &[&str] = &[
    "css", "html", "json", "svg", "png", "jpg", "jpeg", "webp", "gif", "woff", "woff2", "txt",
];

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
    let fallbacks: &[&str] = match ext {
        Some("js") => &["tsx", "ts"],
        Some("jsx") => &["tsx"],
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

/// Scan script text, returning `false` when it must fail closed to `FEATURE_ALL`
/// (dynamic template/asset registration or external npm component imports) and
/// queuing relative import/re-export edges for bounded transitive inspection.
fn scan_press_script_text(
    text: &str,
    owner_dir: Option<&Path>,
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
    let Some(specifiers) = module_dependency_specifiers(text) else {
        return false;
    };
    for specifier in specifiers {
        if specifier.starts_with('.') {
            let Some(dir) = owner_dir else {
                return false;
            };
            let Some(resolved) = resolve_press_script_specifier(dir, specifier) else {
                return false;
            };
            pending_scripts.push(resolved);
        } else if !is_known_internal_package(specifier) {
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
/// import and re-export graphs within file-count and byte limits, fails closed
/// to [`webui::FEATURE_ALL`] when external npm component packages, dynamic
/// template/asset registration, or unreadable/oversized scripts are present,
/// and still allows explicit `bundler.define` overrides in `config.json`.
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

    for page in page_bundles {
        pending_scripts.extend(page.component_scripts.iter().cloned());
        for script in &page.explicit_scripts {
            match script {
                ScriptSource::Inline(code) => {
                    if !scan_press_script_text(
                        code,
                        Some(config_dir),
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
        if !scan_press_script_text(&text, resolved.parent(), &mut mask, &mut pending_scripts) {
            return webui::FEATURE_ALL;
        }
    }

    mask
}

/// Convert a filesystem path to a forward-slash string for use as an ES module
/// specifier.
///
/// On Windows, [`Path::canonicalize`] returns verbatim (`\\?\`-prefixed) paths.
/// Emitting one as-is normalizes to `//?/C:/…`, which neither the bundler nor the
/// browser can resolve, so bundled component scripts silently fail to load and
/// custom elements never register. Strip the verbatim prefix first so the bundler
/// resolves and inlines the entry exactly as it does with clean Unix paths. On
/// non-Windows paths (no verbatim prefix) this is a plain separator swap.
fn path_for_js(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        // `\\?\UNC\server\share\…` denotes the UNC path `\\server\share\…`.
        let mut out = String::with_capacity(rest.len() + 2);
        out.push_str("//");
        for ch in rest.chars() {
            out.push(if ch == '\\' { '/' } else { ch });
        }
        return out;
    }
    let body = raw.strip_prefix(r"\\?\").unwrap_or(raw.as_ref());
    body.replace('\\', "/")
}

fn push_import_once(entry: &mut String, imports: &mut HashSet<String>, specifier: &str) {
    if imports.insert(specifier.to_string()) {
        entry.push_str("import \"");
        entry.push_str(specifier);
        entry.push_str("\";\n");
    }
}

fn file_version(path: &Path) -> Result<String> {
    let bytes =
        fs::read(path).map_err(|e| Error::Io(format!("Cannot read {}: {e}", path.display())))?;
    Ok(format!("{:x}", fxhash_bytes(&bytes)))
}

fn versioned_asset_path(rel_path: &str, full_path: &Path) -> Result<String> {
    let version = file_version(full_path)?;
    Ok(format!("{rel_path}?v={version}"))
}

fn served_asset_path(base_path: &str, rel_path: &str) -> String {
    let mut served = String::with_capacity(base_path.len() + rel_path.len() + 1);
    if base_path.is_empty() || base_path == "/" {
        served.push('/');
    } else {
        served.push_str(base_path.trim_end_matches('/'));
        served.push('/');
    }
    served.push_str(rel_path.trim_start_matches('/'));
    served
}

fn has_allowed_extension(path: &Path, allowed: &[&str]) -> bool {
    let Some(ext) = path.extension().and_then(|ext| ext.to_str()) else {
        return false;
    };
    allowed
        .iter()
        .any(|allowed_ext| ext.eq_ignore_ascii_case(allowed_ext))
}

fn resolve_existing_path(path: &Path) -> Result<PathBuf> {
    path.canonicalize().map_err(|e| {
        Error::Build(format!(
            "Cannot resolve script path {}: {e}",
            path.display()
        ))
    })
}

fn resolve_allowed_root(path: &Path) -> Result<Option<PathBuf>> {
    if !path.exists() {
        return Ok(None);
    }
    Ok(Some(path.canonicalize().map_err(|e| {
        Error::Build(format!(
            "Cannot canonicalize allowed script root {}: {e}",
            path.display()
        ))
    })?))
}

fn allowed_script_roots(config_dir: &Path, content_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut roots = Vec::with_capacity(2);
    if let Some(root) = resolve_allowed_root(config_dir)? {
        roots.push(root);
    }
    if let Some(root) = resolve_allowed_root(content_dir)? {
        if !roots.iter().any(|existing| existing == &root) {
            roots.push(root);
        }
    }
    Ok(roots)
}

fn path_is_under_root(path: &Path, root: &Path) -> bool {
    path == root || path.starts_with(root)
}

fn resolve_bundle_script_file(
    config_dir: &Path,
    content_dir: &Path,
    path: &str,
) -> Result<PathBuf> {
    let requested = Path::new(path);
    if requested.is_absolute() {
        return Err(Error::Build(format!(
            "Bundled script path {path} must be relative to config.json"
        )));
    }
    if !has_allowed_extension(requested, BUNDLE_SCRIPT_EXTENSIONS) {
        return Err(Error::Build(format!(
            "Bundled script path {path} must use one of these extensions: {}",
            BUNDLE_SCRIPT_EXTENSIONS.join(", ")
        )));
    }

    let resolved = resolve_existing_path(&config_dir.join(requested))?;
    let roots = allowed_script_roots(config_dir, content_dir)?;
    if roots.iter().any(|root| path_is_under_root(&resolved, root)) {
        Ok(resolved)
    } else {
        Err(Error::Build(format!(
            "Bundled script path {} resolves outside the docs project",
            resolved.display()
        )))
    }
}

fn package_import_prefix_len(specifier: &str) -> usize {
    if specifier.starts_with('@') {
        let mut slash_count = 0;
        for (idx, byte) in specifier.bytes().enumerate() {
            if byte == b'/' {
                slash_count += 1;
                if slash_count == 2 {
                    return idx;
                }
            }
        }
        return specifier.len();
    }
    specifier.find('/').unwrap_or(specifier.len())
}

fn is_external_or_alias_import(specifier: &str, cfg: Option<&BundlerConfig>) -> bool {
    let Some(cfg) = cfg else {
        return false;
    };
    if cfg.alias.contains_key(specifier)
        || cfg.external.iter().any(|external| external == specifier)
    {
        return true;
    }
    let prefix_len = package_import_prefix_len(specifier);
    let prefix = &specifier[..prefix_len];
    cfg.alias.contains_key(prefix) || cfg.external.iter().any(|external| external == prefix)
}

fn validate_script_graph_imports(
    script_path: &Path,
    allowed_roots: &[PathBuf],
    bundler_config: Option<&BundlerConfig>,
) -> Result<()> {
    let mut pending = vec![script_path.to_path_buf()];
    let mut seen = HashSet::with_capacity(8);
    while let Some(path) = pending.pop() {
        let resolved = resolve_existing_path(&path)?;
        if !seen.insert(resolved.clone())
            || !has_allowed_extension(&resolved, SCRIPT_GRAPH_EXTENSIONS)
        {
            continue;
        }
        let contents = fs::read_to_string(&resolved)
            .map_err(|e| Error::Io(format!("Cannot read {}: {e}", resolved.display())))?;
        validate_script_imports(
            &contents,
            &resolved,
            allowed_roots,
            bundler_config,
            &mut pending,
        )?;
    }
    Ok(())
}

fn validate_script_imports(
    contents: &str,
    owner: &Path,
    allowed_roots: &[PathBuf],
    bundler_config: Option<&BundlerConfig>,
    pending: &mut Vec<PathBuf>,
) -> Result<()> {
    for specifier in import_specifiers(contents) {
        if specifier.starts_with('.') {
            let Some(parent) = owner.parent() else {
                continue;
            };
            let resolved = resolve_existing_path(&parent.join(specifier))?;
            if !allowed_roots
                .iter()
                .any(|root| path_is_under_root(&resolved, root))
            {
                return Err(Error::Build(format!(
                    "Bundled script import {specifier} in {} resolves outside the docs project",
                    owner.display()
                )));
            }
            pending.push(resolved);
        } else if Path::new(specifier).is_absolute()
            && !is_external_or_alias_import(specifier, bundler_config)
        {
            return Err(Error::Build(format!(
                "Bundled script import {specifier} in {} must not be an absolute filesystem path",
                owner.display()
            )));
        }
    }
    Ok(())
}

fn validate_inline_script_imports(
    code: &str,
    config_dir: &Path,
    allowed_roots: &[PathBuf],
    bundler_config: Option<&BundlerConfig>,
) -> Result<()> {
    let mut pending = Vec::new();
    validate_script_imports(
        code,
        &config_dir.join("<inline bundle script>"),
        allowed_roots,
        bundler_config,
        &mut pending,
    )?;
    let mut seen = HashSet::with_capacity(pending.len());
    while let Some(path) = pending.pop() {
        let resolved = resolve_existing_path(&path)?;
        if !seen.insert(resolved.clone())
            || !has_allowed_extension(&resolved, SCRIPT_GRAPH_EXTENSIONS)
        {
            continue;
        }
        let contents = fs::read_to_string(&resolved)
            .map_err(|e| Error::Io(format!("Cannot read {}: {e}", resolved.display())))?;
        validate_script_imports(
            &contents,
            &resolved,
            allowed_roots,
            bundler_config,
            &mut pending,
        )?;
    }
    Ok(())
}

fn skip_js_whitespace(input: &str, mut cursor: usize) -> usize {
    let bytes = input.as_bytes();
    while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
        cursor += 1;
    }
    cursor
}

fn skip_js_trivia(input: &str, mut cursor: usize) -> usize {
    let bytes = input.as_bytes();
    loop {
        while cursor < bytes.len() && (bytes[cursor].is_ascii_whitespace() || bytes[cursor] == b';')
        {
            cursor += 1;
        }

        if cursor + 1 >= bytes.len() || bytes[cursor] != b'/' {
            return cursor;
        }

        if bytes[cursor + 1] == b'/' {
            cursor += 2;
            while cursor < bytes.len() && bytes[cursor] != b'\n' {
                cursor += 1;
            }
            continue;
        }

        if bytes[cursor + 1] == b'*' {
            cursor = skip_block_comment(input, cursor);
            continue;
        }

        return cursor;
    }
}

fn quoted_js_string_at(input: &str, cursor: usize) -> Option<(&str, usize)> {
    let bytes = input.as_bytes();
    let quote = *bytes.get(cursor)?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }

    let start = cursor + 1;
    let mut end = start;
    while end < bytes.len() {
        if bytes[end] == b'\\' {
            end += 2;
            continue;
        }
        if bytes[end] == quote {
            return Some((&input[start..end], end + 1));
        }
        end += 1;
    }
    None
}

fn next_leading_import_statement<'a>(input: &'a str, cursor: &mut usize) -> Option<&'a str> {
    let start = skip_js_trivia(input, *cursor);
    if !is_import_keyword_at(input, start) {
        *cursor = start;
        return None;
    }

    let after_import = start + "import".len();
    if let Some(byte) = input.as_bytes().get(after_import) {
        if byte.is_ascii_alphanumeric() || *byte == b'_' || *byte == b'$' {
            *cursor = start;
            return None;
        }
    }

    let end_rel = input[after_import..].find(';')?;
    let end = after_import + end_rel;
    *cursor = end + 1;
    Some(&input[start..=end])
}

fn is_identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

fn is_keyword_at(input: &str, cursor: usize, keyword: &[u8]) -> bool {
    let bytes = input.as_bytes();
    if cursor > bytes.len() || !bytes[cursor..].starts_with(keyword) {
        return false;
    }
    if cursor > 0 && is_identifier_byte(bytes[cursor - 1]) {
        return false;
    }
    let after = cursor + keyword.len();
    !bytes
        .get(after)
        .is_some_and(|byte| is_identifier_byte(*byte))
}

fn is_import_keyword_at(input: &str, cursor: usize) -> bool {
    is_keyword_at(input, cursor, b"import")
}

fn skip_quoted_js(input: &str, mut cursor: usize, quote: u8) -> usize {
    let bytes = input.as_bytes();
    cursor += 1;
    while cursor < bytes.len() {
        if bytes[cursor] == b'\\' {
            cursor = (cursor + 2).min(bytes.len());
        } else if bytes[cursor] == quote {
            return cursor + 1;
        } else {
            cursor += 1;
        }
    }
    cursor
}

fn is_js_line_terminator(bytes: &[u8], i: usize) -> bool {
    matches!(bytes[i], b'\n' | b'\r')
        || (i + 2 < bytes.len()
            && bytes[i] == 0xE2
            && bytes[i + 1] == 0x80
            && matches!(bytes[i + 2], 0xA8 | 0xA9))
}

fn skip_line_comment(input: &str, mut cursor: usize) -> usize {
    let bytes = input.as_bytes();
    cursor += 2;
    while cursor < bytes.len() && !is_js_line_terminator(bytes, cursor) {
        cursor += 1;
    }
    cursor
}

fn skip_block_comment(input: &str, cursor: usize) -> usize {
    let bytes = input.as_bytes();
    let mut i = cursor + 2;
    while i + 1 < bytes.len() {
        if bytes[i] == b'*' && bytes[i + 1] == b'/' {
            return i + 2;
        }
        i += 1;
    }
    bytes.len()
}

fn skip_js_non_code(input: &str, cursor: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    match bytes[cursor] {
        b'\'' | b'"' | b'`' => Some(skip_quoted_js(input, cursor, bytes[cursor])),
        b'/' if cursor + 1 < bytes.len() && bytes[cursor + 1] == b'/' => {
            Some(skip_line_comment(input, cursor))
        }
        b'/' if cursor + 1 < bytes.len() && bytes[cursor + 1] == b'*' => {
            Some(skip_block_comment(input, cursor))
        }
        _ => None,
    }
}

fn skip_js_ws_and_comments(input: &str, mut cursor: usize) -> usize {
    let bytes = input.as_bytes();
    loop {
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if cursor + 1 >= bytes.len() || bytes[cursor] != b'/' {
            return cursor;
        }
        if bytes[cursor + 1] == b'/' {
            cursor = skip_line_comment(input, cursor);
        } else if bytes[cursor + 1] == b'*' {
            cursor = skip_block_comment(input, cursor);
        } else {
            return cursor;
        }
    }
}

/// Scan forward from after an `import` or `export` clause for its own
/// `from <string>` specifier, tracking `{ ... }` depth so identifiers like
/// `import { export as x, from as y } from '...'` are never treated as
/// statement boundaries.
fn scan_from_specifier(input: &str, mut pos: usize) -> Option<(&str, usize)> {
    let bytes = input.as_bytes();
    let mut brace_depth = 0_usize;
    while pos < bytes.len() {
        if let Some(next) = skip_js_non_code(input, pos) {
            pos = next;
            continue;
        }
        match bytes[pos] {
            b'{' => {
                brace_depth += 1;
                pos += 1;
                continue;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                pos += 1;
                continue;
            }
            b';' if brace_depth == 0 => return None,
            _ => {}
        }
        if brace_depth == 0 {
            if is_keyword_at(input, pos, b"import") || is_keyword_at(input, pos, b"export") {
                return None;
            }
            if is_keyword_at(input, pos, b"from") {
                let spec_start = skip_js_ws_and_comments(input, pos + "from".len());
                if let Some((specifier, spec_end)) = quoted_js_string_at(input, spec_start) {
                    return Some((specifier, spec_end));
                }
            }
        }
        pos += 1;
    }
    None
}

fn is_preceded_by_dot(input: &str, cursor: usize) -> bool {
    let bytes = input.as_bytes();
    let mut i = cursor;
    while i > 0 {
        i -= 1;
        if !bytes[i].is_ascii_whitespace() {
            return bytes[i] == b'.';
        }
    }
    false
}

fn import_specifiers(input: &str) -> Vec<&str> {
    let bytes = input.as_bytes();
    let mut specifiers = Vec::new();
    let mut cursor = 0;
    while cursor < bytes.len() {
        if let Some(next) = skip_js_non_code(input, cursor) {
            cursor = next;
            continue;
        }
        if !is_import_keyword_at(input, cursor) {
            cursor += 1;
            continue;
        }
        let after_import = skip_js_ws_and_comments(input, cursor + "import".len());
        if let Some((specifier, end)) = quoted_js_string_at(input, after_import) {
            specifiers.push(specifier);
            cursor = end;
            continue;
        }
        if bytes.get(after_import) == Some(&b'(') {
            let arg = skip_js_ws_and_comments(input, after_import + 1);
            if let Some((specifier, end)) = quoted_js_string_at(input, arg) {
                specifiers.push(specifier);
                cursor = end;
                continue;
            }
            cursor = after_import + 1;
            continue;
        }
        if let Some((specifier, end)) = scan_from_specifier(input, after_import) {
            specifiers.push(specifier);
            cursor = end;
        } else {
            cursor = after_import.max(cursor + "import".len());
        }
    }
    specifiers
}

/// Scan from inside a template literal (after `` ` `` or after `}` closing a
/// `${...}` substitution), returning `(next_cursor, entered_expr)`.
fn scan_template_chunk(bytes: &[u8], mut cursor: usize) -> (usize, bool) {
    while cursor < bytes.len() {
        match bytes[cursor] {
            b'\\' => cursor = (cursor + 2).min(bytes.len()),
            b'`' => return (cursor + 1, false),
            b'$' if cursor + 1 < bytes.len() && bytes[cursor + 1] == b'{' => {
                return (cursor + 2, true);
            }
            _ => cursor += 1,
        }
    }
    (bytes.len(), false)
}

/// Scan the rest of the current line once (guaranteeing O(n) total work) from a
/// non-comment `/` to detect regex constructs that could confuse string/comment
/// scanning: quotes (`'`, `"`, `` ` ``), escaped quotes or slashes (`\'`, `\"`,
/// `` \` ``, `\/`), or slashes inside character classes (`/[/*]/`).
/// Returns `(line_end, ambiguous)`.
fn scan_slash_line_for_ambiguity(bytes: &[u8], cursor: usize) -> (usize, bool) {
    let mut i = cursor + 1;
    let mut in_class = false;
    let mut saw_tricky = false;
    while i < bytes.len() && !is_js_line_terminator(bytes, i) {
        match bytes[i] {
            b'\\' => {
                if let Some(&esc) = bytes.get(i + 1) {
                    if matches!(esc, b'\'' | b'"' | b'`' | b'/') {
                        saw_tricky = true;
                    }
                }
                i = (i + 2).min(bytes.len());
            }
            b'[' => {
                in_class = true;
                i += 1;
            }
            b']' if in_class => {
                in_class = false;
                i += 1;
            }
            b'\'' | b'"' | b'`' => {
                saw_tricky = true;
                i += 1;
            }
            b'/' if in_class => {
                saw_tricky = true;
                i += 1;
            }
            b'/' => {
                if saw_tricky {
                    return (i + 1, true);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    (i, false)
}

enum NonCodeAction {
    Advance(usize),
    FailClosed,
}

fn skip_dep_non_code(
    input: &str,
    cursor: usize,
    template_braces: &mut Vec<usize>,
    checked_slash_until: &mut usize,
) -> Option<NonCodeAction> {
    let bytes = input.as_bytes();
    match bytes[cursor] {
        b'\'' | b'"' => Some(NonCodeAction::Advance(skip_quoted_js(
            input,
            cursor,
            bytes[cursor],
        ))),
        b'`' => {
            let (next, entered) = scan_template_chunk(bytes, cursor + 1);
            if entered {
                template_braces.push(0);
            }
            Some(NonCodeAction::Advance(next))
        }
        b'{' if !template_braces.is_empty() => {
            if let Some(depth) = template_braces.last_mut() {
                *depth += 1;
            }
            Some(NonCodeAction::Advance(cursor + 1))
        }
        b'}' if !template_braces.is_empty() => {
            let depth = template_braces.pop().unwrap_or(0);
            if depth > 0 {
                template_braces.push(depth - 1);
                return Some(NonCodeAction::Advance(cursor + 1));
            }
            let (next, entered) = scan_template_chunk(bytes, cursor + 1);
            if entered {
                template_braces.push(0);
            }
            Some(NonCodeAction::Advance(next))
        }
        b'/' if cursor + 1 < bytes.len() && bytes[cursor + 1] == b'/' => {
            Some(NonCodeAction::Advance(skip_line_comment(input, cursor)))
        }
        b'/' if cursor + 1 < bytes.len() && bytes[cursor + 1] == b'*' => {
            Some(NonCodeAction::Advance(skip_block_comment(input, cursor)))
        }
        b'/' if cursor >= *checked_slash_until => {
            let (line_end, ambiguous) = scan_slash_line_for_ambiguity(bytes, cursor);
            *checked_slash_until = line_end;
            ambiguous.then_some(NonCodeAction::FailClosed)
        }
        _ => None,
    }
}

/// Extract all statically known `import`, `export ... from`, and `require()`
/// module specifiers (byte-safe on arbitrary UTF-8 JS/TS), scanning inside
/// template `${...}` expressions, failing closed on ambiguous `/.../` regex
/// spans or computed/non-literal `import(...)` / `require(...)` calls.
fn module_dependency_specifiers(input: &str) -> Option<Vec<&str>> {
    let bytes = input.as_bytes();
    let mut specifiers = Vec::new();
    let mut template_braces: Vec<usize> = Vec::new();
    let mut checked_slash_until = 0_usize;
    let mut cursor = 0;
    while cursor < bytes.len() {
        if let Some(action) = skip_dep_non_code(
            input,
            cursor,
            &mut template_braces,
            &mut checked_slash_until,
        ) {
            match action {
                NonCodeAction::Advance(next) => cursor = next,
                NonCodeAction::FailClosed => return None,
            }
            continue;
        }
        if is_import_keyword_at(input, cursor) {
            cursor = scan_import_dependency(input, cursor, &mut specifiers)?;
            continue;
        }
        if is_keyword_at(input, cursor, b"export") {
            let pos = skip_js_ws_and_comments(input, cursor + "export".len());
            if matches!(bytes.get(pos), Some(b'*' | b'{' | b't')) {
                if let Some((specifier, end)) = scan_from_specifier(input, pos) {
                    specifiers.push(specifier);
                    cursor = end;
                    continue;
                }
            }
            cursor = pos.max(cursor + "export".len());
            continue;
        }
        if is_keyword_at(input, cursor, b"require") && !is_preceded_by_dot(input, cursor) {
            let after = skip_js_ws_and_comments(input, cursor + "require".len());
            if bytes.get(after) == Some(&b'(') {
                let arg = skip_js_ws_and_comments(input, after + 1);
                let (specifier, end) = quoted_js_string_at(input, arg)?;
                let close = skip_js_ws_and_comments(input, end);
                if bytes.get(close) != Some(&b')') {
                    return None;
                }
                specifiers.push(specifier);
                cursor = close + 1;
                continue;
            }
        }
        cursor += 1;
    }
    Some(specifiers)
}

fn scan_import_dependency<'a>(
    input: &'a str,
    cursor: usize,
    specifiers: &mut Vec<&'a str>,
) -> Option<usize> {
    let bytes = input.as_bytes();
    let after = skip_js_ws_and_comments(input, cursor + "import".len());
    if let Some((specifier, end)) = quoted_js_string_at(input, after) {
        specifiers.push(specifier);
        return Some(end);
    }
    if bytes.get(after) == Some(&b'(') {
        let arg = skip_js_ws_and_comments(input, after + 1);
        let (specifier, end) = quoted_js_string_at(input, arg)?;
        let close = skip_js_ws_and_comments(input, end);
        if !matches!(bytes.get(close), Some(b')' | b',')) {
            return None;
        }
        specifiers.push(specifier);
        return Some(close + 1);
    }
    if bytes.get(after) == Some(&b'.') {
        // `import.meta`
        return Some(after + 1);
    }
    if let Some((specifier, end)) = scan_from_specifier(input, after) {
        specifiers.push(specifier);
        return Some(end);
    }
    Some(after.max(cursor + "import".len()))
}

fn side_effect_import_specifier(statement: &str) -> Option<&str> {
    let cursor = skip_js_whitespace(statement, "import".len());
    quoted_js_string_at(statement, cursor).map(|(specifier, _)| specifier)
}

fn static_import_specifier(statement: &str) -> Option<&str> {
    if let Some(specifier) = side_effect_import_specifier(statement) {
        return Some(specifier);
    }

    let from_pos = statement.rfind("from")?;
    let cursor = skip_js_whitespace(statement, from_pos + "from".len());
    quoted_js_string_at(statement, cursor).map(|(specifier, _)| specifier)
}

fn resolve_js_import_path(importer_rel: &str, specifier: &str) -> Option<String> {
    if !specifier.starts_with("./") && !specifier.starts_with("../") {
        return None;
    }

    let parent = importer_rel
        .rsplit_once('/')
        .map_or("", |(parent, _)| parent);
    let mut parts = Vec::new();
    for part in parent.split('/') {
        if !part.is_empty() {
            parts.push(part);
        }
    }
    for part in specifier.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

fn collect_leading_relative_imports(
    input: &str,
    importer_rel: &str,
    imports: &mut HashSet<String>,
) {
    let mut cursor = 0;
    while let Some(statement) = next_leading_import_statement(input, &mut cursor) {
        if let Some(specifier) = static_import_specifier(statement) {
            if let Some(rel_path) = resolve_js_import_path(importer_rel, specifier) {
                imports.insert(rel_path);
            }
        }
    }
}

fn import_only_relative_imports(input: &str, importer_rel: &str) -> Option<Vec<String>> {
    let mut cursor = 0;
    let mut imports = Vec::new();
    loop {
        cursor = skip_js_trivia(input, cursor);
        if cursor >= input.len() {
            return if imports.is_empty() {
                None
            } else {
                Some(imports)
            };
        }

        let statement = next_leading_import_statement(input, &mut cursor)?;
        let specifier = side_effect_import_specifier(statement)?;
        let rel_path = resolve_js_import_path(importer_rel, specifier)?;
        imports.push(rel_path);
    }
}

fn prune_redundant_imports(
    site_dir: &Path,
    root_imports: &HashSet<String>,
    imports: &[String],
) -> Result<Vec<String>> {
    let mut transitive_imports = HashSet::new();
    for rel_path in imports {
        let full_path = site_dir.join(rel_path);
        if !full_path.exists() {
            return Err(Error::Build(format!(
                "Bundled chunk output missing: {}",
                full_path.display()
            )));
        }
        let contents = fs::read_to_string(&full_path)
            .map_err(|e| Error::Io(format!("Cannot read {}: {e}", full_path.display())))?;
        collect_leading_relative_imports(&contents, rel_path, &mut transitive_imports);
    }

    let mut seen = HashSet::with_capacity(imports.len());
    let mut retained = Vec::with_capacity(imports.len());
    for rel_path in imports {
        if root_imports.contains(rel_path) || transitive_imports.contains(rel_path) {
            continue;
        }
        if seen.insert(rel_path.clone()) {
            retained.push(rel_path.clone());
        }
    }
    Ok(retained)
}

fn page_script_paths(
    site_dir: &Path,
    output_file: &str,
    full_path: &Path,
    root_imports: &HashSet<String>,
) -> Result<Vec<String>> {
    let contents = fs::read_to_string(full_path)
        .map_err(|e| Error::Io(format!("Cannot read {}: {e}", full_path.display())))?;
    if let Some(imports) = import_only_relative_imports(&contents, output_file) {
        let rel_paths = prune_redundant_imports(site_dir, root_imports, &imports)?;
        fs::remove_file(full_path).map_err(|e| {
            Error::Io(format!(
                "Cannot remove import-only script wrapper {}: {e}",
                full_path.display()
            ))
        })?;
        // These imports are already content-addressed by the bundler. Keep their
        // exact URLs rather than creating query-versioned module duplicates.
        Ok(rel_paths)
    } else {
        Ok(vec![versioned_asset_path(output_file, full_path)?])
    }
}

fn next_rebuild_suffix_hex() -> String {
    format!(
        "{:x}",
        BUNDLE_REBUILD_NONCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

fn bundle_temp_path(site_dir: &Path, unique_suffix: &str) -> PathBuf {
    site_dir.join(format!(
        ".webui-press-bundle-{}-{unique_suffix}",
        std::process::id()
    ))
}

fn resolved_bundle_temp_path(site_dir: &Path, unique_suffix: &str) -> Result<PathBuf> {
    Ok(bundle_temp_path(&absolute_path(site_dir)?, unique_suffix))
}

fn external_projection_sources(opts: &BundleOptions<'_>) -> Vec<webui::ProjectionManifestSource> {
    opts.bundler_config
        .map(|config| {
            config
                .projection_manifests
                .iter()
                .map(|manifest| {
                    webui::ProjectionManifestSource::Path(opts.config_dir.join(manifest))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn collect_versioned_output_urls(
    site_dir: &Path,
    base_path: &str,
    outputs: &[PathBuf],
    entry_outputs: &[&Path],
) -> Result<BTreeMap<PathBuf, String>> {
    let canonical_site = site_dir
        .canonicalize()
        .map_err(|error| Error::Io(format!("Cannot resolve {}: {error}", site_dir.display())))?;
    let mut output_urls = BTreeMap::new();
    for output in outputs {
        let relative = output.strip_prefix(&canonical_site).map_err(|_| {
            Error::Build(format!(
                "Bundled output is outside the site directory: {}",
                output.display()
            ))
        })?;
        let relative = path_for_js(relative);
        let served = if entry_outputs.contains(&output.as_path()) {
            served_asset_path(base_path, &versioned_asset_path(&relative, output)?)
        } else {
            served_asset_path(base_path, &relative)
        };
        output_urls.insert(output.clone(), served);
    }
    Ok(output_urls)
}

pub(crate) fn resolve_node_modules(config_dir: &Path) -> Result<Option<PathBuf>> {
    let start = config_dir.canonicalize().map_err(|e| {
        Error::Build(format!(
            "Cannot resolve config directory {} while locating node_modules: {e}",
            config_dir.display()
        ))
    })?;

    for dir in start.ancestors() {
        let node_modules = dir.join("node_modules");
        if node_modules.exists() {
            return Ok(Some(node_modules));
        }
    }

    Ok(None)
}

fn default_framework_alias(node_modules: &Path) -> Option<PathBuf> {
    let pkg = node_modules.join("@microsoft").join("webui-framework");
    let dist = pkg.join("dist").join("index.js");
    if dist.exists() {
        return Some(dist);
    }

    let src = pkg.join("src").join("index.ts");
    if src.exists() {
        return Some(src);
    }

    None
}

fn append_framework_runtime(entry: &mut String, has_components: bool, node_modules: Option<&Path>) {
    if has_components && node_modules.and_then(default_framework_alias).is_some() {
        entry.push_str("import { startRuntime } from '@microsoft/webui-framework/runtime.js';\n");
        entry.push_str("import { linkStyles } from '@microsoft/webui-framework/styles/link.js';\n");
        entry.push_str("startRuntime({ styles: linkStyles });\n");
    }
}

fn normalized_alias_target(config_dir: &Path, target: &str) -> String {
    let path = Path::new(target);
    if path.is_absolute() {
        return target.replace('\\', "/");
    }

    if target.starts_with('.') {
        return path_for_js(&config_dir.join(path));
    }

    target.replace('\\', "/")
}

fn build_aliases(opts: &BundleOptions<'_>) -> Result<BTreeMap<String, String>> {
    let config_dir = absolute_path(opts.config_dir)?;
    let mut aliases: BTreeMap<String, String> = BTreeMap::new();
    if let Some(node_modules) = opts.node_modules {
        if let Some(path) = default_framework_alias(node_modules) {
            let extension = path
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or("js");
            let base_dir = path.parent().unwrap_or(path.as_path());
            for (entry, file) in [
                ("runtime", "runtime"),
                ("styles/link", "styles/link"),
                ("styles/light-link", "styles/light-link"),
                ("styles/style", "styles/style"),
                ("styles/module", "styles/module"),
                ("static-hosts", "static-hosts"),
                ("render-completion", "render-completion-entry"),
                ("hydration", "hydration-completion"),
            ] {
                aliases.insert(
                    format!("@microsoft/webui-framework/{entry}.js$"),
                    path_for_js(&base_dir.join(format!("{file}.{extension}"))),
                );
            }
            aliases.insert(
                "@microsoft/webui-framework$".to_string(),
                path_for_js(&path),
            );
        }
    }

    if let Some(cfg) = opts.bundler_config {
        for (from, to) in &cfg.alias {
            if from.trim_end_matches('$') == "@microsoft/webui-press/appearance.js" {
                return Err(Error::Build(
                    "The Press appearance API alias is reserved. Import \
                     @microsoft/webui-press/appearance.js without overriding its alias."
                        .to_string(),
                ));
            }
            aliases.remove(&format!("{from}$"));
            aliases.insert(from.clone(), normalized_alias_target(&config_dir, to));
        }
    }
    aliases.insert(
        "@microsoft/webui-press/appearance.js$".to_string(),
        APPEARANCE_MODULE.to_string(),
    );

    Ok(aliases)
}

fn native_build_options(
    opts: &BundleOptions<'_>,
    entry_files: &[(String, PathBuf)],
    tsconfig: &Path,
) -> Result<webui_client_build::ClientBuildOptions> {
    let aliases = build_aliases(opts)?;
    let site_dir = resolve_existing_path(opts.site_dir)?;
    let project = bundle_project_root(opts, &aliases)?;
    let target = opts
        .bundler_config
        .and_then(|cfg| cfg.target.as_deref())
        .unwrap_or("es2022");
    let external: Vec<String> = opts
        .bundler_config
        .map(|cfg| {
            cfg.external
                .iter()
                .filter(|value| {
                    !aliases
                        .keys()
                        .any(|key| key.trim_end_matches('$') == value.as_str())
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let mut define = BTreeMap::new();
    if !opts.dev_mode {
        define.insert("__WEBUI_DEV__".to_string(), "false".to_string());
    }
    if let Some(features) = opts.runtime_features {
        define.insert("__WEBUI_FEATURES__".to_string(), features.to_string());
    }
    if let Some(cfg) = opts.bundler_config {
        for (key, value) in &cfg.define {
            define.insert(key.clone(), value.clone());
        }
    }
    let entries = entry_files
        .iter()
        .map(|(name, path)| {
            let path = resolve_existing_path(path)?;
            let relative = path.strip_prefix(&project).map_err(|_| {
                Error::Build(format!(
                    "Browser entry is outside the project: {}",
                    path.display()
                ))
            })?;
            Ok((name.clone(), relative.to_path_buf()))
        })
        .collect::<Result<_>>()?;
    Ok(webui_client_build::ClientBuildOptions {
        out_dir: site_dir
            .strip_prefix(&project)
            .map_err(|_| {
                Error::Build("Site output is outside the browser build project".to_string())
            })?
            .to_path_buf(),
        project,
        entries,
        tsconfig: Some(absolute_path(tsconfig)?),
        framework: None,
        development: opts.dev_mode,
        minify: !opts.dev_mode,
        target: target.to_string(),
        defines: define,
        aliases,
        external,
        entry_names: "[name].js".to_string(),
        chunk_names: "assets/[name]-[hash].js".to_string(),
        loaders: BTreeMap::from([
            (".css".to_string(), webui_client_build::Loader::Text),
            (".html".to_string(), webui_client_build::Loader::Text),
        ]),
        virtual_modules: BTreeMap::from([(
            APPEARANCE_MODULE.to_string(),
            include_str!("../template/appearance.ts").to_string(),
        )]),
        ..Default::default()
    })
}

fn absolute_path(path: &Path) -> Result<PathBuf> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    std::env::current_dir()
        .map(|cwd| cwd.join(path))
        .map_err(|error| Error::Io(format!("Cannot resolve current directory: {error}")))
}

fn bundle_project_root(
    opts: &BundleOptions<'_>,
    aliases: &BTreeMap<String, String>,
) -> Result<PathBuf> {
    let mut roots = allowed_script_roots(opts.config_dir, opts.content_dir)?;
    roots.push(resolve_existing_path(opts.site_dir)?);
    if let Some(node_modules) = opts.node_modules {
        roots.push(resolve_existing_path(node_modules)?);
    }
    // Explicit aliases and discovered component scripts can be workspace
    // symlinks. Include their canonical owners, never the entire filesystem.
    for target in aliases
        .values()
        .filter(|target| Path::new(target).is_absolute())
    {
        roots.push(resolve_existing_path(Path::new(target))?);
    }
    if let Some(root) = opts.root_bundle {
        for path in root.script_path.iter().chain(&root.component_scripts) {
            roots.push(resolve_existing_path(path)?);
        }
    }
    for page in opts.page_bundles {
        for path in &page.component_scripts {
            roots.push(resolve_existing_path(path)?);
        }
    }
    common_project_root(&roots)
}

fn common_project_root(roots: &[PathBuf]) -> Result<PathBuf> {
    let Some(first) = roots.first() else {
        return Err(Error::Build(
            "Browser build has no project roots".to_string(),
        ));
    };
    let root = first
        .ancestors()
        .find(|ancestor| roots.iter().all(|path| path.starts_with(ancestor)))
        .filter(|root| root.parent().is_some() && root.file_name().is_some());
    root.map(Path::to_path_buf).ok_or_else(|| Error::Build(
        "Browser build inputs must share a non-filesystem project root on the same volume. Move the content, config, dependencies and output into one project.".to_string()
    ))
}

fn bundle_output_path(project: &Path, site: &Path, relative: &Path) -> Result<PathBuf> {
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        return Err(Error::Build(format!(
            "Invalid native bundle output: {}",
            relative.display()
        )));
    }
    let output = project.join(relative);
    if !output.starts_with(site) {
        return Err(Error::Build(format!(
            "Native bundle output is outside the site: {}",
            output.display()
        )));
    }
    let parent = output
        .parent()
        .ok_or_else(|| Error::Build("Bundle output has no parent".to_string()))?;
    // Check existing ancestors before creating directories through them.
    if let Some(existing) = parent.ancestors().find(|path| path.exists()) {
        if !resolve_existing_path(existing)?.starts_with(site) {
            return Err(Error::Build(
                "Native bundle output follows a symlink outside the site".to_string(),
            ));
        }
    }
    fs::create_dir_all(parent)
        .map_err(|error| Error::Io(format!("Cannot create bundle output directory: {error}")))?;
    if !resolve_existing_path(parent)?.starts_with(site)
        || (output.symlink_metadata().is_ok() && !resolve_existing_path(&output)?.starts_with(site))
    {
        return Err(Error::Build(
            "Native bundle output resolves outside the site".to_string(),
        ));
    }
    Ok(output)
}

fn publish_bundle_files(
    project: &Path,
    site: &Path,
    files: &BTreeMap<PathBuf, Vec<u8>>,
) -> Result<()> {
    let site = resolve_existing_path(site)?;
    let outputs = files
        .keys()
        .map(|path| bundle_output_path(project, &site, path))
        .collect::<Result<Vec<_>>>()?;
    for (output, bytes) in outputs.iter().zip(files.values()) {
        fs::write(output, bytes).map_err(|error| {
            Error::Io(format!(
                "Cannot write native browser output {}: {error}",
                output.display()
            ))
        })?;
    }
    Ok(())
}

fn run_native_build(
    opts: &BundleOptions<'_>,
    entry_files: &[(String, PathBuf)],
    tsconfig: &Path,
    manifest_path: &Path,
) -> Result<Vec<webui_client_build::BuildWarning>> {
    let options = native_build_options(opts, entry_files, tsconfig)?;
    let project = options.project.clone();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| Error::Build(format!("Cannot start native browser build: {error}")))?;
    // Page compilation waits at the projection barrier on Press's global
    // Rayon workers. Rolldown must not queue work behind those same waiters.
    // The pool is owned by this invocation and joined before publication.
    let workers = rayon::ThreadPoolBuilder::new()
        .thread_name(|index| format!("webui-press-client-{index}"))
        .build()
        .map_err(|error| Error::Build(format!("Cannot start native browser workers: {error}")))?;
    let bundle = workers
        .install(|| runtime.block_on(webui_client_build::build(options)))
        .map_err(|error| Error::Build(error.to_string()))?;
    let site = resolve_existing_path(opts.site_dir)?;
    let manifest_path = site.join(
        manifest_path
            .file_name()
            .ok_or_else(|| Error::Build("Projection manifest has no filename".to_string()))?,
    );
    let relative_manifest = manifest_path.strip_prefix(&project).map_err(|_| {
        Error::Build("Projection manifest is outside the browser build project".to_string())
    })?;
    let manifest = bundle
        .projection_manifest(relative_manifest)
        .map_err(|error| Error::Build(error.to_string()))?;
    let bytes = serde_json::to_vec(&manifest).map_err(|error| {
        Error::Build(format!("Cannot serialize native projection proof: {error}"))
    })?;
    let manifest_path = bundle_output_path(&project, &site, relative_manifest)?;
    publish_bundle_files(&project, &site, &bundle.files)?;
    fs::write(&manifest_path, bytes)
        .map_err(|error| Error::Io(format!("Cannot write native projection proof: {error}")))?;
    Ok(bundle.warnings)
}

/// Bundle page-scoped scripts through the canonical native client builder.
///
/// Uses a single native invocation with one generated entry per page for
/// optimal code splitting. Each page entry imports local component scripts
/// discovered from that page's HTML plus any explicit `<script bundle>` or
/// `scriptFile` sources.
///
/// Returns a [`BundleResult`] with the component script count and a mapping
/// from page-bundle IDs to their output file paths.
pub(crate) fn bundle_assets(opts: &BundleOptions<'_>) -> Result<BundleResult> {
    let started = Instant::now();
    if opts.root_bundle.is_none() && opts.page_bundles.is_empty() {
        let projection = webui::prepare_projection_manifests(&external_projection_sources(opts))
            .map_err(|error| Error::Build(error.chain_message()))?;
        let preloads = BundlePreloadMap::empty(projection.clone());
        return Ok(BundleResult {
            root_script: None,
            component_count: 0,
            page_entry_count: 0,
            script_map: HashMap::new(),
            projection,
            preloads,
            duration: started.elapsed(),
            warnings: Vec::new(),
        });
    }
    let allowed_roots = allowed_script_roots(opts.config_dir, opts.content_dir)?;

    // Create a temp directory for the bundler entry files.
    let unique_suffix = next_rebuild_suffix_hex();
    let bundle_tmp = resolved_bundle_temp_path(opts.site_dir, &unique_suffix)?;
    if bundle_tmp.exists() {
        fs::remove_dir_all(&bundle_tmp).ok();
    }
    fs::create_dir_all(&bundle_tmp)
        .map_err(|e| Error::Build(format!("Cannot create bundle temp dir: {e}")))?;
    let bundle_tmp = TempDirGuard::new(bundle_tmp);
    let tsconfig = bundle_tmp.path().join("tsconfig.json");
    fs::write(&tsconfig, WEBUI_TSCONFIG)
        .map_err(|error| Error::Build(format!("Cannot write browser tsconfig: {error}")))?;

    let assets_dir = opts.site_dir.join("assets");
    fs::create_dir_all(&assets_dir)
        .map_err(|e| Error::Io(format!("Cannot create assets dir: {e}")))?;

    let mut entry_files: Vec<(String, std::path::PathBuf)> = Vec::new();
    let mut component_imports = HashSet::new();

    if let Some(root) = opts.root_bundle {
        let entry_path = bundle_tmp.path().join("index.ts");
        let mut entry = String::with_capacity(32 + root.component_scripts.len() * 80);
        entry.push_str("// Root template script\n");
        append_framework_runtime(
            &mut entry,
            !root.component_scripts.is_empty(),
            opts.node_modules,
        );
        let mut imports = HashSet::with_capacity(
            root.component_scripts.len() + usize::from(root.script_path.is_some()),
        );
        if let Some(path) = root.script_path.as_ref() {
            let specifier = path_for_js(path);
            push_import_once(&mut entry, &mut imports, &specifier);
        }
        for path in &root.component_scripts {
            component_imports.insert(path.clone());
            let specifier = path_for_js(path);
            push_import_once(&mut entry, &mut imports, &specifier);
        }
        fs::write(&entry_path, &entry)
            .map_err(|e| Error::Build(format!("Cannot write root script entry: {e}")))?;
        entry_files.push(("index".to_string(), entry_path));
    }

    // Write one virtual entry per page. Inline scripts are written as sibling
    // modules and imported, preserving module scope when a page has multiple
    // bundled script tags.
    for bundle in opts.page_bundles {
        let entry_name = format!("assets/page-{}", bundle.id);
        let entry_path = bundle_tmp.path().join(format!("{entry_name}.ts"));
        if let Some(parent) = entry_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| Error::Build(format!("Cannot create script entry dir: {e}")))?;
        }

        let mut entry = String::with_capacity(
            32 + bundle.page_path.len()
                + (bundle.component_scripts.len() + bundle.explicit_scripts.len()) * 80,
        );
        entry.push_str("// Page: ");
        entry.push_str(&bundle.page_path);
        entry.push('\n');
        append_framework_runtime(
            &mut entry,
            !bundle.component_scripts.is_empty(),
            opts.node_modules,
        );
        let mut imports =
            HashSet::with_capacity(bundle.component_scripts.len() + bundle.explicit_scripts.len());

        for path in &bundle.component_scripts {
            component_imports.insert(path.clone());
            let specifier = path_for_js(path);
            push_import_once(&mut entry, &mut imports, &specifier);
        }

        for (idx, source) in bundle.explicit_scripts.iter().enumerate() {
            match source {
                ScriptSource::Inline(code) => {
                    validate_inline_script_imports(
                        code,
                        opts.config_dir,
                        &allowed_roots,
                        opts.bundler_config,
                    )?;
                    let inline_path = bundle_tmp
                        .path()
                        .join(format!("inline/page-{}-{idx}.ts", bundle.id));
                    if let Some(parent) = inline_path.parent() {
                        fs::create_dir_all(parent).map_err(|e| {
                            Error::Build(format!("Cannot create inline script dir: {e}"))
                        })?;
                    }
                    fs::write(&inline_path, code)
                        .map_err(|e| Error::Build(format!("Cannot write inline script: {e}")))?;
                    let specifier = path_for_js(&inline_path);
                    push_import_once(&mut entry, &mut imports, &specifier);
                }
                ScriptSource::File(path) => {
                    let abs_path =
                        resolve_bundle_script_file(opts.config_dir, opts.content_dir, path)?;
                    validate_script_graph_imports(&abs_path, &allowed_roots, opts.bundler_config)?;
                    let specifier = path_for_js(&abs_path);
                    push_import_once(&mut entry, &mut imports, &specifier);
                }
            }
        }

        fs::write(&entry_path, &entry)
            .map_err(|e| Error::Build(format!("Cannot write script entry: {e}")))?;
        entry_files.push((entry_name, entry_path));
    }

    let manifest_path = opts.site_dir.join("webui-projection.json");
    let warnings = run_native_build(opts, &entry_files, &tsconfig, &manifest_path)?;
    let mut projection_sources = Vec::with_capacity(
        1 + opts
            .bundler_config
            .map_or(0, |cfg| cfg.projection_manifests.len()),
    );
    projection_sources.push(webui::ProjectionManifestSource::Path(manifest_path.clone()));
    projection_sources.extend(external_projection_sources(opts));
    let projection_result = webui::prepare_projection_manifests(&projection_sources)
        .map_err(|error| Error::Build(error.chain_message()));
    fs::remove_file(&manifest_path).ok();
    let projection = projection_result?;
    let root_entry = if opts.root_bundle.is_some() {
        Some(
            opts.site_dir
                .join("index.js")
                .canonicalize()
                .map_err(|error| {
                    Error::Build(format!("Cannot resolve generated root entry: {error}"))
                })?,
        )
    } else {
        None
    };
    let mut page_entries = HashMap::with_capacity(opts.page_bundles.len());
    for bundle in opts.page_bundles {
        let path = opts
            .site_dir
            .join(format!("assets/page-{}.js", bundle.id))
            .canonicalize()
            .map_err(|error| {
                Error::Build(format!(
                    "Cannot resolve generated page entry {}: {error}",
                    bundle.id
                ))
            })?;
        page_entries.insert(bundle.id, path);
    }
    let mut generated_entries =
        Vec::with_capacity(usize::from(root_entry.is_some()) + page_entries.len());
    if let Some(root) = root_entry.as_deref() {
        generated_entries.push(root);
    }
    generated_entries.extend(page_entries.values().map(PathBuf::as_path));
    let preload_outputs = webui::generated_module_preload_outputs(&projection, &generated_entries);
    let output_urls = Arc::new(collect_versioned_output_urls(
        opts.site_dir,
        opts.base_path,
        &preload_outputs,
        &generated_entries,
    )?);
    let preloads = BundlePreloadMap {
        projection: projection.clone(),
        root_entry,
        page_entries,
        output_urls,
    };

    let mut root_imports = HashSet::new();
    let root_script = if opts.root_bundle.is_some() {
        let output_file = "index.js";
        let full_path = opts.site_dir.join(output_file);
        if full_path.exists() {
            let contents = fs::read_to_string(&full_path)
                .map_err(|e| Error::Io(format!("Cannot read {}: {e}", full_path.display())))?;
            collect_leading_relative_imports(&contents, output_file, &mut root_imports);
            Some(versioned_asset_path(output_file, &full_path)?)
        } else {
            return Err(Error::Build(format!(
                "Bundled root script output missing: {}",
                full_path.display()
            )));
        }
    } else {
        None
    };

    // Build script_map: find output files for page-script entries.
    let mut script_map = HashMap::with_capacity(opts.page_bundles.len());
    for bundle in opts.page_bundles {
        let entry_name = format!("page-{}", bundle.id);
        // Named entries retain their stable page IDs in the output directory.
        let output_file = format!("assets/{entry_name}.js");
        let full_path = opts.site_dir.join(&output_file);
        if full_path.exists() {
            script_map.insert(
                bundle.id,
                page_script_paths(opts.site_dir, &output_file, &full_path, &root_imports)?,
            );
        } else {
            return Err(Error::Build(format!(
                "Bundled script output missing: {}",
                full_path.display()
            )));
        }
    }

    Ok(BundleResult {
        root_script,
        component_count: component_imports.len(),
        page_entry_count: opts.page_bundles.len(),
        script_map,
        projection,
        preloads,
        duration: started.elapsed(),
        warnings,
    })
}

/// Extract `<script type="module" bundle>` and `<script type="module" bundle src="...">` tags
/// from page content HTML. Returns the modified content (with those tags removed)
/// and the extracted script sources.
///
/// The scanner is iterative and avoids regex (per project rules). It looks for
/// `<script` tags containing the `bundle` attribute.
pub(crate) fn extract_bundle_scripts(content: &str) -> (String, Vec<ScriptSource>) {
    let mut scripts = Vec::new();
    let mut out = String::with_capacity(content.len());
    let mut cursor = 0;
    let bytes = content.as_bytes();

    while cursor < bytes.len() {
        // Find next <script (case-sensitive — HTML from our pipeline is always lowercase).
        let Some(rel) = content[cursor..].find("<script") else {
            break;
        };
        let tag_start = cursor + rel;
        let after_tag = tag_start + 7; // len("<script")

        // Verify boundary: next char must be ' ', '\t', '\n', '\r', or '>'.
        match bytes.get(after_tag) {
            Some(b' ' | b'\t' | b'\n' | b'\r' | b'>') => {}
            _ => {
                out.push_str(&content[cursor..after_tag]);
                cursor = after_tag;
                continue;
            }
        }

        // Find the end of the opening tag '>'
        let Some(gt_rel) = content[after_tag..].find('>') else {
            break;
        };
        let gt_pos = after_tag + gt_rel;
        let attrs_region = &content[after_tag..gt_pos];

        // Check for `bundle` attribute (space-separated, could be anywhere).
        if !has_bundle_attr(attrs_region) {
            out.push_str(&content[cursor..gt_pos + 1]);
            cursor = gt_pos + 1;
            continue;
        }

        // Find closing </script> tag.
        let Some(close_rel) = content[gt_pos + 1..].find("</script>") else {
            // Malformed — pass through the rest.
            break;
        };
        let close_start = gt_pos + 1 + close_rel;
        let close_end = close_start + "</script>".len();

        // Extract source info.
        let src_attr = extract_src_attr(attrs_region);
        let inline_body = &content[gt_pos + 1..close_start];

        let source = if let Some(src) = src_attr {
            ScriptSource::File(src.to_string())
        } else if !inline_body.trim().is_empty() {
            ScriptSource::Inline(inline_body.to_string())
        } else {
            // Empty script with no src — skip it.
            out.push_str(&content[cursor..close_end]);
            cursor = close_end;
            continue;
        };

        scripts.push(source);

        // Drop the original bundled script tag. The page's generated virtual
        // entry is injected once near the end of the rendered document.
        out.push_str(&content[cursor..tag_start]);
        cursor = close_end;
    }

    out.push_str(&content[cursor..]);
    (out, scripts)
}

/// Check if the attributes region contains a `bundle` attribute name.
fn has_bundle_attr(attrs: &str) -> bool {
    let bytes = attrs.as_bytes();
    let target = b"bundle";
    let mut i = 0;

    while i < bytes.len() {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r' | b'/') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }

        let name_start = i;
        while i < bytes.len()
            && !matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r' | b'=' | b'/' | b'>')
        {
            i += 1;
        }
        if name_start == i {
            i += 1;
            continue;
        }

        if i - name_start == target.len() && &bytes[name_start..i] == target {
            return true;
        }

        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r') {
            i += 1;
        }

        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r') {
                i += 1;
            }
            if i < bytes.len() && matches!(bytes[i], b'"' | b'\'') {
                let quote = bytes[i];
                i += 1;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                while i < bytes.len() && !matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r') {
                    i += 1;
                }
            }
        }
    }

    false
}

/// Extract the value of a `src="..."` or `src='...'` attribute from an attrs region.
fn extract_src_attr(attrs: &str) -> Option<&str> {
    let bytes = attrs.as_bytes();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if let Some(rel) = attrs[i..].find("src") {
            let pos = i + rel;
            // Verify boundary before: space or start.
            let before_ok = pos == 0 || matches!(bytes[pos - 1], b' ' | b'\t' | b'\n' | b'\r');
            let after_src = pos + 3;
            if !before_ok || after_src >= bytes.len() {
                i = pos + 1;
                continue;
            }

            // Skip whitespace and '='.
            let mut eq = after_src;
            while eq < bytes.len() && matches!(bytes[eq], b' ' | b'\t') {
                eq += 1;
            }
            if eq >= bytes.len() || bytes[eq] != b'=' {
                i = pos + 1;
                continue;
            }
            eq += 1;
            while eq < bytes.len() && matches!(bytes[eq], b' ' | b'\t') {
                eq += 1;
            }

            // Read quoted value.
            if eq >= bytes.len() {
                i = pos + 1;
                continue;
            }
            let quote = bytes[eq];
            if quote != b'"' && quote != b'\'' {
                i = pos + 1;
                continue;
            }
            let val_start = eq + 1;
            if let Some(val_end_rel) = attrs[val_start..].find(quote as char) {
                return Some(&attrs[val_start..val_start + val_end_rel]);
            }
            i = pos + 1;
        } else {
            break;
        }
    }
    None
}

pub(crate) fn module_script_tag(base_path: &str, rel_path: &str) -> String {
    let mut tag = String::with_capacity(base_path.len() + rel_path.len() + 40);
    tag.push_str("\n<script type=\"module\" src=\"");
    if base_path.is_empty() || base_path == "/" {
        tag.push('/');
        tag.push_str(rel_path.trim_start_matches('/'));
    } else {
        tag.push_str(base_path.trim_end_matches('/'));
        tag.push('/');
        tag.push_str(rel_path.trim_start_matches('/'));
    }
    tag.push_str("\"></script>");
    tag
}

pub(crate) fn inject_module_script_tags(
    html: &mut String,
    base_path: &str,
    rel_paths: &[String],
) -> usize {
    let mut count = 0;
    for rel_path in rel_paths {
        let tag = module_script_tag(base_path, rel_path);
        inject_script_tag(html, &tag);
        count += 1;
    }
    count
}

pub(crate) fn inject_script_tag(html: &mut String, tag: &str) {
    if let Some(pos) = html.rfind("</body>") {
        html.insert_str(pos, tag);
    } else {
        html.push_str(tag);
    }
}

fn fxhash_bytes(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

    fn test_hash(s: &str) -> u64 {
        fxhash_bytes(s.as_bytes())
    }

    #[test]
    fn path_for_js_strips_windows_verbatim_prefix() {
        // `canonicalize()` on Windows yields `\\?\`-prefixed verbatim paths.
        // Left intact they normalize to `//?/C:/…`, which bundlers and browsers
        // cannot resolve, so component scripts never load. These are pure
        // string transforms and assert identically on every platform.
        assert_eq!(
            path_for_js(Path::new(r"\\?\C:\tmp\webui-press\template\index.ts")),
            "C:/tmp/webui-press/template/index.ts"
        );
        assert_eq!(
            path_for_js(Path::new(r"\\?\UNC\server\share\index.ts")),
            "//server/share/index.ts"
        );
        // Plain paths (no verbatim prefix) keep their existing behavior.
        assert_eq!(path_for_js(Path::new(r"C:\a\b.ts")), "C:/a/b.ts");
        assert_eq!(path_for_js(Path::new("/tmp/a/b.ts")), "/tmp/a/b.ts");
    }

    #[test]
    fn dependency_free_scripts_build_without_node_modules() -> TestResult {
        let fixture = tempfile::tempdir()?;
        let config = fixture.path().join(".webui-press");
        let site = fixture.path().join("dist");
        fs::create_dir_all(&config)?;
        fs::create_dir_all(&site)?;
        let pages = [PageBundleEntry {
            id: 7,
            page_path: "/native/".to_string(),
            component_scripts: Vec::new(),
            explicit_scripts: vec![ScriptSource::Inline(
                "document.documentElement.dataset.nativePress = 'ready';".to_string(),
            )],
        }];
        let result = bundle_assets(&BundleOptions {
            site_dir: &site,
            base_path: "/docs/",
            node_modules: None,
            root_bundle: None,
            page_bundles: &pages,
            bundler_config: None,
            dev_mode: false,
            config_dir: &config,
            content_dir: fixture.path(),
            runtime_features: None,
        })?;
        assert_eq!(result.page_entry_count, 1);
        assert_eq!(result.component_count, 0);
        assert!(result.script_map[&7][0].starts_with("assets/page-7.js?v="));
        assert!(fs::read_to_string(site.join("assets/page-7.js"))?.contains("nativePress"));
        assert!(!site.join("webui-projection.json").exists());
        assert_eq!(
            fs::read_dir(&site)?.count(),
            1,
            "scratch entries must be removed"
        );
        Ok(())
    }

    #[test]
    fn common_project_root_rejects_filesystem_scope() {
        #[cfg(not(windows))]
        let roots = [PathBuf::from("/a/project"), PathBuf::from("/b/project")];
        #[cfg(windows)]
        let roots = [PathBuf::from("C:/project"), PathBuf::from("D:/project")];
        assert!(common_project_root(&roots).is_err());
    }

    #[test]
    fn native_outputs_are_validated_before_any_file_is_published() -> TestResult {
        let fixture = tempfile::tempdir()?;
        let project = fixture.path().canonicalize()?;
        let site = project.join("dist");
        fs::create_dir_all(&site)?;
        for invalid in ["outside.js", "dist/../outside.js"] {
            let files = BTreeMap::from([
                (PathBuf::from("dist/assets/valid.js"), b"valid".to_vec()),
                (PathBuf::from(invalid), b"invalid".to_vec()),
            ]);
            assert!(publish_bundle_files(&project, &site, &files).is_err());
            assert!(!site.join("assets/valid.js").exists());
            assert!(!project.join("outside.js").exists());
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn native_outputs_cannot_follow_symlinks_outside_the_site() -> TestResult {
        let fixture = tempfile::tempdir()?;
        let project = fixture.path().canonicalize()?;
        let site = project.join("dist");
        let outside = project.join("outside");
        fs::create_dir_all(&site)?;
        fs::create_dir_all(&outside)?;
        std::os::unix::fs::symlink(&outside, site.join("assets"))?;
        let files = BTreeMap::from([(
            PathBuf::from("dist/assets/escape.js"),
            b"must not be published".to_vec(),
        )]);
        assert!(publish_bundle_files(&project, &site, &files).is_err());
        assert!(!outside.join("escape.js").exists());
        Ok(())
    }

    #[test]
    fn native_text_loaders_and_virtual_appearance_have_stable_output() -> TestResult {
        let fixture = tempfile::tempdir()?;
        let config = fixture.path().join(".webui-press");
        let site = fixture.path().join("dist");
        fs::create_dir_all(&config)?;
        fs::create_dir_all(&site)?;
        fs::write(config.join("style.css"), ".native-press { color: red; }")?;
        fs::write(config.join("card.html"), "<p>native text loader</p>")?;
        fs::write(
            config.join("entry.ts"),
            concat!(
                "import css from './style.css';\n",
                "import html from './card.html';\n",
                "import { getAppearance } from '@microsoft/webui-press/appearance.js';\n",
                "document.documentElement.dataset.nativePress = css + html;\n",
                "globalThis.nativeAppearance = getAppearance;\n",
            ),
        )?;
        let pages = [PageBundleEntry {
            id: 0,
            page_path: "/native/".to_string(),
            component_scripts: Vec::new(),
            explicit_scripts: vec![ScriptSource::File("entry.ts".to_string())],
        }];
        let opts = BundleOptions {
            site_dir: &site,
            base_path: "/",
            node_modules: None,
            root_bundle: None,
            page_bundles: &pages,
            bundler_config: None,
            dev_mode: false,
            config_dir: &config,
            content_dir: fixture.path(),
            runtime_features: None,
        };
        let first = bundle_assets(&opts)?;
        let bytes = fs::read(site.join("assets/page-0.js"))?;
        let second = bundle_assets(&opts)?;
        assert_eq!(first.script_map, second.script_map);
        assert_eq!(bytes, fs::read(site.join("assets/page-0.js"))?);
        let source = String::from_utf8(bytes)?;
        assert!(source.contains(".native-press"));
        assert!(source.contains("native text loader"));
        assert!(source.contains("@microsoft/webui-press/appearance"));
        assert!(!source.contains(".webui-press-bundle-"));
        Ok(())
    }

    #[test]
    fn only_component_entries_install_the_framework_runtime() -> TestResult {
        let temporary = tempfile::tempdir()?;
        let framework = temporary
            .path()
            .join("@microsoft")
            .join("webui-framework")
            .join("dist");
        fs::create_dir_all(&framework)?;
        fs::write(framework.join("index.js"), "export {};")?;
        let mut entry = String::new();
        append_framework_runtime(&mut entry, false, Some(temporary.path()));
        assert!(entry.is_empty());
        append_framework_runtime(&mut entry, true, Some(temporary.path()));
        assert_eq!(
            entry,
            "import { startRuntime } from '@microsoft/webui-framework/runtime.js';\nimport { linkStyles } from '@microsoft/webui-framework/styles/link.js';\nstartRuntime({ styles: linkStyles });\n"
        );
        Ok(())
    }

    #[test]
    fn native_options_preserve_build_contract() -> TestResult {
        let fixture = tempfile::tempdir()?;
        let site_dir = fixture.path().join("dist");
        let config_dir = fixture.path().join(".webui-press");
        fs::create_dir_all(&site_dir)?;
        fs::create_dir_all(&config_dir)?;
        let cfg = BundlerConfig {
            target: Some("es2020".to_string()),
            external: vec!["aliased".to_string(), "external-package".to_string()],
            alias: HashMap::from([("aliased".to_string(), "./alias.ts".to_string())]),
            define: HashMap::from([("__WEBUI_DEV__".to_string(), "true".to_string())]),
            ..Default::default()
        };
        fs::write(config_dir.join("alias.ts"), "export {};")?;
        let opts = BundleOptions {
            site_dir: &site_dir,
            base_path: "/",
            node_modules: None,
            root_bundle: None,
            page_bundles: &[],
            bundler_config: Some(&cfg),
            dev_mode: false,
            config_dir: &config_dir,
            content_dir: fixture.path(),
            runtime_features: None,
        };
        let entries = [("assets/page-2".to_string(), config_dir.join("alias.ts"))];
        let tsconfig = config_dir.join("tsconfig.json");
        let options = native_build_options(&opts, &entries, &tsconfig)?;
        assert_eq!(options.project, fixture.path().canonicalize()?);
        assert_eq!(
            options.entries,
            BTreeMap::from([(
                "assets/page-2".to_string(),
                PathBuf::from(".webui-press/alias.ts"),
            )])
        );
        assert_eq!(options.out_dir, PathBuf::from("dist"));
        assert_eq!(options.target, "es2020");
        assert_eq!(options.external, ["external-package"]);
        assert_eq!(options.defines["__WEBUI_DEV__"], "true");
        assert_eq!(options.entry_names, "[name].js");
        assert_eq!(options.chunk_names, "assets/[name]-[hash].js");
        assert!(options.minify);
        assert!(!options.development);
        assert!(options.framework.is_none());
        assert_eq!(
            options.aliases["@microsoft/webui-press/appearance.js$"],
            APPEARANCE_MODULE
        );
        assert_eq!(
            options.virtual_modules[APPEARANCE_MODULE],
            include_str!("../template/appearance.ts")
        );
        assert!(matches!(
            options.loaders[".html"],
            webui_client_build::Loader::Text
        ));
        assert!(matches!(
            options.loaders[".css"],
            webui_client_build::Loader::Text
        ));
        assert_eq!(options.tsconfig, Some(tsconfig));
        let semantics: serde_json::Value = serde_json::from_str(WEBUI_TSCONFIG)?;
        assert_eq!(semantics["compilerOptions"]["experimentalDecorators"], true);
        assert_eq!(
            semantics["compilerOptions"]["useDefineForClassFields"],
            false
        );
        Ok(())
    }

    #[test]
    fn native_options_fold_production_flag_but_not_development() -> TestResult {
        let fixture = tempfile::tempdir()?;
        let site = fixture.path().join("dist");
        fs::create_dir_all(&site)?;
        let mut opts = BundleOptions {
            site_dir: &site,
            base_path: "/",
            node_modules: None,
            root_bundle: None,
            page_bundles: &[],
            bundler_config: None,
            dev_mode: false,
            config_dir: fixture.path(),
            content_dir: fixture.path(),
            runtime_features: None,
        };
        let tsconfig = fixture.path().join("tsconfig.json");
        let prod = native_build_options(&opts, &[], &tsconfig)?;
        assert_eq!(prod.defines["__WEBUI_DEV__"], "false");
        opts.dev_mode = true;
        let dev = native_build_options(&opts, &[], &tsconfig)?;
        assert!(!dev.defines.contains_key("__WEBUI_DEV__"));
        assert!(!dev.minify);
        assert!(dev.development);
        Ok(())
    }

    #[test]
    fn native_build_preserves_package_subpath_externals() -> TestResult {
        let fixture = tempfile::tempdir()?;
        let site = fixture.path().join("dist");
        fs::create_dir_all(&site)?;
        let pages = [PageBundleEntry {
            id: 0,
            page_path: "/native/".to_string(),
            component_scripts: Vec::new(),
            explicit_scripts: vec![ScriptSource::Inline(
                concat!(
                    "import { value } from 'external-package/subpath';\n",
                    "globalThis.nativeExternal = [value, __WEBUI_DEV__];\n",
                )
                .to_string(),
            )],
        }];
        let cfg = BundlerConfig {
            external: vec!["external-package".to_string()],
            ..Default::default()
        };
        let result = bundle_assets(&BundleOptions {
            site_dir: &site,
            base_path: "/",
            node_modules: None,
            root_bundle: None,
            page_bundles: &pages,
            bundler_config: Some(&cfg),
            dev_mode: false,
            config_dir: fixture.path(),
            content_dir: fixture.path(),
            runtime_features: None,
        })?;
        assert_eq!(result.page_entry_count, 1);
        let source = fs::read_to_string(site.join("assets/page-0.js"))?;
        assert!(source.contains("external-package/subpath"));
        assert!(source.contains("nativeExternal"));
        assert!(!source.contains("__WEBUI_DEV__"));
        Ok(())
    }

    #[test]
    fn native_build_preserves_explicit_production_defines() -> TestResult {
        let fixture = tempfile::tempdir()?;
        let site = fixture.path().join("dist");
        fs::create_dir_all(&site)?;
        let pages = [PageBundleEntry {
            id: 0,
            page_path: "/native/".to_string(),
            component_scripts: Vec::new(),
            explicit_scripts: vec![ScriptSource::Inline(
                "globalThis.nativeDevOverride = __WEBUI_DEV__;".to_string(),
            )],
        }];
        let cfg = BundlerConfig {
            define: HashMap::from([("__WEBUI_DEV__".to_string(), "true".to_string())]),
            ..Default::default()
        };
        bundle_assets(&BundleOptions {
            site_dir: &site,
            base_path: "/",
            node_modules: None,
            root_bundle: None,
            page_bundles: &pages,
            bundler_config: Some(&cfg),
            dev_mode: false,
            config_dir: fixture.path(),
            content_dir: fixture.path(),
            runtime_features: None,
        })?;
        let source = fs::read_to_string(site.join("assets/page-0.js"))?;
        assert!(source.contains("nativeDevOverride"));
        assert!(!source.contains("__WEBUI_DEV__"));
        Ok(())
    }

    #[test]
    fn native_build_errors_remove_owned_scratch_without_publishing_entries() -> TestResult {
        let fixture = tempfile::tempdir()?;
        let site = fixture.path().join("dist");
        fs::create_dir_all(&site)?;
        let pages = [PageBundleEntry {
            id: 0,
            page_path: "/invalid/".to_string(),
            component_scripts: Vec::new(),
            explicit_scripts: vec![ScriptSource::Inline("const invalid = ;".to_string())],
        }];
        let result = bundle_assets(&BundleOptions {
            site_dir: &site,
            base_path: "/",
            node_modules: None,
            root_bundle: None,
            page_bundles: &pages,
            bundler_config: None,
            dev_mode: false,
            config_dir: fixture.path(),
            content_dir: fixture.path(),
            runtime_features: None,
        });
        assert!(result.is_err());
        assert!(!site.join("assets/page-0.js").exists());
        assert!(!site.join("webui-projection.json").exists());
        for entry in fs::read_dir(&site)? {
            assert!(!entry?
                .file_name()
                .to_string_lossy()
                .starts_with(".webui-press-bundle-"));
        }
        Ok(())
    }

    #[test]
    fn config_component_source_preserves_npm_packages() {
        let cwd = Path::new("project");

        assert_eq!(resolve_config_component_source("@mai-ui", cwd), "@mai-ui");
        assert_eq!(
            resolve_config_component_source("@mai-ui/button", cwd),
            "@mai-ui/button"
        );
        assert_eq!(
            resolve_config_component_source("plain-widget", cwd),
            "plain-widget"
        );
    }

    #[test]
    fn config_component_source_resolves_local_paths() {
        let cwd = Path::new("project");

        assert_eq!(
            std::path::PathBuf::from(resolve_config_component_source("./components", cwd)),
            cwd.join("./components")
        );
    }

    #[test]
    fn discover_component_scripts_pairs_html_and_ts() -> TestResult {
        let root = std::env::temp_dir().join(format!(
            "webui-press-component-script-test-{}-{:x}",
            std::process::id(),
            test_hash("component-script")
        ));
        if root.exists() {
            fs::remove_dir_all(&root)?;
        }
        fs::create_dir_all(root.join("my-widget"))?;
        fs::create_dir_all(root.join("html-only"))?;
        fs::write(root.join("my-widget/my-widget.ts"), "")?;
        fs::write(root.join("my-widget/my-widget.html"), "<p>widget</p>")?;
        fs::write(root.join("html-only/html-only.html"), "<p>no script</p>")?;

        let index = discover_component_scripts(&[root.to_string_lossy().into_owned()])?;
        let expected = root.join("my-widget/my-widget.ts").canonicalize()?;

        fs::remove_dir_all(&root)?;

        assert_eq!(index.len(), 1);
        let Some(script) = index.get("my-widget") else {
            panic!("my-widget script should be discovered");
        };
        assert_eq!(script.script_path, expected);
        Ok(())
    }

    #[test]
    fn collect_component_scripts_for_html_follows_nested_local_components() -> TestResult {
        let root = std::env::temp_dir().join(format!(
            "webui-press-component-nesting-test-{}-{:x}",
            std::process::id(),
            test_hash("component-nesting")
        ));
        if root.exists() {
            fs::remove_dir_all(&root)?;
        }
        fs::create_dir_all(root.join("live-preview"))?;
        fs::create_dir_all(root.join("inner-card"))?;
        fs::write(
            root.join("live-preview/live-preview.html"),
            "<section><inner-card></inner-card></section>",
        )?;
        fs::write(root.join("live-preview/live-preview.ts"), "")?;
        fs::write(root.join("inner-card/inner-card.html"), "<slot></slot>")?;
        fs::write(root.join("inner-card/inner-card.ts"), "")?;

        let index = discover_component_scripts(&[root.to_string_lossy().into_owned()])?;
        let scripts =
            collect_component_scripts_for_html(&["<live-preview></live-preview>"], &index)?;
        let expected_live = root.join("live-preview/live-preview.ts").canonicalize()?;
        let expected_inner = root.join("inner-card/inner-card.ts").canonicalize()?;

        fs::remove_dir_all(&root)?;

        assert_eq!(scripts, vec![expected_live, expected_inner]);
        Ok(())
    }

    #[test]
    fn page_bundle_signature_matches_identical_import_sets() {
        let config_dir = Path::new("/repo/.webui-press");
        let components = vec![
            PathBuf::from("/repo/components/live-preview/live-preview.ts"),
            PathBuf::from("/repo/components/inner-card/inner-card.ts"),
        ];
        let reversed_components = vec![
            PathBuf::from("/repo/components/inner-card/inner-card.ts"),
            PathBuf::from("/repo/components/live-preview/live-preview.ts"),
        ];
        let scripts = vec![
            ScriptSource::File("./scripts/custom.ts".to_string()),
            ScriptSource::Inline("import \"@mai-ui/button/define.js\";".to_string()),
        ];

        assert_eq!(
            page_bundle_signature(&components, &scripts, config_dir),
            page_bundle_signature(&reversed_components, &scripts, config_dir)
        );

        let changed = vec![ScriptSource::Inline(
            "import \"@mai-ui/card/define.js\";".to_string(),
        )];
        assert_ne!(
            page_bundle_signature(&components, &scripts, config_dir),
            page_bundle_signature(&components, &changed, config_dir)
        );
    }

    #[test]
    fn external_projection_manifest_is_loaded_without_local_scripts() -> TestResult {
        let root = std::env::temp_dir().join(format!(
            "webui-press-external-only-projection-test-{}-{:x}",
            std::process::id(),
            test_hash("external-only-projection")
        ));
        fs::remove_dir_all(&root).ok();
        fs::create_dir_all(&root)?;
        let config = BundlerConfig {
            projection_manifests: vec!["missing-projection.json".to_string()],
            ..BundlerConfig::default()
        };

        let result = bundle_assets(&BundleOptions {
            site_dir: &root,
            base_path: "/",
            node_modules: None,
            root_bundle: None,
            page_bundles: &[],
            bundler_config: Some(&config),
            dev_mode: false,
            config_dir: &root,
            content_dir: &root,
            runtime_features: None,
        });

        fs::remove_dir_all(&root)?;
        let Err(error) = result else {
            panic!("configured external manifest must be loaded");
        };
        assert!(error.to_string().contains("PROJ-M001"));
        Ok(())
    }

    #[test]
    fn generated_bundle_entries_stay_on_the_site_volume() {
        let site_dir = Path::new("D:/project/dist");
        let generated = bundle_temp_path(site_dir, "abc");
        let expected_name = format!(".webui-press-bundle-{}-abc", std::process::id());

        assert!(generated.starts_with(site_dir));
        assert_eq!(
            generated.file_name().and_then(|name| name.to_str()),
            Some(expected_name.as_str())
        );
    }

    #[test]
    fn generated_bundle_entries_use_absolute_native_paths() -> TestResult {
        let generated = resolved_bundle_temp_path(Path::new("relative-site"), "abc")?;
        assert!(generated.is_absolute());
        Ok(())
    }

    #[test]
    fn versioned_output_map_keeps_stable_entries_cache_busted() -> TestResult {
        let root = std::env::temp_dir().join(format!(
            "webui-press-output-url-test-{}-{:x}",
            std::process::id(),
            test_hash("output-url-map")
        ));
        fs::remove_dir_all(&root).ok();
        fs::create_dir_all(root.join("assets"))?;
        let entry = root.join("assets/page-0.js");
        fs::write(&entry, "export const value = 1;")?;

        let identity = entry.canonicalize()?;
        let urls = collect_versioned_output_urls(
            &root,
            "/docs/",
            std::slice::from_ref(&identity),
            &[&identity],
        )?;
        let href = urls.get(&identity).ok_or("generated output URL missing")?;

        assert!(href.starts_with("/docs/assets/page-0.js?v="));
        fs::write(&entry, "export const value = 2;")?;
        let rebuilt = collect_versioned_output_urls(
            &root,
            "/docs/",
            std::slice::from_ref(&identity),
            &[&identity],
        )?;
        assert_ne!(rebuilt.get(&identity), Some(href));
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn content_hashed_preloads_keep_the_emitted_import_url() -> TestResult {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        fs::create_dir_all(&fixtures)?;
        let root = tempfile::tempdir_in(fixtures)?;
        fs::create_dir_all(root.path().join("assets"))?;
        let chunk = root.path().join("assets/chunk-ABC12345.js");
        fs::write(&chunk, "export const value = 1;")?;
        let identity = chunk.canonicalize()?;

        for base in ["/", "/nested/docs/"] {
            let urls = collect_versioned_output_urls(
                root.path(),
                base,
                std::slice::from_ref(&identity),
                &[],
            )?;
            assert_eq!(
                urls.get(&identity).map(String::as_str),
                Some(format!("{base}assets/chunk-ABC12345.js").as_str())
            );
        }
        Ok(())
    }

    #[test]
    fn temp_dir_guard_removes_directory_on_drop() -> TestResult {
        let root = std::env::temp_dir().join(format!(
            "webui-press-temp-guard-test-{}-{:x}",
            std::process::id(),
            test_hash("temp-guard")
        ));
        if root.exists() {
            fs::remove_dir_all(&root)?;
        }
        fs::create_dir_all(&root)?;

        {
            let _guard = TempDirGuard::new(root.clone());
            assert!(root.exists());
        }

        assert!(!root.exists());
        Ok(())
    }

    #[test]
    fn resolve_bundle_script_file_rejects_outside_project() -> TestResult {
        let root = std::env::temp_dir().join(format!(
            "webui-press-script-sandbox-test-{}-{:x}",
            std::process::id(),
            test_hash("script-sandbox")
        ));
        if root.exists() {
            fs::remove_dir_all(&root)?;
        }
        let project = root.join("project");
        let config_dir = project.join(".webui-press");
        let outside = root.join("outside");
        fs::create_dir_all(&config_dir)?;
        fs::create_dir_all(&outside)?;
        fs::write(outside.join("secret.ts"), "console.log('secret');")?;

        let Err(err) = resolve_bundle_script_file(&config_dir, &project, "../../outside/secret.ts")
        else {
            panic!("outside script should be rejected");
        };

        fs::remove_dir_all(&root)?;
        assert!(err.to_string().contains("outside the docs project"));
        Ok(())
    }

    #[test]
    fn validate_inline_script_imports_rejects_absolute_import_after_code() -> TestResult {
        let root = std::env::temp_dir().join(format!(
            "webui-press-inline-sandbox-test-{}-{:x}",
            std::process::id(),
            test_hash("inline-sandbox")
        ));
        if root.exists() {
            fs::remove_dir_all(&root)?;
        }
        fs::create_dir_all(root.join(".webui-press"))?;
        let allowed_roots = allowed_script_roots(&root.join(".webui-press"), &root)?;
        let absolute_import = root.join("secret.js").to_string_lossy().replace('\\', "/");
        let code = format!("console.log('before'); import \"{absolute_import}\";");

        let Err(err) =
            validate_inline_script_imports(&code, &root.join(".webui-press"), &allowed_roots, None)
        else {
            panic!("absolute import should be rejected");
        };

        fs::remove_dir_all(&root)?;
        assert!(err.to_string().contains("absolute filesystem path"));
        Ok(())
    }

    #[test]
    fn import_specifiers_find_imports_after_code_and_dynamic_imports() {
        let imports = import_specifiers(
            r#"console.log("start"); import "./after.js"; const x = import('@pkg/dynamic');"#,
        );
        assert_eq!(imports, vec!["./after.js", "@pkg/dynamic"]);
    }

    #[test]
    fn import_only_relative_imports_detects_wrapper_entries() {
        let imports = import_only_relative_imports(
            r#"import"./chunk-a.js";import "./chunk-b.js";"#,
            "assets/page-0.js",
        );
        assert_eq!(
            imports,
            Some(vec![
                "assets/chunk-a.js".to_string(),
                "assets/chunk-b.js".to_string()
            ])
        );

        assert_eq!(
            import_only_relative_imports(
                r#"import{a as b}from"./chunk-a.js";console.log(b);"#,
                "assets/page-0.js"
            ),
            None
        );
    }

    #[test]
    fn page_script_paths_flattens_import_only_wrapper() -> TestResult {
        let root = std::env::temp_dir().join(format!(
            "webui-press-wrapper-flatten-test-{}-{:x}",
            std::process::id(),
            test_hash("wrapper-flatten")
        ));
        if root.exists() {
            fs::remove_dir_all(&root)?;
        }
        let assets = root.join("assets");
        fs::create_dir_all(&assets)?;
        fs::write(
            assets.join("page-0.js"),
            r#"import"./chunk-a.js";import"./chunk-b.js";import"./chunk-shared.js";"#,
        )?;
        fs::write(
            assets.join("chunk-a.js"),
            r#"import"./chunk-shared.js";console.log("a");"#,
        )?;
        fs::write(assets.join("chunk-b.js"), r#"console.log("b");"#)?;
        fs::write(assets.join("chunk-shared.js"), r#"console.log("shared");"#)?;

        let mut root_imports = HashSet::new();
        root_imports.insert("assets/chunk-shared.js".to_string());
        let paths = page_script_paths(
            &root,
            "assets/page-0.js",
            &assets.join("page-0.js"),
            &root_imports,
        )?;

        assert!(!assets.join("page-0.js").exists());
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0], "assets/chunk-a.js");
        assert_eq!(paths[1], "assets/chunk-b.js");
        assert!(!paths
            .iter()
            .any(|path| path.starts_with("assets/chunk-shared.js")));

        fs::remove_dir_all(&root)?;
        Ok(())
    }

    // --- extract_bundle_scripts -------------------------------------------

    #[test]
    fn extract_bundle_scripts_ignores_non_bundle() {
        let html = r#"<script type="module">console.log("hi");</script>"#;
        let (out, scripts) = extract_bundle_scripts(html);
        assert_eq!(scripts.len(), 0);
        assert_eq!(out, html);
    }

    #[test]
    fn extract_bundle_scripts_multiple() {
        let html = concat!(
            r#"<script type="module" bundle>import "a";</script>"#,
            r#"<p>middle</p>"#,
            r#"<script type="module" bundle src="./b.ts"></script>"#,
        );
        let (out, scripts) = extract_bundle_scripts(html);
        assert_eq!(scripts.len(), 2);
        assert!(matches!(&scripts[0], ScriptSource::Inline(s) if s.contains("import \"a\"")));
        assert!(matches!(&scripts[1], ScriptSource::File(s) if s == "./b.ts"));
        assert!(out.contains("<p>middle</p>"));
        assert!(!out.contains("<script"));
    }

    #[test]
    fn extract_bundle_scripts_empty_body_no_src_skipped() {
        let html = r#"<script type="module" bundle></script>"#;
        let (out, scripts) = extract_bundle_scripts(html);
        assert_eq!(scripts.len(), 0);
        assert_eq!(out, html); // passes through unchanged
    }

    // --- has_bundle_attr --------------------------------------------------

    #[test]
    fn has_bundle_attr_standalone() {
        assert!(has_bundle_attr(r#" type="module" bundle"#));
        assert!(has_bundle_attr(r#" bundle type="module""#));
        assert!(has_bundle_attr(" bundle"));
        assert!(has_bundle_attr(r#" bundle="" type="module""#));
    }

    #[test]
    fn has_bundle_attr_not_substring() {
        assert!(!has_bundle_attr(r#" type="module" data-bundle="true""#));
        assert!(!has_bundle_attr(r#" type="module" data-mode="bundle""#));
        assert!(!has_bundle_attr(r#" unbundle"#));
    }

    // --- extract_src_attr -------------------------------------------------

    #[test]
    fn extract_src_attr_single_quotes() {
        assert_eq!(extract_src_attr(" src='bar.js'"), Some("bar.js"));
    }

    // --- script tag injection --------------------------------------------

    #[test]
    fn module_script_tag_prefixes_base_path() {
        let tag = module_script_tag("/webui/", "assets/page-0.js?v=abc");
        assert_eq!(
            tag,
            "\n<script type=\"module\" src=\"/webui/assets/page-0.js?v=abc\"></script>"
        );
    }

    #[test]
    fn module_script_tag_handles_root_base_path() {
        assert_eq!(
            module_script_tag("/", "assets/page-0.js"),
            "\n<script type=\"module\" src=\"/assets/page-0.js\"></script>"
        );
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
        // template `${...}` imports, and regex literals containing quotes all fail closed.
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
    fn native_options_emit_derived_features_and_honor_explicit_define_override() -> TestResult {
        let fixture = tempfile::tempdir()?;
        let site = fixture.path().join("site");
        fs::create_dir_all(&site)?;
        let entry = fixture.path().join("entry.ts");
        let tsconfig = fixture.path().join("tsconfig.json");
        fs::write(&entry, "export const x = 1;")?;
        fs::write(&tsconfig, WEBUI_TSCONFIG)?;

        let opts = BundleOptions {
            site_dir: &site,
            base_path: "/",
            node_modules: None,
            root_bundle: None,
            page_bundles: &[],
            bundler_config: None,
            dev_mode: false,
            config_dir: fixture.path(),
            content_dir: fixture.path(),
            runtime_features: Some(webui::FEATURE_HYDRATE | webui::FEATURE_CONDITIONS),
        };
        let derived = native_build_options(&opts, &[("root".into(), entry.clone())], &tsconfig)?;
        assert_eq!(
            derived
                .defines
                .get("__WEBUI_FEATURES__")
                .map(String::as_str),
            Some("80")
        );

        let override_cfg = BundlerConfig {
            define: HashMap::from([("__WEBUI_FEATURES__".to_string(), "127".to_string())]),
            ..BundlerConfig::default()
        };
        let overridden_opts = BundleOptions {
            bundler_config: Some(&override_cfg),
            ..opts
        };
        let overridden =
            native_build_options(&overridden_opts, &[("root".into(), entry)], &tsconfig)?;
        assert_eq!(
            overridden
                .defines
                .get("__WEBUI_FEATURES__")
                .map(String::as_str),
            Some("127")
        );
        Ok(())
    }

    #[test]
    fn inject_script_tag_inserts_before_body_close() {
        let mut html = "<html><body><p>content</p></body></html>".to_string();
        inject_script_tag(
            &mut html,
            "\n<script type=\"module\" src=\"/assets/page-0.js\"></script>",
        );
        assert!(html.contains(
            "<p>content</p>\n<script type=\"module\" src=\"/assets/page-0.js\"></script></body>"
        ));
    }
}
