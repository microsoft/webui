// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! FAST manifest naming and converted template/style layouts.

use super::DiscoveryPlugin;
use crate::catalog::PackageCatalog;
use crate::npm::{
    bare_module_package_name, package_component_declarations, package_export_path,
    package_export_path_from_metadata, package_has_authored_script, read_optional_file,
    read_required_file, resolve_bare_module_specifier, resolve_self_module_specifier,
    validate_package_asset_path, ComponentDeclaration, PackageContext,
};
use crate::{
    ambiguous_stylesheet, conflicting_stylesheets, parse_style_filename, sibling_script,
    ComponentFile, ComponentFileSource, CssStrategy, DiscoveredComponent, PreparedPackage,
};
use anyhow::{bail, Context, Result};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use walkdir::WalkDir;

/// Discovery for FAST generated component layouts.
#[derive(Debug, Default, Clone, Copy)]
pub struct FastDiscoveryPlugin;

impl FastDiscoveryPlugin {
    /// Create FAST discovery.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl DiscoveryPlugin for FastDiscoveryPlugin {
    fn cache_namespace(&self) -> &'static str {
        "fast-prepared-v1"
    }

    fn discover_local(&self, root: &Path) -> Result<Vec<DiscoveredComponent>> {
        discover_local_templates(root, fast_local_tag)
    }

    fn supports_package(&self, package: PackageContext<'_>) -> Result<bool> {
        if package.manifest.get("customElements").is_some() {
            return Ok(true);
        }
        PackageCatalog::new(package)?.has_templates(ordinary_html)
    }

    fn prepare_package(&self, package: PackageContext<'_>) -> Result<PreparedPackage> {
        let declarations = declarations(package)?;
        let catalog = PackageCatalog::new(package)?;
        let mut components = {
            let names: HashSet<_> = declarations
                .iter()
                .map(|item| item.tag_name.as_str())
                .collect();
            catalog.prepare(|path| fallback_html(path, &names))?
        };
        if declarations.is_empty() {
            if components.is_empty() && !catalog.is_disabled() {
                bail!(
                    "No components found in package '{}'. Declare FAST components through \
                     customElements, provide <component-name>.html files under components/, \
                     or declare webui.components in package.json.",
                    package.name
                );
            }
            return Ok(PreparedPackage::Files(components));
        }

        let assets = exported_assets(package, declarations.len())?;
        components.reserve(declarations.len());
        let source_is_client_owned = package_has_authored_script(package.manifest);
        let package_root: Arc<Path> = package.root.into();
        let mut seen_templates = HashSet::with_capacity(declarations.len());
        let mut css_cache = PackageCssDirCache::default();
        for declaration in declarations {
            let uses_package_template = assets.template.is_some();
            let module = resolve_declaration_module(package, &declaration, !uses_package_template)?;
            let module_path = package_path(&module.root, &module.relative_path)
                .context("FAST component has an invalid CEM module path")?;
            validate_module_asset(&module, &module_path, "FAST component module")?;
            let template_path = if let Some(path) = &assets.template {
                path.clone()
            } else {
                inferred_template(package, &declaration, &module)?
            };
            if !seen_templates.insert(template_path.clone()) {
                bail!(
                    "FAST template {} maps to multiple component declarations",
                    template_path.display()
                );
            }
            let module_root: Arc<Path> = module.root.as_path().into();
            let template_root = if uses_package_template {
                &package_root
            } else {
                &module_root
            };
            let module_styles = if uses_package_template {
                None
            } else {
                module.exported_styles.as_ref()
            };
            let (css, css_strategy) = match (&assets.styles, module_styles) {
                (Some(path), _) => css_cache.resolve_exported_style(
                    &declaration.tag_name,
                    path,
                    &package_root,
                    (template_root, &template_path),
                )?,
                (None, Some(path)) => css_cache.resolve_exported_style(
                    &declaration.tag_name,
                    path,
                    &module_root,
                    (template_root, &template_path),
                )?,
                (None, None) => {
                    match css_cache.resolve_package_styles(template_root, &template_path)? {
                        Some((path, strategy)) => (
                            Some(ComponentFile::new(Arc::clone(template_root), &path)?),
                            strategy,
                        ),
                        None => (None, None),
                    }
                }
            };
            components.push(ComponentFileSource {
                tag_name: declaration.tag_name,
                html: ComponentFile::new(Arc::clone(template_root), &template_path)?,
                css,
                css_strategy,
                is_client_owned: source_is_client_owned || module.is_client_owned,
                // A manifest module is not a template sibling; packages map
                // these tags to modules explicitly when they need one.
                script_path: None,
            });
        }
        Ok(PreparedPackage::Files(components))
    }
}

