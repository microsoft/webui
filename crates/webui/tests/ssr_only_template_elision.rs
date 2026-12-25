// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::fs;

use webui::{
    build, BuildOptions, HandlerResult, Plugin, Protocol, RenderOptions, ResponseWriter,
    WebUIHandler,
};
use webui_handler::plugin::webui::WebUIHydrationPlugin;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[derive(Default)]
struct CaptureWriter(String);

impl ResponseWriter for CaptureWriter {
    fn write(&mut self, content: &str) -> HandlerResult<()> {
        self.0.push_str(content);
        Ok(())
    }

    fn end(&mut self) -> HandlerResult<()> {
        Ok(())
    }
}

fn render_html(
    handler: &WebUIHandler,
    protocol: &Protocol,
    state: &serde_json::Value,
) -> Result<String, Box<dyn std::error::Error>> {
    let mut writer = CaptureWriter::default();
    handler.render(
        protocol,
        state,
        &RenderOptions::new("index.html", "/"),
        &mut writer,
    )?;
    Ok(writer.0)
}

fn extract_webui_data(html: &str) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let start_marker = r#"<script type="application/json" id="webui-data">"#;
    let start = html
        .find(start_marker)
        .ok_or("missing #webui-data script tag")?
        + start_marker.len();
    let end = html[start..]
        .find("</script>")
        .ok_or("missing closing </script> for #webui-data")?
        + start;
    Ok(serde_json::from_str(&html[start..end])?)
}

#[test]
fn ssr_only_component_elides_root_h_in_initial_ssr_but_preserves_protocol_and_client_instantiable_tags(
) -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::create_dir_all(root.join("hero-header"))?;
    fs::create_dir_all(root.join("page-shell"))?;
    fs::create_dir_all(root.join("row-card"))?;
    fs::create_dir_all(root.join("route-detail"))?;

    fs::write(
        root.join("index.html"),
        "<!doctype html><html><body>\
         <hero-header title=\"{{title}}\"></hero-header>\
         <page-shell></page-shell>\
         <route path=\"/detail\" component=\"route-detail\"></route>\
         </body></html>",
    )?;
    fs::write(
        root.join("hero-header/hero-header.html"),
        "<header class=\"shell-banner\"><h1>{{title}}</h1>\
         <p>Static marketing copy that should never duplicate in #webui-data.</p>\
         </header>",
    )?;
    fs::write(
        root.join("page-shell/page-shell.html"),
        "<main><for each=\"item in items\"><row-card name=\"{{item.name}}\"></row-card></for></main>",
    )?;
    fs::write(
        root.join("row-card/row-card.html"),
        "<article class=\"row\"><span>{{name}}</span></article>",
    )?;
    fs::write(
        root.join("route-detail/route-detail.html"),
        "<section class=\"detail\"><h2>{{detail}}</h2></section>",
    )?;

    let built = build(BuildOptions {
        app_dir: root.to_path_buf(),
        entry: "index.html".into(),
        plugin: Some(Plugin::WebUI),
        ..Default::default()
    })?;

    // Build-time classification:
    assert!(
        built.protocol.components["hero-header"].ssr_only_html,
        "non-structural top-level SSR component must be proven SSR-only"
    );
    assert!(
        !built.protocol.components["page-shell"].ssr_only_html,
        "structural-block owner (<for>) must keep root h for reconnect remounts"
    );
    assert!(
        !built.protocol.components["row-card"].ssr_only_html,
        "component inside <for> is client-instantiable"
    );
    assert!(
        !built.protocol.components["route-detail"].ssr_only_html,
        "component inside <route> is client-instantiable"
    );

    // Protocol.bin still retains full `h` for partial navigation / tooling.
    let proto_hero: serde_json::Value =
        serde_json::from_str(&built.protocol.components["hero-header"].template_json)?;
    assert!(
        proto_hero["h"]
            .as_str()
            .is_some_and(|h| h.contains("Static marketing copy")),
        "protocol.bin must keep full template HTML"
    );

    // Initial buffered SSR `#webui-data` elides `hero-header.h`, keeps structural owner `page-shell.h`
    // and keeps `row-card.h` intact.
    let protocol = Protocol::from_protobuf(&built.protocol_bytes)?;
    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
    let state = serde_json::json!({
        "title": "Contacts",
        "items": [{ "name": "Ada" }],
    });
    let html = render_html(&handler, &protocol, &state)?;
    let data = extract_webui_data(&html)?;
    assert_eq!(data["templates"]["hero-header"]["h"], "");
    assert_eq!(data["templates"]["hero-header"]["se"], 1);
    assert!(
        data["templates"]["page-shell"]["h"]
            .as_str()
            .is_some_and(|h| h.contains("<main>")),
        "structural <for> owner must retain root h for reconnects"
    );
    assert!(
        data["templates"]["row-card"]["h"]
            .as_str()
            .is_some_and(|h| h.contains("article")),
        "client-instantiable <row-card> must keep full h"
    );

    // Explicit opt-out (`keep_client_templates: true`) keeps root `h` AND enables FEATURE_CLIENT_MOUNT.
    let kept = build(BuildOptions {
        app_dir: root.to_path_buf(),
        entry: "index.html".into(),
        plugin: Some(Plugin::WebUI),
        keep_client_templates: true,
        ..Default::default()
    })?;
    assert!(!kept.protocol.components["hero-header"].ssr_only_html);
    assert_ne!(kept.runtime_features & webui::FEATURE_CLIENT_MOUNT, 0);
    let kept_protocol = Protocol::from_protobuf(&kept.protocol_bytes)?;
    let kept_html = render_html(&handler, &kept_protocol, &state)?;
    let kept_data = extract_webui_data(&kept_html)?;
    assert!(
        kept_data["templates"]["hero-header"]["h"]
            .as_str()
            .is_some_and(|h| h.contains("Static marketing copy")),
        "--keep-client-templates opt-out must retain root h"
    );
    assert!(kept_data["templates"]["hero-header"].get("se").is_none());
    assert!(
        html.len() < kept_html.len(),
        "elided SSR HTML ({}) must be smaller than kept HTML ({})",
        html.len(),
        kept_html.len()
    );
    Ok(())
}

