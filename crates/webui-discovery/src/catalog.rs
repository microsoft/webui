// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use walkdir::{DirEntry, WalkDir};

use crate::npm::{read_required_file, validate_package_asset_path};
use crate::{
    ambiguous_stylesheet, conflicting_stylesheets, parse_style_filename, sibling_script,
    ComponentFile, ComponentFileSource, CssStrategy, DiscoveredComponent,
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

/// Map a component asset path (including `<tag>.<strategy>.css`) to its sibling `<tag>.html`,
/// preferring an exact `<raw-stem>.html` match over stripping a delivery suffix.
fn catalog_template_for_asset(path: &Path) -> PathBuf {
    let exact = path.with_extension("html");
    if exact.is_file() {
        return exact;
    }
    if let Some((stem, Some(_))) = path
        .file_name()
        .and_then(|value| value.to_str())
        .and_then(parse_style_filename)
    {
        let mut html_name = String::with_capacity(stem.len() + ".html".len());
        html_name.push_str(stem);
        html_name.push_str(".html");
        return path.with_file_name(html_name);
    }
    exact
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
    let mut template_stems: HashSet<(PathBuf, String)> = HashSet::new();
    let mut css_files = Vec::new();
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
            if let Some(tag) = template_tag(path).filter(|_| include(path)) {
                let parent = path.parent().unwrap_or_else(|| Path::new("")).to_path_buf();
                template_stems.insert((parent, tag.to_string()));
                templates.push(entry.into_path());
            }
        } else if ext == "css" {
            css_files.push(entry.into_path());
        }
    }
    let styles = resolve_catalog_styles(&template_stems, css_files)?;
    Ok(ScannedCatalog { templates, styles })
}

