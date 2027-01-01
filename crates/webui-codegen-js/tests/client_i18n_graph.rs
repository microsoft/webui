// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Client module graph i18n scope emission tests:
//! - Eager closure collection for entry and standalone component assets (`.mjs` + `.d.mts`)
//! - Zero startup i18n tax when entry/app is unlocalized
//! - Route loader `_ip([...])` parallel wiring, cached-route reacquisition, and pending/error boundaries
//! - Lazy loader scope metadata, shared owner blocks, eager sub-blocks, and nested lazy

use std::collections::HashMap;

use webui_codegen_js::{
    emit_client, JsClientOptions, AOT_ENTRY_MODULE_PATH, AOT_ROUTES_MODULE_PATH,
};
use webui_protocol::{
    web_ui_fragment::Fragment, ClientFragmentData, ComponentData, FragmentList, WebUIFragment,
    WebUIFragmentComponent, WebUIFragmentIf, WebUIFragmentRoute, WebUIProtocol,
};

fn static_msg_meta(key: &str) -> String {
    format!(r#"{{"v":8,"h":"<p>&#x200b;</p>","il":[[0,0,[{{"m":{{"key":"{key}","args":[]}}}}]]]}}"#)
}

fn plain_meta(html: &str) -> String {
    format!(r#"{{"v":8,"h":"{html}"}}"#)
}

fn comp_data(ssr_only_html: bool, inert_ssr_only: bool) -> ComponentData {
    ComponentData {
        has_client_template: !inert_ssr_only,
        ssr_only_html,
        inert_ssr_only,
        ..ComponentData::default()
    }
}

fn frag_component(tag: &str) -> WebUIFragment {
    WebUIFragment {
        fragment: Some(Fragment::Component(WebUIFragmentComponent {
            fragment_id: tag.to_owned(),
            ..WebUIFragmentComponent::default()
        })),
    }
}

fn frag_list(fragments: Vec<WebUIFragment>) -> FragmentList {
    FragmentList {
        fragments,
        ..FragmentList::default()
    }
}

fn frag_route(path: &str, comp: &str, pending: &str, error: &str) -> WebUIFragment {
    WebUIFragment {
        fragment: Some(Fragment::Route(Box::new(WebUIFragmentRoute {
            path: path.to_owned(),
            fragment_id: comp.to_owned(),
            pending_component: pending.to_owned(),
            error_component: error.to_owned(),
            ..WebUIFragmentRoute::default()
        }))),
    }
}

fn frag_lazy_if(cond_frag: &str) -> WebUIFragment {
    WebUIFragment {
        fragment: Some(Fragment::IfCond(Box::new(WebUIFragmentIf {
            fragment_id: cond_frag.to_owned(),
            lazy: true,
            ..WebUIFragmentIf::default()
        }))),
    }
}

#[test]
fn unlocalized_graph_emits_no_i18n_exports_or_helpers() {
    let mut protocol = WebUIProtocol {
        build_id: "sha256:0123456789abcdef0123456789abcdef".to_owned(),
        ..WebUIProtocol::default()
    };
    protocol
        .components
        .insert("app-shell".to_owned(), comp_data(false, false));
    protocol
        .components
        .insert("about-page".to_owned(), comp_data(false, false));
    protocol.fragments.insert(
        "index.html".to_owned(),
        frag_list(vec![
            frag_component("app-shell"),
            frag_route("/about", "about-page", "", ""),
        ]),
    );
    protocol.client_fragments.insert(
        "app-shell::lazy:@0".to_owned(),
        ClientFragmentData {
            owner: "app-shell".to_owned(),
            entry: true,
            ..ClientFragmentData::default()
        },
    );

    let mut jsons = HashMap::new();
    jsons.insert(
        "app-shell".to_owned(),
        r#"{"v":8,"h":"<div></div>","p":["show"],"c":[[[[0],[0]],"app-shell::lazy:@0",[0,0,0],4]]}"#.to_owned(),
    );
    jsons.insert("about-page".to_owned(), plain_meta("<p>About</p>"));
    jsons.insert(
        "app-shell::lazy:@0".to_owned(),
        r#"{"v":8,"o":"app-shell","h":"<span>Lazy</span>"}"#.to_owned(),
    );

    let out = match emit_client(&protocol, &jsons, &JsClientOptions::default()) {
        Ok(o) => o,
        Err(err) => panic!("emit_client failed: {err}"),
    };
    assert!(out.i18n_scopes.is_empty());

    let entry = out.file(AOT_ENTRY_MODULE_PATH).unwrap_or("");
    let entry_dts = out.file("aot/entry.client.d.mts").unwrap_or("");
    let routes = out.file(AOT_ROUTES_MODULE_PATH).unwrap_or("");
    let lazy = out.file("aot/lazy.client.mjs").unwrap_or("");
    let comp = out
        .file("aot/components/app-shell.client.mjs")
        .unwrap_or("");
    let comp_dts = out
        .file("aot/components/app-shell.client.d.mts")
        .unwrap_or("");

    for src in [entry, entry_dts, routes, lazy, comp, comp_dts] {
        assert!(
            !src.contains("i18nScopes"),
            "unexpected i18nScopes in:\n{src}"
        );
        assert!(!src.contains("_ip"), "unexpected _ip in:\n{src}");
        assert!(
            !src.contains("[\"sha256:"),
            "unexpected locale scope in:\n{src}"
        );
    }
    assert!(!routes.contains("const _is="));
    assert!(!routes.contains("const _bs="));
}

#[test]
fn entry_and_standalone_export_full_eager_closure_excluding_routes_and_lazy() {
    let mut protocol = WebUIProtocol {
        build_id: "sha256:fedcba9876543210fedcba9876543210".to_owned(),
        ..WebUIProtocol::default()
    };
    for tag in [
        "app-shell",
        "nav-bar",
        "route-page",
        "lazy-panel",
        "standalone-root",
        "standalone-child",
        "ssr-static",
    ] {
        protocol
            .components
            .insert(tag.to_owned(), comp_data(tag == "ssr-static", false));
    }
    protocol
        .components
        .insert("inert-only".to_owned(), comp_data(false, true));

    protocol.fragments.insert(
        "index.html".to_owned(),
        frag_list(vec![
            frag_component("app-shell"),
            frag_component("ssr-static"),
            frag_route("/details", "route-page", "", ""),
        ]),
    );
    protocol.fragments.insert(
        "app-shell".to_owned(),
        frag_list(vec![
            frag_component("nav-bar"),
            frag_lazy_if("app-shell::lazy:@0"),
        ]),
    );
    protocol.fragments.insert(
        "app-shell::lazy:@0".to_owned(),
        frag_list(vec![frag_component("lazy-panel")]),
    );
    protocol.fragments.insert(
        "standalone-root".to_owned(),
        frag_list(vec![frag_component("standalone-child")]),
    );
    protocol.client_fragments.insert(
        "app-shell::lazy:@0".to_owned(),
        ClientFragmentData {
            owner: "app-shell".to_owned(),
            entry: true,
            dependencies: vec!["lazy-panel".to_owned()],
            ..ClientFragmentData::default()
        },
    );

    let mut jsons = HashMap::new();
    jsons.insert(
        "app-shell".to_owned(),
        r#"{"v":8,"h":"<div>&#x200b;</div>","p":["show"],"c":[[[[0],[0]],"app-shell::lazy:@0",[0,0,0],4]],"il":[[0,0,[{"m":{"key":"shell.title","args":[]}}]]]}"#.to_owned(),
    );
    jsons.insert("nav-bar".to_owned(), static_msg_meta("nav.home"));
    jsons.insert("route-page".to_owned(), static_msg_meta("route.heading"));
    jsons.insert("lazy-panel".to_owned(), static_msg_meta("lazy.body"));
    jsons.insert(
        "standalone-root".to_owned(),
        plain_meta("<standalone-child></standalone-child>"),
    );
    jsons.insert(
        "standalone-child".to_owned(),
        static_msg_meta("standalone.label"),
    );
    jsons.insert("ssr-static".to_owned(), static_msg_meta("ssr.only"));
    jsons.insert(
        "app-shell::lazy:@0".to_owned(),
        r#"{"v":8,"o":"app-shell","h":"<lazy-panel></lazy-panel>"}"#.to_owned(),
    );

    let out = match emit_client(&protocol, &jsons, &JsClientOptions::default()) {
        Ok(o) => o,
        Err(err) => panic!("emit_client failed: {err}"),
    };

    let scope_id_for = |key: &str| -> Option<&str> {
        out.i18n_scopes
            .iter()
            .find(|(_, scope)| scope.messages.iter().any(|m| m.key == key))
            .map(|(id, _)| id.as_str())
    };
    let shell_id = scope_id_for("shell.title").unwrap_or("");
    let nav_id = scope_id_for("nav.home").unwrap_or("");
    let route_id = scope_id_for("route.heading").unwrap_or("");
    let lazy_id = scope_id_for("lazy.body").unwrap_or("");
    let standalone_id = scope_id_for("standalone.label").unwrap_or("");

    assert!(!shell_id.is_empty());
    assert!(!nav_id.is_empty());
    assert!(!route_id.is_empty());
    assert!(!lazy_id.is_empty());
    assert!(!standalone_id.is_empty());
    assert!(
        scope_id_for("ssr.only").is_none(),
        "ssr_only_html static root message must not appear in client i18n_scopes"
    );

    // Entry exports shell + transitive nav, excludes route/lazy/standalone.
    let entry = out.file(AOT_ENTRY_MODULE_PATH).unwrap_or("");
    let entry_dts = out.file("aot/entry.client.d.mts").unwrap_or("");
    assert!(entry.contains("export const i18nScopes=["));
    assert!(entry_dts.contains("export const i18nScopes: readonly string[];"));
    let entry_export_line = entry
        .lines()
        .find(|l| l.starts_with("export const i18nScopes="))
        .unwrap_or("");
    assert!(entry_export_line.contains(shell_id));
    assert!(entry_export_line.contains(nav_id));
    assert!(!entry_export_line.contains(route_id));
    assert!(!entry_export_line.contains(lazy_id));
    assert!(!entry_export_line.contains(standalone_id));

    // Standalone root (itself unlocalized) exports transitive standalone-child scope.
    let sa_js = out
        .file("aot/components/standalone-root.client.mjs")
        .unwrap_or("");
    let sa_dts = out
        .file("aot/components/standalone-root.client.d.mts")
        .unwrap_or("");
    assert!(sa_js.contains(&format!("export const i18nScopes=[\"{standalone_id}\"];")));
    assert!(sa_dts.contains("export const i18nScopes: readonly string[];"));
}

#[test]
fn routes_wire_ip_for_routes_cached_reacquisition_and_boundaries() {
    let mut protocol = WebUIProtocol {
        build_id: "sha256:11112222333344445555666677778888".to_owned(),
        ..WebUIProtocol::default()
    };
    for tag in ["plain-shell", "loc-route", "plain-route", "loc-pending"] {
        protocol
            .components
            .insert(tag.to_owned(), comp_data(false, false));
    }
    protocol.fragments.insert(
        "index.html".to_owned(),
        frag_list(vec![
            frag_component("plain-shell"),
            frag_route("/loc", "loc-route", "loc-pending", ""),
            frag_route("/plain", "plain-route", "", ""),
        ]),
    );

    let mut jsons = HashMap::new();
    jsons.insert("plain-shell".to_owned(), plain_meta("<main></main>"));
    jsons.insert("loc-route".to_owned(), static_msg_meta("route.loc"));
    jsons.insert("plain-route".to_owned(), plain_meta("<p>Plain</p>"));
    jsons.insert(
        "loc-pending".to_owned(),
        static_msg_meta("boundary.loading"),
    );

    let out = match emit_client(&protocol, &jsons, &JsClientOptions::default()) {
        Ok(o) => o,
        Err(err) => panic!("emit_client failed: {err}"),
    };

    // Unlocalized entry has zero startup i18n export.
    let entry = out.file(AOT_ENTRY_MODULE_PATH).unwrap_or("");
    assert!(!entry.contains("i18nScopes"));
    assert!(!entry.contains("_ip"));

    let routes = out.file(AOT_ROUTES_MODULE_PATH).unwrap_or("");
    assert!(routes.contains("import {_ip,_rb} from "));
    assert!(routes.contains("const _is=["));
    assert!(routes.contains(
        "Promise.all([import(\"./routes/loc.client.mjs\"),_ip(_is[0])]).then((r)=>r[0])"
    ));
    assert!(routes.contains("()=>import(\"./routes/plain.client.mjs\"),"));
    // Cached routes reacquire scopes via `reacq` + `_ip(reacq)`.
    assert!(routes.contains("const pend=[],reacq=[];"));
    assert!(routes.contains("if(reacq.length)tasks.push(_ip(reacq));"));
    // Pending/error boundaries prepare `_bs` in parallel and reacquire on `_bd`.
    assert!(routes.contains("const _bs=["));
    assert!(routes.contains("const _lb=()=>(_bd?_ip(_bs):(_bp??=Promise.all([import(\"./routes/_boundaries.client.mjs\"),_ip(_bs)]).then(([m])=>{_rb(m.registerRoute);_bd=1;}"));
}

#[test]
fn lazy_loaders_share_one_scope_list_for_first_open_retries_and_reopens() {
    let mut protocol = WebUIProtocol {
        build_id: "sha256:aaaabbbbccccddddeeeeffff00001111".to_owned(),
        ..WebUIProtocol::default()
    };
    protocol
        .components
        .insert("shared-host".to_owned(), comp_data(false, false));
    protocol.fragments.insert(
        "index.html".to_owned(),
        frag_list(vec![frag_component("shared-host")]),
    );
    // Outer lazy region uses owner block b[0], eager sub-block `shared-host::b1`,
    // and declares a nested `<if lazy>` region `shared-host::lazy:@1`.
    protocol.client_fragments.insert(
        "shared-host::lazy:@0".to_owned(),
        ClientFragmentData {
            owner: "shared-host".to_owned(),
            entry: true,
            ..ClientFragmentData::default()
        },
    );
    protocol.client_fragments.insert(
        "shared-host::b1".to_owned(),
        ClientFragmentData {
            owner: "shared-host".to_owned(),
            entry: false,
            ..ClientFragmentData::default()
        },
    );
    protocol.client_fragments.insert(
        "shared-host::lazy:@1".to_owned(),
        ClientFragmentData {
            owner: "shared-host".to_owned(),
            entry: true,
            ..ClientFragmentData::default()
        },
    );

    protocol.client_fragments.insert(
        "orphan::lazy:@0".to_owned(),
        ClientFragmentData {
            owner: "index.html".to_owned(),
            entry: true,
            ..ClientFragmentData::default()
        },
    );

    let mut jsons = HashMap::new();
    jsons.insert(
        "shared-host".to_owned(),
        r#"{"v":8,"h":"<div>&#x200b;</div>","p":["a","b"],"b":[{"h":"<span>owner-block</span>"}],"c":[[[[0],[0]],"shared-host::lazy:@0",[0,0,0],4]],"il":[[0,0,[{"m":{"key":"owner.label","args":[]}}]]]}"#.to_owned(),
    );
    jsons.insert(
        "shared-host::lazy:@0".to_owned(),
        r#"{"v":8,"o":"shared-host","h":"<section>&#x200b;</section>","p":["a","b"],"c":[[[[0],[0]],0,[0,0,0],4],[[[0],[0]],"shared-host::b1",[0,0,1],4],[[[1],[1]],"shared-host::lazy:@1",[0,0,2],4]],"il":[[0,0,[{"m":{"key":"outer.msg","args":[]}}]]]}"#.to_owned(),
    );
    jsons.insert(
        "shared-host::b1".to_owned(),
        r#"{"v":8,"o":"shared-host","h":"<em>&#x200b;</em>","il":[[0,0,[{"m":{"key":"subblock.msg","args":[]}}]]]}"#.to_owned(),
    );
    jsons.insert(
        "shared-host::lazy:@1".to_owned(),
        r#"{"v":8,"o":"shared-host","h":"<strong>&#x200b;</strong>","il":[[0,0,[{"m":{"key":"nested.msg","args":[]}}]]]}"#.to_owned(),
    );
    jsons.insert(
        "orphan::lazy:@0".to_owned(),
        r#"{"v":8,"o":"index.html","h":"<aside>&#x200b;</aside>","il":[[0,0,[{"m":{"key":"orphan.msg","args":[]}}]]]}"#.to_owned(),
    );

    let out = match emit_client(&protocol, &jsons, &JsClientOptions::default()) {
        Ok(o) => o,
        Err(err) => panic!("emit_client failed: {err}"),
    };

    let scope_id_for = |key: &str| -> Option<&str> {
        out.i18n_scopes
            .iter()
            .find(|(_, scope)| scope.messages.iter().any(|m| m.key == key))
            .map(|(id, _)| id.as_str())
    };
    let owner_id = scope_id_for("owner.label").unwrap_or("");
    let outer_id = scope_id_for("outer.msg").unwrap_or("");
    let subblock_id = scope_id_for("subblock.msg").unwrap_or("");
    let nested_id = scope_id_for("nested.msg").unwrap_or("");
    let orphan_id = scope_id_for("orphan.msg").unwrap_or("");
    assert!(!owner_id.is_empty());
    assert!(!outer_id.is_empty());
    assert!(!subblock_id.is_empty());
    assert!(!nested_id.is_empty());
    assert!(!orphan_id.is_empty());

    let lazy_index = out.file("aot/lazy.client.mjs").unwrap_or("");
    assert!(lazy_index.contains("import {_ip,_rll} from "));
    assert!(lazy_index.contains("e[7]?async()=>(await Promise.all([e[1](),_ip(e[7])]))[0]:e[1]"));

    let outer_line = lazy_index
        .lines()
        .find(|l| l.contains("[\"shared-host::lazy:@0\","))
        .unwrap_or("");
    assert!(outer_line.contains(",[\"a\"],0,0,0,0,[\"sha256:"));
    assert!(
        outer_line.contains(owner_id),
        "outer lazy must include owner scope when using Owner block"
    );
    assert!(
        outer_line.contains(outer_id),
        "outer lazy must include its own scope"
    );
    assert!(
        outer_line.contains(subblock_id),
        "outer lazy must include eager external sub-block scope"
    );
    assert!(
        !outer_line.contains(nested_id),
        "outer lazy must NOT eagerly include nested lazy scope"
    );

    let nested_line = lazy_index
        .lines()
        .find(|l| l.contains("[\"shared-host::lazy:@1\","))
        .unwrap_or("");
    assert!(nested_line.contains(",[\"b\"],0,0,0,0,[\"sha256:"));
    assert!(nested_line.contains(nested_id));
    assert!(!nested_line.contains(outer_id));

    let orphan_meta_line = lazy_index
        .lines()
        .find(|l| l.contains("[\"orphan::lazy:@0\","))
        .unwrap_or("");
    assert!(orphan_meta_line.contains(&format!(",0,0,0,0,\"index.html\",[\"{orphan_id}\"]")));

    // The runtime gates both the first dynamic import and cache hits on this list.
    let owner_js = out
        .file("aot/components/shared-host.client.mjs")
        .unwrap_or("");
    assert_eq!(owner_js.matches(outer_id).count(), 1);
    assert_eq!(owner_js.matches(nested_id).count(), 1);
    assert!(owner_js.contains("_rll([["));
    assert!(owner_js.contains(",0,0,0,0,[\"sha256:"));
}

#[test]
fn ssr_only_raw_adjacent_static_label_emits_no_entry_scope_while_csr_and_lazy_preserve_theirs() {
    let mut protocol = WebUIProtocol {
        build_id: "sha256:00112233445566778899aabbccddeeff".to_owned(),
        ..WebUIProtocol::default()
    };
    protocol
        .components
        .insert("ssr-raw-host".to_owned(), comp_data(true, false));
    protocol
        .components
        .insert("csr-raw-card".to_owned(), comp_data(false, false));

    protocol.fragments.insert(
        "index.html".to_owned(),
        frag_list(vec![frag_component("ssr-raw-host")]),
    );
    protocol.fragments.insert(
        "ssr-raw-host".to_owned(),
        frag_list(vec![frag_lazy_if("ssr-raw-host::lazy:@0")]),
    );
    protocol.client_fragments.insert(
        "ssr-raw-host::lazy:@0".to_owned(),
        ClientFragmentData {
            owner: "ssr-raw-host".to_owned(),
            entry: true,
            ..ClientFragmentData::default()
        },
    );

    let mut jsons = HashMap::new();
    // SSR-only root with constant localized labels before & after raw + a lazy region.
    jsons.insert(
        "ssr-raw-host".to_owned(),
        r#"{"v":8,"h":"<div></div>","l":[2,0],"p":["raw","open"],"tr":["raw","open"],"tx":[[[1,0,0],[{"m":{"key":"ssr.before","args":[]}}]],[[1,0,1],[0],1],[[1,0,2],[{"m":{"key":"ssr.after","args":[]}}]]],"c":[[[[0],[1]],"ssr-raw-host::lazy:@0",[1,0,3],4]],"dp":{"raw":[1],"open":[3]}}"#.to_owned(),
    );
    // Standalone CSR component asset with raw + static localized label must keep its scope.
    jsons.insert(
        "csr-raw-card".to_owned(),
        r#"{"v":8,"h":"<div></div>","l":[2,0],"p":["raw"],"tr":["raw"],"tx":[[[1,0,0],[0],1],[[1,0,1],[{"m":{"key":"csr.after","args":[]}}]]],"dp":{"raw":[0]}}"#.to_owned(),
    );
    // Lazy region with raw + static localized label must keep its scope.
    jsons.insert(
        "ssr-raw-host::lazy:@0".to_owned(),
        r#"{"v":8,"o":"ssr-raw-host","h":"<section></section>","l":[2,0],"p":["raw"],"tx":[[[1,0,0],[0],1],[[1,0,1],[{"m":{"key":"lazy.after","args":[]}}]]],"dp":{"raw":[0]}}"#.to_owned(),
    );

    let out = match emit_client(&protocol, &jsons, &JsClientOptions::default()) {
        Ok(o) => o,
        Err(err) => panic!("emit_client failed: {err}"),
    };

    let scope_id_for = |key: &str| -> Option<&str> {
        out.i18n_scopes
            .iter()
            .find(|(_, scope)| scope.messages.iter().any(|m| m.key == key))
            .map(|(id, _)| id.as_str())
    };
    assert!(
        scope_id_for("ssr.before").is_none() && scope_id_for("ssr.after").is_none(),
        "ssr_only_html root static labels adjacent to raw must not emit client scopes: {:?}",
        out.i18n_scopes
    );
    let csr_id = scope_id_for("csr.after").unwrap_or("");
    let lazy_id = scope_id_for("lazy.after").unwrap_or("");
    assert!(!csr_id.is_empty());
    assert!(!lazy_id.is_empty());

    // Entry has zero startup i18n export/preparation because ssr-raw-host has no root scope.
    let entry = out.file(AOT_ENTRY_MODULE_PATH).unwrap_or("");
    let entry_dts = out.file("aot/entry.client.d.mts").unwrap_or("");
    assert!(!entry.contains("i18nScopes"), "{entry}");
    assert!(!entry_dts.contains("i18nScopes"), "{entry_dts}");
    assert!(
        !entry.contains("_is(") && !entry.contains("_ix("),
        "{entry}"
    );

    // Component asset for ssr-raw-host has no _is/_ix for its own root, while keeping lazy metadata.
    let host_js = out
        .file("aot/components/ssr-raw-host.client.mjs")
        .unwrap_or("");
    assert!(!host_js.contains("export const i18nScopes="), "{host_js}");
    assert!(
        !host_js.contains("_is(") && !host_js.contains("_ix("),
        "{host_js}"
    );
    assert!(
        host_js.contains("v.t[0]=_rr0[0];v.rw[0]=")
            && host_js.contains("_raw(v.t[0],v.rw[0],_s(_r(h,\"raw\")),v);")
            && !host_js.contains("v.t[1]="),
        "{host_js}"
    );

    // Standalone CSR component asset preserves its scope and formatter.
    let csr_js = out
        .file("aot/components/csr-raw-card.client.mjs")
        .unwrap_or("");
    assert!(
        csr_js.contains(&format!("export const i18nScopes=[\"{csr_id}\"];"))
            && csr_js.contains("_ix(_i0,0)"),
        "{csr_js}"
    );

    // Lazy loader preserves its scope and formatter.
    let lazy_index = out.file("aot/lazy.client.mjs").unwrap_or("");
    assert!(lazy_index.contains(lazy_id), "{lazy_index}");
}
