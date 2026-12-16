// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Build-time detection of static imports that silently defeat `<if lazy>`.
//!
//! When a scripted component is only used inside `<if lazy>` region(s) (never
//! eagerly in the entry template or any non-lazy `<route>`), a leftover static
//! `import` in an eager module pulls that component into the eager bundle and
//! defeats code-splitting without failing the build.
//!
//! This analyzer runs purely at build time with zero protocol or runtime cost:
//! - Builds without lazy regions exit immediately without touching the disk.
//! - Eager template components (entry + non-lazy `<route>` trees) are excluded,
//!   so shared non-lazy components never produce false positives.
//! - TypeScript `import type` / `export type` and dynamic `import()` are
//!   ignored via `webui_projection::StaticImportScanner` (Oxc AST, single
//!   reused arena, zero regex, zero recursion).
//! - When a bundler `ProjectionManifest` supplies `entry_closures`, a second
//!   check catches alias-resolved defeats whose source edges could not be
//!   resolved from relative paths alone.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use webui_handler::lazy_packs::{LazyPackFile, LAZY_SCRIPTS_MODULE};
use webui_parser::component_modules::{
    lazy_manifest_defeat, lazy_static_import_defeat, LazyStaticImportDefeat,
};
use webui_parser::Diagnostic;
use webui_projection::StaticImportScanner;
use webui_protocol::{web_ui_fragment::Fragment, WebUIProtocol};

use crate::lazy_scripts::ComponentScripts;
use crate::projection::ProjectionSnapshot;

const MAX_FILES: usize = 65_535;
const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 64 * 1024 * 1024;
const MAX_REPORTED_ROOTS: usize = 4;

const CONVENTIONAL_ENTRIES: &[&str] = &["index", "main", "entry", "client"];
const SCRIPT_EXTENSIONS: &[&str] = &["ts", "tsx", "mts", "js", "jsx", "mjs", "cts", "cjs"];

/// Inputs for source-level `<if lazy>` static-import defeat analysis.
pub(crate) struct SourceDefeatInput<'a> {
    pub(crate) protocol: &'a WebUIProtocol,
    pub(crate) entry: &'a str,
    pub(crate) app_dir: &'a Path,
    pub(crate) modules_dir: &'a Path,
    pub(crate) packs: &'a [LazyPackFile],
    pub(crate) component_scripts: &'a ComponentScripts,
    pub(crate) component_modules: &'a BTreeMap<String, String>,
    pub(crate) module_entry_srcs: &'a [String],
}

/// Detect eager static imports of `<if lazy>`-only components from source files.
pub(crate) fn detect_source_defeats(input: &SourceDefeatInput<'_>, warnings: &mut Vec<Diagnostic>) {
    if input.packs.is_empty() {
        return;
    }
    let eager_components = non_lazy_template_components(input.protocol, input.entry);
    let lazy_regions = lazy_only_scripted_regions(
        input.packs,
        &eager_components,
        input.component_scripts,
        input.component_modules,
    );
    if lazy_regions.is_empty() {
        return;
    }

    let canonical_app =
        std::fs::canonicalize(input.app_dir).unwrap_or_else(|_| input.app_dir.to_path_buf());
    let canonical_modules = std::fs::canonicalize(input.modules_dir)
        .unwrap_or_else(|_| input.modules_dir.to_path_buf());
    let generated_lazy_path = canonical_file(&canonical_modules.join(LAZY_SCRIPTS_MODULE));

    let targets = LazyTargets::build(
        &lazy_regions,
        input.component_scripts,
        input.component_modules,
        &canonical_modules,
    );
    if targets.is_empty() {
        return;
    }

    let mut state = NestedScanState {
        canonical_app: &canonical_app,
        canonical_modules: &canonical_modules,
        scanner: StaticImportScanner::new(),
        cache: ScanCache::new(generated_lazy_path),
        reported: HashSet::new(),
    };

    let eager_roots =
        collect_eager_roots(input, &eager_components, &targets.all_lazy_paths, &state);

    if !eager_roots.is_empty() {
        let scan = walk_static_graph(&eager_roots, &targets, &mut state.scanner, &mut state.cache);
        emit_scan_warnings(
            &scan,
            &lazy_regions,
            state.canonical_app,
            &mut state.reported,
            warnings,
        );
    }

    detect_nested_lazy_defeats(
        input,
        &eager_components,
        &lazy_regions,
        &mut state,
        warnings,
    );
}

