// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Parser-only WASM exports.

use crate::error::WasmError;
use std::collections::{HashMap, HashSet};
use wasm_bindgen::prelude::*;
use webui_parser::plugin::webui::WebUIParserPlugin;
use webui_parser::plugin::{ParserPluginArtifacts, StateSurface};
use webui_parser::{CssStrategy, Diagnostic, DomStrategy, HtmlParser, ParserOptions};
use webui_protocol::projection_manifest::{ProjectionComponent, ProjectionManifest};
use webui_protocol::{InitialStateStrategy, StateProjectionMode, WebUIProtocol};

#[cfg(feature = "all")]
mod app;
#[cfg(feature = "all")]
pub use app::build_app;
#[cfg(all(test, feature = "all"))]
pub(crate) fn build_app_inner_for_test(
    files: &HashMap<String, String>,
    entry: &str,
    minify: bool,
) -> Result<app::App, WasmError> {
    app::build_app_inner(
        files,
        entry,
        &app::AppOptions {
            minify,
            ..app::AppOptions::default()
        },
    )
}

/// Build WUP2 protocol bytes from virtual files without rendering.
///
/// `dom` accepts `"shadow"` (default) or `"light"` for unwrapped components;
/// authored open Shadow roots remain Shadow in either mode.
///
/// Returns the compiled WebUI protocol as WUP2 bytes. Templates with
/// lazy regions or localized messages require additional artifacts; use
/// `buildApp` from the combined WASM build instead.
#[wasm_bindgen]
pub fn build_protocol(
    files: JsValue,
    entry: &str,
    projection_manifests: Option<JsValue>,
    dom: Option<String>,
    minify: Option<bool>,
) -> Result<Vec<u8>, JsValue> {
    let (files_map, manifests, dom) = build_inputs(files, projection_manifests, dom)?;
    build_protocol_inner_with_options(
        &files_map,
        entry,
        &manifests,
        CompileOptions {
            dom,
            asset_base: String::new(),
            minify: minify.unwrap_or(false),
            external_client_owned: Vec::new(),
        },
    )
    .map_err(|e| JsValue::from_str(&e.to_string()))
}

#[derive(Default)]
pub(crate) struct CompileOptions {
    pub(crate) dom: DomStrategy,
    pub(crate) asset_base: String,
    pub(crate) minify: bool,
    pub(crate) external_client_owned: Vec<String>,
}

type BuildInputs = (
    HashMap<String, String>,
    Vec<ProjectionManifest>,
    DomStrategy,
);

fn build_inputs(
    files: JsValue,
    projection_manifests: Option<JsValue>,
    dom: Option<String>,
) -> Result<BuildInputs, JsValue> {
    let files_map: HashMap<String, String> =
        serde_wasm_bindgen::from_value(files).map_err(|e| JsValue::from_str(&e.to_string()))?;
    let manifests: Vec<ProjectionManifest> = projection_manifests
        .map(serde_wasm_bindgen::from_value)
        .transpose()
        .map_err(|error| JsValue::from_str(&format!("invalid projection manifests: {error}")))?
        .unwrap_or_default();
    let dom = parse_dom(dom).map_err(|error| JsValue::from_str(&error))?;
    Ok((files_map, manifests, dom))
}

fn parse_dom(dom: Option<String>) -> Result<DomStrategy, String> {
    Ok(dom
        .map(|value| value.parse::<DomStrategy>())
        .transpose()?
        .unwrap_or_default())
}

#[cfg(test)]
pub(crate) fn build_protocol_inner(
    files: &HashMap<String, String>,
    entry: &str,
    projection_manifests: &[ProjectionManifest],
) -> Result<Vec<u8>, WasmError> {
    build_protocol_inner_with_options(
        files,
        entry,
        projection_manifests,
        CompileOptions::default(),
    )
}

