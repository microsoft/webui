// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![allow(clippy::disallowed_methods)]

use std::fs;
use tempfile::TempDir;
use webui::{
    build, emit_js_client, emit_js_client_declaration, emit_js_client_from_protobuf, BuildOptions,
    CssStrategy, DomStrategy, JsClientOptions, Plugin,
};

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

    let code = emit_js_client(&result.protocol, &JsClientOptions::default()).unwrap();
    let code_from_bytes =
        emit_js_client_from_protobuf(&result.protocol_bytes, &JsClientOptions::default()).unwrap();
    assert_eq!(
        code, code_from_bytes,
        "in-memory and protobuf codegen must be byte-identical"
    );

    // Zero eval / new Function
    assert!(
        !code.contains("eval("),
        "generated client code must not use eval"
    );
    assert!(
        !code.contains("new Function"),
        "generated client code must not use new Function"
    );

    // Monomorphic item.prop and host.prop access
    assert!(
        code.contains("_o.id"),
        "expected monomorphic _o.id access:\n{code}"
    );
    assert!(
        code.contains("_o.label"),
        "expected monomorphic _o.label access"
    );
    assert!(
        code.contains("_o.selected"),
        "expected monomorphic _o.selected access"
    );
    assert!(
        code.contains("h.headerText"),
        "expected monomorphic h.headerText access"
    );
    assert!(
        code.contains("h.value"),
        "expected monomorphic h.value access"
    );

    // Unrolled DOM slot walks
    assert!(
        code.contains(".firstElementChild") && code.contains(".nextElementSibling"),
        "expected unrolled firstElementChild/nextElementSibling walks"
    );

    // Compiled reactive switch(k) dispatch
    assert!(
        code.contains("switch(k)"),
        "expected compiled switch(k) reactive patcher"
    );
    assert!(
        code.contains("case \"rows\":"),
        "expected rows case in switch(k)"
    );
    assert!(
        code.contains("_forF("),
        "expected fast leaf row reconciler _forF for keyed rows"
    );
    assert!(
        code.contains("_forG("),
        "expected general reconciler _forG for recursive deepNodes"
    );

    // Static ES module exports
    assert!(code.contains("export const buildId="));
    assert!(code.contains("export const templates={"));
    assert!(code.contains("export function registerAotClient()"));

    let decl = emit_js_client_declaration(&JsClientOptions::default());
    assert!(decl.contains("export function registerAotClient(): void;"));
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

    let code = emit_js_client(
        &result.protocol,
        &JsClientOptions {
            runtime_specifier: "./custom-aot.js".to_owned(),
        },
    )
    .unwrap();

    assert!(code.contains("from \"./custom-aot.js\""));
    assert!(code.contains("_ev("), "expected event wiring");
    assert!(
        code.contains("_sp("),
        "expected native form property patching"
    );
    assert!(code.contains("_raw("), "expected raw HTML patching");
    assert!(code.contains("h.inputEl="), "expected w-ref assignment");
    assert!(
        code.contains("\"delegatesFocus\":true"),
        "expected ShadowRootInit options"
    );
    assert!(
        code.contains("export const componentStyles={version:1,strategy:\"style\""),
        "expected compiled componentStyles catalog:\n{code}"
    );
}

