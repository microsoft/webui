// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use walkdir::{DirEntry, WalkDir};

use crate::npm::{read_required_file, validate_package_asset_path};
use crate::{
    conflicting_stylesheets, parse_style_filename, sibling_script, ComponentFile,
    ComponentFileSource, CssStrategy, DiscoveredComponent,
};

mod package;
pub(crate) use package::PackageCatalog;

pub(crate) fn template_tag(path: &Path) -> Option<&str> {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| stem.contains('-'))
}

fn templates<'a>(
    root: &'a Path,
    include: impl Fn(&Path) -> bool + 'a,
    package_root: Option<&'a Path>,
) -> impl Iterator<Item = Result<PathBuf>> + 'a {
    WalkDir::new(root)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| {
            entry.depth() == 0
                || (entry.file_name() != "node_modules"
                    && !entry.file_name().to_string_lossy().starts_with('.'))
        })
        .filter_map(move |entry| match entry {
            Err(error) => {
                Some(Err(error).with_context(|| format!("Cannot scan {}", root.display())))
            }
            Ok(entry) => template_entry(entry, &include, package_root).transpose(),
        })
}

fn template_entry(
    entry: DirEntry,
    include: &impl Fn(&Path) -> bool,
    package_root: Option<&Path>,
) -> Result<Option<PathBuf>> {
    let path = entry.path();
    let is_template = path.extension().is_some_and(|ext| ext == "html")
        && template_tag(path).is_some()
        && include(path);
    // WalkDir already supplies the non-following file type. Only links need
    // containment resolution; nested directory links are never traversed.
    if entry.file_type().is_symlink() {
        if let Some(root) = package_root {
            validate_catalog_link(path, root, include)?;
        }
        return Ok((is_template && path.is_file()).then(|| entry.into_path()));
    }
    Ok((is_template && entry.file_type().is_file()).then(|| entry.into_path()))
}

fn validate_catalog_link(path: &Path, root: &Path, include: &impl Fn(&Path) -> bool) -> Result<()> {
    let Some(extension) = path.extension().and_then(|value| value.to_str()) else {
        return Ok(());
    };
    if !matches!(extension, "html" | "css" | "ts" | "js") {
        return Ok(());
    }
    let template = catalog_template_for_asset(path);
    if template_tag(&template).is_some()
        && include(&template)
        && (extension == "html" || template.is_file())
    {
        validate_package_asset_path(root, path, "component catalog asset")?;
    }
    Ok(())
}

/// Map a component asset path (including `<tag>.<strategy>.css`) to its sibling `<tag>.html`.
fn catalog_template_for_asset(path: &Path) -> PathBuf {
    if let Some(name) = path.file_name().and_then(|value| value.to_str()) {
        for suffix in [".link.css", ".style.css", ".module.css"] {
            if let Some(stem) = name.strip_suffix(suffix) {
                let mut html_name = String::with_capacity(stem.len() + ".html".len());
                html_name.push_str(stem);
                html_name.push_str(".html");
                return path.with_file_name(html_name);
            }
        }
    }
    path.with_extension("html")
}

type CatalogStyleEntry = std::result::Result<(PathBuf, Option<CssStrategy>), (PathBuf, PathBuf)>;

struct ScannedCatalog {
    templates: Vec<PathBuf>,
    styles: HashMap<(PathBuf, String), CatalogStyleEntry>,
}