/// Inputs for manifest-level `<if lazy>` defeat analysis.
pub(crate) struct ManifestDefeatInput<'a> {
    pub(crate) protocol: &'a WebUIProtocol,
    pub(crate) entry: &'a str,
    pub(crate) module_entry_srcs: &'a [String],
    pub(crate) packs: &'a [LazyPackFile],
    pub(crate) snapshot: &'a ProjectionSnapshot,
}

/// Detect bundler-manifest-proven defeats (e.g. via bundler path aliases) for
/// lazy-only components not already reported by source analysis.
///
/// Restricts eager output membership to entry closures referenced by the
/// current page's `<script type="module" src>` entries so unrelated entries in
/// a multi-entry manifest never produce false-positive warnings.
pub(crate) fn detect_manifest_defeats(
    input: &ManifestDefeatInput<'_>,
    warnings: &mut Vec<Diagnostic>,
) {
    if input.packs.is_empty()
        || input.snapshot.entry_closures.is_empty()
        || input.module_entry_srcs.is_empty()
    {
        return;
    }
    let eager_components = non_lazy_template_components(input.protocol, input.entry);
    let eager_outputs = page_eager_outputs(&input.snapshot.entry_closures, input.module_entry_srcs);
    if eager_outputs.is_empty() {
        return;
    }

    let mut regions_by_tag: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for pack in input.packs.iter().filter(|pack| !pack.is_shared_chunk()) {
        for tag in &pack.components {
            if !eager_components.contains(tag.as_str()) {
                regions_by_tag
                    .entry(tag.as_str())
                    .or_default()
                    .push(pack.region.as_str());
            }
        }
    }

    let already_warned: HashSet<String> = warnings
        .iter()
        .filter(|w| w.error_code() == Some(webui_parser::codes::LAZY_STATIC_IMPORT_DEFEAT))
        .filter_map(|w| extract_warned_tag(w.title()).map(str::to_owned))
        .collect();

    for (tag, mut regions) in regions_by_tag {
        if already_warned.contains(tag) {
            continue;
        }
        let Some(component) = input.snapshot.components.get(tag) else {
            continue;
        };
        let mut matched_outputs: Vec<&str> = component
            .outputs
            .iter()
            .filter(|output| eager_outputs.contains(output.identity.as_path()))
            .map(|output| output.key.as_str())
            .collect();
        if matched_outputs.is_empty() {
            continue;
        }
        matched_outputs.sort_unstable();
        matched_outputs.dedup();
        regions.sort_unstable();
        regions.dedup();
        warnings.push(lazy_manifest_defeat(
            tag,
            &component.module,
            &regions,
            &matched_outputs,
        ));
    }
}

fn extract_warned_tag(title: &str) -> Option<&str> {
    let (_, rest) = title.split_once("splitting for <")?;
    let (tag, _) = rest.split_once('>')?;
    Some(tag)
}

