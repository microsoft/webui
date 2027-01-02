// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![allow(clippy::disallowed_methods)]

use std::collections::HashMap;
use std::fs;
use tempfile::TempDir;
use webui::{
    build, emit_js_client, BuildOptions, BuildResult, CssStrategy, DomStrategy, JsClientOptions,
    Plugin, AOT_ENTRY_MODULE_PATH, AOT_ROUTES_MODULE_PATH,
};
use webui_protocol::web_ui_fragment::Fragment;

/// Verify `built.protocol` emits zero dead `Fragment::Plugin` (`WebUIElementData`)
/// ops and collect the build-time `template_jsons` map from `BuildResult`.
fn build_template_jsons(built: &BuildResult) -> HashMap<String, String> {
    for (fid, list) in &built.protocol.fragments {
        assert!(
            !list
                .fragments
                .iter()
                .any(|f| matches!(f.fragment.as_ref(), Some(Fragment::Plugin(_)))),
            "dead Fragment::Plugin op must not be emitted for WebUI plugin fragment <{fid}>"
        );
    }
    let mut jsons = HashMap::new();
    for tag in built.protocol.components.keys() {
        if let Some(json) = built.component_template_json(tag) {
            jsons.insert(tag.clone(), json.to_owned());
        }
    }
    for id in built.protocol.client_fragments.keys() {
        if let Some(json) = built.component_template_json(id) {
            jsons.insert(id.clone(), json.to_owned());
        }
    }
    jsons
}

fn write_files(files: &[(&str, &str)]) -> TempDir {
    let dir = TempDir::new().unwrap();
    for (name, content) in files {
        let path = dir.path().join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }
    dir
}

#[test]
fn emits_monomorphic_zero_eval_client_module_for_keyed_and_recursive_templates() {
    let app = write_files(&[
        ("index.html", "<bench-app></bench-app>"),
        (
            "bench-app.html",
            r#"<div class="surface">
  <h1>{{headerText}}</h1>
  <table>
    <tbody>
      <for each="row in rows" key="{{row.id}}">
        <tr data-row-id="{{row.id}}" ?data-selected="{{row.selected}}">
          <td>{{row.id}}</td>
          <td><a>{{row.label}}</a></td>
          <td><button data-remove-id="{{row.id}}">x</button></td>
        </tr>
      </for>
    </tbody>
  </table>
  <section>
    <for id="deep-chain" each="node in deepNodes">
      <div class="deep-node">
        <if condition="node.isLeaf">
          <deep-leaf></deep-leaf>
        </if>
        <for id="deep-chain" each="node in node.children" />
      </div>
    </for>
  </section>
  <section>
    <if condition="richOpen">
      <for each="item in richItems" key="{{item.id}}">
        <article data-rich-id="{{item.id}}"><h3>{{item.title}}</h3></article>
      </for>
    </if>
  </section>
</div>"#,
        ),
        ("bench-app.ts", "export class BenchApp {}"),
        (
            "deep-leaf.html",
            "<template><span>{{value}}</span></template>",
        ),
        ("deep-leaf.ts", "export class DeepLeaf {}"),
    ]);

    let result = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        css: CssStrategy::Style,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        minify: true,
        ..BuildOptions::default()
    })
    .unwrap();

    let templates = build_template_jsons(&result);
    let out = emit_js_client(
        &result.protocol,
        &templates,
        &JsClientOptions {
            minify: true,
            ..JsClientOptions::default()
        },
    )
    .unwrap();
    assert_eq!(
        result
            .js_client_output
            .as_ref()
            .expect("default AOT client"),
        &out,
        "build() js_client_output must match standalone emit_js_client"
    );
    assert_eq!(out.entry, AOT_ENTRY_MODULE_PATH);
    assert_eq!(out.routes_entry, None);

    // Zero eval / new Function across every emitted split file
    for file in &out.files {
        assert!(
            !file.content.contains("eval("),
            "generated client file {} must not use eval",
            file.path
        );
        assert!(
            !file.content.contains("new Function"),
            "generated client file {} must not use new Function",
            file.path
        );
    }

    let bench_code = out
        .file("aot/components/bench-app.client.mjs")
        .expect("bench-app component module");
    let leaf_code = out
        .file("aot/components/deep-leaf.client.mjs")
        .expect("deep-leaf component module");
    let entry_code = out.file("aot/entry.client.mjs").expect("entry module");
    let entry_decl = out
        .file("aot/entry.client.d.mts")
        .expect("entry declaration");
    let shared_code = out
        .file("aot/_shared.client.mjs")
        .expect("shared metadata module");

    // Monomorphic item.prop and host.prop access in each component's own split module
    assert!(
        bench_code.contains("_o?.id"),
        "expected monomorphic _o?.id access:\n{bench_code}"
    );
    assert!(bench_code.contains("_o?.label"));
    assert!(bench_code.contains("_o?.selected"));
    assert!(bench_code.contains("_r(h,\"headerText\")"));
    assert!(leaf_code.contains("_r(h,\"value\")"));
    assert!(
        !leaf_code.contains("\"headerText\""),
        "deep-leaf module must not contain bench-app code"
    );

    // Unrolled DOM slot walks (direct firstChild/nextSibling for whitespace-free leaf rows)
    assert!(
        bench_code.contains(".firstChild") && bench_code.contains(".nextSibling"),
        "expected unrolled firstChild/nextSibling walks:\n{bench_code}"
    );

    // Compiled reactive root-key bitmask dispatch (no recursive self-calls)
    assert!(bench_code.contains(",bm:1,") && bench_code.contains("if(_m&"));
    assert!(bench_code.contains("_forF("));
    assert!(bench_code.contains("_forG("));

    // Split ES module exports (single-owner entry components inline directly into entry)
    assert!(shared_code.contains("export const buildId="));
    assert!(entry_code.contains("_r1(\"bench-app\""));
    assert!(entry_code.contains("_r1(\"deep-leaf\""));
    assert!(entry_code.contains("export function registerAotClient()"));
    assert!(entry_decl.contains("export function registerAotClient(): void;"));
}

#[test]
fn emits_events_refs_forms_raw_html_and_styles_catalog() {
    let app = write_files(&[
        ("index.html", "<todo-box></todo-box>"),
        (
            "todo-box.html",
            r#"<template shadowrootmode="open" shadowrootdelegatesfocus @submit="onRootSubmit($event)">
  <input w-ref={inputEl} :value="{{draft}}" :checked="{{done}}" @input.passive="onInput($event)" />
  <button @click.capture="onAdd(draft, 'now', 1, true, null)">Add</button>
  <div>{{{richHtml}}}</div>
</template>"#,
        ),
        ("todo-box.css", ".box { color: blue; }"),
        ("todo-box.ts", "export class TodoBox {}"),
    ]);

    let result = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        css: CssStrategy::Style,
        dom: DomStrategy::Shadow,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .unwrap();

    let out = emit_js_client(
        &result.protocol,
        &build_template_jsons(&result),
        &JsClientOptions {
            runtime_specifier: "./custom-aot.js".to_owned(),
            ..JsClientOptions::default()
        },
    )
    .unwrap();
    let code = out
        .file("aot/components/todo-box.client.mjs")
        .expect("todo-box component module");
    let decl = out
        .file("aot/components/todo-box.client.d.mts")
        .expect("todo-box declaration");
    assert!(
        out.file("aot/styles/todo-box.client.mjs").is_none(),
        "single-owner Style resource must inline directly into todo-box module"
    );

    assert!(code.contains("from \"./custom-aot.js\""));
    assert!(decl.contains("from \"./custom-aot.js\";"));
    assert!(code.contains("_ev("), "expected event wiring");
    assert!(
        code.contains("_sp(")
            || (code.contains("_pb(")
                && code.contains(",5,\"value\"")
                && code.contains(",6,\"checked\"")),
        "expected native form property patching via _sp or _pb ops 5/6:\n{code}"
    );
    assert!(code.contains("_raw("), "expected raw HTML patching");
    assert!(code.contains("h.inputEl="), "expected w-ref assignment");
    assert!(
        code.contains("\"delegatesFocus\":true"),
        "expected ShadowRootInit options"
    );
    assert!(
        code.contains("export const componentStyles={version:1,strategy:cssStrategy"),
        "expected per-component compiled componentStyles catalog:\n{code}"
    );
    assert!(
        code.contains("color: blue") || code.contains("color:blue"),
        "expected inlined single-owner style body:\n{code}"
    );
}