#[test]
fn component_asset_root_sharing_static_entry_component_keeps_external_template_and_asset_features(
) -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::create_dir_all(root.join("shared-badge"))?;
    fs::create_dir_all(root.join("deferred-dialog"))?;

    fs::write(
        root.join("index.html"),
        "<!doctype html><html><body><shared-badge></shared-badge></body></html>",
    )?;
    fs::write(
        root.join("shared-badge/shared-badge.html"),
        "<span class=\"badge\">Shared</span>",
    )?;
    fs::write(
        root.join("deferred-dialog/deferred-dialog.html"),
        "<section><shared-badge></shared-badge>\
         <for each=\"x in items\"><p>{{x}}</p></for></section>",
    )?;

    let built = build(BuildOptions {
        app_dir: root.to_path_buf(),
        entry: "index.html".into(),
        plugin: Some(Plugin::WebUI),
        dom: webui::DomStrategy::Light,
        component_asset_roots: vec!["deferred-dialog".into()],
        ..Default::default()
    })?;

    // Shared external component must NOT be marked ssr_only_html or inert_ssr_only
    // because deferred-dialog instantiates it client-side via externalComponents.
    let shared = &built.protocol.components["shared-badge"];
    assert!(
        !shared.ssr_only_html,
        "shared external asset dep must keep root h"
    );
    assert!(
        !shared.inert_ssr_only,
        "shared external asset dep must not be dropped from #webui-data"
    );

    // Asset-only `<for>` must be captured in runtime_features before entry pruning.
    assert_ne!(built.runtime_features & webui::FEATURE_FOR, 0);
    assert_ne!(built.runtime_features & webui::FEATURE_CLIENT_MOUNT, 0);

    let protocol = Protocol::from_protobuf(&built.protocol_bytes)?;
    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
    let html = render_html(&handler, &protocol, &serde_json::json!({}))?;
    let data = extract_webui_data(&html)?;
    assert!(
        data["templates"]["shared-badge"]["h"]
            .as_str()
            .is_some_and(|h| h.contains("Shared")),
        "external component must keep full h in entry #webui-data.templates: {data}"
    );
    Ok(())
}

