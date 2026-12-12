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
fn always_passed_attr_keys_are_omitted_from_initial_state_while_nullable_dynamic_observable_boolean_and_navigation_keys_stay(
) -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::create_dir_all(root.join("hero-card"))?;

    fs::write(
        root.join("index.html"),
        "<!doctype html><html><body>\
         <hero-card heading=\"Static Enterprise Hero\" cta-href=\"/enterprise/{{slug}}?ref=hero-banner\" \
         subtitle=\"{{subtitle}}\" ?featured=\"{{featured}}\"></hero-card>\
         </body></html>",
    )?;
    fs::write(
        root.join("hero-card/hero-card.html"),
        "<article><h1>{{heading}}</h1><a href=\"{{ctaHref}}\">{{summary}}</a>\
         <p>{{subtitle}}</p><span>{{featured}}</span></article>",
    )?;
    fs::write(
        root.join("hero-card/hero-card.ts"),
        "import { WebUIElement, attr, observable } from '@microsoft/webui-framework';\n\
         export class HeroCard extends WebUIElement {\n\
           @attr heading = '';\n\
           @attr({ attribute: 'cta-href' }) ctaHref = '/';\n\
           @attr subtitle: string | null = 'fallback';\n\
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
    // `heading` (static literal) and `ctaHref` (mixed template) always serialize -> omitted from hydration_keys.
    // `subtitle` (bare dynamic `{{subtitle}}`, omitted when null), `featured` (boolean), and `summary` (@observable) stay.
    assert_eq!(comp.hydration_keys, vec!["featured", "subtitle", "summary"]);
    // Navigation keys remain complete for partial navigation.
    assert_eq!(
        comp.navigation_keys,
        vec!["ctaHref", "featured", "heading", "subtitle", "summary"]
    );

    let protocol = Protocol::from_protobuf(&built.protocol_bytes)?;
    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
    let state = serde_json::json!({
        "heading": "State heading that must not duplicate static attribute",
        "ctaHref": "/ignored-when-attr-serialized",
        "slug": "pricing",
        "subtitle": null,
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
        "static reflected heading must not duplicate in #webui-data.state: {}",
        data["state"]
    );
    assert!(
        data["state"].get("ctaHref").is_none(),
        "template-serialized ctaHref must not duplicate in #webui-data.state: {}",
        data["state"]
    );
    // Null bare-dynamic subtitle is preserved in state because the handler omitted the HTML attribute.
    assert_eq!(data["state"]["subtitle"], serde_json::Value::Null);
    assert_eq!(data["state"]["featured"], true);
    assert_eq!(data["state"]["summary"], "Observable body copy");
    assert!(writer.0.contains(r#"heading="Static Enterprise Hero""#));
    assert!(
        writer.0.contains("cta-href=\"")
            && writer.0.contains("enterprise")
            && writer.0.contains("pricing?ref=hero-banner"),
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
         <stat-pill label=\"Throughput\" value=\"{{rate}} GiB/s\"></stat-pill>\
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
    let state = serde_json::json!({ "label": "Throughput", "value": "1.8 GiB/s", "rate": "1.8" });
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

#[test]
fn attr_dedup_preserves_reactive_if_branch_template_reads_and_leading_uppercase_kebab_name(
) -> TestResult {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::create_dir_all(root.join("expand-box"))?;

    // `expanded="no"` is guaranteed to serialize, so `expanded` is pruned from hydration_keys,
    // yet `expanded` is still a reactive `@attr` controlling `<if condition="expanded">` — so
    // `message` inside the closed branch MUST stay in initial state!
    // Meanwhile `title="Static"` does NOT match `@attr Title` (whose runtime attribute is `-title`),
    // so `Title` MUST stay in hydration_keys.
    fs::write(
        root.join("index.html"),
        "<!doctype html><html><body>\
         <expand-box expanded=\"\" title=\"WrongCase\"></expand-box>\
         </body></html>",
    )?;
    fs::write(
        root.join("expand-box/expand-box.html"),
        "<section><button @click=\"{toggle()}\">{{Title}}</button>\
         <if condition=\"expanded\"><p>{{message}}</p></if></section>",
    )?;
    fs::write(
        root.join("expand-box/expand-box.ts"),
        "import { WebUIElement, attr } from '@microsoft/webui-framework';\n\
         export class ExpandBox extends WebUIElement {\n\
           @attr expanded = '';\n\
           @attr Title = '';\n\
           toggle() { this.expanded = this.expanded ? '' : 'open'; }\n\
         }\n\
         ExpandBox.define('expand-box');\n",
    )?;

    let built = build(BuildOptions {
        app_dir: root.to_path_buf(),
        entry: "index.html".into(),
        plugin: Some(Plugin::WebUI),
        ..Default::default()
    })?;
    let comp = &built.protocol.components["expand-box"];
    // `expanded` was deduplicated from hydration_keys, while `Title` stayed (runtime attr is `-title`).
    assert!(
        !comp.hydration_keys.iter().any(|k| k == "expanded"),
        "static expanded attr should be deduplicated: {:?}",
        comp.hydration_keys
    );
    assert!(
        comp.hydration_keys.iter().any(|k| k == "Title"),
        "@attr Title maps to -title (not title) so Title must stay: {:?}",
        comp.hydration_keys
    );

    // Rendering proves `message` (inside the closed `<if condition="expanded">` branch)
    // survived in the hydration read plan because `finalize_hydration_reads` ran BEFORE `attr_dedup`!
    let protocol = Protocol::from_protobuf(&built.protocol_bytes)?;
    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
    let state = serde_json::json!({
        "expanded": "",
        "Title": "Heading",
        "message": "Deferred panel copy",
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
        data["state"].get("expanded").is_none(),
        "static expanded attr must not duplicate in #webui-data.state: {}",
        data["state"]
    );
    assert_eq!(data["state"]["Title"], "Heading");
    assert_eq!(
        data["state"]["message"], "Deferred panel copy",
        "reactive <if> branch read `message` must stay in initial #webui-data.state: {}",
        data["state"]
    );
    Ok(())
}
