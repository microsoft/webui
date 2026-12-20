// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! External component discovery for the WebUI framework.
//!
//! Discovers components from npm packages and local filesystem paths.
//! Returns [`DiscoveredComponent`] structs that callers can register
//! into their component registry.
//!
//! This crate has no dependency on `webui-parser` — it is pure discovery
//! logic reusable by CLI, FFI, and other host integrations.

mod cache;
mod catalog;
mod npm;
mod plugin;
mod prepared;

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

pub use npm::{PackageContext, ResolvedPackageRoots};
pub use plugin::{DiscoveryPlugin, FastDiscoveryPlugin, WebUIDiscoveryPlugin};
pub use prepared::{ComponentFile, ComponentFileSource, PreparedPackage};

/// Per-component CSS delivery strategy override encoded in a stylesheet
/// filename (`<component-name>.link.css`, `<component-name>.style.css`, or
/// `<component-name>.module.css`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CssStrategy {
    /// Deliver component CSS as an external `<link rel="stylesheet">`.
    Link,
    /// Deliver component CSS as an inline `<style>` block.
    Style,
    /// Deliver component CSS as a constructable CSS module (`importmap`).
    Module,
}

impl From<webui_protocol::CssStrategy> for CssStrategy {
    fn from(strategy: webui_protocol::CssStrategy) -> Self {
        match strategy {
            webui_protocol::CssStrategy::Link => Self::Link,
            webui_protocol::CssStrategy::Style => Self::Style,
            webui_protocol::CssStrategy::Module => Self::Module,
        }
    }
}

/// Parse a stylesheet filename into `(component_stem, css_strategy_override)`.
pub(crate) fn parse_style_filename(name: &str) -> Option<(&str, Option<CssStrategy>)> {
    webui_protocol::parse_component_style_filename(name)
        .map(|(stem, strategy)| (stem, strategy.map(CssStrategy::from)))
}

/// A component discovered from an external source, ready for registration.
#[derive(Debug, Clone)]
pub struct DiscoveredComponent {
    /// The custom element tag name (e.g., "reactive-button")
    pub tag_name: String,
    /// The HTML template content
    pub html_content: String,
    /// The CSS content, if any
    pub css_content: Option<String>,
    /// Per-component CSS delivery strategy override inferred from
    /// `<component-name>.<strategy>.css`, or `None` to inherit the build default.
    pub css_strategy: Option<CssStrategy>,
    /// Whether authored browser code owns this custom element tag.
    pub is_client_owned: bool,
    /// The authored module that defines the custom element, when discovery
    /// found one: the template's `.ts` sibling, else its `.js` sibling.
    ///
    /// `None` for scriptless components and for components whose ownership
    /// comes from other evidence, such as package metadata.
    pub script_path: Option<PathBuf>,
    /// The original source identifier (for display/diagnostics)
    pub source: String,
}

/// Result of discovering components from a single source.
#[derive(Debug)]
pub struct DiscoveryResult {
    /// The original source string
    pub source: String,
    /// The discovered components
    pub components: Vec<DiscoveredComponent>,
}

/// Classification of a `--components` source string.
enum ComponentSource {
    /// npm package (scoped like `@scope` or unscoped like `my-widget`)
    NpmPackage(String),
    /// Local filesystem path
    Path(PathBuf),
}

/// Classify a source string as either an npm package or a local path.
///
/// - Starts with `.`, `/`, `\`, or contains a drive letter (Windows) → path
/// - Everything else → npm package
fn classify_source(source: &str) -> ComponentSource {
    if is_local_source(source) {
        ComponentSource::Path(PathBuf::from(source))
    } else {
        ComponentSource::NpmPackage(source.to_string())
    }
}