fn build_protocol_inner_with_options(
    files: &HashMap<String, String>,
    entry: &str,
    projection_manifests: &[ProjectionManifest],
    options: CompileOptions,
) -> Result<Vec<u8>, WasmError> {
    let compiled = compile(files, entry, projection_manifests, options)?;
    if !compiled.server_messages.messages.is_empty() {
        return Err(WasmError::InvalidBuild(
            "localized messages need an i18n manifest: use buildApp() or `webui build`".into(),
        ));
    }
    let mut protocol = compiled.protocol;
    if protocol
        .client_fragments
        .values()
        .any(|fragment| fragment.entry)
    {
        return Err(lazy_packs_unavailable());
    }
    protocol.assign_build_id().map_err(WasmError::Protocol)?;
    protocol.to_bytes().map_err(WasmError::Protocol)
}

#[cold]
#[inline(never)]
fn lazy_packs_unavailable() -> WasmError {
    WasmError::LazyPacks(
        "lazy regions need template packs: call buildApp() from the combined WebUI WASM build, or build with `webui build`".to_string(),
    )
}

/// Register all component `.html` files and optional companion `.css` files
/// from the virtual file map, skipping the entry.
fn register_components(
    parser: &mut HtmlParser,
    files: &HashMap<String, String>,
    entry: &str,
) -> Result<(), WasmError> {
    let mut templates: Vec<(&str, &str)> = Vec::new();
    let mut template_stems: HashSet<&str> = HashSet::new();
    let mut css_files: Vec<(&str, &str)> = Vec::new();
    for (filename, content) in files {
        if filename != entry && filename.ends_with(".html") {
            let tag_name = filename.trim_end_matches(".html");
            if tag_name.contains('-') {
                template_stems.insert(tag_name);
                templates.push((tag_name, content.as_str()));
            }
        } else if filename.ends_with(".css") {
            css_files.push((filename.as_str(), content.as_str()));
        }
    }
    templates.sort_unstable_by_key(|(tag_name, _)| *tag_name);
    css_files.sort_unstable_by_key(|(filename, _)| *filename);

    let styles = resolve_virtual_styles(&template_stems, &css_files)?;
    for (tag_name, content) in templates {
        let (css, css_strategy) = match styles.get(tag_name) {
            Some((_, css, strategy)) => (Some(*css), *strategy),
            None => (None, None),
        };
        // A sibling module marks an authored client component. Rust
        // never analyzes its source; optional projection manifests
        // provide exact client state surfaces.
        let script = component_script(files, tag_name);
        parser
            .component_registry_mut()
            .register_component_with_css_strategy(
                webui_parser::ComponentRegistration {
                    tag_name,
                    html_content: content,
                    css_content: css,
                    is_client_owned: script.is_some(),
                    script_path: script.map(std::path::Path::new),
                },
                css_strategy,
            )?;
    }
    Ok(())
}

type MatchedVirtualStyles<'a> = HashMap<&'a str, (&'a str, &'a str, Option<CssStrategy>)>;

/// Resolve companion stylesheets and optional per-component CSS strategy
/// overrides (`<tag>.css`, `<tag>.style.css`, `<tag>.module.css`) from the
/// virtual file map. Exact template stems take precedence over delivery
/// suffixes, ambiguous dual-owner stylesheets fail fast, and `.link.css`
/// overrides are rejected because WASM builds do not emit external CSS files.
fn resolve_virtual_styles<'a>(
    template_stems: &HashSet<&'a str>,
    css_files: &[(&'a str, &'a str)],
) -> Result<MatchedVirtualStyles<'a>, WasmError> {
    let mut styles: MatchedVirtualStyles<'a> = HashMap::new();
    for &(filename, css) in css_files {
        let Some(raw_stem) = filename
            .strip_suffix(".css")
            .filter(|stem| !stem.is_empty())
        else {
            continue;
        };
        let exact_matches = template_stems.contains(raw_stem);
        let override_match = webui_protocol::parse_component_style_filename(filename)
            .and_then(|(stem, strategy)| strategy.map(|s| (stem, s)))
            .filter(|(stem, _)| template_stems.contains(stem));
        let (owner_stem, strategy) = match (exact_matches, override_match) {
            (true, Some((override_stem, _))) => {
                return Err(ambiguous_stylesheet(filename, raw_stem, override_stem));
            }
            (true, None) => (raw_stem, None),
            (false, Some((stem, strategy))) => {
                let parser_strategy = match strategy {
                    webui_protocol::CssStrategy::Link => {
                        return Err(unsupported_link_css_override(stem, filename));
                    }
                    webui_protocol::CssStrategy::Style => CssStrategy::Style,
                    webui_protocol::CssStrategy::Module => CssStrategy::Module,
                };
                (stem, Some(parser_strategy))
            }
            (false, None) => continue,
        };
        if let Some((first_name, _, _)) = styles.get(owner_stem) {
            return Err(conflicting_stylesheets(owner_stem, first_name, filename));
        }
        styles.insert(owner_stem, (filename, css, strategy));
    }
    Ok(styles)
}