fn declarations(package: PackageContext<'_>) -> Result<Vec<ComponentDeclaration>> {
    if package.manifest.get("customElements").is_some() {
        package_component_declarations(package)
    } else {
        Ok(Vec::new())
    }
}

fn ordinary_html(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            !name.ends_with(".template.html") && !name.ends_with(".template-webui.html")
        })
}

fn fallback_html(path: &Path, names: &HashSet<&str>) -> bool {
    ordinary_html(path)
        && crate::catalog::template_tag(path).is_some_and(|name| !names.contains(name))
}

struct ExportedAssets {
    template: Option<PathBuf>,
    styles: Option<PathBuf>,
}

fn exported_assets(package: PackageContext<'_>, declarations: usize) -> Result<ExportedAssets> {
    let template = package_export_path(package, "./template-webui.html")?;
    if template.as_ref().is_some_and(|path| {
        !path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".template-webui.html"))
    }) {
        bail!(
            "Package '{}' must export a .template-webui.html file for FAST discovery.",
            package.name
        );
    }
    if template.is_some() && declarations != 1 {
        bail!(
            "Package '{}' exports one './template-webui.html' but declares {declarations} components. \
             Use one component declaration or per-module .template-webui.html files.",
            package.name
        );
    }
    let styles = if declarations == 1 {
        package_export_path(package, "./styles.css")?
    } else {
        None
    };
    Ok(ExportedAssets { template, styles })
}

fn inferred_template(
    package: PackageContext<'_>,
    declaration: &ComponentDeclaration,
    module: &ResolvedCemModule,
) -> Result<PathBuf> {
    if let Some(template) = &module.exported_template {
        return Ok(template.clone());
    }
    let name = declaration.name.as_deref().unwrap_or(&declaration.tag_name);
    let template =
        resolve_fast_template(&module.root, &module.relative_path, name).with_context(|| {
            format!(
                "Failed to locate FAST template for <{}> in package '{}'",
                declaration.tag_name, package.name
            )
        })?;
    validate_module_asset(module, &template, "FAST component template")?;
    Ok(template)
}

fn validate_module_asset(module: &ResolvedCemModule, path: &Path, kind: &str) -> Result<()> {
    validate_package_asset_path(&module.root, path, kind)
        .with_context(|| format!("{kind} resolved outside package: {}", path.display()))?;
    Ok(())
}

struct ResolvedCemModule {
    root: PathBuf,
    relative_path: PathBuf,
    exported_template: Option<PathBuf>,
    exported_styles: Option<PathBuf>,
    is_client_owned: bool,
}

fn resolve_declaration_module(
    package: PackageContext<'_>,
    declaration: &ComponentDeclaration,
    resolve_assets: bool,
) -> Result<ResolvedCemModule> {
    resolve_declaration_module_inner(package, declaration, resolve_assets).with_context(|| {
        format!(
            "Failed to resolve FAST component <{}> declared by package '{}'",
            declaration.tag_name, package.name
        )
    })
}

