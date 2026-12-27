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

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value};
use webui_projection::StaticImportScanner;

use package::{PackageScope, PackageTargetCollector, SubpathScope};

const MAX_SCAN_FILES: usize = 2_048;
const MAX_SCAN_DIRS: usize = 4_096;
const MAX_SCAN_FILE_BYTES: u64 = 2 * 1024 * 1024;

const DIR_DISCOVERABLE_NO_DIST: u8 = 1 << 0;
const DIR_DISCOVERABLE_WITH_DIST: u8 = 1 << 1;
const DIR_ALL_EXECUTABLE: u8 = 1 << 2;

#[cold]
#[inline(never)]
pub(super) fn fail_scan(reason: String) -> String {
    reason
}

/// Inputs for build-time local and package `.define(...)` ownership scanning.
pub(crate) struct ScanContext<'a> {
    pub(crate) app_dir: &'a Path,
    pub(crate) entry: &'a str,
    pub(crate) component_sources: &'a [String],
    pub(crate) modules_out: Option<&'a Path>,
    pub(crate) component_asset_roots: &'a [String],
    pub(crate) component_modules: &'a BTreeMap<String, String>,
    pub(crate) asset_base: Option<&'a str>,
}

pub(super) enum ScanFilter {
    /// Implicit source/catalog walk: skips dev-only files (`*.test.*`,
    /// `*.spec.*`, `*.stories.*`), dot-prefixed entries, and dev directories
    /// (`__tests__`, `__mocks__`, `__snapshots__`).
    Discoverable,
    /// Explicit package folder export: scans every executable script without
    /// dev-name or dot-name exclusions.
    AllExecutable,
    /// Explicit package wildcard export (e.g. `dist/*.js`, `dist/*/index.*`):
    /// scans only matching executable files without dev-name or dot-name
    /// exclusions.
    Wildcard(String),
}

pub(super) struct ScanRoot {
    pub(super) dir: PathBuf,
    pub(super) lexical_dir: PathBuf,
    pub(super) boundary: PathBuf,
    pub(super) origin_package: Option<usize>,
    pub(super) skip_dist: bool,
    pub(super) filter: ScanFilter,
}

pub(super) struct PendingScript {
    pub(super) path: PathBuf,
    pub(super) origin_package: Option<usize>,
}

impl PendingScript {
    pub(super) fn new(path: PathBuf, origin_package: Option<usize>) -> Self {
        Self {
            path,
            origin_package,
        }
    }
}

/// Scan runtime script files and executable inline HTML `<script>` blocks under
/// `app_dir` (and any local or resolved npm package `--components` sources,
/// plus followed local relative and `#subpath` imports) for literal
/// `Class.define('tag')` / `customElements.define('tag', ...)` registrations.
///
/// Non-runtime test, spec, story, and TypeScript declaration files
/// (`*.test.*`, `*.spec.*`, `*.stories.*`, `*.d.ts`/`*.d.mts`/`*.d.cts`, and
/// `__tests__`/`__mocks__`/`__snapshots__`) are skipped during implicit
/// directory walks, while explicit runtime imports, `<script src>`, and
/// declared package exports/entries still scan them.
///
/// Returns `Err(reason)` when scanning is incomplete so callers fail closed
/// with the exact offending path/specifier and cause.
pub(crate) fn scan_local_defined_tags(ctx: &ScanContext<'_>) -> Result<Vec<String>, String> {
    let canonical_app = fs::canonicalize(ctx.app_dir).map_err(|_| {
        fail_scan(format!(
            "cannot resolve app_dir '{}'",
            ctx.app_dir.display()
        ))
    })?;
    if !canonical_app.is_dir() {
        return Err(fail_scan(format!(
            "app_dir '{}' is not a directory",
            ctx.app_dir.display()
        )));
    }

    let mut scan_roots = vec![ScanRoot {
        dir: canonical_app.clone(),
        lexical_dir: canonical_app.clone(),
        boundary: canonical_app.clone(),
        origin_package: None,
        skip_dist: true,
        filter: ScanFilter::Discoverable,
    }];
    let mut boundary_roots = vec![canonical_app.clone()];
    let mut pending_scripts = Vec::new();
    let mut packages = Vec::new();

    for source in ctx.component_sources {
        if webui_discovery::is_local_source(source) {
            let candidate = Path::new(source);
            let raw = if candidate.is_absolute() {
                candidate.to_path_buf()
            } else {
                ctx.app_dir.join(candidate)
            };
            let canonical = fs::canonicalize(&raw).map_err(|_| {
                fail_scan(format!(
                    "cannot resolve local `--components` source `{source}`"
                ))
            })?;
            if !canonical.is_dir() {
                return Err(fail_scan(format!(
                    "local `--components` source `{source}` is not a directory"
                )));
            }
            boundary_roots.push(canonical.clone());
            scan_roots.push(ScanRoot {
                dir: canonical.clone(),
                lexical_dir: canonical.clone(),
                boundary: canonical,
                origin_package: None,
                skip_dist: true,
                filter: ScanFilter::Discoverable,
            });
        } else {
            let resolved_pkgs = webui_discovery::resolve_npm_package_roots(source, ctx.app_dir)
                .map_err(|err| {
                    fail_scan(format!(
                        "unresolved package `--components` source `{source}` ({err:#})"
                    ))
                })?;
            let mut collector = PackageTargetCollector {
                scan_roots: &mut scan_roots,
                pending_scripts: &mut pending_scripts,
                boundary_roots: &mut boundary_roots,
                packages: &mut packages,
            };
            for pkg in &resolved_pkgs {
                package::collect_package_targets(pkg, &mut collector)?;
            }
        }
    }

    // Run broader-policy roots (`AllExecutable` and `skip_dist: false`) before
    // narrower `skip_dist: true` walks so an enclosing app walk never suppresses
    // a workspace package's `dist/` scan.
    scan_roots.sort_by_key(scan_root_priority);

    let generated_modules_dir = ctx
        .modules_out
        .map(canonicalize_existing_ancestor)
        .unwrap_or_else(|| canonical_app.clone());
    let component_asset_roots: HashSet<String> =
        ctx.component_asset_roots.iter().cloned().collect();
    let asset_url_prefixes = collect_asset_url_prefixes(ctx.asset_base);

    let mut state = LocalTagScan {
        scanner: StaticImportScanner::new(),
        tags: Vec::new(),
        scanned_files: 0,
        visited_dir_count: 0,
        visited_dirs: HashMap::new(),
        visited_scripts: HashSet::new(),
        visited_html: HashSet::new(),
        pending_scripts,
        app_root: canonical_app,
        generated_modules_dir,
        component_asset_roots,
        asset_url_prefixes,
        boundary_roots,
        packages,
        package_imports_cache: HashMap::new(),
    };

    for root in &scan_roots {
        state.scan_dir(root)?;
    }
    // Always scan the configured entry HTML explicitly even if it sits under an
    // excluded directory such as `__tests__/index.html`.
    if !ctx.entry.is_empty() {
        let entry_path = join_relative_specifier(&state.app_root, ctx.entry);
        if entry_path.is_file() {
            state.scan_html_inline_scripts(&entry_path, None)?;
        }
    }
    // Follow existing local `component_modules` targets relative to
    // `generated_modules_dir` so dev-named or `__tests__` mappings are scanned,
    // without failing on unused/nonexistent mappings that only emit warnings.
    let modules_dir = state.generated_modules_dir.clone();
    for specifier in ctx.component_modules.values() {
        let clean = strip_specifier_query_and_hash(specifier);
        if specifier.starts_with("./") || specifier.starts_with("../") {
            let candidates = resolve_relative_script_candidates(&modules_dir, clean);
            for resolved in candidates {
                state
                    .pending_scripts
                    .push(PendingScript::new(resolved, None));
            }
        } else if let Some(root_rel) = clean.strip_prefix('/') {
            let candidates = resolve_relative_script_candidates(&state.app_root, root_rel);
            for resolved in candidates {
                state
                    .pending_scripts
                    .push(PendingScript::new(resolved, None));
            }
        }
    }
    while let Some(pending) = state.pending_scripts.pop() {
        state.scan_script_file(&pending)?;
    }

    state.tags.sort_unstable();
    state.tags.dedup();
    Ok(state.tags)
}