#[test]
fn emits_lazy_if_and_virtual_repeats_and_rejects_non_webui_plugin() {
    let lazy_app = write_files(&[
        ("index.html", "<lazy-host></lazy-host>"),
        (
            "lazy-host.html",
            r#"<template><if condition="open" lazy><lazy-child></lazy-child><p>{{msg}}</p></if></template>"#,
        ),
        ("lazy-host.ts", "export class LazyHost {}"),
        ("lazy-child.html", "<template><span>inner</span></template>"),
        ("lazy-child.ts", "export class LazyChild {}"),
    ]);
    let lazy_built = build(BuildOptions {
        app_dir: lazy_app.path().to_path_buf(),
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .unwrap();
    let lazy_out = emit_js_client(
        &lazy_built.protocol,
        &build_template_jsons(&lazy_built),
        &JsClientOptions::default(),
    )
    .expect("lazy <if> emit");
    let lazy_index = lazy_out
        .file("aot/lazy.client.mjs")
        .expect("expected split aot/lazy.client.mjs loader index");
    assert!(
        lazy_index.contains("registerAotLazyLoaders") && lazy_index.contains("import(\"./lazy/"),
        "expected dynamic import() lazy index:\n{lazy_index}"
    );
    let lazy_entry = lazy_out.file("aot/entry.client.mjs").expect("entry");
    assert!(
        !lazy_entry.contains("./lazy.client.mjs"),
        "entry must not eagerly pull app-wide lazy.client.mjs when owner components self-register:\n{lazy_entry}"
    );
    let lazy_host = lazy_out
        .file("aot/components/lazy-host.client.mjs")
        .expect("lazy-host module");
    assert!(
        lazy_host.contains("lazy-host::lazy:")
            && lazy_host.contains("_rll(")
            && lazy_host.contains("../lazy/"),
        "lazy-host should self-register its own lazy region loaders:\n{lazy_host}"
    );
    let lazy_chunk = lazy_out
        .files
        .iter()
        .find(|f| f.path.starts_with("aot/lazy/") && f.path.ends_with(".client.mjs"))
        .expect("expected split lazy region chunk");
    assert!(
        lazy_chunk.content.contains("_rlz(") && lazy_chunk.content.contains("_r1(\"lazy-child\""),
        "lazy chunk must register its block and inline single-owner child component deps:\n{}",
        lazy_chunk.content
    );

    let virt_app = write_files(&[
        ("index.html", "<virt-list></virt-list>"),
        (
            "virt-list.html",
            r#"<template><div style="height:200px;overflow:auto"><for each="row in rows" key="{{row.id}}" virtual-row-size="32px"><div class="r">{{row.label}}</div></for></div></template>"#,
        ),
        ("virt-list.ts", "export class VirtList {}"),
    ]);
    let virt_built = build(BuildOptions {
        app_dir: virt_app.path().to_path_buf(),
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .unwrap();
    let virt_out = emit_js_client(
        &virt_built.protocol,
        &build_template_jsons(&virt_built),
        &JsClientOptions::default(),
    )
    .expect("virtual <for> emit");
    let virt_mod = virt_out
        .file("aot/components/virt-list.client.mjs")
        .expect("virt-list module");
    assert!(
        virt_mod.contains("\"rs\":32")
            && virt_mod.contains("_db(")
            && virt_mod.contains("[_vp,0,")
            && !virt_mod.contains("function _m0_r(")
            && !virt_mod.contains("function _y0_r("),
        "expected compiled virtualizer plan folded into _db d[10] with zero _m/_y:\n{virt_mod}"
    );

    let fast_app = write_files(&[
        ("index.html", "<fast-box></fast-box>"),
        ("fast-box.html", "<div>{{title}}</div>"),
    ]);
    let fast_built = build(BuildOptions {
        app_dir: fast_app.path().to_path_buf(),
        plugin: Some(Plugin::FastV3),
        ..BuildOptions::default()
    })
    .unwrap();
    let err = emit_js_client(
        &fast_built.protocol,
        &HashMap::new(),
        &JsClientOptions::default(),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("--plugin webui"),
        "expected actionable plugin error, got: {err}"
    );
}

#[test]
fn preserves_multibyte_utf8_in_leaf_rows_and_handles_css_bundle_and_malformed_blocks() {
    let app = write_files(&[
        ("index.html", "<price-list></price-list>"),
        (
            "price-list.html",
            "<template shadowrootmode=\"open\"><ul><for each=\"row in rows\" key=\"{{row.id}}\">\n  <li title=\"a>\n<b\">{{row.label}}<span>€ — 日本語</span></li>\n</for></ul><sub-badge></sub-badge></template>",
        ),
        ("price-list.css", ".price { color: green; }"),
        ("price-list.ts", "export class PriceList {}"),
        (
            "sub-badge.html",
            "<template shadowrootmode=\"open\"><span class=\"badge\">{{text}}</span></template>",
        ),
        ("sub-badge.css", ".badge { font-weight: bold; }"),
        ("sub-badge.ts", "export class SubBadge {}"),
    ]);
    let built = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        css: CssStrategy::Style,
        css_bundle: true,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .unwrap();

    let out = emit_js_client(
        &built.protocol,
        &build_template_jsons(&built),
        &JsClientOptions::default(),
    )
    .unwrap();
    let price_code = out
        .file("aot/components/price-list.client.mjs")
        .expect("price-list module");
    let badge_code = out
        .file("aot/components/sub-badge.client.mjs")
        .expect("sub-badge module");
    assert!(
        price_code.contains("€ — 日本語"),
        "multi-byte UTF-8 must not be corrupted:\n{price_code}"
    );
    assert!(
        price_code.contains("a>\\n<b"),
        "quoted attribute containing >\\n< must be preserved:\n{price_code}"
    );
    assert!(
        badge_code.contains("\"sub-badge\":["),
        "bundled CSS must keep closure for member component:\n{badge_code}"
    );

    // Malformed protocol with out-of-bounds block_index must return Err, never panic.
    let mut bad_proto_jsons = build_template_jsons(&built);
    bad_proto_jsons.insert(
        "price-list".to_owned(),
        r#"{"v":8,"h":"<div></div>","l":[3,1],"c":[[[[0],[0]],99,[1,0]]],"p":["x"]}"#.to_owned(),
    );
    let err = emit_js_client(
        &built.protocol,
        &bad_proto_jsons,
        &JsClientOptions::default(),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("out of bounds"),
        "expected InvalidProtocol bounds error, got: {err}"
    );
}

#[test]
fn handles_shared_dag_compound_conditions_and_rejects_streaming_work_policy_and_bad_dp() {
    let app = write_files(&[
        ("index.html", "<cond-box></cond-box>"),
        (
            "cond-box.html",
            r#"<template><if condition="a && b || c"><span>ok</span></if></template>"#,
        ),
        ("cond-box.ts", "export class CondBox {}"),
    ]);
    let built = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        plugin: Some(Plugin::WebUI),
        keep_client_templates: true,
        ..BuildOptions::default()
    })
    .unwrap();
    let out = emit_js_client(
        &built.protocol,
        &build_template_jsons(&built),
        &JsClientOptions::default(),
    )
    .unwrap();
    let code = out
        .file("aot/components/cond-box.client.mjs")
        .expect("cond-box module");
    assert!(
        !code.contains("}}})()"),
        "shared-node condition IIFE must not have an extra closing brace:\n{code}"
    );
    assert!(code.contains("_r1(\"cond-box\",_c0,componentStyles,buildId)"));

    // Explicit shared-node DAG condition plan (both branches of node 2 jump to node 0)
    // must emit syntactically balanced IIFE (`}})()`, never `}}})()`).
    let mut dag_proto_jsons = build_template_jsons(&built);
    dag_proto_jsons.insert("cond-box".to_owned(), r#"{"v":8,"h":"<div></div>","l":[3,1],"c":[[[[0,2,true,-2,-1,0,1,true,0,-1,0,0,true,0,1],[0,1,2]],0,[1,0]]],"p":["a","b","c"],"b":[{"h":"<span></span>","l":[3,0]}]}"#.to_owned());
    let dag_out = emit_js_client(
        &built.protocol,
        &dag_proto_jsons,
        &JsClientOptions::default(),
    )
    .unwrap();
    let dag_code = dag_out
        .file("aot/components/cond-box.client.mjs")
        .expect("cond-box dag module");
    assert!(
        dag_code.contains("for(;;)switch(_n){"),
        "expected shared-DAG switch IIFE:\n{dag_code}"
    );
    assert!(
        !dag_code.contains("}}})()"),
        "unexpected extra brace in IIFE:\n{dag_code}"
    );
    assert!(
        dag_code.contains("}})()"),
        "expected balanced IIFE close:\n{dag_code}"
    );

    // Streaming protocol with `<boundary>` + `<fallback>` emits entry closure for boundary components.
    let stream_app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body><boundary name="s"><fallback><p>Loading...</p></fallback><live-box></live-box></boundary></body></html>"#,
        ),
        ("live-box.html", r#"<template><p>{{x}}</p></template>"#),
        ("live-box.ts", "export class LiveBox {}"),
    ]);
    let stream_built = build(BuildOptions {
        app_dir: stream_app.path().to_path_buf(),
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .unwrap();
    let stream_out = emit_js_client(
        &stream_built.protocol,
        &build_template_jsons(&stream_built),
        &JsClientOptions::default(),
    )
    .expect("streaming emit");
    let stream_entry = stream_out
        .file("aot/entry.client.mjs")
        .expect("streaming entry");
    assert!(stream_entry.contains("_r1(\"live-box\""));

    // Work policy (`w-hydrate="lazy"`) emits `wp:1` on the compiled AOT component descriptor.
    let lazy_wp_app = write_files(&[
        ("index.html", "<wp-box></wp-box>"),
        (
            "wp-box.html",
            r#"<template w-hydrate="lazy"><p>{{x}}</p></template>"#,
        ),
        ("wp-box.ts", "export class WpBox {}"),
    ]);
    let wp_built = build(BuildOptions {
        app_dir: lazy_wp_app.path().to_path_buf(),
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .unwrap();
    let wp_out = emit_js_client(
        &wp_built.protocol,
        &build_template_jsons(&wp_built),
        &JsClientOptions::default(),
    )
    .expect("wp emit");
    let wp_mod = wp_out
        .file("aot/components/wp-box.client.mjs")
        .expect("wp-box module");
    assert!(
        wp_mod.contains(",wp:1"),
        "expected wp:1 work policy on compiled descriptor:\n{wp_mod}"
    );

    // Malformed `dp` direct slot out of bounds must return Err, never panic.
    let mut bad_dp_jsons = build_template_jsons(&built);
    bad_dp_jsons.insert(
        "cond-box".to_owned(),
        r#"{"v":8,"h":"<div></div>","l":[3,1],"tx":[[[1,0],[0]]],"p":["x"],"dp":{"x":[1]}}"#
            .to_owned(),
    );
    let dp_err =
        emit_js_client(&built.protocol, &bad_dp_jsons, &JsClientOptions::default()).unwrap_err();
    assert!(dp_err.to_string().contains("out of bounds"));

    // Nested auto-closing HTML elements (`<a>` inside `<a>`) must fall back to `_els(_r)`
    // rather than unrolling `firstElementChild`/`nextElementSibling` against a re-nested DOM.
    let nested_a_app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body><nested-link></nested-link></body></html>"#,
        ),
        (
            "nested-link/nested-link.html",
            r#"<template><a href="/c"><span></span><a href="/u">{{author}}</a></a></template>"#,
        ),
        (
            "nested-link/nested-link.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework";
export class NestedLink extends WebUIElement { @observable author = ""; }
NestedLink.define("nested-link");"#,
        ),
    ]);
    let nested_a_built = build(BuildOptions {
        app_dir: nested_a_app.path().to_path_buf(),
        plugin: Some(Plugin::WebUI),
        keep_client_templates: true,
        ..BuildOptions::default()
    })
    .expect("nested-link build");
    let nested_a_jsons = build_template_jsons(&nested_a_built);
    let nested_a_out = emit_js_client(
        &nested_a_built.protocol,
        &nested_a_jsons,
        &JsClientOptions::default(),
    )
    .expect("emit");
    let nested_a_code = nested_a_out
        .file("aot/components/nested-link.client.mjs")
        .expect("nested-link module");
    assert!(
        nested_a_code.contains("_db(\"<a href=/c><span></span><a href=/u></a></a>\",_p0_r,[6,1,")
            && !nested_a_code.contains("firstElementChild"),
        "nested <a> must use document-order _els walk via _db (flags & 4) rather than unrolled firstElementChild, got:\n{nested_a_code}"
    );

    // Custom runtime_specifier must flow into component .client.d.mts declarations.
    let custom_out = emit_js_client(
        &nested_a_built.protocol,
        &nested_a_jsons,
        &JsClientOptions {
            runtime_specifier: "./vendor/aot-rt.js".to_owned(),
            ..JsClientOptions::default()
        },
    )
    .expect("custom emit");
    let custom_decl = custom_out
        .file("aot/components/nested-link.client.d.mts")
        .expect("nested-link decl");
    assert!(
        custom_decl.contains("from \"./vendor/aot-rt.js\";"),
        "declaration must honor custom runtime_specifier, got:\n{custom_decl}"
    );

    // Out-of-range element ordinals against supplied layout must be rejected before emission.
    let mut bad_ord_jsons = build_template_jsons(&built);
    bad_ord_jsons.insert(
        "cond-box".to_owned(),
        r#"{"v":8,"h":"<div></div>","l":[3,1],"tx":[[[9,0],[0]]],"p":["x"]}"#.to_owned(),
    );
    let ord_err =
        emit_js_client(&built.protocol, &bad_ord_jsons, &JsClientOptions::default()).unwrap_err();
    assert!(ord_err.to_string().contains("element ordinal"));

    // Overflowing slot order (`usize::MAX` / `>= RAW_MARKER_BOUNDARY_BASE`) must be rejected.
    let mut bad_order_jsons = build_template_jsons(&built);
    bad_order_jsons.insert(
        "cond-box".to_owned(),
        r#"{"v":8,"h":"<div></div>","l":[3,1],"tx":[[[1,0,1073741824],[0]]],"p":["x"]}"#.to_owned(),
    );
    let order_err = emit_js_client(
        &built.protocol,
        &bad_order_jsons,
        &JsClientOptions::default(),
    )
    .unwrap_err();
    assert!(order_err.to_string().contains("slot order"));

    // Direct imports from `@microsoft/webui-framework/aot.js` must achieve exact SSR state
    // projection without falling back to full-state projection (`PROJ-B003`).
    let aot_proj_app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body><aot-proj></aot-proj></body></html>"#,
        ),
        (
            "aot-proj/aot-proj.html",
            r#"<template><p>{{needed}}</p></template>"#,
        ),
        (
            "aot-proj/aot-proj.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework/aot.js";
export class AotProj extends WebUIElement { @observable needed = ""; }
AotProj.define("aot-proj");"#,
        ),
    ]);
    let aot_proj_built = build(BuildOptions {
        app_dir: aot_proj_app.path().to_path_buf(),
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("aot projection build");
    assert!(
        !aot_proj_built
            .warnings
            .iter()
            .any(|w| w.to_string().contains("PROJ-B003")),
        "direct @microsoft/webui-framework/aot.js import must not emit PROJ-B003 fallback: {:?}",
        aot_proj_built.warnings
    );

    // Non-root `<if>` block containing BOTH `w-ref` AND a leaf `<for>` must not shadow `_rf`.
    let ref_leaf_app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body><ref-leaf></ref-leaf></body></html>"#,
        ),
        (
            "ref-leaf/ref-leaf.html",
            r#"<template><if condition="open"><div w-ref={panel}><ul><for each="r in rows" key="{{r.id}}"><li>{{r.label}}</li></for></ul></div></if></template>"#,
        ),
        (
            "ref-leaf/ref-leaf.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework/aot.js";
export class RefLeaf extends WebUIElement {
  @observable open = false;
  @observable rows: Array<{ id: number; label: string }> = [];
  panel?: HTMLElement;
}
RefLeaf.define("ref-leaf");"#,
        ),
    ]);
    let ref_leaf_built = build(BuildOptions {
        app_dir: ref_leaf_app.path().to_path_buf(),
        plugin: Some(Plugin::WebUI),
        keep_client_templates: true,
        ..BuildOptions::default()
    })
    .expect("ref-leaf build");
    let ref_leaf_out = emit_js_client(
        &ref_leaf_built.protocol,
        &build_template_jsons(&ref_leaf_built),
        &JsClientOptions::default(),
    )
    .expect("emit");
    let ref_leaf_code = ref_leaf_out
        .file("aot/components/ref-leaf.client.mjs")
        .expect("ref-leaf module");
    assert!(
        !ref_leaf_code.contains("const _rf="),
        "ref-tracking array must not shadow imported `_rf` leaf repeat constructor:\n{ref_leaf_code}"
    );
    assert!(
        ref_leaf_code.contains("_rf(") || ref_leaf_code.contains("_db("),
        "expected leaf repeat wired via _rf or _db:\n{ref_leaf_code}"
    );

    // Self-referential conditional-only block cycle must be rejected before emission.
    let mut cyclic_cond_jsons = build_template_jsons(&built);
    cyclic_cond_jsons.insert("cond-box".to_owned(), r#"{"v":8,"h":"<div></div>","l":[3,1],"c":[[[[0],[0]],0,[1,0]]],"p":["x"],"b":[{"h":"<span></span>","l":[3,1],"c":[[[[0],[0]],0,[1,0]]]}]}"#.to_owned());
    let cyc_err = emit_js_client(
        &built.protocol,
        &cyclic_cond_jsons,
        &JsClientOptions::default(),
    )
    .unwrap_err();
    assert!(cyc_err.to_string().contains("cyclic conditional"));

    // Malformed `wp` values must return InvalidProtocol instead of silently becoming None.
    for bad_wp in [r#""2""#, "1.5", "-1", "null", "300"] {
        let mut bad_wp_proto_jsons = build_template_jsons(&built);
        bad_wp_proto_jsons.insert(
            "cond-box".to_owned(),
            format!(r#"{{"v":8,"h":"<div></div>","l":[3,1],"wp":{bad_wp}}}"#),
        );
        let err = emit_js_client(
            &built.protocol,
            &bad_wp_proto_jsons,
            &JsClientOptions::default(),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("invalid `wp`"),
            "expected invalid `wp` error for {bad_wp}, got: {err}"
        );
    }

    // Raw text inside `<style>` alongside raw HTML inside `<div>` must match `_si.w` by parentNode.
    let raw_style_app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body><raw-style></raw-style></body></html>"#,
        ),
        (
            "raw-style/raw-style.html",
            r#"<template><style>{{{css}}}</style><div>{{{html}}}</div></template>"#,
        ),
        (
            "raw-style/raw-style.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework/aot.js";
export class RawStyle extends WebUIElement {
  @observable css = "";
  @observable html = "";
}
RawStyle.define("raw-style");"#,
        ),
    ]);
    let raw_style_built = build(BuildOptions {
        app_dir: raw_style_app.path().to_path_buf(),
        plugin: Some(Plugin::WebUI),
        keep_client_templates: true,
        ..BuildOptions::default()
    })
    .expect("raw-style build");
    let raw_style_out = emit_js_client(
        &raw_style_built.protocol,
        &build_template_jsons(&raw_style_built),
        &JsClientOptions::default(),
    )
    .expect("emit");
    let raw_style_code = raw_style_out
        .file("aot/components/raw-style.client.mjs")
        .expect("raw-style module");
    assert!(
        raw_style_code.contains("parentNode==="),
        "raw SSR ranges must match by parentNode so <style> doesn't steal <div>'s range:\n{raw_style_code}"
    );

    // Recursive block entered with two conflicting repeat item variable names must terminate.
    let mut conflict_rec_jsons = build_template_jsons(&built);
    conflict_rec_jsons.insert("cond-box".to_owned(), r#"{"v":8,"h":"<div></div>","l":[3,1],"r":[[0,"a",0,[1,0]],[0,"b",0,[1,0]]],"p":["xs"],"b":[{"h":"<span></span>","l":[3,1],"r":[[0,"a",0,[1,0]]]}]}"#.to_owned());
    let conflict_out = emit_js_client(
        &built.protocol,
        &conflict_rec_jsons,
        &JsClientOptions::default(),
    )
    .expect("conflict rec emit");
    assert!(conflict_out
        .file("aot/components/cond-box.client.mjs")
        .is_some());

    // Out-of-range 32-bit layout shape and incomplete layout trees must return InvalidProtocol.
    for bad_l in ["[2147483648,0]", "[5,0]"] {
        let mut bad_l_proto_jsons = build_template_jsons(&built);
        bad_l_proto_jsons.insert(
            "cond-box".to_owned(),
            format!(r#"{{"v":8,"h":"<div></div>","l":{bad_l}}}"#),
        );
        let err = emit_js_client(
            &built.protocol,
            &bad_l_proto_jsons,
            &JsClientOptions::default(),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("SSR layout"),
            "expected invalid SSR layout error for {bad_l}, got: {err}"
        );
    }
}

#[test]
fn downstream_regressions_dg_lazy_props_rls_and_aot_generated_imports() {
    // 1. Sibling computed getters inside `<if>` forward `k` via `_dc(..., k)` and MUST NOT
    //    collapse into a shared `dg` wildcard deduplication group.
    let dg_app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body><dg-box></dg-box></body></html>"#,
        ),
        (
            "dg-box/dg-box.html",
            r#"<template><if condition="open"><button :disabled="{{canSend}}">{{labelA}}</button><span>{{labelB}}</span></if></template>"#,
        ),
        (
            "dg-box/dg-box.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework";
export class DgBox extends WebUIElement {
  @observable open = true;
  get canSend() { return false; }
  get labelA() { return "a"; }
  get labelB() { return "b"; }
}
DgBox.define("dg-box");"#,
        ),
    ]);
    let dg_built = build(BuildOptions {
        app_dir: dg_app.path().to_path_buf(),
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("dg build");
    let dg_code = dg_built
        .js_client_output
        .as_ref()
        .expect("js client")
        .file("aot/components/dg-box.client.mjs")
        .expect("dg-box module");
    assert!(
        !dg_code.contains(",dg:["),
        "keys forwarding `k` into `<if>` via `_dc` must not share a `dg` group:\n{dg_code}"
    );

    // 2. SSR-active `<if lazy>` child `:prop` forwarding must NOT be gated by `if(!h.$mp)`,
    //    `aot/lazy.client.mjs` must automatically emit `_rls(lazyRegionScripts)`, and
    //    `defined_tags` must exempt relative imports to `<modules_out>/aot/*.client.mjs`.
    let lazy_app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body><lazy-host></lazy-host></body></html>"#,
        ),
        (
            "index.ts",
            r#"import { registerAotClient } from "./.webui/aot/entry.client.mjs";
import "./lazy-host/lazy-host.ts";
registerAotClient();"#,
        ),
        (
            "lazy-host/lazy-host.html",
            r#"<template><if condition="open" lazy><lazy-child :payload="{{payload}}"></lazy-child></if></template>"#,
        ),
        (
            "lazy-host/lazy-host.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework";
export class LazyHost extends WebUIElement { @observable open = true; @observable payload = "hi"; }
LazyHost.define("lazy-host");"#,
        ),
        (
            "lazy-child/lazy-child.html",
            r#"<template><p>{{payload}}</p></template>"#,
        ),
        (
            "lazy-child/lazy-child.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework";
export class LazyChild extends WebUIElement { @observable payload = ""; }
LazyChild.define("lazy-child");"#,
        ),
    ]);
    let lazy_built = build(BuildOptions {
        app_dir: lazy_app.path().to_path_buf(),
        modules_out: Some(lazy_app.path().join(".webui")),
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("lazy build with aot/entry.client.mjs import");
    let lazy_client = lazy_built.js_client_output.as_ref().expect("js client");
    let lazy_index = lazy_client
        .file("aot/lazy.client.mjs")
        .expect("aot/lazy.client.mjs");
    assert!(
        lazy_index.contains("_rll(_le") && !lazy_index.contains("_rls("),
        "aot/lazy.client.mjs must auto-register lazy scripts via unified _rll:\n{lazy_index}"
    );
    assert!(
        lazy_index.contains("lazy-child/lazy-child.ts"),
        "aot/lazy.client.mjs must import scripted lazy components:\n{lazy_index}"
    );
    let lazy_frag = lazy_client
        .files
        .iter()
        .find(|f| f.path.starts_with("aot/lazy/") && f.path.ends_with(".client.mjs"))
        .expect("lazy fragment module");
    assert!(
        !lazy_frag.content.contains("if(!h.$mp)"),
        "lazy fragment SSR hydration must not guard child :prop forwarding with if(!h.$mp):\n{}",
        lazy_frag.content
    );

    // 3. Same-build programmatic `component_asset_roots` alongside entry `<if lazy>`:
    //    `aot/components/settings-dialog.client.mjs` (and its deps) must be emitted with the
    //    main protocol's `buildId`, stay absent from `protocol.bin` and `aot/entry.client.mjs`,
    //    and coexist with entry `<if lazy>` `_rll` + `_rls` loaders.
    let mixed_app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body><ntp-shell></ntp-shell></body></html>"#,
        ),
        (
            "ntp-shell/ntp-shell.html",
            r#"<template><if condition="feedOn" lazy><feed-panel></feed-panel></if></template>"#,
        ),
        (
            "ntp-shell/ntp-shell.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework";
export class NtpShell extends WebUIElement { @observable feedOn = false; }
NtpShell.define("ntp-shell");"#,
        ),
        (
            "feed-panel/feed-panel.html",
            r#"<template><section>Feed</section></template>"#,
        ),
        (
            "feed-panel/feed-panel.ts",
            r#"import { WebUIElement } from "@microsoft/webui-framework";
export class FeedPanel extends WebUIElement {}
FeedPanel.define("feed-panel");"#,
        ),
        (
            "settings-dialog/settings-dialog.html",
            r#"<template><dialog><dialog-badge></dialog-badge>{{heading}}</dialog></template>"#,
        ),
        (
            "settings-dialog/settings-dialog.css",
            "dialog { padding: 8px; }",
        ),
        (
            "settings-dialog/settings-dialog.ts",
            r#"import { WebUIElement, observable } from "@microsoft/webui-framework";
export class SettingsDialog extends WebUIElement { @observable heading = "Settings"; }
SettingsDialog.define("settings-dialog");"#,
        ),
        (
            "dialog-badge/dialog-badge.html",
            r#"<template><span>Badge</span></template>"#,
        ),
    ]);
    let mixed_built = build(BuildOptions {
        app_dir: mixed_app.path().to_path_buf(),
        modules_out: Some(mixed_app.path().join(".webui")),
        plugin: Some(Plugin::WebUI),
        component_asset_roots: vec!["settings-dialog".into()],
        ..BuildOptions::default()
    })
    .expect("build with both entry <if lazy> and component_asset_roots");
    assert!(
        !mixed_built
            .protocol
            .components
            .contains_key("settings-dialog"),
        "componentAssetRoots must stay pruned from SSR protocol.bin"
    );
    assert!(
        !mixed_built.protocol.build_id.is_empty(),
        "main protocol must have a non-empty build_id"
    );
    let mixed_client = mixed_built.js_client_output.as_ref().expect("js client");
    let shared_js = mixed_client
        .file("aot/_shared.client.mjs")
        .expect("aot/_shared.client.mjs");
    let client_prefix = &mixed_built.protocol.build_id[..23];
    assert!(
        shared_js.contains(client_prefix),
        "AOT _shared must carry the main protocol client buildId prefix ({client_prefix}):\n{shared_js}"
    );
    let entry_js = mixed_client
        .file("aot/entry.client.mjs")
        .expect("aot/entry.client.mjs");
    assert!(
        !entry_js.contains("settings-dialog"),
        "aot/entry.client.mjs must not eagerly import componentAssetRoots:\n{entry_js}"
    );
    assert!(
        mixed_client
            .file("aot/components/settings-dialog.client.mjs")
            .is_some(),
        "aot/components/settings-dialog.client.mjs must be emitted for componentAssetRoots"
    );
    let mixed_lazy = mixed_client
        .file("aot/lazy.client.mjs")
        .expect("aot/lazy.client.mjs");
    assert!(
        mixed_lazy.contains("_rll(_le")
            && !mixed_lazy.contains("_rls(")
            && mixed_lazy.contains("feed-panel/feed-panel.ts"),
        "entry <if lazy> scripts must still be emitted in unified _rll alongside componentAssetRoots:\n{mixed_lazy}"
    );
}

#[test]
fn splits_entry_and_per_route_modules_so_unused_and_other_route_components_never_enter_entry() {
    let app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body>
  <app-shell></app-shell>
  <route path="/" component="home-page"></route>
  <route path="/admin" component="admin-page"></route>
</body></html>"#,
        ),
        (
            "app-shell.html",
            r#"<template><header>{{siteTitle}}</header></template>"#,
        ),
        ("app-shell.css", "header { color: navy; }"),
        ("app-shell.ts", "export class AppShell {}"),
        (
            "home-page.html",
            r#"<template><main>{{welcome}}</main><shared-pill></shared-pill></template>"#,
        ),
        ("home-page.css", "main { padding: 8px; }"),
        ("home-page.ts", "export class HomePage {}"),
        (
            "admin-page.html",
            r#"<template><section class="admin-only">{{secretMetric}}</section><shared-pill></shared-pill></template>"#,
        ),
        ("admin-page.css", ".admin-only { color: crimson; }"),
        ("admin-page.ts", "export class AdminPage {}"),
        (
            "shared-pill.html",
            r#"<template><span class="pill">{{badge}}</span></template>"#,
        ),
        ("shared-pill.ts", "export class SharedPill {}"),
    ]);

    let built = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        css: CssStrategy::Style,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("routed app build");

    let out = emit_js_client(
        &built.protocol,
        &build_template_jsons(&built),
        &JsClientOptions::default(),
    )
    .expect("split emit");
    assert_eq!(out.entry, AOT_ENTRY_MODULE_PATH);
    assert_eq!(out.routes_entry.as_deref(), Some(AOT_ROUTES_MODULE_PATH));

    let entry = out.file("aot/entry.client.mjs").expect("entry module");
    let routes_idx = out.file("aot/routes.client.mjs").expect("routes loader");
    let home_route = out.file("aot/routes/index.client.mjs").expect("home route");
    let admin_route = out
        .file("aot/routes/admin.client.mjs")
        .expect("admin route");

    // Startup entry MUST register only app-shell (inlined) — never home-page, admin-page, or shared-pill!
    assert!(entry.contains("_r1(\"app-shell\""));
    assert!(!entry.contains("home-page"));
    assert!(!entry.contains("admin-page"));
    assert!(!entry.contains("shared-pill"));

    // Route modules inline their single-owner page, import shared components, and never leak each other.
    assert!(home_route.contains("_r1(\"home-page\""));
    assert!(home_route.contains("../components/shared-pill.client.mjs"));
    assert!(!home_route.contains("admin-page"));

    assert!(admin_route.contains("_r1(\"admin-page\""));
    assert!(admin_route.contains("../components/shared-pill.client.mjs"));
    assert!(!admin_route.contains("home-page"));

    // Single-owner styles inline directly into their component module so app-shell never imports admin-page's CSS.
    let shell_mod = out
        .file("aot/components/app-shell.client.mjs")
        .expect("app-shell module");
    assert!(shell_mod.contains("\"app-shell\":{kind:\"style\""));
    assert!(!shell_mod.contains("admin-page"));

    // Small route graph emits compact static routeLoaders directly (no 900B _j/_bL overhead).
    assert!(routes_idx.contains("()=>import(\"./routes/index.client.mjs\")"));
    assert!(routes_idx.contains("()=>import(\"./routes/admin.client.mjs\")"));
    assert!(routes_idx.contains("\"/\":_l[0]"));
    assert!(routes_idx.contains("\"/admin\":_l[1]"));
    assert!(!routes_idx.contains("function _bL("));
    assert!(routes_idx.contains("[\"/\",0,0]"));
    assert!(routes_idx.contains("[\"/admin\",0,1]"));
    assert!(routes_idx.contains("_matchLoaders(p)"));
}

#[test]
fn handles_nested_routes_ancestor_closures_path_joining_dotted_tags_dynamic_routes_and_route_cycles(
) {
    let app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body>
  <route path="/account" component="account-shell">
    <route path="./profile" component="profile-view"></route>
    <route path="/settings" component="settings-view"></route>
  </route>
  <route path="/users/:id" component="user-detail"></route>
</body></html>"#,
        ),
        (
            "account-shell.html",
            r#"<template><section class="acct"><outlet></outlet></section></template>"#,
        ),
        ("account-shell.ts", "export class AccountShell {}"),
        (
            "profile-view.html",
            r#"<template><p>{{bio}}</p></template>"#,
        ),
        ("profile-view.ts", "export class ProfileView {}"),
        (
            "settings-view.html",
            r#"<template><p>{{theme}}</p></template>"#,
        ),
        ("settings-view.ts", "export class SettingsView {}"),
        (
            "user-detail.html",
            r#"<template><h2>{{userName}}</h2></template>"#,
        ),
        ("user-detail.ts", "export class UserDetail {}"),
    ]);

    let built = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        css: CssStrategy::Style,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("nested routed app build");

    let out = emit_js_client(
        &built.protocol,
        &build_template_jsons(&built),
        &JsClientOptions::default(),
    )
    .expect("nested emit");
    let routes_idx = out.file("aot/routes.client.mjs").expect("routes loader");

    // Server-exact path joining & static routeLoaders for small route graphs.
    assert!(routes_idx.contains("[\"/account\",0,0,[[1,2]]]"));
    assert!(routes_idx.contains("[\"./profile\",0,1]"));
    assert!(routes_idx.contains("[\"/settings\",0,2]"));
    assert!(routes_idx.contains("[\"/users/:id\",0,3]"));
    assert!(routes_idx.contains("\"/account/profile\":_c(\"/account/profile\",0,1)"));
    assert!(routes_idx.contains("\"/settings\":_c(\"/settings\",0,2)"));
    assert!(routes_idx.contains("\"/users/:id\":_l[3]"));
    assert!(!routes_idx.contains("\"/account/settings\":"));
    assert!(!routes_idx.contains("\"/account/./profile\":"));
    assert!(routes_idx.contains("_matchLoaders(p)"));

    // Per-level delta route modules: parent `/account` owns `account-shell`, child `/account/profile`
    // owns only `profile-view` (without duplicating `account-shell` or leaking sibling `settings-view`).
    let account_route = out
        .file("aot/routes/account.client.mjs")
        .expect("account parent route module");
    let profile_route = out
        .file("aot/routes/account-profile.client.mjs")
        .expect("account-profile route module");
    assert!(account_route.contains("_r1(\"account-shell\""));
    assert!(profile_route.contains("_r1(\"profile-view\""));
    assert!(!profile_route.contains("account-shell"));
    assert!(!profile_route.contains("settings-view"));
    assert_eq!(
        out.route_modules.get("/account/profile").map(Vec::as_slice),
        Some(
            &[
                "aot/routes/account.client.mjs".to_owned(),
                "aot/routes/account-profile.client.mjs".to_owned()
            ][..]
        )
    );

    // Valid custom-element tag containing `.` emits a safe unique module stem while preserving tag name.
    let mut dotted_proto = built.protocol.clone();
    let mut dotted_jsons = build_template_jsons(&built);
    if let Some(comp) = dotted_proto.components.get("profile-view").cloned() {
        dotted_proto
            .components
            .insert("my-card.v2".to_owned(), comp);
        if let Some(json) = dotted_jsons.get("profile-view").cloned() {
            dotted_jsons.insert("my-card.v2".to_owned(), json);
        }
    }
    let dotted_out = emit_js_client(&dotted_proto, &dotted_jsons, &JsClientOptions::default())
        .expect("dotted tag emit");
    let dotted_mod = dotted_out
        .file("aot/components/my-card-v2.client.mjs")
        .expect("sanitized stem for my-card.v2");
    assert!(dotted_mod.contains("export const tag=\"my-card.v2\";"));
    assert!(dotted_mod.contains("_r1(\"my-card.v2\",_c0"));

    // Self-referential relative route cycle must return Err(InvalidProtocol), never hang.
    use webui_protocol::{FragmentList, WebUIFragment, WebUIProtocol};
    let mut cyc = WebUIProtocol::default();
    cyc.fragments.insert(
        "index.html".to_owned(),
        FragmentList {
            fragments: vec![WebUIFragment::route("next", "loop-frag")],
            ..Default::default()
        },
    );
    cyc.fragments.insert(
        "loop-frag".to_owned(),
        FragmentList {
            fragments: vec![WebUIFragment::route("next", "loop-frag")],
            ..Default::default()
        },
    );
    let cyc_err = emit_js_client(&cyc, &HashMap::new(), &JsClientOptions::default()).unwrap_err();
    assert!(
        cyc_err.to_string().contains("cyclic route"),
        "expected cyclic route error, got: {cyc_err}"
    );

    // Finite nested `route.children` reusing the same layout component (`shell-view`
    // on both `/a` and child `b`) MUST succeed rather than false-positive as a cycle.
    let reused_layout_app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body>
  <route path="/a" component="shell-view">
    <route path="b" component="shell-view" exact></route>
  </route>