fn resolve_catalog_styles(
    template_stems: &HashSet<(PathBuf, String)>,
    css_files: Vec<PathBuf>,
) -> Result<HashMap<(PathBuf, String), CatalogStyleEntry>> {
    let mut styles: HashMap<(PathBuf, String), CatalogStyleEntry> = HashMap::new();
    for css_path in css_files {
        let Some(name) = css_path.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        let Some(raw_stem) = name.strip_suffix(".css").filter(|stem| !stem.is_empty()) else {
            continue;
        };
        let parent = css_path
            .parent()
            .unwrap_or_else(|| Path::new(""))
            .to_path_buf();
        let exact_key = (parent.clone(), raw_stem.to_string());
        let exact_matches = template_stems.contains(&exact_key);
        let override_match = parse_style_filename(name)
            .and_then(|(stem, strategy)| strategy.map(|s| (stem, s)))
            .and_then(|(stem, strategy)| {
                let key = (parent.clone(), stem.to_string());
                template_stems
                    .contains(&key)
                    .then_some((key, stem, strategy))
            });
        let (owner_key, strategy) = match (exact_matches, override_match) {
            (true, Some((_, override_stem, _))) => {
                return Err(ambiguous_stylesheet(&css_path, raw_stem, override_stem));
            }
            (true, None) => (exact_key, None),
            (false, Some((key, _, strategy))) => (key, Some(strategy)),
            (false, None) => continue,
        };
        match styles.entry(owner_key) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(Ok((css_path, strategy)));
            }
            std::collections::hash_map::Entry::Occupied(mut slot) => {
                if let Ok((first, _)) = slot.get() {
                    let first = first.clone();
                    let _ = slot.insert(Err((first, css_path)));
                }
            }
        }
    }
    Ok(styles)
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

    #[test]
    fn local_catalog_handles_strategy_filenames_prefix_siblings_and_auxiliary_css() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path();

        // Component names ending in -link / -style / -module and prefix-similar siblings
        fs::write(dir.join("nav-link.html"), "<a>Link</a>")?;
        fs::write(dir.join("nav-link.css"), "a { color: blue; }")?;
        fs::write(dir.join("nav-link-icon.html"), "<span>Icon</span>")?;
        fs::write(dir.join("nav-link-icon.link.css"), "span { color: teal; }")?;

        fs::write(dir.join("my-style.html"), "<p>Style</p>")?;
        fs::write(dir.join("my-style.css"), "p { color: green; }")?;
        fs::write(dir.join("app-module.html"), "<p>Mod</p>")?;
        fs::write(dir.join("app-module.module.css"), "p { color: purple; }")?;

        // Prefix-similar siblings in the same directory
        fs::write(dir.join("my-card.html"), "<div>Card</div>")?;
        fs::write(dir.join("my-card.css"), ".card { color: red; }")?;
        fs::write(dir.join("my-card-header.html"), "<header>H</header>")?;
        fs::write(
            dir.join("my-card-header.style.css"),
            "header { margin: 0; }",
        )?;

        // Auxiliary, chained-suffix, dotfile, directory-named, and orphan conflicting CSS
        fs::write(dir.join("my-card.tokens.css"), ":root { --a: 1; }")?;
        fs::write(dir.join("my-card.inline.css"), ".nope {}")?;
        fs::write(dir.join("my-card.link.style.css"), ".nope {}")?;
        fs::write(dir.join(".style.css"), ".dot {}")?;
        fs::create_dir(dir.join("my-card.style.css"))?;
        fs::write(dir.join("orphan-card.link.css"), ".a {}")?;
        fs::write(dir.join("orphan-card.style.css"), ".b {}")?;

        // Component with only auxiliary / invalid-suffix / uppercase-suffix / dir-named CSS gets no stylesheet
        fs::write(dir.join("bare-card.html"), "<div>Bare</div>")?;
        fs::write(dir.join("bare-card.inline.css"), ".ignored {}")?;
        fs::write(dir.join("bare-card.link.style.css"), ".ignored {}")?;
        fs::write(dir.join("bare-card.Style.css"), ".ignored {}")?;
        fs::create_dir(dir.join("bare-card.link.css"))?;

        // Same stem in a different subdirectory does not conflict with root my-card.css
        let nested = dir.join("nested");
        fs::create_dir(&nested)?;
        fs::write(nested.join("my-card.style.css"), ".nested {}")?;

        let discovered = discover("local", dir)?;
        let by_tag: HashMap<&str, &DiscoveredComponent> = discovered
            .iter()
            .map(|c| (c.tag_name.as_str(), c))
            .collect();

        assert_eq!(by_tag["nav-link"].css_strategy, None);
        assert_eq!(
            by_tag["nav-link"].css_content.as_deref(),
            Some("a { color: blue; }")
        );
        assert_eq!(
            by_tag["nav-link-icon"].css_strategy,
            Some(CssStrategy::Link)
        );
        assert_eq!(by_tag["my-style"].css_strategy, None);
        assert_eq!(by_tag["app-module"].css_strategy, Some(CssStrategy::Module));
        assert_eq!(by_tag["my-card"].css_strategy, None);
        assert_eq!(
            by_tag["my-card"].css_content.as_deref(),
            Some(".card { color: red; }")
        );
        assert_eq!(
            by_tag["my-card-header"].css_strategy,
            Some(CssStrategy::Style)
        );
        assert_eq!(by_tag["bare-card"].css_content, None);
        assert_eq!(by_tag["bare-card"].css_strategy, None);
        Ok(())
    }

    #[test]
    fn local_catalog_rejects_every_conflicting_stylesheet_combination() -> Result<()> {
        let combinations: &[&[&str]] = &[
            &["my-card.css", "my-card.link.css"],
            &["my-card.css", "my-card.style.css"],
            &["my-card.css", "my-card.module.css"],
            &["my-card.link.css", "my-card.style.css"],
            &["my-card.link.css", "my-card.module.css"],
            &["my-card.style.css", "my-card.module.css"],
            &["my-card.css", "my-card.link.css", "my-card.style.css"],
        ];

        for files in combinations {
            let root = tempfile::tempdir()?;
            fs::write(root.path().join("my-card.html"), "<p>Card</p>")?;
            for name in *files {
                fs::write(root.path().join(name), ".card { color: red; }")?;
            }
            let err = discover("local", root.path())
                .expect_err(&format!("expected conflict for {files:?}"));
            let msg = err.to_string();
            assert!(
                msg.contains("my-card")
                    && msg.contains("multiple stylesheet files")
                    && msg.contains("help:"),
                "unexpected error for {files:?}: {msg}"
            );
            assert!(
                msg.contains(files[0]) && msg.contains(files[1]),
                "error should name the deterministic first two files for {files:?}: {msg}"
            );
        }
        Ok(())
    }

    #[test]
    fn exact_template_stem_takes_precedence_and_dual_owner_ambiguity_fails() -> Result<()> {
        let exact_only = tempfile::tempdir()?;
        fs::write(exact_only.path().join("my-card.style.html"), "<p>Card</p>")?;
        fs::write(
            exact_only.path().join("my-card.style.css"),
            ".card { color: red; }",
        )?;
        let discovered = discover("local", exact_only.path())?;
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].tag_name, "my-card.style");
        assert_eq!(discovered[0].css_strategy, None);
        assert_eq!(
            discovered[0].css_content.as_deref(),
            Some(".card { color: red; }")
        );

        let ambiguous = tempfile::tempdir()?;
        fs::write(ambiguous.path().join("my-card.html"), "<p>Base</p>")?;
        fs::write(ambiguous.path().join("my-card.style.html"), "<p>Styled</p>")?;
        fs::write(
            ambiguous.path().join("my-card.style.css"),
            ".card { color: red; }",
        )?;
        let err = discover("local", ambiguous.path())
            .expect_err("expected dual-owner stylesheet to fail");
        let msg = err.to_string();
        assert!(
            msg.contains("my-card.style.css") && msg.contains("ambiguous"),
            "unexpected error: {msg}"
        );
        Ok(())
    }

    #[test]
    fn package_catalog_cache_invalidates_when_stylesheet_strategy_suffix_changes() -> Result<()> {
        let root = tempfile::tempdir()?;
        let package = root.path().join("node_modules/fixture-css-rename");
        let component = package.join("components/test-card");
        fs::create_dir_all(&component)?;
        fs::write(
            package.join("package.json"),
            r#"{"name":"fixture-css-rename"}"#,
        )?;
        fs::write(component.join("test-card.html"), "<p>Card</p>")?;
        fs::write(component.join("test-card.css"), "p { color: red; }")?;

        let first = crate::discover_source("fixture-css-rename", root.path())?;
        assert_eq!(first.components[0].css_strategy, None);

        fs::rename(
            component.join("test-card.css"),
            component.join("test-card.style.css"),
        )?;
        let renamed = crate::discover_source("fixture-css-rename", root.path())?;
        assert_eq!(renamed.components[0].css_strategy, Some(CssStrategy::Style));

        fs::rename(
            component.join("test-card.style.css"),
            component.join("test-card.link.css"),
        )?;
        let relinked = crate::discover_source("fixture-css-rename", root.path())?;
        assert_eq!(relinked.components[0].css_strategy, Some(CssStrategy::Link));

        fs::write(component.join("test-card.module.css"), "p { color: blue; }")?;
        let conflict = crate::discover_source("fixture-css-rename", root.path())
            .expect_err("conflicting package stylesheets must fail");
        let message = format!("{conflict:#}");
        assert!(
            message.contains("multiple stylesheet files"),
            "unexpected error: {message}"
        );
        Ok(())
    }

    #[test]
    fn catalog_template_for_asset_maps_strategy_stylesheets_to_html_sibling() {
        assert_eq!(
            catalog_template_for_asset(Path::new("cat/my-card.link.css")),
            PathBuf::from("cat/my-card.html")
        );
        assert_eq!(
            catalog_template_for_asset(Path::new("cat/my-card.style.css")),
            PathBuf::from("cat/my-card.html")
        );
        assert_eq!(
            catalog_template_for_asset(Path::new("cat/my-card.module.css")),
            PathBuf::from("cat/my-card.html")
        );
        assert_eq!(
            catalog_template_for_asset(Path::new("cat/nav-link.css")),
            PathBuf::from("cat/nav-link.html")
        );
        assert_eq!(
            catalog_template_for_asset(Path::new("cat/my-card.tokens.css")),
            PathBuf::from("cat/my-card.tokens.html")
        );
        assert_eq!(
            catalog_template_for_asset(Path::new("cat/.link.css")),
            PathBuf::from("cat/.link.html")
        );
    }
}
