// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Build-time constant metadata tables, partial/template/token endpoints, and ESM exports.

use std::fmt::Write as _;

use webui_protocol::{
    web_ui_fragment::Fragment, CssStrategy, HydrationReadPlan, StateProjectionMode,
    WebUiFragmentRoute, VIRTUAL_BASE_CSS,
};

use crate::analyze::AnalyzedProtocol;
use crate::js_str::{escape_script_json, push_js_string};
use crate::CodegenError;

/// Emit all build-time constant metadata tables consumed by render, streaming,
/// `renderPartial`, `renderComponentTemplates`, and `tokens`.
pub(crate) fn emit_metadata(
    out: &mut String,
    analyzed: &AnalyzedProtocol<'_>,
) -> Result<(), CodegenError> {
    emit_scalar_constants(out, analyzed);
    emit_index_maps(out, analyzed);
    emit_component_table(out, analyzed);
    emit_client_fragment_table(out, analyzed);
    emit_style_tables(out, analyzed);
    emit_fragment_graph(out, analyzed);
    if analyzed.flags.has_hydration_reads {
        emit_hydration_read_plans(out, analyzed);
    }
    if analyzed.flags.has_boundaries {
        emit_boundary_declarations(out, analyzed);
    }
    emit_static_bootstrap_cache(out, analyzed);
    Ok(())
}

fn css_strategy_code(strategy: CssStrategy) -> u8 {
    match strategy {
        CssStrategy::Link => 0,
        CssStrategy::Style => 1,
        CssStrategy::Module => 2,
    }
}

fn emit_scalar_constants(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    let p = analyzed.protocol;
    let css_strat = css_strategy_code(analyzed.css_strategy);
    let css_mask: u8 = u8::from(analyzed.uses_link)
        | (u8::from(analyzed.uses_style) << 1)
        | (u8::from(analyzed.uses_module) << 2);

    out.push_str("const _DEF_ENTRY = ");
    push_js_string(out, &analyzed.default_entry);
    out.push_str(";\n");

    let _ = writeln!(out, "const _HYDRATION = {};", analyzed.hydration);
    let _ = writeln!(out, "const _CSS_STRAT = {css_strat};");
    let _ = writeln!(out, "const _CSS_MASK = {css_mask};");
    let _ = writeln!(
        out,
        "const _USE_COMP_PROJ = {};",
        analyzed.uses_component_projection()
    );

    out.push_str("const _BUILD_ID = ");
    push_js_string(out, &p.build_id);
    out.push_str(";\n");

    out.push_str("const _DEF_BASE = ");
    push_js_string(out, &p.asset_base);
    out.push_str(";\n");

    let _ = writeln!(out, "const _HAS_ROUTES = {};", analyzed.flags.has_routes);
    let _ = writeln!(
        out,
        "const _HAS_CLOSURES = {};",
        analyzed.flags.has_style_closures
    );

    out.push_str("const _RENDER_CSS = ");
    push_js_string(out, &p.component_render_css);
    out.push_str(";\n");

    out.push_str("const _MOD_PRELOADS = [");
    for (i, href) in p.module_preloads.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_js_string(out, href);
    }
    out.push_str("];\n");

    out.push_str("const _LIGHT_ASSET_HREFS = [");
    for (i, href) in analyzed.light_asset_hrefs.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_js_string(out, href);
    }
    out.push_str("];\n");

    out.push_str("const _LIGHT_ASSET_LINKS = ");
    push_js_string(out, &analyzed.light_asset_links_html);
    out.push_str(";\n");

    out.push_str("const _SHADOW_ASSET_MANIFEST = ");
    push_js_string(out, &analyzed.shadow_asset_manifest);
    out.push_str(";\n");

    out.push_str("const _TOKENS = [");
    for (i, tok) in p.tokens.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_js_string(out, tok);
    }
    out.push_str("];\n");

    if analyzed.flags.has_virtual {
        out.push_str("const _VIRTUAL_BASE_CSS = ");
        push_js_string(out, VIRTUAL_BASE_CSS);
        out.push_str(";\n");
    }
}

fn emit_index_maps(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    out.push_str("const _CIDX = Object.assign(Object.create(null), {");
    for (i, (&name, &idx)) in analyzed.component_index.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_js_string(out, name);
        let _ = write!(out, ":{idx}");
    }
    out.push_str("});\n");

    out.push_str("const _SIDX = Object.assign(Object.create(null), {");
    for (i, (&name, &idx)) in analyzed.style_resource_index.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_js_string(out, name);
        let _ = write!(out, ":{idx}");
    }
    out.push_str("});\n");
}