#[cold]
#[inline(never)]
fn conflicting_stylesheets(tag_name: &str, first: &str, second: &str) -> WasmError {
    WasmError::Parse(webui_parser::ParserError::Component(
        webui_protocol::conflicting_component_stylesheets_message(tag_name, first, second),
    ))
}

#[cold]
#[inline(never)]
fn ambiguous_stylesheet(css: &str, exact_stem: &str, override_stem: &str) -> WasmError {
    WasmError::Parse(webui_parser::ParserError::Component(
        webui_protocol::ambiguous_component_stylesheet_message(css, exact_stem, override_stem),
    ))
}

#[cold]
#[inline(never)]
fn unsupported_link_css_override(tag_name: &str, css_file: &str) -> WasmError {
    WasmError::Parse(webui_parser::ParserError::Css(format!(
        "Component '{tag_name}' uses '{css_file}' (Link CSS strategy override), which requires emitting external CSS files. WASM builds do not emit external CSS files; use '{tag_name}.style.css', '{tag_name}.module.css', or '{tag_name}.css' instead, or build with `webui build`."
    )))
}

/// Return the virtual file name of a component's authored module, preferring
/// `.ts` over `.js`.
fn component_script<'a>(files: &'a HashMap<String, String>, tag_name: &str) -> Option<&'a str> {
    ["ts", "js"].into_iter().find_map(|extension| {
        files
            .get_key_value(&format!("{tag_name}.{extension}"))
            .map(|(name, _)| name.as_str())
    })
}

struct ComponentDeliverySnapshot {
    css: Vec<(String, String, Option<CssStrategy>)>,
    shadow_dom: Vec<(String, bool)>,
    work_policies: Vec<(String, u8)>,
    inlined_style_deps: HashMap<String, Vec<(usize, String)>>,
    inlined_style_tags: HashSet<String>,
}

fn component_delivery_snapshot(parser: &HtmlParser) -> ComponentDeliverySnapshot {
    let css: Vec<(String, String, Option<CssStrategy>)> = parser
        .component_registry()
        .get_all()
        .filter(|component| {
            parser.has_fragment(&component.tag_name)
                || parser.is_inlined_style_component(&component.tag_name)
        })
        .filter_map(|component| {
            let override_strategy = parser
                .component_registry()
                .css_strategy_override(&component.tag_name);
            component
                .css_content
                .as_ref()
                .map(|css| (component.tag_name.clone(), css.clone(), override_strategy))
        })
        .collect();
    let inlined_style_deps = parser.inlined_style_deps().clone();
    let inlined_style_tags: HashSet<String> = css
        .iter()
        .filter(|(tag, _, _)| parser.is_inlined_style_component(tag))
        .map(|(tag, _, _)| tag.clone())
        .collect();
    let shadow_dom = parser
        .component_shadow_dom_usage()
        .map(|(tag_name, uses_shadow_dom)| (tag_name.to_string(), uses_shadow_dom))
        .collect();
    let work_policies = parser
        .component_work_policies()
        .map(|(tag_name, policy)| (tag_name.to_string(), policy))
        .collect();
    ComponentDeliverySnapshot {
        css,
        shadow_dom,
        work_policies,
        inlined_style_deps,
        inlined_style_tags,
    }
}

