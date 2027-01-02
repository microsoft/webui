// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Automated Rust↔Node byte-for-byte differential parity test suite.
//!
//! Compiles each fixture through the real WebUI compiler (`webui::build`) into
//! `protocol.bin`, emits the AOT JS ESM SSR module directly from the compiled
//! `WebUIProtocol` IR (`webui_codegen_js::emit_from_bytes`), runs BOTH Rust
//! `webui-handler` AND the generated JS module in Node.js (and Bun when
//! available), and asserts exact byte-for-byte equality across:
//! - Escaping & XSS / script-breakout characters
//! - Condition expressions & truthiness edge cases
//! - Single, nested, and recursive `<for>` loops
//! - Components, attributes, and shadowed-absent unresolved props
//! - Light DOM, DSD Shadow DOM, CSS strategies (`Link`, `Style`, `Module`),
//!   CSS bundling, inline CSS dedup, `css: null` harvesting, and `--asset-base`
//! - CSP nonces and host injections (`headInject`, `bodyInject`, `$webui`)
//! - Routes, nested `<outlet />`, `renderPartial`, `renderComponentTemplates`, `tokens`
//! - Progressive `<boundary>` streaming (`start`, `resume`, `resumeCurrent`,
//!   `advance`, `update`, keyed occurrences, component spans, `data-ws-style`)
//! - Realistic 100-item × 20-field dynamic SSR workload

#![allow(clippy::disallowed_methods)]

use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::BuildHasher;
use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};
use tempfile::TempDir;
use webui::{
    build, emit_js_ssr_from_bytes as emit_from_bytes, BuildOptions, CssStrategy, DomStrategy,
    JsSsrOptions, JsSsrPlugin, Plugin,
};
use webui_handler::plugin::webui::WebUIHydrationPlugin;
use webui_handler::{
    BoundaryInstanceId, BoundaryMode, Protocol, RenderOptions, ResponseWriter, SessionOptions,
    StreamingSession, WebUIHandler,
};

fn test_nonce() -> String {
    format!("{:016x}", RandomState::new().hash_one(std::process::id()))
}

#[derive(Default)]
struct StringWriter(String);

impl ResponseWriter for StringWriter {
    fn write(&mut self, content: &str) -> webui_handler::Result<()> {
        self.0.push_str(content);
        Ok(())
    }
    fn end(&mut self) -> webui_handler::Result<()> {
        Ok(())
    }
}

struct FixtureConfig<'a> {
    css: CssStrategy,
    dom: DomStrategy,
    css_bundle: bool,
    plugin: Option<Plugin>,
    asset_base: Option<&'a str>,
}

struct CompiledFixture {
    _dir: TempDir,
    protocol_bytes: Vec<u8>,
    protocol: Protocol,
    js_path: std::path::PathBuf,
    plugin: Option<Plugin>,
}

impl CompiledFixture {
    fn build(files: &[(&str, &str)], cfg: FixtureConfig<'_>) -> Self {
        let dir = TempDir::new().expect("tempdir");
        let app_dir = dir.path().join("app");
        for (name, content) in files {
            let path = app_dir.join(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).expect("create_dir_all");
            }
            fs::write(&path, content).expect("write fixture file");
        }

        let res = build(BuildOptions {
            app_dir,
            entry: "index.html".to_owned(),
            css: cfg.css,
            dom: cfg.dom,
            css_bundle: cfg.css_bundle,
            plugin: cfg.plugin,
            asset_base: cfg.asset_base.map(str::to_owned),
            ..BuildOptions::default()
        })
        .expect("webui::build");

        let js_plugin = match cfg.plugin {
            Some(Plugin::WebUI) => JsSsrPlugin::WebUI,
            None => JsSsrPlugin::None,
            Some(other) => panic!("unsupported plugin {other}"),
        };

        // Compile strictly from `protocol_bytes` (`protocol.bin`), never raw HTML.
        let js_code = emit_from_bytes(
            &res.protocol_bytes,
            &JsSsrOptions {
                default_entry: "index.html".to_owned(),
                plugin: js_plugin,
            },
        )
        .expect("emit_from_bytes");

        // Zero eval / new Function invariant.
        assert!(
            !js_code.contains("new Function("),
            "generated JS must not use new Function"
        );
        assert!(!js_code.contains("eval("), "generated JS must not use eval");

        let js_path = dir.path().join("protocol.ssr.mjs");
        fs::write(&js_path, &js_code).expect("write ssr.mjs");

        let protocol = Protocol::from_bytes(&res.protocol_bytes).expect("decode protocol");

        Self {
            _dir: dir,
            protocol_bytes: res.protocol_bytes,
            protocol,
            js_path,
            plugin: cfg.plugin,
        }
    }

    fn handler(&self) -> WebUIHandler {
        match self.plugin {
            Some(Plugin::WebUI) => {
                WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()))
            }
            _ => WebUIHandler::new(),
        }
    }

    fn rust_render(&self, state: &Value, opts: &RenderOptions<'_>) -> String {
        let mut writer = StringWriter::default();
        self.handler()
            .render(&self.protocol, state, opts, &mut writer)
            .expect("rust render");
        writer.0
    }
}

/// Run a JS snippet in Node against `js_path` and parse stdout JSON.
fn run_node_cases(js_path: &Path, cases: &Value) -> Value {
    let dir = js_path.parent().expect("parent");
    let runner_path = dir.join("_runner.mjs");
    let cases_path = dir.join("_cases.json");
    fs::write(
        &cases_path,
        serde_json::to_string(cases).expect("cases json"),
    )
    .expect("write cases");

    let runner = r#"
import fs from "node:fs";
import { pathToFileURL } from "node:url";

const [modPath, casesPath] = process.argv.slice(2);
const mod = await import(pathToFileURL(modPath).href);
const cases = JSON.parse(fs.readFileSync(casesPath, "utf8"));
const results = [];

const resolveInput = (obj, strKey, bytesKey, valKey) => {
  if (obj[bytesKey] !== undefined) return new TextEncoder().encode(obj[bytesKey]);
  if (obj[strKey] !== undefined) return obj[strKey];
  return obj[valKey];
};

for (const c of cases) {
  if (c.kind === "render") {
    const st = resolveInput(c, "stateString", "stateBytes", "state");
    const html = mod.render(st, c.options);
    const bytes = mod.renderToBytes(st, c.options);
    const decoded = Buffer.from(bytes).toString("utf8");
    if (decoded !== html) {
      throw new Error(`renderToBytes diverged from render for ${c.name}`);
    }
    results.push({ name: c.name, html });
  } else if (c.kind === "partial") {
    const st = resolveInput(c, "stateString", "stateBytes", "state");
    const json = mod.renderPartial(st, c.entry, c.requestPath, c.inventory);
    results.push({ name: c.name, json });
  } else if (c.kind === "tokens") {
    results.push({ name: c.name, tokens: mod.tokens() });
  } else if (c.kind === "stream") {
    const session = mod.streamResponse(c.options);
    const steps = [];
    const saved = Object.create(null);
    for (const op of c.ops) {
      if (op.op === "start") {
        const st = resolveInput(op, "stateString", "stateBytes", "state");
        if (op.saveAs) saved[op.saveAs] = st;
        const s = session.start(st);
        steps.push({ bytes: Buffer.from(s.bytes).toString("utf8"), done: s.done, boundary: s.boundary ?? null, deferredCount: session.deferredCount() });
      } else if (op.op === "resume") {
        const st = resolveInput(op, "stateString", "stateBytes", "state");
        if (op.saveAs) saved[op.saveAs] = st;
        const s = session.resume(op.id, st, op.mode);
        steps.push({ bytes: Buffer.from(s.bytes).toString("utf8"), done: s.done, boundary: s.boundary ?? null, deferredCount: session.deferredCount() });
      } else if (op.op === "mutateSaved") {
        let cur = saved[op.target];
        for (let i = 0; i < op.path.length - 1; i++) cur = cur[op.path[i]];
        cur[op.path[op.path.length - 1]] = op.value;
      } else if (op.op === "resumeCurrent") {
        const s = session.resumeCurrent(op.id, op.mode);
        steps.push({ bytes: Buffer.from(s.bytes).toString("utf8"), done: s.done, boundary: s.boundary ?? null, deferredCount: session.deferredCount() });
      } else if (op.op === "advance") {
        const s = session.advance();
        steps.push({ bytes: Buffer.from(s.bytes).toString("utf8"), done: s.done, boundary: s.boundary ?? null, deferredCount: session.deferredCount() });
      } else if (op.op === "update") {
        const pt = resolveInput(op, "patchString", "patchBytes", "patch");
        const b = session.update(op.id, pt);
        steps.push({ bytes: Buffer.from(b).toString("utf8"), deferredCount: session.deferredCount() });
      }
    }
    results.push({ name: c.name, steps });
  }
}
process.stdout.write(JSON.stringify(results));
"#;
    fs::write(&runner_path, runner).expect("write runner");

    let output = Command::new("node")
        .arg(&runner_path)
        .arg(js_path)
        .arg(&cases_path)
        .output()
        .expect("spawn node");
    assert!(
        output.status.success(),
        "node runner failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("parse node output JSON")
}

/// Assert exact byte-for-byte HTML equality with helpful diff context on mismatch.
fn assert_html_eq(label: &str, js_html: &str, rust_html: &str) {
    if js_html != rust_html {
        let diff_pos = js_html
            .bytes()
            .zip(rust_html.bytes())
            .position(|(a, b)| a != b)
            .unwrap_or_else(|| js_html.len().min(rust_html.len()));
        let start = diff_pos.saturating_sub(60);
        let js_slice = &js_html[js_html.floor_char_boundary(start)
            ..js_html.ceil_char_boundary((diff_pos + 120).min(js_html.len()))];
        let rust_slice = &rust_html[rust_html.floor_char_boundary(start)
            ..rust_html.ceil_char_boundary((diff_pos + 120).min(rust_html.len()))];
        panic!(
            "Byte-for-byte mismatch in [{label}] at byte {diff_pos} (js len={}, rust len={}):\n  JS  : {js_slice:?}\n  RUST: {rust_slice:?}",
            js_html.len(),
            rust_html.len()
        );
    }
}

/// Assert exact JSON equality (strict byte-for-byte when `!serde_json_preserves_order()`,
/// and exact value equality when workspace feature unification enables `preserve_order`).
fn assert_json_parity(label: &str, js_json: &str, rust_json: &str) {
    if !webui_handler::serde_json_preserves_order() {
        assert_html_eq(label, js_json, rust_json);
    } else {
        let jv: Value = serde_json::from_str(js_json).expect("js json");
        let rv: Value = serde_json::from_str(rust_json).expect("rust json");
        assert_eq!(jv, rv, "JSON value mismatch in [{label}]");
    }
}

/// Assert byte-for-byte HTML parity for routed documents (splitting `#webui-data`
/// JSON comparison when workspace feature unification enables `serde_json/preserve_order`,
/// which changes `RouteChainEntry::to_json` key order from alphabetical to insertion order).
fn assert_route_html_parity(label: &str, js_html: &str, rust_html: &str) {
    if !webui_handler::serde_json_preserves_order() {
        assert_html_eq(label, js_html, rust_html);
    } else {
        let split_tag = "<script type=\"application/json\" id=\"webui-data\">";
        let (j_pre, j_rest) = js_html.split_once(split_tag).expect("js webui-data");
        let (r_pre, r_rest) = rust_html.split_once(split_tag).expect("rust webui-data");
        assert_html_eq(&format!("{label} markup"), j_pre, r_pre);
        let (j_json, j_suf) = j_rest.split_once("</script>").expect("js script close");
        let (r_json, r_suf) = r_rest.split_once("</script>").expect("rust script close");
        assert_html_eq(&format!("{label} suffix"), j_suf, r_suf);
        assert_json_parity(&format!("{label} bootstrap"), j_json, r_json);
    }
}

/// Assert byte-for-byte parity for streamed chunks that may contain routed
/// `data-webui-boundary` JSON records (splitting embedded record JSON comparison
/// when workspace feature unification enables `serde_json/preserve_order`).
fn assert_route_stream_chunk_parity(label: &str, js_chunk: &str, rust_chunk: &str) {
    if !webui_handler::serde_json_preserves_order() {
        assert_html_eq(label, js_chunk, rust_chunk);
        return;
    }
    const OPEN: &str = "<script type=\"application/json\" data-webui-boundary";
    const CLOSE: &str = "</script>";
    let mut j_rem = js_chunk;
    let mut r_rem = rust_chunk;
    let mut rec = 0usize;
    while let Some((j_pre, j_after_open)) = j_rem.split_once(OPEN) {
        let (r_pre, r_after_open) = r_rem
            .split_once(OPEN)
            .unwrap_or_else(|| panic!("missing streaming boundary record {rec} in rust [{label}]"));
        assert_html_eq(&format!("{label} pre-{rec}"), j_pre, r_pre);
        let (j_attrs, j_after_gt) = j_after_open.split_once('>').expect("js script open close");
        let (r_attrs, r_after_gt) = r_after_open
            .split_once('>')
            .expect("rust script open close");
        assert_html_eq(&format!("{label} attrs-{rec}"), j_attrs, r_attrs);
        let (j_json, j_rest) = j_after_gt.split_once(CLOSE).expect("js script close");
        let (r_json, r_rest) = r_after_gt.split_once(CLOSE).expect("rust script close");
        assert_json_parity(&format!("{label} record-{rec}"), j_json, r_json);
        j_rem = j_rest;
        r_rem = r_rest;
        rec += 1;
    }
    assert_html_eq(&format!("{label} tail"), j_rem, r_rem);
}

#[test]
fn parity_escaping_xss_and_raw_bindings() {
    let files = [(
        "index.html",
        r#"<!DOCTYPE html>
<html>
<head><title>{{title}}</title><style>.x{content:"{{{cssVal}}}"}</style></head>
<body>
  <p>{{xss}}</p>
  <a href="{{url}}" title="prefix/{{slug}}?q={{query}}" data-raw="{{plain}}">{{unicode}}</a>
  <input type="text" value="{{formVal}}" />
  <div class="raw">{{{rawHtml}}}</div>
  <div class="raw2">{{{rawHtml2}}}</div>
  <span class="scalars">{{num}}|{{neg}}|{{flt}}|{{boolT}}|{{boolF}}|{{nul}}|{{missing}}|{{arr}}|{{obj}}</span>
  <span data-num="{{num}}" data-bool="{{boolF}}" data-empty="{{empty}}" data-null="{{nul}}" data-missing="{{missing}}"></span>
</body>
</html>"#,
    )];

    let state = json!({
        "arr": [1, "a&b"],
        "boolF": false,
        "boolT": true,
        "cssVal": "ok",
        "empty": "",
        "flt": 3.25,
        "formVal": "line1\r\nline2 & \"<script>'/",
        "neg": -42,
        "nul": null,
        "num": 0,
        "obj": { "a": 1, "b": "</script>" },
        "plain": "safe-value",
        "query": "a&b=c/d'e\"f<g>h",
        "rawHtml": "<b>trusted &amp; bold</b>",
        "rawHtml2": "<i>second raw</i>",
        "slug": "x/y\"z",
        "title": "XSS & </script><script>alert(1)</script>",
        "unicode": "こんにちは 🙂 & <>\"'/",
        "url": "https://example.com/a?b=1&c=\"<tag>'",
        "xss": "<script>alert('xss')</script>\" & /"
    });

    for plugin in [None, Some(Plugin::WebUI)] {
        let fx = CompiledFixture::build(
            &files,
            FixtureConfig {
                css: CssStrategy::Style,
                dom: DomStrategy::Light,
                css_bundle: false,
                plugin,
                asset_base: None,
            },
        );
        let rust_html = fx.rust_render(&state, &RenderOptions::new("index.html", "/"));
        let res = run_node_cases(
            &fx.js_path,
            &json!([{ "kind": "render", "name": "xss", "state": state }]),
        );
        let js_html = res[0]["html"].as_str().expect("js html");
        assert_html_eq(&format!("escaping plugin={plugin:?}"), js_html, &rust_html);
    }
}

#[test]
fn parity_expressions_truthiness_and_conditions() {
    let files = [(
        "index.html",
        r#"<!DOCTYPE html><html><head></head><body>
  <if condition="emptyStr">E1</if>
  <if condition="!emptyStr">E2</if>
  <if condition="emptyArr">E3</if>
  <if condition="!emptyArr">E4</if>
  <if condition="emptyObj">E5</if>
  <if condition="!emptyObj">E6</if>
  <if condition="nonEmptyArr">E7</if>
  <if condition="nonEmptyObj">E8</if>
  <if condition="zero">E9</if>
  <if condition="!zero">E10</if>
  <if condition="missing">E11</if>
  <if condition="!missing">E12</if>
  <if condition="status == 'active'">P1</if>
  <if condition="status != 'inactive'">P2</if>
  <if condition="count > 5 && count <= 10">P3</if>
  <if condition="count < 5 || status == 'active'">P4</if>
  <if condition="missing == 'active' || status == 'active'">P6</if>
  <if condition="status == 'active' || missing == 'active'">P7</if>
  <if condition="!missing && status == 'active'">P8</if>
  <if condition="utf8Str.length == 5">U1</if>
  <if condition="nonEmptyArr.length == 2">U2</if>
  <if condition="nonEmptyArr.0">U3</if>
  <button ?disabled="{{count == 10}}" ?data-ok="{{status == 'active' && nonEmptyObj}}">Go</button>
</body></html>"#,
    )];

    let state = json!({
        "count": 10,
        "emptyArr": [],
        "emptyObj": {},
        "emptyStr": "",
        "nonEmptyArr": [1, 2],
        "nonEmptyObj": { "k": 1 },
        "status": "active",
        "utf8Str": "A\u{1f642}",
        "zero": 0
    });

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Link,
            dom: DomStrategy::Light,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );
    let rust_html = fx.rust_render(&state, &RenderOptions::new("index.html", "/"));
    let res = run_node_cases(
        &fx.js_path,
        &json!([{ "kind": "render", "name": "cond", "state": state }]),
    );
    assert_html_eq("expressions", res[0]["html"].as_str().unwrap(), &rust_html);
}