fn scan_catalog(
    root: &Path,
    include: impl Fn(&Path) -> bool,
    package_root: Option<&Path>,
) -> Result<ScannedCatalog> {
    let mut templates = Vec::new();
    let mut styles: HashMap<(PathBuf, String), CatalogStyleEntry> = HashMap::new();
    for entry in WalkDir::new(root)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| {
            entry.depth() == 0
                || (entry.file_name() != "node_modules"
                    && !entry.file_name().to_string_lossy().starts_with('.'))
        })
    {
        let entry = entry.with_context(|| format!("Cannot scan {}", root.display()))?;
        let path = entry.path();
        let is_symlink = entry.file_type().is_symlink();
        if is_symlink {
            if let Some(pkg_root) = package_root {
                validate_catalog_link(path, pkg_root, &include)?;
            }
            if !path.is_file() {
                continue;
            }
        } else if !entry.file_type().is_file() {
            continue;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if ext == "html" {
            if template_tag(path).is_some() && include(path) {
                templates.push(entry.into_path());
            }
        } else if ext == "css" {
            if let Some((stem, strategy)) = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(parse_style_filename)
            {
                let parent = path.parent().unwrap_or_else(|| Path::new("")).to_path_buf();
                let key = (parent, stem.to_string());
                match styles.entry(key) {
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(Ok((entry.into_path(), strategy)));
                    }
                    std::collections::hash_map::Entry::Occupied(mut slot) => {
                        if let Ok((first, _)) = slot.get() {
                            let first = first.clone();
                            let _ = slot.insert(Err((first, entry.into_path())));
                        }
                    }
                }
            }
        }
    }
    Ok(ScannedCatalog { templates, styles })
}

fn lookup_scanned_style<'a>(
    styles: &'a HashMap<(PathBuf, String), CatalogStyleEntry>,
    template: &Path,
) -> Result<Option<(&'a Path, Option<CssStrategy>)>> {
    let Some(stem) = template.file_stem().and_then(|value| value.to_str()) else {
        return Ok(None);
    };
    let parent = template
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .to_path_buf();
    match styles.get(&(parent, stem.to_string())) {
        Some(Ok((path, strategy))) => Ok(Some((path.as_path(), *strategy))),
        Some(Err((first, second))) => Err(conflicting_stylesheets(stem, first, second)),
        None => Ok(None),
    }
}

fn prepare_components(
    root: &Path,
    include: impl Fn(&Path) -> bool,
    package_root: &Arc<Path>,
    components: &mut Vec<ComponentFileSource>,
) -> Result<()> {
    let scanned = scan_catalog(root, include, Some(package_root))?;
    let mut sibling = PathBuf::new();
    for template in scanned.templates {
        let (css, css_strategy) = match lookup_scanned_style(&scanned.styles, &template)? {
            Some((css_path, strategy)) => (
                Some(ComponentFile::new(Arc::clone(package_root), css_path)?),
                strategy,
            ),
            None => (None, None),
        };
        let tag_name = template_tag(&template)
            .context("Component template has no valid tag name")?
            .to_string();
        sibling.clear();
        sibling.push(&template);
        let script_path = sibling_script(&mut sibling, Some(package_root))?;
        components.push(ComponentFileSource {
            tag_name,
            css,
            css_strategy,
            is_client_owned: script_path.is_some(),
            script_path,
            html: ComponentFile::new(Arc::clone(package_root), &template)?,
        });
    }
    Ok(())
}

fn has_templates_matching(
    root: &Path,
    include: impl Fn(&Path) -> bool,
    package_root: &Path,
) -> Result<bool> {
    templates(root, include, Some(package_root))
        .next()
        .transpose()
        .map(|template| template.is_some())
}

pub(crate) fn discover(source: &str, root: &Path) -> Result<Vec<DiscoveredComponent>> {
    let mut components = Vec::new();
    append_components(source, root, |_| true, None, &mut components)?;
    Ok(components)
}