#[test]
fn completely_inert_ssr_only_scriptless_component_is_omitted_from_initial_webui_data_templates(
) -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::create_dir_all(root.join("static-banner"))?;
    fs::create_dir_all(root.join("live-counter"))?;

    fs::write(
        root.join("index.html"),
        "<!doctype html><html><body>\
         <static-banner></static-banner>\
         <live-counter></live-counter>\
         </body></html>",
    )?;
    fs::write(
        root.join("static-banner/static-banner.html"),
        "<header class=\"hero\"><h1>Welcome</h1><p>Zero bindings, zero script, zero CSS.</p></header>",
    )?;
    fs::write(
        root.join("live-counter/live-counter.html"),
        "<button @click=\"{inc()}\">{{count}}</button>",
    )?;
    fs::write(
        root.join("live-counter/live-counter.css"),
        "button { color: navy; }\n",
    )?;
    fs::write(
        root.join("live-counter/live-counter.ts"),
        "import { WebUIElement, observable } from '@microsoft/webui-framework';\n\
         export class LiveCounter extends WebUIElement {\n\
           @observable count = 0;\n\
           inc() { this.count++; }\n\
         }\n\
         LiveCounter.define('live-counter');\n",
    )?;

    let built = build(BuildOptions {
        app_dir: root.to_path_buf(),
        entry: "index.html".into(),
        plugin: Some(Plugin::WebUI),
        dom: webui::DomStrategy::Light,
        css: webui::CssStrategy::Link,
        ..Default::default()
    })?;

    // Styleless inert static scriptless host + SSR-only <live-counter> island need only FEATURE_HYDRATE.
    assert_eq!(built.runtime_features, webui::FEATURE_HYDRATE);

    // protocol.bin retains full template_json for static-banner.
    assert!(
        built.protocol.components["static-banner"]
            .template_json
            .contains("Welcome"),
        "protocol.bin must retain static-banner metadata"
    );

    // Initial buffered SSR HTML keeps semantic <static-banner>, omits it from
    // #webui-data.templates completely, and keeps live-counter.
    let protocol = Protocol::from_protobuf(&built.protocol_bytes)?;
    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
    let html = render_html(&handler, &protocol, &serde_json::json!({ "count": 5 }))?;
    assert!(html.contains("<static-banner>"));
    let data = extract_webui_data(&html)?;
    assert!(
        data["templates"].get("static-banner").is_none(),
        "inert SSR-only scriptless component must be omitted from #webui-data.templates: {data}"
    );
    assert!(data["templates"].get("live-counter").is_some());
    Ok(())
}

#[test]
fn component_assets_only_entry_without_ssr_components_omits_feature_hydrate() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::create_dir_all(root.join("client-card"))?;

    fs::write(
        root.join("index.html"),
        "<!doctype html><html><body><div id=\"app\"></div></body></html>",
    )?;
    fs::write(
        root.join("client-card/client-card.html"),
        "<section><if condition=\"open\"><p>{{title}}</p></if></section>",
    )?;
    fs::write(
        root.join("client-card/client-card.ts"),
        "import { WebUIElement, observable } from '@microsoft/webui-framework';\n\
         export class ClientCard extends WebUIElement {\n\
           @observable open = true;\n\
           @observable title = 'Hi';\n\
         }\n\
         ClientCard.define('client-card');\n",
    )?;

    let built = build(BuildOptions {
        app_dir: root.to_path_buf(),
        entry: "index.html".into(),
        plugin: Some(Plugin::WebUI),
        dom: webui::DomStrategy::Light,
        component_asset_roots: vec!["client-card".into()],
        ..Default::default()
    })?;

    assert_eq!(
        built.runtime_features & webui::FEATURE_HYDRATE,
        0,
        "pure client-mount component-assets entry must omit FEATURE_HYDRATE (got {})",
        built.runtime_features
    );
    assert_ne!(built.runtime_features & webui::FEATURE_CLIENT_MOUNT, 0);
    assert_ne!(built.runtime_features & webui::FEATURE_CONDITIONS, 0);
    Ok(())
}