#[test]
fn parity_loops_nested_and_recursive_tree() {
    let files = [(
        "index.html",
        r#"<!DOCTYPE html><html><head></head><body>
  <ul>
    <for each="group in groups">
      <li data-g="{{group.name}}">
        <span>{{prefix}}: {{group.name}} ({{group.items.length}})</span>
        <for each="item in group.items">
          <em ?data-hi="{{item.hi}}">{{group.name}}/{{item.label}}</em>
        </for>
      </li>
    </for>
  </ul>
  <div class="empty"><for each="x in missingList"><b>{{x}}</b></for></div>
  <div class="tree">
    <for id="tree" each="node in tree">
      <div>
        <span>{{node.name}}</span>
        <for id="tree" each="node in node.children" />
      </div>
    </for>
  </div>
</body></html>"#,
    )];

    let state = json!({
        "groups": [
            { "items": [{ "hi": true, "label": "A&1" }, { "hi": false, "label": "B<2>" }], "name": "G1" },
            { "items": [], "name": "EmptyG" }
        ],
        "prefix": "Group",
        "tree": [
            {
                "children": [
                    { "children": [], "name": "Leaf 1" },
                    { "children": [{ "children": [], "name": "Deep 2" }], "name": "Branch 2" }
                ],
                "name": "Root"
            }
        ]
    });

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Link,
            dom: DomStrategy::Light,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );
    let rust_html = fx.rust_render(&state, &RenderOptions::new("index.html", "/"));
    let res = run_node_cases(
        &fx.js_path,
        &json!([{ "kind": "render", "name": "loops", "state": state }]),
    );
    assert_html_eq(
        "loops+recursive",
        res[0]["html"].as_str().unwrap(),
        &rust_html,
    );
}

#[test]
fn parity_components_shadowed_absent_props_and_scope_isolation() {
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head></head><body>
  <badge-item class="host-cls" data-test="keep" label="{{missingProp}}" :meta="{{missingMeta}}" title="Static & Title" href="/items/{{slug}}" ?active="{{isActive}}" readonly="yes"></badge-item>
  <for each="row in rows">
    <row-card title="{{row.title}}" :tags="{{row.tags}}"></row-card>
  </for>
</body></html>"#,
        ),
        (
            "badge-item.html",
            r#"<span data-lbl="{{label}}" data-ro="{{readOnly}}">{{label}}|{{meta.secret}}|{{title}}|{{href}}|<if condition="active">ON</if></span>"#,
        ),
        (
            "row-card.html",
            r#"<article><h4>{{title}}</h4><p>{{row.title}}</p><for each="t in tags"><i>{{t}}</i></for></article>"#,
        ),
    ];

    let state = json!({
        "isActive": true,
        "label": "GLOBAL_LABEL_MUST_BE_SHADOWED",
        "meta": { "secret": "GLOBAL_META_MUST_BE_SHADOWED" },
        "row": { "title": "GLOBAL_ROW_FALLBACK" },
        "rows": [
            { "tags": ["rust", "js"], "title": "First" },
            { "tags": ["ssr"], "title": "Second" }
        ],
        "slug": "a/b"
    });

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );
    let rust_html = fx.rust_render(&state, &RenderOptions::new("index.html", "/"));
    let res = run_node_cases(
        &fx.js_path,
        &json!([{ "kind": "render", "name": "comps", "state": state }]),
    );
    let js_html = res[0]["html"].as_str().unwrap();
    assert_html_eq("components+shadowed-absent", js_html, &rust_html);
    assert!(!js_html.contains("GLOBAL_LABEL_MUST_BE_SHADOWED"));
    assert!(!js_html.contains("GLOBAL_META_MUST_BE_SHADOWED"));
}

#[test]
fn parity_css_strategies_light_shadow_dedup_bundle_and_asset_base() {
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>{{title}}</title></head><body>
  <light-box text="{{a}}"></light-box>
  <light-box text="{{b}}"></light-box>
  <shadow-card heading="{{a}}"></shadow-card>
  <shadow-card heading="{{b}}"></shadow-card>
</body></html>"#,
        ),
        (
            "light-box.html",
            r#"<template><div class="lbox">{{text}}</div></template>"#,
        ),
        (
            "light-box.css",
            ".lbox { color: var(--brandColor); padding: 4px; }",
        ),
        (
            "shadow-card.html",
            r#"<template shadowrootmode="open"><section class="scard"><h2>{{heading}}</h2><light-box text="{{heading}}"></light-box></section></template>"#,
        ),
        (
            "shadow-card.css",
            ":host { display: block; } .scard::after { content: '</StYlE>'; }",
        ),
    ];

    let state = json!({ "a": "Alpha", "b": "Beta", "title": "CSS Matrix" });
    let state_with_base = json!({
        "$webui": { "assetBase": "https://cdn.example.com/v2/", "bodyEnd": "<!--be-->", "bodyStart": "<!--bs-->", "headEnd": "<!--he-->" },
        "a": "Alpha",
        "b": "Beta",
        "title": "CSS Matrix"
    });

    for (css, css_bundle, asset_base) in [
        (CssStrategy::Link, false, Some("/static/")),
        (CssStrategy::Link, true, Some("/static/")),
        (CssStrategy::Style, false, None),
        (CssStrategy::Style, true, None),
        (CssStrategy::Module, false, None),
    ] {
        let fx = CompiledFixture::build(
            &files,
            FixtureConfig {
                css,
                dom: DomStrategy::Shadow,
                css_bundle,
                plugin: Some(Plugin::WebUI),
                asset_base,
            },
        );
        let nonce = test_nonce();
        let opts_plain = RenderOptions::new("index.html", "/");
        let opts_nonce = RenderOptions::new("index.html", "/")
            .with_nonce(&nonce)
            .with_head_inject("<meta name=\"x\" content=\"1\">")
            .with_body_inject("<div id=\"tail\"></div>");

        let r1 = fx.rust_render(&state, &opts_plain);
        let r2 = fx.rust_render(&state_with_base, &opts_nonce);
        let rust_tokens = fx.protocol.tokens().to_vec();

        let res = run_node_cases(
            &fx.js_path,
            &json!([
                { "kind": "render", "name": "plain", "state": state },
                {
                    "kind": "render",
                    "name": "nonce",
                    "state": state_with_base,
                    "options": {
                        "nonce": nonce,
                        "headInject": "<meta name=\"x\" content=\"1\">",
                        "bodyInject": "<div id=\"tail\"></div>"
                    }
                },
                { "kind": "tokens", "name": "tokens" }
            ]),
        );

        let tag = format!("css={css:?} bundle={css_bundle}");
        assert_html_eq(
            &format!("{tag} plain"),
            res[0]["html"].as_str().unwrap(),
            &r1,
        );
        assert_html_eq(
            &format!("{tag} nonce+$webui"),
            res[1]["html"].as_str().unwrap(),
            &r2,
        );
        let js_tokens: Vec<String> = serde_json::from_value(res[2]["tokens"].clone()).unwrap();
        assert_eq!(js_tokens, rust_tokens, "tokens mismatch for {tag}");
    }
}

#[test]
fn parity_routes_outlets_render_partial_and_component_templates() {
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>App</title></head><body>
  <route path="/" component="home-page" exact></route>
  <route path="/contacts" component="contacts-shell">
    <route path="./add" component="contact-add" exact></route>
    <route path="./:id" component="contact-detail" cache-tags="contact:{id},all" invalidates="all"></route>
  </route>
</body></html>"#,
        ),
        ("home-page.html", r#"<h1>Home: {{greeting}}</h1>"#),
        ("home-page.css", ":host { color: navy; }"),
        (
            "contacts-shell.html",
            r#"<div class="shell"><nav>Contacts</nav><main><outlet /></main></div>"#,
        ),
        ("contacts-shell.css", ":host { display: flex; }"),
        ("contact-add.html", r#"<h2>Add Contact</h2>"#),
        ("contact-detail.html", r#"<h2>Detail: {{contactName}}</h2>"#),
        ("contact-detail.css", ":host { padding: 8px; }"),
    ];

    let state = json!({
        "contactName": "Ada Lovelace",
        "greeting": "Hello World",
        "unused": "ignored"
    });

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Link,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );

    let paths = ["/", "/contacts/add", "/contacts/42", "/unknown"];
    let mut cases = Vec::new();
    let mut rust_renders = Vec::new();
    for p in paths {
        let r = fx.rust_render(&state, &RenderOptions::new("index.html", p));
        rust_renders.push((p, r));
        cases.push(json!({
            "kind": "render",
            "name": format!("render:{p}"),
            "state": state,
            "options": { "requestPath": p }
        }));
    }

    let state_json_str = serde_json::to_string(&state).unwrap();
    let rust_partial_cold = fx
        .protocol
        .render_partial_json(&state_json_str, "index.html", "/contacts/42", "")
        .expect("rust partial cold");
    let cold_val: Value = serde_json::from_str(&rust_partial_cold).unwrap();
    assert!(
        cold_val.get("templates").is_none(),
        "AOT-only partial must not emit templates: {rust_partial_cold}"
    );
    assert!(
        cold_val.get("inventory").is_none(),
        "AOT-only partial must not emit template inventory: {rust_partial_cold}"
    );
    let rust_partial_warm = fx
        .protocol
        .render_partial_json(&state_json_str, "index.html", "/contacts/add", "")
        .expect("rust partial warm");

    cases.push(json!({
        "kind": "partial",
        "name": "partial:cold",
        "state": state,
        "entry": "index.html",
        "requestPath": "/contacts/42",
        "inventory": ""
    }));
    cases.push(json!({
        "kind": "partial",
        "name": "partial:warm",
        "state": state,
        "entry": "index.html",
        "requestPath": "/contacts/add",
        "inventory": ""
    }));

    let res = run_node_cases(&fx.js_path, &Value::Array(cases));
    for (i, (p, rust_html)) in rust_renders.iter().enumerate() {
        let js_html = res[i]["html"].as_str().unwrap();
        assert_route_html_parity(&format!("route render {p}"), js_html, rust_html);
    }
    assert_json_parity(
        "partial cold",
        res[4]["json"].as_str().unwrap(),
        &rust_partial_cold,
    );
    assert_json_parity(
        "partial warm",
        res[5]["json"].as_str().unwrap(),
        &rust_partial_warm,
    );
}

#[test]
fn parity_streaming_boundaries_spans_updates_and_nonces() {
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>{{title}}</title></head><body>
  <header>{{header}}</header>
  <boundary name="hero"><hero-panel heading="{{heroTitle}}"></hero-panel></boundary>
  <stream-wrapper></stream-wrapper>
  <footer>Done</footer>
</body></html>"#,
        ),
        (
            "hero-panel.html",
            r#"<template shadowrootmode="open"><section class="hero"><h1>{{heading}}</h1></section></template>"#,
        ),
        ("hero-panel.css", ".hero { padding: 12px; }"),
        (
            "stream-wrapper.html",
            r#"<template shadowrootmode="open"><div class="wrap"><boundary name="feed"><feed-list></feed-list></boundary></div></template>"#,
        ),
        ("stream-wrapper.css", ".wrap { display: grid; }"),
        (
            "feed-list.html",
            r#"<ul><for each="entry in entries"><li>{{entry.text}}</li></for></ul>"#,
        ),
        ("feed-list.css", "ul { margin: 0; }"),
    ];

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );

    let shell_state = json!({ "header": "TopNav", "title": "StreamApp" });
    let hero_state = json!({ "heroTitle": "Breaking <News> & Updates" });
    let feed_state = json!({ "entries": [{ "text": "One" }, { "text": "Two" }] });
    let patch_state = json!({ "heroTitle": "Patched Hero" });

    // Run Rust StreamingSession step-by-step.
    let stream_nonce = test_nonce();
    let mut sess_opts = SessionOptions::new("index.html", "/");
    sess_opts.nonce = Some(stream_nonce.clone());
    sess_opts.head_inject = Some("<meta name=\"s\" content=\"1\">".to_owned());
    sess_opts.body_inject = Some("<!--end-->".to_owned());

    let protocol_arc =
        std::sync::Arc::new(Protocol::from_bytes(&fx.protocol_bytes).expect("decode proto"));
    let handler_arc = std::sync::Arc::new(fx.handler());
    let mut rust_sess =
        StreamingSession::new(handler_arc, protocol_arc, sess_opts).expect("new session");

    let s0 = rust_sess.start(&shell_state).expect("start");
    let b0 = s0.boundary.as_ref().expect("b0");
    assert_eq!(b0.name.as_ref(), "hero");
    let s1 = rust_sess
        .resume(b0.instance_id, &hero_state, BoundaryMode::Updatable)
        .expect("resume b0");
    let u0 = rust_sess
        .update(BoundaryInstanceId::from_raw(0), &patch_state)
        .expect("update b0");
    let s2 = rust_sess.advance().expect("advance 1");
    let b1 = s2.boundary.as_ref().expect("b1");
    assert_eq!(b1.name.as_ref(), "feed");
    let s3 = rust_sess
        .resume(b1.instance_id, &feed_state, BoundaryMode::Final)
        .expect("resume b1");
    let s4 = rust_sess.advance().expect("advance 2");
    assert!(s4.done);

    let rust_steps: Vec<String> = vec![
        String::from_utf8(s0.bytes).unwrap(),
        String::from_utf8(s1.bytes).unwrap(),
        String::from_utf8(u0).unwrap(),
        String::from_utf8(s2.bytes).unwrap(),
        String::from_utf8(s3.bytes).unwrap(),
        String::from_utf8(s4.bytes).unwrap(),
    ];

    let res = run_node_cases(
        &fx.js_path,
        &json!([{
            "kind": "stream",
            "name": "streaming-full",
            "options": {
                "nonce": stream_nonce,
                "headInject": "<meta name=\"s\" content=\"1\">",
                "bodyInject": "<!--end-->"
            },
            "ops": [
                { "op": "start", "state": shell_state },
                { "op": "resume", "id": 0, "state": hero_state, "mode": "updatable" },
                { "op": "update", "id": 0, "patch": patch_state },
                { "op": "advance" },
                { "op": "resume", "id": 1, "state": feed_state, "mode": "final" },
                { "op": "advance" }
            ]
        }]),
    );

    let js_steps = res[0]["steps"].as_array().unwrap();
    assert_eq!(js_steps.len(), rust_steps.len());
    for (i, rust_chunk) in rust_steps.iter().enumerate() {
        let js_chunk = js_steps[i]["bytes"].as_str().unwrap();
        assert_html_eq(&format!("stream step {i}"), js_chunk, rust_chunk);
    }
    assert_eq!(js_steps[5]["done"].as_bool(), Some(true));
}

#[test]
fn parity_100_item_dynamic_workload() {
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html>
<html lang="en">
<head><meta charset="UTF-8"><title>{{pageTitle}}</title></head>
<body>
  <header><h1>{{pageTitle}}</h1><span>{{totalCount}} items ({{openCount}} open)</span></header>
  <main>
    <ul class="todo-list">
      <for each="item in items">
        <todo-row
          id="row-{{item.id}}"
          ?data-done="{{item.completed}}"
          ?data-urgent="{{item.priority >= 3}}"
          title="{{item.title}}"
          summary="{{item.summary}}"
          assignee="{{item.assignee}}"
          email="{{item.email}}"
          category="{{item.category}}"
          priority="{{item.priority}}"
          score="{{item.score}}"
          created="{{item.createdAt}}"
          updated="{{item.updatedAt}}"
          href="/tasks/{{item.id}}?cat={{item.category}}"
          ?completed="{{item.completed}}"
          :tags="{{item.tags}}"
        ></todo-row>
      </for>
    </ul>
  </main>
</body>
</html>"#,
        ),
        (
            "todo-row.html",
            r#"<template><li class="row" ?data-completed="{{completed}}">
  <div class="main">
    <a href="{{href}}" class="title">{{title}}</a>
    <p class="summary">{{summary}}</p>
    <input type="text" value="{{title}}" ?disabled="{{completed}}" />
  </div>
  <div class="meta">
    <span class="assignee">{{assignee}} &lt;{{email}}&gt;</span>
    <span class="cat">{{category}}</span>
    <span class="prio">P{{priority}} ({{score}})</span>
    <time>{{created}} / {{updated}}</time>
    <if condition="completed"><span class="badge">Done</span></if>
    <if condition="!completed"><span class="badge open">Open</span></if>
    <span class="tags"><for each="tag in tags"><b>{{tag}}</b></for></span>
  </div>
</li></template>"#,
        ),
        (
            "todo-row.css",
            ".row { display: flex; gap: 8px; } .row[data-completed] { opacity: 0.6; }",
        ),
    ];

    let cats = ["backend", "frontend", "infra", "docs"];
    let items: Vec<Value> = (0..100)
        .map(|i| {
            let special = if i % 10 == 0 { " & <script>'\"/" } else { "" };
            json!({
                "assignee": format!("User {i}"),
                "category": cats[i % 4],
                "completed": i % 3 == 0,
                "createdAt": format!("2026-01-{:02}", (i % 28) + 1),
                "email": format!("user{i}@example.com"),
                "id": i + 1,
                "priority": (i % 5) + 1,
                "score": (i as f64) + 0.25,
                "summary": format!("Detailed task summary #{i}{special}"),
                "tags": [format!("t{}", i % 7), format!("area-{}", i % 3)],
                "title": format!("Task #{i}{special}"),
                "updatedAt": format!("2026-02-{:02}", (i % 28) + 1)
            })
        })
        .collect();

    let state = json!({
        "items": items,
        "openCount": 66,
        "pageTitle": "Sprint Backlog <Q4>",
        "totalCount": 100
    });

    for plugin in [None, Some(Plugin::WebUI)] {
        let fx = CompiledFixture::build(
            &files,
            FixtureConfig {
                css: CssStrategy::Style,
                dom: DomStrategy::Light,
                css_bundle: false,
                plugin,
                asset_base: None,
            },
        );
        let rust_html = fx.rust_render(&state, &RenderOptions::new("index.html", "/"));
        let res = run_node_cases(
            &fx.js_path,
            &json!([{ "kind": "render", "name": "todo100", "state": state }]),
        );
        let js_html = res[0]["html"].as_str().unwrap();
        assert_html_eq(&format!("100-item plugin={plugin:?}"), js_html, &rust_html);
    }
}