/// Returns `true` when a `--components` source string denotes a local
/// filesystem path rather than an npm package name or scope.
///
/// A source is a local path when it starts with `.`, `/`, `\`, or a Windows
/// drive letter (e.g. `C:\...`). Everything else — bare names like
/// `my-widget` and scopes like `@scope` / `@scope/pkg` — is an npm package.
///
/// This is the single source of truth for the classification; callers that
/// pre-resolve sources before handing them to [`discover_source`] (such as
/// `webui-press`, which must resolve local paths against its own working
/// directory while leaving npm names bare) should use it instead of
/// re-implementing the check.
#[must_use]
pub fn is_local_source(source: &str) -> bool {
    source.starts_with('.')
        || source.starts_with('/')
        || source.starts_with('\\')
        || (cfg!(windows) && source.len() >= 2 && source.as_bytes()[1] == b':')
}

/// Discover components from a single source and register them into a component registry.
///
/// Returns a [`DiscoveryResult`] with the discovered components.
pub fn discover_source(source: &str, search_dir: &Path) -> Result<DiscoveryResult> {
    discover_source_with_plugin(source, search_dir, &WebUIDiscoveryPlugin::new())
}

/// Discover components from a source using the selected package layout.
///
/// # Errors
///
/// Returns an error when the source cannot be resolved or the plugin rejects
/// its component layout.
pub fn discover_source_with_plugin(
    source: &str,
    search_dir: &Path,
    plugin: &dyn DiscoveryPlugin,
) -> Result<DiscoveryResult> {
    let mut cache = cache::DiscoveryCache::open()?;

    let components = match classify_source(source) {
        ComponentSource::NpmPackage(ref name) => {
            npm::resolve(name, search_dir, plugin, &mut cache)?
        }
        ComponentSource::Path(ref path) => {
            let resolved = if path.is_relative() {
                search_dir.join(path)
            } else {
                path.clone()
            };
            let resolved = resolved
                .canonicalize()
                .with_context(|| format!("Component path not found: {}", path.display()))?;
            plugin.discover_local(&resolved)?
        }
    };

    Ok(DiscoveryResult {
        source: source.to_string(),
        components,
    })
}

#[cold]
#[inline(never)]
pub(crate) fn conflicting_stylesheets(stem: &str, first: &Path, second: &Path) -> anyhow::Error {
    let first_name = first
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    let second_name = second
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    anyhow::anyhow!(
        "{}",
        webui_protocol::conflicting_component_stylesheets_message(stem, first_name, second_name)
    )
}

#[cold]
#[inline(never)]
pub(crate) fn ambiguous_stylesheet(
    css: &Path,
    exact_stem: &str,
    override_stem: &str,
) -> anyhow::Error {
    let css_name = css
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    anyhow::anyhow!(
        "{}",
        webui_protocol::ambiguous_component_stylesheet_message(css_name, exact_stem, override_stem)
    )
}

/// Return a component's authored sibling module, preferring `.ts` over `.js`.
///
/// `candidate` is a scratch buffer holding the template path; its extension
/// is replaced while probing.
///
/// Use `try_exists()` rather than `exists()`: `exists()` converts metadata
/// errors into `false`, which could silently classify an inaccessible authored
/// component as scriptless and bypass projection-manifest coverage.
pub(crate) fn sibling_script(
    candidate: &mut PathBuf,
    package_root: Option<&Path>,
) -> Result<Option<PathBuf>> {
    for ext in ["ts", "js"] {
        candidate.set_extension(ext);
        let exists = if let Some(root) = package_root {
            npm::package_asset_metadata(root, candidate)?.is_some()
        } else {
            candidate.try_exists().with_context(|| {
                format!(
                    "Failed to inspect component script: {}",
                    candidate.display()
                )
            })?
        };
        if exists {
            return Ok(Some(candidate.clone()));
        }
    }
    Ok(None)
}

/// Collect the resolved local paths from source strings for file watching.
pub fn collect_watch_paths(sources: &[String], search_dir: &Path) -> Vec<PathBuf> {
    sources
        .iter()
        .filter_map(|source| {
            if let ComponentSource::Path(ref path) = classify_source(source) {
                let resolved = if path.is_relative() {
                    search_dir.join(path)
                } else {
                    path.clone()
                };
                resolved.canonicalize().ok()
            } else {
                None
            }
        })
        .collect()
}

