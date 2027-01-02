// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Property-based cross-engine differential & soundness oracles:
//! 1. Rust `webui-handler` (Value & JsonTape) vs. `webui-codegen-js` AOT ESM
//!    strict byte-for-byte parity across randomized states, escaping, loops,
//!    conditions, CSS strategies, and DOM modes.
//! 2. Compile-time Light-DOM leaf inlining soundness: inlined vs. non-inlined
//!    renders preserve identical visible markup & CSS closures across states.
//! 3. Rust↔TS condition-plan parity: verifies Rust SSR `<if>` evaluation and
//!    `@microsoft/webui-framework`'s compiled condition plans agree 100% across
//!    UTF-8 `.length`, numeric strings, booleans, empty collections, and missing paths.

#![allow(clippy::disallowed_methods)]

use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::BuildHasher;
use std::path::PathBuf;
use std::process::Command;

fn test_nonce() -> String {
    format!("{:016x}", RandomState::new().hash_one(std::process::id()))
}

use proptest::prelude::*;
use proptest::strategy::ValueTree;
use serde_json::{json, Map, Value};
use tempfile::TempDir;
use webui::{
    build, emit_js_ssr_from_bytes, BuildOptions, CssStrategy, DomStrategy, JsSsrOptions,
    JsSsrPlugin, Plugin,
};
use webui_handler::plugin::webui::WebUIHydrationPlugin;
use webui_handler::{Protocol, RenderOptions, ResponseWriter, WebUIHandler};
use webui_state::JsonTapeBuf;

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

fn arb_tricky_text() -> impl Strategy<Value = String> {
    prop_oneof![
        Just(String::new()),
        Just("hello".to_string()),
        Just("<script>alert(\"x&y\")</script>".to_string()),
        Just("A\u{1F642}\u{00E9}\u{20AC}".to_string()),
        Just("a/b'c\"d<e>f&g".to_string()),
        Just("line1\r\nline2".to_string()),
        "[a-zA-Z0-9 _&<>\"'/]{0,24}",
    ]
}

fn arb_item() -> impl Strategy<Value = Value> {
    (
        "[a-z0-9]{1,6}",
        arb_tricky_text(),
        any::<bool>(),
        -10i64..=25i64,
    )
        .prop_map(|(id, label, active, score)| {
            json!({
                "id": id,
                "label": label,
                "active": active,
                "score": score,
            })
        })
}

fn arb_app_state() -> impl Strategy<Value = Value> {
    (
        arb_tricky_text(),
        any::<bool>(),
        -5i64..=15i64,
        prop_oneof![Just("42"), Just("-3.5"), Just("0"), Just("0.5")],
        prop::collection::vec(arb_item(), 0..5),
        any::<bool>(),
    )
        .prop_map(|(title, show, count, str_num, items, include_proto)| {
            let mut map = Map::new();
            map.insert("title".to_string(), json!(title));
            map.insert("show".to_string(), json!(show));
            map.insert("count".to_string(), json!(count));
            map.insert("strNum".to_string(), json!(str_num));
            map.insert("items".to_string(), Value::Array(items));
            map.insert("emptyArr".to_string(), json!([]));
            map.insert("emptyObj".to_string(), json!({}));
            map.insert("0".to_string(), json!("zero-key"));
            map.insert("10".to_string(), json!("ten-key"));
            if include_proto {
                map.insert("__proto__".to_string(), json!({ "tag": "own-proto" }));
            }
            Value::Object(map)
        })
}