#[test]
fn parity_streaming_resume_current_state_ref_and_keyed_boundaries() {
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>{{title}}</title></head><body>
  <boundary name="b0"><slot-body label="first" count="{{count}}"></slot-body></boundary>
  <boundary name="b1"><slot-body label="second" count="{{count}}"></slot-body><extra-panel note="{{note}}"></extra-panel></boundary>
  <keyed-slot slot-key="alpha"></keyed-slot>
  <keyed-slot slot-key="beta"></keyed-slot>
</body></html>"#,
        ),
        (
            "keyed-slot.html",
            r#"<template shadowrootmode="open"><boundary name="slot" key="{{slotKey}}"><slot-body label="{{slotKey}}" count="{{count}}"></slot-body></boundary></template>"#,
        ),
        (
            "slot-body.html",
            r#"<template shadowrootmode="open"><div class="sb">{{label}}: {{count}} ({{shared}})</div></template>"#,
        ),
        ("slot-body.css", ".sb { font-weight: bold; }"),
        (
            "slot-body.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework";
export class SlotBody extends WebUIElement {
  @observable shared = "";
  @observable count = 0;
}
customElements.define("slot-body", SlotBody);"#,
        ),
        (
            "extra-panel.html",
            r#"<template shadowrootmode="open"><p>{{note}}</p></template>"#,
        ),
        (
            "extra-panel.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework";
export class ExtraPanel extends WebUIElement {
  @observable note = "";
}
customElements.define("extra-panel", ExtraPanel);"#,
        ),
    ];

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );

    let initial = json!({
        "count": 7,
        "extra": "dropped-by-projection",
        "note": "delta-field",
        "shared": "ok",
        "title": "Keyed"
    });

    let protocol_arc =
        std::sync::Arc::new(Protocol::from_bytes(&fx.protocol_bytes).expect("decode proto"));
    let handler_arc = std::sync::Arc::new(fx.handler());
    let mut rust_sess = StreamingSession::new(
        handler_arc,
        protocol_arc,
        SessionOptions::new("index.html", "/"),
    )
    .expect("new session");

    let s0 = rust_sess.start(&initial).expect("start");
    let b0 = s0.boundary.as_ref().expect("b0");
    let s1 = rust_sess
        .resume_current(b0.instance_id, BoundaryMode::Final)
        .expect("resumeCurrent b0");
    let s2 = rust_sess.advance().expect("advance 1");
    let b1 = s2.boundary.as_ref().expect("b1");
    let s3 = rust_sess
        .resume_current(b1.instance_id, BoundaryMode::Final)
        .expect("resumeCurrent b1");
    let s4 = rust_sess.advance().expect("advance 2");
    let b2 = s4.boundary.as_ref().expect("b2");
    assert_eq!(
        b2.key,
        Some(webui_handler::BoundaryKey::String("alpha".to_owned()))
    );
    let s5 = rust_sess
        .resume_current(b2.instance_id, BoundaryMode::Final)
        .expect("resumeCurrent b2");
    let s6 = rust_sess.advance().expect("advance 3");
    let b3 = s6.boundary.as_ref().expect("b3");
    assert_eq!(
        b3.key,
        Some(webui_handler::BoundaryKey::String("beta".to_owned()))
    );
    let s7 = rust_sess
        .resume_current(b3.instance_id, BoundaryMode::Final)
        .expect("resumeCurrent b3");
    let s8 = rust_sess.advance().expect("advance 4");
    assert!(s8.done);

    let rust_steps: Vec<String> = [s0, s1, s2, s3, s4, s5, s6, s7, s8]
        .into_iter()
        .map(|s| String::from_utf8(s.bytes).unwrap())
        .collect();

    let res = run_node_cases(
        &fx.js_path,
        &json!([{
            "kind": "stream",
            "name": "keyed-state-ref",
            "options": {},
            "ops": [
                { "op": "start", "state": initial },
                { "op": "resumeCurrent", "id": 0, "mode": "final" },
                { "op": "advance" },
                { "op": "resumeCurrent", "id": 1, "mode": "final" },
                { "op": "advance" },
                { "op": "resumeCurrent", "id": 2, "mode": "final" },
                { "op": "advance" },
                { "op": "resumeCurrent", "id": 3, "mode": "final" },
                { "op": "advance" }
            ]
        }]),
    );

    let js_steps = res[0]["steps"].as_array().unwrap();
    assert_eq!(js_steps.len(), rust_steps.len());
    for (i, rust_chunk) in rust_steps.iter().enumerate() {
        assert_html_eq(
            &format!("keyed+stateRef stream step {i}"),
            js_steps[i]["bytes"].as_str().unwrap(),
            rust_chunk,
        );
    }
    assert_eq!(js_steps[4]["boundary"]["key"].as_str(), Some("alpha"));
    assert_eq!(js_steps[6]["boundary"]["key"].as_str(), Some("beta"));
}

#[test]
fn parity_streaming_state_ref_and_delta() {
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>{{title}}</title></head><body>
  <boundary name="b0"><box-a></box-a></boundary>
  <boundary name="b1"><box-a></box-a></boundary>
  <boundary name="b2"><box-a></box-a><box-b></box-b></boundary>
</body></html>"#,
        ),
        (
            "box-a.html",
            r#"<template shadowrootmode="open"><p>{{shared}}</p></template>"#,
        ),
        (
            "box-a.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework";
export class BoxA extends WebUIElement {
  @observable shared = "";
}
customElements.define("box-a", BoxA);"#,
        ),
        (
            "box-b.html",
            r#"<template shadowrootmode="open"><p>{{note}}</p></template>"#,
        ),
        (
            "box-b.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework";
export class BoxB extends WebUIElement {
  @observable note = "";
}
customElements.define("box-b", BoxB);"#,
        ),
    ];

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );

    let state = json!({
        "dropped": 999,
        "note": "delta-only",
        "shared": "same-base",
        "title": "StateRef"
    });

    let protocol_arc =
        std::sync::Arc::new(Protocol::from_bytes(&fx.protocol_bytes).expect("decode proto"));
    let handler_arc = std::sync::Arc::new(fx.handler());
    let mut rust_sess = StreamingSession::new(
        handler_arc,
        protocol_arc,
        SessionOptions::new("index.html", "/"),
    )
    .expect("new session");

    let s0 = rust_sess.start(&state).unwrap();
    let s1 = rust_sess
        .resume_current(
            s0.boundary.as_ref().unwrap().instance_id,
            BoundaryMode::Final,
        )
        .unwrap();
    let s2 = rust_sess.advance().unwrap();
    let s3 = rust_sess
        .resume_current(
            s2.boundary.as_ref().unwrap().instance_id,
            BoundaryMode::Final,
        )
        .unwrap();
    let s4 = rust_sess.advance().unwrap();
    let s5 = rust_sess
        .resume_current(
            s4.boundary.as_ref().unwrap().instance_id,
            BoundaryMode::Final,
        )
        .unwrap();
    let s6 = rust_sess.advance().unwrap();
    assert!(s6.done);

    let rust_steps: Vec<String> = [s0, s1, s2, s3, s4, s5, s6]
        .into_iter()
        .map(|s| String::from_utf8(s.bytes).unwrap())
        .collect();

    assert!(
        rust_steps[3].contains("\"stateRef\":0"),
        "b1 should emit stateRef:0: {}",
        rust_steps[3]
    );
    assert!(
        !rust_steps[3].contains("\"stateDelta\""),
        "b1 should omit empty stateDelta"
    );
    assert!(
        rust_steps[5].contains("\"stateRef\":1")
            && rust_steps[5].contains("\"stateDelta\":{\"note\":\"delta-only\"}"),
        "b2 should emit stateRef:1 + stateDelta: {}",
        rust_steps[5]
    );

    let res = run_node_cases(
        &fx.js_path,
        &json!([{
            "kind": "stream",
            "name": "state-ref-delta",
            "options": {},
            "ops": [
                { "op": "start", "state": state },
                { "op": "resumeCurrent", "id": 0, "mode": "final" },
                { "op": "advance" },
                { "op": "resumeCurrent", "id": 1, "mode": "final" },
                { "op": "advance" },
                { "op": "resumeCurrent", "id": 2, "mode": "final" },
                { "op": "advance" }
            ]
        }]),
    );
    let js_steps = res[0]["steps"].as_array().unwrap();
    assert_eq!(js_steps.len(), rust_steps.len());
    for (i, rust_chunk) in rust_steps.iter().enumerate() {
        assert_html_eq(
            &format!("stateRef/delta step {i}"),
            js_steps[i]["bytes"].as_str().unwrap(),
            rust_chunk,
        );
    }
}

#[test]
fn parity_scripted_projection_ssr_elision_and_event_reads() {
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>{{pageTitle}}</title></head><body>
  <static-banner heading="{{pageTitle}}"></static-banner>
  <interactive-counter></interactive-counter>
</body></html>"#,
        ),
        (
            "static-banner.html",
            r#"<template><header><h1>{{heading}}</h1></header></template>"#,
        ),
        (
            "interactive-counter.html",
            r#"<template shadowrootmode="open">
  <div>
    <span>{{count}}</span>
    <button @click="{increment(profile.id)}">+1</button>
    <if condition="showExtra"><p>{{note}}</p></if>
  </div>
</template>"#,
        ),
        (
            "interactive-counter.css",
            ":host { display: inline-block; }",
        ),
        (
            "interactive-counter.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework";
export class InteractiveCounter extends WebUIElement {
  @observable count = 0;
  @observable showExtra = false;
  increment(_id: string) { this.count++; }
}
customElements.define("interactive-counter", InteractiveCounter);"#,
        ),
    ];

    let state = json!({
        "count": 42,
        "note": "kept-for-reactive-if",
        "pageTitle": "Projected App",
        "profile": { "id": "u-123", "secretUnused": "pruned-by-read-plan" },
        "showExtra": false,
        "unusedHeavyBlob": { "big": [1, 2, 3, 4, 5] }
    });

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );

    let rust_html = fx.rust_render(&state, &RenderOptions::new("index.html", "/"));
    let rust_partial = fx
        .protocol
        .render_partial_json(
            &serde_json::to_string(&state).unwrap(),
            "index.html",
            "/",
            "",
        )
        .unwrap();

    let res = run_node_cases(
        &fx.js_path,
        &json!([
            { "kind": "render", "name": "projected", "state": state },
            { "kind": "partial", "name": "partial", "state": state, "entry": "index.html", "requestPath": "/", "inventory": "" }
        ]),
    );
    let js_html = res[0]["html"].as_str().unwrap();
    assert_html_eq("scripted projection + elision + reads", js_html, &rust_html);
    assert!(!js_html.contains("unusedHeavyBlob"));
    assert!(!js_html.contains("secretUnused"));
    assert_json_parity(
        "scripted partial",
        res[1]["json"].as_str().unwrap(),
        &rust_partial,
    );
}

#[test]
fn parity_doctype_without_head_and_direct_component_entry() {
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><div><mini-badge label="{{label}}"></mini-badge></div>"#,
        ),
        (
            "mini-badge.html",
            r#"<template><span class="mb">{{label}}</span></template>"#,
        ),
        ("mini-badge.css", ".mb { color: green; }"),
    ];

    let state = json!({ "label": "Direct & Clean" });
    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );

    let r_doc = fx.rust_render(&state, &RenderOptions::new("index.html", "/"));
    let r_comp = fx.rust_render(&state, &RenderOptions::new("mini-badge", "/"));
    let res = run_node_cases(
        &fx.js_path,
        &json!([
            { "kind": "render", "name": "doc", "state": state },
            { "kind": "render", "name": "comp", "state": state, "options": { "entry": "mini-badge" } }
        ]),
    );
    assert_html_eq(
        "doctype without head",
        res[0]["html"].as_str().unwrap(),
        &r_doc,
    );
    assert_html_eq(
        "direct component entry",
        res[1]["html"].as_str().unwrap(),
        &r_comp,
    );
}

#[test]
fn parity_ir_negated_predicate_missing_value_and_bun_runtime() {
    use webui_protocol::{
        ComparisonOperator, ConditionExpr, FragmentList, LogicalOperator, WebUIFragment,
        WebUIProtocol,
    };

    // Build a protocol IR directly with Not(Predicate) and Compound(Predicate, Or, Identifier)
    // to verify exact 3-state MissingValue propagation against webui-expressions.
    let mut proto = WebUIProtocol::default();
    proto.fragments.insert(
        "index.html".to_owned(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<div>"),
                WebUIFragment::if_cond(
                    ConditionExpr::negated(ConditionExpr::predicate(
                        "missing",
                        ComparisonOperator::Equal,
                        "'a'",
                    )),
                    "b1",
                ),
                WebUIFragment::if_cond(
                    ConditionExpr::negated(ConditionExpr::predicate(
                        "status",
                        ComparisonOperator::Equal,
                        "'b'",
                    )),
                    "b2",
                ),
                WebUIFragment::if_cond(
                    ConditionExpr::compound(
                        ConditionExpr::predicate("numStr", ComparisonOperator::GreaterThan, "10"),
                        LogicalOperator::And,
                        ConditionExpr::predicate("arr", ComparisonOperator::Equal, "arrCopy"),
                    ),
                    "b3",
                ),
                WebUIFragment::raw("</div>"),
            ],
            contains_boundary: false,
        },
    );
    proto.fragments.insert(
        "b1".to_owned(),
        FragmentList {
            fragments: vec![WebUIFragment::raw("B1")],
            contains_boundary: false,
        },
    );
    proto.fragments.insert(
        "b2".to_owned(),
        FragmentList {
            fragments: vec![WebUIFragment::raw("B2")],
            contains_boundary: false,
        },
    );
    proto.fragments.insert(
        "b3".to_owned(),
        FragmentList {
            fragments: vec![WebUIFragment::raw("B3")],
            contains_boundary: false,
        },
    );

    let bytes = proto.to_bytes().expect("encode proto");
    let js_code = emit_from_bytes(
        &bytes,
        &JsSsrOptions {
            default_entry: "index.html".to_owned(),
            plugin: JsSsrPlugin::None,
        },
    )
    .expect("emit js");

    let dir = TempDir::new().unwrap();
    let js_path = dir.path().join("ir.ssr.mjs");
    fs::write(&js_path, &js_code).unwrap();

    let state = json!({
        "arr": [1, { "x": 2 }],
        "arrCopy": [1, { "x": 2 }],
        "numStr": "42.5",
        "status": "a"
    });
    let rust_proto = Protocol::from_bytes(&bytes).unwrap();
    let mut writer = StringWriter::default();
    WebUIHandler::new()
        .render(
            &rust_proto,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
    let rust_html = writer.0;
    assert_eq!(rust_html, "<div>B2B3</div>");

    let res = run_node_cases(
        &js_path,
        &json!([{ "kind": "render", "name": "ir-pred", "state": state }]),
    );
    assert_html_eq(
        "IR Not(Predicate) + deep eq",
        res[0]["html"].as_str().unwrap(),
        &rust_html,
    );

    // Also verify identical output under Bun if installed.
    if Command::new("bun")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        let runner_path = dir.path().join("_runner.mjs");
        let cases_path = dir.path().join("_cases.json");
        let bun_out = Command::new("bun")
            .arg(&runner_path)
            .arg(&js_path)
            .arg(&cases_path)
            .output()
            .expect("spawn bun");
        assert!(
            bun_out.status.success(),
            "bun runner failed: {}",
            String::from_utf8_lossy(&bun_out.stderr)
        );
        let bun_res: Value = serde_json::from_slice(&bun_out.stdout).unwrap();
        assert_html_eq(
            "Bun IR parity",
            bun_res[0]["html"].as_str().unwrap(),
            &rust_html,
        );
    }
}

#[test]
fn parity_deep_nested_ifs_exceeding_inline_depth() {
    let mut html = String::from("<!DOCTYPE html><html><head><title>Deep</title></head><body>");
    for _ in 0..14 {
        html.push_str("<if condition=\"open\"><div>");
    }
    html.push_str("<span>{{leaf}}</span>");
    for _ in 0..14 {
        html.push_str("</div></if>");
    }
    html.push_str("</body></html>");

    let files = [("index.html", html.as_str())];
    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );

    let open_state = json!({ "leaf": "depth-14-ok", "open": true });
    let closed_state = json!({ "leaf": "hidden", "open": false });
    let r_open = fx.rust_render(&open_state, &RenderOptions::new("index.html", "/"));
    let r_closed = fx.rust_render(&closed_state, &RenderOptions::new("index.html", "/"));

    let res = run_node_cases(
        &fx.js_path,
        &json!([
            { "kind": "render", "name": "deep-open", "state": open_state },
            { "kind": "render", "name": "deep-closed", "state": closed_state }
        ]),
    );
    assert_html_eq(
        "14 nested <if> open",
        res[0]["html"].as_str().unwrap(),
        &r_open,
    );
    assert_html_eq(
        "14 nested <if> closed",
        res[1]["html"].as_str().unwrap(),
        &r_closed,
    );
}