/// Resolve an npm `--components` source (`pkg`, `@scope/pkg`, `@scope`, or
/// `@scope/*`) to its canonical package roots, validated WebUI catalog
/// directories, and parsed `package.json` manifests.
///
/// Scope sources include only member packages that declare WebUI templates,
/// matching [`WebUIDiscoveryPlugin`].
///
/// # Errors
///
/// Returns an error when the source is invalid, cannot be found in
/// `node_modules`, or has invalid package metadata.
pub fn resolve_npm_package_roots(
    source: &str,
    search_dir: &Path,
) -> Result<Vec<ResolvedPackageRoots>> {
    npm::resolve_package_roots(source, search_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn test_classify_windows_drive_path() {
        assert!(matches!(
            classify_source("C:\\components"),
            ComponentSource::Path(_)
        ));
    }

    #[test]
    fn test_resolve_npm_package_roots_filters_scope_members_to_webui_packages() {
        let root = tempfile::tempdir().expect("tempdir");
        let ui_pkg = root.path().join("node_modules/@fixture/ui");
        let util_pkg = root.path().join("node_modules/@fixture/util");
        std::fs::create_dir_all(ui_pkg.join("components/ui-card")).expect("create ui dir");
        std::fs::create_dir_all(&util_pkg).expect("create util dir");
        std::fs::write(ui_pkg.join("package.json"), r#"{"name":"@fixture/ui"}"#).expect("write");
        std::fs::write(
            ui_pkg.join("components/ui-card/ui-card.html"),
            "<div>card</div>",
        )
        .expect("write");
        std::fs::write(util_pkg.join("package.json"), r#"{"name":"@fixture/util"}"#)
            .expect("write");

        let single = resolve_npm_package_roots("@fixture/ui", root.path()).expect("resolve single");
        assert_eq!(single.len(), 1);
        assert_eq!(
            single[0].package_root,
            ui_pkg.canonicalize().expect("canonical ui")
        );
        assert_eq!(single[0].catalog_roots.len(), 1);

        let scoped = resolve_npm_package_roots("@fixture/*", root.path()).expect("resolve scope");
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0].package_root, single[0].package_root);
    }

    #[test]
    fn test_is_local_source() {
        // Local paths
        assert!(is_local_source("./libs/shared"));
        assert!(is_local_source("../components"));
        assert!(is_local_source("/absolute/path"));
        assert!(is_local_source("\\unc\\path"));
        // npm packages / scopes
        assert!(!is_local_source("my-widget"));
        assert!(!is_local_source("@reactive-ui"));
        assert!(!is_local_source("@scope/button"));
    }

    #[test]
    fn test_discover_from_path_preserves_script_ownership() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("plain-card.html"), "<p>{{title}}</p>").unwrap();
        std::fs::write(
            tmp.path().join("interactive-card.html"),
            "<button>go</button>",
        )
        .unwrap();
        std::fs::write(tmp.path().join("interactive-card.ts"), "export {};").unwrap();

        let components = WebUIDiscoveryPlugin::new()
            .discover_local(tmp.path())
            .unwrap();
        let plain = components
            .iter()
            .find(|component| component.tag_name == "plain-card")
            .unwrap();
        let interactive = components
            .iter()
            .find(|component| component.tag_name == "interactive-card")
            .unwrap();

        assert!(!plain.is_client_owned);
        assert!(plain.script_path.is_none());
        assert!(interactive.is_client_owned);
        assert_eq!(
            interactive.script_path.as_deref(),
            Some(tmp.path().join("interactive-card.ts").as_path())
        );
    }

    #[test]
    fn local_discovery_records_the_sibling_module_and_prefers_typescript() {
        let tmp = tempfile::TempDir::new().unwrap();
        let folder = tmp.path().join("settings-panel");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("settings-panel.html"), "<p>Settings</p>").unwrap();
        std::fs::write(folder.join("settings-panel.js"), "export {};").unwrap();

        let script = |plugin: &dyn DiscoveryPlugin| {
            plugin.discover_local(tmp.path()).unwrap()[0]
                .script_path
                .clone()
        };
        let plugins: [&dyn DiscoveryPlugin; 2] =
            [&WebUIDiscoveryPlugin::new(), &FastDiscoveryPlugin::new()];
        for plugin in plugins {
            assert_eq!(script(plugin), Some(folder.join("settings-panel.js")));
        }
        std::fs::write(folder.join("settings-panel.ts"), "export {};").unwrap();
        for plugin in plugins {
            assert_eq!(script(plugin), Some(folder.join("settings-panel.ts")));
        }
    }

    #[test]
    fn parse_style_filename_handles_valid_overrides_and_edge_cases() {
        // Plain and valid strategy overrides
        assert_eq!(parse_style_filename("my-card.css"), Some(("my-card", None)));
        assert_eq!(
            parse_style_filename("my-card.link.css"),
            Some(("my-card", Some(CssStrategy::Link)))
        );
        assert_eq!(
            parse_style_filename("my-card.style.css"),
            Some(("my-card", Some(CssStrategy::Style)))
        );
        assert_eq!(
            parse_style_filename("my-card.module.css"),
            Some(("my-card", Some(CssStrategy::Module)))
        );

        // Component names ending with or containing strategy words (-link/-style/-module)
        assert_eq!(
            parse_style_filename("nav-link.css"),
            Some(("nav-link", None))
        );
        assert_eq!(
            parse_style_filename("nav-link.link.css"),
            Some(("nav-link", Some(CssStrategy::Link)))
        );
        assert_eq!(
            parse_style_filename("nav-link.style.css"),
            Some(("nav-link", Some(CssStrategy::Style)))
        );
        assert_eq!(
            parse_style_filename("my-style.css"),
            Some(("my-style", None))
        );
        assert_eq!(
            parse_style_filename("my-style.style.css"),
            Some(("my-style", Some(CssStrategy::Style)))
        );
        assert_eq!(
            parse_style_filename("app-module.css"),
            Some(("app-module", None))
        );
        assert_eq!(
            parse_style_filename("app-module.module.css"),
            Some(("app-module", Some(CssStrategy::Module)))
        );
        assert_eq!(
            parse_style_filename("style-card.link.css"),
            Some(("style-card", Some(CssStrategy::Link)))
        );
        assert_eq!(
            parse_style_filename("link-preview.module.css"),
            Some(("link-preview", Some(CssStrategy::Module)))
        );

        // Bare strategy names without a leading dot are plain stems, not overrides
        assert_eq!(parse_style_filename("link.css"), Some(("link", None)));
        assert_eq!(parse_style_filename("style.css"), Some(("style", None)));
        assert_eq!(parse_style_filename("module.css"), Some(("module", None)));

        // Empty-stem dotfiles are rejected
        for dotfile in [".css", ".link.css", ".style.css", ".module.css"] {
            assert_eq!(
                parse_style_filename(dotfile),
                None,
                "expected None for {dotfile}"
            );
        }

        // Unknown / misspelled dotted suffixes do not produce an override or match "my-card"
        for auxiliary in [
            "my-card.inline.css",
            "my-card.styles.css",
            "my-card.links.css",
            "my-card.tokens.css",
            "my-card.Style.css",
            "my-card.LINK.css",
            "my-card.Module.css",
        ] {
            let parsed = parse_style_filename(auxiliary);
            assert!(
                matches!(parsed, Some((stem, None)) if stem != "my-card"),
                "unexpected parse for {auxiliary}: {parsed:?}"
            );
        }

        // Chained strategy suffixes never match the base component stem "my-card"
        assert_eq!(
            parse_style_filename("my-card.link.style.css"),
            Some(("my-card.link", Some(CssStrategy::Style)))
        );
        assert_eq!(
            parse_style_filename("my-card.style.link.css"),
            Some(("my-card.style", Some(CssStrategy::Link)))
        );

        // Non-.css extensions, uppercase .CSS, and empty strings are rejected
        for non_css in [
            "",
            "my-card",
            "my-card.html",
            "my-card.CSS",
            "my-card.style.CSS",
            "my-card.style.css.bak",
            "my-card.style.scss",
        ] {
            assert_eq!(
                parse_style_filename(non_css),
                None,
                "expected None for {non_css}"
            );
        }
    }
}