/// Collect canonical physical output identities belonging to the entry closures
/// loaded by this page's `<script type="module" src>` elements.
///
/// Comparing canonical `PathBuf` identities rather than relative manifest keys
/// avoids false positives when merged projection manifests from independent
/// roots reuse identical relative paths such as `dist/shared.js`.
fn page_eager_outputs<'a>(
    entry_closures: &'a BTreeMap<PathBuf, crate::projection::EntryClosure>,
    module_entry_srcs: &[String],
) -> HashSet<&'a Path> {
    let mut eager_outputs = HashSet::new();
    for src in module_entry_srcs {
        if src.contains("//") || src.contains(':') {
            continue;
        }
        let clean = src
            .split(['?', '#'])
            .next()
            .unwrap_or("")
            .trim_start_matches('/')
            .trim_start_matches("./");
        if clean.is_empty() {
            continue;
        }
        let src_file = match clean.rfind('/') {
            Some(index) => &clean[index + 1..],
            None => clean,
        };
        if src_file.is_empty() {
            continue;
        }
        let mut by_basename: Vec<(&PathBuf, &crate::projection::EntryClosure)> = entry_closures
            .iter()
            .filter(|(_, closure)| {
                let entry_file = match closure.entry_key.rfind('/') {
                    Some(index) => &closure.entry_key[index + 1..],
                    None => closure.entry_key.as_str(),
                };
                entry_file == src_file
            })
            .collect();
        let matched = match by_basename.len() {
            0 => None,
            1 => by_basename.pop(),
            _ if clean.contains('/') => {
                let suffix = format!("/{clean}");
                let mut exact: Vec<_> = by_basename
                    .into_iter()
                    .filter(|(_, closure)| {
                        closure.entry_key == clean || closure.entry_key.ends_with(&suffix)
                    })
                    .collect();
                if exact.len() == 1 {
                    exact.pop()
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some((entry_identity, closure)) = matched {
            eager_outputs.insert(entry_identity.as_path());
            for member in &closure.members {
                eager_outputs.insert(member.identity.as_path());
            }
        }
    }
    eager_outputs
}

/// Every component tag reachable from `entry` or any `<route>` without
/// crossing `<if lazy>`.
pub(crate) fn non_lazy_template_components<'a>(
    protocol: &'a WebUIProtocol,
    entry: &str,
) -> HashSet<&'a str> {
    let mut components = HashSet::new();
    let Some((entry_key, _)) = protocol.fragments.get_key_value(entry) else {
        return components;
    };
    let mut visited = HashSet::new();
    let mut pending = vec![entry_key.as_str()];
    while let Some(id) = pending.pop() {
        if !visited.insert(id) {
            continue;
        }
        let Some(list) = protocol.fragments.get(id) else {
            continue;
        };
        for fragment in &list.fragments {
            match fragment.fragment.as_ref() {
                Some(Fragment::Component(component)) => {
                    components.insert(component.fragment_id.as_str());
                    pending.push(component.fragment_id.as_str());
                }
                Some(Fragment::ForLoop(repeat)) => pending.push(repeat.fragment_id.as_str()),
                Some(Fragment::IfCond(condition)) if !condition.lazy => {
                    pending.push(condition.fragment_id.as_str());
                }
                Some(Fragment::Attribute(attribute)) if !attribute.template.is_empty() => {
                    pending.push(attribute.template.as_str());
                }
                Some(Fragment::Route(route)) => {
                    push_route_fragments(protocol, route, &mut components, &mut pending);
                }
                _ => {}
            }
        }
    }
    components
}

fn push_route_fragments<'a>(
    protocol: &'a WebUIProtocol,
    root: &'a webui_protocol::WebUIFragmentRoute,
    components: &mut HashSet<&'a str>,
    pending: &mut Vec<&'a str>,
) {
    let mut routes = vec![root];
    while let Some(route) = routes.pop() {
        for candidate in [
            route.fragment_id.as_str(),
            route.pending_component.as_str(),
            route.error_component.as_str(),
        ] {
            if !candidate.is_empty() {
                if protocol.fragments.contains_key(candidate) {
                    components.insert(candidate);
                }
                pending.push(candidate);
            }
        }
        if !route.content_fragment_id.is_empty() {
            pending.push(route.content_fragment_id.as_str());
        }
        routes.extend(route.children.iter());
    }
}

