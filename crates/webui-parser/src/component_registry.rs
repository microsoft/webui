// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Component registry for WebUI framework.
//!
//! This module manages the registry of web components used in the application.

use crate::component_policy::{
    parse_component_render_policy, validate_policy_client_ownership, ComponentRenderPolicy,
};
use crate::plugin::{ComponentSource, ComponentSourceTransform, TransformedComponentSource};
use crate::{CssFallbackChain, CssParser, CssStrategy, LegalComments, ParserError, Result};
use std::collections::{HashMap, HashSet};
#[cfg(feature = "fs")]
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(feature = "fs")]
use walkdir::WalkDir;

struct ProcessedCss {
    content: String,
    diagnostic_source: Option<String>,
    definitions: Vec<String>,
    requirements: Vec<CssFallbackChain>,
    offsets: Vec<usize>,
}

/// Represents a web component in the registry.
///
/// ```
/// use webui_parser::Component;
///
/// let component = Component {
///     tag_name: "example-card".to_string(),
///     html_content: "<p>Example</p>".to_string(),
///     css_content: None,
///     css_definitions: Vec::new(),
///     css_fallback_chains: Vec::new(),
///     is_client_owned: false,
///     script_path: None,
/// };
/// assert_eq!(component.tag_name, "example-card");
/// ```
#[derive(Debug, Clone)]
pub struct Component {
    /// The custom element tag name (e.g., "hello-world")
    pub tag_name: String,

    /// The HTML content of the component
    pub html_content: String,

    /// The CSS content of the component, if any
    pub css_content: Option<String>,

    /// Unconditional `:host`/`:root` custom property defaults from this component's CSS.
    pub css_definitions: Vec<String>,

    /// CSS `var()` fallback chains from this component's CSS.
    pub css_fallback_chains: Vec<CssFallbackChain>,

    /// Whether authored browser code owns this custom element tag.
    pub is_client_owned: bool,

    /// The authored module that defines this custom element, when known.
    ///
    /// Path registration records the template's `.ts` sibling, else its `.js`
    /// sibling. Builds use it to load the element's code with the lazy regions
    /// that introduce it.
    pub script_path: Option<PathBuf>,
}

/// Inputs for registering a component from content strings.
///
/// Grouping the fields keeps [`ComponentRegistry::register_component`] a
/// single-argument call without growing its arity.
#[derive(Debug, Clone)]
pub struct ComponentRegistration<'a> {
    /// The custom element tag name (must contain a hyphen).
    pub tag_name: &'a str,
    /// The component's HTML template content.
    pub html_content: &'a str,
    /// The component's CSS content, if any.
    pub css_content: Option<&'a str>,
    /// Optional per-component CSS delivery strategy override inferred from the
    /// stylesheet filename (`<tag>.link.css`, `<tag>.style.css`, `<tag>.module.css`).
    pub css_strategy: Option<CssStrategy>,
    /// Whether authored browser code owns this custom element tag.
    pub is_client_owned: bool,
    /// The authored module that defines the custom element, when known.
    pub script_path: Option<&'a Path>,
}

impl<'a> ComponentRegistration<'a> {
    /// Create a component registration without a known module path.
    #[must_use]
    pub fn new(
        tag_name: &'a str,
        html_content: &'a str,
        css_content: Option<&'a str>,
        is_client_owned: bool,
    ) -> Self {
        Self {
            tag_name,
            html_content,
            css_content,
            css_strategy: None,
            is_client_owned,
            script_path: None,
        }
    }

    /// Record a per-component CSS delivery strategy override.
    #[must_use]
    pub fn with_css_strategy(mut self, css_strategy: CssStrategy) -> Self {
        self.css_strategy = Some(css_strategy);
        self
    }

    /// Record the authored module that defines the custom element.
    #[must_use]
    pub fn with_script_path(mut self, script_path: &'a Path) -> Self {
        self.script_path = Some(script_path);
        self
    }
}

/// Registry of web components.
#[derive(Debug)]
pub struct ComponentRegistry {
    /// Map of component tag names to their component data
    components: HashMap<String, Component>,
    /// Compiler-owned rendering policies kept outside the public component API.
    render_policies: HashMap<String, ComponentRenderPolicy>,
    /// Per-component CSS delivery strategy overrides inferred from stylesheet filenames.
    css_strategy_overrides: HashMap<String, CssStrategy>,
    /// Bitmask of strategies present in `css_strategy_overrides` for O(1) hot-path checks.
    css_strategy_override_mask: u8,
    /// Components whose render policy CSS has been appended.
    policy_css: HashSet<String>,
    // Plugin-retained client sources keyed by resolved tag name.
    component_artifact_sources: HashMap<String, String>,
    // Original authored sources retained only when a transform replaces them.
    component_authored_sources: HashMap<String, Arc<str>>,
    // Optional source transform applied before component insertion.
    source_transform: Option<ComponentSourceTransform>,
    /// Reusable CSS parser for token extraction during registration.
    css_parser: CssParser,
    // Starts of surviving var() calls in the retained, comment-stripped CSS.
    css_requirement_offsets: HashMap<String, Vec<usize>>,
    // Comment-stripped CSS retained only when minification alters byte offsets
    // of surviving var() calls, so unresolved-token diagnostics stay exact.
    css_diagnostic_sources: HashMap<String, String>,
    /// Legal comment preservation policy for component CSS.
    legal_comments: LegalComments,
    /// Whether to minify component CSS after token extraction and validation.
    minify: bool,
}

#[inline]
const fn css_strategy_bit(strategy: CssStrategy) -> u8 {
    match strategy {
        CssStrategy::Link => 1 << 0,
        CssStrategy::Style => 1 << 1,
        CssStrategy::Module => 1 << 2,
    }
}

#[cfg(feature = "fs")]
#[inline]
const fn from_protocol_css_strategy(strategy: webui_protocol::CssStrategy) -> CssStrategy {
    match strategy {
        webui_protocol::CssStrategy::Link => CssStrategy::Link,
        webui_protocol::CssStrategy::Style => CssStrategy::Style,
        webui_protocol::CssStrategy::Module => CssStrategy::Module,
    }
}

#[cfg(feature = "fs")]
type DiscoveredStyleEntry = std::result::Result<(PathBuf, Option<CssStrategy>), (PathBuf, PathBuf)>;