fn apply_component_delivery(
    protocol: &mut WebUIProtocol,
    snapshot: ComponentDeliverySnapshot,
    entry: &str,
) {
    let default_strategy = webui_protocol::CssStrategy::Style;
    protocol.set_css_strategy(default_strategy);
    for (tag_name, uses_shadow_dom) in snapshot.shadow_dom {
        if !protocol.fragments.contains_key(&tag_name) {
            continue;
        }
        protocol
            .components
            .entry(tag_name)
            .or_default()
            .uses_shadow_dom = uses_shadow_dom;
    }
    for (tag_name, css, override_strategy) in snapshot.css {
        if protocol.fragments.contains_key(&tag_name)
            || snapshot.inlined_style_tags.contains(&tag_name)
        {
            let entry = protocol.components.entry(tag_name).or_default();
            if override_strategy == Some(CssStrategy::Module) {
                entry.css_strategy = Some(webui_protocol::CssStrategy::Module as i32);
            }
            entry.css = css;
        }
    }
    for (tag_name, work_policy) in snapshot.work_policies {
        if protocol.fragments.contains_key(&tag_name) {
            protocol.components.entry(tag_name).or_default().work_policy = i32::from(work_policy);
        }
    }
    protocol.populate_style_closures_with_inlined(&[entry], &snapshot.inlined_style_deps);
}

/// Parse virtual files into a `WebUIProtocol` using the real `webui-parser`
/// with the WebUI plugin.
#[cfg(test)]
pub(crate) fn parse_to_protocol(
    files: &HashMap<String, String>,
    entry: &str,
    projection_manifests: &[ProjectionManifest],
) -> Result<WebUIProtocol, WasmError> {
    parse_to_protocol_with_dom(files, entry, projection_manifests, DomStrategy::Shadow)
}

#[cfg(test)]
pub(crate) fn parse_to_protocol_with_dom(
    files: &HashMap<String, String>,
    entry: &str,
    projection_manifests: &[ProjectionManifest],
    dom: DomStrategy,
) -> Result<WebUIProtocol, WasmError> {
    let mut protocol = compile(
        files,
        entry,
        projection_manifests,
        CompileOptions {
            dom,
            asset_base: String::new(),
            minify: false,
            external_client_owned: Vec::new(),
        },
    )?
    .protocol;
    protocol.assign_build_id().map_err(WasmError::Protocol)?;
    Ok(protocol)
}

pub(crate) struct CompiledProtocol {
    pub(crate) protocol: WebUIProtocol,
    pub(crate) server_messages: webui_protocol::i18n::MessageScope,
    pub(crate) template_jsons: HashMap<String, String>,
    pub(crate) warnings: Vec<Diagnostic>,
}