/// Components reachable from a single component root without crossing `<if lazy>`
/// or `<route>`.
fn component_non_lazy_closure<'a>(protocol: &'a WebUIProtocol, root: &'a str) -> HashSet<&'a str> {
    let mut components = HashSet::new();
    let mut visited = HashSet::new();
    let mut pending = vec![root];
    while let Some(id) = pending.pop() {
        if !visited.insert(id) {
            continue;
        }
        let Some(list) = protocol.fragments.get(id) else {
            continue;
        };
        for fragment in &list.fragments {
            match fragment.fragment.as_ref() {
                Some(Fragment::Component(component)) => {
                    components.insert(component.fragment_id.as_str());
                    pending.push(component.fragment_id.as_str());
                }
                Some(Fragment::ForLoop(repeat)) => pending.push(repeat.fragment_id.as_str()),
                Some(Fragment::IfCond(condition)) if !condition.lazy => {
                    pending.push(condition.fragment_id.as_str());
                }
                Some(Fragment::Attribute(attribute)) if !attribute.template.is_empty() => {
                    pending.push(attribute.template.as_str());
                }
                _ => {}
            }
        }
    }
    components
}

fn lazy_only_scripted_regions<'a>(
    packs: &'a [LazyPackFile],
    eager_components: &HashSet<&str>,
    component_scripts: &ComponentScripts,
    component_modules: &BTreeMap<String, String>,
) -> BTreeMap<&'a str, Vec<&'a str>> {
    let mut map: BTreeMap<&'a str, Vec<&'a str>> = BTreeMap::new();
    for pack in packs.iter().filter(|pack| !pack.is_shared_chunk()) {
        for tag in &pack.components {
            if eager_components.contains(tag.as_str()) {
                continue;
            }
            let has_script = component_scripts
                .get(tag.as_str())
                .is_some_and(Option::is_some)
                || component_modules.contains_key(tag.as_str());
            if !has_script {
                continue;
            }
            map.entry(tag.as_str())
                .or_default()
                .push(pack.region.as_str());
        }
    }
    for regions in map.values_mut() {
        regions.sort_unstable();
        regions.dedup();
    }
    map
}

enum EffectiveModule<'a> {
    Local(PathBuf),
    External(&'a str),
}

/// Resolve the effective implementation module for `tag`: an explicit
/// `component_modules` override wins over any discovered sibling script.
fn effective_component_module<'a>(
    tag: &str,
    component_scripts: &ComponentScripts,
    component_modules: &'a BTreeMap<String, String>,
    modules_dir: &Path,
) -> Option<EffectiveModule<'a>> {
    if let Some(specifier) = component_modules.get(tag) {
        if specifier.starts_with("./") || specifier.starts_with("../") {
            let clean = strip_query_and_fragment(specifier);
            return resolve_relative_module(modules_dir, clean).map(EffectiveModule::Local);
        }
        return Some(EffectiveModule::External(specifier.as_str()));
    }
    let path = component_scripts.get(tag)?.as_deref()?;
    canonical_file(path).map(EffectiveModule::Local)
}

fn strip_query_and_fragment(specifier: &str) -> &str {
    let mut end = specifier.len();
    if let Some(query) = specifier.find('?') {
        end = end.min(query);
    }
    if let Some(fragment) = specifier.get(1..).and_then(|rest| rest.find('#')) {
        end = end.min(fragment + 1);
    }
    &specifier[..end]
}

struct LazyTargets<'a> {
    by_path: HashMap<PathBuf, Vec<&'a str>>,
    by_specifier: HashMap<&'a str, Vec<&'a str>>,
    all_lazy_paths: HashSet<PathBuf>,
}

impl<'a> LazyTargets<'a> {
    fn build(
        lazy_regions: &BTreeMap<&'a str, Vec<&'a str>>,
        component_scripts: &ComponentScripts,
        component_modules: &'a BTreeMap<String, String>,
        modules_dir: &Path,
    ) -> Self {
        let mut by_path: HashMap<PathBuf, Vec<&'a str>> = HashMap::new();
        let mut by_specifier: HashMap<&'a str, Vec<&'a str>> = HashMap::new();
        let mut all_lazy_paths = HashSet::new();

        for &tag in lazy_regions.keys() {
            match effective_component_module(tag, component_scripts, component_modules, modules_dir)
            {
                Some(EffectiveModule::Local(resolved)) => {
                    all_lazy_paths.insert(resolved.clone());
                    let entry = by_path.entry(resolved).or_default();
                    if !entry.contains(&tag) {
                        entry.push(tag);
                    }
                }
                Some(EffectiveModule::External(specifier)) => {
                    let entry = by_specifier.entry(specifier).or_default();
                    if !entry.contains(&tag) {
                        entry.push(tag);
                    }
                }
                None => {}
            }
        }
        Self {
            by_path,
            by_specifier,
            all_lazy_paths,
        }
    }