fn scan_root_priority(root: &ScanRoot) -> u8 {
    match &root.filter {
        ScanFilter::AllExecutable => 0,
        ScanFilter::Discoverable if !root.skip_dist => 1,
        ScanFilter::Discoverable => 2,
        ScanFilter::Wildcard(_) => 3,
    }
}

type ImportsCacheEntry = Result<Option<(PathBuf, Map<String, Value>)>, String>;

struct LocalTagScan {
    scanner: StaticImportScanner,
    tags: Vec<String>,
    scanned_files: usize,
    visited_dir_count: usize,
    visited_dirs: HashMap<PathBuf, u8>,
    visited_scripts: HashSet<PathBuf>,
    visited_html: HashSet<PathBuf>,
    pending_scripts: Vec<PendingScript>,
    app_root: PathBuf,
    generated_modules_dir: PathBuf,
    component_asset_roots: HashSet<String>,
    asset_url_prefixes: Vec<String>,
    boundary_roots: Vec<PathBuf>,
    packages: Vec<PackageScope>,
    package_imports_cache: HashMap<(PathBuf, Option<PathBuf>), ImportsCacheEntry>,
}

struct DirWalkFrame {
    canonical_dir: PathBuf,
    lexical_dir: PathBuf,
    /// Active canonical ancestor chain used for order-independent cycle
    /// detection during wildcard walks (where canonical deduplication would
    /// hide matching symlinked aliases).
    ancestors: Vec<PathBuf>,
}

struct DirWalkState<'a> {
    root: &'a ScanRoot,
    visited: HashSet<PathBuf>,
    stack: Vec<DirWalkFrame>,
}

impl LocalTagScan {
    fn enter_dir(
        &mut self,
        canonical_dir: PathBuf,
        lexical_dir: PathBuf,
        ancestors: &[PathBuf],
        walk: &mut DirWalkState<'_>,
    ) -> Result<(), String> {
        // Skip resolved npm/workspace package roots during implicit local app
        // walks so package containment and export scoping are always enforced
        // by the package's own scan roots.
        if walk.root.origin_package.is_none()
            && self.packages.iter().any(|pkg| pkg.root == canonical_dir)
        {
            return Ok(());
        }
        let is_wildcard = matches!(walk.root.filter, ScanFilter::Wildcard(_));
        if is_wildcard {
            if ancestors.iter().any(|a| a == &canonical_dir) {
                return Ok(());
            }
            if !walk.visited.insert(lexical_dir.clone()) {
                return Ok(());
            }
        } else {
            if !walk.visited.insert(canonical_dir.clone()) {
                return Ok(());
            }
            let (needed_bit, covered_bits) = dir_policy_bits(walk.root);
            let mask = self.visited_dirs.entry(canonical_dir.clone()).or_insert(0);
            if (*mask & needed_bit) != 0 {
                return Ok(());
            }
            *mask |= covered_bits;
        }
        self.visited_dir_count += 1;
        if self.visited_dir_count > MAX_SCAN_DIRS {
            return Err(fail_scan(format!(
                "directory scan limit ({MAX_SCAN_DIRS}) exceeded"
            )));
        }
        let next_ancestors = if is_wildcard {
            let mut next = Vec::with_capacity(ancestors.len() + 1);
            next.extend_from_slice(ancestors);
            next.push(canonical_dir.clone());
            next
        } else {
            Vec::new()
        };
        walk.stack.push(DirWalkFrame {
            canonical_dir,
            lexical_dir,
            ancestors: next_ancestors,
        });
        Ok(())
    }

    fn scan_dir(&mut self, root: &ScanRoot) -> Result<(), String> {
        let mut walk = DirWalkState {
            root,
            visited: HashSet::new(),
            stack: Vec::new(),
        };
        self.enter_dir(root.dir.clone(), root.lexical_dir.clone(), &[], &mut walk)?;

        while let Some(frame) = walk.stack.pop() {
            let entries = fs::read_dir(&frame.canonical_dir).map_err(|_| {
                fail_scan(format!(
                    "cannot read directory '{}'",
                    frame.canonical_dir.display()
                ))
            })?;
            for entry in entries {
                let entry = entry.map_err(|_| {
                    fail_scan(format!(
                        "cannot read directory entry under '{}'",
                        frame.canonical_dir.display()
                    ))
                })?;
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if is_ignored_dir_name(&name_str, root) {
                    continue;
                }
                let file_type = entry.file_type().map_err(|_| {
                    fail_scan(format!("cannot inspect entry '{}'", entry.path().display()))
                })?;
                let path = entry.path();
                let alias = frame.lexical_dir.join(&name);
                if file_type.is_symlink() {
                    self.handle_dir_symlink(&path, &alias, &frame.ancestors, &mut walk)?;
                    continue;
                }
                if file_type.is_dir() {
                    self.enter_dir(path, alias, &frame.ancestors, &mut walk)?;
                    continue;
                }
                if !file_type.is_file() {
                    continue;
                }
                self.scan_dir_file(&alias, &path, root)?;
            }
        }
        Ok(())
    }

    fn scan_dir_file(
        &mut self,
        alias_path: &Path,
        target_path: &Path,
        root: &ScanRoot,
    ) -> Result<(), String> {
        match &root.filter {
            ScanFilter::Discoverable => {
                // Apply dev-file/declaration exclusions to the entry's own name
                // before inspecting a symlink's target so e.g. `badge.test.ts ->
                // __tests__/mock.ts` stays excluded during implicit walks.
                if is_dev_only_script(alias_path) || is_declaration_script(alias_path) {
                    return Ok(());
                }
                if is_discoverable_script_path(alias_path)
                    || is_discoverable_script_path(target_path)
                {
                    self.scan_script_file(&PendingScript::new(
                        alias_path.to_path_buf(),
                        root.origin_package,
                    ))?;
                } else if is_html_path(alias_path) || is_html_path(target_path) {
                    self.scan_html_inline_scripts(alias_path, root.origin_package)?;
                }
            }
            ScanFilter::AllExecutable => {
                if is_executable_script_path(alias_path) || is_executable_script_path(target_path) {
                    self.scan_script_file(&PendingScript::new(
                        alias_path.to_path_buf(),
                        root.origin_package,
                    ))?;
                }
            }
            ScanFilter::Wildcard(pattern) => {
                if path_matches_wildcard(alias_path, &root.boundary, pattern)
                    && (is_executable_script_path(alias_path)
                        || is_executable_script_path(target_path))
                {
                    self.scan_script_file(&PendingScript::new(
                        alias_path.to_path_buf(),
                        root.origin_package,
                    ))?;
                }
            }
        }
        Ok(())
    }