fn resolve_declaration_module_inner(
    package: PackageContext<'_>,
    declaration: &ComponentDeclaration,
    resolve_assets: bool,
) -> Result<ResolvedCemModule> {
    let specifier = declaration.module_specifier.as_deref().with_context(|| {
        format!(
            "FAST component <{}> in package '{}' has no CEM module path",
            declaration.tag_name, package.name
        )
    })?;
    let relative_path = Path::new(specifier);
    let name = declaration.name.as_deref().unwrap_or(&declaration.tag_name);
    let explicitly_relative = specifier.starts_with("./") || specifier.starts_with("../");
    let local_module = package_path(package.root, relative_path);
    let local_candidates = fast_template_candidates(package.root, relative_path, name);
    let has_local_module = local_module.as_ref().is_some_and(|path| path.is_file());
    let has_local_template = local_candidates.iter().any(|path| path.is_file());
    if explicitly_relative
        || (!specifier.starts_with('@') && (has_local_module || has_local_template))
    {
        return Ok(ResolvedCemModule {
            root: package.root.to_path_buf(),
            relative_path: relative_path.to_path_buf(),
            exported_template: None,
            exported_styles: None,
            is_client_owned: false,
        });
    }
    let bare_package = bare_module_package_name(specifier)?;
    let manifest = package.manifest;
    let self_name = manifest.get("name").and_then(serde_json::Value::as_str);
    if let Some(self_name) = self_name {
        if bare_package == Some(self_name) {
            return Ok(ResolvedCemModule {
                root: package.root.to_path_buf(),
                relative_path: resolve_self_module_specifier(
                    self_name,
                    package.root,
                    specifier,
                    manifest,
                )?,
                exported_template: None,
                exported_styles: None,
                is_client_owned: false,
            });
        }
    }
    let can_resolve_bare = specifier.starts_with('@')
        || match bare_package {
            Some(name) => package_has_dependency(manifest, name),
            None => false,
        };
    if can_resolve_bare {
        let resolved = resolve_bare_module_specifier(specifier, package.root)?.with_context(|| {
            format!(
                "Package '{}' declares bare CEM module '{specifier}', but its package could not be resolved",
                package.name
            )
        })?;
        let exported_template = if resolve_assets {
            package_export_path_from_metadata(
                &resolved.name,
                &resolved.root,
                &resolved.ordered_manifest,
                "./template-webui.html",
            )?
        } else {
            None
        };
        if exported_template.as_ref().is_some_and(|path| {
            !path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".template-webui.html"))
        }) {
            bail!(
                "Package '{}' must export a .template-webui.html file for FAST discovery.",
                resolved.name
            );
        }
        let exported_styles = if resolve_assets {
            package_export_path_from_metadata(
                &resolved.name,
                &resolved.root,
                &resolved.ordered_manifest,
                "./styles.css",
            )?
        } else {
            None
        };
        let is_client_owned = package_has_authored_script(&resolved.manifest)
            || module_path_is_script(&resolved.relative_path);
        return Ok(ResolvedCemModule {
            root: resolved.root,
            relative_path: resolved.relative_path,
            exported_template,
            exported_styles,
            is_client_owned,
        });
    }
    Ok(ResolvedCemModule {
        root: package.root.to_path_buf(),
        relative_path: relative_path.to_path_buf(),
        exported_template: None,
        exported_styles: None,
        is_client_owned: false,
    })
}

fn package_has_dependency(manifest: &serde_json::Value, name: &str) -> bool {
    ["dependencies", "peerDependencies", "optionalDependencies"]
        .into_iter()
        .any(|field| {
            manifest
                .get(field)
                .and_then(serde_json::Value::as_object)
                .is_some_and(|dependencies| dependencies.contains_key(name))
        })
}

fn module_path_is_script(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| matches!(extension, "js" | "mjs" | "cjs" | "ts"))
}