#[test]
fn rejects_unsupported_lazy_and_virtual_features_explicitly() {
    let lazy_app = write_files(&[
        ("index.html", "<lazy-host></lazy-host>"),
        (
            "lazy-host.html",
            r#"<template><if condition="open" lazy><p>Deferred</p></if></template>"#,
        ),
        ("lazy-host.ts", "export class LazyHost {}"),
    ]);
    let lazy_built = build(BuildOptions {
        app_dir: lazy_app.path().to_path_buf(),
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .unwrap();
    let err = emit_js_client(&lazy_built.protocol, &JsClientOptions::default()).unwrap_err();
    assert!(
        err.to_string().contains("lazy <if>"),
        "expected actionable lazy error, got: {err}"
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
    let err = emit_js_client(&fast_built.protocol, &JsClientOptions::default()).unwrap_err();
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

    let code = emit_js_client(&built.protocol, &JsClientOptions::default()).unwrap();
    assert!(
        code.contains("€ — 日本語"),
        "multi-byte UTF-8 must not be corrupted:\n{code}"
    );
    assert!(
        code.contains("a>\\n<b"),
        "quoted attribute containing >\\n< must be preserved:\n{code}"
    );
    assert!(
        code.contains("\"sub-badge\":["),
        "bundled CSS must keep closure for member component:\n{code}"
    );

    // Malformed protocol with out-of-bounds block_index must return Err, never panic.
    let mut bad_proto = built.protocol.clone();
    if let Some(comp) = bad_proto.components.get_mut("price-list") {
        comp.template_json =
            r#"{"v":8,"h":"<div></div>","l":[3,1],"c":[[[[0],[0]],99,[1,0]]],"p":["x"]}"#
                .to_owned();
    }
    let err = emit_js_client(&bad_proto, &JsClientOptions::default()).unwrap_err();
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
    let code = emit_js_client(&built.protocol, &JsClientOptions::default()).unwrap();
    assert!(
        !code.contains("}}})()"),
        "shared-node condition IIFE must not have an extra closing brace:\n{code}"
    );
    assert!(code.contains("_reg(templates,componentStyles,buildId)"));

    // Explicit shared-node DAG condition plan (both branches of node 2 jump to node 0)
    // must emit syntactically balanced IIFE (`}})()`, never `}}})()`).
    let mut dag_proto = built.protocol.clone();
    if let Some(comp) = dag_proto.components.get_mut("cond-box") {
        comp.template_json = r#"{"v":8,"h":"<div></div>","l":[3,1],"c":[[[[0,2,true,-2,-1,0,1,true,0,-1,0,0,true,0,1],[0,1,2]],0,[1,0]]],"p":["a","b","c"],"b":[{"h":"<span></span>","l":[3,0]}]}"#.to_owned();
    }
    let dag_code = emit_js_client(&dag_proto, &JsClientOptions::default()).unwrap();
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

    // Streaming protocol must be rejected with actionable help.
    let stream_app = write_files(&[(
        "index.html",
        r#"<!DOCTYPE html><html><body><boundary name="s"><p>{{x}}</p></boundary></body></html>"#,
    )]);
    let stream_built = build(BuildOptions {
        app_dir: stream_app.path().to_path_buf(),
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .unwrap();
    let stream_err =
        emit_js_client(&stream_built.protocol, &JsClientOptions::default()).unwrap_err();
    assert!(stream_err.to_string().contains("streaming"));
    assert!(stream_err.to_string().contains("help:"));

    // Nonzero work_policy (`w-hydrate="lazy"`) must be rejected with actionable help.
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
    let wp_err = emit_js_client(&wp_built.protocol, &JsClientOptions::default()).unwrap_err();
    assert!(wp_err.to_string().contains("work policy"));
    assert!(wp_err.to_string().contains("help:"));

    // Malformed `dp` direct slot out of bounds must return Err, never panic.
    let mut bad_dp = built.protocol.clone();
    if let Some(comp) = bad_dp.components.get_mut("cond-box") {
        comp.template_json =
            r#"{"v":8,"h":"<div></div>","l":[3,1],"tx":[[[1,0],[0]]],"p":["x"],"dp":{"x":[1]}}"#
                .to_owned();
    }
    let dp_err = emit_js_client(&bad_dp, &JsClientOptions::default()).unwrap_err();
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
    let nested_a_out =
        emit_js_client(&nested_a_built.protocol, &JsClientOptions::default()).expect("emit");
    assert!(
        nested_a_out.contains("_els(_r)"),
        "nested <a> must fall back to document-order _els(_r) walk, got:\n{nested_a_out}"
    );

    // Custom runtime_specifier must flow into emit_js_client_declaration.
    let custom_decl = emit_js_client_declaration(&JsClientOptions {
        runtime_specifier: "./vendor/aot-rt.js".to_owned(),
    });
    assert!(
        custom_decl.contains("from \"./vendor/aot-rt.js\";"),
        "declaration must honor custom runtime_specifier, got:\n{custom_decl}"
    );

    // Out-of-range element ordinals against supplied layout must be rejected before emission.
    let mut bad_ord = built.protocol.clone();
    if let Some(comp) = bad_ord.components.get_mut("cond-box") {
        comp.template_json =
            r#"{"v":8,"h":"<div></div>","l":[3,1],"tx":[[[9,0],[0]]],"p":["x"]}"#.to_owned();
    }
    let ord_err = emit_js_client(&bad_ord, &JsClientOptions::default()).unwrap_err();
    assert!(ord_err.to_string().contains("element ordinal"));

    // Overflowing slot order (`usize::MAX` / `>= RAW_MARKER_BOUNDARY_BASE`) must be rejected.
    let mut bad_order = built.protocol.clone();
    if let Some(comp) = bad_order.components.get_mut("cond-box") {
        comp.template_json =
            r#"{"v":8,"h":"<div></div>","l":[3,1],"tx":[[[1,0,1073741824],[0]]],"p":["x"]}"#
                .to_owned();
    }
    let order_err = emit_js_client(&bad_order, &JsClientOptions::default()).unwrap_err();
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
    let ref_leaf_out =
        emit_js_client(&ref_leaf_built.protocol, &JsClientOptions::default()).expect("emit");
    assert!(
        !ref_leaf_out.contains("const _rf="),
        "ref-tracking array must not shadow imported `_rf` leaf repeat constructor:\n{ref_leaf_out}"
    );
    assert!(ref_leaf_out.contains("_rf("));

    // Self-referential conditional-only block cycle must be rejected before emission.
    let mut cyclic_cond = built.protocol.clone();
    if let Some(comp) = cyclic_cond.components.get_mut("cond-box") {
        comp.template_json = r#"{"v":8,"h":"<div></div>","l":[3,1],"c":[[[[0],[0]],0,[1,0]]],"p":["x"],"b":[{"h":"<span></span>","l":[3,1],"c":[[[[0],[0]],0,[1,0]]]}]}"#.to_owned();
    }
    let cyc_err = emit_js_client(&cyclic_cond, &JsClientOptions::default()).unwrap_err();
    assert!(cyc_err.to_string().contains("cyclic conditional"));

    // Malformed `wp` values must return InvalidProtocol instead of silently becoming None.
    for bad_wp in [r#""2""#, "1.5", "-1", "null", "300"] {
        let mut bad_wp_proto = built.protocol.clone();
        if let Some(comp) = bad_wp_proto.components.get_mut("cond-box") {
            comp.template_json = format!(r#"{{"v":8,"h":"<div></div>","l":[3,1],"wp":{bad_wp}}}"#);
        }
        let err = emit_js_client(&bad_wp_proto, &JsClientOptions::default()).unwrap_err();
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
    let raw_style_out =
        emit_js_client(&raw_style_built.protocol, &JsClientOptions::default()).expect("emit");
    assert!(
        raw_style_out.contains("parentNode==="),
        "raw SSR ranges must match by parentNode so <style> doesn't steal <div>'s range:\n{raw_style_out}"
    );

    // Recursive block entered with two conflicting repeat item variable names must terminate.
    let mut conflict_rec = built.protocol.clone();
    if let Some(comp) = conflict_rec.components.get_mut("cond-box") {
        comp.template_json = r#"{"v":8,"h":"<div></div>","l":[3,1],"r":[[0,"a",0,[1,0]],[0,"b",0,[1,0]]],"p":["xs"],"b":[{"h":"<span></span>","l":[3,1],"r":[[0,"a",0,[1,0]]]}]}"#.to_owned();
    }
    let conflict_out =
        emit_js_client(&conflict_rec, &JsClientOptions::default()).expect("conflict rec emit");
    assert!(conflict_out.contains("templates"));

    // Out-of-range 32-bit layout shape and incomplete layout trees must return InvalidProtocol.
    for bad_l in ["[2147483648,0]", "[5,0]"] {
        let mut bad_l_proto = built.protocol.clone();
        if let Some(comp) = bad_l_proto.components.get_mut("cond-box") {
            comp.template_json = format!(r#"{{"v":8,"h":"<div></div>","l":{bad_l}}}"#);
        }
        let err = emit_js_client(&bad_l_proto, &JsClientOptions::default()).unwrap_err();
        assert!(
            err.to_string().contains("SSR layout"),
            "expected invalid SSR layout error for {bad_l}, got: {err}"
        );
    }
}