    fn handle_dir_symlink(
        &mut self,
        path: &Path,
        alias: &Path,
        ancestors: &[PathBuf],
        walk: &mut DirWalkState<'_>,
    ) -> Result<(), String> {
        let root = walk.root;
        match fs::canonicalize(path) {
            Ok(target) if target.starts_with(&root.boundary) => {
                if target.is_dir() {
                    self.enter_dir(target, alias.to_path_buf(), ancestors, walk)?;
                } else if target.is_file() {
                    self.scan_dir_file(alias, &target, root)?;
                }
                Ok(())
            }
            Ok(outside) => {
                if root.origin_package.is_none()
                    && self.packages.iter().any(|pkg| pkg.root == outside)
                {
                    return Ok(());
                }
                if outside.is_dir()
                    || (outside.is_file() && symlink_file_is_relevant(alias, &outside, root))
                {
                    return Err(fail_scan(format!(
                        "symlink '{}' escapes scan root '{}'",
                        alias.display(),
                        root.boundary.display()
                    )));
                }
                Ok(())
            }
            // Broken symlink or symlink loop (`ELOOP`): fail closed if it has
            // no extension (possible directory) or a relevant runtime extension.
            Err(_) => {
                if alias.extension().is_none() || symlink_file_is_relevant(alias, alias, root) {
                    return Err(fail_scan(format!(
                        "broken or cyclic code symlink '{}'",
                        alias.display()
                    )));
                }
                Ok(())
            }
        }
    }

    fn scan_script_file(&mut self, pending: &PendingScript) -> Result<(), String> {
        let normalized = normalize_lexical(&pending.path);
        let sym_meta = fs::symlink_metadata(&normalized)
            .map_err(|_| fail_scan(format!("cannot inspect script '{}'", normalized.display())))?;
        let canonical = fs::canonicalize(&normalized).map_err(|_| {
            fail_scan(format!(
                "broken symlink at script '{}'",
                normalized.display()
            ))
        })?;
        let target_meta = fs::metadata(&canonical)
            .map_err(|_| fail_scan(format!("cannot stat script '{}'", canonical.display())))?;
        if !target_meta.is_file() {
            return Err(fail_scan(format!(
                "script path '{}' is not a regular file",
                canonical.display()
            )));
        }
        if let Some(pkg_idx) = pending.origin_package {
            if !canonical.starts_with(&self.packages[pkg_idx].root) {
                return Err(fail_scan(format!(
                    "package script '{}' escapes package '{}'",
                    normalized.display(),
                    self.packages[pkg_idx].root.display()
                )));
            }
        } else {
            let traversed_symlink =
                sym_meta.file_type().is_symlink() || !paths_equal_platform(&canonical, &normalized);
            if traversed_symlink && !self.is_inside_roots(&canonical) {
                return Err(fail_scan(format!(
                    "symlinked script '{}' escapes local scan roots",
                    normalized.display()
                )));
            }
        }
        if !self.visited_scripts.insert(canonical.clone()) {
            return Ok(());
        }
        self.bump_and_check_size(&canonical, target_meta.len())?;
        let text = fs::read_to_string(&canonical)
            .map_err(|_| fail_scan(format!("cannot read script '{}'", canonical.display())))?;
        // Use the alias extension (e.g. `.cjs`) when an exported symlink points
        // to an in-package backing file with a non-JS extension (e.g. `.txt`).
        let syntax_path = if is_executable_script_path(&canonical) {
            canonical.as_path()
        } else {
            pending.path.as_path()
        };
        let specifiers = self
            .scanner
            .scan_ownership(syntax_path, &text, &mut self.tags)
            .ok_or_else(|| {
                fail_scan(format!(
                    "parse error or dynamic/computed `.define(...)`, `require(...)`, or `import(...)` in '{}'",
                    canonical.display()
                ))
            })?;
        let parent = canonical
            .parent()
            .ok_or_else(|| fail_scan(format!("missing parent for '{}'", canonical.display())))?
            .to_path_buf();
        self.queue_runtime_specifiers(&parent, &specifiers, pending.origin_package)?;
        Ok(())
    }

    fn queue_runtime_specifiers(
        &mut self,
        parent: &Path,
        specifiers: &[String],
        origin_package: Option<usize>,
    ) -> Result<(), String> {
        for specifier in specifiers {
            if specifier.starts_with("./") || specifier.starts_with("../") {
                self.queue_relative_specifier(parent, specifier, origin_package)?;
            } else if specifier.starts_with('/') {
                self.queue_html_script_src(parent, specifier, origin_package)?;
            } else if specifier.starts_with('#') {
                self.queue_subpath_import(parent, specifier, origin_package)?;
            }
        }
        Ok(())
    }

    fn queue_subpath_import(
        &mut self,
        parent: &Path,
        specifier: &str,
        origin_package: Option<usize>,
    ) -> Result<(), String> {
        let stop_at = origin_package.map(|idx| self.packages[idx].root.clone());
        let cache_key = (parent.to_path_buf(), stop_at.clone());
        let nearest = self
            .package_imports_cache
            .entry(cache_key)
            .or_insert_with(|| load_nearest_package_imports(parent, stop_at.as_deref()));
        let nearest_opt = match nearest {
            Ok(opt) => opt,
            Err(err) => return Err(err.clone()),
        };
        let Some((imports_pkg_root, imports_map)) = nearest_opt.as_ref() else {
            return Err(fail_scan(format!(
                "unresolved `#subpath` import `{specifier}` from '{}' (no enclosing package.json `imports` map)",
                parent.display()
            )));
        };
        let containment_root = stop_at.as_deref().unwrap_or(imports_pkg_root.as_path());
        package::resolve_subpath_import(
            SubpathScope {
                imports_pkg_root,
                containment_root,
                origin_package,
            },
            imports_map,
            specifier,
            &mut self.pending_scripts,
        )
    }

    fn is_generated_module_target(&self, probe: &Path) -> bool {
        let Some(parent) = probe.parent() else {
            return false;
        };
        let Some(name) = probe.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        if paths_equal_platform(parent, &self.generated_modules_dir) {
            if name == "lazy.webui.js" || webui_handler::lazy_packs::is_sidecar_module_name(name) {
                return true;
            }
            return name
                .strip_suffix(".webui.js")
                .is_some_and(|tag| self.component_asset_roots.contains(tag));
        }
        // Exempt compiler-emitted AOT client ES modules (`<modules_out>/aot/**/*.client.mjs`),
        // which are generated after ownership discovery during `webui::build()`.
        if name.ends_with(".client.mjs") {
            let aot_dir = self.generated_modules_dir.join("aot");
            if paths_equal_platform(parent, &aot_dir)
                || parent
                    .parent()
                    .is_some_and(|gp| paths_equal_platform(gp, &aot_dir))
            {
                return true;
            }
        }
        false
    }

    fn queue_relative_specifier(
        &mut self,
        parent: &Path,
        specifier: &str,
        origin_package: Option<usize>,
    ) -> Result<(), String> {
        let clean = strip_specifier_query_and_hash(specifier);
        if clean.is_empty() {
            return Ok(());
        }
        let probe = join_relative_specifier(parent, clean);
        if origin_package.is_none() && self.is_generated_module_target(&probe) {
            return Ok(());
        }
        let candidates = resolve_relative_script_candidates(parent, clean);
        if candidates.is_empty() {
            // Reject broken or cyclic symlinks at explicitly imported code paths
            // (including inside excluded directories such as `__tests__`).
            if fs::symlink_metadata(&probe)
                .ok()
                .is_some_and(|meta| meta.file_type().is_symlink())
                && (probe.extension().is_none()
                    || is_executable_script_path(&probe)
                    || is_html_path(&probe))
            {
                return Err(fail_scan(format!(
                    "broken or cyclic symlink at import `{specifier}` from '{}'",
                    parent.display()
                )));
            }
            // Exclude existing non-code asset imports (e.g. `../package.json`,
            // `../theme.css`, `../types.d.ts`) and declaration-only TS modules.
            if (probe.is_file() && !is_executable_script_path(&probe) && !is_html_path(&probe))
                || resolves_to_declaration_only(&probe)
            {
                return Ok(());
            }
            if let Some(pkg_idx) = origin_package {
                if !probe.starts_with(&self.packages[pkg_idx].root) {
                    return Err(fail_scan(format!(
                        "package import `{specifier}` from '{}' escapes package '{}'",
                        parent.display(),
                        self.packages[pkg_idx].root.display()
                    )));
                }
                return Err(fail_scan(format!(
                    "unresolved package runtime import `{specifier}` from '{}'",
                    parent.display()
                )));
            } else if clean.starts_with("../") && !self.is_inside_roots(&probe) {
                return Err(fail_scan(format!(
                    "unresolved relative import `{specifier}` from '{}' outside scan roots",
                    parent.display()
                )));
            }
            return Ok(());
        }
        for resolved in candidates {
            if let Some(pkg_idx) = origin_package {
                let canonical = fs::canonicalize(&resolved).map_err(|_| {
                    fail_scan(format!(
                        "broken symlink at package import `{specifier}` from '{}'",
                        parent.display()
                    ))
                })?;
                if !canonical.starts_with(&self.packages[pkg_idx].root) {
                    return Err(fail_scan(format!(
                        "package import `{specifier}` from '{}' escapes package '{}'",
                        parent.display(),
                        self.packages[pkg_idx].root.display()
                    )));
                }
            }
            self.pending_scripts
                .push(PendingScript::new(resolved, origin_package));
        }
        Ok(())
    }