fn emit_component_table(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    out.push_str("const _COMP = Object.assign(Object.create(null), {");
    for (i, (&tag, comp)) in analyzed.components.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let raw_css = analyzed
            .protocol
            .components
            .get(tag)
            .map_or("", |c| c.css.as_str());
        let hm: u8 = match comp.hydration_mode {
            StateProjectionMode::None => 0,
            StateProjectionMode::Keys => 1,
            StateProjectionMode::All => 2,
        };
        push_js_string(out, tag);
        out.push_str(":{sh:");
        out.push_str(if comp.uses_shadow_dom {
            "true"
        } else {
            "false"
        });
        out.push_str(",inter:");
        out.push_str(if comp.is_interaction { "true" } else { "false" });
        out.push_str(",inert:");
        out.push_str(if comp.inert_ssr_only { "true" } else { "false" });
        if analyzed.flags.has_style_only_inlined {
            out.push_str(",soi:");
            out.push_str(if comp.style_only_inlined {
                "true"
            } else {
                "false"
            });
        }
        if comp.css_strategy != analyzed.css_strategy {
            let _ = write!(out, ",cs:{}", css_strategy_code(comp.css_strategy));
        }
        out.push_str(",href:");
        push_js_string(out, comp.css_href);
        out.push_str(",css:");
        push_js_string(out, &comp.escaped_css);
        out.push_str(",rcss:");
        push_js_string(out, raw_css);
        out.push_str(",cesc:");
        out.push_str(if comp.css_needs_escape {
            "true"
        } else {
            "false"
        });
        out.push_str(",inelig:");
        out.push_str(if comp.inline_source_ineligible {
            "true"
        } else {
            "false"
        });
        out.push_str(",muri:");
        match comp.module_data_uri.as_deref() {
            Some(uri) => push_js_string(out, uri),
            None => out.push_str("null"),
        }
        out.push_str(",tj:");
        push_js_string(out, &comp.template_json);
        out.push_str(",btj:");
        push_js_string(out, &comp.bootstrap_template_json);
        out.push_str(",lt:");
        push_js_string(out, comp.legacy_template);
        let _ = write!(out, ",hm:{hm},hk:[");
        for (j, k) in comp.hydration_keys.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            push_js_string(out, k);
        }
        out.push_str("],nm:");
        match comp.navigation_mode {
            None => out.push_str("null"),
            Some(StateProjectionMode::None) => out.push('0'),
            Some(StateProjectionMode::Keys) => out.push('1'),
            Some(StateProjectionMode::All) => out.push('2'),
        }
        out.push_str(",nk:[");
        for (j, k) in comp.navigation_keys.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            push_js_string(out, k);
        }
        out.push_str("]}");
    }
    out.push_str("});\n");
}

fn emit_client_fragment_table(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    out.push_str("const _CFRAG = Object.assign(Object.create(null), {");
    let mut keys: Vec<&str> = analyzed
        .protocol
        .client_fragments
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    for (i, id) in keys.into_iter().enumerate() {
        let Some(cf) = analyzed.protocol.client_fragments.get(id) else {
            continue;
        };
        if i > 0 {
            out.push(',');
        }
        push_js_string(out, id);
        out.push_str(":{o:");
        push_js_string(out, &cf.owner);
        out.push_str(",tj:");
        push_js_string(out, &cf.template_json);
        out.push_str(",btj:");
        let btj = escape_script_json(&cf.template_json);
        push_js_string(out, &btj);
        out.push_str(",d:[");
        for (j, dep) in cf.dependencies.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            push_js_string(out, dep);
        }
        out.push_str("],sk:[");
        for (j, k) in cf.state_keys.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            push_js_string(out, k);
        }
        out.push_str("],sm:");
        match cf.state_mode {
            None => out.push_str("null"),
            Some(m) => {
                let _ = write!(out, "{m}");
            }
        }
        out.push_str(",e:");
        out.push_str(if cf.entry { "true" } else { "false" });
        out.push('}');
    }
    out.push_str("});\n");
}