fn discover_local_templates(
    root: &Path,
    tag_name_for_path: fn(&Path) -> Option<&str>,
) -> Result<Vec<DiscoveredComponent>> {
    let source = root.display().to_string();
    let mut selected_templates: Vec<(PathBuf, String)> = Vec::new();
    let mut selected_stems: HashSet<(PathBuf, String)> = HashSet::new();
    let mut dir_css: HashMap<PathBuf, HashSet<OsString>> = HashMap::new();
    for entry in WalkDir::new(root).sort_by_file_name() {
        let entry = entry.with_context(|| format!("Failed to scan {}", root.display()))?;
        let path = entry.path();
        let Some(extension) = path.extension().and_then(|ext| ext.to_str()) else {
            continue;
        };
        if extension == "css" {
            if path.is_file() {
                if let Some(name) = path.file_name() {
                    let parent = path.parent().unwrap_or_else(|| Path::new("")).to_path_buf();
                    dir_css
                        .entry(parent)
                        .or_default()
                        .insert(name.to_os_string());
                }
            }
            continue;
        }
        if extension != "html" || !path.is_file() {
            continue;
        }
        let Some(tag_name) = tag_name_for_path(path) else {
            continue;
        };
        let parent = path.parent().unwrap_or_else(|| Path::new("")).to_path_buf();
        if let Some(stem) = path.file_stem().and_then(|value| value.to_str()) {
            selected_stems.insert((parent.clone(), stem.to_string()));
        }
        if let Some(prefix) = fast_style_prefix(path) {
            selected_stems.insert((parent, prefix.to_string()));
        }
        selected_templates.push((path.to_path_buf(), tag_name.to_string()));
    }

    let mut components = Vec::with_capacity(selected_templates.len());
    let mut sibling = PathBuf::new();
    for (path, tag_name) in selected_templates {
        let html_content = read_required_file(&path, "component template")?;
        sibling.clear();
        sibling.push(&path);
        let (css_path, css_strategy) = match resolve_local_styles(&path, &dir_css)? {
            Some((css_path, strategy)) => {
                check_local_style_ambiguity(&css_path, strategy, &selected_stems)?;
                (Some(css_path), strategy)
            }
            None => (None, None),
        };
        let css_content = read_optional_file(css_path.as_deref(), "component styles")?;
        let script_path = sibling_script(&mut sibling, None)?;
        components.push(DiscoveredComponent {
            tag_name,
            html_content,
            css_content,
            css_strategy,
            is_client_owned: script_path.is_some(),
            script_path,
            source: source.clone(),
        });
    }
    Ok(components)
}

fn check_local_style_ambiguity(
    css_path: &Path,
    strategy: Option<CssStrategy>,
    selected_stems: &HashSet<(PathBuf, String)>,
) -> Result<()> {
    let Some(name) = css_path.file_name().and_then(|value| value.to_str()) else {
        return Ok(());
    };
    let Some(raw_stem) = name.strip_suffix(".css") else {
        return Ok(());
    };
    let parent = css_path
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .to_path_buf();
    if strategy.is_some() {
        if selected_stems.contains(&(parent, raw_stem.to_string())) {
            let override_stem = parse_style_filename(name)
                .map(|(stem, _)| stem)
                .unwrap_or(raw_stem);
            return Err(ambiguous_stylesheet(css_path, raw_stem, override_stem));
        }
    } else if let Some((override_stem, Some(_))) = parse_style_filename(name) {
        if selected_stems.contains(&(parent, override_stem.to_string())) {
            return Err(ambiguous_stylesheet(css_path, raw_stem, override_stem));
        }
    }
    Ok(())
}

fn fast_local_tag(path: &Path) -> Option<&str> {
    let file_name = path.file_name()?.to_str()?;
    if file_name.ends_with(".template.html") {
        return None;
    }
    file_name
        .strip_suffix(".template-webui.html")
        .or_else(|| crate::catalog::template_tag(path))
}

#[derive(Default)]
struct PackageCssDirCache {
    dirs: HashMap<PathBuf, HashSet<OsString>>,
}