    fn is_empty(&self) -> bool {
        self.by_path.is_empty() && self.by_specifier.is_empty()
    }
}

fn collect_eager_roots(
    input: &SourceDefeatInput<'_>,
    eager_components: &HashSet<&str>,
    lazy_paths: &HashSet<PathBuf>,
    state: &NestedScanState<'_>,
) -> Vec<PathBuf> {
    let mut roots: BTreeSet<PathBuf> = BTreeSet::new();
    let generated_lazy = state.cache.generated_lazy.as_deref();

    for &tag in eager_components {
        if let Some(EffectiveModule::Local(canonical)) = effective_component_module(
            tag,
            input.component_scripts,
            input.component_modules,
            state.canonical_modules,
        ) {
            if !lazy_paths.contains(&canonical) && generated_lazy != Some(canonical.as_path()) {
                roots.insert(canonical);
            }
        }
    }

    if !input.module_entry_srcs.is_empty() {
        let mut resolved_from_html = false;
        for src in input.module_entry_srcs {
            if let Some(resolved) = resolve_entry_script(state.canonical_app, src) {
                resolved_from_html = true;
                if !lazy_paths.contains(&resolved) && generated_lazy != Some(resolved.as_path()) {
                    roots.insert(resolved);
                }
            }
        }

        // Only fall back to conventional entry filenames when the HTML page
        // explicitly declares a `<script type="module" src>` whose bundled
        // output name did not directly match a source file in `app_dir`.
        // Pages with no HTML module scripts never trigger this fallback.
        if !resolved_from_html {
            let entry_stem = Path::new(input.entry)
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("index");
            if entry_stem.eq_ignore_ascii_case("index") {
                for stem in CONVENTIONAL_ENTRIES {
                    insert_stem_entries(
                        state.canonical_app,
                        stem,
                        lazy_paths,
                        generated_lazy,
                        &mut roots,
                    );
                }
            } else {
                insert_stem_entries(
                    state.canonical_app,
                    entry_stem,
                    lazy_paths,
                    generated_lazy,
                    &mut roots,
                );
            }
        }
    }

    roots.into_iter().collect()
}

fn insert_stem_entries(
    canonical_app: &Path,
    stem: &str,
    lazy_paths: &HashSet<PathBuf>,
    generated_lazy: Option<&Path>,
    roots: &mut BTreeSet<PathBuf>,
) {
    for ext in SCRIPT_EXTENSIONS {
        let candidate = canonical_app.join(format!("{stem}.{ext}"));
        if let Some(canonical) = canonical_file(&candidate) {
            if !lazy_paths.contains(&canonical) && generated_lazy != Some(canonical.as_path()) {
                roots.insert(canonical);
            }
        }
    }
}

fn resolve_entry_script(app_dir: &Path, src: &str) -> Option<PathBuf> {
    if src.contains("//") || src.contains(':') {
        return None;
    }
    let clean = src
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_start_matches('/')
        .trim_start_matches("./");
    if clean.is_empty() {
        return None;
    }
    if let Some(found) = resolve_relative_module(app_dir, &format!("./{clean}")) {
        return Some(found);
    }
    let file_name = clean.rsplit('/').next()?;
    if file_name != clean {
        return resolve_relative_module(app_dir, &format!("./{file_name}"));
    }
    None
}

struct ScanCache {
    generated_lazy: Option<PathBuf>,
    imports: HashMap<PathBuf, Vec<webui_projection::StaticImport>>,
    resolved: HashMap<(PathBuf, String), Option<PathBuf>>,
    files_read: usize,
    bytes_read: usize,
}

impl ScanCache {
    fn new(generated_lazy: Option<PathBuf>) -> Self {
        Self {
            generated_lazy,
            imports: HashMap::new(),
            resolved: HashMap::new(),
            files_read: 0,
            bytes_read: 0,
        }
    }