#[test]
fn parity_streaming_boundary_with_conditional_recursive_repeat() {
    let files = [(
        "index.html",
        r#"<!DOCTYPE html><html><head><title>Tree Stream</title></head><body>
  <boundary name="tree"><if condition="showTree"><ul><for each="node in nodes" name="branch"><li>{{node.name}}<if condition="node.children"><ul><for each="node in node.children" use="branch"></for></ul></if></li></for></ul></if></boundary>
</body></html>"#,
    )];

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );

    let state = json!({
        "nodes": [
            {
                "children": [
                    { "children": [], "name": "Leaf-1" },
                    { "children": [{ "children": [], "name": "Deep-2" }], "name": "Mid-1" }
                ],
                "name": "Root"
            }
        ],
        "showTree": true
    });

    let protocol_arc =
        std::sync::Arc::new(Protocol::from_bytes(&fx.protocol_bytes).expect("decode proto"));
    let handler_arc = std::sync::Arc::new(fx.handler());
    let mut rust_sess = StreamingSession::new(
        handler_arc,
        protocol_arc,
        SessionOptions::new("index.html", "/"),
    )
    .expect("new session");
    let s0 = rust_sess.start(&state).expect("start");
    let b0 = s0.boundary.as_ref().expect("tree boundary");
    let s1 = rust_sess
        .resume_current(b0.instance_id, BoundaryMode::Final)
        .expect("resumeCurrent");
    let s2 = rust_sess.advance().expect("advance");
    assert!(s2.done);

    let rust_steps: Vec<String> = [s0, s1, s2]
        .into_iter()
        .map(|s| String::from_utf8(s.bytes).unwrap())
        .collect();

    let res = run_node_cases(
        &fx.js_path,
        &json!([{
            "kind": "stream",
            "name": "cond-recursive-repeat",
            "options": {},
            "ops": [
                { "op": "start", "state": state },
                { "op": "resumeCurrent", "id": 0, "mode": "final" },
                { "op": "advance" }
            ]
        }]),
    );
    let js_steps = res[0]["steps"].as_array().unwrap();
    assert_eq!(js_steps.len(), rust_steps.len());
    for (i, rust_chunk) in rust_steps.iter().enumerate() {
        assert_html_eq(
            &format!("streaming conditional recursive repeat step {i}"),
            js_steps[i]["bytes"].as_str().unwrap(),
            rust_chunk,
        );
    }
}

#[test]
fn parity_style_variant_cache_bounded_across_many_shadow_combinations() {
    let mut owned_files: Vec<(String, String)> = Vec::new();
    let mut body = String::from("<!DOCTYPE html><html><head><title>Styles</title></head><body>");
    for i in 0..7 {
        let tag = format!("s-box-{i}");
        body.push_str(&format!("<if condition=\"f{i}\"><{tag}></{tag}></if>"));
        owned_files.push((
            format!("{tag}.html"),
            format!("<template shadowrootmode=\"open\"><div class=\"c{i}\">{i}</div></template>"),
        ));
        owned_files.push((
            format!("{tag}.css"),
            format!(".c{i} {{ z-index: {}; }}", i + 1),
        ));
    }
    body.push_str("</body></html>");
    owned_files.insert(0, ("index.html".to_owned(), body));
    let refs: Vec<(&str, &str)> = owned_files
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

    let fx = CompiledFixture::build(
        &refs,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );

    let js_src = fs::read_to_string(&fx.js_path).expect("read ssr.mjs");
    assert!(
        js_src.contains("stylesByBisCount < 64"),
        "Style variant cache must enforce a fixed upper bound"
    );

    // Exercise 72 distinct Shadow style combinations (> 64 cap) in one Node module lifetime.
    let mut cases = Vec::with_capacity(72);
    let mut expected = Vec::with_capacity(72);
    for mask in 0u32..72 {
        let mut obj = serde_json::Map::new();
        for bit in 0..7 {
            obj.insert(format!("f{bit}"), Value::Bool(((mask >> bit) & 1) != 0));
        }
        let state = Value::Object(obj);
        if !(4..63).contains(&mask) {
            expected.push((
                mask as usize,
                fx.rust_render(&state, &RenderOptions::new("index.html", "/")),
            ));
        }
        cases.push(json!({ "kind": "render", "name": format!("mask-{mask}"), "state": state }));
    }

    let res = run_node_cases(&fx.js_path, &Value::Array(cases));
    for (idx, rust_html) in expected {
        assert_html_eq(
            &format!("bounded style cache mask-{idx}"),
            res[idx]["html"].as_str().unwrap(),
            &rust_html,
        );
    }
}

#[test]
fn parity_streaming_owns_retained_state_across_caller_mutations() {
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>{{meta.title}}</title></head><body>
  <boundary name="b0"><st-card></st-card></boundary>
  <boundary name="b1"><st-card></st-card></boundary>
  <boundary name="b2"><st-card></st-card></boundary>
</body></html>"#,
        ),
        (
            "st-card.html",
            r#"<template shadowrootmode="open"><p>{{user.name}}:{{detail.label}}</p></template>"#,
        ),
        (
            "st-card.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework";
export class StCard extends WebUIElement {
  @observable user = { name: "" };
  @observable detail = { label: "" };
}
customElements.define("st-card", StCard);"#,
        ),
    ];

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );

    let initial = json!({
        "detail": { "label": "Init" },
        "meta": { "title": "Owned" },
        "user": { "name": "Alice" }
    });
    let resume_patch = json!({
        "detail": { "label": "Updated" }
    });

    let protocol_arc =
        std::sync::Arc::new(Protocol::from_bytes(&fx.protocol_bytes).expect("decode proto"));
    let handler_arc = std::sync::Arc::new(fx.handler());
    let mut rust_sess = StreamingSession::new(
        handler_arc,
        protocol_arc,
        SessionOptions::new("index.html", "/"),
    )
    .expect("new session");

    let s0 = rust_sess.start(&initial).unwrap();
    let s1 = rust_sess
        .resume_current(
            s0.boundary.as_ref().unwrap().instance_id,
            BoundaryMode::Final,
        )
        .unwrap();
    let s2 = rust_sess.advance().unwrap();
    let s3 = rust_sess
        .resume(
            s2.boundary.as_ref().unwrap().instance_id,
            &resume_patch,
            BoundaryMode::Final,
        )
        .unwrap();
    let s4 = rust_sess.advance().unwrap();
    let s5 = rust_sess
        .resume_current(
            s4.boundary.as_ref().unwrap().instance_id,
            BoundaryMode::Final,
        )
        .unwrap();
    let s6 = rust_sess.advance().unwrap();
    assert!(s6.done);

    let rust_steps: Vec<String> = [s0, s1, s2, s3, s4, s5, s6]
        .into_iter()
        .map(|s| String::from_utf8(s.bytes).unwrap())
        .collect();

    // Mutate BOTH the start() state object AND the resume() patch object right after
    // handing them to streamResponse; the session must retain owned snapshots.
    let res = run_node_cases(
        &fx.js_path,
        &json!([{
            "kind": "stream",
            "name": "owned-snapshots",
            "options": {},
            "ops": [
                { "op": "start", "state": initial, "saveAs": "initObj" },
                { "op": "mutateSaved", "target": "initObj", "path": ["user", "name"], "value": "MUTATED_USER" },
                { "op": "mutateSaved", "target": "initObj", "path": ["detail", "label"], "value": "MUTATED_INIT" },
                { "op": "resumeCurrent", "id": 0, "mode": "final" },
                { "op": "advance" },
                { "op": "resume", "id": 1, "state": resume_patch, "mode": "final", "saveAs": "patchObj" },
                { "op": "mutateSaved", "target": "patchObj", "path": ["detail", "label"], "value": "MUTATED_PATCH" },
                { "op": "advance" },
                { "op": "resumeCurrent", "id": 2, "mode": "final" },
                { "op": "advance" }
            ]
        }]),
    );

    let js_steps = res[0]["steps"].as_array().unwrap();
    assert_eq!(js_steps.len(), rust_steps.len());
    for (i, rust_chunk) in rust_steps.iter().enumerate() {
        let js_chunk = js_steps[i]["bytes"].as_str().unwrap();
        assert!(!js_chunk.contains("MUTATED_"));
        assert_html_eq(
            &format!("owned stream state step {i}"),
            js_chunk,
            rust_chunk,
        );
    }
}

#[test]
fn parity_render_partial_supplementary_unicode_with_percent_escape() {
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>Unicode Route</title></head><body>
  <route path="/items/:slug" component="item-view" exact></route>
</body></html>"#,
        ),
        (
            "item-view.html",
            r#"<template><article>{{title}}</article></template>"#,
        ),
    ];

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );

    let state = json!({ "title": "Rocket" });
    let path = "/items/\u{1F680}%20launch%20%C3%A9";
    let rust_html = fx.rust_render(&state, &RenderOptions::new("index.html", path));
    let rust_partial = fx
        .protocol
        .render_partial_json(
            &serde_json::to_string(&state).unwrap(),
            "index.html",
            path,
            "",
        )
        .expect("rust partial");
    assert!(
        rust_partial.contains("\u{1F680} launch \u{00E9}"),
        "canonical partial should preserve literal supplementary Unicode + percent escapes: {rust_partial}"
    );

    let res = run_node_cases(
        &fx.js_path,
        &json!([
            { "kind": "render", "name": "unicode-route", "state": state, "options": { "requestPath": path } },
            { "kind": "partial", "name": "unicode-partial", "state": state, "entry": "index.html", "requestPath": path, "inventory": "" }
        ]),
    );
    assert_route_html_parity(
        "unicode route render",
        res[0]["html"].as_str().unwrap(),
        &rust_html,
    );
    assert_json_parity(
        "unicode route renderPartial",
        res[1]["json"].as_str().unwrap(),
        &rust_partial,
    );
}

#[test]
fn parity_indexed_array_hydration_reads_root_and_nested() {
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>Indexed</title></head><body>
  <indexed-panel></indexed-panel>
</body></html>"#,
        ),
        (
            "indexed-panel.html",
            r#"<template shadowrootmode="open">
  <button @click="{pickRoot(rows.0.id)}">Root</button>
  <button @click="{pickNested(groups.1.items.0.code)}">Nested</button>
  <button @click="{pickMerged(mixed.1.extra)}">Merged</button>
  <ul><for each="item in mixed"><li>{{item.name}}</li></for></ul>
</template>"#,
        ),
        (
            "indexed-panel.ts",
            r#"import { WebUIElement } from "@microsoft/webui-framework";
export class IndexedPanel extends WebUIElement {
  pickRoot(_id: string) {}
  pickNested(_code: string) {}
  pickMerged(_extra: string) {}
}
customElements.define("indexed-panel", IndexedPanel);"#,
        ),
    ];

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );

    let state = json!({
        "groups": [
            { "items": [{ "code": "skip-0", "secret": "s0" }], "other": "drop" },
            { "items": [{ "code": "G1-I0", "secret": "s1" }, { "code": "skip-1" }], "other": "drop" }
        ],
        "mixed": [
            { "extra": "drop-m0", "name": "Zero" },
            { "extra": "keep-m1", "name": "One", "secret": "drop-m1" },
            { "extra": "drop-m2", "name": "Two" }
        ],
        "rows": [
            { "id": "R0", "secret": "drop-r0" },
            { "id": "R1", "secret": "drop-r1" },
            { "id": "R2", "secret": "drop-r2" }
        ]
    });

    let rust_html = fx.rust_render(&state, &RenderOptions::new("index.html", "/"));
    let rust_partial = fx
        .protocol
        .render_partial_json(
            &serde_json::to_string(&state).unwrap(),
            "index.html",
            "/",
            "",
        )
        .expect("rust partial");

    assert!(rust_html.contains("R0"));
    assert!(!rust_html.contains("drop-r0"));
    assert!(!rust_html.contains("R1"));
    assert!(rust_html.contains("G1-I0"));
    assert!(!rust_html.contains("skip-0"));
    assert!(rust_html.contains("keep-m1"));
    assert!(!rust_html.contains("drop-m0"));

    let res = run_node_cases(
        &fx.js_path,
        &json!([
            { "kind": "render", "name": "indexed-render", "state": state },
            { "kind": "partial", "name": "indexed-partial", "state": state, "entry": "index.html", "requestPath": "/", "inventory": "" }
        ]),
    );
    assert_html_eq(
        "indexed array hydration reads render",
        res[0]["html"].as_str().unwrap(),
        &rust_html,
    );
    assert_json_parity(
        "indexed array hydration reads partial",
        res[1]["json"].as_str().unwrap(),
        &rust_partial,
    );
}

#[test]
fn parity_streaming_preserves_own_proto_key_in_object_and_bytes() {
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>Proto</title></head><body>
  <boundary name="b0"><proto-view></proto-view></boundary>
  <boundary name="b1"><proto-view></proto-view></boundary>
  <boundary name="b2"><proto-view></proto-view></boundary>
</body></html>"#,
        ),
        (
            "proto-view.html",
            r#"<template shadowrootmode="open"><p>{{payload.__proto__.tag}}|{{extra.__proto__}}</p></template>"#,
        ),
        (
            "proto-view.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework";
export class ProtoView extends WebUIElement {
  @observable payload: Record<string, unknown> = {};
  @observable extra: Record<string, unknown> = {};
}
customElements.define("proto-view", ProtoView);"#,
        ),
    ];

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );

    let initial: Value = serde_json::from_str(
        r#"{"extra":{"__proto__":"prim-init"},"payload":{"__proto__":{"tag":"nested-init"},"label":"ok"}}"#,
    )
    .unwrap();
    let patch: Value = serde_json::from_str(
        r#"{"extra":{"__proto__":"prim-updated"},"payload":{"__proto__":{"tag":"nested-updated"}}}"#,
    )
    .unwrap();

    let protocol_arc =
        std::sync::Arc::new(Protocol::from_bytes(&fx.protocol_bytes).expect("decode proto"));
    let handler_arc = std::sync::Arc::new(fx.handler());
    let mut rust_sess = StreamingSession::new(
        handler_arc,
        protocol_arc,
        SessionOptions::new("index.html", "/"),
    )
    .expect("new session");

    let s0 = rust_sess.start(&initial).unwrap();
    let s1 = rust_sess
        .resume_current(
            s0.boundary.as_ref().unwrap().instance_id,
            BoundaryMode::Final,
        )
        .unwrap();
    let s2 = rust_sess.advance().unwrap();
    let s3 = rust_sess
        .resume(
            s2.boundary.as_ref().unwrap().instance_id,
            &patch,
            BoundaryMode::Final,
        )
        .unwrap();
    let s4 = rust_sess.advance().unwrap();
    let s5 = rust_sess
        .resume_current(
            s4.boundary.as_ref().unwrap().instance_id,
            BoundaryMode::Final,
        )
        .unwrap();
    let s6 = rust_sess.advance().unwrap();
    assert!(s6.done);

    let rust_steps: Vec<String> = [s0, s1, s2, s3, s4, s5, s6]
        .into_iter()
        .map(|s| String::from_utf8(s.bytes).unwrap())
        .collect();
    assert!(rust_steps[1].contains("nested-init|prim-init"));
    assert!(rust_steps[1].contains("\"__proto__\":{\"tag\":\"nested-init\"}"));
    assert!(rust_steps[3].contains("nested-updated|prim-updated"));
    assert!(rust_steps[3].contains("\"__proto__\":{\"tag\":\"nested-updated\"}"));

    let initial_raw = serde_json::to_string(&initial).unwrap();
    let patch_raw = serde_json::to_string(&patch).unwrap();
    let res = run_node_cases(
        &fx.js_path,
        &json!([
            {
                "kind": "stream",
                "name": "proto-object-owned",
                "options": {},
                "ops": [
                    { "op": "start", "state": initial, "saveAs": "initObj" },
                    { "op": "mutateSaved", "target": "initObj", "path": ["payload", "__proto__", "tag"], "value": "MUTATED" },
                    { "op": "resumeCurrent", "id": 0, "mode": "final" },
                    { "op": "advance" },
                    { "op": "resume", "id": 1, "state": patch, "mode": "final", "saveAs": "patchObj" },
                    { "op": "mutateSaved", "target": "patchObj", "path": ["extra", "__proto__"], "value": "MUTATED2" },
                    { "op": "advance" },
                    { "op": "resumeCurrent", "id": 2, "mode": "final" },
                    { "op": "advance" }
                ]
            },
            {
                "kind": "stream",
                "name": "proto-bytes",
                "options": {},
                "ops": [
                    { "op": "start", "stateBytes": initial_raw },
                    { "op": "resumeCurrent", "id": 0, "mode": "final" },
                    { "op": "advance" },
                    { "op": "resume", "id": 1, "stateBytes": patch_raw, "mode": "final" },
                    { "op": "advance" },
                    { "op": "resumeCurrent", "id": 2, "mode": "final" },
                    { "op": "advance" }
                ]
            }
        ]),
    );

    for (case_idx, label) in [(0, "object"), (1, "bytes")] {
        let js_steps = res[case_idx]["steps"].as_array().unwrap();
        assert_eq!(js_steps.len(), rust_steps.len());
        for (i, rust_chunk) in rust_steps.iter().enumerate() {
            let js_chunk = js_steps[i]["bytes"].as_str().unwrap();
            assert!(!js_chunk.contains("MUTATED"));
            assert_html_eq(
                &format!("proto streaming ({label}) step {i}"),
                js_chunk,
                rust_chunk,
            );
        }
    }
}