#[cfg(feature = "fs")]
fn resolve_discovered_styles(
    template_stems: &HashSet<(PathBuf, String)>,
    css_files: &[PathBuf],
) -> Result<HashMap<(PathBuf, String), DiscoveredStyleEntry>> {
    let mut styles: HashMap<(PathBuf, String), DiscoveredStyleEntry> = HashMap::new();
    for css_path in css_files {
        let Some(name) = css_path.file_name().and_then(|s| s.to_str()) else {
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
        let override_match = webui_protocol::parse_component_style_filename(name)
            .and_then(|(stem, strategy)| strategy.map(|s| (stem, from_protocol_css_strategy(s))))
            .and_then(|(stem, strategy)| {
                let key = (parent.clone(), stem.to_string());
                template_stems
                    .contains(&key)
                    .then_some((key, stem, strategy))
            });
        let (owner_key, strategy) = match (exact_matches, override_match) {
            (true, Some((_, override_stem, _))) => {
                return Err(ambiguous_stylesheet(css_path, raw_stem, override_stem));
            }
            (true, None) => (exact_key, None),
            (false, Some((key, _, strategy))) => (key, Some(strategy)),
            (false, None) => continue,
        };
        match styles.entry(owner_key) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(Ok((css_path.clone(), strategy)));
            }
            std::collections::hash_map::Entry::Occupied(mut slot) => {
                if let Ok((first, _)) = slot.get() {
                    let first = first.clone();
                    let _ = slot.insert(Err((first, css_path.clone())));
                }
            }
        }
    }
    Ok(styles)
}

#[cfg(feature = "fs")]
#[cold]
#[inline(never)]
fn conflicting_stylesheets(stem: &str, first: &Path, second: &Path) -> ParserError {
    let first_name = first
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    let second_name = second
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    ParserError::Component(webui_protocol::conflicting_component_stylesheets_message(
        stem,
        first_name,
        second_name,
    ))
}

#[cfg(feature = "fs")]
#[cold]
#[inline(never)]
fn ambiguous_stylesheet(css: &Path, exact_stem: &str, override_stem: &str) -> ParserError {
    let css_name = css
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    ParserError::Component(webui_protocol::ambiguous_component_stylesheet_message(
        css_name,
        exact_stem,
        override_stem,
    ))
}