fn emit_style_tables(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    out.push_str("const _CHUNKS = [");
    for (i, ch) in analyzed.style_chunks.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let raw_css = analyzed
            .protocol
            .style_chunks
            .get(i)
            .map_or("", |c| c.css.as_str());
        out.push_str("{n:");
        push_js_string(out, ch.name);
        if ch.css_strategy != analyzed.css_strategy {
            let _ = write!(out, ",cs:{}", css_strategy_code(ch.css_strategy));
        }
        out.push_str(",href:");
        push_js_string(out, ch.css_href);
        out.push_str(",css:");
        push_js_string(out, &ch.escaped_css);
        out.push_str(",rcss:");
        push_js_string(out, raw_css);
        out.push_str(",cesc:");
        out.push_str(if ch.css_needs_escape { "true" } else { "false" });
        out.push_str(",inelig:");
        out.push_str(if ch.inline_source_ineligible {
            "true"
        } else {
            "false"
        });
        out.push_str(",m:[");
        for (j, m) in ch.members.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            push_js_string(out, m);
        }
        out.push_str("]}");
    }
    out.push_str("];\n");

    out.push_str("const _CHUNK_IDX = Object.assign(Object.create(null), {");
    let mut chunk_pairs: Vec<(&str, u32)> = analyzed
        .style_chunk_index
        .iter()
        .map(|(&k, &v)| (k, v))
        .collect();
    chunk_pairs.sort_unstable_by_key(|&(k, _)| k);
    for (i, (tag, ci)) in chunk_pairs.into_iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_js_string(out, tag);
        let _ = write!(out, ":{ci}");
    }
    out.push_str("});\n");

    out.push_str("const _CLOSURES = Object.assign(Object.create(null), {");
    let mut cl_keys: Vec<&str> = analyzed
        .protocol
        .style_closures
        .keys()
        .map(String::as_str)
        .collect();
    cl_keys.sort_unstable();
    for (i, root) in cl_keys.into_iter().enumerate() {
        let Some(cl) = analyzed.protocol.style_closures.get(root) else {
            continue;
        };
        if i > 0 {
            out.push(',');
        }
        push_js_string(out, root);
        out.push_str(":{t:[");
        for (j, tag) in cl.component_tags.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            push_js_string(out, tag);
        }
        out.push_str("],c:[");
        for (j, ci) in cl.style_chunks.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            let _ = write!(out, "{ci}");
        }
        out.push_str("]}");
    }
    out.push_str("});\n");
}

fn emit_fragment_graph(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    out.push_str("const _FGRAPH = Object.assign(Object.create(null), {");
    for (fi, &frag_id) in analyzed.fragment_ids.iter().enumerate() {
        let Some(list) = analyzed.protocol.fragments.get(frag_id) else {
            continue;
        };
        if fi > 0 {
            out.push(',');
        }
        push_js_string(out, frag_id);
        out.push_str(":{e:[");
        let mut routes: Vec<&WebUiFragmentRoute> = Vec::new();
        let mut wrote_edge = false;
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::Component(c)) => {
                    if wrote_edge {
                        out.push(',');
                    }
                    wrote_edge = true;
                    out.push_str("{k:0,id:");
                    push_js_string(out, &c.fragment_id);
                    out.push('}');
                }
                Some(Fragment::ForLoop(f)) => {
                    if wrote_edge {
                        out.push(',');
                    }
                    wrote_edge = true;
                    out.push_str("{k:1,id:");
                    push_js_string(out, &f.fragment_id);
                    out.push('}');
                }
                Some(Fragment::IfCond(ic)) => {
                    if wrote_edge {
                        out.push(',');
                    }
                    wrote_edge = true;
                    out.push_str("{k:2,id:");
                    push_js_string(out, &ic.fragment_id);
                    if ic.lazy {
                        out.push_str(",lz:true");
                    }
                    out.push('}');
                }
                Some(Fragment::Attribute(a)) if !a.template.is_empty() => {
                    if wrote_edge {
                        out.push(',');
                    }
                    wrote_edge = true;
                    out.push_str("{k:3,id:");
                    push_js_string(out, &a.template);
                    out.push('}');
                }
                Some(Fragment::Route(r)) => {
                    let ri = routes.len();
                    routes.push(r);
                    if wrote_edge {
                        out.push(',');
                    }
                    wrote_edge = true;
                    let _ = write!(out, "{{k:4,ri:{ri}}}");
                }
                _ => {}
            }
        }
        out.push_str("],r:[");
        for (ri, route) in routes.iter().enumerate() {
            if ri > 0 {
                out.push(',');
            }
            push_route_object(out, route);
        }
        out.push(']');
        if analyzed.flags.has_boundaries && analyzed.flags.has_routes {
            if let Some(rks) = analyzed.fragment_read_roots.get(frag_id) {
                out.push_str(",rk:[");
                for (ri, rk) in rks.iter().enumerate() {
                    if ri > 0 {
                        out.push(',');
                    }
                    push_js_string(out, rk);
                }
                out.push(']');
            }
        }
        out.push('}');
    }
    out.push_str("});\n");
}