#[test]
fn parity_serialized_large_integers_buffered_and_streaming() {
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>{{id}}</title></head><body>
  <p data-id="{{id}}" data-min="{{minI64}}" data-max="{{maxU64}}">{{id}}|{{{id}}}|{{minI64}}|{{maxU64}}|{{nested}}</p>
  <input type="text" value="{{id}}" />
  <if condition="id == 9007199254740993"><span class="exact">matched-993</span></if>
  <if condition="id == 9007199254740992"><span class="wrong">matched-992</span></if>
  <if condition="maxU64 == 18446744073709551615"><span class="u64-exact">matched-u64-max</span></if>
  <if condition="maxU64 == 18446744073709551616.0"><span class="u64-wrong">wrong-u64-pow64</span></if>
  <if condition="maxU64 != 18446744073709551614"><span class="u64-ne">matched-u64-ne</span></if>
  <if condition="aboveI64 == 9223372036854775809"><span class="above-i64">matched-above-i64</span></if>
  <if condition="pow63 == 9223372036854775809"><span class="pow63-wrong">wrong-pow63-collision</span></if>
  <if condition="pow63 == 9223372036854775808.0"><span class="pow63-float">matched-pow63-float</span></if>
  <if condition="minI64 == -9223372036854775808"><span class="min-i64">matched-min-i64</span></if>
  <if condition="maxU64 <= 18446744073709551615"><span class="u64-le">matched-u64-le</span></if>
  <if condition="maxU64 < 18446744073709551615"><span class="u64-lt-wrong">wrong-u64-lt</span></if>
  <boundary name="b0"><int-card></int-card></boundary>
  <boundary name="b1"><int-card></int-card></boundary>
</body></html>"#,
        ),
        (
            "int-card.html",
            r#"<template shadowrootmode="open"><div data-k="{{id}}">{{id}}/{{minI64}}/{{maxU64}}</div></template>"#,
        ),
        (
            "int-card.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework";
export class IntCard extends WebUIElement {
  @observable id = 0;
  @observable minI64 = 0;
  @observable maxU64 = 0;
}
customElements.define("int-card", IntCard);"#,
        ),
    ];

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );

    let initial_json = concat!(
        r#"{"id":9007199254740993,"#,
        r#""maxU64":18446744073709551615,"#,
        r#""aboveI64":9223372036854775809,"#,
        r#""pow63":9223372036854775808,"#,
        r#""minI64":-9223372036854775808,"#,
        r#""nested":{"arr":[9007199254740992,9007199254740993],"id":9007199254740993}}"#
    );
    let resume_json = r#"{"id":9007199254740992}"#;
    let update_json = r#"{"id":9007199254740995}"#;

    let initial_val: Value = serde_json::from_str(initial_json).unwrap();
    let resume_val: Value = serde_json::from_str(resume_json).unwrap();
    let update_val: Value = serde_json::from_str(update_json).unwrap();

    // Buffered render + renderPartial parity
    let rust_html = fx.rust_render(&initial_val, &RenderOptions::new("index.html", "/"));
    assert!(rust_html.contains("9007199254740993"));
    assert!(rust_html.contains("-9223372036854775808"));
    assert!(rust_html.contains("18446744073709551615"));
    assert!(rust_html.contains("matched-993"));
    assert!(!rust_html.contains("matched-992"));
    assert!(rust_html.contains("matched-u64-max"));
    assert!(!rust_html.contains("wrong-u64-pow64"));
    assert!(rust_html.contains("matched-u64-ne"));
    assert!(rust_html.contains("matched-above-i64"));
    assert!(!rust_html.contains("wrong-pow63-collision"));
    assert!(rust_html.contains("matched-pow63-float"));
    assert!(rust_html.contains("matched-min-i64"));
    assert!(rust_html.contains("matched-u64-le"));
    assert!(!rust_html.contains("wrong-u64-lt"));
    let rust_partial = fx
        .protocol
        .render_partial_json(initial_json, "index.html", "/", "")
        .unwrap();

    // Streaming parity (verifies start, updatable resume, update, and revision bump 993 -> 992)
    let protocol_arc =
        std::sync::Arc::new(Protocol::from_bytes(&fx.protocol_bytes).expect("decode proto"));
    let handler_arc = std::sync::Arc::new(fx.handler());
    let mut rust_sess = StreamingSession::new(
        handler_arc,
        protocol_arc,
        SessionOptions::new("index.html", "/"),
    )
    .expect("new session");
    let s0 = rust_sess.start(&initial_val).unwrap();
    let b0_id = s0.boundary.as_ref().unwrap().instance_id;
    let s1 = rust_sess
        .resume_current(b0_id, BoundaryMode::Updatable)
        .unwrap();
    let u0 = rust_sess.update(b0_id, &update_val).unwrap();
    let s2 = rust_sess.advance().unwrap();
    let b1_id = s2.boundary.as_ref().unwrap().instance_id;
    let s3 = rust_sess
        .resume(b1_id, &resume_val, BoundaryMode::Final)
        .unwrap();
    let s4 = rust_sess.advance().unwrap();
    assert!(s4.done);

    let rust_steps: Vec<String> = vec![
        String::from_utf8(s0.bytes).unwrap(),
        String::from_utf8(s1.bytes).unwrap(),
        String::from_utf8(u0).unwrap(),
        String::from_utf8(s2.bytes).unwrap(),
        String::from_utf8(s3.bytes).unwrap(),
        String::from_utf8(s4.bytes).unwrap(),
    ];
    assert!(rust_steps[1].contains("9007199254740993/-9223372036854775808/18446744073709551615"));
    assert!(rust_steps[2].contains("9007199254740995"));
    assert!(rust_steps[4].contains("9007199254740992/-9223372036854775808/18446744073709551615"));

    let res = run_node_cases(
        &fx.js_path,
        &json!([
            { "kind": "render", "name": "json-string", "stateString": initial_json },
            { "kind": "render", "name": "utf8-bytes", "stateBytes": initial_json },
            { "kind": "partial", "name": "partial-string", "stateString": initial_json, "entry": "index.html", "requestPath": "/", "inventory": "" },
            { "kind": "partial", "name": "partial-bytes", "stateBytes": initial_json, "entry": "index.html", "requestPath": "/", "inventory": "" },
            {
                "kind": "stream",
                "name": "stream-string",
                "options": {},
                "ops": [
                    { "op": "start", "stateString": initial_json },
                    { "op": "resumeCurrent", "id": 0, "mode": "updatable" },
                    { "op": "update", "id": 0, "patchString": update_json },
                    { "op": "advance" },
                    { "op": "resume", "id": 1, "stateString": resume_json, "mode": "final" },
                    { "op": "advance" }
                ]
            },
            {
                "kind": "stream",
                "name": "stream-bytes",
                "options": {},
                "ops": [
                    { "op": "start", "stateBytes": initial_json },
                    { "op": "resumeCurrent", "id": 0, "mode": "updatable" },
                    { "op": "update", "id": 0, "patchBytes": update_json },
                    { "op": "advance" },
                    { "op": "resume", "id": 1, "stateBytes": resume_json, "mode": "final" },
                    { "op": "advance" }
                ]
            }
        ]),
    );

    assert_html_eq(
        "large int render (string)",
        res[0]["html"].as_str().unwrap(),
        &rust_html,
    );
    assert_html_eq(
        "large int render (bytes)",
        res[1]["html"].as_str().unwrap(),
        &rust_html,
    );
    assert_json_parity(
        "large int partial (string)",
        res[2]["json"].as_str().unwrap(),
        &rust_partial,
    );
    assert_json_parity(
        "large int partial (bytes)",
        res[3]["json"].as_str().unwrap(),
        &rust_partial,
    );
    for (idx, label) in [(4, "string"), (5, "bytes")] {
        let js_steps = res[idx]["steps"].as_array().unwrap();
        assert_eq!(js_steps.len(), rust_steps.len());
        for (step_i, rust_chunk) in rust_steps.iter().enumerate() {
            assert_html_eq(
                &format!("large int stream ({label}) step {step_i}"),
                js_steps[step_i]["bytes"].as_str().unwrap(),
                rust_chunk,
            );
        }
    }
}

#[test]
fn parity_guard_only_hydration_reads_never_elect_keys() {
    let files = [
        (
            "index.html",
            concat!(
                "<!DOCTYPE html><html><head></head><body>",
                r#"<route path="/both" component="both-page"></route>"#,
                r#"<route path="/len-only" component="len-reader"></route>"#,
                r#"<route path="/static-only" component="static-viewer"></route>"#,
                r#"<route path="/prop-unselected" component="static-prop-host"></route>"#,
                "</body></html>",
            ),
        ),
        (
            "both-page.html",
            "<len-reader></len-reader><static-viewer></static-viewer><prop-host></prop-host>",
        ),
        (
            "len-reader.html",
            r#"<template shadowrootmode="open"><if condition="visible"><span>{{copy.body.length}}</span></if></template>"#,
        ),
        (
            "len-reader.ts",
            concat!(
                "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                "export class LenReader extends WebUIElement {\n",
                "  @observable visible = false;\n",
                "}\n",
                "LenReader.define('len-reader');\n",
            ),
        ),
        ("static-viewer.html", "<p>{{copy.body}}</p>"),
        (
            "prop-host.html",
            r#"<template shadowrootmode="open"><user-card :user="{{profile}}"></user-card><button @click="{pick(profile.id)}">Pick</button></template>"#,
        ),
        (
            "prop-host.ts",
            concat!(
                "import { WebUIElement } from '@microsoft/webui-framework';\n",
                "export class PropHost extends WebUIElement { pick() {} }\n",
                "PropHost.define('prop-host');\n",
            ),
        ),
        (
            "static-prop-host.html",
            r#"<template shadowrootmode="open"><user-card :user="{{otherProfile}}"></user-card></template>"#,
        ),
        (
            "static-prop-host.ts",
            concat!(
                "import { WebUIElement } from '@microsoft/webui-framework';\n",
                "export class StaticPropHost extends WebUIElement {}\n",
                "StaticPropHost.define('static-prop-host');\n",
            ),
        ),
        ("user-card.html", "<p>{{user.name}}</p>"),
    ];

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );

    let long_body = "x".repeat(2048);
    let state = json!({
        "copy": { "body": long_body, "unused": "drop" },
        "otherProfile": { "id": 9, "name": "Grace" },
        "profile": { "id": 7, "name": "Ada" },
        "visible": false,
    });
    let state_str = serde_json::to_string(&state).unwrap();

    let routes = ["/both", "/len-only", "/static-only", "/prop-unselected"];
    let mut rust_htmls = Vec::with_capacity(routes.len());
    let mut rust_partials = Vec::with_capacity(routes.len());
    let mut cases = Vec::with_capacity(routes.len() * 2);
    for &route in &routes {
        rust_htmls.push(fx.rust_render(&state, &RenderOptions::new("index.html", route)));
        rust_partials.push(
            fx.protocol
                .render_partial_json(&state_str, "index.html", route, "")
                .unwrap(),
        );
        cases.push(json!({
            "kind": "render",
            "name": format!("render:{route}"),
            "state": state,
            "options": { "requestPath": route }
        }));
        cases.push(json!({
            "kind": "partial",
            "name": format!("partial:{route}"),
            "state": state,
            "entry": "index.html",
            "requestPath": route,
            "inventory": ""
        }));
    }

    let res = run_node_cases(&fx.js_path, &Value::Array(cases));
    for (i, &route) in routes.iter().enumerate() {
        let js_html = res[i * 2]["html"].as_str().unwrap();
        let js_partial = res[i * 2 + 1]["json"].as_str().unwrap();
        assert_route_html_parity(
            &format!("guard-only render {route}"),
            js_html,
            &rust_htmls[i],
        );
        assert_json_parity(
            &format!("guard-only partial {route}"),
            js_partial,
            &rust_partials[i],
        );

        let marker = r#"<script type="application/json" id="webui-data">"#;
        let start = js_html.find(marker).unwrap() + marker.len();
        let end = js_html[start..].find("</script>").unwrap();
        let bootstrap: Value = serde_json::from_str(&js_html[start..start + end]).unwrap();
        match route {
            "/both" => {
                assert_eq!(
                    bootstrap["state"],
                    json!({
                        "copy": { "body": long_body },
                        "profile": { "id": 7, "name": "Ada" },
                        "visible": false,
                    })
                );
            }
            "/len-only" => {
                assert_eq!(
                    bootstrap["state"],
                    json!({
                        "copy": { "body": { "length": 2048 } },
                        "visible": false,
                    })
                );
            }
            "/static-only" | "/prop-unselected" => {
                assert_eq!(bootstrap["state"], json!({}));
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn parity_routes_inside_single_use_if_and_proto_route_param() {
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>IfRoute</title></head><body>
  <if condition="showRoute"><route path="/items/:__proto__" component="proto-item" exact></route></if>
</body></html>"#,
        ),
        (
            "proto-item.html",
            r#"<template><section>{{title}}</section></template>"#,
        ),
    ];

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );

    let state = json!({ "showRoute": true, "title": "ProtoParam" });
    let path = "/items/val123";
    let rust_html = fx.rust_render(&state, &RenderOptions::new("index.html", path));
    let rust_partial = fx
        .protocol
        .render_partial_json(
            &serde_json::to_string(&state).unwrap(),
            "index.html",
            path,
            "",
        )
        .unwrap();
    assert!(rust_partial.contains("\"__proto__\":\"val123\""));

    let res = run_node_cases(
        &fx.js_path,
        &json!([
            { "kind": "render", "name": "if-route-render", "state": state, "options": { "requestPath": path } },
            { "kind": "partial", "name": "if-route-partial", "state": state, "entry": "index.html", "requestPath": path, "inventory": "" }
        ]),
    );
    assert_route_html_parity(
        "single-use if route + __proto__ param render",
        res[0]["html"].as_str().unwrap(),
        &rust_html,
    );
    assert_json_parity(
        "single-use if route + __proto__ param partial",
        res[1]["json"].as_str().unwrap(),
        &rust_partial,
    );
}

#[test]
fn parity_nested_loop_shadows_same_named_component_prop() {
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>LoopShadow</title></head><body>
  <grid-view :row="{{propRow}}"></grid-view>
</body></html>"#,
        ),
        (
            "grid-view.html",
            r#"<template><div><for each="row in rows"><for each="cell in row.cells"><span>{{row.name}}:{{cell}}</span></for></for></div></template>"#,
        ),
    ];

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );

    let state = json!({
        "propRow": { "name": "WRONG_PROP" },
        "rows": [
            { "cells": ["a", "b"], "name": "R1" },
            { "cells": ["c"], "name": "R2" }
        ]
    });

    let rust_html = fx.rust_render(&state, &RenderOptions::new("index.html", "/"));
    assert!(rust_html.contains("R1:a"));
    assert!(rust_html.contains("R2:c"));
    assert!(!rust_html.contains("WRONG_PROP"));

    let res = run_node_cases(
        &fx.js_path,
        &json!([{ "kind": "render", "name": "nested-loop-shadow", "state": state }]),
    );
    assert_html_eq(
        "nested loop shadows same-named component prop",
        res[0]["html"].as_str().unwrap(),
        &rust_html,
    );
}

#[test]
fn parity_string_length_in_complex_prop_and_boundary_key() {
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>Len</title></head><body>
  <boundary name="k" key="{{label.length}}"><len-badge :n="{{label.length}}"></len-badge></boundary>
</body></html>"#,
        ),
        ("len-badge.html", r#"<template><em>{{n}}</em></template>"#),
    ];

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );

    // "🚀é" is 6 UTF-8 bytes (vs 3 UTF-16 code units).
    let state = json!({ "label": "\u{1F680}\u{00E9}" });
    let rust_html = fx.rust_render(&state, &RenderOptions::new("index.html", "/"));
    assert!(rust_html.contains("<em>6</em>"));

    let res = run_node_cases(
        &fx.js_path,
        &json!([
            { "kind": "render", "name": "complex-prop-len", "state": state },
            {
                "kind": "stream",
                "name": "boundary-key-len",
                "options": {},
                "ops": [{ "op": "start", "state": state }]
            }
        ]),
    );
    assert_html_eq(
        "complex prop non-ASCII UTF-8 length",
        res[0]["html"].as_str().unwrap(),
        &rust_html,
    );
    assert_eq!(res[1]["steps"][0]["boundary"]["key"].as_u64(), Some(6));
}

#[test]
fn parity_rust_f64_numeric_string_predicate_grammar() {
    let files = [(
        "index.html",
        r#"<!DOCTYPE html><html><head><title>Num</title></head><body>
  <if condition="a > 0"><span id="a">A</span></if>
  <if condition="b > 10"><span id="b">B</span></if>
  <if condition="c < 0"><span id="c">C</span></if>
</body></html>"#,
    )];

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );

    let ok_state = json!({ "a": "NaN", "b": "Infinity", "c": "-inf" });
    let rust_html = fx.rust_render(&ok_state, &RenderOptions::new("index.html", "/"));
    assert!(!rust_html.contains("id=\"a\""));
    assert!(rust_html.contains("id=\"b\""));
    assert!(rust_html.contains("id=\"c\""));

    let res = run_node_cases(
        &fx.js_path,
        &json!([{ "kind": "render", "name": "nan-inf", "state": ok_state }]),
    );
    assert_html_eq(
        "Rust f64 NaN/Infinity/-inf comparison parity",
        res[0]["html"].as_str().unwrap(),
        &rust_html,
    );

    // Hex string "0x10" must be rejected just like Rust's str::parse::<f64>().
    let hex_state = json!({ "a": "0x10", "b": "20", "c": "-1" });
    let mut w = StringWriter::default();
    assert!(fx
        .handler()
        .render(
            &fx.protocol,
            &hex_state,
            &RenderOptions::new("index.html", "/"),
            &mut w
        )
        .is_err());

    let probe = r#"
import { pathToFileURL } from "node:url";
const mod = await import(pathToFileURL(process.argv[1]).href);
let threw = false;
try { mod.render({ a: "0x10", b: "20", c: "-1" }); } catch { threw = true; }
if (!threw) process.exit(1);
"#;
    let out = Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(probe)
        .arg(&fx.js_path)
        .output()
        .expect("spawn node");
    assert!(
        out.status.success(),
        "JS SSR must reject 0x10 numeric string like Rust: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn parity_live_undefined_narrow_event_read_and_streaming_guards() {
    // 1. Live JS `undefined` inside a narrow hydration read must emit valid JSON (no `undefined`).
    let files_narrow = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>Undef</title></head><body><u-card></u-card></body></html>"#,
        ),
        (
            "u-card.html",
            r#"<template shadowrootmode="open"><button @click="{pick(profile.id, rows.0.id)}">Go</button></template>"#,
        ),
        (
            "u-card.ts",
            r#"import { WebUIElement } from "@microsoft/webui-framework";
export class UCard extends WebUIElement { pick(_a: unknown, _b: unknown) {} }
customElements.define("u-card", UCard);"#,
        ),
    ];
    let fx_narrow = CompiledFixture::build(
        &files_narrow,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );
    let narrow_probe = r#"