impl PackageCssDirCache {
    /// Returns whether a `.css` entry with `path`'s filename exists in `path.parent()`.
    /// Includes symlinks so boundary checks still run on escaping symlinks, while
    /// avoiding per-candidate `stat`/`canonicalize` calls for nonexistent files.
    fn contains_css_entry(&mut self, path: &Path) -> bool {
        let (Some(parent), Some(file_name)) = (path.parent(), path.file_name()) else {
            return false;
        };
        if let Some(entries) = self.dirs.get(parent) {
            return entries.contains(file_name);
        }
        let Ok(read_dir) = fs::read_dir(parent) else {
            return true;
        };
        let mut entries = HashSet::new();
        for entry in read_dir {
            let Ok(entry) = entry else {
                return true;
            };
            let name = entry.file_name();
            if name.to_str().is_some_and(|s| s.ends_with(".css")) {
                entries.insert(name);
            }
        }
        let found = entries.contains(file_name);
        self.dirs.insert(parent.to_path_buf(), entries);
        found
    }

    fn resolve_package_styles(
        &mut self,
        root: &Path,
        template: &Path,
    ) -> Result<Option<(PathBuf, Option<CssStrategy>)>> {
        let Some(prefix) = fast_style_prefix(template) else {
            return Ok(None);
        };
        let Some(parent) = template.parent() else {
            return Ok(None);
        };
        self.select_package_style(
            prefix,
            style_candidates_for_stem(parent, prefix, true),
            root,
        )
    }

    fn resolve_exported_style(
        &mut self,
        tag_name: &str,
        selected: &Path,
        selected_root: &Arc<Path>,
        template: (&Path, &Path),
    ) -> Result<(Option<ComponentFile>, Option<CssStrategy>)> {
        let strategy = exported_style_strategy(selected, tag_name, template.1);
        self.check_exported_style_conflicts(
            tag_name,
            (selected, strategy, selected_root.as_ref()),
            template,
        )?;
        Ok((
            Some(ComponentFile::new(Arc::clone(selected_root), selected)?),
            strategy,
        ))
    }

    fn check_exported_style_conflicts(
        &mut self,
        tag_name: &str,
        selected_info: (&Path, Option<CssStrategy>, &Path),
        template: (&Path, &Path),
    ) -> Result<()> {
        let (selected, selected_strategy, selected_root) = selected_info;
        let (template_root, template_path) = template;
        self.check_candidate_conflicts(
            tag_name,
            (selected, selected_strategy, template_root),
            fast_template_style_candidates(template_path),
        )?;

        let Some(parent) = selected.parent() else {
            return Ok(());
        };
        let Some(name) = selected.file_name().and_then(|value| value.to_str()) else {
            return Ok(());
        };
        let selected_stem = name
            .strip_suffix(".styles.css")
            .or_else(|| parse_style_filename(name).map(|(stem, _)| stem));
        let Some(stem) = selected_stem.filter(|stem| !stem.is_empty()) else {
            return Ok(());
        };
        let fast_prefix = fast_style_prefix(template_path);
        let template_stem = template_path.file_stem().and_then(|s| s.to_str());
        if stem != tag_name && fast_prefix != Some(stem) && template_stem != Some(stem) {
            return Ok(());
        }
        self.check_candidate_conflicts(
            tag_name,
            (selected, selected_strategy, selected_root),
            style_candidates_for_stem(parent, stem, true),
        )
    }

    fn check_candidate_conflicts(
        &mut self,
        tag_name: &str,
        selected_info: (&Path, Option<CssStrategy>, &Path),
        candidates: Vec<(PathBuf, Option<CssStrategy>)>,
    ) -> Result<()> {
        let (selected, selected_strategy, root) = selected_info;
        for (candidate, cand_strategy) in candidates {
            if candidate == selected || !self.contains_css_entry(&candidate) {
                continue;
            }
            validate_package_asset_path(root, &candidate, "FAST component styles")?;
            if candidate.is_file() && (selected_strategy.is_some() || cand_strategy.is_some()) {
                return Err(conflicting_stylesheets(tag_name, selected, &candidate));
            }
        }
        Ok(())
    }