    fn imports_for(
        &mut self,
        file: &Path,
        scanner: &mut StaticImportScanner,
    ) -> &[webui_projection::StaticImport] {
        if file
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(webui_handler::lazy_packs::is_sidecar_module_name)
        {
            return &[];
        }
        if !self.imports.contains_key(file) {
            let parsed = self
                .read_bounded(file)
                .map(|source| scanner.scan(file, &source))
                .unwrap_or_default();
            self.imports.insert(file.to_path_buf(), parsed);
        }
        self.imports.get(file).map_or(&[], Vec::as_slice)
    }

    fn resolve_relative(&mut self, importer: &Path, specifier: &str) -> Option<PathBuf> {
        let parent = importer.parent()?;
        let key = (parent.to_path_buf(), specifier.to_owned());
        if let Some(cached) = self.resolved.get(&key) {
            return cached.clone();
        }
        let resolved = resolve_relative_module(parent, specifier);
        self.resolved.insert(key, resolved.clone());
        resolved
    }

    fn read_bounded(&mut self, path: &Path) -> Option<String> {
        let remaining = MAX_TOTAL_BYTES.saturating_sub(self.bytes_read);
        let limit = MAX_FILE_BYTES.min(remaining);
        if self.files_read >= MAX_FILES || limit == 0 {
            return None;
        }
        let file = File::open(path).ok()?;
        let len = file.metadata().ok()?.len();
        if len > limit as u64 {
            return None;
        }
        let mut source = String::with_capacity(usize::try_from(len).unwrap_or(0));
        file.take(limit as u64 + 1)
            .read_to_string(&mut source)
            .ok()?;
        if source.len() > limit {
            return None;
        }
        self.files_read += 1;
        self.bytes_read += source.len();
        Some(source)
    }
}

struct NestedScanState<'a> {
    canonical_app: &'a Path,
    canonical_modules: &'a Path,
    scanner: StaticImportScanner,
    cache: ScanCache,
    reported: HashSet<(&'a str, PathBuf)>,
}

struct DefeatHit {
    line: usize,
    column: usize,
    snippet: String,
}

struct WalkResult<'a> {
    roots: HashSet<PathBuf>,
    edges: Vec<(PathBuf, PathBuf)>,
    hits: BTreeMap<(&'a str, PathBuf), DefeatHit>,
}

fn walk_static_graph<'a>(
    roots: &[PathBuf],
    targets: &LazyTargets<'a>,
    scanner: &mut StaticImportScanner,
    cache: &mut ScanCache,
) -> WalkResult<'a> {
    let root_set: HashSet<PathBuf> = roots.iter().cloned().collect();
    let mut visited: HashSet<PathBuf> = root_set.clone();
    let mut pending: Vec<PathBuf> = roots.to_vec();
    let mut edges: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut hits: BTreeMap<(&'a str, PathBuf), DefeatHit> = BTreeMap::new();

    while let Some(current) = pending.pop() {
        let imports = cache.imports_for(&current, scanner).to_vec();
        for imp in imports {
            if let Some(tags) = targets.by_specifier.get(imp.specifier.as_str()) {
                record_hits(tags, &current, &imp, &mut hits);
                continue;
            }
            if !is_relative_specifier(&imp.specifier) {
                continue;
            }
            let Some(resolved) = cache.resolve_relative(&current, &imp.specifier) else {
                continue;
            };
            if let Some(tags) = targets.by_path.get(&resolved) {
                record_hits(tags, &current, &imp, &mut hits);
                continue;
            }
            if targets.all_lazy_paths.contains(&resolved)
                || cache.generated_lazy.as_deref() == Some(resolved.as_path())
                || is_inside_node_modules(&resolved)
                || !is_script_file(&resolved)
            {
                continue;
            }
            edges.push((current.clone(), resolved.clone()));
            if visited.insert(resolved.clone()) {
                pending.push(resolved);
            }
        }
    }

    WalkResult {
        roots: root_set,
        edges,
        hits,
    }
}