import { pathToFileURL } from "node:url";
const mod = await import(pathToFileURL(process.argv[1]).href);
const live = { profile: { id: undefined }, rows: [undefined, { id: "ok" }] };
const html = mod.render(live);
const m = html.match(/id="webui-data">([\s\S]*?)<\/script>/);
if (!m) throw new Error("missing webui-data");
const boot = JSON.parse(m[1]);
if (JSON.stringify(boot.state) !== '{"profile":{},"rows":[null,null]}') {
  throw new Error("unexpected shaped state: " + JSON.stringify(boot.state));
}
const partial = JSON.parse(mod.renderPartial(live, "index.html", "/", ""));
if (JSON.stringify(partial.state) !== '{"profile":{},"rows":[null,null]}') {
  throw new Error("unexpected partial state: " + JSON.stringify(partial.state));
}
"#;
    let out1 = Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(narrow_probe)
        .arg(&fx_narrow.js_path)
        .output()
        .expect("spawn node");
    assert!(
        out1.status.success(),
        "undefined narrow read probe failed: {}",
        String::from_utf8_lossy(&out1.stderr)
    );

    // 2. Zero-boundary protocol with a routed component host must reject streamResponse().start().
    let files_zstr = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>Plain</title></head><body><route path="/" component="plain-page"></route></body></html>"#,
        ),
        ("plain-page.html", r#"<template><p>plain</p></template>"#),
    ];
    let fx_zstr = CompiledFixture::build(
        &files_zstr,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );
    let zstr_probe = r#"
import { pathToFileURL } from "node:url";
const mod = await import(pathToFileURL(process.argv[1]).href);
const s = mod.streamResponse({ requestPath: "/" });
let errMsg = "";
try { s.start({}); } catch (e) { errMsg = String(e.message || e); }
if (!errMsg.includes("component host has no boundary or generated component span")) {
  throw new Error("expected uncheckpointed host rejection, got: " + errMsg);
}
"#;
    let out2 = Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(zstr_probe)
        .arg(&fx_zstr.js_path)
        .output()
        .expect("spawn node");
    assert!(
        out2.status.success(),
        "zero-boundary rejection probe failed: {}",
        String::from_utf8_lossy(&out2.stderr)
    );

    // 3. Cyclic object rejected in start(), DAG allowed, and failed resume() does not corrupt ctx.s.
    let files_stream = [(
        "index.html",
        r#"<!DOCTYPE html><html><head><title>S</title></head><body>
  <boundary name="b0"><p>{{a.x}}|{{b.x}}</p></boundary>
</body></html>"#,
    )];
    let fx_stream = CompiledFixture::build(
        &files_stream,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );
    let stream_probe = r#"
import { pathToFileURL } from "node:url";
const mod = await import(pathToFileURL(process.argv[1]).href);

// Cyclic live state must throw TypeError (not hang).
const cyc = {};
cyc.self = cyc;
let cycErr = null;
try { mod.streamResponse().start(cyc); } catch (e) { cycErr = e; }
if (!(cycErr instanceof TypeError)) throw new Error("expected TypeError on cyclic state");

// Shared DAG references must succeed, and invalid resume($webui.assetBase: 42) must leave ctx.s intact.
const shared = { x: "good" };
const sess = mod.streamResponse();
const s0 = sess.start({ a: shared, b: shared });
let badResume = false;
try { sess.resume(s0.boundary.instanceId, { a: { x: "POISON" }, $webui: { assetBase: 42 } }); }
catch { badResume = true; }
if (!badResume) throw new Error("expected invalid $webui.assetBase resume to throw");
const s1 = sess.resumeCurrent(s0.boundary.instanceId, "final");
const html1 = Buffer.from(s1.bytes).toString("utf8");
if (!html1.includes("good|good") || html1.includes("POISON")) {
  throw new Error("failed resume corrupted retained state: " + html1);
}
const s2 = sess.advance();
if (!s2.done) throw new Error("expected done");
"#;
    let out3 = Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(stream_probe)
        .arg(&fx_stream.js_path)
        .output()
        .expect("spawn node");
    assert!(
        out3.status.success(),
        "streaming cycle/atomic-resume probe failed: {}",
        String::from_utf8_lossy(&out3.stderr)
    );
}

#[test]
fn parity_canonical_utf8_object_key_order_unsorted_and_integer_keys() {
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>KeyOrder</title></head><body>
  <order-card></order-card>
</body></html>"#,
        ),
        (
            "order-card.html",
            r#"<template shadowrootmode="open"><p>{{obj.a}}|{{big.id}}</p></template>"#,
        ),
        (
            "order-card.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework";
export class OrderCard extends WebUIElement {
  @observable obj: Record<string, unknown> = {};
  @observable big: Record<string, unknown> = {};
}
customElements.define("order-card", OrderCard);"#,
        ),
    ];

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );

    // Unsorted top-level and nested object keys with integer-like keys ("10", "2", "1"),
    // BMP private-use ("\u{E000}") vs supplementary emoji ("\u{1F680}"), and a >2^53 integer.
    // Top-level projected `hydration_keys` sort in canonical UTF-8/code-point order ("big", "obj"),
    // while nested objects preserve V8/JSC `JSON.stringify` (`OwnPropertyKeys`) order — matching
    // `@microsoft/webui` `Protocol.render(stateObject)` (`JSON.stringify` -> `JsonTape` `compact_raw_json`).
    let raw_state = concat!(
        r#"{"z":9,"2":"two","10":"ten","#,
        r#""obj":{"b":2,"2":"n2","10":"n10","\uD83D\uDE80":"rocket","\uE000":"pua","1":"n1","a":1},"#,
        r#""big":{"z":1,"2":"b2","10":"b10","id":9007199254740993}}"#
    );
    let expected_obj_json =
        "{\"1\":\"n1\",\"2\":\"n2\",\"10\":\"n10\",\"b\":2,\"\u{1F680}\":\"rocket\",\"\u{E000}\":\"pua\",\"a\":1}";
    let expected_big_json = "{\"2\":\"b2\",\"10\":\"b10\",\"z\":1,\"id\":9007199254740993}";

    // Equivalent JSON string produced by Node's `JSON.stringify(stateObject)` before crossing N-API into `JsonTape`:
    let v8_canonical_input = format!(
        r#"{{"2":"two","10":"ten","z":9,"obj":{expected_obj_json},"big":{expected_big_json}}}"#
    );
    let rust_tape =
        webui_handler::OwnedJsonTape::parse_str(&v8_canonical_input).expect("parse tape");
    let mut tape_writer = StringWriter::default();
    fx.handler()
        .render(
            &fx.protocol,
            &rust_tape,
            &RenderOptions::new("index.html", "/"),
            &mut tape_writer,
        )
        .expect("rust tape render");
    let rust_tape_html = tape_writer.0;
    let rust_partial = fx
        .protocol
        .render_partial_json(&v8_canonical_input, "index.html", "/", "")
        .unwrap();

    let res = run_node_cases(
        &fx.js_path,
        &json!([
            { "kind": "render", "name": "str", "stateString": raw_state },
            { "kind": "render", "name": "bytes", "stateBytes": raw_state },
            { "kind": "partial", "name": "partial-str", "stateString": raw_state, "entry": "index.html", "requestPath": "/", "inventory": "" },
            { "kind": "partial", "name": "partial-bytes", "stateBytes": raw_state, "entry": "index.html", "requestPath": "/", "inventory": "" }
        ]),
    );

    for (idx, label) in [(0, "string"), (1, "bytes")] {
        let js_html = res[idx]["html"].as_str().unwrap();
        assert!(
            js_html.contains(&format!(
                "\"big\":{expected_big_json},\"obj\":{expected_obj_json}"
            )),
            "JS #webui-data ({label}) must keep top-level hydration_keys sorted and nested keys in JSON.stringify order: {js_html}"
        );
        let split_tag = "<script type=\"application/json\" id=\"webui-data\">";
        let (j_pre, j_rest) = js_html.split_once(split_tag).expect("js webui-data");
        let (r_pre, r_rest) = rust_tape_html
            .split_once(split_tag)
            .expect("rust webui-data");
        assert_html_eq(&format!("key-order markup ({label})"), j_pre, r_pre);
        let (j_json, j_suf) = j_rest.split_once("</script>").expect("js script close");
        let (r_json, r_suf) = r_rest.split_once("</script>").expect("rust script close");
        assert_html_eq(&format!("key-order suffix ({label})"), j_suf, r_suf);
        let jv: Value = serde_json::from_str(j_json).expect("js bootstrap json");
        let rv: Value = serde_json::from_str(r_json).expect("rust bootstrap json");
        assert_eq!(jv, rv, "bootstrap JSON value mismatch ({label})");
    }
    for (idx, label) in [(2, "string"), (3, "bytes")] {
        let js_partial = res[idx]["json"].as_str().unwrap();
        assert!(
            js_partial.contains(&format!(
                "\"big\":{expected_big_json},\"obj\":{expected_obj_json}"
            )),
            "JS renderPartial ({label}) must keep top-level keys sorted and nested keys in JSON.stringify order: {js_partial}"
        );
        assert_json_parity(
            &format!("canonical key order partial ({label})"),
            js_partial,
            &rust_partial,
        );
    }
}

#[test]
fn parity_inlined_light_dom_leaf_css_across_strategies() {
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>{{title}}</title></head><body>
  <boundary name="b0"><pill-host heading="{{extra}}"></pill-host></boundary>
</body></html>"#,
        ),
        (
            "pill-host.html",
            r#"<template><section><leaf-pill label="{{heading}}"></leaf-pill></section></template>"#,
        ),
        (
            "leaf-pill.html",
            r#"<template><span class="pill">{{label}}</span></template>"#,
        ),
        ("leaf-pill.css", ".pill { border-radius: 999px; }"),
    ];

    let state = json!({ "extra": "streamed", "title": "Inlined" });

    for css in [CssStrategy::Link, CssStrategy::Style, CssStrategy::Module] {
        let fx = CompiledFixture::build(
            &files,
            FixtureConfig {
                css,
                dom: DomStrategy::Light,
                css_bundle: false,
                plugin: Some(Plugin::WebUI),
                asset_base: None,
            },
        );
        let raw_proto = webui_protocol::WebUIProtocol::from_bytes(&fx.protocol_bytes)
            .expect("decode raw proto");
        assert!(
            !raw_proto.fragments.contains_key("leaf-pill"),
            "leaf-pill must be compile-time inlined so style-only inlined asset paths run ({css:?})"
        );
        assert!(
            raw_proto.components.contains_key("leaf-pill"),
            "leaf-pill style metadata must remain in components table ({css:?})"
        );
        let rust_html = fx.rust_render(&state, &RenderOptions::new("index.html", "/"));

        // Also run full progressive streaming (`start` -> `resumeCurrent` -> `advance`)
        // so module-scoped `_addStyleOnlyInlined` is exercised in Link/Style/Module checkpoints.
        let protocol_arc =
            std::sync::Arc::new(Protocol::from_bytes(&fx.protocol_bytes).expect("decode proto"));
        let handler_arc = std::sync::Arc::new(fx.handler());
        let mut rust_sess = StreamingSession::new(
            handler_arc,
            protocol_arc,
            SessionOptions::new("index.html", "/"),
        )
        .expect("new session");
        let s0 = rust_sess.start(&state).expect("start");
        let b0 = s0.boundary.as_ref().expect("b0");
        let s1 = rust_sess
            .resume_current(b0.instance_id, BoundaryMode::Final)
            .expect("resumeCurrent");
        let s2 = rust_sess.advance().expect("advance");
        assert!(s2.done);
        let rust_steps: Vec<String> = [s0, s1, s2]
            .into_iter()
            .map(|s| String::from_utf8(s.bytes).unwrap())
            .collect();

        let res = run_node_cases(
            &fx.js_path,
            &json!([
                { "kind": "render", "name": format!("inlined-{css:?}"), "state": state },
                {
                    "kind": "stream",
                    "name": format!("inlined-stream-{css:?}"),
                    "options": {},
                    "ops": [
                        { "op": "start", "state": state },
                        { "op": "resumeCurrent", "id": 0, "mode": "final" },
                        { "op": "advance" }
                    ]
                }
            ]),
        );
        assert_html_eq(
            &format!("inlined Light-DOM leaf CSS ({css:?})"),
            res[0]["html"].as_str().unwrap(),
            &rust_html,
        );
        let js_steps = res[1]["steps"].as_array().unwrap();
        assert_eq!(js_steps.len(), rust_steps.len());
        for (i, rust_chunk) in rust_steps.iter().enumerate() {
            assert_html_eq(
                &format!("inlined Light-DOM leaf CSS stream ({css:?}) step {i}"),
                js_steps[i]["bytes"].as_str().unwrap(),
                rust_chunk,
            );
        }
    }
}

#[test]
fn parity_hybrid_dpu_out_of_order_deferral_and_preload_hoisting() {
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>{{title}}</title></head><body>
  <header>{{title}}</header>
  <boundary name="slow-hero" defer>
    <fallback><if condition="showSkel"><div class="skel">{{skelLabel}} {{{skelRaw}}}</div></if></fallback>
    <link rel="preload" as="image" href="/hero.avif">
    <hero-card></hero-card>
  </boundary>
  <boundary name="fast-inline">
    <fast-banner></fast-banner>
  </boundary>
  <boundary name="slow-html" defer>
    <article class="prose"><p>{{prose}}</p></article>
  </boundary>
</body></html>"#,
        ),
        (
            "hero-card.html",
            r#"<template shadowrootmode="open"><section class="hero"><h2>{{heroTitle}}</h2></section></template>"#,
        ),
        ("hero-card.css", ".hero { padding: 16px; }"),
        (
            "hero-card.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework";
export class HeroCard extends WebUIElement {
  @observable heroTitle = "";
}
customElements.define("hero-card", HeroCard);"#,
        ),
        (
            "fast-banner.html",
            r#"<template shadowrootmode="open"><p>{{banner}}</p></template>"#,
        ),
        ("fast-banner.css", "p { margin: 0; }"),
    ];

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Link,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: Some("https://cdn.example.com/assets/"),
        },
    );

    let shell_state = json!({
        "banner": "Fast inline!",
        "showSkel": true,
        "skelLabel": "Loading hero...",
        "skelRaw": "<b>...</b>",
        "title": "Hybrid DPU"
    });
    let prose_state = json!({ "prose": "Resolved pure HTML out of order" });
    let hero_state = json!({ "heroTitle": "Resolved interactive hero" });
    let hero_patch = json!({ "heroTitle": "Live patched hero" });

    let stream_nonce = test_nonce();
    let mut sess_opts = SessionOptions::new("index.html", "/");
    sess_opts.nonce = Some(stream_nonce.clone());
    sess_opts.body_inject = Some("<!--tail-inject-->".to_owned());

    let protocol_arc =
        std::sync::Arc::new(Protocol::from_bytes(&fx.protocol_bytes).expect("decode proto"));
    let handler_arc = std::sync::Arc::new(fx.handler());
    let mut rust_sess =
        StreamingSession::new(handler_arc, protocol_arc, sess_opts).expect("new session");

    // Step 0: start -> stops at b0 (slow-hero, deferrable = true)
    let s0 = rust_sess.start(&shell_state).expect("start");
    let b0 = s0.boundary.as_ref().expect("b0");
    assert_eq!(b0.name.as_ref(), "slow-hero");
    assert!(b0.deferrable);
    assert_eq!(rust_sess.deferred_count(), 0);

    // Step 1: advance() defers b0 (emits <?start name="wb0">...fallback...<?end>) -> stops at b1 (fast-inline)
    let s1 = rust_sess.advance().expect("defer b0");
    let b1 = s1.boundary.as_ref().expect("b1");
    assert_eq!(b1.name.as_ref(), "fast-inline");
    assert!(b1.deferrable);
    assert_eq!(rust_sess.deferred_count(), 1);

    // Step 2: resumeCurrent b1 inline in order
    let s2 = rust_sess
        .resume_current(b1.instance_id, BoundaryMode::Final)
        .expect("resumeCurrent b1");
    assert!(s2.boundary.is_none() && !s2.done);

    // Step 3: advance() past b1 -> stops at b2 (slow-html)
    let s3 = rust_sess.advance().expect("advance to b2");
    let b2 = s3.boundary.as_ref().expect("b2");
    assert_eq!(b2.name.as_ref(), "slow-html");
    assert!(b2.deferrable);

    // Step 4: advance() defers b2 (emits <?marker name="wb2">) and flushes shell to body_end pause!
    let s4 = rust_sess.advance().expect("defer b2 to body_end");
    assert!(s4.boundary.is_none() && !s4.done);
    assert_eq!(rust_sess.deferred_count(), 2);

    // Step 5: resolve b2 FIRST (reverse completion order; scriptless pure HTML -> omits JSON/sentinel)
    let s5 = rust_sess
        .resume(b2.instance_id, &prose_state, BoundaryMode::Final)
        .expect("resume deferred b2");
    assert!(s5.boundary.is_none() && !s5.done);
    assert_eq!(rust_sess.deferred_count(), 1);

    // Step 6: resolve b0 SECOND as Updatable (hoists <link rel="preload" as="image"> + Shadow CSS preload!)
    let s6 = rust_sess
        .resume(b0.instance_id, &hero_state, BoundaryMode::Updatable)
        .expect("resume deferred b0");
    assert!(s6.boundary.is_none() && !s6.done);
    assert_eq!(rust_sess.deferred_count(), 0);

    // Step 7: update() on deferred updatable b0 before closing terminal
    let u0 = rust_sess
        .update(b0.instance_id, &hero_patch)
        .expect("update b0");

    // Step 8: advance() emits terminal and completes response
    let s7 = rust_sess.advance().expect("final advance");
    assert!(s7.done);

    let rust_steps: Vec<(String, usize)> = vec![
        (String::from_utf8(s0.bytes).unwrap(), 0),
        (String::from_utf8(s1.bytes).unwrap(), 1),
        (String::from_utf8(s2.bytes).unwrap(), 1),
        (String::from_utf8(s3.bytes).unwrap(), 1),
        (String::from_utf8(s4.bytes).unwrap(), 2),
        (String::from_utf8(s5.bytes).unwrap(), 1),
        (String::from_utf8(s6.bytes).unwrap(), 0),
        (String::from_utf8(u0).unwrap(), 0),
        (String::from_utf8(s7.bytes).unwrap(), 0),
    ];

    assert!(rust_steps[1].0.contains("<?start name=\"wb0\">"));
    assert!(!rust_steps[1].0.contains("<!--wc-->"));
    assert!(rust_steps[4].0.contains("<?marker name=\"wb2\">"));
    assert!(rust_steps[4].0.contains("<!--tail-inject-->"));
    assert!(rust_steps[5].0.starts_with("<template for=\"wb2\">"));
    assert!(!rust_steps[5].0.contains("webui-hydrate"));
    assert!(
        rust_steps[6]
            .0
            .starts_with("<link rel=\"preload\" as=\"image\" href=\"/hero.avif\">"),
        "actual rust_steps[6]: {:?}",
        rust_steps[6].0
    );
    assert!(rust_steps[6]
        .0
        .contains("<template for=\"wb0\"><!--wb:0-->"));
    assert!(rust_steps[6].0.ends_with("</template>\n"));

    let res = run_node_cases(
        &fx.js_path,
        &json!([{
            "kind": "stream",
            "name": "hybrid-dpu",
            "options": {
                "nonce": stream_nonce,
                "bodyInject": "<!--tail-inject-->"
            },
            "ops": [
                { "op": "start", "state": shell_state },
                { "op": "advance" },
                { "op": "resumeCurrent", "id": 1, "mode": "final" },
                { "op": "advance" },
                { "op": "advance" },
                { "op": "resume", "id": 2, "state": prose_state, "mode": "final" },
                { "op": "resume", "id": 0, "state": hero_state, "mode": "updatable" },
                { "op": "update", "id": 0, "patch": hero_patch },
                { "op": "advance" }
            ]
        }]),
    );

    let js_steps = res[0]["steps"].as_array().unwrap();
    assert_eq!(js_steps.len(), rust_steps.len());
    assert_eq!(js_steps[0]["boundary"]["deferrable"].as_bool(), Some(true));
    assert_eq!(js_steps[1]["boundary"]["deferrable"].as_bool(), Some(true));
    for (i, (rust_chunk, expected_deferred)) in rust_steps.iter().enumerate() {
        assert_html_eq(
            &format!("hybrid DPU step {i}"),
            js_steps[i]["bytes"].as_str().unwrap(),
            rust_chunk,
        );
        assert_eq!(
            js_steps[i]["deferredCount"].as_u64(),
            Some(*expected_deferred as u64),
            "deferredCount mismatch at step {i}"
        );
    }
    assert_eq!(js_steps[8]["done"].as_bool(), Some(true));
}