    fn queue_html_script_src(
        &mut self,
        html_parent: &Path,
        src: &str,
        origin_package: Option<usize>,
    ) -> Result<(), String> {
        if src.is_empty() || src.contains("{{") || src.starts_with("//") || has_uri_scheme(src) {
            return Ok(());
        }
        if let Some(root_rel) = src.strip_prefix('/') {
            let clean = strip_specifier_query_and_hash(root_rel);
            if clean.is_empty() {
                return Ok(());
            }
            let base_root = match origin_package {
                Some(pkg_idx) => self.packages[pkg_idx].root.clone(),
                None => self.app_root.clone(),
            };
            let mut candidates = resolve_relative_script_candidates(&base_root, clean);
            if candidates.is_empty() && origin_package.is_none() {
                // Map configured `asset_base` (and default `/assets/` starter
                // prefix) URLs such as `/assets/index.js` back to `app_root`.
                for prefix in &self.asset_url_prefixes {
                    if let Some(stripped) = clean.strip_prefix(prefix.as_str()) {
                        if !stripped.is_empty() {
                            candidates = resolve_relative_script_candidates(&base_root, stripped);
                            if !candidates.is_empty() {
                                break;
                            }
                        }
                    }
                }
            }
            if candidates.is_empty() {
                return Err(fail_scan(format!(
                    "unmapped root-relative HTML `<script src=\"{src}\">` in '{}'",
                    html_parent.display()
                )));
            }
            for resolved in candidates {
                let canonical = fs::canonicalize(&resolved).map_err(|_| {
                    fail_scan(format!(
                        "broken symlink at HTML `<script src=\"{src}\">` in '{}'",
                        html_parent.display()
                    ))
                })?;
                if !canonical.starts_with(&base_root) {
                    return Err(fail_scan(format!(
                        "HTML `<script src=\"{src}\">` escapes '{}'",
                        base_root.display()
                    )));
                }
                self.pending_scripts
                    .push(PendingScript::new(resolved, origin_package));
            }
            return Ok(());
        }
        self.queue_relative_specifier(html_parent, src, origin_package)
    }

    fn scan_html_inline_scripts(
        &mut self,
        path: &Path,
        origin_package: Option<usize>,
    ) -> Result<(), String> {
        let normalized = normalize_lexical(path);
        let canonical = fs::canonicalize(&normalized).map_err(|_| {
            fail_scan(format!(
                "broken symlink at HTML file '{}'",
                normalized.display()
            ))
        })?;
        let meta = fs::metadata(&canonical)
            .map_err(|_| fail_scan(format!("cannot stat HTML file '{}'", canonical.display())))?;
        if !meta.is_file() {
            return Err(fail_scan(format!(
                "HTML path '{}' is not a regular file",
                canonical.display()
            )));
        }
        if let Some(pkg_idx) = origin_package {
            if !canonical.starts_with(&self.packages[pkg_idx].root) {
                return Err(fail_scan(format!(
                    "package HTML '{}' escapes package '{}'",
                    normalized.display(),
                    self.packages[pkg_idx].root.display()
                )));
            }
        }
        if !self.visited_html.insert(canonical.clone()) {
            return Ok(());
        }
        self.bump_and_check_size(&canonical, meta.len())?;
        let text = fs::read_to_string(&canonical)
            .map_err(|_| fail_scan(format!("cannot read HTML file '{}'", canonical.display())))?;
        if !contains_ascii_icase(&text, b"<script") {
            return Ok(());
        }
        let html_parent = canonical
            .parent()
            .ok_or_else(|| fail_scan(format!("missing parent for '{}'", canonical.display())))?
            .to_path_buf();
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
                self.queue_html_script_src(&html_parent, src, origin_package)?;
                continue;
            }
            if !body.trim().is_empty() {
                let inline_path = Path::new("inline-script.js");
                let specifiers = self
                    .scanner
                    .scan_ownership(inline_path, body, &mut self.tags)
                    .ok_or_else(|| {
                        fail_scan(format!(
                            "parse error or dynamic/computed `.define(...)`, `require(...)`, or `import(...)` in inline `<script>` of '{}'",
                            canonical.display()
                        ))
                    })?;
                self.queue_runtime_specifiers(&html_parent, &specifiers, origin_package)?;
            }
        }
        Ok(())
    }

    fn bump_and_check_size(&mut self, path: &Path, file_len: u64) -> Result<(), String> {
        self.scanned_files += 1;
        if self.scanned_files > MAX_SCAN_FILES {
            return Err(fail_scan(format!(
                "file scan limit ({MAX_SCAN_FILES}) exceeded"
            )));
        }
        if file_len > MAX_SCAN_FILE_BYTES {
            return Err(fail_scan(format!(
                "file '{}' exceeds {MAX_SCAN_FILE_BYTES}-byte scan size limit",
                path.display()
            )));
        }
        Ok(())
    }

    fn is_inside_roots(&self, path: &Path) -> bool {
        self.boundary_roots
            .iter()
            .any(|root| path.starts_with(root))
    }
}

fn dir_policy_bits(root: &ScanRoot) -> (u8, u8) {
    match &root.filter {
        // `AllExecutable` scans only script files, never `.html` inline scripts,
        // so it must not suppress a subsequent `Discoverable` walk.
        ScanFilter::AllExecutable => (DIR_ALL_EXECUTABLE, DIR_ALL_EXECUTABLE),
        ScanFilter::Discoverable if !root.skip_dist => (
            DIR_DISCOVERABLE_WITH_DIST,
            DIR_DISCOVERABLE_NO_DIST | DIR_DISCOVERABLE_WITH_DIST,
        ),
        ScanFilter::Discoverable => (DIR_DISCOVERABLE_NO_DIST, DIR_DISCOVERABLE_NO_DIST),
        ScanFilter::Wildcard(_) => (0, 0),
    }
}

fn is_ignored_dir_name(name: &str, root: &ScanRoot) -> bool {
    if name == "node_modules" {
        return true;
    }
    match &root.filter {
        ScanFilter::Discoverable => {
            name.starts_with('.')
                || name == "__tests__"
                || name == "__mocks__"
                || name == "__snapshots__"
                || (root.skip_dist && name == "dist")
        }
        ScanFilter::AllExecutable | ScanFilter::Wildcard(_) => false,
    }
}