/// Iteratively emit a nested `WebUiFragmentRoute` object literal (no recursion).
pub(crate) fn push_route_object(out: &mut String, root: &WebUiFragmentRoute) {
    enum RouteOp<'a> {
        Open(&'a WebUiFragmentRoute),
        Sep,
        Close,
    }
    let mut stack = vec![RouteOp::Open(root)];
    while let Some(op) = stack.pop() {
        match op {
            RouteOp::Open(r) => {
                out.push_str("{p:");
                push_js_string(out, &r.path);
                out.push_str(",f:");
                push_js_string(out, &r.fragment_id);
                out.push_str(",ex:");
                out.push_str(if r.exact { "true" } else { "false" });
                out.push_str(",aq:");
                push_js_string(out, &r.allowed_query);
                out.push_str(",ka:");
                out.push_str(if r.keep_alive { "true" } else { "false" });
                out.push_str(",ct:[");
                for (i, t) in r.cache_tags.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    push_js_string(out, t);
                }
                out.push_str("],inv:[");
                for (i, t) in r.invalidates.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    push_js_string(out, t);
                }
                out.push_str("],pe:");
                push_js_string(out, &r.pending_component);
                out.push_str(",er:");
                push_js_string(out, &r.error_component);
                out.push_str(",cf:");
                push_js_string(out, &r.content_fragment_id);
                out.push_str(",ss:");
                out.push_str(if r.streaming_style_source {
                    "true"
                } else {
                    "false"
                });
                out.push_str(",ch:[");
                stack.push(RouteOp::Close);
                for (i, child) in r.children.iter().enumerate().rev() {
                    stack.push(RouteOp::Open(child));
                    if i > 0 {
                        stack.push(RouteOp::Sep);
                    }
                }
            }
            RouteOp::Sep => out.push(','),
            RouteOp::Close => out.push_str("]}"),
        }
    }
}

fn emit_hydration_read_plans(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    out.push_str("const _READS = Object.assign(Object.create(null), {");
    let mut keys: Vec<&str> = analyzed
        .protocol
        .hydration_reads
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    for (idx, tag) in keys.into_iter().enumerate() {
        let Some(plan) = analyzed.protocol.hydration_reads.get(tag) else {
            continue;
        };
        if idx > 0 {
            out.push(',');
        }
        push_js_string(out, tag);
        out.push(':');
        push_hydration_read_plan(out, idx, plan);
    }
    out.push_str("});\n");
}

fn push_hydration_read_plan(out: &mut String, id: usize, plan: &HydrationReadPlan) {
    let _ = write!(
        out,
        "{{id:{id},hl:{},r:[",
        if plan.has_lazy_edges { "true" } else { "false" }
    );
    for (i, root) in plan.roots.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{k:");
        push_js_string(out, &root.key);
        let _ = write!(
            out,
            ",n:{},e:{}}}",
            root.node,
            if root.reaches_event { "true" } else { "false" }
        );
    }
    out.push_str("],n:[");
    for (i, node) in plan.nodes.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{v:[");
        for (j, val) in node.values.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            out.push_str("{p:[");
            for (k, fld) in val.path.iter().enumerate() {
                if k > 0 {
                    out.push(',');
                }
                out.push_str("{k:");
                push_js_string(out, &fld.key);
                if let Some(ai) = fld.array_index {
                    let _ = write!(out, ",i:{ai}");
                }
                out.push('}');
            }
            let _ = write!(out, "],t:{}}}", if val.truthy { "true" } else { "false" });
        }
        out.push_str("],r:[");
        for (j, rep) in node.repeats.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            out.push_str("{c:[");
            for (k, fld) in rep.collection.iter().enumerate() {
                if k > 0 {
                    out.push(',');
                }
                out.push_str("{k:");
                push_js_string(out, &fld.key);
                if let Some(ai) = fld.array_index {
                    let _ = write!(out, ",i:{ai}");
                }
                out.push('}');
            }
            let _ = write!(out, "],i:{}}}", rep.item);
        }
        out.push_str("],s:[");
        for (j, sc) in node.scopes.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            let _ = write!(out, "{{n:{}", sc.node);
            if !sc.lazy_fragment.is_empty() {
                out.push_str(",l:");
                push_js_string(out, &sc.lazy_fragment);
            }
            out.push('}');
        }
        out.push_str("]}");
    }
    out.push_str("]}");
}

