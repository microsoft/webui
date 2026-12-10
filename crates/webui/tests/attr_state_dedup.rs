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
fn always_passed_attr_keys_are_omitted_from_initial_state_while_observable_boolean_and_navigation_keys_stay(
) -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::create_dir_all(root.join("hero-card"))?;

    fs::write(
        root.join("index.html"),
        "<!doctype html><html><body>\
         <hero-card heading=\"{{heading}}\" cta-href=\"{{ctaHref}}\" ?featured=\"{{featured}}\"></hero-card>\
         </body></html>",
    )?;
    fs::write(
        root.join("hero-card/hero-card.html"),
        "<article><h1>{{heading}}</h1><a href=\"{{ctaHref}}\">{{summary}}</a><span>{{featured}}</span></article>",
    )?;
    fs::write(
        root.join("hero-card/hero-card.ts"),
        "import { WebUIElement, attr, observable } from '@microsoft/webui-framework';\n\
         export class HeroCard extends WebUIElement {\n\
           @attr heading = '';\n\
           @attr({ attribute: 'cta-href' }) ctaHref = '/';\n\
           @attr({ mode: 'boolean' }) featured = false;\n\
           @observable summary = '';\n\
         }\n\
         HeroCard.define('hero-card');\n",
    )?;

    let built = build(BuildOptions {
        app_dir: root.to_path_buf(),
        entry: "index.html".into(),
        plugin: Some(Plugin::WebUI),
        ..Default::default()
    })?;

    let comp = &built.protocol.components["hero-card"];
    // `heading` and `ctaHref` are always passed via HTML attributes -> omitted from hydration_keys.
    // `featured` (boolean @attr) and `summary` (@observable) stay in hydration_keys.
    assert_eq!(comp.hydration_keys, vec!["featured", "summary"]);
    // Navigation keys remain complete for partial navigation.
    assert_eq!(
        comp.navigation_keys,
        vec!["ctaHref", "featured", "heading", "summary"]
    );

    let protocol = Protocol::from_protobuf(&built.protocol_bytes)?;
    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
    let state = serde_json::json!({
        "heading": "A very long SSR hero heading that should live only in the HTML attribute",
        "ctaHref": "/enterprise/pricing?ref=hero-banner",
        "featured": true,
        "summary": "Observable body copy",
    });
    let mut writer = CaptureWriter::default();
    handler.render(
        &protocol,
        &state,
        &RenderOptions::new("index.html", "/"),
        &mut writer,
    )?;
    let data = extract_webui_data(&writer.0)?;
    assert!(
        data["state"].get("heading").is_none(),
        "attribute-reflected heading must not duplicate in #webui-data.state: {}",
        data["state"]
    );
    assert!(
        data["state"].get("ctaHref").is_none(),
        "attribute-reflected ctaHref must not duplicate in #webui-data.state: {}",
        data["state"]
    );
    assert_eq!(data["state"]["featured"], true);
    assert_eq!(data["state"]["summary"], "Observable body copy");
    // Host element carries the reflected attributes in SSR HTML.
    assert!(writer.0.contains(
        r#"heading="A very long SSR hero heading that should live only in the HTML attribute""#
    ));
    assert!(
        writer.0.contains("cta-href=\"") && writer.0.contains("hero-banner"),
        "expected reflected cta-href attribute in SSR HTML: {}",
        writer.0
    );
    Ok(())
}

#[test]
fn pure_attr_component_omits_webui_data_state_object_completely() -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::create_dir_all(root.join("stat-pill"))?;

    fs::write(
        root.join("index.html"),
        "<!doctype html><html><body>\
         <stat-pill label=\"{{label}}\" value=\"{{value}}\"></stat-pill>\
         </body></html>",
    )?;
    fs::write(
        root.join("stat-pill/stat-pill.html"),
        "<span>{{label}}: {{value}}</span>",
    )?;
    fs::write(
        root.join("stat-pill/stat-pill.ts"),
        "import { WebUIElement, attr } from '@microsoft/webui-framework';\n\
         export class StatPill extends WebUIElement {\n\
           @attr label = '';\n\
           @attr value = '';\n\
         }\n\
         StatPill.define('stat-pill');\n",
    )?;

    let built = build(BuildOptions {
        app_dir: root.to_path_buf(),
        entry: "index.html".into(),
        plugin: Some(Plugin::WebUI),
        ..Default::default()
    })?;
    let comp = &built.protocol.components["stat-pill"];
    assert!(comp.hydration_keys.is_empty());
    assert_eq!(
        comp.hydration_mode,
        webui_protocol::StateProjectionMode::None as i32
    );

    let protocol = Protocol::from_protobuf(&built.protocol_bytes)?;
    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
    let state = serde_json::json!({ "label": "Throughput", "value": "1.8 GiB/s" });
    let mut writer = CaptureWriter::default();
    handler.render(
        &protocol,
        &state,
        &RenderOptions::new("index.html", "/"),
        &mut writer,
    )?;
    let data = extract_webui_data(&writer.0)?;
    assert_eq!(
        data["state"],
        serde_json::json!({}),
        "pure @attr component must serialize empty #webui-data.state: {data}"
    );
    Ok(())
}