fn canonicalize_existing_ancestor(path: &Path) -> PathBuf {
    let anchored = if path.is_absolute() {
        normalize_lexical(path)
    } else if let Ok(cwd) = std::env::current_dir() {
        normalize_lexical(&cwd.join(path))
    } else {
        normalize_lexical(path)
    };
    if let Ok(canonical) = fs::canonicalize(&anchored) {
        return canonical;
    }
    let mut tail = Vec::new();
    let mut cur = anchored.as_path();
    while let Some(name) = cur.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            break;
        };
        if let Ok(canonical_parent) = fs::canonicalize(parent) {
            let mut out = canonical_parent;
            for seg in tail.into_iter().rev() {
                out.push(seg);
            }
            return out;
        }
        cur = parent;
    }
    anchored
}

fn collect_asset_url_prefixes(asset_base: Option<&str>) -> Vec<String> {
    let mut prefixes = Vec::new();
    if let Some(base) = asset_base {
        let trimmed = base.trim();
        if let Some(path_part) = trimmed.strip_prefix('/') {
            if !path_part.starts_with('/') {
                let norm = path_part.trim_matches('/');
                if !norm.is_empty() {
                    let mut p = String::with_capacity(norm.len() + 1);
                    p.push_str(norm);
                    p.push('/');
                    prefixes.push(p);
                }
            }
        }
    }
    if !prefixes.iter().any(|p| p == "assets/") {
        prefixes.push("assets/".to_string());
    }
    prefixes
}

fn symlink_file_is_relevant(alias_path: &Path, target_path: &Path, root: &ScanRoot) -> bool {
    match &root.filter {
        ScanFilter::Discoverable => {
            if is_dev_only_script(alias_path) || is_declaration_script(alias_path) {
                return false;
            }
            is_discoverable_script_path(alias_path)
                || is_discoverable_script_path(target_path)
                || is_html_path(alias_path)
                || is_html_path(target_path)
        }
        ScanFilter::AllExecutable => {
            is_executable_script_path(alias_path) || is_executable_script_path(target_path)
        }
        ScanFilter::Wildcard(pattern) => {
            path_matches_wildcard(alias_path, &root.boundary, pattern)
                && (is_executable_script_path(alias_path) || is_executable_script_path(target_path))
        }
    }
}

fn path_matches_wildcard(path: &Path, boundary: &Path, pattern: &str) -> bool {
    let Ok(rel) = path.strip_prefix(boundary) else {
        return false;
    };
    let mut normalized = String::new();
    for comp in rel.components() {
        if let Component::Normal(seg) = comp {
            if !normalized.is_empty() {
                normalized.push('/');
            }
            normalized.push_str(&seg.to_string_lossy());
        }
    }
    package::wildcard_matches(pattern, &normalized)
}

fn paths_equal_platform(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

fn has_uri_scheme(src: &str) -> bool {
    let bytes = src.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    for &b in &bytes[1..] {
        if b == b':' {
            return true;
        }
        if !(b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')) {
            return false;
        }
    }
    false
}

fn load_nearest_package_imports(start: &Path, stop_at: Option<&Path>) -> ImportsCacheEntry {
    for dir in start.ancestors() {
        if let Some(boundary) = stop_at {
            if !dir.starts_with(boundary) {
                break;
            }
        }
        let pkg_json = dir.join("package.json");
        let meta = match fs::metadata(&pkg_json) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if stop_at.is_some_and(|b| dir == b) {
                    break;
                }
                continue;
            }
            Err(_) => {
                return Err(fail_scan(format!(
                    "cannot inspect package manifest '{}'",
                    pkg_json.display()
                )));
            }
        };
        if !meta.is_file() {
            return Err(fail_scan(format!(
                "package manifest '{}' is not a regular file",
                pkg_json.display()
            )));
        }
        if meta.len() > MAX_SCAN_FILE_BYTES {
            return Err(fail_scan(format!(
                "package manifest '{}' exceeds {MAX_SCAN_FILE_BYTES}-byte scan size limit",
                pkg_json.display()
            )));
        }
        let text = fs::read_to_string(&pkg_json).map_err(|_| {
            fail_scan(format!(
                "cannot read package manifest '{}'",
                pkg_json.display()
            ))
        })?;
        let parsed: Value = serde_json::from_str(&text).map_err(|_| {
            fail_scan(format!(
                "invalid JSON in package manifest '{}'",
                pkg_json.display()
            ))
        })?;
        // Stop at the nearest enclosing `package.json` per Node's
        // `LOOKUP_PACKAGE_SCOPE`, even when it has no `imports` field.
        let Some(imports_val) = parsed.get("imports").filter(|v| !v.is_null()) else {
            return Ok(None);
        };
        let imports = imports_val.as_object().ok_or_else(|| {
            fail_scan(format!(
                "invalid `imports` field in package manifest '{}'",
                pkg_json.display()
            ))
        })?;
        let canonical_dir = fs::canonicalize(dir).map_err(|_| {
            fail_scan(format!(
                "cannot resolve package directory '{}'",
                dir.display()
            ))
        })?;
        return Ok(Some((canonical_dir, imports.clone())));
    }
    Ok(None)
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

pub(super) fn is_html_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm"))
}

pub(super) fn strip_specifier_query_and_hash(specifier: &str) -> &str {
    let start = usize::from(specifier.starts_with('#'));
    match specifier[start..].find(['?', '#']) {
        Some(idx) => &specifier[..start + idx],
        None => specifier,
    }
}

fn append_extension(base: &Path, ext: &str) -> PathBuf {
    let mut os = base.as_os_str().to_os_string();
    os.push(".");
    os.push(ext);
    PathBuf::from(os)
}