fn emit_boundary_declarations(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    out.push_str("const _BDECLS = {");
    for (i, (&id, &(owner, name))) in analyzed.boundary_declarations.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{id}:[");
        push_js_string(out, owner);
        out.push(',');
        push_js_string(out, name);
        out.push(']');
    }
    out.push_str("};\n");
}

/// Emit per-entry static bootstrap memoization so route-free, lazy-free entries
/// skip graph traversal, key sorting, and template serialization on every request.
fn emit_static_bootstrap_cache(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    if !analyzed.hydration {
        return;
    }
    out.push_str("const _STATIC_CACHE = Object.create(null);\n");
    out.push_str(
        r#"function _getTemplatesJson(sh) {
  if (sh.templatesJson === undefined) sh.templatesJson = _buildBootstrapTemplatesJson(sh.reach, null);
  return sh.templatesJson;
}
function _getTemplatesSuffixBytes(sh) {
  if (sh.templatesSuffixBytes === null) {
    const tj = _getTemplatesJson(sh);
    sh.templatesSuffixBytes = tj !== null ? _enc(',"templates":' + tj + "}</script>\n") : _enc("}</script>\n");
  }
  return sh.templatesSuffixBytes;
}
function _getStaticPlan(entryId) {
  let plan = _STATIC_CACHE[entryId];
  if (plan !== undefined) return plan;
  const reach = _collectReachable(entryId, null, null, false);
  const surf = _collectStateSurface(reach, true);
"#,
    );
    if analyzed.flags.has_hydration_reads {
        out.push_str(
            "  const reads = surf.mode === 1 ? _selectReadPlans(reach, surf.keys, false) : null;\n",
        );
    } else {
        out.push_str("  const reads = null;\n");
    }
    out.push_str(
        r#"  const cssHrefs = [];
  const styleSpecs = [];
  if (_CSS_MASK & 5) {
    for (let i = 0; i < reach.length; i++) {
      const c = _COMP[reach[i]];
      if (!c) continue;
      const st = c.cs !== undefined ? c.cs : _CSS_STRAT;
      if (st === 0 && c.href) cssHrefs.push(c.href);
      else if (st === 2 && c.rcss) styleSpecs.push(reach[i]);
    }
  }
  const styleRoots = [entryId];
  for (let i = 0; i < reach.length; i++) {
    if (_isStyleRoot(reach[i])) styleRoots.push(reach[i]);
  }
  const cssHrefsStr = cssHrefs.length > 0 ? _jstr(cssHrefs) : null;
  const styleSpecsStr = styleSpecs.length > 0 ? _jstr(styleSpecs) : null;
  const keyPrefixes = surf.keys.map((k) => JSON.stringify(k) + ":");
  plan = { reach, surf, keyPrefixes, reads, cssHrefs, cssHrefsStr, styleSpecs, styleSpecsStr, styleRoots, templatesJson: undefined, templatesSuffixBytes: null, stylesByBis: Object.create(null), stylesByBisCount: 0 };
  _STATIC_CACHE[entryId] = plan;
  return plan;
}
"#,
    );

    if analyzed.flags.has_routes {
        out.push_str("const _ROUTE_CACHE = new Map();\nconst _ROUTE_SHAPE_CACHE = new Map();\n");
        out.push_str(
            r#"function _getRouteShared(entryId, reach, chainEntries) {
  let sk = entryId + "\0" + reach.join("\x01") + "\0";
  for (let i = 0; i < chainEntries.length; i++) {
    const e = chainEntries[i];
    sk += e.comp + "\x02" + (e.pe || "") + "\x02" + (e.er || "") + "\x01";
  }
  let sh = _ROUTE_SHAPE_CACHE.get(sk);
  if (sh !== undefined) return sh;
  const surf = _collectStateSurface(reach, true);
"#,
        );
        if analyzed.flags.has_hydration_reads {
            out.push_str(
                "  const reads = surf.mode === 1 ? _selectReadPlans(reach, surf.keys, false) : null;\n",
            );
        } else {
            out.push_str("  const reads = null;\n");
        }
        out.push_str(
            r#"  const cssHrefs = [];
  const styleSpecs = [];
  if (_CSS_MASK & 5) {
    for (let i = 0; i < reach.length; i++) {
      const c = _COMP[reach[i]];
      if (!c) continue;
      const st = c.cs !== undefined ? c.cs : _CSS_STRAT;
      if (st === 0 && c.href) cssHrefs.push(c.href);
      else if (st === 2 && c.rcss) styleSpecs.push(reach[i]);
    }
  }
  const styleRoots = [entryId];
  for (let i = 0; i < chainEntries.length; i++) {
    const e = chainEntries[i];
    styleRoots.push(e.comp);
    if (e.pe) styleRoots.push(e.pe);
    if (e.er) styleRoots.push(e.er);
  }
  for (let i = 0; i < reach.length; i++) {
    if (_isStyleRoot(reach[i])) styleRoots.push(reach[i]);
  }
  const cfragInv = [];
  if (Object.keys(_CFRAG).length > 0) {
    for (let i = 0; i < reach.length; i++) {
      if (_h(_CFRAG, reach[i])) {
        const idx = _CIDX[reach[i]];
        if (idx !== undefined) _setBit(cfragInv, idx);
      }
    }
  }
  const cssHrefsStr = cssHrefs.length > 0 ? _jstr(cssHrefs) : null;
  const styleSpecsStr = styleSpecs.length > 0 ? _jstr(styleSpecs) : null;
  const keyPrefixes = surf.keys.map((k) => JSON.stringify(k) + ":");
  sh = { reach, surf, keyPrefixes, reads, cssHrefs, cssHrefsStr, styleSpecs, styleSpecsStr, styleRoots, cfragInv, templatesJson: undefined, templatesSuffixBytes: null, stylesByBis: Object.create(null), stylesByBisCount: 0 };
  if (_ROUTE_SHAPE_CACHE.size >= 64) _ROUTE_SHAPE_CACHE.delete(_ROUTE_SHAPE_CACHE.keys().next().value);
  _ROUTE_SHAPE_CACHE.set(sk, sh);
  return sh;
}
function _getRouteNeededRoots(plan, entryId, reqPath) {
  if (plan.neededRoots !== undefined) return plan.neededRoots;
  const sh = plan.shared;
  const surf = sh.surf, reads = sh.reads, reach = sh.reach;
  let neededRoots = null;
  if (_USE_COMP_PROJ && surf.mode === 1) {
    let allProjected = true;
    const nr = new Set(["$webui"]);
    for (let i = 0; i < surf.keys.length; i++) nr.add(surf.keys[i]);
    if (reads !== null) for (let i = 0; i < reads.keys.length; i++) nr.add(reads.keys[i]);
    const srvVisited = new Set();
    const srvStack = [{ id: entryId, base: "/" }];
    while (srvStack.length > 0) {
      const q = srvStack.pop();
      if (!q.id) continue;
      const vk = q.id + "\0" + q.base;
      if (srvVisited.has(vk)) continue;
      srvVisited.add(vk);
      const cf = _CFRAG[q.id];
      if (cf) {
        if (cf.sm === 2) { allProjected = false; break; }
        if (cf.sm === 1 || (cf.sm === null && cf.sk.length > 0)) {
          for (let j = 0; j < cf.sk.length; j++) nr.add(cf.sk[j]);
        }
        for (let j = cf.d.length - 1; j >= 0; j--) srvStack.push({ id: cf.d[j], base: q.base });
      }
      const c = _COMP[cf ? cf.o : q.id];
      if (c) {
        if (c.hm === 2 || c.nm === 2) { allProjected = false; break; }
        if (c.hm === 1 || (c.hm === 0 && c.hk.length > 0)) {
          for (let j = 0; j < c.hk.length; j++) nr.add(c.hk[j]);
        }
        if (c.nm === 1 || (c.nm === null && c.nk.length > 0)) {
          for (let j = 0; j < c.nk.length; j++) nr.add(c.nk[j]);
        }
      }
      const g = _FGRAPH[q.id];
      if (!g) continue;
      if (g.rk) for (let j = 0; j < g.rk.length; j++) nr.add(g.rk[j]);
      const best = g.r.length > 0 ? _bestRoute(g.r, reqPath, q.base) : null;
      for (let j = g.e.length - 1; j >= 0; j--) {
        const e = g.e[j];
        if (e.k === 0 || e.k === 1 || e.k === 3) srvStack.push({ id: e.id, base: q.base });
        else if (e.k === 2 && !e.lz) srvStack.push({ id: e.id, base: q.base });
        else if (e.k === 4) {
          const r = g.r[e.ri];
          if (best !== null && (best.idx === e.ri || best.r.f === r.f)) {
            const cb = _computeBase(reqPath, best.m.consumed);
            if (r.cf) srvStack.push({ id: r.cf, base: cb });
            if (r.f) srvStack.push({ id: r.f, base: cb });
            let cur = r.ch, cbase = cb;
            while (cur.length > 0) {
              const cm = _bestRoute(cur, reqPath, cbase);
              if (cm === null) break;
              const nb = cm.m.consumed > 0 ? _computeBase(reqPath, cm.m.consumed) : cbase;
              if (cm.r.cf) srvStack.push({ id: cm.r.cf, base: nb });
              if (cm.r.f) srvStack.push({ id: cm.r.f, base: nb });
              cur = cm.r.ch; cbase = nb;
            }
          }
        }
      }
    }
    if (allProjected) {
      for (let i = 0; i < reach.length; i++) {
        const nm = reach[i], cf = _CFRAG[nm], c = _COMP[cf ? cf.o : nm];
        if (!c) { allProjected = false; break; }
        const nmode = cf ? cf.sm : c.nm;
        const nkeys = cf ? cf.sk : c.nk;
        if (nmode === 2) { allProjected = false; break; }
        if (nmode === 1 || (nmode === null && nkeys.length > 0)) {
          for (let j = 0; j < nkeys.length; j++) nr.add(nkeys[j]);
        }
        const g = _FGRAPH[nm];
        if (g && g.rk) for (let j = 0; j < g.rk.length; j++) nr.add(g.rk[j]);
      }
    }
    if (allProjected) neededRoots = nr;
  }
  plan.neededRoots = neededRoots;
  return neededRoots;
}
function _getRoutePlan(entryId, reqPath) {
  const ck = entryId + "\0" + reqPath;
  let plan = _ROUTE_CACHE.get(ck);
  if (plan !== undefined) return plan;
  const reach = _collectReachable(entryId, reqPath, null, false);
  const chainPlan = _collectChainPlan(entryId, reqPath);
  const chainEntries = chainPlan.entries;
  const shared = _getRouteShared(entryId, reach, chainEntries);
  const chainJson = new Array(chainEntries.length);
  for (let i = 0; i < chainEntries.length; i++) chainJson[i] = _chainEntryJson(chainEntries[i]);
  const chainStr = chainJson.length > 0 ? _jstr(chainJson) : null;
  plan = { shared, chainPlan, chainJson, chainStr, neededRoots: undefined };
  if (_ROUTE_CACHE.size >= 128) _ROUTE_CACHE.delete(_ROUTE_CACHE.keys().next().value);
  _ROUTE_CACHE.set(ck, plan);
  return plan;
}
"#,
        );
    }
}