    fn select_package_style(
        &mut self,
        prefix: &str,
        candidates: Vec<(PathBuf, Option<CssStrategy>)>,
        root: &Path,
    ) -> Result<Option<(PathBuf, Option<CssStrategy>)>> {
        let mut selected: Option<(PathBuf, Option<CssStrategy>)> = None;
        for (path, strategy) in candidates {
            if !self.contains_css_entry(&path) {
                continue;
            }
            validate_package_asset_path(root, &path, "FAST component styles")?;
            if !path.is_file() {
                continue;
            }
            record_fast_style_candidate(prefix, path, strategy, &mut selected)?;
        }
        Ok(selected)
    }
}

#[cfg(test)]
fn resolve_package_styles(
    root: &Path,
    template: &Path,
) -> Result<Option<(PathBuf, Option<CssStrategy>)>> {
    PackageCssDirCache::default().resolve_package_styles(root, template)
}

#[cfg(test)]
fn resolve_exported_style(
    tag_name: &str,
    selected: &Path,
    selected_root: &Arc<Path>,
    template: (&Path, &Path),
) -> Result<(Option<ComponentFile>, Option<CssStrategy>)> {
    PackageCssDirCache::default().resolve_exported_style(
        tag_name,
        selected,
        selected_root,
        template,
    )
}

fn resolve_local_styles(
    template_path: &Path,
    dir_css: &HashMap<PathBuf, HashSet<OsString>>,
) -> Result<Option<(PathBuf, Option<CssStrategy>)>> {
    let stem = fast_style_prefix(template_path)
        .or_else(|| template_path.file_stem().and_then(|value| value.to_str()))
        .unwrap_or_default();
    let parent = template_path.parent().unwrap_or_else(|| Path::new(""));
    let Some(entries) = dir_css.get(parent) else {
        return Ok(None);
    };
    let mut selected: Option<(PathBuf, Option<CssStrategy>)> = None;
    for (path, strategy) in fast_template_style_candidates(template_path) {
        if !path.file_name().is_some_and(|name| entries.contains(name)) {
            continue;
        }
        record_fast_style_candidate(stem, path, strategy, &mut selected)?;
    }
    Ok(selected)
}

fn exported_style_strategy(
    path: &Path,
    tag_name: &str,
    template_path: &Path,
) -> Option<CssStrategy> {
    let name = path.file_name()?.to_str()?;
    let raw_stem = name.strip_suffix(".css")?;
    let fast_prefix = fast_style_prefix(template_path);
    let template_stem = template_path.file_stem().and_then(|s| s.to_str());
    if raw_stem == tag_name || fast_prefix == Some(raw_stem) || template_stem == Some(raw_stem) {
        return None;
    }
    let (stem, strategy) = parse_style_filename(name)?;
    let strategy = strategy?;
    (stem == tag_name || fast_prefix == Some(stem) || template_stem == Some(stem))
        .then_some(strategy)
}

fn record_fast_style_candidate(
    prefix: &str,
    path: PathBuf,
    strategy: Option<CssStrategy>,
    selected: &mut Option<(PathBuf, Option<CssStrategy>)>,
) -> Result<()> {
    if let Some((first, first_strategy)) = selected {
        if first == &path {
            return Ok(());
        }
        // Preserve legacy FAST precedence when neither file specifies an override,
        // but fail whenever an explicit strategy override collides with another stylesheet.
        if first_strategy.is_some() || strategy.is_some() {
            return Err(conflicting_stylesheets(prefix, first, &path));
        }
        return Ok(());
    }
    *selected = Some((path, strategy));
    Ok(())
}

fn fast_style_prefix(template_path: &Path) -> Option<&str> {
    template_path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".template-webui.html"))
}

fn style_candidates_for_stem(
    parent: &Path,
    stem: &str,
    include_fast_styles: bool,
) -> Vec<(PathBuf, Option<CssStrategy>)> {
    let extra = usize::from(include_fast_styles);
    let mut candidates = Vec::with_capacity(extra + webui_protocol::COMPONENT_STYLE_SUFFIXES.len());
    if include_fast_styles {
        candidates.push((parent.join(format!("{stem}.styles.css")), None));
    }
    for (suffix, strategy) in webui_protocol::COMPONENT_STYLE_SUFFIXES {
        candidates.push((
            parent.join(format!("{stem}{suffix}")),
            strategy.map(CssStrategy::from),
        ));
    }
    candidates
}