</body></html>"#,
        ),
        (
            "shell-view.html",
            r#"<template><div class="sh">{{title}}<outlet></outlet></div></template>"#,
        ),
        ("shell-view.ts", "export class ShellView {}"),
    ]);
    let reused_built = build(BuildOptions {
        app_dir: reused_layout_app.path().to_path_buf(),
        css: CssStrategy::Style,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("reused layout build");
    let reused_out = emit_js_client(
        &reused_built.protocol,
        &build_template_jsons(&reused_built),
        &JsClientOptions::default(),
    )
    .expect("reused emit");
    let reused_routes = reused_out
        .file("aot/routes.client.mjs")
        .expect("reused routes.client.mjs");
    // Parent `/a` owns `shell-view` at loader index `0`; child `b` reuses it with an empty
    // delta (`-1`), omits redundant empty `[]`, and reuses `_l[0]` directly.
    assert!(reused_routes.contains("[\"/a\",0,0,[[1]]]"));
    assert!(reused_routes.contains("[\"b\",1,-1]"));
    assert!(reused_routes.contains("\"/a/b\":_l[0]"));
    assert_eq!(
        reused_out.route_modules.get("/a/b").map(Vec::as_slice),
        Some(&["aot/routes/a.client.mjs".to_owned()][..])
    );

    // Entry-HTML `<if lazy>` registers SSR-rendered components in `aot/entry.client.mjs`
    // while component-scoped `<if lazy>` keeps its child components in split lazy chunks.
    let entry_lazy_app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body><if condition="show" lazy><lazy-card></lazy-card></if></body></html>"#,
        ),
        ("lazy-card.html", r#"<template><p>{{x}}</p></template>"#),
        ("lazy-card.ts", "export class LazyCard {}"),
    ]);
    let entry_lazy_built = build(BuildOptions {
        app_dir: entry_lazy_app.path().to_path_buf(),
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("entry lazy build");
    let entry_lazy_out = emit_js_client(
        &entry_lazy_built.protocol,
        &build_template_jsons(&entry_lazy_built),
        &JsClientOptions::default(),
    )
    .expect("entry lazy emit");
    let entry_lazy_js = entry_lazy_out
        .file("aot/entry.client.mjs")
        .expect("entry lazy module");
    assert!(
        entry_lazy_js.contains("_r1(\"lazy-card\""),
        "entry-HTML <if lazy> component must be registered at startup:\n{entry_lazy_js}"
    );

    // Two separate fragments each declaring `/home` must produce two independent root groups.
    let multi_slot_app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body><left-pane></left-pane><right-pane></right-pane></body></html>"#,
        ),
        (
            "left-pane.html",
            r#"<template><route path="/home" component="left-home" exact></route></template>"#,
        ),
        ("left-pane.ts", "export class LeftPane {}"),
        ("left-home.html", r#"<template><p>{{a}}</p></template>"#),
        ("left-home.ts", "export class LeftHome {}"),
        (
            "right-pane.html",
            r#"<template><route path="/home" component="right-home" exact></route></template>"#,
        ),
        ("right-pane.ts", "export class RightPane {}"),
        ("right-home.html", r#"<template><p>{{b}}</p></template>"#),
        ("right-home.ts", "export class RightHome {}"),
    ]);
    let multi_built = build(BuildOptions {
        app_dir: multi_slot_app.path().to_path_buf(),
        css: CssStrategy::Style,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("multi-slot build");
    let multi_out = emit_js_client(
        &multi_built.protocol,
        &build_template_jsons(&multi_built),
        &JsClientOptions::default(),
    )
    .expect("multi emit");
    let multi_routes = multi_out
        .file("aot/routes.client.mjs")
        .expect("multi routes.client.mjs");
    assert!(
        multi_routes.contains("const _rootGroups=[[0],[1]];"),
        "expected two independent fragment-local root groups, got:\n{multi_routes}"
    );
}

#[test]
fn component_asset_roots_with_css_bundle_avoids_stale_style_chunk_indices() {
    let app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><entry-shell></entry-shell></body></html>",
        ),
        (
            "entry-shell/entry-shell.html",
            "<template shadowrootmode=\"open\"><entry-leaf></entry-leaf></template>",
        ),
        ("entry-shell/entry-shell.css", ":host { color: navy; }"),
        ("entry-shell/entry-shell.ts", "export class EntryShell {}"),
        (
            "entry-leaf/entry-leaf.html",
            "<template><p>{{msg}}</p></template>",
        ),
        ("entry-leaf/entry-leaf.css", "p { color: teal; }"),
        (
            "asset-dialog/asset-dialog.html",
            "<template shadowrootmode=\"open\"><asset-detail></asset-detail></template>",
        ),
        ("asset-dialog/asset-dialog.css", ":host { padding: 12px; }"),
        (
            "asset-detail/asset-detail.html",
            "<template><span class=\"detail\">{{body}}</span></template>",
        ),
        (
            "asset-detail/asset-detail.css",
            ".detail { color: crimson; }",
        ),
    ]);

    let built = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Shadow,
        css_bundle: true,
        prune_standalone_css: true,
        plugin: Some(Plugin::WebUI),
        component_asset_roots: vec!["asset-dialog".to_string()],
        ..BuildOptions::default()
    })
    .expect("build with component_asset_roots and css_bundle");

    let client = built.js_client_output.as_ref().expect("AOT client output");
    let dialog_mod = client
        .file("aot/components/asset-dialog.client.mjs")
        .expect("asset-dialog AOT module");
    assert!(
        dialog_mod.contains("_cl(\"asset-dialog\",[0,\"asset-dialog.css\",\"asset-detail\",\"asset-detail.css\"])"),
        "asset-dialog must inline its own per-component Link style closure via _cl with 0 self-id shorthand, not a stale chunk:\n{dialog_mod}"
    );
    assert!(
        !dialog_mod.contains("_chunk-"),
        "asset-dialog must not reference renumbered/pruned style chunks:\n{dialog_mod}"
    );
    let emitted_css: std::collections::HashSet<&str> = built
        .css_files
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    assert!(
        emitted_css.contains("asset-dialog.css") && emitted_css.contains("asset-detail.css"),
        "per-component CSS for asset-only closure must survive standalone-CSS pruning; emitted: {emitted_css:?}"
    );
}

#[test]
fn compacts_multikey_patches_dedups_attr_slots_hoists_sv_uses_stb_and_scopes_lazy_per_owner() {
    let app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body>
  <route path="/" component="home-view"></route>
  <route path="/tasks" component="task-view"></route>
</body></html>"#,
        ),
        (
            "home-view/home-view.html",
            r#"<template>
  <if condition="a || b || c || d" lazy>
    <if condition="b"><dialog w-ref={dlg}>ok</dialog></if>
  </if>
  <if condition="showStatic"><div class="empty">Nothing yet</div></if>
  <for each="item in items" key="{{item.id}}">
    <div data-id="{{item.id}}" data-name="{{item.name}}" data-role="{{item.role}}" title="{{item.title}}">
      <span>{{item.name}}</span>
      <if condition="item.active"><em>active</em></if>
    </div>
  </for>
</template>"#,
        ),
        ("home-view/home-view.ts", "export class HomeView {}"),
        (
            "task-view/task-view.html",
            r#"<template><if condition="taskOpen" lazy><section>Task modal</section></if></template>"#,
        ),
        ("task-view/task-view.ts", "export class TaskView {}"),
    ]);

    let built = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("build");
    let out = emit_js_client(
        &built.protocol,
        &build_template_jsons(&built),
        &JsClientOptions::default(),
    )
    .expect("emit");

    let home = out
        .file("aot/components/home-view.client.mjs")
        .expect("home-view module");
    let task = out
        .file("aot/components/task-view.client.mjs")
        .expect("task-view module");
    let entry = out.file("aot/entry.client.mjs").expect("entry module");

    // 1. 4-key `<if condition="a || b || c || d">` emits `_cond` ONCE in unified `_p`, not 5×,
    //    and unified `_rll([...])` emits the region ID ONCE instead of duplicating across loader+meta.
    assert_eq!(
        home.matches("\"home-view::lazy:@0\"").count(),
        // 1 in _p0_r (_cond), 1 in _b0_r conds, 1 in _b0_r.lz, 1 in unified _rll
        4,
        "expected unified single-copy _cond and single-copy _rll ID for 4-key <if>:\n{home}"
    );
    assert_eq!(
        home.matches("_cond(h,v,0,").count(),
        2,
        "expected 1 _cond for root 4-key <if> and 1 _cond for nested item.active <if>:\n{home}"
    );

    // 2. Static `<if>` branch uses shared `_stb(...)` descriptor directly with compacted HTML string.
    assert!(
        home.contains("_stb(\"<div class=empty>Nothing yet</div>\")"),
        "expected shared _stb static-block descriptor with compacted HTML:\n{home}"
    );

    // 3. `<for>` block deduplicates 4 attributes on the same `<div>` into 1 `v.t[]` element slot,
    //    hoists `_sv` via `_ob(s?.v)`, and batches simple member bindings via `_po(...)` without array path literals.
    assert!(
        home.contains("const _sv=_ob(s?.v);"),
        "expected compact hoisted _sv via _ob(s?.v):\n{home}"
    );
    assert!(
        home.contains("_po(h,v.t,_sv,_u,")
            && home.contains("\"name\",\"data-name\"")
            && !home.contains("[\"item\",\"name\"]"),
        "expected _po member batch table and no array path literals:\n{home}"
    );
    // 1 text slot + 1 deduplicated attr target slot = tc == 2 (not 1 + 4 = 5).
    assert!(
        home.contains("_db(\"<div><span></span></div>\",_p0_1,[4,2,")
            && !home.contains("function _m0_1("),
        "expected data-driven _db block with deduplicated tc=2 (1 text + 1 unique attr element):\n{home}"
    );

    // 4. Per-owner lazy scoping: entry does not import app-wide lazy.client.mjs, and home-view
    //    only registers home-view's lazy region (never task-view's).
    assert!(!entry.contains("lazy.client.mjs"));
    assert!(home.contains("_rll(") && !home.contains("task-view::lazy:"));
    assert!(task.contains("_rll(") && task.contains("task-view::lazy:"));
    assert!(home.contains("_r1(\"home-view\",_c0,componentStyles,buildId)"));
}

#[test]
fn css_bundle_pruned_member_components_reference_chunk_style_module_not_missing_standalone_css() {
    let app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><home-page></home-page></body></html>",
        ),
        (
            "home-page/home-page.html",
            "<section class=\"home\"><if condition=\"showGrid\"><tile-grid></tile-grid></if><suggestion-card></suggestion-card></section>",
        ),
        ("home-page/home-page.css", ".home { display: grid; }"),
        ("home-page/home-page.ts", "export class HomePage {}"),
        (
            "tile-grid/tile-grid.html",
            "<div class=\"tiles\"><button @click=\"{onA()}\">A</button><button @click=\"{onB()}\">B</button><button @click=\"{onC()}\">C</button><span data-a=\"{{label}}\">{{label}}</span></div>",
        ),
        ("tile-grid/tile-grid.css", ".tiles { gap: 8px; }"),
        ("tile-grid/tile-grid.ts", "export class TileGrid {}"),
        (
            "suggestion-card/suggestion-card.html",
            "<article class=\"card\">{{title}}</article>",
        ),
        ("suggestion-card/suggestion-card.css", ".card { padding: 8px; }"),
        (
            "suggestion-card/suggestion-card.ts",
            "export class SuggestionCard {}",
        ),
    ]);

    let built = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        css_bundle: true,
        prune_standalone_css: true,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("bundled light-dom build");

    let emitted_css: std::collections::HashSet<&str> = built
        .css_files
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    assert!(
        !emitted_css.contains("tile-grid.css") && !emitted_css.contains("suggestion-card.css"),
        "bundled member standalone CSS files must be pruned: {emitted_css:?}"
    );

    let client = built.js_client_output.as_ref().expect("AOT client output");
    for file in &client.files {
        if file.path.ends_with(".client.mjs") {
            assert!(
                !file.content.contains("\"tile-grid.css\"")
                    && !file.content.contains("\"suggestion-card.css\""),
                "AOT module {} must never reference a pruned standalone .css href:\n{}",
                file.path,
                file.content
            );
        }
    }

    let shared_mod = client
        .file("aot/_shared.client.mjs")
        .expect("_shared module");
    let tile_mod = client
        .file("aot/components/tile-grid.client.mjs")
        .expect("tile-grid module");
    let card_mod = client
        .file("aot/components/suggestion-card.client.mjs")
        .expect("suggestion-card module");
    assert!(
        shared_mod.contains("export const _sm0=[\"_chunk-")
            && tile_mod.contains("_cl(\"tile-grid\",[_sm0])")
            && card_mod.contains("_cl(\"suggestion-card\",[_sm0])"),
        "bundled member components must share their merged chunk Link tuple via _shared _sm0:\nshared={shared_mod}\ntile={tile_mod}\ncard={card_mod}"
    );
    // Also verify zero-closure _db event table (no _m/_y/_w duplication) and hoisted `rk&&!_hs` guard on `tile-grid`.
    assert!(
        tile_mod.contains("_db(\"<div class=tiles><button>A</button><button>B</button><button>C</button><span></span></div>\",_p0_r,[6,2,")
            && tile_mod.contains(
                "[2,\"click\",\"onA\",0,0,3,\"click\",\"onB\",0,0,4,\"click\",\"onC\",0,0]"
            )
            && !tile_mod.contains("function _m0_r(")
            && !tile_mod.contains("function _y0_r(")
            && tile_mod.contains(",dk:1,bm:1}"),
        "expected data-driven _db wiring and dk:1/bm:1 reuse on tile-grid:\n{tile_mod}"
    );
    assert!(
        tile_mod.contains("if(!rk||_hs(h,s,\"label\")){")
            && tile_mod.matches("_hs(h,s,\"label\")").count() == 1,
        "expected hoisted per-key _hs guard emitted once for multi-binding key `label`:\n{tile_mod}"
    );
}

#[test]
fn css_bundle_mixed_strategy_chunk_uses_per_chunk_strategy_not_global_default() {
    // Global default is Link, while two contiguous Light-DOM siblings override to `.style.css`
    // and bundle into a Style chunk (`chunk.css` populated, `chunk.css_href` empty).
    let app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><mixed-shell></mixed-shell></body></html>",
        ),
        (
            "mixed-shell/mixed-shell.html",
            "<section class=\"shell\"><if condition=\"show\"><inline-a></inline-a><inline-b></inline-b></if></section>",
        ),
        ("mixed-shell/mixed-shell.css", ".shell { display: block; }"),
        ("mixed-shell/mixed-shell.ts", "export class MixedShell {}"),
        (
            "inline-a/inline-a.html",
            "<span class=\"a\">{{a}}</span>",
        ),
        ("inline-a/inline-a.style.css", ".a { color: crimson; }"),
        ("inline-a/inline-a.ts", "export class InlineA {}"),
        (
            "inline-b/inline-b.html",
            "<span class=\"b\">{{b}}</span>",
        ),
        ("inline-b/inline-b.style.css", ".b { color: teal; }"),
        ("inline-b/inline-b.ts", "export class InlineB {}"),
    ]);

    let built = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        css_bundle: true,
        prune_standalone_css: true,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("mixed-strategy css_bundle build");

    let style_chunk = built
        .protocol
        .style_chunks
        .iter()
        .find(|chunk| {
            chunk.component_tags.iter().any(|t| t == "inline-a")
                && chunk.component_tags.iter().any(|t| t == "inline-b")
        })
        .expect("expected inline-a and inline-b to bundle into a Style chunk");
    assert_eq!(
        built.protocol.style_chunk_css_strategy(style_chunk),
        webui_protocol::CssStrategy::Style
    );
    assert!(style_chunk.css_href.is_empty() && !style_chunk.css.is_empty());

    let client = built.js_client_output.as_ref().expect("AOT client output");
    let a_mod = client
        .file("aot/components/inline-a.client.mjs")
        .expect("inline-a module");
    let b_mod = client
        .file("aot/components/inline-b.client.mjs")
        .expect("inline-b module");
    assert!(
        a_mod.contains("../styles/_chunk-") && b_mod.contains("../styles/_chunk-"),
        "bundled .style.css members must import their merged Style chunk module:\na={a_mod}\nb={b_mod}"
    );
    let chunk_style_file = client
        .files
        .iter()
        .find(|f| {
            f.path.starts_with("aot/styles/_chunk-")
                && f.path.ends_with(".client.mjs")
                && f.content.contains("kind:\"style\"")
                && f.content.contains("crimson")
                && f.content.contains("teal")
        })
        .expect(
            "expected AOT style chunk module with kind:\"style\" for overridden .style.css chunk",
        );
    assert!(
        !chunk_style_file.content.contains("kind:\"link\""),
        "Style chunk must not be emitted with global Link strategy:\n{}",
        chunk_style_file.content
    );
}

#[test]
fn promotes_universal_root_layout_compacts_empty_static_hosts_and_deduplicates_routes() {
    let app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body>
  <route path="/" component="app-shell">
    <route path="./" component="mail-view">
      <route path="" component="mail-inbox-page" exact></route>
      <route path="mail/inbox" component="mail-inbox-page" exact></route>
      <route path="mail/:folderId" component="mail-folder-page" exact></route>
    </route>
    <route path="calendar" component="calendar-page" exact></route>
  </route>
</body></html>"#,
        ),
        (
            "app-shell/app-shell.html",
            r#"<template><header>{{userName}}</header><outlet></outlet></template>"#,
        ),
        ("app-shell/app-shell.css", "header { display: flex; }"),
        ("app-shell/app-shell.ts", "export class AppShell {}"),
        (
            "mail-view/mail-view.html",
            r#"<template><main>{{folderName}}<outlet></outlet></main></template>"#,
        ),
        ("mail-view/mail-view.css", "main { display: grid; }"),
        ("mail-view/mail-view.ts", "export class MailView {}"),
        (
            "mail-inbox-page/mail-inbox-page.html",
            "<template></template>",
        ),
        (
            "mail-folder-page/mail-folder-page.html",
            "<template></template>",
        ),
        (
            "calendar-page/calendar-page.html",
            r#"<template><section>{{calTitle}}</section></template>"#,
        ),
        (
            "calendar-page/calendar-page.css",
            "section { padding: 8px; }",
        ),
        (
            "calendar-page/calendar-page.ts",
            "export class CalendarPage {}",
        ),
    ]);

    let built = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("build");

    let out = built.js_client_output.as_ref().expect("AOT client output");
    let entry = out.file("aot/entry.client.mjs").expect("entry module");
    let routes_idx = out.file("aot/routes.client.mjs").expect("routes index");

    // 1. Universal non-exact root layout `<route path="/" component="app-shell">` promotes and inlines into entry.
    assert!(
        entry.contains("_r1(\"app-shell\""),
        "universal root layout app-shell must be promoted and inlined into entry.client.mjs:\n{entry}"
    );
    assert!(
        !entry.contains("mail-view") && !entry.contains("calendar-page"),
        "child route components must stay out of entry.client.mjs:\n{entry}"
    );

    // 2. Empty static-host placeholders (`mail-inbox-page`, `mail-folder-page`) compact via `_re`
    //    instead of emitting separate component files/chunks.
    assert!(
        out.file("aot/components/mail-inbox-page.client.mjs")
            .is_none()
            && out
                .file("aot/components/mail-folder-page.client.mjs")
                .is_none(),
        "empty static-host placeholders must not emit standalone component files"
    );
    assert!(
        entry.contains("_re(\"mail-inbox-page\",buildId)")
            && entry.contains("_re(\"mail-folder-page\",buildId)"),
        "empty static-host placeholders must register compactly via _re:\n{entry}"
    );

    // 3. All 4 mail routes (`/`, `./`, `/mail/inbox`, `/mail/:folderId`) share ONE deduplicated route file,
    //    `/calendar` gets its own, and the shell-only root route needs ZERO route file.
    let route_files: Vec<&str> = out
        .files
        .iter()
        .filter(|f| f.path.starts_with("aot/routes/") && f.path.ends_with(".client.mjs"))
        .map(|f| f.path.as_str())
        .collect();
    assert_eq!(
        route_files.len(),
        2,
        "expected exactly 2 deduplicated route files (mail + calendar), got {route_files:?}\nroutes_idx:\n{routes_idx}"
    );
    assert!(
        routes_idx.contains("const _d=new Set()"),
        "loadRouteAotClient must cache already-loaded route loader indices:\n{routes_idx}"
    );

    // 4. Link-mode styles are inlined via `_cl(...)` with ZERO standalone `aot/styles/*.client.mjs` micro-files.
    let style_files: Vec<&str> = out
        .files
        .iter()
        .filter(|f| f.path.starts_with("aot/styles/") && f.path.ends_with(".client.mjs"))
        .map(|f| f.path.as_str())
        .collect();
    assert!(
        style_files.is_empty(),
        "Link-mode styles must be inlined instead of emitting standalone aot/styles/*.client.mjs files: {style_files:?}"
    );

    // 5. `route_modules` exposes the exact deduplicated route module path for bundler modulepreloads.
    let mail_mod = out
        .route_modules
        .get("/mail/inbox")
        .expect("route_modules['/mail/inbox']");
    assert_eq!(
        out.route_modules.get("/mail/:folderId"),
        Some(mail_mod),
        "deduplicated mail routes must map to the exact same route module: {:?}",
        out.route_modules
    );
    assert!(
        out.route_modules.contains_key("/calendar"),
        "route_modules must include /calendar: {:?}",
        out.route_modules
    );
}