/// Emit `renderPartial`, `renderComponentTemplates`, `tokens`, and ESM exports.
pub(crate) fn emit_exports(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    emit_render_partial(out, analyzed);
    emit_render_component_templates(out);
    out.push_str("export function tokens() { return _TOKENS.slice(); }\n");
}

fn emit_render_partial(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    out.push_str(
        r#"export function renderPartial(state, entryId = _DEF_ENTRY, requestPath = "/", inventoryHex = "") {
  const s = _parseState(state);
  const clientInv = _parseInv(inventoryHex);
  const updatedInv = clientInv.slice();
  const activeLazy = null;
  const ic = _collectInvAndChain(entryId, requestPath, activeLazy);
  const comps = ic.comps, chain = ic.chain;
  const surf = _collectStateSurface(comps, false);
"#,
    );
    if analyzed.flags.has_hydration_reads {
        out.push_str(
            "  const events = surf.mode === 1 ? _selectReadPlans(comps, surf.keys, false) : null;\n",
        );
    } else {
        out.push_str("  const events = null;\n");
    }
    out.push_str(
        r#"  const needed = [];
  for (let i = 0; i < comps.length; i++) {
    const name = comps[i], idx = _CIDX[name];
    if (idx !== undefined) {
      if (!_hasBit(clientInv, idx)) needed.push(name);
      _setBit(updatedInv, idx);
    } else {
      needed.push(name);
    }
  }
"#,
    );

    if analyzed.flags.has_routes {
        out.push_str(
            r#"  const accParams = Object.create(null);
  const allTags = [];
  for (let i = 0; i < chain.length; i++) {
    const e = chain[i], pk = Object.keys(e.params);
    for (let j = 0; j < pk.length; j++) accParams[pk[j]] = e.params[pk[j]];
    e.ct = _resolveTagTpls(e.ct, accParams);
    e.inv = _resolveTagTpls(e.inv, accParams);
    for (let j = 0; j < e.ct.length; j++) allTags.push(e.ct[j]);
  }
  const chainArr = new Array(chain.length);
  for (let i = 0; i < chain.length; i++) chainArr[i] = _chainEntryJson(chain[i]);
  const dedupTags = [];
  if (allTags.length > 0) {
    const seenT = new Set();
    for (let i = 0; i < allTags.length; i++) {
      if (!seenT.has(allTags[i])) { seenT.add(allTags[i]); dedupTags.push(allTags[i]); }
    }
  }
"#,
        );
    } else {
        out.push_str("  const chainArr = []; const dedupTags = [];\n");
    }

    out.push_str(
        r#"  const styles = _collectStyleDelta(needed, clientInv, null, false);
  const sortedNeeded = _sortKeys(needed.slice());
  let tmplJson = "{", tw = false;
  for (let i = 0; i < sortedNeeded.length; i++) {
    const tag = sortedNeeded[i];
    const c = _COMP[tag], cf = c ? null : _CFRAG[tag];
    const tj = c ? c.tj : (cf ? cf.tj : "");
    const lt = c ? c.lt : "";
    if (!tj && !lt) continue;
    if (tw) tmplJson += ",";
    tw = true;
    tmplJson += JSON.stringify(tag) + ":" + (tj ? tj : JSON.stringify(lt));
  }
  tmplJson += "}";
  const stateJson = _writeSelectedState(s, surf.mode, surf.keys, events);
  // Emit fields in exact alphabetical order matching serde_json::Map, with "state" last.
  let out = "{", w = false;
  const f = (k, v) => { out += (w ? "," : "") + '"' + k + '":' + v; w = true; };
  if (_BUILD_ID) f("buildId", JSON.stringify(_BUILD_ID));
  if (dedupTags.length > 0) f("cacheTags", JSON.stringify(dedupTags));
  f("chain", _json(chainArr));
  f("componentStyles", styles.json);
  f("inventory", JSON.stringify(_encInv(updatedInv)));
  f("path", JSON.stringify(requestPath));
  if (_BUILD_ID) f("styleInventory", JSON.stringify(_styleInvHex(styles.resNames)));
  f("templates", tmplJson);
  f("state", stateJson);
  return out + "}";
}
"#,
    );
}