fn record_hits<'a>(
    tags: &[&'a str],
    importer: &Path,
    imp: &webui_projection::StaticImport,
    hits: &mut BTreeMap<(&'a str, PathBuf), DefeatHit>,
) {
    for &tag in tags {
        hits.entry((tag, importer.to_path_buf()))
            .or_insert_with(|| DefeatHit {
                line: imp.line,
                column: imp.column,
                snippet: imp.snippet.clone(),
            });
    }
}

fn emit_scan_warnings<'a>(
    scan: &WalkResult<'a>,
    lazy_regions: &BTreeMap<&'a str, Vec<&'a str>>,
    canonical_app: &Path,
    reported: &mut HashSet<(&'a str, PathBuf)>,
    warnings: &mut Vec<Diagnostic>,
) {
    if scan.hits.is_empty() {
        return;
    }
    let reverse = build_reverse_edges(&scan.edges);
    for ((tag, importer), hit) in &scan.hits {
        if !reported.insert((*tag, importer.clone())) {
            continue;
        }
        let Some(regions) = lazy_regions.get(tag) else {
            continue;
        };
        let importer_display = display_relative(canonical_app, importer);
        let eager_roots_owned: Vec<String> = if scan.roots.contains(importer) {
            Vec::new()
        } else {
            reaching_roots(importer, &scan.roots, &reverse)
                .into_iter()
                .take(MAX_REPORTED_ROOTS)
                .map(|root| display_relative(canonical_app, &root))
                .collect()
        };
        let eager_roots: Vec<&str> = eager_roots_owned.iter().map(String::as_str).collect();
        warnings.push(lazy_static_import_defeat(&LazyStaticImportDefeat {
            tag,
            regions,
            importer: &importer_display,
            eager_roots: &eager_roots,
            line: hit.line,
            column: hit.column,
            snippet: &hit.snippet,
        }));
    }
}

/// Detect when a lazy-only owner component statically imports a component that
/// is gated inside a nested `<if lazy>` region of that owner.
fn detect_nested_lazy_defeats<'a>(
    input: &SourceDefeatInput<'a>,
    eager_components: &HashSet<&str>,
    lazy_regions: &BTreeMap<&'a str, Vec<&'a str>>,
    state: &mut NestedScanState<'a>,
    warnings: &mut Vec<Diagnostic>,
) {
    let mut nested_by_owner: BTreeMap<&str, Vec<&LazyPackFile>> = BTreeMap::new();
    for pack in input.packs.iter().filter(|pack| !pack.is_shared_chunk()) {
        if !eager_components.contains(pack.owner.as_str()) {
            nested_by_owner
                .entry(pack.owner.as_str())
                .or_default()
                .push(pack);
        }
    }
    for (owner, owner_packs) in nested_by_owner {
        let Some(EffectiveModule::Local(canonical_owner)) = effective_component_module(
            owner,
            input.component_scripts,
            input.component_modules,
            state.canonical_modules,
        ) else {
            continue;
        };
        let owner_eager = component_non_lazy_closure(input.protocol, owner);
        let mut nested_regions: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for pack in owner_packs {
            for tag in &pack.components {
                if tag == owner || owner_eager.contains(tag.as_str()) {
                    continue;
                }
                if lazy_regions.contains_key(tag.as_str()) {
                    nested_regions
                        .entry(tag.as_str())
                        .or_default()
                        .push(pack.region.as_str());
                }
            }
        }
        if nested_regions.is_empty() {
            continue;
        }
        for regions in nested_regions.values_mut() {
            regions.sort_unstable();
            regions.dedup();
        }
        let targets = LazyTargets::build(
            &nested_regions,
            input.component_scripts,
            input.component_modules,
            state.canonical_modules,
        );
        if targets.is_empty() {
            continue;
        }
        let scan = walk_static_graph(
            &[canonical_owner],
            &targets,
            &mut state.scanner,
            &mut state.cache,
        );
        emit_scan_warnings(
            &scan,
            &nested_regions,
            state.canonical_app,
            &mut state.reported,
            warnings,
        );
    }
}