#[test]
fn parity_mixed_css_strategy_overrides_render_partial_and_stream() {
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>Mixed CSS</title></head><body>
  <boundary name="nav"><link-nav></link-nav></boundary>
  <boundary name="deferred" defer><style-card></style-card><mod-chip></mod-chip></boundary>
  <boundary name="route">
    <route path="/" component="home-panel" exact></route>
    <route path="/detail" component="detail-panel" exact></route>
  </boundary>
</body></html>"#,
        ),
        (
            "link-nav/link-nav.html",
            r#"<template shadowrootmode="open"><nav class="ln">{{navLabel}}</nav></template>"#,
        ),
        ("link-nav/link-nav.link.css", ".ln { color: teal; }"),
        (
            "style-card/style-card.html",
            r#"<template shadowrootmode="open"><section class="sc">{{cardTitle}}</section></template>"#,
        ),
        ("style-card/style-card.style.css", ".sc { color: crimson; }"),
        (
            "mod-chip/mod-chip.html",
            r#"<template shadowrootmode="open"><span class="mc">{{chipLabel}}</span></template>"#,
        ),
        ("mod-chip/mod-chip.module.css", ".mc { color: purple; }"),
        (
            "home-panel/home-panel.html",
            r#"<template><div class="hp">Home Style</div></template>"#,
        ),
        ("home-panel/home-panel.css", ".hp { color: navy; }"),
        (
            "detail-panel/detail-panel.html",
            r#"<template><article class="dp">Detail Link</article></template>"#,
        ),
        (
            "detail-panel/detail-panel.link.css",
            ".dp { color: forestgreen; }",
        ),
    ];

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );

    let state = json!({
        "cardTitle": "Crimson Card",
        "chipLabel": "Purple Chip",
        "navLabel": "Top Link"
    });

    // 1. Buffered `render` parity on `/` and `/detail`.
    let rust_home = fx.rust_render(&state, &RenderOptions::new("index.html", "/"));
    let rust_detail = fx.rust_render(&state, &RenderOptions::new("index.html", "/detail"));

    // 2. `renderPartial` parity on `/detail` (cold + warm inventory).
    let state_str = serde_json::to_string(&state).unwrap();
    let rust_partial_cold = fx
        .protocol
        .render_partial_json(&state_str, "index.html", "/detail", "")
        .expect("rust partial cold");
    let rust_partial_warm = fx
        .protocol
        .render_partial_json(&state_str, "index.html", "/detail", "01")
        .expect("rust partial warm");

    // 3. `streamResponse` parity with eager + deferred `<boundary defer>` mixed overrides.
    let protocol_arc =
        std::sync::Arc::new(Protocol::from_bytes(&fx.protocol_bytes).expect("decode proto"));
    let handler_arc = std::sync::Arc::new(fx.handler());
    let mut rust_sess = StreamingSession::new(
        handler_arc,
        protocol_arc,
        SessionOptions::new("index.html", "/detail"),
    )
    .expect("new session");
    let s0 = rust_sess.start(&state).expect("start");
    let b0 = s0.boundary.as_ref().expect("nav boundary").instance_id;
    let s1 = rust_sess
        .resume_current(b0, BoundaryMode::Final)
        .expect("resume nav");
    let s2 = rust_sess.advance().expect("advance to deferred");
    let b1 = s2.boundary.as_ref().expect("deferred boundary").instance_id;
    let s3 = rust_sess.advance().expect("advance to route");
    let b2 = s3.boundary.as_ref().expect("route boundary").instance_id;
    let s4 = rust_sess
        .resume_current(b2, BoundaryMode::Final)
        .expect("resume route");
    let s5 = rust_sess.advance().expect("advance past route");
    let s6 = rust_sess
        .resume(b1, &state, BoundaryMode::Final)
        .expect("resume deferred");
    let s7 = rust_sess.advance().expect("finish");
    assert!(s7.done);
    let rust_steps: Vec<String> = [s0, s1, s2, s3, s4, s5, s6, s7]
        .into_iter()
        .map(|s| String::from_utf8(s.bytes).unwrap())
        .collect();

    let res = run_node_cases(
        &fx.js_path,
        &json!([
            { "kind": "render", "name": "mixed-home", "state": state, "options": { "requestPath": "/" } },
            { "kind": "render", "name": "mixed-detail", "state": state, "options": { "requestPath": "/detail" } },
            { "kind": "partial", "name": "mixed-partial-cold", "state": state, "entry": "index.html", "requestPath": "/detail", "inventory": "" },
            { "kind": "partial", "name": "mixed-partial-warm", "state": state, "entry": "index.html", "requestPath": "/detail", "inventory": "01" },
            {
                "kind": "stream",
                "name": "mixed-stream",
                "options": { "requestPath": "/detail" },
                "ops": [
                    { "op": "start", "state": state },
                    { "op": "resumeCurrent", "id": 0, "mode": "final" },
                    { "op": "advance" },
                    { "op": "advance" },
                    { "op": "resumeCurrent", "id": 2, "mode": "final" },
                    { "op": "advance" },
                    { "op": "resume", "id": 1, "state": state, "mode": "final" },
                    { "op": "advance" }
                ]
            }
        ]),
    );

    assert_route_html_parity(
        "mixed CSS render /",
        res[0]["html"].as_str().unwrap(),
        &rust_home,
    );
    assert_route_html_parity(
        "mixed CSS render /detail",
        res[1]["html"].as_str().unwrap(),
        &rust_detail,
    );
    assert_json_parity(
        "mixed CSS partial cold",
        res[2]["json"].as_str().unwrap(),
        &rust_partial_cold,
    );
    assert_json_parity(
        "mixed CSS partial warm",
        res[3]["json"].as_str().unwrap(),
        &rust_partial_warm,
    );
    let js_steps = res[4]["steps"].as_array().unwrap();
    assert_eq!(js_steps.len(), rust_steps.len());
    for (i, rust_chunk) in rust_steps.iter().enumerate() {
        assert_route_stream_chunk_parity(
            &format!("mixed CSS stream step {i}"),
            js_steps[i]["bytes"].as_str().unwrap(),
            rust_chunk,
        );
    }
}

