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
    let out = emit_js_client(&result.protocol, &templates, &JsClientOptions::default()).unwrap();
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
        bench_code.contains("_o.id"),
        "expected monomorphic _o.id access:\n{bench_code}"
    );
    assert!(bench_code.contains("_o.label"));
    assert!(bench_code.contains("_o.selected"));
    assert!(bench_code.contains("_r(h,\"headerText\")"));
    assert!(leaf_code.contains("_r(h,\"value\")"));
    assert!(
        !leaf_code.contains("\"headerText\""),
        "deep-leaf module must not contain bench-app code"
    );

    // Unrolled DOM slot walks
    assert!(
        bench_code.contains(".firstElementChild") && bench_code.contains(".nextElementSibling"),
        "expected unrolled firstElementChild/nextElementSibling walks"
    );

    // Compiled reactive switch(k) dispatch
    assert!(bench_code.contains("switch(k)"));
    assert!(bench_code.contains("case \"rows\":"));
    assert!(bench_code.contains("_forF("));
    assert!(bench_code.contains("_forG("));

    // Split ES module exports
    assert!(shared_code.contains("export const buildId="));
    assert!(entry_code.contains("./components/bench-app.client.mjs"));
    assert!(entry_code.contains("./components/deep-leaf.client.mjs"));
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
    let style_mod = out
        .file("aot/styles/todo-box.client.mjs")
        .expect("todo-box style module");

    assert!(code.contains("from \"./custom-aot.js\""));
    assert!(decl.contains("from \"./custom-aot.js\";"));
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
        code.contains("export const componentStyles={version:1,strategy:cssStrategy"),
        "expected per-component compiled componentStyles catalog:\n{code}"
    );
    assert!(
        style_mod.contains("color: blue") || style_mod.contains("color:blue"),
        "expected split style module:\n{style_mod}"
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
        lazy_chunk.content.contains("_rlz(")
            && lazy_chunk
                .content
                .contains("../components/lazy-child.client.mjs"),
        "lazy chunk must register its block and child component deps:\n{}",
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
        virt_mod.contains("\"rs\":32") && virt_mod.contains(".vp="),
        "expected compiled virtualizer plan attached to repeat:\n{virt_mod}"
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
    assert!(stream_entry.contains("./components/live-box.client.mjs"));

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
        nested_a_code.contains("_els(_r)"),
        "nested <a> must fall back to document-order _els(_r) walk, got:\n{nested_a_code}"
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
    assert!(ref_leaf_code.contains("_rf("));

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
        lazy_index.contains("_rls(lazyRegionScripts)"),
        "aot/lazy.client.mjs must auto-register lazy scripts via _rls:\n{lazy_index}"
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
        mixed_lazy.contains("_rls(lazyRegionScripts)")
            && mixed_lazy.contains("feed-panel/feed-panel.ts"),
        "entry <if lazy> scripts must still be emitted alongside componentAssetRoots:\n{mixed_lazy}"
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

    // Startup entry MUST import only app-shell — never home-page, admin-page, or shared-pill!
    assert!(entry.contains("./components/app-shell.client.mjs"));
    assert!(!entry.contains("home-page"));
    assert!(!entry.contains("admin-page"));
    assert!(!entry.contains("shared-pill"));

    // Route modules import ONLY their own route components and never leak each other.
    assert!(home_route.contains("../components/home-page.client.mjs"));
    assert!(home_route.contains("../components/shared-pill.client.mjs"));
    assert!(!home_route.contains("admin-page"));

    assert!(admin_route.contains("../components/admin-page.client.mjs"));
    assert!(admin_route.contains("../components/shared-pill.client.mjs"));
    assert!(!admin_route.contains("home-page"));

    // Style modules are split per resource so app-shell never imports admin-page's CSS.
    let shell_mod = out
        .file("aot/components/app-shell.client.mjs")
        .expect("app-shell module");
    assert!(shell_mod.contains("../styles/app-shell.client.mjs"));
    assert!(!shell_mod.contains("admin-page"));

    // Dynamic import() loader map covers both routes in declaration order via hierarchical _matchLoaders.
    assert!(routes_idx.contains("()=>import(\"./routes/index.client.mjs\")"));
    assert!(routes_idx.contains("()=>import(\"./routes/admin.client.mjs\")"));
    assert!(routes_idx.contains("\"/\":_l[0]"));
    assert!(routes_idx.contains("\"/admin\":_l[1]"));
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

    // Server-exact path joining: `./profile` -> `/account/profile`, absolute `/settings` -> `/settings`
    assert!(routes_idx.contains("\"/account/profile\":"));
    assert!(routes_idx.contains("\"/settings\":"));
    assert!(!routes_idx.contains("\"/account/settings\":"));
    assert!(!routes_idx.contains("\"/account/./profile\":"));

    // Dynamic route pattern emits segment matcher `_matchLoaders(p)`
    assert!(routes_idx.contains("\"/users/:id\":"));
    assert!(routes_idx.contains("_matchLoaders(p)"));

    // Child route `/account/profile` carries ancestor `account-shell` closure without sibling `settings-view`
    let profile_route = out
        .file("aot/routes/account-profile.client.mjs")
        .expect("account-profile route module");
    assert!(profile_route.contains("../components/account-shell.client.mjs"));
    assert!(profile_route.contains("../components/profile-view.client.mjs"));
    assert!(!profile_route.contains("settings-view"));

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
    use webui_protocol::{
        web_ui_fragment::Fragment, FragmentList, WebUIFragment, WebUIFragmentRoute, WebUIProtocol,
    };
    let mut cyc = WebUIProtocol::default();
    cyc.fragments.insert(
        "index.html".to_owned(),
        FragmentList {
            fragments: vec![WebUIFragment {
                fragment: Some(Fragment::Route(WebUIFragmentRoute {
                    path: "next".to_owned(),
                    fragment_id: "loop-frag".to_owned(),
                    ..Default::default()
                })),
            }],
            ..Default::default()
        },
    );
    cyc.fragments.insert(
        "loop-frag".to_owned(),
        FragmentList {
            fragments: vec![WebUIFragment {
                fragment: Some(Fragment::Route(WebUIFragmentRoute {
                    path: "next".to_owned(),
                    fragment_id: "loop-frag".to_owned(),
                    ..Default::default()
                })),
            }],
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
    assert!(reused_routes.contains("[\"/a\",0,_l[0],[[1]]]"));
    assert!(reused_routes.contains("[\"b\",1,_l[1],[]]"));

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
        entry_lazy_js.contains("./components/lazy-card.client.mjs"),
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
        dialog_mod.contains("../styles/asset-dialog.client.mjs"),
        "asset-dialog must reference its own per-component style module, not a stale chunk:\n{dialog_mod}"
    );
    assert!(
        dialog_mod.contains("../styles/asset-detail.client.mjs"),
        "asset-dialog must reference its child per-component style module:\n{dialog_mod}"
    );
    assert!(
        !dialog_mod.contains("../styles/chunk-"),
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

    // 1. 4-key `<if condition="a || b || c || d">` emits `_cond` ONCE in unified `_p`, not 5×.
    assert_eq!(
        home.matches("\"home-view::lazy:@0\"").count(),
        // 1 in _y0_r (_hc), 1 in _p0_r (_cond), 1 in _b0_r.lz, 2 in _rll (loader + meta)
        5,
        "expected unified single-copy _cond for 4-key <if>:\n{home}"
    );
    assert_eq!(
        home.matches("_cond(h,v,0,").count(),
        2,
        "expected 1 _cond for root 4-key <if> and 1 _cond for nested item.active <if>:\n{home}"
    );

    // 2. Static `<if>` branch uses shared `_stb(...)` descriptor instead of 3 closures.
    assert!(
        home.contains("_stb(_h0_"),
        "expected shared _stb static-block descriptor:\n{home}"
    );

    // 3. `<for>` block deduplicates 4 attributes on the same `<div>` into 1 `v.t[]` element slot
    //    and hoists `_sv` + emits dotted `_hs(h,s,"item.name")` (no `["item","name"]` array literal).
    assert!(
        home.contains("const _sv=s&&s.v!=null&&typeof s.v===\"object\"?s.v:void 0;"),
        "expected hoisted _sv object guard:\n{home}"
    );
    assert!(
        home.contains("_sv?.name") && !home.contains("[\"item\",\"name\"]"),
        "expected _sv?.name and dotted _hs path literal:\n{home}"
    );
    // 1 text slot + 1 deduplicated attr target slot = tc == 2 (not 1 + 4 = 5).
    assert!(
        home.contains("_vw(_r,s,pr,2,1,0,"),
        "expected deduplicated tc=2 (1 text + 1 unique attr element):\n{home}"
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
        if file.path.starts_with("aot/styles/") && file.path.ends_with(".client.mjs") {
            assert!(
                !file.content.contains("\"tile-grid.css\"")
                    && !file.content.contains("\"suggestion-card.css\""),
                "style module {} must never reference a pruned standalone .css href:\n{}",
                file.path,
                file.content
            );
        }
    }

    let tile_mod = client
        .file("aot/components/tile-grid.client.mjs")
        .expect("tile-grid module");
    let card_mod = client
        .file("aot/components/suggestion-card.client.mjs")
        .expect("suggestion-card module");
    assert!(
        tile_mod.contains("../styles/_chunk-") && card_mod.contains("../styles/_chunk-"),
        "bundled member components must import their merged chunk style module:\ntile={tile_mod}\ncard={card_mod}"
    );
    // Also verify shared `_w0_r` event wiring and hoisted `rk&&!_hs` guard on `tile-grid`.
    assert!(
        tile_mod.contains("function _w0_r(") && tile_mod.matches("_ev(").count() == 3,
        "expected shared _w0_r wiring emitted once instead of duplicated in _m and _y:\n{tile_mod}"
    );
    assert!(
        tile_mod.contains("if(rk&&!_hs(h,s,\"label\"))break;")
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