/// Compile virtual files into a protocol, build-time template JSONs, and parser warnings.
///
/// Lazy-region packs and build identity are assigned by the caller, after the
/// final metadata exists.
fn compile(
    files: &HashMap<String, String>,
    entry: &str,
    projection_manifests: &[ProjectionManifest],
    options: CompileOptions,
) -> Result<CompiledProtocol, WasmError> {
    let entry_html = files
        .get(entry)
        .ok_or_else(|| WasmError::MissingEntry(entry.to_string()))?;

    let mut parser = HtmlParser::with_plugin_options(
        Box::new(WebUIParserPlugin::new()),
        ParserOptions {
            css_strategy: CssStrategy::Style,
            dom_strategy: options.dom,
            minify: options.minify,
            ..ParserOptions::default()
        },
    );
    parser.set_inline_scriptless_light_dom(true);
    let asset_base = options.asset_base;
    let mut external_client_owned = options.external_client_owned;
    for manifest in projection_manifests {
        external_client_owned.extend(manifest.components.keys().cloned());
    }
    if !external_client_owned.is_empty() {
        parser.set_external_client_owned_tags(external_client_owned);
    }
    register_components(&mut parser, files, entry)?;
    parser.parse(entry, entry_html)?;
    let component_delivery = component_delivery_snapshot(&parser);
    let mut templates = match parser.take_plugin_artifacts()? {
        ParserPluginArtifacts::None => Vec::new(),
        ParserPluginArtifacts::ComponentTemplates(templates) => templates,
    };
    let mut component_render_css = parser.component_registry().render_policy_css(
        parser
            .component_registry()
            .get_all()
            .filter(|component| parser.has_fragment(&component.tag_name))
            .map(|component| component.tag_name.as_str()),
    );
    if parser.has_virtual_repeat() {
        component_render_css.push_str(webui_parser::VIRTUAL_BASE_CSS);
    }
    let warnings = parser.take_warnings();

    let mut protocol = WebUIProtocol::new(parser.into_fragment_records());
    protocol.component_render_css = component_render_css;
    let projection = merge_projection_manifests(projection_manifests)?;
    protocol.initial_state_strategy = if projection.is_some() {
        InitialStateStrategy::Components as i32
    } else {
        InitialStateStrategy::Full as i32
    };
    if let Some(entries) = &projection {
        let mut missing = Vec::new();
        for artifact in &templates {
            if artifact.is_scripted
                && protocol.fragments.contains_key(&artifact.tag_name)
                && !entries.contains_key(&artifact.tag_name)
            {
                missing.push(artifact.tag_name.as_str());
            }
        }
        if !missing.is_empty() {
            missing.sort_unstable();
            return Err(WasmError::Projection(format!(
                "PROJ-B001: scripted components have no projection entry: {}",
                missing.join(", ")
            )));
        }
    }
    let mut template_jsons: HashMap<String, String> = HashMap::with_capacity(templates.len());
    for artifact in &mut templates {
        let manifest_entry = if artifact.is_scripted {
            projection
                .as_ref()
                .and_then(|entries| entries.get(&artifact.tag_name))
        } else {
            None
        };
        let component = protocol
            .components
            .entry(artifact.tag_name.clone())
            .or_default();
        component.template = std::mem::take(&mut artifact.template);
        component.is_template_host = artifact.template_json.contains(r#""th":1"#);
        component.has_client_template = !artifact.template_json.is_empty();
        if !artifact.template_json.is_empty() {
            template_jsons.insert(
                artifact.tag_name.clone(),
                std::mem::take(&mut artifact.template_json),
            );
        }
        let hydration = manifest_entry.map_or_else(
            || std::mem::replace(&mut artifact.hydration, StateSurface::None),
            |entry| StateSurface::Keys(entry.hydration_keys.clone()),
        );
        let navigation = manifest_entry.map_or_else(
            || std::mem::replace(&mut artifact.navigation, StateSurface::None),
            |entry| {
                StateSurface::Keys(union_keys(&entry.navigation_keys, &artifact.template_roots))
            },
        );
        let (hydration_mode, hydration_keys) = encode_state_surface(hydration);
        component.hydration_mode = hydration_mode;
        component.hydration_keys = hydration_keys;
        let (navigation_mode, navigation_keys) = encode_state_surface(navigation);
        component.navigation_mode = Some(navigation_mode);
        component.navigation_keys = navigation_keys;
        for fragment in std::mem::take(&mut artifact.lazy_templates) {
            let mut data = fragment.data;
            data.inherit_owner_state(component);
            if !fragment.template_json.is_empty() {
                template_jsons.insert(fragment.id.clone(), fragment.template_json);
            }
            protocol.client_fragments.insert(fragment.id, data);
        }
    }
    let _ = webui_parser::plugin::webui::finalize_descendant_state(
        &mut protocol,
        &mut template_jsons,
        &mut templates,
    )
    .map_err(WasmError::Parse)?;
    webui_parser::plugin::webui::finalize_hydration_reads(&mut protocol, &mut templates);
    apply_component_delivery(&mut protocol, component_delivery, entry);
    protocol.asset_base = asset_base;

    fn merge_projection_manifests(
        manifests: &[ProjectionManifest],
    ) -> Result<Option<std::collections::BTreeMap<String, ProjectionComponent>>, WasmError> {
        if manifests.is_empty() {
            return Ok(None);
        }
        let mut components = std::collections::BTreeMap::new();
        for manifest in manifests {
            let serialized_size = serde_json::to_vec(manifest)
                .map_err(|error| WasmError::Projection(format!("PROJ-M009: {error}")))?
                .len();
            if serialized_size > 16 * 1024 * 1024 {
                return Err(WasmError::Projection(
                    "PROJ-S001: projection manifest exceeds the 16 MiB limit".to_string(),
                ));
            }
            manifest
                .validate()
                .map_err(|error| WasmError::Projection(format!("{}: {error}", error.code())))?;
            for (tag, entry) in &manifest.components {
                if components.insert(tag.clone(), entry.clone()).is_some() {
                    return Err(WasmError::Projection(format!(
                        "PROJ-M006: component <{tag}> is declared by more than one projection manifest"
                    )));
                }
            }
        }
        Ok(Some(components))
    }

    fn union_keys(left: &[String], right: &[String]) -> Vec<String> {
        let mut keys = Vec::with_capacity(left.len() + right.len());
        keys.extend_from_slice(left);
        keys.extend_from_slice(right);
        keys.sort_unstable();
        keys.dedup();
        keys
    }
    let server_messages = protocol
        .assign_message_slots()
        .map_err(WasmError::Protocol)?;
    Ok(CompiledProtocol {
        protocol,
        server_messages,
        template_jsons,
        warnings,
    })
}

fn encode_state_surface(surface: StateSurface) -> (i32, Vec<String>) {
    match surface {
        StateSurface::None => (StateProjectionMode::None as i32, Vec::new()),
        StateSurface::Keys(keys) => (StateProjectionMode::Keys as i32, keys),
        StateSurface::All => (StateProjectionMode::All as i32, Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_protocol_reports_missing_entry() {
        let files = HashMap::new();
        let err = build_protocol_inner(&files, "index.html", &[]).unwrap_err();
        assert_eq!(err.to_string(), "Entry file 'index.html' not found");
    }

    #[test]
    fn protocol_only_builds_explain_how_to_get_lazy_packs() {
        let files = HashMap::from([
            (
                "index.html".to_string(),
                "<html><body><app-owner></app-owner></body></html>".to_string(),
            ),
            (
                "app-owner.html".to_string(),
                r#"<if condition="show" lazy><p>Body</p></if>"#.to_string(),
            ),
        ]);
        let error = build_protocol_inner(&files, "index.html", &[]).unwrap_err();
        assert!(error.to_string().contains("buildApp()"), "{error}");
    }

    #[test]
    fn virtual_component_modules_prefer_typescript() {
        let files = HashMap::from([
            ("a-card.ts".to_string(), String::new()),
            ("a-card.js".to_string(), String::new()),
            ("b-card.js".to_string(), String::new()),
        ]);
        assert_eq!(component_script(&files, "a-card"), Some("a-card.ts"));
        assert_eq!(component_script(&files, "b-card"), Some("b-card.js"));
        assert_eq!(component_script(&files, "c-card"), None);
    }

    #[test]
    fn parse_to_protocol_without_manifest_preserves_full_state() {
        let files = HashMap::from([
            (
                "index.html".to_string(),
                "<html><body><my-card></my-card></body></html>".to_string(),
            ),
            (
                "my-card.html".to_string(),
                "<template shadowrootmode=\"open\"><p>{{name}}</p></template>".to_string(),
            ),
            (
                "my-card.ts".to_string(),
                "class MyCard { @observable name = ''; }".to_string(),
            ),
        ]);

        let protocol = parse_to_protocol(&files, "index.html", &[]).unwrap();
        let component = protocol.components.get("my-card").unwrap();

        assert_eq!(
            protocol.initial_state_strategy,
            InitialStateStrategy::Full as i32
        );
        assert_eq!(component.hydration_mode, StateProjectionMode::All as i32);
        assert!(component.hydration_keys.is_empty());
        assert!(component.has_client_template);
        assert!(component.uses_shadow_dom);
        assert!(protocol.style_closures.contains_key("my-card"));
    }

    #[test]
    fn parse_to_protocol_resolves_unwrapped_dom_strategy() {
        let files = HashMap::from([
            (
                "index.html".to_string(),
                "<html><body><my-card></my-card></body></html>".to_string(),
            ),
            (
                "my-card.html".to_string(),
                "<p>Light content</p>".to_string(),
            ),
            (
                "my-card.css".to_string(),
                ".card { display: block; }".to_string(),
            ),
        ]);

        let shadow = parse_to_protocol(&files, "index.html", &[]).unwrap();
        assert!(shadow.components["my-card"].uses_shadow_dom);
        assert_eq!(
            shadow.components["my-card"].css,
            ".card { display: block; }"
        );
        assert_eq!(
            shadow.style_closure("my-card").expect("Shadow closure"),
            ["my-card"]
        );

        let protocol =
            parse_to_protocol_with_dom(&files, "index.html", &[], DomStrategy::Light).unwrap();
        assert_eq!(protocol.css_strategy(), webui_protocol::CssStrategy::Style);
        assert!(!protocol.components["my-card"].uses_shadow_dom);
        assert_eq!(
            protocol.components["my-card"].css,
            ".card { display: block; }"
        );
        assert_eq!(
            protocol.style_closure("index.html").expect("entry closure"),
            ["my-card"]
        );
    }

    #[test]
    fn parse_to_protocol_applies_manifest_surfaces() {
        use std::collections::BTreeMap;
        use webui_protocol::projection_manifest::{
            ProjectionAdapter, ProjectionComponent, ProjectionProducer, PRODUCER_NAME, SCHEMA_ID,
        };

        let files = HashMap::from([
            (
                "index.html".to_string(),
                "<html><body><my-card></my-card></body></html>".to_string(),
            ),
            (
                "my-card.html".to_string(),
                concat!(
                    "<template shadowrootmode=\"open\"><p>{{name}}</p><p>{{serverTitle}}</p>",
                    r#"<for each="project in shell.nav.canvas_projects">"#,
                    r#"<button @click="{select(project.id, choice.id, label.name)}">Select</button></for></template>"#,
                )
                .to_string(),
            ),
            ("my-card.ts".to_string(), "export {};".to_string()),
        ]);
        let mut manifest = ProjectionManifest {
            schema: SCHEMA_ID.to_string(),
            producer: ProjectionProducer {
                name: PRODUCER_NAME.to_string(),
                version: "0.0.18".to_string(),
            },
            adapter: ProjectionAdapter {
                name: "test".to_string(),
                bundler: "test@1.0.0".to_string(),
            },
            root: ".".to_string(),
            analysis_hash: format!("sha256:{}", "1".repeat(64)),
            build_id: String::new(),
            inputs: BTreeMap::from([(
                "my-card.ts".to_string(),
                format!("sha256:{}", "2".repeat(64)),
            )]),
            outputs: BTreeMap::from([(
                "bundle.js".to_string(),
                format!("sha256:{}", "3".repeat(64)),
            )]),
            components: BTreeMap::from([(
                "my-card".to_string(),
                ProjectionComponent {
                    module: "my-card.ts".to_string(),
                    outputs: vec!["bundle.js".to_string()],
                    hydration_keys: vec!["name".to_string()],
                    navigation_keys: vec!["label".to_string(), "name".to_string()],
                    ..Default::default()
                },
            )]),
            entry_closures: BTreeMap::new(),
        };
        manifest.build_id = manifest.compute_build_id();

        let mut missing = manifest.clone();
        missing.components.clear();
        missing.build_id = missing.compute_build_id();
        let error = parse_to_protocol(&files, "index.html", &[missing]).unwrap_err();
        assert!(error.to_string().contains("PROJ-B001"));

        let protocol = parse_to_protocol(&files, "index.html", &[manifest]).unwrap();
        let component = protocol.components.get("my-card").unwrap();
        assert_eq!(
            protocol.initial_state_strategy,
            InitialStateStrategy::Components as i32
        );
        assert_eq!(component.hydration_keys, ["name"]);
        let plan = &protocol.hydration_reads["my-card"];
        assert!(plan
            .roots
            .iter()
            .any(|root| root.key == "shell" && root.reaches_event));
        assert_eq!(
            component.navigation_keys,
            ["label", "name", "serverTitle", "shell"]
        );
        #[cfg(feature = "handler")]
        {
            let partial = webui_handler::Protocol::new(protocol).render_partial_json(
                r#"{"choice":{"id":"c","drop":true},"label":{"name":"n","whole":true},"shell":{"whole":true}}"#,
                "index.html", "/", "",
            ).unwrap();
            let partial: serde_json::Value = serde_json::from_str(&partial).unwrap();
            assert_eq!(
                partial["state"],
                serde_json::json!({
                    "choice":{"id":"c"}, "label":{"name":"n","whole":true}, "shell":{"whole":true}
                })
            );
        }
    }

    #[test]
    fn parse_to_protocol_keeps_scriptless_navigation_metadata() {
        let files = HashMap::from([
            (
                "index.html".to_string(),
                "<html><body><my-card></my-card></body></html>".to_string(),
            ),
            (
                "my-card.html".to_string(),
                "<template shadowrootmode=\"open\"><p>{{name}}</p></template>".to_string(),
            ),
        ]);

        let protocol = parse_to_protocol(&files, "index.html", &[]).unwrap();
        let component = protocol.components.get("my-card").unwrap();
        assert!(component.hydration_keys.is_empty());
        assert_eq!(component.navigation_keys, ["name"]);
        assert!(component.is_template_host);
        assert!(component.has_client_template);
    }

    #[test]
    fn parse_to_protocol_preserves_lazy_render_policy() {
        let files = HashMap::from([
            (
                "index.html".to_string(),
                "<html><head></head><body><my-card></my-card></body></html>".to_string(),
            ),
            (
                "my-card.html".to_string(),
                concat!(
                    r#"<template w-render="lazy" "#,
                    r#"w-reserve-block-size="18rem"><p>{{name}}</p></template>"#,
                )
                .to_string(),
            ),
            (
                "unused-card.html".to_string(),
                concat!(
                    r#"<template w-render="lazy" "#,
                    r#"w-reserve-block-size="99px"><p>unused</p></template>"#,
                )
                .to_string(),
            ),
            ("my-card.ts".to_string(), "class MyCard {}".to_string()),
        ]);

        let protocol = parse_to_protocol(&files, "index.html", &[]).unwrap();
        let component = protocol.components.get("my-card").unwrap();
        assert_eq!(
            component.work_policy,
            webui_protocol::ComponentWorkPolicy::LazyRender as i32
        );
        assert_eq!(
            protocol.component_render_css,
            concat!(
                r#"my-card:not([w-render="eager"]){content-visibility:auto;"#,
                "contain-intrinsic-block-size:auto 18rem;}",
            )
        );
    }

    #[test]
    fn parse_to_protocol_preserves_combined_render_interaction_policy() {
        let files = HashMap::from([
            (
                "index.html".to_string(),
                "<html><head></head><body><my-panel></my-panel></body></html>".to_string(),
            ),
            (
                "my-panel.html".to_string(),
                concat!(
                    r#"<template w-render="lazy" w-reserve-block-size="18rem" "#,
                    r#"w-hydrate="interaction"><button>Open</button></template>"#,
                )
                .to_string(),
            ),
            ("my-panel.ts".to_string(), "class MyPanel {}".to_string()),
        ]);

        let protocol = parse_to_protocol(&files, "index.html", &[]).unwrap();
        let component = protocol.components.get("my-panel").unwrap();
        assert_eq!(
            component.work_policy,
            webui_protocol::ComponentWorkPolicy::LazyRenderInteraction as i32
        );
        assert!(protocol
            .component_render_css
            .contains("content-visibility:auto"));
    }

    #[test]
    fn parse_to_protocol_preserves_paired_css_for_inlined_light_dom_leaf() {
        let files = HashMap::from([
            (
                "index.html".to_string(),
                "<html><head></head><body><card-host></card-host></body></html>".to_string(),
            ),
            (
                "card-host.html".to_string(),
                "<section><styled-leaf label=\"{{title}}\"></styled-leaf></section>".to_string(),
            ),
            (
                "card-host.css".to_string(),
                "section { display: block; }".to_string(),
            ),
            (
                "styled-leaf.html".to_string(),
                "<span class=\"leaf\">{{label}}</span>".to_string(),
            ),
            (
                "styled-leaf.css".to_string(),
                "styled-leaf .leaf { color: crimson; }".to_string(),
            ),
        ]);

        let protocol =
            parse_to_protocol_with_dom(&files, "index.html", &[], DomStrategy::Light).unwrap();
        assert!(
            !protocol.fragments.contains_key("styled-leaf"),
            "eligible Light-DOM leaf should be inlined"
        );
        let leaf = protocol
            .components
            .get("styled-leaf")
            .expect("style-only inlined leaf CSS record must be retained in WASM builds");
        assert!(!leaf.has_client_template);
        assert_eq!(leaf.css, "styled-leaf .leaf { color: crimson; }");
        assert_eq!(
            protocol.style_closure("index.html").unwrap(),
            ["card-host", "styled-leaf"]
        );
    }
}