fn run_node_batch(
    js_module_path: &std::path::Path,
    states_json: &[String],
    nonce: &str,
    server_packs: Option<&[String]>,
) -> Vec<String> {
    let dir = js_module_path.parent().expect("module parent");
    let states_file = dir.join("states.json");
    let runner_file = dir.join("runner.mjs");
    fs::write(
        &states_file,
        serde_json::to_vec(&(states_json, server_packs)).expect("serialize states and packs"),
    )
    .expect("write states");

    let mod_url = format!(
        "file:///{}",
        js_module_path.to_string_lossy().replace('\\', "/")
    );
    let states_path_json = serde_json::to_string(&states_file.to_string_lossy().to_string())
        .expect("serialize states path");
    let nonce_json = serde_json::to_string(nonce).expect("serialize nonce");
    let runner_src = format!(
        r#"import {{ readFileSync }} from 'node:fs';
import * as renderer from {mod_url:?};
const [states, packs] = JSON.parse(readFileSync({states_path_json}, 'utf8'));
const results = states.map((raw, i) => {{
  const options = {{ entry: 'index.html', requestPath: '/', nonce: {nonce_json} }};
  if (packs) options.localePack = renderer.prepareLocalePack(packs[i]);
  return renderer.render(raw, options);
}});
process.stdout.write(JSON.stringify(results));
"#
    );
    fs::write(&runner_file, runner_src).expect("write runner");

    let out = Command::new("node")
        .arg(&runner_file)
        .output()
        .expect("node must be available to run AOT JS parity oracle");
    assert!(
        out.status.success(),
        "node runner failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    serde_json::from_slice(&out.stdout).expect("parse node batch results")
}

#[test]
fn localized_value_tape_and_js_agree_on_plural_branch_order_and_escaping() {
    let dir = TempDir::new().expect("tempdir");
    fs::write(
        dir.path().join("index.html"),
        r#"<!doctype html><html><head><title>{{@label}}</title></head><body>
<for each="row in rows"><p title="{{@format user=row.name tag='a }} b'}}">{{@counts query=row.name count=row.n}}</p></for>
<span>{{@counts count=21 query="literal"}}</span></body></html>"#,
    )
    .expect("entry");
    let built = build(BuildOptions {
        app_dir: dir.path().to_owned(),
        entry: "index.html".to_owned(),
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("localized build");
    let contract = built.i18n_manifest.as_ref().expect("manifest");
    assert!(contract.client.is_empty());
    let protocol = Protocol::from_bytes(&built.protocol_bytes).expect("decode");
    let js = emit_js_ssr_from_bytes(&built.protocol_bytes, &JsSsrOptions::default()).expect("JS");
    let js_path = dir.path().join("localized.ssr.mjs");
    fs::write(&js_path, js).expect("write renderer");
    let counts = [
        0_u64,
        1,
        2,
        3,
        4,
        5,
        6,
        10,
        11,
        12,
        14,
        19,
        20,
        21,
        22,
        23,
        71,
        91,
        101,
        102,
        103,
        111,
        1000,
        1_000_000,
        9_007_199_254_740_991,
    ];
    let mut rows: Vec<_> = counts
        .iter()
        .map(|n| json!({"n":n, "name":"ת & <$1>{count}\"'😀"}))
        .collect();
    for value in [1e-7, -1.23e-6, 1e-6, 1e16, -1.23456789e20, 1e21] {
        rows.push(json!({"n": 3, "name": value}));
    }
    let mut catalog = json!({
        "label": "A & B",
        "format": "{user} {tag} {user}",
        "counts": { "=0": "None", "=11": "exact <11>" },
    });
    for category in ["zero", "one", "two", "few", "many", "other"] {
        catalog["counts"][category] = json!(format!("{{query}}: {category} {{count}}"));
    }
    let languages = [
        "en", "fr-CA", "ar", "ja", "zh-Hant", "pt-BR", "pt-PT", "es", "ca", "ru", "uk", "sr-Latn",
        "cs", "sk", "pl", "sl", "dsb", "is", "mk", "ro", "lt", "lv", "he", "cy", "mt", "br", "fil",
        "ga", "gd", "gv", "hi", "ksh", "shi", "tzm",
    ];
    let packs: Vec<String> = languages
        .iter()
        .map(|locale| {
            let packs =
                webui::compile_locale(contract, locale, &catalog).expect("compile translation");
            packs["server"].to_string()
        })
        .collect();
    let nonce = test_nonce();
    let value = json!({"rows":rows});
    let states = vec![value.to_string(); languages.len()];
    let outputs = run_node_batch(&js_path, &states, &nonce, Some(&packs));
    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
    let mut tape = JsonTapeBuf::new();
    for (i, raw) in states.iter().enumerate() {
        let pack = protocol
            .prepare_locale_pack(&packs[i])
            .expect("prepare compiled locale");
        let opts = RenderOptions::new("index.html", "/")
            .with_nonce(&nonce)
            .with_locale_pack(&pack);
        let mut expected = StringWriter::default();
        handler
            .render(&protocol, &value, &opts, &mut expected)
            .expect("value");
        let mut actual = StringWriter::default();
        handler
            .render(
                &protocol,
                &tape.parse(raw).expect("parse tape"),
                &opts,
                &mut actual,
            )
            .expect("tape");
        assert_eq!(actual.0, expected.0, "tape vs value: {}", languages[i]);
        assert_eq!(outputs[i], expected.0, "JS vs native: {}", languages[i]);
        assert!(actual.0.contains("exact &lt;11&gt;"));
        assert!(!actual.0.contains("$webui"));
    }
}

#[test]
fn differential_oracle_rust_value_tape_and_aot_js_byte_parity() {
    let dir = TempDir::new().expect("tempdir");
    let app_dir = dir.path().join("app");
    fs::create_dir_all(app_dir.join("item-card")).expect("mkdir");
    fs::write(
        app_dir.join("index.html"),
        r#"<!doctype html><html><head><title>{{title}}</title></head><body>
<main data-title="{{title}}">
  <if condition="show && count >= 0">
    <p class="banner">{{title}} ({{title.length}})</p>
  </if>
  <if condition="!emptyArr && !emptyObj">
    <span class="empty-check">collections-falsy</span>
  </if>
  <if condition="strNum > 0">
    <span class="num-check">positive-str</span>
  </if>
  <for each="item in items" key="{{item.id}}">
    <item-card label="{{item.label}}" active="{{item.active}}" score="{{item.score}}"></item-card>
  </for>
</main>
</body></html>"#,
    )
    .expect("write index");
    fs::write(
        app_dir.join("item-card/item-card.html"),
        r#"<article data-score="{{score}}"><template id="row-tpl" data-label="{{label}}"><span>static</span><textarea><!--keep--></textarea></template><svg><template><rect data-r="{{score}}" /></template></svg><if condition="active"><strong>{{label}}</strong></if><if condition="!active"><em>{{label}}</em></if></article>"#,
    )
    .expect("write component");
    fs::write(
        app_dir.join("item-card/item-card.css"),
        r#"article { color: var(--brand, #123456); padding: 4px 4px; }"#,
    )
    .expect("write css");

    // Honor PROPTEST_CASES (default 32 fast; 10,000 in nightly deep runs).
    let case_count: usize = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(32);
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let strategy = arb_app_state();
    let mut states = Vec::with_capacity(case_count);
    let mut raw_states = Vec::with_capacity(case_count);
    for _ in 0..case_count {
        let tree = strategy
            .new_tree(&mut runner)
            .expect("generate proptest state");
        let val = tree.current();
        let raw = serde_json::to_string(&val).expect("serialize state");
        states.push(val);
        raw_states.push(raw);
    }

    for (css, dom) in [
        (CssStrategy::Style, DomStrategy::Shadow),
        (CssStrategy::Link, DomStrategy::Light),
        (CssStrategy::Module, DomStrategy::Shadow),
    ] {
        let built = build(BuildOptions {
            app_dir: app_dir.clone(),
            entry: "index.html".to_owned(),
            plugin: Some(Plugin::WebUI),
            css,
            dom,
            ..BuildOptions::default()
        })
        .expect("build protocol");

        let proto_bytes = built.protocol.to_bytes().expect("to_bytes");
        let protocol = Protocol::from_bytes(&proto_bytes).expect("load protocol");
        let js_src = emit_js_ssr_from_bytes(
            &proto_bytes,
            &JsSsrOptions {
                plugin: JsSsrPlugin::WebUI,
                ..JsSsrOptions::default()
            },
        )
        .expect("emit js ssr");
        let js_dir = dir.path().join(format!("js_{css:?}_{dom:?}"));
        fs::create_dir_all(&js_dir).expect("mkdir js_dir");
        let js_path = js_dir.join("app.ssr.mjs");
        fs::write(&js_path, &js_src).expect("write js module");

        let nonce = test_nonce();
        let node_outputs = run_node_batch(&js_path, &raw_states, &nonce, None);
        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
        let mut tape_buf = JsonTapeBuf::new();

        for (idx, (state_val, raw_state)) in states.iter().zip(raw_states.iter()).enumerate() {
            let opts = RenderOptions::new("index.html", "/").with_nonce(&nonce);

            let mut val_writer = StringWriter::default();
            handler
                .render(&protocol, state_val, &opts, &mut val_writer)
                .expect("render from Value");

            let tape = tape_buf.parse(raw_state).expect("parse JsonTape");
            let mut tape_writer = StringWriter::default();
            handler
                .render(&protocol, &tape, &opts, &mut tape_writer)
                .expect("render from JsonTape");

            assert_eq!(
                val_writer.0, tape_writer.0,
                "Value vs JsonTape SSR mismatch at case {idx} ({css:?}/{dom:?})\nstate={raw_state}"
            );
            assert_eq!(
                val_writer.0, node_outputs[idx],
                "Rust handler vs AOT JS SSR mismatch at case {idx} ({css:?}/{dom:?})\nstate={raw_state}"
            );
        }
    }
}

#[test]
fn inline_light_dom_soundness_matches_non_inlined_visible_output() {
    let dir = TempDir::new().expect("tempdir");
    let app_dir = dir.path().join("app");
    fs::create_dir_all(app_dir.join("outer-panel")).expect("mkdir outer");
    fs::create_dir_all(app_dir.join("leaf-badge")).expect("mkdir leaf");

    fs::write(
        app_dir.join("index.html"),
        r#"<!doctype html><html><head></head><body><outer-panel></outer-panel></body></html>"#,
    )
    .expect("write index");
    fs::write(
        app_dir.join("outer-panel/outer-panel.html"),
        r#"<section><h1>{{title}}</h1><for each="item in items"><leaf-badge label="{{item.label}}" active="{{item.active}}"></leaf-badge></for></section>"#,
    )
    .expect("write outer");
    fs::write(
        app_dir.join("outer-panel/outer-panel.ts"),
        r#"export class OuterPanel { static define() {} }"#,
    )
    .expect("write outer ts");
    fs::write(
        app_dir.join("leaf-badge/leaf-badge.html"),
        r#"<span class="badge"><if condition="active">[ON] {{label}}</if><if condition="!active">[OFF] {{label}}</if></span>"#,
    )
    .expect("write leaf");
    fs::write(
        app_dir.join("leaf-badge/leaf-badge.css"),
        r#".badge { font-weight: 700; }"#,
    )
    .expect("write leaf css");

    let inlined = build(BuildOptions {
        app_dir: app_dir.clone(),
        entry: "index.html".to_owned(),
        plugin: Some(Plugin::WebUI),
        css: CssStrategy::Style,
        dom: DomStrategy::Light,
        keep_client_templates: false,
        ..BuildOptions::default()
    })
    .expect("build inlined");

    let non_inlined = build(BuildOptions {
        app_dir,
        entry: "index.html".to_owned(),
        plugin: Some(Plugin::WebUI),
        css: CssStrategy::Style,
        dom: DomStrategy::Light,
        keep_client_templates: true,
        ..BuildOptions::default()
    })
    .expect("build non-inlined");

    let proto_in = Protocol::new(inlined.protocol);
    let proto_no = Protocol::new(non_inlined.protocol);
    let handler = WebUIHandler::new();

    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let strategy = arb_app_state();
    for idx in 0..24 {
        let state = strategy.new_tree(&mut runner).expect("gen state").current();
        let opts = RenderOptions::new("index.html", "/");
        let mut w_in = StringWriter::default();
        let mut w_no = StringWriter::default();
        handler
            .render(&proto_in, &state, &opts, &mut w_in)
            .expect("render inlined");
        handler
            .render(&proto_no, &state, &opts, &mut w_no)
            .expect("render non-inlined");

        assert_eq!(
            w_in.0, w_no.0,
            "Light-DOM leaf inlining changed plain SSR HTML at case {idx}\nstate={state}"
        );
    }
}

#[test]
fn rust_ssr_and_ts_framework_condition_plans_agree_across_edge_cases() {
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf();
    let fw_aot_runtime = workspace_root.join("packages/webui-framework/dist/aot-runtime.js");
    assert!(
        fw_aot_runtime.exists(),
        "missing built framework artifact {}; run `pnpm --filter @microsoft/webui-framework build` first",
        fw_aot_runtime.display()
    );

    let conditions: &[(&str, &str)] = &[
        ("c0", "show"),
        ("c1", "!show"),
        ("c2", "emptyArr"),
        ("c3", "emptyObj"),
        ("c4", "missingKey"),
        ("c5", "!missingKey"),
        ("c6", "title.length == 5"),
        ("c7", "title.length > 3"),
        ("c8", "items.length >= 2"),
        ("c9", "count == 0"),
        ("c10", "count != 0"),
        ("c11", "strNum > 0"),
        ("c12", "strNum == '42'"),
        ("c13", "show && count > 0"),
        ("c14", "show || items.length > 0"),
        ("c15", "true"),
        ("c16", "false"),
    ];

    let mut comp_body = String::from("<div>");
    for (id, cond) in conditions {
        comp_body.push_str(&format!(
            "<if condition=\"{cond}\"><span data-c=\"{id}\">1</span></if>"
        ));
    }
    comp_body.push_str("</div>");

    let dir = TempDir::new().expect("tempdir");
    let app_dir = dir.path().join("app");
    fs::create_dir_all(app_dir.join("expr-probe")).expect("mkdir");
    fs::write(
        app_dir.join("index.html"),
        r#"<!doctype html><html><head></head><body><expr-probe></expr-probe></body></html>"#,
    )
    .expect("write index");
    fs::write(app_dir.join("expr-probe/expr-probe.html"), &comp_body).expect("write probe");

    let built = build(BuildOptions {
        app_dir,
        entry: "index.html".to_owned(),
        plugin: Some(Plugin::WebUI),
        css: CssStrategy::Style,
        dom: DomStrategy::Light,
        keep_client_templates: true,
        ..BuildOptions::default()
    })
    .expect("build expr-probe");

    let js_client = built
        .js_client_output
        .as_ref()
        .expect("default AOT js_client_output");
    let shared_src = js_client
        .file("aot/_shared.client.mjs")
        .expect("aot/_shared.client.mjs");
    let probe_src = js_client
        .file("aot/components/expr-probe.client.mjs")
        .expect("aot/components/expr-probe.client.mjs");
    let protocol = Protocol::new(built.protocol);
    let handler = WebUIHandler::new();

    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let strategy = arb_app_state();
    let mut states = vec![
        json!({
            "title": "A\u{1F642}",
            "show": true,
            "count": 0,
            "strNum": "42",
            "items": [{ "id": "1", "label": "x", "active": true, "score": 1 }, { "id": "2", "label": "y", "active": false, "score": 2 }],
            "emptyArr": [],
            "emptyObj": {},
        }),
        json!({
            "title": "\u{00E9}\u{20AC}",
            "show": false,
            "count": -1,
            "strNum": "-3.5",
            "items": [],
            "emptyArr": [],
            "emptyObj": {},
        }),
    ];
    for _ in 0..48 {
        states.push(strategy.new_tree(&mut runner).expect("gen state").current());
    }

    let mut rust_results: Vec<Vec<bool>> = Vec::with_capacity(states.len());
    for state in &states {
        let mut w = StringWriter::default();
        handler
            .render(
                &protocol,
                state,
                &RenderOptions::new("index.html", "/"),
                &mut w,
            )
            .expect("render rust");
        let row = conditions
            .iter()
            .map(|(id, _)| w.0.contains(&format!("data-c=\"{id}\"")))
            .collect();
        rust_results.push(row);
    }

    // Evaluate the exact AOT-compiled condition functions emitted by webui-codegen-js
    // through @microsoft/webui-framework's built `aot-runtime.js` (`_t`, `_ul`, `_r`)
    // in Node.js and assert 100% agreement with Rust SSR across all proptest states.
    let aot_runtime_url = format!(
        "file:///{}",
        fw_aot_runtime.to_string_lossy().replace('\\', "/")
    );
    let aot_dir = dir.path().join("aot");
    fs::create_dir_all(aot_dir.join("components")).expect("mkdir aot");
    fs::write(aot_dir.join("_shared.client.mjs"), shared_src).expect("write _shared");
    // Redirect `@microsoft/webui-framework/aot-runtime.js` to a tiny shim that re-exports
    // the real built `aot-runtime.js` while recording both single and paired conditions.
    let shim_file = aot_dir.join("_oracle_runtime.mjs");
    fs::write(
        &shim_file,
        format!(
            "export * from {aot_runtime_url:?};\n\
             export function _cond(_h, v, i, val) {{ v.out[i] = Boolean(val); }}\n\
             export function _ce(h, v, i, val) {{ _cond(h, v, i, val); _cond(h, v, i + 1, !val); }}\n"
        ),
    )
    .expect("write _oracle_runtime.mjs");
    let shim_url = format!("file:///{}", shim_file.to_string_lossy().replace('\\', "/"));
    let rewritten_probe = probe_src.replace(
        "\"@microsoft/webui-framework/aot-runtime.js\"",
        &serde_json::to_string(&shim_url).expect("shim url json"),
    );
    let probe_file = aot_dir.join("components/expr-probe.client.mjs");
    fs::write(&probe_file, rewritten_probe).expect("write probe module");
    let probe_url = format!(
        "file:///{}",
        probe_file.to_string_lossy().replace('\\', "/")
    );

    let payload_file = dir.path().join("expr_payload.json");
    fs::write(
        &payload_file,
        serde_json::to_string(&json!({ "states": states, "count": conditions.len() }))
            .expect("serialize payload"),
    )
    .expect("write payload");
    let payload_path_json =
        serde_json::to_string(&payload_file.to_string_lossy().to_string()).expect("path json");

    let runner_file = dir.path().join("expr_parity.mjs");
    let runner_src = format!(
        r#"if (typeof globalThis.HTMLElement === 'undefined') {{ globalThis.HTMLElement = class {{}}; }}
import {{ readFileSync }} from 'node:fs';
const {{ template }} = await import({probe_url:?});
const {{ states, count }} = JSON.parse(readFileSync({payload_path_json}, 'utf8'));
const out = states.map(state => {{
  const host = {{ $ts: state, $a: () => false, $k: () => true }};
  const view = {{ out: new Array(count).fill(false) }};
  template.r.p(host, view, undefined, undefined, false, true);
  return view.out;
}});
process.stdout.write(JSON.stringify(out));
"#
    );
    fs::write(&runner_file, runner_src).expect("write expr_parity.mjs");

    let out = Command::new("node")
        .arg(&runner_file)
        .output()
        .expect("node must run TS evalCondition parity");
    assert!(
        out.status.success(),
        "TS evalCondition runner failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    let ts_results: Vec<Vec<bool>> =
        serde_json::from_slice(&out.stdout).expect("parse TS parity output");

    assert_eq!(rust_results.len(), ts_results.len());
    for (i, (r_row, t_row)) in rust_results.iter().zip(ts_results.iter()).enumerate() {
        assert_eq!(
            r_row.len(),
            conditions.len(),
            "Rust row[{i}] condition count mismatch"
        );
        assert_eq!(
            t_row.len(),
            conditions.len(),
            "TS row[{i}] condition count mismatch (missing compiled meta.c plans)"
        );
        for (j, (&r_val, &t_val)) in r_row.iter().zip(t_row.iter()).enumerate() {
            assert_eq!(
                r_val, t_val,
                "Rust SSR vs TS evalCondition mismatch at state[{i}] cond {:?} ({:?})\nstate={}",
                conditions[j].0, conditions[j].1, states[i]
            );
        }
    }
}

#[test]
fn differential_oracle_whitespace_preserving_elements_and_shared_named_repeats() {
    let dir = TempDir::new().expect("tempdir");
    let app_dir = dir.path().join("app");
    fs::create_dir_all(&app_dir).expect("mkdir");
    fs::write(
        app_dir.join("index.html"),
        concat!(
            "<!doctype html><html><body>",
            "<div id=\"ord\">\n  <for id=\"shared\" each=\"item in items\">\n    <span>{{item.label}}</span>\n    <i>!</i>\n  </for>\n</div>",
            "<pre id=\"pre\">\n<if condition=\"show\">\n  <span>{{title}}</span>\n</if><b>tail</b><for id=\"shared\" each=\"item in items\" /></pre>",
            "<listing id=\"lst\">\n  <code>\n    <span>{{title}}</span>\n  </code>\n</listing>",
            "</body></html>",
        ),
    )
    .expect("write index");

    let built = build(BuildOptions {
        app_dir,
        entry: "index.html".to_owned(),
        plugin: Some(Plugin::WebUI),
        css: CssStrategy::Style,
        dom: DomStrategy::Light,
        ..BuildOptions::default()
    })
    .expect("build whitespace protocol");

    let proto_bytes = built.protocol.to_bytes().expect("to_bytes");
    let protocol = Protocol::from_bytes(&proto_bytes).expect("load protocol");
    let js_src = emit_js_ssr_from_bytes(
        &proto_bytes,
        &JsSsrOptions {
            plugin: JsSsrPlugin::WebUI,
            ..JsSsrOptions::default()
        },
    )
    .expect("emit js ssr");
    let js_path = dir.path().join("ws.ssr.mjs");
    fs::write(&js_path, &js_src).expect("write js");

    let states = vec![
        json!({ "title": "hi", "show": true, "items": [{ "label": "A" }, { "label": "B" }] }),
        json!({ "title": "x\ny", "show": false, "items": [] }),
    ];
    let raw_states: Vec<String> = states
        .iter()
        .map(|v| serde_json::to_string(v).expect("json"))
        .collect();
    let nonce = test_nonce();
    let js_outputs = run_node_batch(&js_path, &raw_states, &nonce, None);
    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
    let mut tape_buf = JsonTapeBuf::new();

    for (idx, (state, raw)) in states.iter().zip(raw_states.iter()).enumerate() {
        let opts = RenderOptions::new("index.html", "/").with_nonce(&nonce);

        let mut val_w = StringWriter::default();
        handler
            .render(&protocol, state, &opts, &mut val_w)
            .expect("rust value render");

        let tape = tape_buf.parse(raw).expect("parse tape");
        let mut tape_w = StringWriter::default();
        handler
            .render(&protocol, &tape, &opts, &mut tape_w)
            .expect("rust tape render");

        assert_eq!(
            val_w.0, tape_w.0,
            "Value vs JsonTape mismatch at state {idx}"
        );
        assert_eq!(
            val_w.0, js_outputs[idx],
            "Rust vs AOT-JS mismatch at state {idx}"
        );
        // Ordinary `<div>` strips formatting newlines; `<pre>` preserves them!
        if idx == 0 {
            assert!(
                val_w.0.contains("<span>A</span><i>!</i>"),
                "ordinary div strips newlines"
            );
            assert!(
                val_w.0.contains("\n    <span>A</span>\n    <i>!</i>\n  "),
                "<pre> shared named repeat preserves newlines"
            );
            assert!(
                val_w.0.contains(
                    "<listing id=\"lst\">\n  <code>\n    <span>hi</span>\n  </code>\n</listing>"
                ),
                "<listing> preserves nested formatting newlines"
            );
        }
    }
}

#[test]
fn differential_oracle_global_event_conditionals_and_empty_ssr_ranges() {
    let dir = TempDir::new().expect("tempdir");
    let app_dir = dir.path().join("app");
    fs::create_dir_all(app_dir.join("ge-box")).expect("mkdir");
    fs::write(
        app_dir.join("index.html"),
        "<!doctype html><html><body><ge-box></ge-box></body></html>",
    )
    .expect("write index");
    fs::write(
        app_dir.join("ge-box/ge-box.html"),
        concat!(
            "<template @window:resize.passive=\"{onResize(e)}\" @document:visibilitychange=\"{onVis()}\">",
            "<button @cart:updated=\"{onCart(e)}\">Cart</button>",
            "<if condition=\"open\" @document:keydown.capture=\"{onKey(e)}\">{{status}}</if>",
            "<if condition=\"!missing\" @window:blur=\"{onBlur()}\"></if>",
            "<if condition=\"present || missing\" @window:focus=\"{onFocus()}\">{{hint}}</if>",
            "</template>",
        ),
    )
    .expect("write ge-box.html");
    fs::write(
        app_dir.join("ge-box/ge-box.ts"),
        concat!(
            "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
            "export class GeBox extends WebUIElement {\n",
            "  @observable open = false;\n",
            "  @observable status = '';\n",
            "  @observable present = false;\n",
            "  @observable hint = '';\n",
            "  onResize(_e: Event) {}\n",
            "  onVis() {}\n",
            "  onCart(_e: Event) {}\n",
            "  onKey(_e: Event) {}\n",
            "  onBlur() {}\n",
            "  onFocus() {}\n",
            "}\n",
            "GeBox.define('ge-box');\n",
        ),
    )
    .expect("write ge-box.ts");

    let built = build(BuildOptions {
        app_dir,
        entry: "index.html".to_owned(),
        plugin: Some(Plugin::WebUI),
        css: CssStrategy::Style,
        dom: DomStrategy::Light,
        ..BuildOptions::default()
    })
    .expect("build global event differential app");

    // Verify compiled client JS emits -3/-2 targets and primes empty/text-only/negated/|| branches.
    let client_js: String = built
        .js_client_output
        .as_ref()
        .expect("AOT JS output")
        .files
        .iter()
        .map(|f| f.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        client_js.contains("-3,\"resize\",\"onResize\""),
        "{client_js}"
    );
    assert!(
        client_js.contains("-2,\"keydown\",\"onKey\""),
        "{client_js}"
    );
    assert!(client_js.contains("_ah(()=>{"), "{client_js}");
    assert!(
        client_js.contains("!_t(_r(h,\"missing\"))"),
        "expected unguarded negated missing prime: {client_js}"
    );
    assert!(
        client_js.contains("_t(_r(h,\"present\"))||_t(_r(h,\"missing\"))"),
        "expected unguarded || prime: {client_js}"
    );

    let proto_bytes = built.protocol.to_bytes().expect("to_bytes");
    let protocol = Protocol::from_bytes(&proto_bytes).expect("load protocol");
    let js_src = emit_js_ssr_from_bytes(
        &proto_bytes,
        &JsSsrOptions {
            plugin: JsSsrPlugin::WebUI,
            ..JsSsrOptions::default()
        },
    )
    .expect("emit js ssr");
    let js_path = dir.path().join("ge.ssr.mjs");
    fs::write(&js_path, &js_src).expect("write js");

    let states = vec![
        json!({ "open": true, "status": "", "present": true, "hint": "" }),
        json!({ "open": true, "status": "Ready", "present": false, "hint": "Tip" }),
        json!({ "open": false, "status": "", "missing": true, "present": false, "hint": "" }),
        json!({}),
    ];
    let raw_states: Vec<String> = states
        .iter()
        .map(|v| serde_json::to_string(v).expect("json"))
        .collect();
    let nonce = test_nonce();
    let js_outputs = run_node_batch(&js_path, &raw_states, &nonce, None);
    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
    let mut tape_buf = JsonTapeBuf::new();

    for (idx, (state, raw)) in states.iter().zip(raw_states.iter()).enumerate() {
        let opts = RenderOptions::new("index.html", "/").with_nonce(&nonce);
        let mut val_w = StringWriter::default();
        handler
            .render(&protocol, state, &opts, &mut val_w)
            .expect("rust value render");
        let tape = tape_buf.parse(raw).expect("parse tape");
        let mut tape_w = StringWriter::default();
        handler
            .render(&protocol, &tape, &opts, &mut tape_w)
            .expect("rust tape render");

        assert_eq!(
            val_w.0, tape_w.0,
            "Value vs JsonTape mismatch at state {idx}"
        );
        assert_eq!(
            val_w.0, js_outputs[idx],
            "Rust vs AOT-JS mismatch at state {idx}"
        );
        assert!(!val_w.0.contains("@window:") && !val_w.0.contains("@document:"));
    }
}