pub(super) fn resolves_to_declaration_only(probe: &Path) -> bool {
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

pub(super) fn normalize_lexical(path: &Path) -> PathBuf {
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

/// Join a POSIX-style relative specifier (such as `./dist/index.js` or
/// `../shared.ts`) onto `base` component-by-component so Windows `\\?\`
/// verbatim canonical paths never retain literal `.` or `/` separators.
pub(super) fn join_relative_specifier(base: &Path, rel: &str) -> PathBuf {
    let mut out = normalize_lexical(base);
    for seg in rel.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !matches!(
                    out.components().next_back(),
                    Some(Component::RootDir | Component::Prefix(_))
                ) {
                    out.push("..");
                }
            }
            other => out.push(other),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// Resolve all plausible existing executable runtime script candidates for a
/// relative specifier (prioritizing an existing extensionless file before
/// suffixed files, and collecting every matching extension/index candidate so
/// ambiguous `.ts` vs `.js` pairs never hide a CommonJS or ESM registration).
pub(super) fn resolve_relative_script_candidates(parent: &Path, specifier: &str) -> Vec<PathBuf> {
    let base = join_relative_specifier(parent, specifier);
    let mut out = Vec::new();
    if base.is_file() && (is_executable_script_path(&base) || base.extension().is_none()) {
        out.push(base.clone());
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
                out.push(candidate);
            }
        }
    }
    for ext in ["ts", "tsx", "js", "jsx", "mjs", "mts", "cjs", "cts"] {
        let candidate = append_extension(&base, ext);
        if candidate.is_file() && is_executable_script_path(&candidate) {
            out.push(candidate);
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
            out.push(candidate);
        }
    }
    out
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

    fn scan_tags(app_dir: &Path, component_sources: &[String]) -> Result<Vec<String>, String> {
        let empty_modules = BTreeMap::new();
        scan_local_defined_tags(&ScanContext {
            app_dir,
            entry: "",
            component_sources,
            modules_out: None,
            component_asset_roots: &[],
            component_modules: &empty_modules,
            asset_base: None,
        })
    }

    #[test]
    fn non_path_component_source_fails_closed() {
        let dir = TempDir::new().unwrap();
        // Even if a matching directory `@scope/ui-kit` exists under `app_dir`,
        // `is_local_source` classifies it as an npm package and fails closed.
        fs::create_dir_all(dir.path().join("@scope/ui-kit")).unwrap();
        assert!(scan_tags(dir.path(), &[]).is_ok());
        assert!(scan_tags(dir.path(), &["@scope/ui-kit".to_string()]).is_err());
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
        let tags = scan_tags(&app_dir, &[]).unwrap();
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

        let tags = scan_tags(&app_dir, &[]).unwrap();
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

        let scope_tags = scan_tags(&app_dir, &["@scope/*".to_string()]).unwrap();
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

        let open_tags = scan_tags(&app_dir, &["open-kit".to_string()]).unwrap();
        assert_eq!(open_tags, ["open-chip"]);

        // 4. Escaping export path must fail closed.
        let bad_pkg = root.path().join("node_modules/bad-kit");
        fs::create_dir_all(&bad_pkg).unwrap();
        fs::write(
            bad_pkg.join("package.json"),
            r#"{"name":"bad-kit","exports":{"." : "../outside.js"}}"#,
        )
        .unwrap();
        assert!(scan_tags(&app_dir, &["bad-kit".to_string()]).is_err());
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

        let tags = scan_tags(&app_dir, &["@scope/pnpm-kit".to_string()]).unwrap();
        assert_eq!(tags, ["pnpm-tag"]);

        // Escaping script symlink inside app_dir must fail closed.
        let outside = root.path().join("outside.js");
        fs::write(&outside, "OutsideEl.define('outside-el');\n").unwrap();
        if link_file(&outside, &app_dir.join("escape.js")).is_ok() {
            assert!(scan_tags(&app_dir, &[]).is_err());
        }
    }

    #[test]
    fn html_explicit_local_scripts_require_dynamic_import_and_subpath_imports() {
        let root = TempDir::new().unwrap();
        let app_dir = root.path().join("app");
        fs::create_dir_all(app_dir.join("__tests__")).unwrap();
        fs::create_dir_all(app_dir.join("private")).unwrap();

        fs::write(
            root.path().join("package.json"),
            r##"{"name":"app","imports":{"#priv/*":"./app/private/*"}}"##,
        )
        .unwrap();
        fs::write(
            app_dir.join("index.html"),
            concat!(
                r#"<script src="register.test.js"></script>"#,
                r#"<script src="__tests__/suite.js"></script>"#,
                r#"<script src="/root-reg.test.js?v=1"></script>"#,
                r#"<script src="https://cdn.example.com/external.js"></script>"#,
            ),
        )
        .unwrap();
        fs::write(
            app_dir.join("register.test.js"),
            "RegTest.define('html-rel-test');\n",
        )
        .unwrap();
        fs::write(
            app_dir.join("__tests__/suite.js"),
            "SuiteEl.define('html-tests-dir');\n",
        )
        .unwrap();
        fs::write(
            app_dir.join("root-reg.test.js"),
            "RootEl.define('html-root-test');\n",
        )
        .unwrap();
        fs::write(
            app_dir.join("entry.cjs"),
            concat!(
                "require('./cjs-child.cjs');\n",
                "const load = () => import('./dyn-child.test.js');\n",
                "require('#priv/alias-reg.js');\n",
                "void load;\n",
            ),
        )
        .unwrap();
        fs::write(
            app_dir.join("cjs-child.cjs"),
            "CjsChild.define('cjs-child-tag');\n",
        )
        .unwrap();
        fs::write(
            app_dir.join("dyn-child.test.js"),
            "DynChild.define('dyn-test-tag');\n",
        )
        .unwrap();
        fs::write(
            app_dir.join("private/alias-reg.js"),
            "AliasEl.define('subpath-alias-tag');\n",
        )
        .unwrap();

        let tags = scan_tags(&app_dir, &[]).unwrap();
        assert_eq!(
            tags,
            [
                "cjs-child-tag",
                "dyn-test-tag",
                "html-rel-test",
                "html-root-test",
                "html-tests-dir",
                "subpath-alias-tag",
            ]
        );

        // Unmapped root-relative HTML script URL fails closed with actionable cause.
        fs::write(
            app_dir.join("unmapped.html"),
            r#"<script src="/unmapped/bundle.js"></script>"#,
        )
        .unwrap();
        let err = scan_tags(&app_dir, &[]).unwrap_err();
        assert!(err.contains("/unmapped/bundle.js"), "{err}");
    }

    #[test]
    fn package_export_edge_cases_null_missing_query_wildcard_extensionless_and_workspace_dist() {
        let root = TempDir::new().unwrap();
        let app_dir = root.path().join("workspace");
        fs::create_dir_all(&app_dir).unwrap();

        // 1. Package with query/hash export, wildcard matching `.test.js` while skipping
        //    unexported `cli.ts`, multi-`*` wildcard `./dist/*/index.*`, extensionless entry,
        //    and `#register` package `imports`.
        let pkg = root.path().join("node_modules/@scope/edge-kit");
        fs::create_dir_all(pkg.join("components/edge-a")).unwrap();
        fs::create_dir_all(pkg.join("dist/js")).unwrap();
        fs::create_dir_all(pkg.join("private")).unwrap();
        fs::write(
            pkg.join("package.json"),
            r##"{
  "name": "@scope/edge-kit",
  "type": "module",
  "imports": { "#register": "./private/reg.js" },
  "exports": {
    ".": "./dist/index.js?v=1#hash",
    "./bare": "./dist/bare-entry",
    "./*": "./dist/*.js",
    "./multi/*": "./dist/*/index.*"
  },
  "webui": { "components": ["./components"] }
}"##,
        )
        .unwrap();
        fs::write(pkg.join("components/edge-a/edge-a.html"), "<span>a</span>").unwrap();
        fs::write(
            pkg.join("dist/index.js"),
            "import '#register';\nEdgeMain.define('edge-main');\n",
        )
        .unwrap();
        fs::write(
            pkg.join("private/reg.js"),
            "EdgeAlias.define('edge-alias');\n",
        )
        .unwrap();
        fs::write(
            pkg.join("dist/bare-entry"),
            "EdgeBare.define('edge-bare');\n",
        )
        .unwrap();
        fs::write(
            pkg.join("dist/reg.test.js"),
            "EdgeWildTest.define('edge-wild-test');\n",
        )
        .unwrap();
        // Unexported `.ts` with dynamic `.define` in same `dist/` dir must NOT poison scan.
        fs::write(
            pkg.join("dist/cli.ts"),
            "const d = 'x'; customElements.define(d, class extends HTMLElement {});\n",
        )
        .unwrap();
        fs::write(
            pkg.join("dist/js/index.js"),
            "EdgeMulti.define('edge-multi');\n",
        )
        .unwrap();

        let tags = scan_tags(&app_dir, &["@scope/edge-kit".to_string()]).unwrap();
        assert_eq!(
            tags,
            [
                "edge-alias",
                "edge-bare",
                "edge-main",
                "edge-multi",
                "edge-wild-test",
            ]
        );

        // 2. Top-level `"exports": null` walks open package root AND declared dev-named `main`.
        let null_pkg = root.path().join("node_modules/@scope/null-exports");
        fs::create_dir_all(null_pkg.join("components/null-a")).unwrap();
        fs::create_dir_all(null_pkg.join("dist")).unwrap();
        fs::write(
            null_pkg.join("package.json"),
            r#"{"name":"@scope/null-exports","exports":null,"main":"./dist/entry.test.js"}"#,
        )
        .unwrap();
        fs::write(
            null_pkg.join("components/null-a/null-a.html"),
            "<span>n</span>",
        )
        .unwrap();
        fs::write(
            null_pkg.join("dist/open.js"),
            "NullOpen.define('null-open');\n",
        )
        .unwrap();
        fs::write(
            null_pkg.join("dist/entry.test.js"),
            "NullMain.define('null-main-test');\n",
        )
        .unwrap();
        let null_tags = scan_tags(&app_dir, &["@scope/null-exports".to_string()]).unwrap();
        assert_eq!(null_tags, ["null-main-test", "null-open"]);

        // 3. Missing declared concrete `exports` target fails closed even when `.d.ts` exists.
        let missing_pkg = root.path().join("node_modules/@scope/unbuilt-kit");
        fs::create_dir_all(missing_pkg.join("components/unbuilt-a")).unwrap();
        fs::create_dir_all(missing_pkg.join("dist")).unwrap();
        fs::write(
            missing_pkg.join("package.json"),
            r#"{"name":"@scope/unbuilt-kit","exports":{".":{"types":"./dist/index.d.ts","import":"./dist/index.js"}}}"#,
        )
        .unwrap();
        fs::write(
            missing_pkg.join("dist/index.d.ts"),
            "export declare const x: string;\n",
        )
        .unwrap();
        fs::write(
            missing_pkg.join("components/unbuilt-a/unbuilt-a.html"),
            "<span>u</span>",
        )
        .unwrap();
        assert!(scan_tags(&app_dir, &["@scope/unbuilt-kit".to_string()]).is_err());

        // 4. Workspace package nested under `app_dir` still scans `dist/` despite app's `skip_dist: true`.
        let ws_pkg = app_dir.join("packages/ws-kit");
        fs::create_dir_all(ws_pkg.join("components/ws-a")).unwrap();
        fs::create_dir_all(ws_pkg.join("dist")).unwrap();
        fs::write(ws_pkg.join("package.json"), r#"{"name":"ws-kit"}"#).unwrap();
        fs::write(ws_pkg.join("components/ws-a/ws-a.html"), "<span>w</span>").unwrap();
        fs::write(
            ws_pkg.join("dist/index.js"),
            "WsEl.define('ws-dist-tag');\n",
        )
        .unwrap();
        #[cfg(unix)]
        let linked =
            std::os::unix::fs::symlink(&ws_pkg, root.path().join("node_modules/ws-kit")).is_ok();
        #[cfg(windows)]
        let linked =
            std::os::windows::fs::symlink_dir(&ws_pkg, root.path().join("node_modules/ws-kit"))
                .is_ok();
        if linked {
            let ws_tags = scan_tags(&app_dir, &["ws-kit".to_string()]).unwrap();
            assert_eq!(ws_tags, ["ws-dist-tag"]);
        }

        // 5. Package script importing outside its own package root via `../` fails closed.
        let esc_pkg = root.path().join("node_modules/@scope/esc-kit");
        fs::create_dir_all(esc_pkg.join("dist")).unwrap();
        fs::write(
            root.path().join("node_modules/@scope/sibling.js"),
            "SiblingEl.define('sibling-el');\n",
        )
        .unwrap();
        fs::write(
            esc_pkg.join("package.json"),
            r#"{"name":"@scope/esc-kit","exports":{".":"./dist/index.js"}}"#,
        )
        .unwrap();
        fs::write(
            esc_pkg.join("dist/index.js"),
            "import '../../sibling.js';\n",
        )
        .unwrap();
        assert!(scan_tags(&app_dir, &["@scope/esc-kit".to_string()]).is_err());
    }

    #[test]
    fn symlinked_parent_canonicalizes_imports_and_cjs_symlink_backing_file_is_scanned() {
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
        let pkg = root.path().join("node_modules/@scope/sym-kit");
        fs::create_dir_all(&app_dir).unwrap();
        fs::create_dir_all(pkg.join("src/sub")).unwrap();
        fs::create_dir_all(pkg.join("dist")).unwrap();

        fs::write(
            pkg.join("package.json"),
            r#"{
  "name": "@scope/sym-kit",
  "exports": {
    ".": "./dist/linked/index.js",
    "./cjs": "./dist/entry.cjs"
  }
}"#,
        )
        .unwrap();
        fs::write(
            pkg.join("src/register.js"),
            "SrcReg.define('canonical-parent-tag');\n",
        )
        .unwrap();
        fs::write(pkg.join("src/sub/index.js"), "import '../register.js';\n").unwrap();
        fs::write(
            pkg.join("dist/backing.txt"),
            "CjsBack.define('cjs-backing-tag');\n",
        )
        .unwrap();

        if link_dir(&pkg.join("src/sub"), &pkg.join("dist/linked")).is_err()
            || link_file(&pkg.join("dist/backing.txt"), &pkg.join("dist/entry.cjs")).is_err()
        {
            return;
        }

        let tags = scan_tags(&app_dir, &["@scope/sym-kit".to_string()]).unwrap();
        assert_eq!(tags, ["canonical-parent-tag", "cjs-backing-tag"]);
    }

    #[test]
    fn round2_soundness_generated_modules_assets_url_nested_imports_ambiguous_and_wildcards() {
        #[cfg(unix)]
        fn link_dir(target: &Path, link: &Path) -> std::io::Result<()> {
            std::os::unix::fs::symlink(target, link)
        }
        #[cfg(windows)]
        fn link_dir(target: &Path, link: &Path) -> std::io::Result<()> {
            std::os::windows::fs::symlink_dir(target, link)
        }

        let root = TempDir::new().unwrap();
        let app_dir = root.path().join("src");
        let generated_dir = root.path().join(".webui");
        fs::create_dir_all(app_dir.join("app-shell")).unwrap();
        fs::create_dir_all(app_dir.join("sub-scope/private")).unwrap();

        // 1. Starter `/assets/index.js` + clean-checkout `../../.webui/settings-dialog.webui.js`
        //    + ambiguous `.ts`/`.js` & extensionless/suffixed pairs + per-scope `#register` maps.
        fs::write(
            root.path().join("package.json"),
            r##"{"name":"root","imports":{"#register":"./src/root-reg.js"}}"##,
        )
        .unwrap();
        fs::write(
            app_dir.join("sub-scope/package.json"),
            r##"{"name":"sub","imports":{"#register":"./private/sub-reg.test.js"}}"##,
        )
        .unwrap();
        fs::write(
            app_dir.join("index.html"),
            r#"<script type="module" src="/assets/index.js"></script>"#,
        )
        .unwrap();
        fs::write(
            app_dir.join("index.ts"),
            concat!(
                "import '#register';\n",
                "import './sub-scope/entry.js';\n",
                "import './ambig';\n",
                "const c = require('./dual.test');\n",
                "void c;\n",
                "AppEntry.define('assets-entry-tag');\n",
            ),
        )
        .unwrap();
        fs::write(
            app_dir.join("app-shell/app-shell.ts"),
            concat!(
                "export const load = () => import('../../.webui/settings-dialog.webui.js');\n",
                "AppShell.define('app-shell');\n",
            ),
        )
        .unwrap();
        fs::write(
            app_dir.join("root-reg.js"),
            "RootReg.define('root-scope-reg');\n",
        )
        .unwrap();
        fs::write(app_dir.join("sub-scope/entry.js"), "import '#register';\n").unwrap();
        fs::write(
            app_dir.join("sub-scope/private/sub-reg.test.js"),
            "SubReg.define('sub-scope-reg');\n",
        )
        .unwrap();
        // Both extensionless `ambig` AND `ambig.js` exist; both must be scanned!
        fs::write(app_dir.join("ambig"), "AmbigBare.define('ambig-bare');\n").unwrap();
        fs::write(app_dir.join("ambig.js"), "AmbigJs.define('ambig-js');\n").unwrap();
        // Both `dual.test.ts` AND `dual.test.js` exist; CJS `require('./dual.test')` must catch `.js` too!
        fs::write(app_dir.join("dual.test.ts"), "export const x = 1;\n").unwrap();
        fs::write(
            app_dir.join("dual.test.js"),
            "DualJs.define('dual-test-js');\n",
        )
        .unwrap();

        // 2. Package testing:
        //    - Folder export `./components/` overlapping catalog still scans HTML inline scripts
        //    - Dot-named exported script `./dist/.hidden.test.js` under `./dist/*.js`
        //    - Multi-`*` shared substitution `./dist/*/index.*` skips unexported `dist/tools/index.js`
        //    - Lexical symlinked wildcard root `./dist/link/*.js` (where `dist/link -> src_export`)
        //    - Wildcard alias dedup `./dist/a*/index.js` (where `dist/alias -> dist/other`)
        let pkg = root.path().join("node_modules/@scope/r2-kit");
        fs::create_dir_all(pkg.join("components/r2-card")).unwrap();
        fs::create_dir_all(pkg.join("dist/flat")).unwrap();
        fs::create_dir_all(pkg.join("dist/multi/tools")).unwrap();
        fs::create_dir_all(pkg.join("dist/multi/js")).unwrap();
        fs::create_dir_all(pkg.join("dist/other")).unwrap();
        fs::create_dir_all(pkg.join("src_export")).unwrap();
        fs::write(
            pkg.join("package.json"),
            r#"{
  "name": "@scope/r2-kit",
  "webui": { "components": ["./components"] },
  "exports": {
    "./components/": "./components/",
    "./flat/*": "./dist/flat/*.js",
    "./multi/*": "./dist/multi/*/index.*",
    "./linked/*": "./dist/link/*.js",
    "./aliased/*": "./dist/a*/index.js"
  }
}"#,
        )
        .unwrap();
        fs::write(
            pkg.join("components/r2-card/r2-card.html"),
            "<script>HtmlOverlap.define('folder-overlap-html');</script><span>ok</span>",
        )
        .unwrap();
        fs::write(
            pkg.join("dist/flat/.hidden.test.js"),
            "HiddenDot.define('dot-export-tag');\n",
        )
        .unwrap();
        // Unexported `dist/multi/tools/index.js` must NOT match `./dist/multi/*/index.*` (shared `*` = tools != js).
        fs::write(
            pkg.join("dist/multi/tools/index.js"),
            "const d = 'x'; customElements.define(d, class extends HTMLElement {});\n",
        )
        .unwrap();
        fs::write(
            pkg.join("dist/multi/js/index.js"),
            "SharedStar.define('shared-star-tag');\n",
        )
        .unwrap();
        fs::write(
            pkg.join("src_export/exported.test.js"),
            "LexWild.define('lexical-wildcard-root');\n",
        )
        .unwrap();
        fs::write(
            pkg.join("dist/other/index.js"),
            "AliasWild.define('alias-wildcard-tag');\n",
        )
        .unwrap();

        let symlinks_ok = link_dir(&pkg.join("src_export"), &pkg.join("dist/link")).is_ok()
            && link_dir(&pkg.join("dist/other"), &pkg.join("dist/alias")).is_ok();

        let empty_modules = BTreeMap::new();
        let tags = scan_local_defined_tags(&ScanContext {
            app_dir: &app_dir,
            entry: "index.html",
            component_sources: &["@scope/r2-kit".to_string()],
            modules_out: Some(&generated_dir),
            component_asset_roots: &["settings-dialog".to_string()],
            component_modules: &empty_modules,
            asset_base: None,
        })
        .unwrap();

        for expected in [
            "ambig-bare",
            "ambig-js",
            "app-shell",
            "assets-entry-tag",
            "dot-export-tag",
            "dual-test-js",
            "folder-overlap-html",
            "root-scope-reg",
            "shared-star-tag",
            "sub-scope-reg",
        ] {
            assert!(
                tags.iter().any(|t| t == expected),
                "missing expected tag `{expected}` in {tags:?}"
            );
        }
        if symlinks_ok {
            assert!(
                tags.iter().any(|t| t == "lexical-wildcard-root"),
                "missing `lexical-wildcard-root` in {tags:?}"
            );
            assert!(
                tags.iter().any(|t| t == "alias-wildcard-tag"),
                "missing `alias-wildcard-tag` in {tags:?}"
            );
        }
    }

    #[test]
    fn round3_rooted_imports_component_modules_folder_extensionless_and_error_reporting() {
        let root = TempDir::new().unwrap();
        let app_dir = root.path().join("src");
        fs::create_dir_all(app_dir.join("__tests__")).unwrap();

        // Rooted runtime `import '/root-imp.test.js'` + `component_modules` local target
        // (plus an unused missing mapping that must not fail the scan) + explicit `entry`
        // inside `__tests__/` + broad `"./*": "./*"` with `.npmignore` containing `node_modules/`.
        fs::write(
            app_dir.join("__tests__/entry.html"),
            "<script>EntryInTests.define('entry-in-tests-tag');</script>",
        )
        .unwrap();
        fs::write(app_dir.join("entry.ts"), "import '/root-imp.test.js';\n").unwrap();
        fs::write(
            app_dir.join("root-imp.test.js"),
            "RootImp.define('rooted-import-tag');\n",
        )
        .unwrap();
        fs::write(
            app_dir.join("__tests__/mapped.test.js"),
            "MappedEl.define('mapped-mod-tag');\n",
        )
        .unwrap();

        let pkg = root.path().join("node_modules/@scope/r3-kit");
        fs::create_dir_all(pkg.join("dist")).unwrap();
        fs::write(
            pkg.join("package.json"),
            r#"{
  "name": "@scope/r3-kit",
  "main": "./dist/reg.test",
  "exports": { "./*": "./*" }
}"#,
        )
        .unwrap();
        fs::write(pkg.join(".npmignore"), "node_modules/\ndist/\n*.log\n").unwrap();
        fs::write(pkg.join("LICENSE"), "MIT License - module terms\n").unwrap();
        fs::write(
            pkg.join("dist/reg.test.js"),
            "LegacyDotTest.define('legacy-dot-test-tag');\n",
        )
        .unwrap();

        let component_modules = BTreeMap::from([
            (
                "mapped-owner".to_string(),
                "./__tests__/mapped.test.js".to_string(),
            ),
            (
                "unused-panel".to_string(),
                "../other-app/missing.js".to_string(),
            ),
        ]);
        let tags = scan_local_defined_tags(&ScanContext {
            app_dir: &app_dir,
            entry: "__tests__/entry.html",
            component_sources: &["@scope/r3-kit".to_string()],
            modules_out: None,
            component_asset_roots: &[],
            component_modules: &component_modules,
            asset_base: None,
        })
        .unwrap();
        assert_eq!(
            tags,
            [
                "entry-in-tests-tag",
                "legacy-dot-test-tag",
                "mapped-mod-tag",
                "rooted-import-tag",
            ]
        );

        // `#subpath` pointing to missing runtime file with sibling `.d.ts` must fail closed.
        let decl_root = TempDir::new().unwrap();
        let decl_app = decl_root.path().join("src");
        fs::create_dir_all(&decl_app).unwrap();
        fs::write(
            decl_root.path().join("package.json"),
            r##"{"name":"d","imports":{"#reg":"./src/reg.js"}}"##,
        )
        .unwrap();
        fs::write(decl_app.join("reg.d.ts"), "export declare const x: 1;\n").unwrap();
        fs::write(decl_app.join("index.ts"), "import '#reg';\n").unwrap();
        assert!(scan_tags(&decl_app, &[]).is_err());

        // Malformed `package.json` reports JSON error instead of missing-imports-map.
        let bad_root = TempDir::new().unwrap();
        let bad_app = bad_root.path().join("src");
        fs::create_dir_all(&bad_app).unwrap();
        fs::write(bad_root.path().join("package.json"), "{invalid json").unwrap();
        fs::write(bad_app.join("index.ts"), "import '#reg';\n").unwrap();
        let bad_err = scan_tags(&bad_app, &[]).unwrap_err();
        assert!(bad_err.contains("invalid JSON"), "{bad_err}");
    }
}