#[test]
fn parity_outlet_absolute_root_child_preserves_parent_base() {
    let files = [
        (
            "index.html",
            concat!(
                "<!doctype html><html><head><title>Nested Outlet</title></head><body>",
                r#"<route path="/p" component="parent-shell">"#,
                r#"<route path="/" component="root-shell">"#,
                r#"<route path="leaf" component="leaf-page"></route>"#,
                r#"<route path="other" component="other-page"></route>"#,
                "</route></route>",
                "</body></html>",
            ),
        ),
        (
            "parent-shell.html",
            "<template><section><outlet></outlet></section></template>",
        ),
        (
            "root-shell.html",
            "<template><main><outlet></outlet></main></template>",
        ),
        ("leaf-page.html", "<template><p>{{leafVal}}</p></template>"),
        (
            "other-page.html",
            "<template><p>{{otherVal}}</p></template>",
        ),
    ];

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );
    let state = json!({ "leafVal": "LEAF", "otherVal": "OTHER" });
    let state_str = serde_json::to_string(&state).unwrap();
    let rust_html = fx.rust_render(&state, &RenderOptions::new("index.html", "/p/leaf"));
    let rust_partial = fx
        .protocol
        .render_partial_json(&state_str, "index.html", "/p/leaf", "")
        .expect("rust partial");
    assert!(rust_html.contains("<p>LEAF</p>"));
    assert!(rust_partial.contains(r#""component":"leaf-page""#));

    let res = run_node_cases(
        &fx.js_path,
        &json!([
            { "kind": "render", "name": "outlet-abs-root", "state": state, "options": { "requestPath": "/p/leaf" } },
            { "kind": "partial", "name": "outlet-abs-root-partial", "state": state, "entry": "index.html", "requestPath": "/p/leaf", "inventory": "" }
        ]),
    );
    assert_route_html_parity(
        "outlet abs-root render /p/leaf",
        res[0]["html"].as_str().unwrap(),
        &rust_html,
    );
    assert_json_parity(
        "outlet abs-root partial /p/leaf",
        res[1]["json"].as_str().unwrap(),
        &rust_partial,
    );
}

#[test]
fn parity_shared_component_sibling_routes_activate_only_matched_sibling() {
    let files = [
        (
            "index.html",
            concat!(
                "<!doctype html><html><head><title>Shared Siblings</title></head><body>",
                r#"<route path="/first" component="shared-view">"#,
                r#"<route path="child" component="first-child"></route>"#,
                "</route>",
                r#"<route path="/second" component="shared-view">"#,
                r#"<route path="child" component="second-child"></route>"#,
                "</route>",
                "</body></html>",
            ),
        ),
        (
            "shared-view.html",
            "<template><section><p>{{label}}</p><outlet></outlet></section></template>",
        ),
        (
            "shared-view.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework";
export class SharedView extends WebUIElement { @observable label = ""; }
customElements.define("shared-view", SharedView);"#,
        ),
        (
            "first-child.html",
            "<template><span>{{firstOnly}}</span></template>",
        ),
        (
            "first-child.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework";
export class FirstChild extends WebUIElement { @observable firstOnly = ""; }
customElements.define("first-child", FirstChild);"#,
        ),
        (
            "second-child.html",
            "<template><span>{{secondOnly}}</span></template>",
        ),
        (
            "second-child.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework";
export class SecondChild extends WebUIElement { @observable secondOnly = ""; }
customElements.define("second-child", SecondChild);"#,
        ),
    ];

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );
    let state = json!({
        "label": "Only Once",
        "firstOnly": "UNMATCHED_FIRST_SECRET",
        "secondOnly": "MATCHED_SECOND_VALUE",
        "unrelated": "NEVER_EMITTED"
    });
    let state_str = serde_json::to_string(&state).unwrap();
    let rust_html = fx.rust_render(&state, &RenderOptions::new("index.html", "/second/child"));
    let rust_partial = fx
        .protocol
        .render_partial_json(&state_str, "index.html", "/second/child", "")
        .expect("rust partial");
    assert_eq!(
        rust_html.matches(" active>").count(),
        2,
        "only the matched parent + child routes must activate: {rust_html}"
    );
    assert_eq!(
        rust_partial.matches(r#""component":"shared-view""#).count(),
        1,
        "route chain must contain exactly one shared-view entry: {rust_partial}"
    );
    assert!(
        !rust_html.contains("UNMATCHED_FIRST_SECRET")
            && !rust_partial.contains("UNMATCHED_FIRST_SECRET"),
        "unmatched sibling route state must not leak into emitted state"
    );
    assert!(
        rust_html.contains("MATCHED_SECOND_VALUE") && rust_partial.contains("MATCHED_SECOND_VALUE")
    );

    let res = run_node_cases(
        &fx.js_path,
        &json!([
            { "kind": "render", "name": "shared-sibling-render", "state": state, "options": { "requestPath": "/second/child" } },
            { "kind": "partial", "name": "shared-sibling-partial", "state": state, "entry": "index.html", "requestPath": "/second/child", "inventory": "" }
        ]),
    );
    let js_html = res[0]["html"].as_str().unwrap();
    let js_partial = res[1]["json"].as_str().unwrap();
    assert!(
        !js_html.contains("UNMATCHED_FIRST_SECRET")
            && !js_partial.contains("UNMATCHED_FIRST_SECRET"),
        "AOT JS must not retain unmatched sibling state: {js_html} / {js_partial}"
    );
    assert_route_html_parity("shared sibling render /second/child", js_html, &rust_html);
    assert_json_parity(
        "shared sibling partial /second/child",
        js_partial,
        &rust_partial,
    );
}

#[test]
fn parity_routed_light_dom_shell_outlet_deferred_boundaries_b_c_a() {
    let files = [
        (
            "index.html",
            concat!(
                "<!doctype html><html><head><title>Routed Light DOM</title></head><body>",
                r#"<route path="/" component="app-shell">"#,
                r#"<route path="/" component="home-page" exact></route>"#,
                "</route>",
                "</body></html>",
            ),
        ),
        (
            "app-shell.html",
            r#"<div class="shell"><header>{{appTitle}}</header><main><outlet /></main><footer>{{footerText}}</footer></div>"#,
        ),
        (
            "app-shell.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework";
export class AppShell extends WebUIElement {
  @observable appTitle = "";
  @observable footerText = "";
}
customElements.define("app-shell", AppShell);"#,
        ),
        (
            "home-page.html",
            concat!(
                "<section>",
                "<h2>{{heading}}</h2>",
                r#"<boundary name="slot-a" defer><fallback><div class="skel">Loading A...</div></fallback><slot-card></slot-card></boundary>"#,
                r#"<boundary name="slot-b" defer><fallback><div class="skel">Loading B...</div></fallback><slot-card></slot-card></boundary>"#,
                r#"<boundary name="slot-c" defer><fallback><div class="skel">Loading C...</div></fallback><p class="note">{{noteText}}</p></boundary>"#,
                "</section>",
            ),
        ),
        (
            "home-page.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework";
export class HomePage extends WebUIElement {
  @observable heading = "";
  @observable noteText = "";
}
customElements.define("home-page", HomePage);"#,
        ),
        ("slot-card.html", r#"<article>{{cardLabel}}</article>"#),
        (
            "slot-card.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework";
export class SlotCard extends WebUIElement {
  @observable cardLabel = "";
}
customElements.define("slot-card", SlotCard);"#,
        ),
    ];

    let fx = CompiledFixture::build(
        &files,
        FixtureConfig {
            css: CssStrategy::Link,
            dom: DomStrategy::Light,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );

    let shell_state = json!({
        "appTitle": "Workspace",
        "footerText": "Ready",
        "heading": "Home"
    });
    let state_b = json!({ "cardLabel": "Card B" });
    let state_c = json!({ "noteText": "Note C" });
    let state_a = json!({ "cardLabel": "Card A" });

    let stream_nonce = test_nonce();
    let mut sess_opts = SessionOptions::new("index.html", "/");
    sess_opts.nonce = Some(stream_nonce.clone());

    let protocol_arc =
        std::sync::Arc::new(Protocol::from_bytes(&fx.protocol_bytes).expect("decode proto"));
    let handler_arc = std::sync::Arc::new(fx.handler());
    let mut rust_sess =
        StreamingSession::new(handler_arc, protocol_arc, sess_opts).expect("new session");

    let s0 = rust_sess.start(&shell_state).expect("start");
    let b_a = s0.boundary.as_ref().expect("slot-a");
    assert!(b_a.deferrable);
    let s1 = rust_sess.advance().expect("defer a");
    let b_b = s1.boundary.as_ref().expect("slot-b");
    assert!(b_b.deferrable);
    let s2 = rust_sess.advance().expect("defer b");
    let b_c = s2.boundary.as_ref().expect("slot-c");
    assert!(b_c.deferrable);
    let s3 = rust_sess.advance().expect("defer c to body_end");
    assert!(s3.boundary.is_none() && !s3.done);

    // Resolve out-of-order: B -> C -> A
    let sb = rust_sess
        .resume(b_b.instance_id, &state_b, BoundaryMode::Final)
        .expect("resume b");
    let sc = rust_sess
        .resume(b_c.instance_id, &state_c, BoundaryMode::Final)
        .expect("resume c");
    let sa = rust_sess
        .resume(b_a.instance_id, &state_a, BoundaryMode::Final)
        .expect("resume a");
    let done = rust_sess.advance().expect("terminal");
    assert!(done.done);

    let rust_steps: Vec<(String, usize)> = vec![
        (String::from_utf8(s0.bytes).unwrap(), 0),
        (String::from_utf8(s1.bytes).unwrap(), 1),
        (String::from_utf8(s2.bytes).unwrap(), 2),
        (String::from_utf8(s3.bytes).unwrap(), 3),
        (String::from_utf8(sb.bytes).unwrap(), 2),
        (String::from_utf8(sc.bytes).unwrap(), 1),
        (String::from_utf8(sa.bytes).unwrap(), 0),
        (String::from_utf8(done.bytes).unwrap(), 0),
    ];

    assert!(rust_steps[3].0.contains(r#""pendingDeferred":3"#));
    assert!(rust_steps[4].0.contains(r#""enclosingSpanInstanceId":1"#));
    assert!(rust_steps[5].0.contains(r#""enclosingSpanInstanceId":1"#));
    assert!(rust_steps[6].0.contains(r#""enclosingSpanInstanceId":1"#));

    let res = run_node_cases(
        &fx.js_path,
        &json!([{
            "kind": "stream",
            "name": "routed-light-dom-bca",
            "options": { "nonce": stream_nonce },
            "ops": [
                { "op": "start", "state": shell_state },
                { "op": "advance" },
                { "op": "advance" },
                { "op": "advance" },
                { "op": "resume", "id": 1, "state": state_b, "mode": "final" },
                { "op": "resume", "id": 2, "state": state_c, "mode": "final" },
                { "op": "resume", "id": 0, "state": state_a, "mode": "final" },
                { "op": "advance" }
            ]
        }]),
    );

    let js_steps = res[0]["steps"].as_array().unwrap();
    assert_eq!(js_steps.len(), rust_steps.len());
    for (i, (rust_chunk, expected_deferred)) in rust_steps.iter().enumerate() {
        assert_html_eq(
            &format!("routed Light DOM DPU step {i}"),
            js_steps[i]["bytes"].as_str().unwrap(),
            rust_chunk,
        );
        assert_eq!(
            js_steps[i]["deferredCount"].as_u64(),
            Some(*expected_deferred as u64),
            "deferredCount mismatch at step {i}"
        );
    }
    assert_eq!(js_steps[7]["done"].as_bool(), Some(true));
}

#[test]
fn parity_aot_optimizations_edge_cases() {
    // 1. Route-content fragment and template-less route component root retention
    //    under component projection, plus bounded cache eviction (>128 paths),
    //    boxed primitives in start()/resume(), and lazy small-step buffer promotion.
    let files_route = [
        (
            "index.html",
            concat!(
                "<!doctype html><html><head><title>RouteEdge</title></head><body>",
                r#"<route path="/items/:id" component="item-page"><boundary name="rc"><p>{{routeContentMsg}}</p><route path="child" component="child-panel" exact></route></boundary></route>"#,
                "</body></html>",
            ),
        ),
        ("child-panel.html", r#"<span>{{childMsg}}</span>"#),
        (
            "item-page.html",
            r#"<section><boundary name="body"><p>{{templateLessMsg}}|{{num}}|{{str}}|{{flag}}|{{custom}}</p><tiny-list :items="{{items}}"></tiny-list></boundary></section>"#,
        ),
        (
            "tiny-list.html",
            r#"<ul><for each="row in items"><row-leaf :row="{{row}}"></row-leaf></for></ul>"#,
        ),
        ("row-leaf.html", r#"<li>{{row.label}}</li>"#),
        (
            "row-leaf.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework";
export class RowLeaf extends WebUIElement {
  @observable row = { label: "" };
}
customElements.define("row-leaf", RowLeaf);"#,
        ),
    ];
    let fx_route = CompiledFixture::build(
        &files_route,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );

    let route_probe = r#"
import { pathToFileURL } from "node:url";
const mod = await import(pathToFileURL(process.argv[1]).href);

// (a) Route content fragment (including relative child route under updated base) +
//     template-less route component keys retained & boxed primitives unboxed.
const sess = mod.streamResponse({ requestPath: "/items/1/child" });
const s0 = sess.start({
  routeContentMsg: "FromRouteContent",
  childMsg: "FromRelativeChild",
  templateLessMsg: "FromTemplateLess",
  num: new Number(7),
  str: new String("boxed-hi"),
  flag: new Boolean(false),
  custom: { toJSON() { return new Number(42); } },
  items: [{ label: "a" }],
});
const s1 = sess.resumeCurrent(s0.boundary.instanceId, "final");
const s2 = sess.advance();
const s3 = sess.resume(s2.boundary.instanceId, { num: new Number(9), str: new String("patched") }, "final");
const s4 = sess.advance();
if (!s4.done) throw new Error("expected done");
const allHtml = Buffer.concat([s0.bytes, s1.bytes, s2.bytes, s3.bytes, s4.bytes].map((u) => Buffer.from(u))).toString("utf8");
if (!allHtml.includes("FromRouteContent")) throw new Error("lost route content key: " + allHtml);
if (!allHtml.includes("FromRelativeChild")) throw new Error("lost relative child route key inside route content: " + allHtml);
if (!allHtml.includes("FromTemplateLess|9|patched|false|42")) {
  throw new Error("lost template-less key or failed boxed primitive unbox: " + allHtml);
}
// (b) Small flushing component (<4 KiB step) must stay on _enc(ctx.out) (Node slab pool),
// not eagerly allocate a dedicated >=16 KiB _bwNew buffer!
const slabSize = Buffer.from("x").buffer.byteLength;
if (s3.bytes.byteLength < 4096 && s3.bytes.buffer.byteLength !== slabSize && s3.bytes.buffer.byteLength > s3.bytes.byteLength) {
  throw new Error("small flushing step eagerly promoted to _bwNew: backing=" + s3.bytes.buffer.byteLength + " len=" + s3.bytes.byteLength);
}

// (c) >140 distinct parameterized paths continue working cleanly with bounded cache eviction,
//     share one _ROUTE_SHAPE_CACHE entry, and lazily encode templatesSuffixBytes only on renderToBytes().
import { readFileSync } from "node:fs";
const src = readFileSync(process.argv[1], "utf8") + "\nexport const __caches = () => ({ route: _ROUTE_CACHE, shape: _ROUTE_SHAPE_CACHE });\n";
const inspMod = await import("data:text/javascript;base64," + Buffer.from(src, "utf8").toString("base64"));
for (let i = 0; i < 140; i++) {
  const st = { routeContentMsg: "m" + i, templateLessMsg: "t" + i, items: [] };
  const html = inspMod.render(st, { requestPath: "/items/" + i });
  if (!html.includes("m" + i) || !html.includes("t" + i)) throw new Error("route render failed at " + i);
}
const cAfterStr = inspMod.__caches();
if (cAfterStr.route.size !== 128) throw new Error("expected _ROUTE_CACHE size 128, got " + cAfterStr.route.size);
if (cAfterStr.shape.size !== 1) throw new Error("expected 1 shared shape across 140 parameterized URLs, got " + cAfterStr.shape.size);
const onlyShape = cAfterStr.shape.values().next().value;
if (onlyShape.templatesSuffixBytes !== null) throw new Error("render() must not eagerly encode templatesSuffixBytes");
for (const entry of cAfterStr.route.values()) {
  if (entry.shared !== onlyShape) throw new Error("parameterized URL entries must share one shape object");
}
// Byte path lazily encodes templatesSuffixBytes once and matches render() byte-for-byte.
for (let i = 0; i < 5; i++) {
  const st = { routeContentMsg: "b" + i, templateLessMsg: "tb" + i, items: [{ label: "x" }] };
  const strOut = inspMod.render(st, { requestPath: "/items/" + i });
  const byteOut = Buffer.from(inspMod.renderToBytes(st, { requestPath: "/items/" + i }));
  if (!byteOut.equals(Buffer.from(strOut, "utf8"))) throw new Error("renderToBytes mismatch at /items/" + i);
}
if (onlyShape.templatesSuffixBytes === null) throw new Error("renderToBytes() should populate templatesSuffixBytes lazily");
"#;
    let out1 = Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(route_probe)
        .arg(&fx_route.js_path)
        .output()
        .expect("spawn node");
    assert!(
        out1.status.success(),
        "route/boxed/small-step probe failed: {}",
        String::from_utf8_lossy(&out1.stderr)
    );

    // 2. Non-plain object props (class instances & cross-realm objects) for hoisted
    //    1-hop, prototype-key 1-hop (`toString`), 2-hop (`item.nested.val`), and inline loop items.
    let files_obj = [
        (
            "index.html",
            r#"<!doctype html><html><head><title>ObjEdge</title></head><body><obj-view :item="{{localItem}}"></obj-view><for each="row in rows"><span>{{row.label}}|{{row.toString}}</span></for></body></html>"#,
        ),
        (
            "obj-view.html",
            r#"<div>{{item.name}}|{{item.nested.val}}|{{item.toString}}</div>"#,
        ),
    ];
    let fx_obj = CompiledFixture::build(
        &files_obj,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );
    let obj_probe = r#"
import { pathToFileURL } from "node:url";
import vm from "node:vm";
const mod = await import(pathToFileURL(process.argv[1]).href);

class ItemModel {
  constructor(name, val, ts) {
    this.name = name;
    this.nested = { val };
    this.toString = ts;
  }
}
const crossRealm = vm.runInNewContext('({ name: "XR", nested: { val: "XR2" }, toString: "XRTS" })');
const crossRow = vm.runInNewContext('({ label: "XRow", toString: "XRowTS" })');

const globalTrap = { name: "GLOBAL", nested: { val: "GLOBAL2" }, toString: "GLOBALTS" };
const htmlClass = mod.render({
  item: globalTrap,
  row: { label: "GLOBAL_ROW", toString: "GLOBAL_ROW_TS" },
  localItem: new ItemModel("Cls", "Cls2", "ClsTS"),
  rows: [Object.assign(new ItemModel("R", "R2", "RTS"), { label: "ClsRow" })],
});
if (!htmlClass.includes("<div>Cls|Cls2|ClsTS</div>") || !htmlClass.includes("<span>ClsRow|RTS</span>")) {
  throw new Error("class instance local lookup regressed: " + htmlClass);
}
const htmlXr = mod.render({
  item: globalTrap,
  row: { label: "GLOBAL_ROW", toString: "GLOBAL_ROW_TS" },
  localItem: crossRealm,
  rows: [crossRow],
});
if (!htmlXr.includes("<div>XR|XR2|XRTS</div>") || !htmlXr.includes("<span>XRow|XRowTS</span>")) {
  throw new Error("cross-realm object local lookup regressed: " + htmlXr);
}
"#;
    let out2 = Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(obj_probe)
        .arg(&fx_obj.js_path)
        .output()
        .expect("spawn node");
    assert!(
        out2.status.success(),
        "non-plain object lookup probe failed: {}",
        String::from_utf8_lossy(&out2.stderr)
    );

    // 3. Split surrogate pair across 1,024-char flush in unhydrated loop (`Plugin::None`),
    //    plus mixed-size buffer compaction & hint shrinking after a large response.
    let files_plain = [(
        "index.html",
        r#"<!doctype html><html><head><title>Surr</title></head><body><for each="chunk in chunks">{{chunk}}</for></body></html>"#,
    )];
    let fx_plain = CompiledFixture::build(
        &files_plain,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            plugin: None,
            asset_base: None,
        },
    );
    let plain_probe = r#"
import { pathToFileURL } from "node:url";
const mod = await import(pathToFileURL(process.argv[1]).href);

// Surrogate pair U+1F680 (\uD83D + \uDE80) split right across the 1,024-char loop flush!
const sState = { chunks: ["a".repeat(1030) + "\uD83D", "\uDE80tail"] };
const strHtml = mod.render(sState);
const bytesHtml = Buffer.from(mod.renderToBytes(sState));
const expectedBytes = Buffer.from(strHtml, "utf8");
if (!bytesHtml.equals(expectedBytes)) {
  throw new Error("split surrogate pair mismatch between render() and renderToBytes()");
}
if (!bytesHtml.toString("utf8").includes("\u{1F680}tail")) {
  throw new Error("expected combined rocket emoji in output");
}

// Mixed-size workload: one ~256 KiB response followed by a tiny response must NOT retain 256 KiB.
const big = mod.renderToBytes({ chunks: ["x".repeat(260000)] });
if (big.byteLength < 260000) throw new Error("expected big output");
const small = mod.renderToBytes({ chunks: ["hi"] });
if (small.buffer.byteLength > 16384 && small.byteOffset === 0) {
  throw new Error("small response retained oversized backing buffer: " + small.buffer.byteLength);
}
"#;
    let out3 = Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(plain_probe)
        .arg(&fx_plain.js_path)
        .output()
        .expect("spawn node");
    assert!(
        out3.status.success(),
        "surrogate/buffer-shrink probe failed: {}",
        String::from_utf8_lossy(&out3.stderr)
    );

    // 4. Streaming snapshot cloning: array with own `slice: null`, strict DFS
    //    getter/toJSON evaluation order, and callable values with `toJSON()`.
    let files_clone = [(
        "index.html",
        r#"<!doctype html><html><head><title>CloneEdge</title></head><body>
  <boundary name="b0"><p>{{pair.left.leaf}},{{pair.right.leaf}}|{{fnProp}}|<for each="x in arr">[{{x}}]</for></p></boundary>
  <boundary name="b1"><p>{{pair.left.leaf}},{{pair.right.leaf}}|{{fnProp}}|<for each="x in arr">[{{x}}]</for></p></boundary>
</body></html>"#,
    )];
    let fx_clone = CompiledFixture::build(
        &files_clone,
        FixtureConfig {
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            plugin: Some(Plugin::WebUI),
            asset_base: None,
        },
    );
    let clone_probe = r#"
import { pathToFileURL } from "node:url";
const mod = await import(pathToFileURL(process.argv[1]).href);

function makeOrderedPair() {
  let counter = 0;
  return {
    left: { get leaf() { return ++counter; } },
    right: { leaf: { toJSON() { return ++counter; } } },
  };
}
function makeFn(val) {
  const f = () => {};
  f.toJSON = () => val;
  return f;
}
function makeSliceNullArr(a, b) {
  const arr = [a, b];
  arr.slice = null;
  return arr;
}

const sess = mod.streamResponse();
const s0 = sess.start({
  pair: makeOrderedPair(),
  fnProp: makeFn("fn-start"),
  arr: makeSliceNullArr("a0", makeFn("fn-arr0")),
});
const s1 = sess.resumeCurrent(s0.boundary.instanceId, "final");
const s2 = sess.advance();
const s3 = sess.resume(
  s2.boundary.instanceId,
  {
    pair: makeOrderedPair(),
    fnProp: makeFn("fn-resume"),
    arr: makeSliceNullArr("b0", makeFn("fn-arr1")),
  },
  "final",
);
const s4 = sess.advance();
if (!s4.done) throw new Error("expected done");
const h1 = Buffer.from(s1.bytes).toString("utf8");
const h3 = Buffer.from(s3.bytes).toString("utf8");
if (!h1.includes("<p>1,2|fn-start|<!--wr--><!--wi-->[a0]<!--wi-->[fn-arr0]<!--/wr--></p>")) {
  throw new Error("start() snapshot order/slice/fn.toJSON mismatch: " + h1);
}
if (!h3.includes("<p>1,2|fn-resume|<!--wr--><!--wi-->[b0]<!--wi-->[fn-arr1]<!--/wr--></p>")) {
  throw new Error("resume() snapshot order/slice/fn.toJSON mismatch: " + h3);
}

// Deeply nested (5,000-level) object & cycle detection must stay O(N) without blowing up.
let deep = { leaf: "ok" };
for (let i = 0; i < 5000; i++) deep = { child: deep };
const ds = mod.streamResponse();
const ds0 = ds.start({ pair: makeOrderedPair(), fnProp: "d", arr: [], deep });
ds.resumeCurrent(ds0.boundary.instanceId, "final");
const ds2 = ds.advance();
ds.resumeCurrent(ds2.boundary.instanceId, "final");
if (!ds.advance().done) throw new Error("expected deep stream done");
let deepCyc = { leaf: 1 };
let tail = deepCyc;
for (let i = 0; i < 500; i++) { tail.next = {}; tail = tail.next; }
tail.next = deepCyc;
let deepCycErr = null;
try { mod.streamResponse().start({ deepCyc }); } catch (e) { deepCycErr = e; }
if (!(deepCycErr instanceof TypeError)) throw new Error("expected TypeError on deep cycle");
"#;
    let out4 = Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(clone_probe)
        .arg(&fx_clone.js_path)
        .output()
        .expect("spawn node");
    assert!(
        out4.status.success(),
        "streaming snapshot clone edge-case probe failed: {}",
        String::from_utf8_lossy(&out4.stderr)
    );
}