#[test]
fn compacts_object_roots_hoists_partial_guards_nested_sv_and_batches_hcs_and_tiered_css() {
    let app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><pane-view></pane-view></body></html>",
        ),
        (
            "pane-view/pane-view.html",
            r#"<template>
  <div data-a="{{pane.a}}" data-b="{{pane.b}}" data-c="{{pane.c}}" ?data-on="{{pane.on}}">
    <if condition="pane.x"><span>x</span></if>
    <if condition="pane.y"><span>y</span></if>
    <if condition="pane.z"><span>z</span></if>
    <if condition="pane.w"><span>w</span></if>
    <for each="row in rows" key="{{row.id}}">
      <if condition="!row.editing">
        <div data-id="{{row.id}}" aria-selected="{{row.sel}}" tabindex="{{row.tab}}">{{row.label}}</div>
      </if>
    </for>
    <if condition="pane.open" lazy><lazy-card></lazy-card></if>
  </div>
</template>"#,
        ),
        ("pane-view/pane-view.css", ".pane { display: flex; }"),
        ("pane-view/pane-view.ts", "export class PaneView {}"),
        (
            "lazy-card/lazy-card.html",
            "<template><article>{{msg}}</article></template>",
        ),
        ("lazy-card/lazy-card.css", "article { padding: 4px; }"),
        ("lazy-card/lazy-card.ts", "export class LazyCard {}"),
    ]);

    let built = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        css_bundle: true,
        css_bundle_tiers: vec![webui::CssBundleTier {
            name: "frame0".to_owned(),
            roots: vec!["pane-view".to_owned()],
            components: Vec::new(),
            exclusive_to: Vec::new(),
        }],
        prune_standalone_css: true,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("tiered cssBundle build");

    let out = built.js_client_output.as_ref().expect("AOT client");
    let pane = out
        .file("aot/components/pane-view.client.mjs")
        .expect("pane-view module");

    // 1. Single-key object root `pane` hoists `_hk` + `_ro` (`_o`) once across attrs + conds,
    //    batches simple member bindings via `_po`, and uses `_ho(_o,...)` + `_o?.prop` for conds.
    assert!(
        pane.matches("_hk(h,s,\"pane\")").count() == 1 && pane.contains("const _o=_ro(h,\"pane\")"),
        "expected single hoisted _hk + _ro for multi-member root `pane`:\n{pane}"
    );
    assert!(
        pane.contains("_po(h,v.t,_o,_u,")
            && pane.contains("\"a\",\"data-a\"")
            && pane.contains("_pc(h,v,_o,_u,rk,_f||fl,")
            && pane.contains("0,\"x\",_b0_0,4,\"y\",_b0_1,8,\"z\",_b0_2,12,\"w\",_b0_3,16,\"open\",\"pane-view::lazy:@0\""),
        "expected _po batch table for simple attrs and _pc batch table for >=5 simple boolean conds:\n{pane}"
    );
    assert!(
        !pane.contains("!=null&&typeof _a===\"object\"?_a.a"),
        "must not emit verbose 74-byte object-guard chains:\n{pane}"
    );

    // 2. Nested `<if condition="!row.editing">` inside `<for>` hoists depth-0 `_sv` + `_hk(h,s,"row")` + `_po`.
    assert!(
        pane.contains("_hk(h,s,\"row\")")
            && pane.contains("_po(h,v.t,_sv,_u,")
            && pane.contains("\"sel\",\"aria-selected\""),
        "expected depth-0 _sv and _hk/_po hoisting inside nested <if> within <for>:\n{pane}"
    );

    // 3. >= 3 conditionals in root compile via zero-closure `_db` conds table (hydrated via `_hcs` in `_by`).
    assert!(
        pane.contains("[_b0_0,1,0,_b0_1,1,0,_b0_2,1,0,_b0_3,1,0,\"pane-view::lazy:@0\",1,0]")
            && !pane.contains("function _y0_r("),
        "expected zero-closure _db conds table for root conditionals:\n{pane}"
    );

    // 4. Tiered cssBundle resolves cleanly in `_cl(...)` and lazy `s:[...]` without referencing pruned sheets.
    assert!(
        pane.contains("_cl(\"pane-view\",[\"_tier-frame0\"")
            || pane.contains("_cl(\"pane-view\",[\"pane-view\""),
        "expected compact _cl style catalog on pane-view:\n{pane}"
    );
}

#[test]
fn js_client_parent_first_order_delta_routes_and_single_owner_inlining() {
    let app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body>
<route path="/" component="mail-app">
  <route path="./" component="mail-view">
    <route path="" exact component="mail-inbox-page"></route>
    <route path="email/:threadId" exact component="mail-thread-page"></route>
    <route path="search" exact component="mail-search-page"></route>
  </route>
  <route path="calendar" exact component="mail-calendar-page"></route>
</route>
</body></html>"#,
        ),
        (
            "mail-app/mail-app.html",
            "<template><div class=\"shell\"><o-header></o-header><outlet></outlet></div></template>",
        ),
        ("mail-app/mail-app.ts", "export class MailApp {}"),
        ("o-header/o-header.html", "<template><header>{{title}}</header></template>"),
        ("o-header/o-header.ts", "export class OHeader {}"),
        (
            "mail-view/mail-view.html",
            "<template><div class=\"mail\"><o-ribbon></o-ribbon><outlet></outlet></div></template>",
        ),
        ("mail-view/mail-view.ts", "export class MailView {}"),
        (
            "o-ribbon/o-ribbon.html",
            r#"<template><if condition="tab == 'view'" lazy><o-ribbon-view></o-ribbon-view></if></template>"#,
        ),
        ("o-ribbon/o-ribbon.ts", "export class ORibbon {}"),
        ("o-ribbon-view/o-ribbon-view.html", "<template><div>View tab {{mode}}</div></template>"),
        ("o-ribbon-view/o-ribbon-view.ts", "export class ORibbonView {}"),
        ("mail-inbox-page/mail-inbox-page.html", "<template></template>"),
        // Alphabetically email-message < mail-thread-page! Parent must register BEFORE child.
        (
            "mail-thread-page/mail-thread-page.html",
            r#"<template><email-message :m="{{msg}}"></email-message></template>"#,
        ),
        ("mail-thread-page/mail-thread-page.ts", "export class MailThreadPage {}"),
        (
            "email-message/email-message.html",
            "<template><article>{{m.subject}}</article></template>",
        ),
        ("email-message/email-message.ts", "export class EmailMessage {}"),
        (
            "mail-search-page/mail-search-page.html",
            "<template><section>{{query}}</section></template>",
        ),
        ("mail-search-page/mail-search-page.ts", "export class MailSearchPage {}"),
        (
            "mail-calendar-page/mail-calendar-page.html",
            "<template><section>{{month}}</section></template>",
        ),
        ("mail-calendar-page/mail-calendar-page.ts", "export class MailCalendarPage {}"),
    ]);

    let built = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("delta route + inlining build");

    let out = built.js_client_output.as_ref().expect("AOT client");

    // 1. Entry inlines single-owner mail-app + o-header in parent-first order (mail-app before o-header).
    let entry = out.file("aot/entry.client.mjs").expect("entry");
    assert!(
        !entry.contains("./components/mail-app.client.mjs")
            && !entry.contains("./components/o-header.client.mjs"),
        "entry must inline single-owner components directly:\n{entry}"
    );
    let ma_pos = entry.find("_r1(\"mail-app\"").expect("inlined mail-app");
    let oh_pos = entry.find("_r1(\"o-header\"").expect("inlined o-header");
    assert!(
        ma_pos < oh_pos,
        "mail-app must register before child o-header:\n{entry}"
    );

    // 2. Per-level delta routes: `route_modules["/email/:threadId"]` lists BOTH the parent
    //    layout module and the child delta module in parent-first order; the child module owns
    //    ONLY mail-thread-page + email-message (not mail-view!) and registers parent before child.
    let mail_mods = out
        .route_modules
        .get("/")
        .expect("mail layout route module list");
    assert_eq!(
        mail_mods.len(),
        1,
        "root mail layout has 1 route module: {mail_mods:?}"
    );
    let mail_path = &mail_mods[0];
    let thread_mods = out
        .route_modules
        .get("/email/:threadId")
        .expect("thread route module list");
    assert_eq!(
        thread_mods.len(),
        2,
        "nested thread route must list [parent, leaf] modules for complete preloading: {thread_mods:?}"
    );
    assert_eq!(&thread_mods[0], mail_path);
    let thread_path = &thread_mods[1];
    let thread_mod = out.file(thread_path).expect("thread module content");
    assert!(
        !thread_mod.contains("mail-view"),
        "child route module must be a delta and not re-import parent layout mail-view:\n{thread_mod}"
    );
    assert!(
        !thread_mod.contains("../components/mail-thread-page.client.mjs")
            && !thread_mod.contains("../components/email-message.client.mjs"),
        "thread route must inline single-owner components directly:\n{thread_mod}"
    );
    let mtp_pos = thread_mod
        .find("_r1(\"mail-thread-page\"")
        .expect("inlined mail-thread-page");
    let em_pos = thread_mod
        .find("_r1(\"email-message\"")
        .expect("inlined email-message");
    assert!(
        mtp_pos < em_pos,
        "parent mail-thread-page must register before alphabetically earlier child email-message:\n{thread_mod}"
    );

    // 3. Parent mail-view route module is the sole owner of mail-view + o-ribbon and inlines both.
    let mail_mod = out.file(mail_path).expect("mail layout module");
    assert!(
        mail_mod.contains("_r1(\"mail-view\"") && mail_mod.contains("_r1(\"o-ribbon\""),
        "parent layout route must inline mail-view + o-ribbon:\n{mail_mod}"
    );
    assert!(
        !mail_mod.contains("../components/mail-view.client.mjs"),
        "parent layout route must not import standalone mail-view module:\n{mail_mod}"
    );

    // 4. Lazy region inlines single-owner o-ribbon-view directly (zero secondary component chunk).
    let lazy_mod = out
        .file("aot/lazy/o-ribbon-lazy-0.client.mjs")
        .expect("o-ribbon lazy module");
    assert!(
        lazy_mod.contains("_r1(\"o-ribbon-view\"")
            && !lazy_mod.contains("../components/o-ribbon-view.client.mjs"),
        "lazy region must inline single-owner o-ribbon-view directly:\n{lazy_mod}"
    );

    // 5. routes.client.mjs matches ancestor + leaf loaders in parent-first order and batches via _rb.
    let routes_idx = out.file("aot/routes.client.mjs").expect("routes index");
    assert!(
        routes_idx.contains("_rb("),
        "routes.client.mjs must batch route registration via _rb:\n{routes_idx}"
    );
}

#[test]
fn compacts_patch_tables_events_boundaries_static_roots_and_indexed_lazy_hrefs() {
    let app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body><route path="/" component="app-shell" pending="page-skeleton" error="route-error"><route path="/" exact component="dash-page"></route></route></body></html>"#,
        ),
        (
            "app-shell/app-shell.html",
            r#"<div data-a="{{a}}" data-b="{{b}}" data-c="{{c}}" ?data-d="{{!d}}" data-len="{{items.length}}" @click="{onAct('nav', $event)}" @keydown="{onAct('key')}" @focus="{onAct(false)}" @blur="{onAct(null)}"><if lazy condition="open1"><lazy-a></lazy-a></if><if lazy condition="open2"><lazy-b></lazy-b></if><outlet></outlet></div>"#,
        ),
        (
            "app-shell/app-shell.ts",
            "export class AppShell { onAct() {} }\nAppShell.define('app-shell');",
        ),
        ("app-shell/app-shell.css", ".s{display:block}"),
        (
            "dash-page/dash-page.html",
            r#"<section data-1="{{m.a}}" data-other="{{other}}" data-2="{{m.b}}" data-3="{{m.c}}"><p>{{m.d}}</p></section>"#,
        ),
        (
            "page-skeleton/page-skeleton.html",
            r#"<div class="skel">Loading...</div>"#,
        ),
        (
            "route-error/route-error.html",
            r#"<div class="err">{{error}}</div>"#,
        ),
        ("lazy-a/lazy-a.html", r#"<shared-btn></shared-btn>"#),
        ("lazy-b/lazy-b.html", r#"<shared-btn></shared-btn>"#),
        ("shared-btn/shared-btn.html", r#"<button>OK</button>"#),
        ("shared-btn/shared-btn.css", ".b{color:red}"),
    ]);

    let built = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("build with boundaries, _pb/_po/_evs/_ul, static root, and repeated lazy hrefs");

    let out = built.js_client_output.as_ref().expect("AOT client");
    let entry = out.file("aot/entry.client.mjs").expect("entry");
    let routes_idx = out.file("aot/routes.client.mjs").expect("routes index");
    let boundaries = out
        .file("aot/routes/_boundaries.client.mjs")
        .expect("split boundary module");

    // 1. Cold pending/error boundaries stay out of entry.client.mjs and live in _boundaries.client.mjs.
    assert!(
        !entry.contains("page-skeleton") && !entry.contains("route-error"),
        "cold route boundaries must not bloat entry.client.mjs:\n{entry}"
    );
    assert!(
        boundaries.contains("_r1(\"page-skeleton\"")
            && boundaries.contains("_r1(\"route-error\"")
            && boundaries.contains("_stb(\"<div class=skel>Loading...</div>\",2)"),
        "boundaries module must inline boundary components and use _stb for static root page-skeleton:\n{boundaries}"
    );
    assert!(
        routes_idx.contains("_boundaries.client.mjs") && routes_idx.contains("._lb="),
        "routes.client.mjs must wire lazy _lb loader for route boundaries:\n{routes_idx}"
    );

    // 2. Entry uses _pb for >=4 root bindings (bitmask-guarded), _ul() for .length, _evs with zero-closure literal/array args,
    //    and shared _lh CSS href table with numeric indices for repeated lazy stylesheet hrefs.
    assert!(
        entry.contains("_pb(h,v.t,s,_m,rk,") && entry.contains("_ul(_r(h,\"items\"))"),
        "expected bitmask-guarded _pb root table and compact _ul() length helper:\n{entry}"
    );
    assert!(
        entry.contains(",_p0_r,[6,1,")
            && entry.contains("[\"nav\",_U]")
            && !entry.contains("const _ea")
            && !entry.contains("function _m0_r(")
            && !entry.contains("function _y0_r(")
            && entry.contains(",dk:1,bm:1"),
        "expected _db batch event table, dk:1/bm:1 reuse, and zero _ea/_m/_y closures:\n{entry}"
    );
    assert!(
        entry.contains("const _lh=[") && entry.contains("],_lh);"),
        "expected shared _lh href table with numeric indices in unified _rll:\n{entry}"
    );

    // 3. Non-adjacent `m` slots in dash-page coalesce into ONE bitmask block with ONE `_po(...)`.
    let dash_path = out
        .route_modules
        .get("/")
        .and_then(|v| v.first())
        .expect("dash route module");
    let dash = out.file(dash_path).expect("dash module");
    assert!(
        dash.matches("_po(h,v.t,_o,_u,").count() == 1 && dash.contains(",bm:1"),
        "non-adjacent object-member bindings on `m` must coalesce into one bitmask _po block:\n{dash}"
    );
}

#[test]
fn patch_tables_preserve_template_order_around_order_sensitive_bindings() {
    let app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><order-po></order-po><order-pb></order-pb><order-mix></order-mix><order-radio></order-radio></body></html>",
        ),
        (
            "order-po/order-po.html",
            r#"<input type="{{model.kind}}{{model.suffix}}" :value="{{model.value}}" data-a="{{model.a}}" data-b="{{model.b}}" />"#,
        ),
        (
            "order-pb/order-pb.html",
            r#"<input type="{{kind}}{{suffix}}" :value="{{kind}}" data-a="{{a}}" data-b="{{b}}" />"#,
        ),
        (
            "order-mix/order-mix.html",
            r#"<input data-x="{{kind}}" type="{{kind}}{{suffix}}" :value="{{kind}}" data-a="{{a}}" data-b="{{b}}" />"#,
        ),
        (
            "order-radio/order-radio.html",
            r#"<div><span>{{model.x}}</span><input type="radio" name="{{group}}" checked /><input type="radio" name="shared" :checked="{{model.b}}" /></div>"#,
        ),
    ]);

    let built = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("order-sensitive patch table build");

    let out = built.js_client_output.as_ref().expect("AOT client");

    // 1. _po must execute AFTER multipart `type` attribute in template order.
    let po_mod = out
        .file("aot/components/order-po.client.mjs")
        .expect("order-po");
    let po_fn = &po_mod[po_mod.find("function _p0_r").expect("_p0_r")..];
    let po_type_pos = po_fn.find("\"type\"").expect("type attr in _p0_r");
    let po_call_pos = po_fn.find("_po(h,v.t,_o,_u,").expect("_po call in _p0_r");
    assert!(
        po_type_pos < po_call_pos,
        "multipart `type` must patch before `_po` sets `:value`:\n{po_fn}"
    );

    // 2. `:value` / `data-a` / `data-b` run must execute AFTER multipart `type` attribute in template order.
    let pb_mod = out
        .file("aot/components/order-pb.client.mjs")
        .expect("order-pb");
    let pb_fn = &pb_mod[pb_mod.find("function _p0_r").expect("_p0_r")..];
    let pb_type_pos = pb_fn.find("\"type\"").expect("type attr in _p0_r");
    let pb_val_pos = pb_fn.find("\"value\"").expect("value prop in _p0_r");
    assert!(
        pb_type_pos < pb_val_pos,
        "multipart `type` must patch before `:value`:\n{pb_fn}"
    );

    // 3. Earlier `data-x="{{kind}}"` must not pull `:value="{{kind}}"` ahead of intervening `type="{{kind}}{{suffix}}"`.
    let mix_mod = out
        .file("aot/components/order-mix.client.mjs")
        .expect("order-mix");
    let mix_fn = &mix_mod[mix_mod.find("function _p0_r").expect("_p0_r")..];
    let mix_data_x_pos = mix_fn.find("\"data-x\"").expect("data-x in _p0_r");
    let mix_type_pos = mix_fn.find("\"type\"").expect("type in _p0_r");
    let mix_val_pos = mix_fn.find("\"value\"").expect("value in _p0_r");
    assert!(
        mix_data_x_pos < mix_type_pos && mix_type_pos < mix_val_pos,
        "exact template order data-x < type < :value must be preserved:\n{mix_fn}"
    );

    // 4. Cross-element radio ordering: earlier `{{model.x}}` must not pull radio B's `:checked="{{model.b}}"`
    //    ahead of radio A's `name="{{group}}"`.
    let radio_mod = out
        .file("aot/components/order-radio.client.mjs")
        .expect("order-radio");
    let radio_fn = &radio_mod[radio_mod.find("function _p0_r").expect("_p0_r")..];
    let radio_name_pos = radio_fn.find("\"name\"").expect("name attr in _p0_r");
    let radio_checked_pos = radio_fn.find("\"checked\"").expect("checked prop in _p0_r");
    assert!(
        radio_name_pos < radio_checked_pos,
        "radio A `name` must patch before radio B `:checked`:\n{radio_fn}"
    );
}

#[test]
fn data_blocks_repeat_keys_and_wc_descent_cases_compact_and_deduplicate() {
    let app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><compact-panel></compact-panel></body></html>",
        ),
        (
            "compact-panel/compact-panel.html",
            r#"<section>
  <if condition="mode == 'a' || mode == 'b'">
    <if condition="a1">{{d1}}</if>
    <if condition="a2">{{d2}}</if>
    <for each="row in rows" key="{{row.id}}">
      <span>{{row.label}}</span>
    </for>
  </if>
  <for each="item in extra" key="{{item.id}}">
    <b>{{item.name}}</b>
  </for>
</section>"#,
        ),
    ]);

    let built = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("compact-panel build");

    let out = built.js_client_output.as_ref().expect("AOT client");
    let panel = out
        .file("aot/components/compact-panel.client.mjs")
        .expect("compact-panel");

    // 1. All non-virtual blocks (including those with `<for>` repeats) emit via zero-closure `_db(...)`
    //    with children emitted before parents (post-order, zero TDZ).
    assert!(
        panel.contains("_db(")
            && !panel.contains("function _m0_")
            && !panel.contains("function _y0_"),
        "expected all non-virtual blocks to compile to zero-closure _db:\n{panel}"
    );
    // 2. Identical repeat key functions (`row.id` & `item.id`) deduplicate to one inline `_k0`.
    assert!(
        panel.contains("const _k0=v=>v&&typeof v===\"object\"?v.id:void 0;")
            && panel.matches("const _k").count() == 1
            && !panel.contains("!=null&&typeof v===\"object\""),
        "expected deduplicated inline _k0 key function:\n{panel}"
    );
    // 3. Shared empty-body `wc` descent guard is factored into ONE `_wc0` helper in `_p0_r`
    //    so `data==="wc"` is emitted once instead of 5 times across `a1`, `a2`, `d1`, `d2`, `rows`.
    let p0_r = &panel[panel.find("function _p0_r").expect("_p0_r")..];
    assert!(
        p0_r.matches("data===\"wc\"").count() == 1
            && p0_r.contains("const _wc0=")
            && p0_r.contains("_wc0(\"a1\")")
            && p0_r.contains("_wc0(\"rows\")"),
        "expected empty-body wc descent guard to be deduplicated into _wc0 across shared descent keys in _p0_r:\n{p0_r}"
    );
}