#[cfg(feature = "fs")]
// Return a component's accessible sibling module, preferring `.ts` over `.js`.
fn component_script(html_path: &Path) -> Result<Option<PathBuf>> {
    for ext in ["ts", "js"] {
        let candidate = html_path.with_extension(ext);
        if candidate.try_exists().map_err(|source| ParserError::IO {
            context: format!(
                "Failed to inspect component script: {}",
                candidate.display()
            ),
            source,
        })? {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

impl Default for ComponentRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ComponentRegistry {
    /// Create a new component registry.
    pub fn new() -> Self {
        Self::with_options(LegalComments::default(), false)
    }

    #[cfg(test)]
    pub(crate) fn with_legal_comments(legal_comments: LegalComments) -> Self {
        Self::with_options(legal_comments, false)
    }

    pub(crate) fn with_options(legal_comments: LegalComments, minify: bool) -> Self {
        Self {
            components: HashMap::new(),
            render_policies: HashMap::new(),
            css_strategy_overrides: HashMap::new(),
            css_strategy_override_mask: 0,
            policy_css: HashSet::new(),
            component_artifact_sources: HashMap::new(),
            component_authored_sources: HashMap::new(),
            source_transform: None,
            css_parser: CssParser::new(),
            css_requirement_offsets: HashMap::new(),
            css_diagnostic_sources: HashMap::new(),
            legal_comments,
            minify,
        }
    }

    // Install the active plugin's component-source transform.
    pub(crate) fn set_component_source_transform(
        &mut self,
        transform: Option<ComponentSourceTransform>,
    ) {
        self.source_transform = transform;
    }

    // Apply the source transform, allocating only when it claims the source.
    fn resolve_component_source(
        &self,
        tag_name: &str,
        html_content: &str,
    ) -> Result<Option<TransformedComponentSource>> {
        if let Some(transform) = self.source_transform {
            return transform(ComponentSource {
                tag_name,
                html_content,
            });
        }
        Ok(None)
    }

    /// Register multiple components from directories recursively.
    #[cfg(feature = "fs")]
    pub fn register_from_paths<P: AsRef<Path>>(&mut self, directories: &[P]) -> Result<&mut Self> {
        let mut html_files: Vec<PathBuf> = Vec::new();
        let mut template_stems: HashSet<(PathBuf, String)> = HashSet::new();
        let mut css_files: Vec<PathBuf> = Vec::new();
        for dir in directories {
            html_files.clear();
            template_stems.clear();
            css_files.clear();
            for entry in WalkDir::new(dir.as_ref())
                .sort_by_file_name()
                .into_iter()
                .filter_map(|e| e.ok())
            {
                let file_type = entry.file_type();
                let path = entry.path();
                if !file_type.is_file() && !(file_type.is_symlink() && path.is_file()) {
                    continue;
                }
                let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                    continue;
                };
                if ext == "css" {
                    css_files.push(entry.into_path());
                    continue;
                }
                if ext != "html" {
                    continue;
                }
                let Some(filename) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                // A transform may name files whose stems are not custom elements.
                if !filename.contains('-') && self.source_transform.is_none() {
                    continue;
                }
                let parent = path.parent().unwrap_or_else(|| Path::new("")).to_path_buf();
                template_stems.insert((parent, filename.to_string()));
                html_files.push(entry.into_path());
            }
            let styles = resolve_discovered_styles(&template_stems, &css_files)?;
            for path in &html_files {
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                let parent = path.parent().unwrap_or_else(|| Path::new("")).to_path_buf();
                let (css_path, css_strategy) = match styles.get(&(parent, stem.to_string())) {
                    Some(Ok((css_path, strategy))) => (Some(css_path.as_path()), *strategy),
                    Some(Err((first, second))) => {
                        return Err(conflicting_stylesheets(stem, first, second));
                    }
                    None => (None, None),
                };
                // Ignore non-component files the transform does not claim.
                self.register_component_from_paths_inner(path, css_path, css_strategy, true)?;
            }
        }
        Ok(self)
    }

    /// Register a web component from paths to HTML and CSS files.
    #[cfg(feature = "fs")]
    pub fn register_component_from_paths<P: AsRef<Path>, Q: AsRef<Path>>(
        &mut self,
        html_path: P,
        css_path: Option<Q>,
    ) -> Result<()> {
        let html_path = html_path.as_ref();
        let css_path = css_path.as_ref().map(AsRef::as_ref);
        let css_strategy = css_path.and_then(|css| {
            webui_protocol::css_strategy_for_template_paths(html_path, css)
                .map(from_protocol_css_strategy)
        });
        self.register_component_from_paths_inner(html_path, css_path, css_strategy, false)
    }

    // Register component paths, optionally skipping unclaimed discovery files.
    #[cfg(feature = "fs")]
    fn register_component_from_paths_inner(
        &mut self,
        html_path: &Path,
        css_path: Option<&Path>,
        css_strategy: Option<CssStrategy>,
        allow_skip_unresolved: bool,
    ) -> Result<()> {
        // Extract component name from file name (without extension)
        let tag_name = html_path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| ParserError::Component("Invalid component file name".to_string()))?;

        // Read HTML content
        let html_content = fs::read_to_string(html_path).map_err(|source| ParserError::IO {
            context: format!("Failed to read HTML file: {}", html_path.display()),
            source,
        })?;
        let (resolved, authored_source) =
            match self.resolve_component_source(tag_name, &html_content)? {
                Some(transformed) => (transformed, Some(Arc::<str>::from(html_content))),
                None => {
                    // Ignore unclaimed non-component files during discovery.
                    if allow_skip_unresolved && !tag_name.contains('-') {
                        return Ok(());
                    }
                    // Reuse the owned file contents for unchanged sources.
                    (
                        TransformedComponentSource {
                            tag_name: tag_name.to_string(),
                            parser_content: html_content,
                            artifact_content: None,
                        },
                        None,
                    )
                }
            };
        Self::validate_component_name(&resolved.tag_name)?;

        // Check for duplicate component
        if self.components.contains_key(&resolved.tag_name) {
            return Err(ParserError::Component(format!(
                "Component '{}' is already registered",
                resolved.tag_name
            )));
        }

        // Read CSS content and extract definitions/fallback requirements if available
        let processed_css = if let Some(css_path) = css_path {
            if css_path.exists() {
                let content = fs::read_to_string(css_path).map_err(|source| ParserError::IO {
                    context: format!("Failed to read CSS file: {}", css_path.display()),
                    source,
                })?;
                Some(self.process_css_content(&content)?)
            } else {
                None
            }
        } else {
            None
        };
        let (css_content, css_diagnostic_source, css_definitions, css_fallback_chains, css_offsets) =
            match processed_css {
                Some(css) => (
                    Some(css.content),
                    css.diagnostic_source,
                    css.definitions,
                    css.requirements,
                    css.offsets,
                ),
                None => (None, None, Vec::new(), Vec::new(), Vec::new()),
            };

        let script_path = component_script(html_path)?;
        let is_client_owned = script_path.is_some();

        let render_policy =
            parse_component_render_policy(&resolved.tag_name, &resolved.parser_content)?;
        validate_policy_client_ownership(
            &resolved.tag_name,
            &resolved.parser_content,
            &render_policy,
            is_client_owned,
        )?;

        // Create and register the component
        let component = Component {
            tag_name: resolved.tag_name,
            html_content: resolved.parser_content,
            css_content,
            css_definitions,
            css_fallback_chains,
            is_client_owned,
            script_path,
        };

        if !css_offsets.is_empty() {
            self.css_requirement_offsets
                .insert(component.tag_name.clone(), css_offsets);
        }
        if let Some(diagnostic_source) = css_diagnostic_source {
            self.css_diagnostic_sources
                .insert(component.tag_name.clone(), diagnostic_source);
        }
        if let Some(strategy) = css_strategy.filter(|_| component.css_content.is_some()) {
            self.css_strategy_overrides
                .insert(component.tag_name.clone(), strategy);
            self.css_strategy_override_mask |= css_strategy_bit(strategy);
        }
        self.render_policies
            .insert(component.tag_name.clone(), render_policy);
        if let Some(artifact) = resolved.artifact_content {
            self.component_artifact_sources
                .insert(component.tag_name.clone(), artifact);
        }
        if let Some(authored_source) = authored_source {
            self.component_authored_sources
                .insert(component.tag_name.clone(), authored_source);
        }
        self.components
            .insert(component.tag_name.clone(), component);
        Ok(())
    }

    /// Register a component directly from provided content strings.
    ///
    /// Exact JavaScript state ownership is supplied later by a bundler projection
    /// manifest; the parser stores only whether this tag is client-owned.
    pub fn register_component(&mut self, registration: ComponentRegistration<'_>) -> Result<()> {
        let ComponentRegistration {
            tag_name,
            html_content,
            css_content,
            css_strategy,
            is_client_owned,
            script_path,
        } = registration;

        let (resolved, authored_source) =
            match self.resolve_component_source(tag_name, html_content)? {
                Some(transformed) => (transformed, Some(Arc::<str>::from(html_content))),
                // No transform fired: allocate the owned parser view only now, not
                // eagerly before the transform had a chance to replace it.
                None => (
                    TransformedComponentSource {
                        tag_name: tag_name.to_string(),
                        parser_content: html_content.to_string(),
                        artifact_content: None,
                    },
                    None,
                ),
            };
        Self::validate_component_name(&resolved.tag_name)?;

        // Check for duplicate component
        if self.components.contains_key(&resolved.tag_name) {
            return Err(ParserError::Component(format!(
                "Component '{}' is already registered",
                resolved.tag_name
            )));
        }

        // Extract CSS definitions/fallback requirements if CSS content is provided
        let (css_content, css_diagnostic_source, css_definitions, css_fallback_chains, css_offsets) =
            match css_content {
                Some(css) => {
                    let processed = self.process_css_content(css)?;
                    (
                        Some(processed.content),
                        processed.diagnostic_source,
                        processed.definitions,
                        processed.requirements,
                        processed.offsets,
                    )
                }
                None => (None, None, Vec::new(), Vec::new(), Vec::new()),
            };
        let render_policy =
            parse_component_render_policy(&resolved.tag_name, &resolved.parser_content)?;
        validate_policy_client_ownership(
            &resolved.tag_name,
            &resolved.parser_content,
            &render_policy,
            is_client_owned,
        )?;
        let component: Component = Component {
            tag_name: resolved.tag_name,
            html_content: resolved.parser_content,
            css_content,
            css_definitions,
            css_fallback_chains,
            is_client_owned,
            script_path: script_path.map(Path::to_path_buf),
        };

        if !css_offsets.is_empty() {
            self.css_requirement_offsets
                .insert(component.tag_name.clone(), css_offsets);
        }
        if let Some(diagnostic_source) = css_diagnostic_source {
            self.css_diagnostic_sources
                .insert(component.tag_name.clone(), diagnostic_source);
        }
        // Register the component
        if let Some(strategy) = css_strategy.filter(|_| component.css_content.is_some()) {
            self.css_strategy_overrides
                .insert(component.tag_name.clone(), strategy);
            self.css_strategy_override_mask |= css_strategy_bit(strategy);
        }
        self.render_policies
            .insert(component.tag_name.clone(), render_policy);
        if let Some(artifact) = resolved.artifact_content {
            self.component_artifact_sources
                .insert(component.tag_name.clone(), artifact);
        }
        if let Some(authored_source) = authored_source {
            self.component_authored_sources
                .insert(component.tag_name.clone(), authored_source);
        }
        self.components
            .insert(component.tag_name.clone(), component);
        Ok(())
    }

    fn validate_component_name(tag_name: &str) -> Result<()> {
        if tag_name.contains('-') {
            return Ok(());
        }

        Err(ParserError::Component(format!(
            "Component name '{}' must contain a hyphen",
            tag_name
        )))
    }

    /// Strip comments (and optionally minify) while extracting CSS definitions/fallback requirements.
    fn process_css_content(&mut self, css_content: &str) -> Result<ProcessedCss> {
        let (definitions, requirements, stripped, offsets) = self
            .css_parser
            .extract_definitions_requirements_and_strip_comments(
                css_content,
                self.legal_comments,
            )?;
        let mut sorted_definitions: Vec<String> = definitions.into_iter().collect();
        sorted_definitions.sort();
        let (content, diagnostic_source) = if self.minify {
            let minified = webui_css::minify_css(
                css_content,
                crate::comment_policy::css_minify_options(self.legal_comments),
            );
            let diagnostic_source = (!offsets.is_empty()).then(|| stripped.into_owned());
            (minified, diagnostic_source)
        } else {
            (stripped.into_owned(), None)
        };
        Ok(ProcessedCss {
            content,
            diagnostic_source,
            definitions: sorted_definitions,
            requirements,
            offsets,
        })
    }

    /// Append the render policy CSS appropriate for the component's CSS tree.
    pub(crate) fn prepare_policy_css(
        &mut self,
        tag_name: &str,
        uses_shadow_dom: bool,
    ) -> Result<()> {
        let Some(policy) = self.render_policies.get(tag_name) else {
            return Err(ParserError::NotFound(format!(
                "component <{tag_name}> disappeared before render policy preparation"
            )));
        };
        if policy.reserve_block_size().is_none() || self.policy_css.contains(tag_name) {
            return Ok(());
        }
        let component_tag = {
            let component = self.components.get_mut(tag_name).ok_or_else(|| {
                ParserError::NotFound(format!(
                    "component <{tag_name}> disappeared before render policy preparation"
                ))
            })?;
            let css = component
                .css_content
                .get_or_insert_with(|| String::with_capacity(112));
            css.reserve(144);
            let mut escaped_tag = String::with_capacity(32);
            crate::css_light::push_css_identifier(&mut escaped_tag, component.tag_name.as_str());
            if uses_shadow_dom {
                policy.append_shadow_css(css, &escaped_tag);
            } else {
                policy.append_light_css(css, &escaped_tag);
            }
            component.tag_name.clone()
        };
        self.policy_css.insert(component_tag);
        Ok(())
    }

    /// Check if a tag name is registered as a component.
    pub fn contains(&self, tag_name: &str) -> bool {
        self.components.contains_key(tag_name)
    }

    /// Get a component by its tag name.
    pub fn get(&self, tag_name: &str) -> Option<&Component> {
        self.components.get(tag_name)
    }

    /// Return the per-component CSS delivery strategy override, if any.
    #[must_use]
    pub fn css_strategy_override(&self, tag_name: &str) -> Option<CssStrategy> {
        self.css_strategy_overrides.get(tag_name).copied()
    }

    /// Return whether any registered component overrides its CSS delivery strategy to `strategy`.
    #[inline]
    #[must_use]
    pub fn has_css_strategy_override(&self, strategy: CssStrategy) -> bool {
        self.css_strategy_override_mask & css_strategy_bit(strategy) != 0
    }

    pub(crate) fn render_policy(&self, tag_name: &str) -> Option<&ComponentRenderPolicy> {
        self.render_policies.get(tag_name)
    }

    pub(crate) fn work_policies(&self) -> impl Iterator<Item = (&str, u8)> {
        self.render_policies
            .iter()
            .filter_map(|(tag, policy)| policy.metadata_code().map(|code| (tag.as_str(), code)))
    }

    /// Return component CSS for source diagnostics.
    pub(crate) fn diagnostic_css_content(&self, tag_name: &str) -> Option<(&str, &[usize])> {
        let content = self
            .css_diagnostic_sources
            .get(tag_name)
            .map(String::as_str)
            .or_else(|| {
                self.components
                    .get(tag_name)
                    .and_then(|component| component.css_content.as_deref())
            })?;
        self.css_requirement_offsets
            .get(tag_name)
            .map(|offsets| (content, offsets.as_slice()))
    }

    // Get a distinct client artifact retained by the source transform.
    pub(crate) fn component_artifact_source(&self, tag_name: &str) -> Option<&str> {
        self.component_artifact_sources
            .get(tag_name)
            .map(String::as_str)
    }

    pub(crate) fn component_authored_source(&self, tag_name: &str) -> Option<Arc<str>> {
        self.component_authored_sources.get(tag_name).cloned()
    }

    /// Get all registered components.
    pub fn get_all(&self) -> impl Iterator<Item = &Component> {
        self.components.values()
    }

    /// Build deterministic document-level CSS for the supplied component tags
    /// that opt into browser-managed lazy rendering.
    #[must_use]
    pub fn render_policy_css<'a>(&self, tag_names: impl IntoIterator<Item = &'a str>) -> String {
        let mut policies: Vec<(&str, &ComponentRenderPolicy)> = tag_names
            .into_iter()
            .filter_map(|tag_name| {
                self.render_policies
                    .get(tag_name)
                    .map(|policy| (tag_name, policy))
            })
            .filter(|(_, policy)| policy.reserve_block_size().is_some())
            .collect();
        policies.sort_unstable_by(|left, right| left.0.cmp(right.0));
        policies.dedup_by(|left, right| left.0 == right.0);

        let mut css = String::with_capacity(policies.len() * 112);
        for (tag_name, policy) in policies {
            crate::css_light::push_css_identifier(&mut css, tag_name);
            css.push_str(r#":not([w-render="eager"]){"#);
            policy.append_declarations(&mut css);
            css.push('}');
        }
        css
    }

    /// Iterate the registered component tag names (e.g. `mp-button`).
    ///
    /// Used to offer "did you mean …?" suggestions when an unknown component
    /// tag is encountered during parsing.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.components.keys().map(String::as_str)
    }

    /// Get the number of registered components.
    pub fn len(&self) -> usize {
        self.components.len()
    }

    /// Check if the registry has no registered components.
    pub fn is_empty(&self) -> bool {
        self.components.is_empty()
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use crate::codes;
    use crate::plugin::TransformedComponentSource;
    use webui_test_utils::TestFileSystem;

    #[test]
    fn test_register_component() {
        let html_content = "<p>Hello World</p>";
        let css_content = "p { color: red; }";

        // Create temporary files with proper names directly
        let mut fs = TestFileSystem::new();
        let html_path = fs.add_file("components/test-component.html", html_content);
        let css_path = fs.add_file("components/test-component.css", css_content);

        // Register the component (no rename needed)
        let mut registry = ComponentRegistry::new();
        let result = registry.register_component_from_paths(&html_path, Some(&css_path));

        assert!(result.is_ok());
        assert!(registry.contains("test-component"));

        let component = registry
            .get("test-component")
            .expect("Failed to retrieve registered component");
        assert_eq!(component.html_content, html_content);
        assert_eq!(component.css_content.as_deref(), Some(css_content));
        assert!(!component.is_client_owned);
    }

    #[test]
    #[cfg(feature = "fs")]
    fn transform_applies_to_path_registration() {
        let mut fs = TestFileSystem::new();
        let html_path = fs.add_file(
            "components/file-card.html",
            r#"<mock-template name="renamed-card"><template>x</template></mock-template>"#,
        );

        let mut registry = ComponentRegistry::new();
        registry.set_component_source_transform(Some(mock_rename_transform));
        registry
            .register_component_from_paths(&html_path, None::<&str>)
            .expect("register");

        assert!(!registry.contains("file-card"));
        let component = registry.get("renamed-card").expect("component");
        assert_eq!(
            component.html_content,
            "<template><span>parser</span></template>"
        );
        assert_eq!(
            registry.component_artifact_source("renamed-card"),
            Some("<template><span>artifact</span></template>")
        );
        assert_eq!(
            registry
                .component_authored_source("renamed-card")
                .as_deref(),
            Some(r#"<mock-template name="renamed-card"><template>x</template></mock-template>"#)
        );
    }

    #[test]
    fn test_register_component_detects_ts_sibling_script() {
        let mut fs = TestFileSystem::new();
        let html_path = fs.add_file("components/scripted-card.html", "<p>Scripted</p>");
        std::fs::write(html_path.with_extension("ts"), "export {};")
            .expect("Failed to write sibling script");
        std::fs::write(html_path.with_extension("js"), "export {};")
            .expect("Failed to write compiled sibling script");

        let mut registry = ComponentRegistry::new();
        registry
            .register_component_from_paths(&html_path, None::<&str>)
            .expect("register failed");

        let component = registry
            .get("scripted-card")
            .expect("Failed to retrieve registered component");
        assert!(component.is_client_owned);
        assert_eq!(component.script_path, Some(html_path.with_extension("ts")));
    }

    #[test]
    fn test_register_component_detects_js_sibling_script() {
        let mut fs = TestFileSystem::new();
        let html_path = fs.add_file("components/scripted-card.html", "<p>Scripted</p>");
        std::fs::write(html_path.with_extension("js"), "export {};")
            .expect("Failed to write sibling script");

        let mut registry = ComponentRegistry::new();
        registry
            .register_component_from_paths(&html_path, None::<&str>)
            .expect("register failed");

        let component = registry
            .get("scripted-card")
            .expect("Failed to retrieve registered component");
        assert!(component.is_client_owned);
        assert_eq!(component.script_path, Some(html_path.with_extension("js")));
    }

    #[test]
    fn test_register_component_detects_non_utf8_sibling_without_reading_it() {
        let mut fs = TestFileSystem::new();
        let html_path = fs.add_file("components/scripted-card.html", "<p>Scripted</p>");
        std::fs::write(html_path.with_extension("ts"), [0xFF, 0xFE, 0x00])
            .expect("Failed to write invalid sibling script");

        let mut registry = ComponentRegistry::new();
        registry
            .register_component_from_paths(&html_path, None::<&str>)
            .expect("registration should inspect presence without decoding source");

        let component = registry
            .get("scripted-card")
            .expect("Failed to retrieve registered component");
        assert!(component.is_client_owned);
    }

    #[test]
    fn test_register_component_ignores_tsx_sibling_script() {
        let mut fs = TestFileSystem::new();
        let html_path = fs.add_file("components/scripted-card.html", "<p>Scripted</p>");
        std::fs::write(html_path.with_extension("tsx"), "export {};")
            .expect("Failed to write sibling script");

        let mut registry = ComponentRegistry::new();
        registry
            .register_component_from_paths(&html_path, None::<&str>)
            .expect("register failed");

        let component = registry
            .get("scripted-card")
            .expect("Failed to retrieve registered component");
        assert!(!component.is_client_owned);
        assert!(component.script_path.is_none());
    }

    #[test]
    fn test_component_name_validation() {
        let html_content = "<p>Invalid</p>";

        // Create temporary file with invalid name (no hyphen)
        let mut fs = TestFileSystem::new();
        let html_path = fs.add_file("invalid_name.html", html_content);

        // Try to register the component
        let mut registry = ComponentRegistry::new();
        let result = registry.register_component_from_paths(&html_path, None::<&str>);

        assert!(result.is_err());
        assert_eq!(registry.len(), 0);
    }

    #[test]
    fn test_register_component_from_strings() {
        let html_content = "<p>Hello from string!</p>";
        let css_content = "p { color: green; }";

        // Register component directly from strings
        let mut registry = ComponentRegistry::new();
        let result = registry.register_component(ComponentRegistration::new(
            "string-component",
            html_content,
            Some(css_content),
            true,
        ));

        assert!(result.is_ok());
        assert!(registry.contains("string-component"));

        let component = registry
            .get("string-component")
            .expect("Failed to retrieve registered component");
        assert_eq!(component.html_content, html_content);
        assert_eq!(component.css_content.as_deref(), Some(css_content));
        assert!(component.is_client_owned);
        assert!(component.script_path.is_none());

        let module = Path::new("src/module-component/module-component.ts");
        registry
            .register_component(
                ComponentRegistration::new("module-component", html_content, None, true)
                    .with_script_path(module),
            )
            .expect("register component with module");
        assert_eq!(
            registry
                .get("module-component")
                .and_then(|component| component.script_path.as_deref()),
            Some(module)
        );
    }

    #[test]
    fn lazy_render_policy_generates_stable_document_css() {
        let mut registry = ComponentRegistry::new();
        for (tag, size) in [("z-card", "18rem"), ("a-row", "72px")] {
            let html = format!(
                r#"<template w-render="lazy" w-reserve-block-size="{size}"><p>x</p></template>"#
            );
            registry
                .register_component(ComponentRegistration::new(tag, &html, None, true))
                .expect("valid lazy render policy");
        }

        assert_eq!(
            registry.render_policy_css(["z-card", "a-row"]),
            concat!(
                r#"a-row:not([w-render="eager"]){content-visibility:auto;contain-intrinsic-block-size:auto 72px;}"#,
                r#"z-card:not([w-render="eager"]){content-visibility:auto;contain-intrinsic-block-size:auto 18rem;}"#,
            )
        );
        assert_eq!(
            registry
                .get("a-row")
                .and_then(|component| component.css_content.as_deref()),
            None
        );
        registry
            .prepare_policy_css("a-row", true)
            .expect("prepare Shadow policy CSS");
        assert_eq!(
            registry
                .get("a-row")
                .and_then(|component| component.css_content.as_deref()),
            Some(
                r#":host(a-row:not([w-render="eager"])),a-row:not([w-render="eager"]){content-visibility:auto;contain-intrinsic-block-size:auto 72px;}"#,
            )
        );
    }

    #[test]
    fn lazy_render_policy_uses_a_normal_selector_for_light_css() {
        let mut registry = ComponentRegistry::new();
        registry
            .register_component(ComponentRegistration::new(
                "light-row",
                r#"<template w-render="lazy" w-reserve-block-size="72px"><p>x</p></template>"#,
                None,
                false,
            ))
            .expect("valid lazy render policy");

        registry
            .prepare_policy_css("light-row", false)
            .expect("prepare Light policy CSS");
        assert_eq!(
            registry
                .get("light-row")
                .and_then(|component| component.css_content.as_deref()),
            Some(
                r#"light-row:not([w-render="eager"]){content-visibility:auto;contain-intrinsic-block-size:auto 72px;}"#,
            )
        );
    }

    #[test]
    fn lazy_hydration_policy_emits_no_rendering_css() {
        let mut registry = ComponentRegistry::new();
        registry
            .register_component(ComponentRegistration::new(
                "lazy-row",
                r#"<template w-hydrate="lazy"><p>x</p></template>"#,
                None,
                true,
            ))
            .expect("valid hydration policy");
        assert!(registry.render_policy_css(["lazy-row"]).is_empty());
    }

    #[test]
    fn lazy_render_policy_requires_a_valid_reservation() {
        for (html, code) in [
            (
                r#"<template w-render="lazy"><p>x</p></template>"#,
                codes::MISSING_RENDER_RESERVATION,
            ),
            (
                r#"<template w-render="lazy" w-reserve-block-size="50%"><p>x</p></template>"#,
                codes::INVALID_RENDER_RESERVATION,
            ),
            (
                r#"<div w-render="lazy" w-reserve-block-size="10px"></div>"#,
                codes::INVALID_COMPONENT_RENDER_POLICY,
            ),
        ] {
            let mut registry = ComponentRegistry::new();
            let Err(ParserError::Template(diagnostic)) = registry
                .register_component(ComponentRegistration::new("bad-card", html, None, true))
            else {
                panic!("invalid component policy must produce a template diagnostic");
            };
            assert_eq!(diagnostic.error_code(), Some(code));
            assert!(diagnostic.help_text().is_some());
        }
    }

    #[test]
    fn test_register_component_strips_css_comments() {
        let mut registry = ComponentRegistry::new();
        registry
            .register_component(ComponentRegistration::new(
                "style-component",
                "<p>Styled</p>",
                Some("/* var(--ignored) */ p { color: var(--textColor); } /* remove */"),
                true,
            ))
            .expect("register failed");

        let component = registry
            .get("style-component")
            .expect("Failed to retrieve registered component");
        assert_eq!(
            component.css_content.as_deref(),
            Some(" p { color: var(--textColor); } ")
        );
        assert_eq!(component.css_fallback_chains.len(), 1);
    }

    #[test]
    fn test_register_component_preserves_legal_css_comments_by_default() {
        let mut registry = ComponentRegistry::new();
        registry
            .register_component(ComponentRegistration::new(
                "legal-component",
                "<p>Styled</p>",
                Some("/*! @license MIT */ p { color: red; } /* remove */"),
                true,
            ))
            .expect("register failed");

        let component = registry
            .get("legal-component")
            .expect("Failed to retrieve registered component");
        assert_eq!(
            component.css_content.as_deref(),
            Some("/*! @license MIT */ p { color: red; } ")
        );
    }

    #[test]
    fn test_register_component_strips_legal_css_comments_when_disabled() {
        let mut registry = ComponentRegistry::with_legal_comments(LegalComments::None);
        registry
            .register_component(ComponentRegistration::new(
                "legal-component",
                "<p>Styled</p>",
                Some("/*! @license MIT */ p { color: red; }"),
                true,
            ))
            .expect("register failed");

        let component = registry
            .get("legal-component")
            .expect("Failed to retrieve registered component");
        assert_eq!(component.css_content.as_deref(), Some(" p { color: red; }"));
    }

    #[test]
    fn test_invalid_component_name_from_strings() {
        let html_content = "<p>Invalid component</p>";

        // Try registering with invalid name (no hyphen)
        let mut registry = ComponentRegistry::new();
        let result = registry.register_component(ComponentRegistration::new(
            "invalid",
            html_content,
            None,
            true,
        ));

        // More idiomatic approach using assert!() with message
        assert!(result.is_err(), "Expected error for invalid component name");

        // Better pattern matching using matches!() macro
        assert!(
            matches!(result, Err(ParserError::Component(ref msg)) if msg.contains("must contain a hyphen")),
            "Wrong error type or message: {:?}",
            result
        );
    }

    #[test]
    fn test_duplicate_component_from_strings() {
        let html_content = "<p>First component</p>";
        let html_content2 = "<p>Second component with same name</p>";

        // Register the first component
        let mut registry = ComponentRegistry::new();
        let result1 = registry.register_component(ComponentRegistration::new(
            "dupe-component",
            html_content,
            None,
            true,
        ));
        assert!(result1.is_ok());

        // Try to register a second component with the same name
        let result2 = registry.register_component(ComponentRegistration::new(
            "dupe-component",
            html_content2,
            None,
            true,
        ));
        assert!(result2.is_err());

        // Verify the error message
        assert!(
            matches!(result2, Err(ParserError::Component(ref msg)) if msg.contains("already registered")),
            "Expected 'already registered' error, got: {:?}",
            result2
        );

        // Verify the original component is still there unchanged
        let component = registry
            .get("dupe-component")
            .expect("Failed to retrieve registered component");
        assert_eq!(component.html_content, html_content);
    }

    #[test]
    fn test_duplicate_component_from_paths() {
        let html_content1 = "<p>Component from dir A</p>";
        let html_content2 = "<p>Component from dir B</p>";

        // Create temporary directories and files.
        let mut fs = TestFileSystem::new();
        let file_path_a = fs.add_file("dir_a/my-comp.html", html_content1);
        let file_path_b = fs.add_file("dir_b/my-comp.html", html_content2);

        // Register the first component
        let mut registry = ComponentRegistry::new();
        let result1 = registry.register_component_from_paths(&file_path_a, None::<&str>);
        assert!(result1.is_ok());

        // Try to register the second component with the same name from a different path
        let result2 = registry.register_component_from_paths(&file_path_b, None::<&str>);
        assert!(result2.is_err());

        // Verify the error message
        assert!(
            matches!(result2, Err(ParserError::Component(ref msg)) if msg.contains("already registered")),
            "Expected 'already registered' error, got: {:?}",
            result2
        );

        // Verify the original component is still there unchanged
        let component = registry
            .get("my-comp")
            .expect("Failed to retrieve registered component");
        assert_eq!(component.html_content, html_content1);
    }

    fn mock_rename_transform(
        source: ComponentSource<'_>,
    ) -> Result<Option<TransformedComponentSource>> {
        if !source.html_content.contains("<mock-template") {
            return Ok(None);
        }
        Ok(Some(TransformedComponentSource {
            tag_name: "renamed-card".to_string(),
            parser_content: "<template><span>parser</span></template>".to_string(),
            artifact_content: Some("<template><span>artifact</span></template>".to_string()),
        }))
    }

    fn mock_failing_transform(
        _source: ComponentSource<'_>,
    ) -> Result<Option<TransformedComponentSource>> {
        Err(ParserError::Component("mock transform failure".to_string()))
    }

    #[test]
    fn default_registry_leaves_authored_source_unchanged() {
        // Without an installed transform, framework-shaped markup is inert:
        // no renaming, conversion, or extra artifact source.
        let html = r#"<mock-template name="renamed-card"><template>x</template></mock-template>"#;
        let mut registry = ComponentRegistry::new();
        registry
            .register_component(ComponentRegistration::new("file-card", html, None, true))
            .expect("register");

        assert!(registry.contains("file-card"));
        assert!(!registry.contains("renamed-card"));
        assert_eq!(
            registry
                .get("file-card")
                .map(|component| component.html_content.as_str()),
            Some(html)
        );
        assert_eq!(registry.component_artifact_source("file-card"), None);
    }

    #[test]
    fn transform_renames_and_provides_parser_and_artifact_views() {
        let mut registry = ComponentRegistry::new();
        registry.set_component_source_transform(Some(mock_rename_transform));
        registry
            .register_component(ComponentRegistration::new(
                "file-card",
                r#"<mock-template name="renamed-card"><template>x</template></mock-template>"#,
                Some(".root { color: red; }"),
                true,
            ))
            .expect("register");

        assert!(!registry.contains("file-card"));
        let component = registry.get("renamed-card").expect("component");
        assert_eq!(component.tag_name, "renamed-card");
        assert_eq!(
            component.html_content,
            "<template><span>parser</span></template>"
        );
        assert_eq!(
            registry.component_artifact_source("renamed-card"),
            Some("<template><span>artifact</span></template>")
        );
    }

    #[test]
    fn transform_returning_unchanged_preserves_source() {
        let mut registry = ComponentRegistry::new();
        registry.set_component_source_transform(Some(mock_rename_transform));
        let html = r#"<template><span>{{title}}</span></template>"#;
        registry
            .register_component(ComponentRegistration::new("plain-card", html, None, true))
            .expect("register");

        assert!(registry.contains("plain-card"));
        assert_eq!(
            registry
                .get("plain-card")
                .map(|component| component.html_content.as_str()),
            Some(html)
        );
        assert_eq!(registry.component_artifact_source("plain-card"), None);
        assert_eq!(registry.component_authored_source("plain-card"), None);
    }

    #[test]
    fn transform_error_is_transactional() {
        let mut registry = ComponentRegistry::new();
        registry.set_component_source_transform(Some(mock_failing_transform));
        let err = registry
            .register_component(ComponentRegistration::new(
                "file-card",
                "<template>x</template>",
                None,
                true,
            ))
            .expect_err("failing transform should abort registration");

        assert!(matches!(err, ParserError::Component(ref msg) if msg.contains("mock transform")));
        assert!(!registry.contains("file-card"));
        assert!(registry.is_empty());
    }

    #[test]
    fn transform_duplicate_resolved_name_is_rejected() {
        let mut registry = ComponentRegistry::new();
        registry.set_component_source_transform(Some(mock_rename_transform));
        registry
            .register_component(ComponentRegistration::new(
                "first-card",
                r#"<mock-template name="renamed-card"><template>x</template></mock-template>"#,
                None,
                true,
            ))
            .expect("first register");
        let err = registry
            .register_component(ComponentRegistration::new(
                "second-card",
                r#"<mock-template name="renamed-card"><template>y</template></mock-template>"#,
                None,
                true,
            ))
            .expect_err("duplicate resolved name should error");

        assert!(
            matches!(err, ParserError::Component(ref msg) if msg.contains("already registered"))
        );
    }

    #[test]
    fn test_exclude_dot_in_component_name() {
        let mut registry = ComponentRegistry::new();
        let result = registry.register_component(ComponentRegistration::new(
            "custom.button",
            "<p>Dot name</p>",
            None,
            true,
        ));

        assert!(
            result.is_err(),
            "Component name with dot but no hyphen should be rejected"
        );
        assert!(
            matches!(result, Err(ParserError::Component(ref msg)) if msg.contains("must contain a hyphen")),
            "Wrong error type or message: {:?}",
            result
        );
        assert_eq!(registry.len(), 0);
    }

    #[test]
    fn test_exclude_no_hyphen_html() {
        let mut registry = ComponentRegistry::new();
        let result = registry.register_component(ComponentRegistration::new(
            "foobar",
            "<p>No hyphen</p>",
            None,
            true,
        ));

        assert!(
            result.is_err(),
            "Component name without hyphen should be rejected"
        );
        assert!(
            matches!(result, Err(ParserError::Component(ref msg)) if msg.contains("must contain a hyphen")),
            "Wrong error type or message: {:?}",
            result
        );
        assert_eq!(registry.len(), 0);
    }

    #[test]
    fn test_valid_component_css_only() {
        let mut registry = ComponentRegistry::new();
        let result = registry.register_component(ComponentRegistration::new(
            "styled-widget",
            "",
            Some(".widget { color: blue; }"),
            true,
        ));

        assert!(
            result.is_ok(),
            "Component with empty HTML and CSS should be accepted"
        );
        assert!(registry.contains("styled-widget"));

        let component = registry
            .get("styled-widget")
            .expect("Failed to retrieve registered component");
        assert_eq!(component.html_content, "");
        assert_eq!(
            component.css_content.as_deref(),
            Some(".widget { color: blue; }")
        );
    }

    #[test]
    fn test_component_name_requires_hyphen() {
        let mut registry = ComponentRegistry::new();
        let result = registry.register_component(ComponentRegistration::new(
            "single",
            "<p>Single word</p>",
            None,
            true,
        ));

        assert!(
            result.is_err(),
            "Single-word component name should be rejected"
        );
        assert!(
            matches!(result, Err(ParserError::Component(ref msg)) if msg.contains("must contain a hyphen")),
            "Wrong error type or message: {:?}",
            result
        );
        assert_eq!(registry.len(), 0);
    }

    #[test]
    fn test_multiple_hyphens_valid() {
        let mut registry = ComponentRegistry::new();
        let result = registry.register_component(ComponentRegistration::new(
            "my-custom-element",
            "<div>Custom element</div>",
            None,
            true,
        ));

        assert!(
            result.is_ok(),
            "Component name with multiple hyphens should be accepted"
        );
        assert!(registry.contains("my-custom-element"));
        assert_eq!(registry.len(), 1);
    }

    #[test]
    fn test_empty_component_name_rejected() {
        let mut registry = ComponentRegistry::new();
        let result = registry.register_component(ComponentRegistration::new(
            "",
            "<p>Empty name</p>",
            None,
            true,
        ));

        assert!(result.is_err(), "Empty component name should be rejected");
        assert!(
            matches!(result, Err(ParserError::Component(ref msg)) if msg.contains("must contain a hyphen")),
            "Wrong error type or message: {:?}",
            result
        );
        assert_eq!(registry.len(), 0);
    }

    #[test]
    fn test_register_component_tracks_css_fallback_requirements() {
        let mut registry = ComponentRegistry::new();
        registry
            .register_component(ComponentRegistration::new(
                "my-widget",
                "<div>W</div>",
                Some(":host { --local: 5px; margin: var(--external); width: var(--local); }"),
                true,
            ))
            .expect("register failed");

        let component = registry.get("my-widget").expect("component not found");
        assert_eq!(component.css_fallback_chains.len(), 2);
    }

    #[cfg(feature = "fs")]
    struct TempTestDir(PathBuf);

    #[cfg(feature = "fs")]
    impl TempTestDir {
        fn new(label: &str) -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "webui_component_registry_{label}_{}_{unique}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp test dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn write(&self, rel: &str, content: &str) -> PathBuf {
            let path = self.0.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("create parent dir");
            }
            std::fs::write(&path, content).expect("write test file");
            path
        }
    }

    #[cfg(feature = "fs")]
    impl Drop for TempTestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    #[cfg(feature = "fs")]
    fn test_register_from_paths_css_strategy_filename_matching_edge_cases() {
        let temp = TempTestDir::new("css_edge_cases");
        // Plain + all 3 strategy overrides + tags ending in -link/-style/-module
        temp.write("components/nav-link.html", "<a>Link</a>");
        temp.write("components/nav-link.css", "a { color: blue; }");
        temp.write("components/nav-link-badge.html", "<span>B</span>");
        temp.write(
            "components/nav-link-badge.link.css",
            "span { color: teal; }",
        );
        temp.write("components/my-style.html", "<p>S</p>");
        temp.write("components/my-style.css", "p { color: green; }");
        temp.write("components/app-module.html", "<p>M</p>");
        temp.write("components/app-module.module.css", "p { color: purple; }");

        // Prefix-similar siblings in the same directory
        temp.write("components/my-card.html", "<div>Card</div>");
        temp.write("components/my-card.css", ".card { color: red; }");
        temp.write("components/my-card-header.html", "<header>H</header>");
        temp.write(
            "components/my-card-header.style.css",
            "header { margin: 0; }",
        );

        // Auxiliary, chained-suffix, dotfile, and directory-named CSS
        temp.write("components/my-card.tokens.css", ":root { --t: 1; }");
        temp.write("components/my-card.inline.css", ".ignored {}");
        temp.write("components/my-card.link.style.css", ".ignored {}");
        temp.write("components/.style.css", ".dot {}");
        std::fs::create_dir_all(temp.path().join("components/my-card.style.css"))
            .expect("create dir");

        // Component with only non-matching dotted / uppercase-strategy CSS gets no CSS and no override
        temp.write("components/bare-card.html", "<div>Bare</div>");
        temp.write("components/bare-card.inline.css", ".ignored {}");
        temp.write("components/bare-card.link.style.css", ".ignored {}");
        temp.write("components/bare-card.Style.css", ".ignored {}");

        // Orphan conflicting CSS without a matching .html does not fail discovery
        temp.write("components/orphan-card.link.css", ".a {}");
        temp.write("components/orphan-card.style.css", ".b {}");

        // Same stem in a nested directory does not conflict with parent directory
        temp.write("components/nested/my-card.style.css", ".nested {}");

        let mut registry = ComponentRegistry::new();
        registry
            .register_from_paths(&[temp.path().join("components")])
            .expect("register_from_paths should succeed");

        assert_eq!(registry.css_strategy_override("nav-link"), None);
        assert_eq!(
            registry
                .get("nav-link")
                .and_then(|c| c.css_content.as_deref()),
            Some("a { color: blue; }")
        );
        assert_eq!(
            registry.css_strategy_override("nav-link-badge"),
            Some(CssStrategy::Link)
        );
        assert_eq!(registry.css_strategy_override("my-style"), None);
        assert_eq!(
            registry.css_strategy_override("app-module"),
            Some(CssStrategy::Module)
        );
        assert_eq!(registry.css_strategy_override("my-card"), None);
        assert_eq!(
            registry
                .get("my-card")
                .and_then(|c| c.css_content.as_deref()),
            Some(".card { color: red; }")
        );
        assert_eq!(
            registry.css_strategy_override("my-card-header"),
            Some(CssStrategy::Style)
        );
        assert_eq!(registry.css_strategy_override("bare-card"), None);
        assert_eq!(
            registry
                .get("bare-card")
                .and_then(|c| c.css_content.as_deref()),
            None
        );
    }

    #[test]
    #[cfg(feature = "fs")]
    fn test_register_from_paths_rejects_every_conflicting_stylesheet_pair() {
        let combinations: &[&[&str]] = &[
            &["my-card.css", "my-card.link.css"],
            &["my-card.css", "my-card.style.css"],
            &["my-card.css", "my-card.module.css"],
            &["my-card.link.css", "my-card.style.css"],
            &["my-card.link.css", "my-card.module.css"],
            &["my-card.style.css", "my-card.module.css"],
            &["my-card.css", "my-card.link.css", "my-card.style.css"],
        ];

        for (idx, files) in combinations.iter().enumerate() {
            let temp = TempTestDir::new(&format!("conflict_{idx}"));
            temp.write("components/my-card.html", "<p>Card</p>");
            for name in *files {
                temp.write(&format!("components/{name}"), ".card { color: red; }");
            }
            let mut registry = ComponentRegistry::new();
            let err = registry
                .register_from_paths(&[temp.path().join("components")])
                .expect_err(&format!("expected conflict for {files:?}"));
            let msg = err.to_string();
            assert!(
                msg.contains("my-card")
                    && msg.contains("multiple stylesheet files")
                    && msg.contains(files[0])
                    && msg.contains(files[1]),
                "unexpected error for {files:?}: {msg}"
            );
        }
    }

    #[test]
    #[cfg(feature = "fs")]
    fn test_register_from_paths_preserves_css_override_across_source_transform() {
        let temp = TempTestDir::new("source_transform");
        temp.write(
            "components/file-card.html",
            r#"<mock-template name="renamed-card"><template>x</template></mock-template>"#,
        );
        temp.write("components/file-card.style.css", ".x { color: red; }");

        let mut registry = ComponentRegistry::new();
        registry.set_component_source_transform(Some(mock_rename_transform));
        registry
            .register_from_paths(&[temp.path().join("components")])
            .expect("register_from_paths");

        assert_eq!(
            registry.css_strategy_override("renamed-card"),
            Some(CssStrategy::Style)
        );
        assert_eq!(
            registry
                .get("renamed-card")
                .and_then(|c| c.css_content.as_deref()),
            Some(".x { color: red; }")
        );
    }

    #[test]
    #[cfg(feature = "fs")]
    fn test_register_component_from_paths_infers_css_strategy_from_filename() {
        for (css_name, expected) in [
            ("nav-link.css", None),
            ("nav-link.link.css", Some(CssStrategy::Link)),
            ("nav-link.style.css", Some(CssStrategy::Style)),
            ("nav-link.module.css", Some(CssStrategy::Module)),
            ("nav-link.tokens.css", None),
            ("nav-link.Style.css", None),
        ] {
            let mut fs = TestFileSystem::new();
            let html = fs.add_file("components/nav-link.html", "<a>Link</a>");
            let css = fs.add_file(&format!("components/{css_name}"), "a { color: blue; }");

            let mut registry = ComponentRegistry::new();
            registry
                .register_component_from_paths(&html, Some(&css))
                .expect("register");
            assert_eq!(
                registry.css_strategy_override("nav-link"),
                expected,
                "css file {css_name}"
            );
        }
    }
}