fn build_reverse_edges(edges: &[(PathBuf, PathBuf)]) -> HashMap<&Path, Vec<&Path>> {
    let mut reverse: HashMap<&Path, Vec<&Path>> = HashMap::new();
    for (from, to) in edges {
        reverse
            .entry(to.as_path())
            .or_default()
            .push(from.as_path());
    }
    reverse
}

fn reaching_roots(
    target: &Path,
    roots: &HashSet<PathBuf>,
    reverse: &HashMap<&Path, Vec<&Path>>,
) -> Vec<PathBuf> {
    let mut found: BTreeSet<PathBuf> = BTreeSet::new();
    let mut visited: HashSet<&Path> = HashSet::from([target]);
    let mut pending: Vec<&Path> = vec![target];
    while let Some(node) = pending.pop() {
        let Some(parents) = reverse.get(node) else {
            continue;
        };
        for &parent in parents {
            if roots.contains(parent) {
                found.insert(parent.to_path_buf());
            }
            if visited.insert(parent) {
                pending.push(parent);
            }
        }
    }
    found.into_iter().collect()
}

fn is_relative_specifier(specifier: &str) -> bool {
    (specifier.starts_with("./") || specifier.starts_with("../"))
        && !specifier.contains(['?', '#', '\0'])
}

/// Resolve a relative JS/TS specifier (explicitly extended, `.js`-mapped to
/// `.ts`/`.tsx`, extensionless, or directory index) to a canonical file path.
pub(crate) fn resolve_relative_module(base_dir: &Path, specifier: &str) -> Option<PathBuf> {
    let mut target = base_dir.to_path_buf();
    for part in Path::new(specifier).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if !target.pop() {
                    return None;
                }
            }
            Component::Normal(name) => target.push(name),
            _ => return None,
        }
    }

    if let Some(ext) = target.extension().and_then(|e| e.to_str()) {
        if let Some(found) = canonical_file(&target) {
            return Some(found);
        }
        let ts_fallbacks: &[&str] = match ext {
            "js" => &["ts", "tsx"],
            "jsx" => &["tsx"],
            "mjs" => &["mts"],
            "cjs" => &["cts"],
            _ => &[],
        };
        for fallback in ts_fallbacks {
            if let Some(found) = canonical_file(&target.with_extension(fallback)) {
                return Some(found);
            }
        }
        // Handle dotted filenames without a script extension, e.g. `./foo.view`.
        if !matches!(
            ext,
            "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts"
        ) {
            return try_extensionless_and_index(&target);
        }
        return None;
    }

    try_extensionless_and_index(&target)
}

fn try_extensionless_and_index(base: &Path) -> Option<PathBuf> {
    let base_os = base.as_os_str();
    for ext in SCRIPT_EXTENSIONS {
        let mut with_ext = base_os.to_os_string();
        with_ext.push(".");
        with_ext.push(ext);
        if let Some(found) = canonical_file(Path::new(&with_ext)) {
            return Some(found);
        }
    }
    for ext in SCRIPT_EXTENSIONS {
        if let Some(found) = canonical_file(&base.join(format!("index.{ext}"))) {
            return Some(found);
        }
    }
    None
}

fn canonical_file(path: &Path) -> Option<PathBuf> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    std::fs::canonicalize(path).ok()
}

fn is_inside_node_modules(path: &Path) -> bool {
    path.components()
        .any(|component| matches!(component, Component::Normal(name) if name == "node_modules"))
}

fn is_script_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            SCRIPT_EXTENSIONS
                .iter()
                .any(|allowed| ext.eq_ignore_ascii_case(allowed))
        })
}

fn display_relative(root: &Path, path: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(root) {
        return portable_path(rel);
    }
    portable_path(path)
}

/// Format a path with `/` separators and strip Windows `\\?\` verbatim prefixes.
pub(crate) fn portable_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        return format!("//{}", unc.replace('\\', "/"));
    } else if let Some(plain) = raw.strip_prefix(r"\\?\") {
        plain
    } else {
        raw.as_ref()
    };
    stripped.replace('\\', "/")
}