#[test]
fn aot_client_opts_if_for_fusion_anchorless_bitmask_and_cold_leaf_key_slots() {
    let mut big_roots_html = String::from("<div>");
    for i in 0..33 {
        big_roots_html.push_str(&format!("<span>{{{{k{i}}}}}</span>"));
    }
    big_roots_html.push_str("</div>");

    let app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><opt-demo></opt-demo><many-keys></many-keys></body></html>",
        ),
        (
            "opt-demo/opt-demo.html",
            r#"<div>
  <table><tbody data-list><for each="row in rows" key="{{row.id}}"><tr data-id="{{row.id}}"><td>{{row.id}}</td><td><a>{{row.label}}</a></td><td><button data-rm="{{row.id}}">x</button></td></tr></for></tbody></table>
  <section data-fused><if condition="open"><for each="item in items" key="{{item.id}}"><article data-item="{{item.id}}"><h3>{{item.title}}</h3></article></for></if></section>
  <section data-mixed><span>header</span><for each="m in mixed" key="{{m.id}}"><p>{{m.text}}</p></for></section>
  <section data-not-fused><if condition="showCard"><b>card</b><for each="c in cards" key="{{c.id}}"><i>{{c.name}}</i></for></if></section>
  <section data-lazy><if condition="lazyOpen" lazy><for each="z in lazyItems" key="{{z.id}}"><em>{{z.v}}</em></for></if></section>
</div>"#,
        ),
        ("many-keys/many-keys.html", &big_roots_html),
    ]);

    let built = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("aot opts build");

    let out = built.js_client_output.as_ref().expect("AOT client");
    let demo = out
        .file("aot/components/opt-demo.client.mjs")
        .expect("opt-demo");
    let many = out
        .file("aot/components/many-keys.client.mjs")
        .expect("many-keys");

    // 1. `<if condition="open"><for each="item in items">` fuses into gated `_forF` (`kind >= 2`)
    //    and elides the empty wrapper block (`h:""`), while sibling-text `<if>` and `<if lazy>` do NOT fuse.
    assert!(
        !demo.contains("{h:\"\"}")
            && demo.contains(",_U,")
            && demo.contains("\"open\"")
            && demo.contains("opt-demo::lazy:@0"),
        "expected <if><for> fusion without empty wrapper while keeping <if lazy> unfused:\n{demo}"
    );

    // 2. Sole-child `<for>` inside `<tbody>` and fused `<section data-fused>` are anchorless (`-1`),
    //    while `<section data-mixed>` with static `<span>header</span>` stays anchored (`before >= 0`).
    let b0_r = &demo[demo.find("const _b0_r=").expect("_b0_r")..];
    assert!(
        b0_r.contains(",-1,\"rows\"")
            && b0_r.contains(",-1,\"items\"")
            && !b0_r.contains(",-1,\"mixed\""),
        "expected anchorless (-1) only on proven sole-child <for> containers:\n{b0_r}"
    );

    // 3. Bitmask dispatch (`bm:1`) for <= 31 roots, automatic string fallback (no `bm:1`) for 33 roots.
    assert!(
        demo.contains(",bm:1,") && demo.contains("const _f=k===void 0,_m=_f?-1:k;"),
        "expected bitmask root dispatch for opt-demo:\n{demo}"
    );
    assert!(
        !many.contains(",bm:1") && many.contains("_pb(h,v.t,s,k,rk,"),
        "expected >31 root component to fall back to string dispatch:\n{many}"
    );

    // 4. Leaf row inlines string/primitive checks (no `_pr` import) and unpins cold key-only
    //    inner slots (`row.id` in `<td>` and `<button>`) while keeping mutable `row.label` pinned.
    assert!(
        !demo.contains("_pr")
            && demo.contains("typeof _v0===\"object\"&&_v0?_U:_v0")
            && demo.contains("r.n.firstChild")
            && !demo.contains(",e0:"),
        "expected inline primitive checks and unpinned cold key slots in leaf row:\n{demo}"
    );
}

#[test]
fn bitmask_multi_descent_lazy_cond_cascades_pending_slot_and_keeps_per_key_dc_when_mounted() {
    let app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><lazy-pair></lazy-pair></body></html>",
        ),
        (
            "lazy-pair/lazy-pair.html",
            r#"<div><if condition="a && b" lazy><span>{{a}} - {{b}}</span></if></div>"#,
        ),
    ]);

    let built = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("lazy-pair build");

    let out = built.js_client_output.as_ref().expect("AOT client");
    let comp = out
        .file("aot/components/lazy-pair.client.mjs")
        .expect("lazy-pair");
    assert!(
        comp.contains(",bm:1}")
            && comp.contains("{const _wa=v.cd[0]?.up,_wh=_wa||_f?0:_m&3;")
            && comp.contains("(_f||fl||(_wh&(_wh-1)))?1:0,(_wh===")
            && comp.contains("?\"a\":")
            && comp.contains("?\"b\":")
            && comp.contains("if(_wa&&!_f){")
            && comp.contains("_dc(h,v,0,\"a\",rk,fl);")
            && comp.contains("_dc(h,v,0,\"b\",rk,fl);"),
        "expected single-key descendKey + multi-bit cascade on pending lazy slot plus per-key _dc when mounted:\n{comp}"
    );
}

#[test]
fn owner_block_lazy_export_does_not_collide_with_runtime_ob_import() {
    let app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><lazy-owner></lazy-owner></body></html>",
        ),
        (
            "lazy-owner/lazy-owner.html",
            r#"<div>
  <for each="row in rows" key="{{row.id}}"><span @click="onPick(row.id)">{{row.label}}</span></for>
  <if condition="innerOk"><em>{{msg}}</em></if>
  <if condition="showPanel" lazy><section>{{panelTitle}}</section></if>
</div>"#,
        ),
        ("lazy-owner/lazy-owner.ts", "export class LazyOwner {}"),
    ]);

    let built = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("lazy-owner build");

    // Point the lazy region at owner block `1` (`<if condition="innerOk">`, non-negative index = BlockRef::Owner(1))
    // so the owner module emits BOTH `import { ..., _ob, ... }` and `export const _eb={1:_b0_1};`.
    let mut jsons = build_template_jsons(&built);
    jsons.insert(
        "lazy-owner::lazy:@0".to_owned(),
        r#"{"v":8,"h":"<section></section>","l":[3,1],"c":[[[[0],[0]],1,[1,0]]],"p":["innerOk"],"f":"lazy-owner::lazy:@0","o":"lazy-owner","e":1}"#
            .to_owned(),
    );
    let out = emit_js_client(&built.protocol, &jsons, &JsClientOptions::default()).expect("emit");
    let owner = out
        .file("aot/components/lazy-owner.client.mjs")
        .expect("lazy-owner component module");
    let lazy_mod = out
        .file("aot/lazy/lazy-owner-lazy-0.client.mjs")
        .expect("lazy-owner lazy module");

    assert!(
        owner.contains("_ob") && !owner.contains("export const _ob"),
        "owner component importing _ob must not redeclare export const _ob:\n{owner}"
    );
    assert!(
        owner.contains("export const _eb={1:_b0_1};")
            && lazy_mod.contains(
                "import {_eb as _ownerBlocks} from \"../components/lazy-owner.client.mjs\";"
            ),
        "owner-block lazy exports must use _eb:\nowner={owner}\nlazy={lazy_mod}"
    );
}

#[test]
fn checkpoint1_compaction_db_prop_refs_dd_subhoist_html5_and_minify() {
    let app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><prop-host></prop-host><deep-card></deep-card><static-ce-host></static-ce-host><dyn-ce-host></dyn-ce-host></body></html>",
        ),
        (
            "prop-host/prop-host.html",
            r#"<template>
  <child-box w-ref={childBox} :items="{{items}}" :config="{{cfg}}"></child-box>
  <input w-ref={fieldEl} type="text" disabled="" />
  <if condition="showBody"><span>{{a}}</span><span>{{b}}</span><span>{{c}}</span></if>
</template>"#,
        ),
        ("prop-host/prop-host.ts", "export class PropHost {}"),
        (
            "child-box/child-box.html",
            r#"<template><div class="box">{{title}}</div></template>"#,
        ),
        ("child-box/child-box.ts", "export class ChildBox {}"),
        (
            "deep-card/deep-card.html",
            r#"<template>
  <div class="card-wrap" data-title="{{vm.brief.title}}" data-sub="{{vm.brief.subtitle}}" data-badge="{{vm.brief.badge}}">
    <h2>{{vm.brief.title}}</h2>
    <p>{{vm.brief.note}}</p>
    <span data-extra="{{vm.meta.extra.deep}}">{{vm.meta.extra.label}}</span>
    <svg width="16" height="16" viewBox="0 0 20 20" fill="currentColor" aria-hidden="true"><path d="M1 2" fill="none" /><use href="/icons.svg#doc"></use></svg>
  </div>
</template>"#,
        ),
        ("deep-card/deep-card.ts", "export class DeepCard {}"),
        (
            "static-ce-host/static-ce-host.html",
            r#"<template>
  <div class="wrap">
    <child-box></child-box>
    <span>{{k1}}</span><span>{{k2}}</span><span>{{k3}}</span><span>{{k4}}</span>
    <if condition="open"><p>{{d1}} {{d2}} {{d3}}</p></if>
  </div>
</template>"#,
        ),
        ("static-ce-host/static-ce-host.ts", "export class StaticCeHost {}"),
        (
            "dyn-ce-host/dyn-ce-host.html",
            r#"<template><child-box data-x="{{x}}"></child-box></template>"#,
        ),
        ("dyn-ce-host/dyn-ce-host.ts", "export class DynCeHost {}"),
    ]);

    let built = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        minify: true,
        keep_client_templates: true,
        ..BuildOptions::default()
    })
    .expect("checkpoint1 build");

    let out = built.js_client_output.as_ref().expect("AOT client");

    // 1. `:prop` (`kind==1`) + `w-ref` compiles to zero-closure `_db(...)` with compact wire spec
    //    and flat prime array `[_pr,0,"items",0,0,"config","cfg"]` (zero `_m*`, `_y*`, `_w*` closures!).
    //    Tiny 1-ref-block / <=2-ref root stays inline to avoid importing `_wr` in tiny startup bundles.
    let prop_host = out
        .file("aot/components/prop-host.client.mjs")
        .expect("prop-host");
    assert!(
        prop_host.contains("_db(")
            && !prop_host.contains("function _m0_")
            && !prop_host.contains("function _y0_")
            && !prop_host.contains("function _w0_")
            && !prop_host.contains("_wr")
            && prop_host.contains("h.childBox=e[1];")
            && prop_host.contains("h.fieldEl=e[2];")
            && prop_host.contains("[_pr,0,\"items\",0,0,\"config\",\"cfg\"]"),
        "expected _db with inline root refs and flat :prop prime array on prop-host:\n{prop_host}"
    );
    // HTML5 void-tag & empty-attr compaction: `<input type=text disabled>` (no `=""`, no ` />`).
    assert!(
        prop_host.contains("<input type=text disabled>"),
        "expected compacted HTML5 void tag and empty boolean attr:\n{prop_host}"
    );
    // Hoisted scope guard: nested `_p0_0` must NOT repeat `if(h.$us&&s&&!_sk(s))return;`.
    assert!(
        !prop_host.contains("_sk("),
        "nested _p* must rely on runtime caller scope guard, not emit per-fn _sk:\n{prop_host}"
    );

    // 2. Deep 3+-segment paths use `_ob(...)?.prop` (no `!=null&&typeof _a==="object"`),
    //    2-hop sub-object hoisting (`_u1`, `_o1` / single-use inlined `_ob`, `_po`), and SVG HTML5 compaction with single-quoted JS string.
    let deep_card = out
        .file("aot/components/deep-card.client.mjs")
        .expect("deep-card");
    assert!(
        !deep_card.contains("!=null&&typeof _a===\"object\"")
            && deep_card.matches("const _u1=_u>1?2:_ho(_o,\"brief\")?1:0").count() == 1
            && deep_card.contains("{const _u1=_u>1?2:_ho(_o,\"brief\")?1:0;if(_u1){_po(h,v.t,_ob(_o?.brief),_u1,")
            && deep_card.contains("{const _u1=_u>1?2:_ho(_o,\"meta\")?1:0;if(_u1){const _o1=_ob(_o?.meta);"),
        "expected coalesced block-scoped 2-hop _u1/_po sub-object hoists (inlining single-use _o1) on deep-card:\n{deep_card}"
    );
    assert!(
        deep_card.contains("'<div class=card-wrap>")
            && deep_card.contains("<svg width=16 height=16 viewBox=\"0 0 20 20\" fill=currentColor aria-hidden=true><path d=\"M1 2\" fill=none /><use href=/icons.svg#doc></use></svg>")
            && !deep_card.contains("<\\/"),
        "expected single-quoted JS HTML literal, unquoted SVG attrs, preserved SVG ` />`, and no `<\\/` escapes:\n{deep_card}"
    );

    // 3. Precise `bm:1` eligibility: component with static `<child-box>` gets `bm:1`, key-indexed `_pb`,
    //    and O(popcount) `_dd` bitmask descent; component binding a dynamic attr on `<child-box>` stays non-bitmask.
    let static_ce = out
        .file("aot/components/static-ce-host.client.mjs")
        .expect("static-ce-host");
    let dyn_ce = out
        .file("aot/components/dyn-ce-host.client.mjs")
        .expect("dyn-ce-host");
    assert!(
        static_ce.contains(",bm:1,")
            && static_ce.contains("_dd(h,v,_m&")
            && static_ce.contains("_pb(h,v.t,s,_m,rk,")
            && !static_ce.contains("\"k1\",0,0"),
        "static-CE component must get bm:1, key-indexed _pb (no root name strings), and _dd descent:\n{static_ce}"
    );
    assert!(
        !dyn_ce.contains(",bm:1"),
        "component with dynamic attribute targeting a custom element must stay non-bitmask:\n{dyn_ce}"
    );

    // 4. `--minify` strips banner comments and leading 2-space indentation.
    assert!(
        !prop_host.contains("// Generated by") && !prop_host.contains("\n  "),
        "expected --minify to strip banner comments and indentation:\n{prop_host}"
    );
}

#[test]
fn checkpoint2_bugfixes_ce_pc_non_adjacent_grouping_child_hoist_rll_cf_and_params() {
    let app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body><cp2-host></cp2-host><route path="/a" component="cp2-refs"></route><route path="/b" component="cp2-other"></route></body></html>"#,
        ),
        (
            "cp2-host/cp2-host.html",
            r#"<template>
  <section ?data-len="{{vm.items.length > 0}}" ?data-many="{{vm.items.length > 5}}">
    <span data-a="{{pane.a}}">{{pane.title}}</span>
    <cp2-shared-hashed-stylesheet :payload="{{other}}"></cp2-shared-hashed-stylesheet>
    <p data-b="{{pane.b}}">{{pane.sub}}</p>
    <if condition="pane.mode == 'edit'">
      <div data-x="{{layout.x}}" data-y="{{layout.y}}">{{layout.z}}</div>
    </if>
    <if condition="pane.mode != 'edit'">
      <span>read</span>
    </if>
    <if condition="pane.a && pane.b"><b>both</b></if>
    <if condition="!pane.a || !pane.b"><i>not-both</i></if>
    <div ?data-m1="{{vm.mode == 'a'}}" ?data-m2="{{vm.mode == 'b'}}"></div>
  </section>
</template>"#,
        ),
        ("cp2-host/cp2-host.ts", "export class Cp2Host {}"),
        (
            "cp2-shared-hashed-stylesheet/cp2-shared-hashed-stylesheet.html",
            "<template><span>{{payload}}</span></template>",
        ),
        (
            "cp2-shared-hashed-stylesheet/cp2-shared-hashed-stylesheet.ts",
            "export class Cp2SharedHashedStylesheet {}",
        ),
        (
            "cp2-shared-hashed-stylesheet/cp2-shared-hashed-stylesheet.css",
            "span { color: blue; }",
        ),
        (
            "cp2-refs/cp2-refs.html",
            r#"<template>
  <div w-ref={r1}></div><div w-ref={r2}></div><div w-ref={r3}></div>
  <cp2-shared-hashed-stylesheet></cp2-shared-hashed-stylesheet>
</template>"#,
        ),
        ("cp2-refs/cp2-refs.ts", "export class Cp2Refs {}"),
        (
            "cp2-other/cp2-other.html",
            "<template><cp2-shared-hashed-stylesheet></cp2-shared-hashed-stylesheet></template>",
        ),
        ("cp2-other/cp2-other.ts", "export class Cp2Other {}"),
    ]);

    let built = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        minify: true,
        keep_client_templates: true,
        ..BuildOptions::default()
    })
    .expect("cp2 build");
    let out = built.js_client_output.as_ref().expect("AOT client");

    let host = out
        .file("aot/components/cp2-host.client.mjs")
        .expect("cp2-host");
    // 1. Dead `_o1` bugfix: sub-object guard with only `.length` reads must NOT emit unused `const _o1=_ob(...)`.
    assert!(
        !host.contains("const _o1="),
        "must not emit unused const _o1 when sub-object run only uses .length:\n{host}"
    );
    // 2. Non-adjacent `pane` bindings coalesce across plain HTML `vm` bindings into `_po`,
    //    while stopping at the side-effecting `:payload="{{other}}"` custom-element `:prop` barrier.
    assert!(
        host.contains("const _do0_r_p0=[0,0,\"title\",1,0,\"sub\",3,1,\"a\",\"data-a\"]"),
        "expected non-adjacent plain HTML `pane` bindings to fuse across `vm` into _po:\n{host}"
    );
    assert_eq!(
        host.matches("_hk(h,s,\"pane\")").count(),
        2,
        "`pane` bindings must not cross side-effecting custom-element `:prop` barrier:\n{host}"
    );
    assert_eq!(
        host.matches("_po(h,v.t,_o,_u,").count(),
        2, // 1 for pre-barrier root `pane`, 1 for child-block `layout`
        "expected 1 fused _po for root `pane` + 1 hoisted _po for child-block `layout`:\n{host}"
    );
    // 3. Child `<if>` block hoists `_hk`/`_ro`/`_po` for host object `layout` AND trims unused trailing `fl` param.
    assert!(
        host.contains("function _p0_0(h,v,s,k,rk){")
            && host.contains("_hk(h,s,\"layout\")")
            && host.contains("_ro(h,\"layout\")"),
        "expected child-block _hk/_ro/_po hoisting for `layout` and trimmed trailing `fl`:\n{host}"
    );
    // 4. Complementary `<if>/<else>` pairs (both `==`/`!=` and De Morgan `a&&b`/`!a||!b`) emit `_ce(...)`.
    assert_eq!(
        host.matches("_ce(h,v,").count(),
        2,
        "expected 2 _ce complementary pairs (==/!= and De Morgan a&&b / !a||!b):\n{host}"
    );
    // 5. Identical-guard statement merging merges consecutive `_ho(_o,"mode")` statements into one `if(...){...}`.
    assert!(
        host.contains("if(_u>1||_ho(_o,\"mode\")){_sb("),
        "expected identical consecutive _ho(_o,\"mode\") guards merged into one block:\n{host}"
    );

    // 6. >= 3 refs on a root block STILL uses `_wr` helper.
    let refs = out
        .file("aot/components/cp2-refs.client.mjs")
        .expect("cp2-refs");
    assert!(
        refs.contains("[_wr,0,1,\"r1\",2,\"r2\",3,\"r3\"]"),
        "expected >=3 refs root to use _wr:\n{refs}"
    );

    // 7. Deferred shared CSS href deduplication into `aot/_hrefs.client.mjs`:
    //    - Small/unprofitable sharing (e.g. a single 37-char href in 2 deferred modules) MUST NOT
    //      emit `_hrefs.client.mjs` (import statement overhead exceeds inline savings).
    //    - Profitable sharing across deferred routes/lazy modules DOES emit isolated `aot/_hrefs.client.mjs`
    //      and NEVER imports it from eager entry-level modules.
    let small_hrefs_app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body><route path="/r1" component="route-one"></route><route path="/r2" component="route-two"></route></body></html>"#,
        ),
        (
            "deferred-long-hashed-panel-widget/deferred-long-hashed-panel-widget.html",
            "<template><b>d</b></template>",
        ),
        (
            "deferred-long-hashed-panel-widget/deferred-long-hashed-panel-widget.ts",
            "export class DeferredLongHashedPanelWidget {}",
        ),
        (
            "deferred-long-hashed-panel-widget/deferred-long-hashed-panel-widget.css",
            "b { color: navy; }",
        ),
        (
            "route-one/route-one.html",
            "<template><deferred-long-hashed-panel-widget></deferred-long-hashed-panel-widget></template>",
        ),
        ("route-one/route-one.ts", "export class RouteOne {}"),
        (
            "route-two/route-two.html",
            "<template><deferred-long-hashed-panel-widget></deferred-long-hashed-panel-widget></template>",
        ),
        ("route-two/route-two.ts", "export class RouteTwo {}"),
    ]);
    let small_hrefs_built = build(BuildOptions {
        app_dir: small_hrefs_app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        minify: true,
        ..BuildOptions::default()
    })
    .expect("small hrefs build");
    assert!(
        small_hrefs_built
            .js_client_output
            .as_ref()
            .expect("small hrefs client")
            .file("aot/_hrefs.client.mjs")
            .is_none(),
        "single 37-char href across 2 routes must not emit net-larger aot/_hrefs.client.mjs"
    );

    let hrefs_app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body>
  <eager-shell></eager-shell>
  <route path="/r1" component="route-one"></route>
  <route path="/r2" component="route-two"></route>
  <route path="/r3" component="route-three"></route>