fn fast_template_style_candidates(template_path: &Path) -> Vec<(PathBuf, Option<CssStrategy>)> {
    let Some(parent) = template_path.parent() else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    if let Some(stem) = template_path.file_stem().and_then(|value| value.to_str()) {
        candidates.extend(style_candidates_for_stem(parent, stem, false));
    }
    if let Some(prefix) = fast_style_prefix(template_path) {
        candidates.extend(style_candidates_for_stem(parent, prefix, true));
    }
    candidates
}

fn fast_template_candidates(
    root: &Path,
    module_path: &Path,
    declaration_name: &str,
) -> Vec<PathBuf> {
    let Some(module) = package_path(root, module_path) else {
        return Vec::new();
    };
    let parent = module.parent().unwrap_or(root);
    let module_stem = module.file_stem().and_then(|stem| stem.to_str());
    let declaration_stem = to_kebab_case(declaration_name);
    let mut candidates = Vec::with_capacity(5);
    for stem in module_stem
        .into_iter()
        .chain(std::iter::once(declaration_stem.as_str()))
    {
        push_template_candidate(&mut candidates, parent, stem);
    }

    // Some generated manifests expose a virtual public module path while the
    // package stores the implementation under a compact or base class noun.
    if !module.is_file() {
        let component_root = if parent == root {
            root
        } else {
            parent
                .parent()
                .filter(|candidate| candidate.starts_with(root))
                .unwrap_or(root)
        };
        push_nested_template_candidate(&mut candidates, component_root, declaration_stem.as_str());
        let compact_stem = declaration_stem.replace('-', "");
        push_nested_template_candidate(&mut candidates, component_root, &compact_stem);
        if let Some((_, suffix)) = declaration_stem.rsplit_once('-') {
            push_nested_template_candidate(&mut candidates, component_root, suffix);
        }
    }
    if !candidates.iter().any(|candidate| candidate.is_file()) {
        for directory in parent
            .ancestors()
            .skip(1)
            .take_while(|path| path.starts_with(root))
        {
            for stem in module_stem
                .into_iter()
                .chain(std::iter::once(declaration_stem.as_str()))
            {
                push_template_candidate(&mut candidates, directory, stem);
            }
        }
    }
    candidates
}

fn package_path(root: &Path, relative: &Path) -> Option<PathBuf> {
    if relative.is_absolute()
        || relative.components().any(|component| {
            matches!(
                component,
                Component::Prefix(_) | Component::RootDir | Component::ParentDir
            )
        })
    {
        return None;
    }
    Some(root.join(relative))
}

fn push_template_candidate(candidates: &mut Vec<PathBuf>, parent: &Path, stem: &str) {
    let candidate = parent.join(format!("{stem}.template-webui.html"));
    if !candidates.contains(&candidate) {
        candidates.push(candidate);
    }
}

fn push_nested_template_candidate(candidates: &mut Vec<PathBuf>, root: &Path, stem: &str) {
    push_template_candidate(candidates, &root.join(stem), stem);
}

fn resolve_fast_template(
    root: &Path,
    module_path: &Path,
    declaration_name: &str,
) -> Result<PathBuf> {
    for candidate in fast_template_candidates(root, module_path, declaration_name) {
        validate_package_asset_path(root, &candidate, "FAST component template")?;
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    bail!("no matching <component>.template-webui.html file found; raw .template.html assets are not used")
}

fn to_kebab_case(name: &str) -> String {
    let mut result = String::with_capacity(name.len() + 4);
    for (index, character) in name.chars().enumerate() {
        if character.is_ascii_uppercase() {
            if index != 0 {
                result.push('-');
            }
            result.push(character.to_ascii_lowercase());
        } else {
            result.push(character);
        }
    }
    result
}

#[cfg(test)]
mod tests;