fn emit_render_component_templates(out: &mut String) {
    out.push_str(
        r#"export function renderComponentTemplates(componentTags, inventoryHex = "") {
  const clientInv = _parseInv(inventoryHex);
  const updatedInv = clientInv.slice();
  const seen = new Set();
  const needed = [];
  for (let i = 0; i < componentTags.length; i++) {
    const tag = componentTags[i];
    if (seen.has(tag)) continue;
    seen.add(tag);
    const idx = _CIDX[tag];
    if (idx !== undefined) {
      if (!_hasBit(clientInv, idx)) needed.push(tag);
      _setBit(updatedInv, idx);
    } else {
      needed.push(tag);
    }
  }
  const styles = _collectStyleDelta(needed, clientInv, null, false);
  const sorted = needed.slice().sort();
  let tmplJson = "{", tw = false;
  for (let i = 0; i < sorted.length; i++) {
    const tag = sorted[i];
    const c = _COMP[tag], cf = c ? null : _CFRAG[tag];
    const tj = c ? c.tj : (cf ? cf.tj : "");
    const lt = c ? c.lt : "";
    if (!tj && !lt) continue;
    if (tw) tmplJson += ",";
    tw = true;
    tmplJson += JSON.stringify(tag) + ":" + (tj ? tj : JSON.stringify(lt));
  }
  tmplJson += "}";
  let out = "{", w = false;
  const f = (k, v) => { out += (w ? "," : "") + '"' + k + '":' + v; w = true; };
  if (_BUILD_ID) f("buildId", JSON.stringify(_BUILD_ID));
  f("componentStyles", styles.json);
  f("inventory", JSON.stringify(_encInv(updatedInv)));
  if (_BUILD_ID) f("styleInventory", JSON.stringify(_styleInvHex(styles.resNames)));
  f("templates", tmplJson);
  return out + "}";
}
"#,
    );
}