</body></html>"#,
        ),
        (
            "eager-shell/eager-shell.html",
            "<template><shared-very-long-stylesheet-widget></shared-very-long-stylesheet-widget><if condition=\"open\" lazy><lazy-card></lazy-card></if></template>",
        ),
        ("eager-shell/eager-shell.ts", "export class EagerShell {}"),
        (
            "shared-very-long-stylesheet-widget/shared-very-long-stylesheet-widget.html",
            "<template><span>w</span></template>",
        ),
        (
            "shared-very-long-stylesheet-widget/shared-very-long-stylesheet-widget.ts",
            "export class SharedVeryLongStylesheetWidget {}",
        ),
        (
            "shared-very-long-stylesheet-widget/shared-very-long-stylesheet-widget.css",
            "span { color: green; }",
        ),
        (
            "deferred-long-hashed-panel-widget-1234567890abcdef/deferred-long-hashed-panel-widget-1234567890abcdef.html",
            "<template><b>d</b></template>",
        ),
        (
            "deferred-long-hashed-panel-widget-1234567890abcdef/deferred-long-hashed-panel-widget-1234567890abcdef.ts",
            "export class DeferredLongHashedPanelWidget {}",
        ),
        (
            "deferred-long-hashed-panel-widget-1234567890abcdef/deferred-long-hashed-panel-widget-1234567890abcdef.css",
            "b { color: navy; }",
        ),
        (
            "deferred-long-hashed-toolbar-widget-abcdef1234567890/deferred-long-hashed-toolbar-widget-abcdef1234567890.html",
            "<template><i>t</i></template>",
        ),
        (
            "deferred-long-hashed-toolbar-widget-abcdef1234567890/deferred-long-hashed-toolbar-widget-abcdef1234567890.ts",
            "export class DeferredLongHashedToolbarWidget {}",
        ),
        (
            "deferred-long-hashed-toolbar-widget-abcdef1234567890/deferred-long-hashed-toolbar-widget-abcdef1234567890.css",
            "i { color: teal; }",
        ),
        (
            "lazy-card/lazy-card.html",
            "<template><deferred-long-hashed-panel-widget-1234567890abcdef></deferred-long-hashed-panel-widget-1234567890abcdef><deferred-long-hashed-toolbar-widget-abcdef1234567890></deferred-long-hashed-toolbar-widget-abcdef1234567890></template>",
        ),
        ("lazy-card/lazy-card.ts", "export class LazyCard {}"),
        (
            "route-one/route-one.html",
            "<template><deferred-long-hashed-panel-widget-1234567890abcdef></deferred-long-hashed-panel-widget-1234567890abcdef><deferred-long-hashed-toolbar-widget-abcdef1234567890></deferred-long-hashed-toolbar-widget-abcdef1234567890></template>",
        ),
        ("route-one/route-one.ts", "export class RouteOne {}"),
        (
            "route-two/route-two.html",
            "<template><deferred-long-hashed-panel-widget-1234567890abcdef></deferred-long-hashed-panel-widget-1234567890abcdef><deferred-long-hashed-toolbar-widget-abcdef1234567890></deferred-long-hashed-toolbar-widget-abcdef1234567890></template>",
        ),
        ("route-two/route-two.ts", "export class RouteTwo {}"),
        (
            "route-three/route-three.html",
            "<template><deferred-long-hashed-panel-widget-1234567890abcdef></deferred-long-hashed-panel-widget-1234567890abcdef><deferred-long-hashed-toolbar-widget-abcdef1234567890></deferred-long-hashed-toolbar-widget-abcdef1234567890></template>",
        ),
        ("route-three/route-three.ts", "export class RouteThree {}"),
    ]);
    let hrefs_built = build(BuildOptions {
        app_dir: hrefs_app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        minify: true,
        ..BuildOptions::default()
    })
    .expect("hrefs isolation build");
    let hrefs_out = hrefs_built.js_client_output.as_ref().expect("hrefs client");
    let hrefs_mod = hrefs_out
        .file("aot/_hrefs.client.mjs")
        .expect("deferred shared CSS must emit aot/_hrefs.client.mjs");
    assert!(
        hrefs_mod.contains(
            "export const _cf0=\"deferred-long-hashed-panel-widget-1234567890abcdef.css\";"
        ) && hrefs_mod.contains(
            "export const _cf1=\"deferred-long-hashed-toolbar-widget-abcdef1234567890.css\";"
        ),
        "expected deferred shared CSS hrefs exported as _cf0/_cf1 in _hrefs:\n{hrefs_mod}"
    );
    for eager_path in [
        "aot/entry.client.mjs",
        "aot/routes.client.mjs",
        "aot/lazy.client.mjs",
        "aot/component-assets.client.mjs",
        "aot/components/shared-very-long-stylesheet-widget.client.mjs",
        "aot/_shared.client.mjs",
    ] {
        if let Some(code) = hrefs_out.file(eager_path) {
            assert!(
                !code.contains("_hrefs.client.mjs") && !code.contains("_cf0"),
                "eager module {eager_path} must NEVER import _hrefs.client.mjs:\n{code}"
            );
        }
    }
    for deferred_path in [
        "aot/routes/r1.client.mjs",
        "aot/routes/r2.client.mjs",
        "aot/routes/r3.client.mjs",
    ] {
        let code = hrefs_out.file(deferred_path).expect(deferred_path);
        assert!(
            code.contains("_hrefs.client.mjs") && code.contains("_cf0") && code.contains("_cf1"),
            "deferred route module {deferred_path} must deduplicate via _hrefs.client.mjs:\n{code}"
        );
    }

    // 8. Cross-bucket conflict check (ISSUE-001): `value="{{vm.val}}"` must NOT hoist ahead of
    //    earlier sub-object `min`/`max` bindings on `<input type="range">`.
    let range_app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><range-box></range-box></body></html>",
        ),
        (
            "range-box/range-box.html",
            r#"<template><input type="range" min="{{vm.bounds.min}}" max="{{vm.bounds.max}}" :value="{{vm.val}}" data-a="{{vm.a}}" data-b="{{vm.b}}" /></template>"#,
        ),
        ("range-box/range-box.ts", "export class RangeBox {}"),
    ]);
    let range_built = build(BuildOptions {
        app_dir: range_app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("range build");
    let range_js = range_built
        .js_client_output
        .as_ref()
        .expect("range out")
        .file("aot/components/range-box.client.mjs")
        .expect("range-box");
    let fn_start = range_js.find("function _p0_r").expect("_p0_r");
    // Bound the slice strictly to the `_p0_r` function body so assertions cannot match
    // tokens in later declarations or functions in the module.
    let fn_part = {
        let slice = &range_js[fn_start..];
        let open = slice.find('{').expect("_p0_r opening brace");
        let mut depth = 0usize;
        let mut end = slice.len();
        for (idx, b) in slice.bytes().enumerate().skip(open) {
            match b {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = idx + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        assert_eq!(depth, 0, "unterminated _p0_r body:\n{range_js}");
        &slice[..end]
    };
    let bounds_pos = fn_part.find("\"bounds\"").expect("bounds hoist");
    // Locate the actual `:value` patch statement inside `_p0_r` (either inline `_sp(...,"value",...)`
    // or a `_po(...,_do0_r_pN)` call whose `_do0_r_pN` descriptor table contains `"value"`).
    let value_patch_pos = fn_part.find(",\"value\",").or_else(|| {
        let mut pos = None;
        for line in range_js.lines() {
            let trimmed = line.trim_start();
            if let Some(rest) = trimmed.strip_prefix("const ") {
                if let Some((name, init)) = rest.split_once('=') {
                    if name.starts_with("_do0_r_p") && init.contains("\"value\"") {
                        pos = fn_part.find(name);
                        break;
                    }
                }
            }
        }
        pos
    });
    assert!(
        value_patch_pos.is_some_and(|p| p > bounds_pos),
        "range `min`/`max` (sub-bucket) must patch before `:value` inside `_p0_r`:\n{fn_part}\nfull:\n{range_js}"
    );
}

#[test]
fn review_regressions_descent_order_ce_barriers_deep_ob_foreign_ns_and_breakeven() {
    // 1. Bitmask descent canonical ordering: slot 0 must dispatch BEFORE slot 1 even when
    //    slot 1 depends on an alphabetically earlier root key `a` in addition to `z`.
    let descent_app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><radio-pair></radio-pair></body></html>",
        ),
        (
            "radio-pair/radio-pair.html",
            r#"<template>
  <if condition="show"><input type="radio" name="g" :checked="{{z}}" /></if>
  <if condition="show"><input type="radio" name="g" :checked="{{z}}" title="{{a}}" /></if>
</template>"#,
        ),
        ("radio-pair/radio-pair.ts", "export class RadioPair {}"),
    ]);
    let descent_built = build(BuildOptions {
        app_dir: descent_app.path().to_path_buf(),
        css: CssStrategy::Style,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("descent build");
    let descent_js = descent_built
        .js_client_output
        .as_ref()
        .expect("descent out")
        .file("aot/components/radio-pair.client.mjs")
        .expect("radio-pair");
    let pos_slot0 = descent_js
        .find("_dc(h,v,0,")
        .or_else(|| descent_js.find(",0,rk,fl)"))
        .expect("slot 0 descent");
    let pos_slot1 = descent_js
        .find("_dd(h,v,")
        .or_else(|| descent_js.find("_dc(h,v,1,"))
        .expect("slot 1 descent");
    assert!(
        pos_slot0 < pos_slot1,
        "bitmask descent must dispatch canonical slot 0 before slot 1:\n{descent_js}"
    );

    // 2. Cross-element side-effecting `:prop` setters must never reorder across sub-buckets.
    let ce_app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><ce-order></ce-order></body></html>",
        ),
        (
            "ce-order/ce-order.html",
            r#"<template>
  <p>{{vm.label}}</p>
  <x-alpha :first="{{vm.deep.first}}"></x-alpha>
  <x-beta :second="{{vm.second}}"></x-beta>
</template>"#,
        ),
        ("ce-order/ce-order.ts", "export class CeOrder {}"),
        ("x-alpha/x-alpha.html", "<template>{{first}}</template>"),
        ("x-alpha/x-alpha.ts", "export class XAlpha {}"),
        ("x-beta/x-beta.html", "<template>{{second}}</template>"),
        ("x-beta/x-beta.ts", "export class XBeta {}"),
    ]);
    let ce_built = build(BuildOptions {
        app_dir: ce_app.path().to_path_buf(),
        css: CssStrategy::Style,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("ce order build");
    let ce_js = ce_built
        .js_client_output
        .as_ref()
        .expect("ce out")
        .file("aot/components/ce-order.client.mjs")
        .expect("ce-order");
    let p_fn = &ce_js[ce_js.find("function _p0_r").expect("_p0_r")..];
    let first_pos = p_fn.find("\"first\"").expect("first setter");
    let second_pos = p_fn.find("\"second\"").expect("second setter");
    assert!(
        first_pos < second_pos,
        "cross-element :prop setters must preserve template order (`first` before `second`):\n{ce_js}"
    );

    // 3. O(n) partial-bucket planning: 300 sub-bucket + 300 direct-po bindings compile fast.
    let mut big_tpl = String::from("<template><div>");
    for i in 0..300 {
        use std::fmt::Write as _;
        let _ = write!(big_tpl, "<span data-v=\"{{{{vm.deep.v{i}}}}}\"></span>");
    }
    for i in 0..300 {
        use std::fmt::Write as _;
        let _ = write!(big_tpl, "<b data-v=\"{{{{vm.d{i}}}}}\"></b>");
    }
    big_tpl.push_str("</div></template>");
    let big_app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><big-partial></big-partial></body></html>",
        ),
        ("big-partial/big-partial.html", &big_tpl),
        ("big-partial/big-partial.ts", "export class BigPartial {}"),
    ]);
    let big_built = build(BuildOptions {
        app_dir: big_app.path().to_path_buf(),
        css: CssStrategy::Style,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("big partial build");
    let big_js = big_built
        .js_client_output
        .as_ref()
        .expect("big out")
        .file("aot/components/big-partial.client.mjs")
        .expect("big-partial");
    assert!(big_js.contains("_po(h,v.t,_o,_u,"));

    // 4. Deep dotted path (> 8 intermediate `_ob` hops) switches to a flat `&&` short-circuit
    //    chain with `let _a;` so V8 never hits RangeError on deep bindings.
    let mut deep_path = String::from("vm");
    for i in 0..24 {
        use std::fmt::Write as _;
        let _ = write!(deep_path, ".p{i}");
    }
    let deep_tpl = format!("<template><p>{{{{{deep_path}}}}}</p></template>");
    let deep_app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><deep-path></deep-path></body></html>",
        ),
        ("deep-path/deep-path.html", &deep_tpl),
        ("deep-path/deep-path.ts", "export class DeepPath {}"),
    ]);
    let deep_built = build(BuildOptions {
        app_dir: deep_app.path().to_path_buf(),
        css: CssStrategy::Style,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("deep path build");
    let deep_js = deep_built
        .js_client_output
        .as_ref()
        .expect("deep out")
        .file("aot/components/deep-path.client.mjs")
        .expect("deep-path");
    assert!(
        deep_js.contains("let _a;")
            && deep_js.contains("&&(_a=_ob(_a.p1))")
            && !deep_js.contains("_ob(_ob(_ob(_ob(_ob(_ob(_ob(_ob(_ob("),
        "deep paths (>8 hops) must emit flat &&(_a=_ob(...)) chain with let _a;:\n{deep_js}"
    );

    // 5. Entity-encoded MathML `<annotation-xml encoding="text&#47;html">` preserves HTML
    //    rawtext `<style>` verbatim; standalone foreign `<if>` child blocks under non-HTML
    //    `<annotation-xml>` preserve self-closing `/>` on `<input>` AND honor the HTML5 direct
    //    `<svg>` transition into `<foreignObject><style>` rawtext; and inert `<template>`
    //    interiors do not shift element ordinals for subsequent HTML `<div>` `<if>` children.
    let math_app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><math-box></math-box><tpl-box></tpl-box></body></html>",
        ),
        (
            "math-box/math-box.html",
            r#"<template><math><annotation-xml encoding="text&#47;html"><style>.x::before{content:'<i class="x">'}</style></annotation-xml><annotation-xml encoding="application/xml"><if condition="show"><input data-x="a" /><marker /></if><if condition="showSvg"><svg><foreignObject><style>.s::before{content:'<i class="y">'}</style></foreignObject></svg></if></annotation-xml></math></template>"#,
        ),
        ("math-box/math-box.ts", "export class MathBox {}"),
        (
            "tpl-box/tpl-box.html",
            r#"<template><template><svg><path /></svg></template><div><if condition="a"><style>.t::before{content:'<i class="z">'}</style></if></div></template>"#,
        ),
        ("tpl-box/tpl-box.ts", "export class TplBox {}"),
    ]);
    let math_built = build(BuildOptions {
        app_dir: math_app.path().to_path_buf(),
        css: CssStrategy::Style,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("math build");
    let math_out = math_built.js_client_output.as_ref().expect("math out");
    let math_js = math_out
        .file("aot/components/math-box.client.mjs")
        .expect("math-box");
    assert!(
        math_js.contains(r#"<i class="x">"#) || math_js.contains(r#"<i class=\"x\">"#),
        "entity-encoded text&#47;html annotation-xml must keep <style> rawtext verbatim:\n{math_js}"
    );
    assert!(
        math_js.contains("<input data-x=a /><marker/>"),
        "standalone foreign <if> block must preserve self-closing `/>` on <input>:\n{math_js}"
    );
    assert!(
        math_js.contains(r#"<i class="y">"#) || math_js.contains(r#"<i class=\"y\">"#),
        "standalone <if> under non-HTML annotation-xml must transition direct <svg> to SVG->foreignObject->HTML rawtext:\n{math_js}"
    );
    let tpl_js = math_out
        .file("aot/components/tpl-box.client.mjs")
        .expect("tpl-box");
    assert!(
        tpl_js.contains(r#"<i class="z">"#) || tpl_js.contains(r#"<i class=\"z\">"#),
        "inert <template><svg> interior must not shift ordinals and corrupt subsequent <div> <if><style> rawtext:\n{tpl_js}"
    );

    // 6. `component-assets.client.mjs` deduplicates repeated long hrefs via direct `const _h0=`
    //    without runtime `Object.fromEntries(Object.entries(...))` allocations.
    let assets_app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><p>home</p></body></html>",
        ),
        (
            "shared-long-component-asset-stylesheet/shared-long-component-asset-stylesheet.html",
            "<template><span>s</span></template>",
        ),
        (
            "shared-long-component-asset-stylesheet/shared-long-component-asset-stylesheet.ts",
            "export class SharedLongComponentAssetStylesheet {}",
        ),
        (
            "shared-long-component-asset-stylesheet/shared-long-component-asset-stylesheet.css",
            "span { color: purple; }",
        ),
        (
            "asset-a/asset-a.html",
            "<template><shared-long-component-asset-stylesheet></shared-long-component-asset-stylesheet></template>",
        ),
        ("asset-a/asset-a.ts", "export class AssetA {}"),
        (
            "asset-b/asset-b.html",
            "<template><shared-long-component-asset-stylesheet></shared-long-component-asset-stylesheet></template>",
        ),
        ("asset-b/asset-b.ts", "export class AssetB {}"),
    ]);
    let assets_built = build(BuildOptions {
        app_dir: assets_app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        component_asset_roots: vec!["asset-a".to_owned(), "asset-b".to_owned()],
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("assets build");
    let assets_js = assets_built
        .js_client_output
        .as_ref()
        .expect("assets out")
        .file("aot/component-assets.client.mjs")
        .expect("component-assets");
    assert!(
        assets_js.contains("const _h0=\"shared-long-component-asset-stylesheet.css\";")
            && assets_js.contains("\"asset-a\":[_h0]")
            && assets_js.contains("\"asset-b\":[_h0]")
            && !assets_js.contains("Object.fromEntries"),
        "component-assets must use direct local _h0 constants without Object.fromEntries:\n{assets_js}"
    );

    // 7. Large route graph (>= 24 routes) switches to derived `/*#__PURE__*/_bL()` once smaller
    //    than static `routeLoaders`, while `<for>` repeat scopes stay inline (no `_pc`).
    let mut big_routes_index = String::from("<!DOCTYPE html><html><body>");
    let mut big_route_files: Vec<(String, String)> = Vec::new();
    for i in 0..24 {
        use std::fmt::Write as _;
        let tag = format!("route-page-{i}");
        let _ = write!(
            big_routes_index,
            "<route path=\"/section-long-name-{i}/detail-{i}\" component=\"{tag}\"></route>"
        );
        big_route_files.push((
            format!("{tag}/{tag}.html"),
            format!("<template><p>{{{{v{i}}}}}</p></template>"),
        ));
        big_route_files.push((
            format!("{tag}/{tag}.ts"),
            format!("export class RoutePage{i} {{}}"),
        ));
    }
    big_routes_index.push_str("</body></html>");
    let mut file_refs: Vec<(&str, &str)> = vec![("index.html", &big_routes_index)];
    for (p, c) in &big_route_files {
        file_refs.push((p.as_str(), c.as_str()));
    }
    let big_routes_app = write_files(&file_refs);
    let big_routes_built = build(BuildOptions {
        app_dir: big_routes_app.path().to_path_buf(),
        css: CssStrategy::Style,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("big routes build");
    let big_routes_js = big_routes_built
        .js_client_output
        .as_ref()
        .expect("big routes out")
        .file("aot/routes.client.mjs")
        .expect("routes.client.mjs");
    assert!(
        big_routes_js.contains("export const routeLoaders=/*#__PURE__*/_bL();"),
        "large 24-route graph must switch to derived _bL() when smaller than static:\n{big_routes_js}"
    );
}

#[test]
fn inert_template_rejects_all_dynamic_bindings_and_directives_explicitly() {
    let cases: &[(&str, &str)] = &[
        (
            "attr-class",
            r#"<div><template><span class="{{cls}}">Hi</span></template></div>"#,
        ),
        (
            "attr-mixed",
            r#"<div><template><button aria-label="Hi {{label}}">Go</button></template></div>"#,
        ),
        (
            "attr-bool",
            r#"<div><template><button ?disabled="{{flag}}">Go</button></template></div>"#,
        ),
        (
            "attr-native-prop",
            r#"<div><template><input :value="{{val}}"></template></div>"#,
        ),
        (
            "attr-complex-prop",
            r#"<div><template><child-box :cfg="{{cfg}}"></child-box></template></div>"#,
        ),
        (
            "attr-i18n",
            r#"<div><template><span title="{{@greeting user}}">Hi</span></template></div>"#,
        ),
        (
            "text-escaped",
            r#"<div><template><p>{{text}}</p></template></div>"#,
        ),
        (
            "text-raw",
            r#"<div><template><p>{{{html}}}</p></template></div>"#,
        ),
        (
            "text-i18n",
            r#"<div><template><p>{{@greeting}}</p></template></div>"#,
        ),
        (
            "style-binding",
            r#"<div><template><style>.x { color: {{accent}}; }</style></template></div>"#,
        ),
        (
            "style-signal-comment",
            r#"<div><template><style>.x { color: /*{{accent}}*/; }</style></template></div>"#,
        ),
        (
            "event-binding",
            r#"<div><template><button @click="{onClick()}">Go</button></template></div>"#,
        ),
        (
            "ref-binding",
            r#"<div><template><div w-ref="{box}">Hi</div></template></div>"#,
        ),
        (
            "if-direct",
            r#"<div><template><if condition="show"><p>Hi</p></if></template><article>Live</article></div>"#,
        ),
        (
            "if-nested-oob",
            r#"<div><template><span><if condition="show"><p>Hi</p></if></span></template></div>"#,
        ),
        (
            "if-nested-sibling",
            r#"<div><template><span><if condition="show"><p>Hi</p></if></span></template><article>Live</article></div>"#,
        ),
        (
            "if-lazy",
            r#"<div><template><span><if condition="show" lazy><p>Hi</p></if></span></template></div>"#,
        ),
        (
            "for-direct",
            r#"<div><template><for each="item in items"><li>{{item}}</li></for></template><article>Live</article></div>"#,
        ),
        (
            "for-nested-oob",
            r#"<div><template><ul><for each="item in items"><li>{{item}}</li></for></ul></template></div>"#,
        ),
        (
            "for-nested-sibling",
            r#"<div><template><ul><for each="item in items"><li>{{item}}</li></for></ul></template><article>Live</article></div>"#,
        ),
        (
            "nested-template-attr",
            r#"<div><template><div><template><span class="{{deep}}"></span></template></div></template></div>"#,
        ),
        (
            "shadow-wrapper-nested-inert",
            r#"<template shadowrootmode="open"><div><template><span class="{{cls}}"></span></template></div></template>"#,
        ),
        (
            "light-wrapper-nested-inert",
            r#"<template><div><template><span class="{{cls}}"></span></template></div></template>"#,
        ),
        (
            "svg-foreign-object-inert-template",
            r#"<svg><foreignObject><template><span class="{{cls}}"></span></template></foreignObject></svg>"#,
        ),
    ];

    for (name, comp_html) in cases {
        let app = write_files(&[
            (
                "index.html",
                "<!DOCTYPE html><html><body><inert-host></inert-host></body></html>",
            ),
            ("inert-host/inert-host.html", comp_html),
            (
                "inert-host/inert-host.ts",
                "export class InertHost { onClick() {} }",
            ),
            (
                "child-box/child-box.html",
                "<template><span>child</span></template>",
            ),
        ]);
        let err = build(BuildOptions {
            app_dir: app.path().to_path_buf(),
            css: CssStrategy::Link,
            dom: DomStrategy::Light,
            plugin: Some(Plugin::WebUI),
            ..BuildOptions::default()
        })
        .expect_err(&format!("case `{name}` must fail explicitly: {comp_html}"));
        let msg = err.chain_message();
        assert!(
            msg.contains("[inert-template-binding]"),
            "case `{name}` expected [inert-template-binding] diagnostic, got: {msg}"
        );
        assert!(
            msg.contains("help:"),
            "case `{name}` diagnostic must include actionable help: {msg}"
        );
        assert!(
            !msg.contains("out of bounds"),
            "case `{name}` must not fail with an internal out-of-bounds codegen error: {msg}"
        );
        assert!(
            !msg.contains('\x1b'),
            "case `{name}` diagnostic must be plain color-free text: {msg}"
        );
    }

    // Virtual `<for>` inside inert `<template>` preserves `invalid-virtual-host-container`.
    let virtual_app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><virt-inert></virt-inert></body></html>",
        ),
        (
            "virt-inert/virt-inert.html",
            r##"<div id="sc"><template><for each="x in xs" virtual-row-size="40" virtual-scroll-root="#sc"><div key="{{x.id}}">{{x.v}}</div></for></template></div>"##,
        ),
        ("virt-inert/virt-inert.ts", "export class VirtInert {}"),
    ]);
    let virt_err = build(BuildOptions {
        app_dir: virtual_app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect_err("virtual <for> inside inert <template> must fail");
    assert!(
        virt_err
            .chain_message()
            .contains("[invalid-virtual-host-container]"),
        "expected [invalid-virtual-host-container], got: {}",
        virt_err.chain_message()
    );

    // Light-DOM leaf containing an inert `<template>` with bindings must stay materialized
    // so the diagnostic points directly at the leaf component rather than the parent.
    let leaf_app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><outer-shell></outer-shell></body></html>",
        ),
        (
            "outer-shell/outer-shell.html",
            "<template><inert-leaf></inert-leaf></template>",
        ),
        ("outer-shell/outer-shell.ts", "export class OuterShell {}"),
        (
            "inert-leaf/inert-leaf.html",
            r#"<template><div><template><span class="{{cls}}"></span></template></div></template>"#,
        ),
    ]);
    let leaf_err = build(BuildOptions {
        app_dir: leaf_app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect_err("leaf with binding inside inert <template> must fail");
    let leaf_msg = leaf_err.chain_message();
    assert!(
        leaf_msg.contains("[inert-template-binding]") && leaf_msg.contains("inert-leaf"),
        "expected leaf-attributed [inert-template-binding], got: {leaf_msg}"
    );
}

#[test]
fn inert_template_static_and_host_bindings_preserve_sibling_and_foreign_ordinals() {
    let app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><inert-ok></inert-ok><svg-tpl></svg-tpl></body></html>",
        ),
        (
            "inert-ok/inert-ok.html",
            r#"<template shadowrootmode="open">
  <div class="wrap">
    <template id="{{tplId}}" data-kind="{{kind}}" ?hidden="{{hide}}" w-ref="{tpl}">
      <div class="row"><span>Static A</span><template><b>Nested Static</b></template><i>Static B</i></div>
    </template>
    <template id="second-static"><p>More static</p></template>
    <section class="{{sibClass}}" @click="{onSib()}" w-ref="{sib}">
      <p>{{sibText}}</p>
      <if condition="show"><em>{{detail}}</em></if>
      <for each="item in items"><span>{{item}}</span></for>
    </section>
  </div>
</template>"#,
        ),
        (
            "inert-ok/inert-ok.ts",
            "export class InertOk { onSib() {} }",
        ),
        (
            "svg-tpl/svg-tpl.html",
            r#"<template>
  <svg><template><rect class="{{rectCls}}" /></template><circle class="{{circleCls}}" /></svg>
  <template><svg><template><path /></template></svg></template>
  <div class="{{afterCls}}">{{afterText}}</div>
</template>"#,
        ),
        ("svg-tpl/svg-tpl.ts", "export class SvgTpl {}"),
    ]);

    let built = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("static inert <template>, bindings on <template>, and foreign <svg><template> must build cleanly");

    // 1. inert-ok: div=1, tpl1=2, tpl2=3, section=4, p=5 (layout len = 6).
    let ok_json = built
        .component_template_json("inert-ok")
        .expect("inert-ok meta");
    assert!(
        ok_json.contains(r#""l":[3,7,1,1,3,1]"#),
        "expected div=1(3 kids: tpl1,tpl2,section), tpl1=2(0), tpl2=3(0), section=4(1 kid: p), p=5(0): {ok_json}"
    );
    assert!(
        ok_json.contains(r#""ag":[[2,0,3],[4,3,1]]"#),
        "expected bindings on <template> (2) and sibling <section> (4): {ok_json}"
    );
    assert!(
        ok_json.contains(r#""rf":[["tpl",2],["sib",4]]"#),
        "expected refs on <template> (2) and sibling <section> (4): {ok_json}"
    );
    assert!(
        ok_json.contains(r#""eg":[["click",[["onSib",[],4]]]]"#),
        "expected @click on sibling <section> (4): {ok_json}"
    );

    // 2. svg-tpl:
    //    svg=1 (children: svg-template=2, circle=4), svg-template=2 (child: rect=3),
    //    html-template=5 (inert: inner svg+template+path unnumbered), div=6.
    let svg_json = built
        .component_template_json("svg-tpl")
        .expect("svg-tpl meta");
    assert!(
        svg_json.contains(r#""l":[7,5,3,1,1,1,1]"#),
        "expected foreign <svg><template><rect> numbered (svg=1, tpl=2, rect=3, circle=4) and HTML <template><svg><template> unnumbered (tpl=5, div=6): {svg_json}"
    );
    assert!(
        svg_json.contains(r#""ag":[[3,0,1],[4,1,1],[6,2,1]]"#),
        "expected attr groups on rect=3, circle=4, div=6: {svg_json}"
    );
    assert!(
        built.js_client_output.is_some(),
        "AOT client output must emit cleanly"
    );
}

#[test]
fn inert_template_adversarial_edge_cases_self_closing_virtual_named_for_siblings_mathml_and_rcdata()
{
    // 1. Self-closing HTML `<template />` is rejected with `[unclosed-html-tag]`,
    //    while foreign `<svg><template /></svg>` stays valid.
    let self_close_app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><bad-tpl></bad-tpl></body></html>",
        ),
        (
            "bad-tpl/bad-tpl.html",
            r#"<template><div><template /><span class="{{cls}}">{{label}}</span></div></template>"#,
        ),
        ("bad-tpl/bad-tpl.ts", "export class BadTpl {}"),
    ]);
    let self_close_err = build(BuildOptions {
        app_dir: self_close_app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect_err("self-closing HTML <template /> must fail");
    assert!(
        self_close_err
            .chain_message()
            .contains("[unclosed-html-tag]"),
        "expected [unclosed-html-tag], got: {}",
        self_close_err.chain_message()
    );

    // 2. `<template>` inside dynamically-encoded MathML `<annotation-xml encoding="{{enc}}">` fails explicitly.
    let math_dyn_app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><math-dyn></math-dyn></body></html>",
        ),
        (
            "math-dyn/math-dyn.html",
            r#"<template><math><annotation-xml encoding="{{enc}}"><template><span>Hi</span></template><p class="{{after}}">After</p></annotation-xml></math></template>"#,
        ),
        ("math-dyn/math-dyn.ts", "export class MathDyn {}"),
    ]);
    let math_dyn_err = build(BuildOptions {
        app_dir: math_dyn_app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect_err("<template> inside dynamic <annotation-xml> must fail");
    assert!(
        math_dyn_err
            .chain_message()
            .contains("[inert-template-binding]"),
        "expected [inert-template-binding], got: {}",
        math_dyn_err.chain_message()
    );

    // 3. Shared named `<for id="row">` with `<template>` binding defined in SVG and called in HTML fails explicitly.
    let named_bypass_app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><named-bypass></named-bypass></body></html>",
        ),
        (
            "named-bypass/named-bypass.html",
            r#"<template><svg><for id="row" each="item in svgItems"><template><rect class="{{item.cls}}" /></template><circle class="{{item.other}}" /></for></svg><div><for id="row" each="item in htmlItems" /></div></template>"#,
        ),
        (
            "named-bypass/named-bypass.ts",
            "export class NamedBypass {}",
        ),
    ]);
    let named_bypass_err = build(BuildOptions {
        app_dir: named_bypass_app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect_err("shared named <for> with binding inside <template> called from HTML must fail");
    assert!(
        named_bypass_err
            .chain_message()
            .contains("[inert-template-binding]"),
        "expected [inert-template-binding], got: {}",
        named_bypass_err.chain_message()
    );

    // 4. `<textarea>` inside inert `<template>` with literal `<template></template>` must keep outer `<template>` inert.
    let rcdata_escape_app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><rc-esc></rc-esc></body></html>",
        ),
        (
            "rc-esc/rc-esc.html",
            r#"<template><div><template><textarea><template></template></textarea><span class="{{x}}"></span></template></div></template>"#,
        ),
        ("rc-esc/rc-esc.ts", "export class RcEsc {}"),
    ]);
    let rcdata_escape_err = build(BuildOptions {
        app_dir: rcdata_escape_app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect_err("binding after <textarea><template></template></textarea> inside inert <template> must fail");
    assert!(
        rcdata_escape_err
            .chain_message()
            .contains("[inert-template-binding]"),
        "expected [inert-template-binding], got: {}",
        rcdata_escape_err.chain_message()
    );

    // 5. Valid edge cases that MUST succeed with exact ordinals:
    //    - Foreign `<svg><template /></svg>` self-closing
    //    - Virtual `<for>` after `<svg><template><rect /><circle /></template></svg>` resolves `#sc` = ordinal 5
    //    - Virtual `<for>` inside `<svg><template><foreignObject><div id="sc">`
    //    - Shared named `<for id="row">` with static `<template><rect /></template><circle class="{{item.cls}}" />` specialized across HTML vs SVG
    //    - Non-sole top-level `<template>` sibling holding a pure Light-DOM leaf component (must NOT auto-inline into inert `<template>`)
    //    - Literal `<template>{{note}}</template>` inside HTML `<textarea>` (RCDATA, NOT an inert `<template>`)
    let ok_app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><virt-after-svg></virt-after-svg><virt-in-svg></virt-in-svg><named-spec></named-spec><sib-host></sib-host><rcdata-live></rcdata-live></body></html>",
        ),
        (
            "virt-after-svg/virt-after-svg.html",
            r##"<template><svg><template><rect /><circle /></template></svg><div id="sc"><for each="x in xs" virtual-row-size="40" virtual-scroll-root="#sc"><div key="{{x.id}}">{{x.v}}</div></for></div></template>"##,
        ),
        (
            "virt-after-svg/virt-after-svg.ts",
            "export class VirtAfterSvg {}",
        ),
        (
            "virt-in-svg/virt-in-svg.html",
            r##"<template><svg><template><foreignObject><div id="sc"><for each="x in xs" virtual-row-size="40" virtual-scroll-root="#sc"><div key="{{x.id}}">{{x.v}}</div></for></div></foreignObject></template></svg></template>"##,
        ),
        ("virt-in-svg/virt-in-svg.ts", "export class VirtInSvg {}"),
        (
            "named-spec/named-spec.html",
            r#"<template><div><for id="row" each="item in htmlItems"><template><rect /></template><circle class="{{item.cls}}" /></for></div><svg><template /><for id="row" each="item in svgItems" /></svg></template>"#,
        ),
        ("named-spec/named-spec.ts", "export class NamedSpec {}"),
        (
            "leaf-badge/leaf-badge.html",
            r#"<template><span class="{{cls}}">{{text}}</span></template>"#,
        ),
        (
            "sib-host/sib-host.html",
            r#"<div class="live">Live</div><template><leaf-badge></leaf-badge></template>"#,
        ),
        ("sib-host/sib-host.ts", "export class SibHost {}"),
        (
            "rcdata-live/rcdata-live.html",
            r#"<template><textarea><template>{{note}}</template></textarea><p>{{after}}</p></template>"#,
        ),
        ("rcdata-live/rcdata-live.ts", "export class RcdataLive {}"),
    ]);

    let ok_built = build(BuildOptions {
        app_dir: ok_app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("all valid edge cases must build cleanly");

    // `#sc` is ordinal 5 (svg=1, template=2, rect=3, circle=4, div#sc=5).
    let virt_after_json = ok_built
        .component_template_json("virt-after-svg")
        .expect("virt-after-svg meta");
    assert!(
        virt_after_json.contains(r#""sr":[5]"#),
        "expected scroll root ordinal 5 after <svg><template><rect/><circle/></template></svg>: {virt_after_json}"
    );

    // Shared named `<for id="row">` specialized into 2 distinct blocks: HTML (`ag: [[2,0,1]]`) and SVG (`ag: [[3,0,1]]`).
    let named_json = ok_built
        .component_template_json("named-spec")
        .expect("named-spec meta");
    assert!(
        named_json.contains(r#""ag":[[2,0,1]]"#) && named_json.contains(r#""ag":[[3,0,1]]"#),
        "expected separate HTML (ordinal 2) and SVG (ordinal 3) specialized blocks: {named_json}"
    );

    // `<textarea><template>{{note}}</template></textarea>` binds `note` on `<textarea>` (ordinal 1) and `after` on `<p>` (ordinal 2).
    let rc_json = ok_built
        .component_template_json("rcdata-live")
        .expect("rcdata-live meta");
    assert!(
        rc_json.contains(r#""l":[5,1,1]"#) && rc_json.contains(r#""p":["note","after"]"#),
        "expected live {{note}} inside <textarea><template>...</template></textarea>: {rc_json}"
    );
}

#[test]
fn inert_template_review_regressions_rawtext_xmp_plaintext_style_mathml_and_slot_errors() {
    // 1. Named `<for id>` with `<xmp>` specializes in BOTH HTML->SVG and SVG->HTML directions.
    let xmp_app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><xmp-h2s></xmp-h2s><xmp-s2h></xmp-s2h></body></html>",
        ),
        (
            "xmp-h2s/xmp-h2s.html",
            r#"<template><div><for id="row" each="item in htmlItems"><xmp><g></g></xmp><circle class="{{item.cls}}" /></for></div><svg><for id="row" each="item in svgItems" /></svg></template>"#,
        ),
        ("xmp-h2s/xmp-h2s.ts", "export class XmpH2S {}"),
        (
            "xmp-s2h/xmp-s2h.html",
            r#"<template><svg><for id="row" each="item in svgItems"><xmp><g></g></xmp><circle class="{{item.cls}}" /></for></svg><div><for id="row" each="item in htmlItems" /></div></template>"#,
        ),
        ("xmp-s2h/xmp-s2h.ts", "export class XmpS2H {}"),
    ]);
    let xmp_built = build(BuildOptions {
        app_dir: xmp_app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("xmp named <for> specialization must build cleanly");
    for tag in ["xmp-h2s", "xmp-s2h"] {
        let json = xmp_built.component_template_json(tag).expect(tag);
        assert!(
            json.contains(r#""ag":[[2,0,1]]"#) && json.contains(r#""ag":[[3,0,1]]"#),
            "{tag} must emit separate HTML (ordinal 2) and SVG (ordinal 3) blocks: {json}"
        );
    }

    // 2. SSR + client parity for HTML text-only `<textarea><!--note--></textarea>`, literal `<div @click>` in `<textarea>`,
    //    authored `<!--c:0-->` inside `<textarea>`, `<if>` text inside `<template><textarea>`, `<plaintext>` through EOF,
    //    `<math><mtext><textarea>x</textarea><mglyph><template><mi>{{value}}</mi></template></mglyph></mtext></math>`,
    //    and direct `<svg>` child of `<annotation-xml encoding="{{enc}}">`.
    let parity_app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><ta-parity></ta-parity><pt-eof></pt-eof><math-ctx></math-ctx></body></html>",
        ),
        (
            "ta-parity/ta-parity.html",
            r#"<template><if condition="show"><b>Shown</b></if><textarea><!--note--><!--c:0--><div @click="{literal()}"></div></textarea><template><textarea><if condition="flag">example</if></textarea></template></template>"#,
        ),
        ("ta-parity/ta-parity.ts", "export class TaParity {}"),
        (
            "pt-eof/pt-eof.html",
            r#"<template><plaintext>a</plaintext><b class="{{x}}"></b></template>"#,
        ),
        ("pt-eof/pt-eof.ts", "export class PtEof {}"),
        (
            "math-ctx/math-ctx.html",
            r#"<template><math><mtext><textarea>x</textarea><mglyph><template><mi>{{value}}</mi></template></mglyph></mtext><annotation-xml encoding="{{enc}}"><svg><template><rect class="{{rcls}}" /></template></svg></annotation-xml></math></template>"#,
        ),
        ("math-ctx/math-ctx.ts", "export class MathCtx {}"),
    ]);
    let parity_built = build(BuildOptions {
        app_dir: parity_app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("text-only parity, plaintext EOF, and MathML namespace transitions must build cleanly");

    let ta_json = parity_built
        .component_template_json("ta-parity")
        .expect("ta-parity");
    assert!(
        ta_json.contains(
            r#"<textarea><!--note--><!--c:0--><div @click=\"{literal()}\"></div></textarea>"#
        ) && ta_json.contains(r#""c":[[[[0],[0]],0,[0,0]]]"#),
        "textarea must keep comments, literal c:0, and literal @click intact without corrupting root <if> slot: {ta_json}"
    );
    let ta_ssr_raw: String = parity_built.protocol.fragments["ta-parity"]
        .fragments
        .iter()
        .filter_map(|f| match f.fragment.as_ref() {
            Some(Fragment::Raw(r)) => Some(r.value.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        ta_ssr_raw.contains(
            r#"<textarea><!--note--><!--c:0--><div @click="{literal()}"></div></textarea>"#
        ),
        "SSR must match client textarea literal content verbatim: {ta_ssr_raw}"
    );

    let pt_json = parity_built
        .component_template_json("pt-eof")
        .expect("pt-eof");
    assert!(
        pt_json.contains(r#""l":[3,1]"#) && !pt_json.contains(r#""ag":"#),
        "HTML <plaintext> must consume through EOF without creating a <b> element: {pt_json}"
    );

    let math_json = parity_built
        .component_template_json("math-ctx")
        .expect("math-ctx");
    assert!(
        math_json.contains(r#""value""#) && math_json.contains(r#""rcls""#),
        "MathML <mglyph><template> after <textarea> and direct <annotation-xml><svg><template> must stay live: {math_json}"
    );

    // 3. Literal `</template>` inside `<textarea>` inside inert `<template>` must match outer `</template>` and report `[inert-template-binding]`.
    let ta_tpl_app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><ta-tpl></ta-tpl></body></html>",
        ),
        (
            "ta-tpl/ta-tpl.html",
            r#"<template><div><template><textarea></template></textarea><span class="{{x}}"></span></template></div></template>"#,
        ),
        ("ta-tpl/ta-tpl.ts", "export class TaTpl {}"),
    ]);
    let ta_tpl_err = build(BuildOptions {
        app_dir: ta_tpl_app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect_err("binding after <textarea></template></textarea> inside inert <template> must fail");
    assert!(
        ta_tpl_err
            .chain_message()
            .contains("[inert-template-binding]"),
        "expected [inert-template-binding], got: {}",
        ta_tpl_err.chain_message()
    );

    // 4. Inert `<style>` opening-tag dynamic attributes, events, and refs must report `[inert-template-binding]`.
    for (name, style_tag) in [
        (
            "style-attr",
            r#"<style media="{{media}}">p { color: red; }</style>"#,
        ),
        (
            "style-ref",
            r#"<style w-ref="{sheet}">p { color: red; }</style>"#,
        ),
        (
            "style-ev",
            r#"<style @load="{onLoad()}">p { color: red; }</style>"#,
        ),
    ] {
        let app = write_files(&[
            (
                "index.html",
                "<!DOCTYPE html><html><body><style-inert></style-inert></body></html>",
            ),
            (
                "style-inert/style-inert.html",
                &format!("<div><template>{style_tag}</template></div>"),
            ),
            (
                "style-inert/style-inert.ts",
                "export class StyleInert { onLoad() {} }",
            ),
        ]);
        let err = build(BuildOptions {
            app_dir: app.path().to_path_buf(),
            css: CssStrategy::Link,
            dom: DomStrategy::Light,
            plugin: Some(Plugin::WebUI),
            ..BuildOptions::default()
        })
        .expect_err(&format!("{name} must fail"));
        assert!(
            err.chain_message().contains("[inert-template-binding]"),
            "{name} expected [inert-template-binding], got: {}",
            err.chain_message()
        );
    }

    // 5. Localized messages inside `<script>` / `<xmp>` report the actual element name, not `style`.
    for (tag, snippet) in [
        ("script", r#"<script>const s = "{{@msg}}";</script>"#),
        ("xmp", r#"<xmp>{{@msg}}</xmp>"#),
    ] {
        let err = webui_parser::plugin::webui::generate_compiled_template("i18n-raw", snippet)
            .expect_err(&format!("expected disallowed i18n error for <{tag}>"));
        let webui_parser::ParserError::Template(diag) = err else {
            panic!("expected Template diagnostic");
        };
        assert_eq!(diag.error_code(), Some("unsupported-message-context"));
        assert_eq!(diag.element_name(), Some(tag), "{diag}");
        assert!(
            diag.to_string().contains(&format!("<{tag}>")),
            "expected <{tag}> in diagnostic message: {diag}"
        );
    }

    // 6. Authored `<template slot="header">{{selectedId}}</template>` for `<template w-inline>` must NOT
    //    mask a real later authoring error (such as `[invalid-event-handler]`) during diagnostic recompilation.
    let slot_err_app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><slot-caller></slot-caller></body></html>",
        ),
        (
            "ui-box/ui-box.html",
            r#"<template w-inline><section><slot name="header"></slot><slot></slot></section></template>"#,
        ),
        (
            "slot-caller/slot-caller.html",
            r#"<template><ui-box><template slot="header"><span>{{selectedId}}</span></template><button @click="{bad}">Click</button></ui-box></template>"#,
        ),
        ("slot-caller/slot-caller.ts", "export class SlotCaller {}"),
    ]);
    let slot_err = build(BuildOptions {
        app_dir: slot_err_app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect_err("invalid event handler after <template slot> must fail");
    let slot_msg = slot_err.chain_message();
    assert!(
        slot_msg.contains("[invalid-event-handler]"),
        "expected [invalid-event-handler] (not masked by inert-template-binding): {slot_msg}"
    );

    // 7. Non-direct `<annotation-xml encoding="{{enc}}"><span><svg><template>` still fails with `[inert-template-binding]`.
    let nested_ann_app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><nested-ann></nested-ann></body></html>",
        ),
        (
            "nested-ann/nested-ann.html",
            r#"<template><math><annotation-xml encoding="{{enc}}"><span><svg><template><rect /></template></svg></span></annotation-xml></math></template>"#,
        ),
        ("nested-ann/nested-ann.ts", "export class NestedAnn {}"),
    ]);
    let nested_ann_err = build(BuildOptions {
        app_dir: nested_ann_app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect_err("non-direct <svg><template> inside dynamic <annotation-xml> must fail");
    assert!(
        nested_ann_err
            .chain_message()
            .contains("[inert-template-binding]"),
        "expected [inert-template-binding], got: {}",
        nested_ann_err.chain_message()
    );

    // 8. Lookalike rawtext end-tag prefixes (`</textareax>`, `</scriptx>`), HTML `<template>`
    //    scope barriers inside `<svg><foreignObject>` (`</svg>` inside `<template>`), and
    //    auto-inlining pure Light-DOM leaves containing foreign `<svg><template>`.
    let extra_app = write_files(&[
        (
            "index.html",
            "<!DOCTYPE html><html><body><raw-lookalike></raw-lookalike><svg-barrier></svg-barrier><svg-leaf-host></svg-leaf-host></body></html>",
        ),
        (
            "raw-lookalike/raw-lookalike.html",
            r#"<template><textarea>a</textareax>b</textarea><script><!-- </scriptx> -->const x=1;</script></template>"#,
        ),
        ("raw-lookalike/raw-lookalike.ts", "export class RawLookalike {}"),
        (
            "svg-barrier/svg-barrier.html",
            r#"<template><svg><foreignObject><template><svg><rect /></svg></template></foreignObject><circle class="{{ccls}}" /></svg></template>"#,
        ),
        ("svg-barrier/svg-barrier.ts", "export class SvgBarrier {}"),
        (
            "svg-leaf/svg-leaf.html",
            r#"<template><svg><template><rect class="{{cls}}" /></template></svg></template>"#,
        ),
        (
            "svg-leaf-host/svg-leaf-host.html",
            r#"<template><div class="wrap"><svg-leaf cls="{{cls}}"></svg-leaf></div></template>"#,
        ),
        ("svg-leaf-host/svg-leaf-host.ts", "export class SvgLeafHost {}"),
    ]);
    let extra_built = build(BuildOptions {
        app_dir: extra_app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("rawtext lookalikes, SVG foreignObject template barrier, and foreign-template leaf inlining must build cleanly");

    let raw_json = extra_built
        .component_template_json("raw-lookalike")
        .expect("raw-lookalike");
    assert!(
        raw_json.contains(r#"<textarea>a</textareax>b</textarea>"#)
            && raw_json.contains(r#"<script><!-- \u003C/scriptx> -->const x=1;\u003C/script>"#),
        "rawtext lookalike prefixes must not truncate client body: {raw_json}"
    );
    let raw_ssr: String = extra_built.protocol.fragments["raw-lookalike"]
        .fragments
        .iter()
        .filter_map(|f| match f.fragment.as_ref() {
            Some(Fragment::Raw(r)) => Some(r.value.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        raw_ssr.contains(r#"<textarea>a</textareax>b</textarea>"#)
            && raw_ssr.contains(r#"<script><!-- </scriptx> -->const x=1;</script>"#),
        "rawtext lookalike prefixes must not truncate SSR body: {raw_ssr}"
    );

    let barrier_json = extra_built
        .component_template_json("svg-barrier")
        .expect("svg-barrier");
    assert!(
        barrier_json.contains(r#""ccls""#) && barrier_json.contains(r#""ag":[[4,0,1]]"#),
        "svg=1, foreignObject=2, template=3 (unnumbered interior), circle=4: {barrier_json}"
    );

    // Pure Light-DOM leaf containing foreign `<svg><template>` stays auto-inlined into `<svg-leaf-host>`.
    assert!(
        !extra_built.protocol.components.contains_key("svg-leaf"),
        "foreign <svg><template> leaf should stay eligible for Light-DOM leaf inlining"
    );
    let host_json = extra_built
        .component_template_json("svg-leaf-host")
        .expect("svg-leaf-host");
    assert!(
        host_json.contains("<svg-leaf><svg><template><rect /></template></svg></svg-leaf>")
            && host_json.contains(r#""cls""#),
        "inlined foreign <svg><template> leaf must preserve live binding: {host_json}"
    );

    // 9. Follow-up regressions:
    //    - SVG `<title>` with `<if>` must NOT be misclassified as HTML RCDATA in SSR;
    //    - Foreign `<svg><plaintext>literal</plaintext><circle /></svg>` inside `<template w-inline>`
    //      must expand without consuming `</plaintext>` and `<circle />` to EOF;
    //    - `<textarea><template></textarea>` before a slotted sibling or `<slot>` must close at
    //      `</textarea>` so slot discovery and named-slot distribution stay accurate.
    let ssr_app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body><svg-title-if></svg-title-if><svg-plain-host></svg-plain-host><slot-ta-host></slot-ta-host></body></html>"#,
        ),
        (
            "svg-title-if/svg-title-if.html",
            r#"<template><svg><title><if condition="show">{{label}}</if></title></svg></template>"#,
        ),
        ("svg-title-if/svg-title-if.ts", "export class SvgTitleIf {}"),
        (
            "svg-plain-frag/svg-plain-frag.html",
            r#"<template w-inline><svg><plaintext>literal</plaintext><circle class="{{ccls}}" /></svg></template>"#,
        ),
        (
            "svg-plain-host/svg-plain-host.html",
            r#"<template><svg-plain-frag ccls="{{ccls}}"></svg-plain-frag></template>"#,
        ),
        (
            "svg-plain-host/svg-plain-host.ts",
            "export class SvgPlainHost {}",
        ),
        (
            "slot-ta-card/slot-ta-card.html",
            r#"<template w-inline><section><textarea><template></textarea><header><slot name="header"></slot></header><main><slot></slot></main></section></template>"#,
        ),
        (
            "slot-ta-host/slot-ta-host.html",
            r#"<template><slot-ta-card><textarea><template></textarea><p slot="header">Heading</p></slot-ta-card></template>"#,
        ),
        ("slot-ta-host/slot-ta-host.ts", "export class SlotTaHost {}"),
    ]);
    let ssr_built = build(BuildOptions {
        app_dir: ssr_app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("SVG <title><if>, foreign w-inline <svg><plaintext>, and <textarea><template> slot projection must build cleanly");

    let svg_title_json = ssr_built
        .component_template_json("svg-title-if")
        .expect("svg-title-if");
    assert!(
        svg_title_json.contains(r#""c":"#) && svg_title_json.contains(r#""show""#),
        "client template for <svg><title><if> must compile conditional: {svg_title_json}"
    );
    #[derive(Default)]
    struct BufWriter(String);
    impl webui::ResponseWriter for BufWriter {
        fn write(&mut self, content: &str) -> webui::HandlerResult<()> {
            self.0.push_str(content);
            Ok(())
        }
        fn end(&mut self) -> webui::HandlerResult<()> {
            Ok(())
        }
    }
    let render_with = |state: serde_json::Value| -> String {
        let protocol = webui::Protocol::from_bytes(&ssr_built.protocol_bytes).expect("protocol");
        let handler = webui::WebUIHandler::with_plugin(|| {
            Box::new(webui_handler::plugin::webui::WebUIHydrationPlugin::new())
        });
        let mut out = BufWriter::default();
        handler
            .render(
                &protocol,
                &state,
                &webui::RenderOptions::new("index.html", "/"),
                &mut out,
            )
            .expect("render");
        out.0
    };
    let hidden_html = render_with(serde_json::json!({
        "show": false,
        "label": "Secret",
        "ccls": "ok"
    }));
    let hidden_body = hidden_html.split("<script").next().unwrap_or(&hidden_html);
    assert!(
        !hidden_body.contains("<if") && !hidden_body.contains("Secret"),
        "SSR must evaluate <if> inside SVG <title> rather than emitting literal RCDATA: {hidden_body}"
    );
    assert!(
        hidden_body
            .contains("<svg-title-if><svg><title><!--wc--><!--/wc--></title></svg></svg-title-if>"),
        "SSR SVG <title> should omit falsy <if> body: {hidden_body}"
    );
    let shown_html = render_with(serde_json::json!({
        "show": true,
        "label": "Chart",
        "ccls": "ok"
    }));
    let shown_body = shown_html.split("<script").next().unwrap_or(&shown_html);
    assert!(
        shown_body.contains(
            "<svg-title-if><svg><title><!--wc-->Chart<!--/wc--></title></svg></svg-title-if>"
        ),
        "SSR SVG <title> should render truthy <if> body: {shown_body}"
    );
    assert!(
        shown_body.contains("<svg><plaintext>literal</plaintext><circle class=\"ok\"/>"),
        "foreign <svg><plaintext> in w-inline fragment must expand without EOF consumption: {shown_body}"
    );
    assert!(
        shown_body.contains("<header><p>Heading</p></header><main><textarea><template></textarea></main>"),
        "slot discovery and named-slot distribution must see elements after <textarea><template></textarea>: {shown_body}"
    );

    // 10. Pass-5 regressions:
    //     - Foreign `<svg><![CDATA[<foreignObject><template>]]><circle /></svg>` must skip CDATA atomically;
    //     - Foreign `<svg><input><template><rect /></template></input><circle /></svg>` must preserve
    //       paired subtree markup in SSR and element numbering in client templates;
    //     - `<math><annotation-xml encoding="{{enc}}"><svg><foreignObject><template><span>Static</span></template><div class="{{cls}}" w-ref="{after}"></div></foreignObject></svg></annotation-xml></math>`
    //       must preserve the guaranteed direct-child SVG transition so `<div ...>` stays at ordinal 6;
    //     - `<template w-inline><plaintext>literal</plaintext></template>` must expand cleanly.
    let p5_app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body><svg-cdata></svg-cdata><svg-input></svg-input><math-dyn-svg></math-dyn-svg><plain-inline-host></plain-inline-host></body></html>"#,
        ),
        (
            "svg-cdata/svg-cdata.html",
            r#"<template><svg><![CDATA[<foreignObject><template>]]><circle class="{{ccls}}" /></svg></template>"#,
        ),
        ("svg-cdata/svg-cdata.ts", "export class SvgCdata {}"),
        (
            "svg-input/svg-input.html",
            r#"<template><svg><input><template><rect class="{{rcls}}" /></template></input><circle class="{{ccls}}" /></svg></template>"#,
        ),
        ("svg-input/svg-input.ts", "export class SvgInput {}"),
        (
            "math-dyn-svg/math-dyn-svg.html",
            r#"<template><math><annotation-xml encoding="{{enc}}"><svg><foreignObject><template><span>Static</span></template><div class="{{cls}}" w-ref="{after}"></div></foreignObject></svg></annotation-xml></math></template>"#,
        ),
        ("math-dyn-svg/math-dyn-svg.ts", "export class MathDynSvg {}"),
        (
            "plain-inline/plain-inline.html",
            r#"<template w-inline><plaintext>literal</plaintext></template>"#,
        ),
        (
            "plain-inline-host/plain-inline-host.html",
            r#"<template><div><plain-inline></plain-inline></div></template>"#,
        ),
        (
            "plain-inline-host/plain-inline-host.ts",
            "export class PlainInlineHost {}",
        ),
    ]);
    let p5_built = build(BuildOptions {
        app_dir: p5_app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("foreign CDATA, foreign <svg><input>, dynamic annotation-xml SVG transition, and HTML plaintext w-inline fragment must build cleanly");

    let svg_cdata_json = p5_built
        .component_template_json("svg-cdata")
        .expect("svg-cdata");
    assert!(
        svg_cdata_json.contains(r#""ag":[[2,0,1]]"#),
        "svg=1, circle=2 after opaque CDATA: {svg_cdata_json}"
    );
    let svg_input_json = p5_built
        .component_template_json("svg-input")
        .expect("svg-input");
    assert!(
        svg_input_json.contains(r#""ag":[[4,0,1],[5,1,1]]"#),
        "foreign <svg><input> must keep paired subtree: svg=1, input=2, template=3, rect=4, circle=5: {svg_input_json}"
    );
    let math_dyn_json = p5_built
        .component_template_json("math-dyn-svg")
        .expect("math-dyn-svg");
    assert!(
        math_dyn_json.contains(r#""ag":[[2,0,1],[6,1,1]]"#)
            && math_dyn_json.contains(r#""rf":[["after",6]]"#),
        "dynamic <annotation-xml> direct <svg> must preserve HTML <template> inertness: math=1, annotation-xml=2, svg=3, foreignObject=4, template=5, div=6: {math_dyn_json}"
    );
    let p5_protocol = webui::Protocol::from_bytes(&p5_built.protocol_bytes).expect("p5 protocol");
    let p5_handler = webui::WebUIHandler::with_plugin(|| {
        Box::new(webui_handler::plugin::webui::WebUIHydrationPlugin::new())
    });
    let mut p5_out = BufWriter::default();
    p5_handler
        .render(
            &p5_protocol,
            &serde_json::json!({ "ccls": "ok", "rcls": "r", "enc": "text/html", "cls": "d" }),
            &webui::RenderOptions::new("index.html", "/"),
            &mut p5_out,
        )
        .expect("render p5");
    let p5_body = p5_out.0.split("<script").next().unwrap_or(&p5_out.0);
    assert!(
        p5_body.contains("<svg><![CDATA[<foreignObject><template>]]><circle class=\"ok\"/></svg>"),
        "SSR must preserve foreign CDATA and trailing circle: {p5_body}"
    );
    assert!(
        p5_body.contains("<svg><input><template><rect class=\"r\"/></template></input><circle class=\"ok\"/></svg>"),
        "SSR must retain paired foreign <svg><input> subtree: {p5_body}"
    );
    assert!(
        p5_body.contains(
            "<plain-inline-host><div><plaintext>literal</plaintext></div></plain-inline-host>"
        ),
        "SSR must expand HTML <plaintext> inside <template w-inline>: {p5_body}"
    );

    // 11. Pass-6 SSR-vs-client directive body-bounds parity:
    //     Literal `</if>` / `</for>` inside HTML rawtext/RCDATA, nested `<template>`,
    //     or foreign `<![CDATA[...]]>` must not truncate client `<if>`/`<for>` blocks.
    let dir_app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body><if-raw-end></if-raw-end><for-raw-end></for-raw-end><if-tpl-end></if-tpl-end><svg-if-cdata></svg-if-cdata></body></html>"#,
        ),
        (
            "if-raw-end/if-raw-end.html",
            r#"<template><if condition="show"><textarea>literal </if></textarea><p>Shown</p></if></template>"#,
        ),
        ("if-raw-end/if-raw-end.ts", "export class IfRawEnd {}"),
        (
            "for-raw-end/for-raw-end.html",
            r#"<template><for each="item in items" key="{{item.id}}"><textarea>literal </for></textarea><p>{{item.name}}</p></for></template>"#,
        ),
        ("for-raw-end/for-raw-end.ts", "export class ForRawEnd {}"),
        (
            "if-tpl-end/if-tpl-end.html",
            r#"<template><if condition="show"><template><textarea>literal </if></textarea></template><p>AfterTpl</p></if></template>"#,
        ),
        ("if-tpl-end/if-tpl-end.ts", "export class IfTplEnd {}"),
        (
            "svg-if-cdata/svg-if-cdata.html",
            r#"<template><svg><if condition="show"><![CDATA[</if>]]><circle class="{{ccls}}" /></if></svg></template>"#,
        ),
        ("svg-if-cdata/svg-if-cdata.ts", "export class SvgIfCdata {}"),
    ]);
    let dir_built = build(BuildOptions {
        app_dir: dir_app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect(
        "directives containing literal closing tags in rawtext/template/CDATA must build cleanly",
    );

    let if_raw_json = dir_built
        .component_template_json("if-raw-end")
        .expect("if-raw-end");
    let if_raw_val: serde_json::Value = serde_json::from_str(if_raw_json).expect("if-raw-end json");
    assert_eq!(
        if_raw_val["h"], "",
        "outer section must not leak </textarea><p>Shown</p></if>: {if_raw_json}"
    );
    assert_eq!(
        if_raw_val["b"][0]["h"], "<textarea>literal </if></textarea><p>Shown</p>",
        "conditional block must contain both textarea and trailing paragraph: {if_raw_json}"
    );

    let for_raw_json = dir_built
        .component_template_json("for-raw-end")
        .expect("for-raw-end");
    let for_raw_val: serde_json::Value =
        serde_json::from_str(for_raw_json).expect("for-raw-end json");
    assert_eq!(
        for_raw_val["h"], "",
        "outer section must not leak </textarea><p></p></for>: {for_raw_json}"
    );
    assert_eq!(
        for_raw_val["b"][0]["h"], "<textarea>literal </for></textarea><p></p>",
        "repeat block must contain both textarea and item paragraph: {for_raw_json}"
    );

    let if_tpl_json = dir_built
        .component_template_json("if-tpl-end")
        .expect("if-tpl-end");
    let if_tpl_val: serde_json::Value = serde_json::from_str(if_tpl_json).expect("if-tpl-end json");
    assert_eq!(
        if_tpl_val["h"], "",
        "outer section must not leak after nested <template>: {if_tpl_json}"
    );
    assert_eq!(
        if_tpl_val["b"][0]["h"],
        "<template><textarea>literal </if></textarea></template><p>AfterTpl</p>",
        "conditional block must keep nested <template> and trailing paragraph: {if_tpl_json}"
    );

    let svg_cdata_if_json = dir_built
        .component_template_json("svg-if-cdata")
        .expect("svg-if-cdata");
    let svg_cdata_if_val: serde_json::Value =
        serde_json::from_str(svg_cdata_if_json).expect("svg-if-cdata json");
    assert_eq!(
        svg_cdata_if_val["h"], "<svg></svg>",
        "outer <svg> must not leak trailing <circle> outside <if>: {svg_cdata_if_json}"
    );
    assert!(
        svg_cdata_if_val["b"][0]["h"]
            .as_str()
            .is_some_and(|h| h.contains("<![CDATA[</if>]]><circle")),
        "SVG conditional block must preserve CDATA and circle: {svg_cdata_if_json}"
    );

    let dir_protocol =
        webui::Protocol::from_bytes(&dir_built.protocol_bytes).expect("dir protocol");
    let dir_handler = webui::WebUIHandler::with_plugin(|| {
        Box::new(webui_handler::plugin::webui::WebUIHydrationPlugin::new())
    });
    let mut dir_hidden = BufWriter::default();
    dir_handler
        .render(
            &dir_protocol,
            &serde_json::json!({ "show": false, "items": [], "ccls": "ok" }),
            &webui::RenderOptions::new("index.html", "/"),
            &mut dir_hidden,
        )
        .expect("render dir hidden");
    let dir_hidden_body = dir_hidden
        .0
        .split("<script")
        .next()
        .unwrap_or(&dir_hidden.0);
    assert!(
        !dir_hidden_body.contains("Shown")
            && !dir_hidden_body.contains("AfterTpl")
            && !dir_hidden_body.contains("<circle"),
        "SSR must omit all conditional/repeat bodies when falsy/empty: {dir_hidden_body}"
    );
    let mut dir_shown = BufWriter::default();
    dir_handler
        .render(
            &dir_protocol,
            &serde_json::json!({
                "show": true,
                "items": [{ "id": 1, "name": "Alpha" }],
                "ccls": "ok"
            }),
            &webui::RenderOptions::new("index.html", "/"),
            &mut dir_shown,
        )
        .expect("render dir shown");
    let dir_shown_body = dir_shown.0.split("<script").next().unwrap_or(&dir_shown.0);
    assert!(
        dir_shown_body.contains("<textarea>literal </if></textarea><p>Shown</p>")
            && dir_shown_body.contains("<textarea>literal </for></textarea><p>Alpha</p>")
            && dir_shown_body
                .contains("<template><textarea>literal </if></textarea></template><p>AfterTpl</p>")
            && dir_shown_body.contains("<![CDATA[</if>]]><circle class=\"ok\"/>"),
        "SSR must match client conditional/repeat block bodies: {dir_shown_body}"
    );

    // Duplicate-key check must also skip rawtext `</if>` inside `<for key=...>`
    let dup_key_app = write_files(&[
        (
            "index.html",
            r#"<!DOCTYPE html><html><body><dup-key-raw></dup-key-raw></body></html>"#,
        ),
        (
            "dup-key-raw/dup-key-raw.html",
            r#"<template><for each="item in items" key="{{item.id}}"><if condition="item.ok"><textarea>literal </if></textarea><div key="{{item.id}}">{{item.name}}</div></if></for></template>"#,
        ),
        ("dup-key-raw/dup-key-raw.ts", "export class DupKeyRaw {}"),
    ]);
    let dup_err = build(BuildOptions {
        app_dir: dup_key_app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect_err(
        "duplicate key after <textarea>literal </if></textarea> inside <if> must be rejected",
    );
    assert!(
        dup_err.chain_message().contains("[invalid-for-key]"),
        "expected [invalid-for-key] diagnostic, got: {}",
        dup_err.chain_message()
    );
}