fn append_components(
    source: &str,
    root: &Path,
    include: impl Fn(&Path) -> bool,
    package_root: Option<&Path>,
    components: &mut Vec<DiscoveredComponent>,
) -> Result<()> {
    let scanned = scan_catalog(root, include, package_root)?;
    let mut sibling = PathBuf::new();
    for template in scanned.templates {
        let tag_name = template
            .file_stem()
            .and_then(|stem| stem.to_str())
            .context("Component template has no valid tag name")?;
        let html_content = read_required_file(&template, "component template")?;
        let (css_content, css_strategy) = match lookup_scanned_style(&scanned.styles, &template)? {
            Some((css_path, strategy)) => (
                Some(read_required_file(css_path, "component styles")?),
                strategy,
            ),
            None => (None, None),
        };
        sibling.clear();
        sibling.push(&template);
        let script_path = sibling_script(&mut sibling, package_root)?;
        components.push(DiscoveredComponent {
            tag_name: tag_name.to_string(),
            html_content,
            css_content,
            css_strategy,
            is_client_owned: script_path.is_some(),
            script_path,
            source: source.to_string(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::{CacheKey, DiscoveryCache};
    use crate::{prepared, ComponentFileSource};
    use std::fs;

    #[test]
    fn package_wide_catalog_ownership_cache_is_not_reused() -> Result<()> {
        let root = tempfile::tempdir()?;
        let package = root.path().join("node_modules/fixture-catalog");
        let component = package.join("components/test-text");
        fs::create_dir_all(&component)?;
        fs::write(component.join("test-text.html"), "<span>Static</span>")?;
        fs::write(
            package.join("package.json"),
            r#"{"exports":{"./button.js":"./dist/button.js"}}"#,
        )?;
        let package = package.canonicalize()?;
        let package_json = package.join("package.json");
        let inputs = vec![ComponentFileSource {
            tag_name: "test-text".to_string(),
            html: ComponentFile {
                package_root: package.as_path().into(),
                path: package.join("components/test-text/test-text.html"),
            },
            css: None,
            css_strategy: None,
            is_client_owned: true,
            script_path: Some(component.join("test-text.ts")),
        }];
        let loaded = prepared::load(
            "fixture-catalog",
            &fs::read_to_string(&package_json)?,
            inputs,
        )?;
        let cache = DiscoveryCache::open()?;
        for namespace in ["webui", "webui-v2"] {
            cache.put(
                &CacheKey {
                    namespace,
                    source: "fixture-catalog",
                    package_json: &package_json,
                },
                &loaded,
            )?;
        }

        let result = crate::discover_source("fixture-catalog", root.path())?;
        assert_eq!(result.components.len(), 1);
        assert!(!result.components[0].is_client_owned);
        assert!(result.components[0].script_path.is_none());
        Ok(())
    }

    #[test]
    fn package_catalog_records_the_sibling_module_inside_the_package() -> Result<()> {
        let root = tempfile::tempdir()?;
        let package = root.path().join("node_modules/fixture-scripted");
        let component = package.join("components/test-dialog");
        fs::create_dir_all(&component)?;
        fs::write(component.join("test-dialog.html"), "<dialog></dialog>")?;
        fs::write(component.join("test-dialog.js"), "export {};")?;
        fs::write(
            package.join("package.json"),
            r#"{"name":"fixture-scripted"}"#,
        )?;
        let expected = |extension: &str| -> Result<Option<std::path::PathBuf>> {
            // Join component-wise: canonical Windows paths are verbatim, where
            // `/` is not a separator.
            let path = package
                .canonicalize()?
                .join("components")
                .join("test-dialog")
                .join("test-dialog")
                .with_extension(extension);
            Ok(Some(path))
        };

        let first = crate::discover_source("fixture-scripted", root.path())?;
        assert!(first.components[0].is_client_owned);
        assert_eq!(first.components[0].script_path, expected("js")?);
        // A cached result keeps the path, and a new sibling invalidates it.
        let cached = crate::discover_source("fixture-scripted", root.path())?;
        assert_eq!(cached.components[0].script_path, expected("js")?);
        fs::write(component.join("test-dialog.ts"), "export {};")?;
        let preferred = crate::discover_source("fixture-scripted", root.path())?;
        assert_eq!(preferred.components[0].script_path, expected("ts")?);
        Ok(())
    }
}
