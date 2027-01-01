// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Per-route split AOT client ES module and hierarchical loader emission.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use crate::client::styles::{emit_multi_style_imports, MultiStyleImportSpec};
use crate::client::{
    collect_i18n_scopes_for_tags, compile_inlined_component, graph, push_js_string_array,
    ComponentEmitCtx, InlineOwner, JsClientFile, MultiCompModuleState, AOT_ROUTES_MODULE_PATH,
};
use crate::js_str::push_js_string;
use crate::CodegenError;

pub(crate) struct PlannedRouteModule {
    pub(crate) slug: String,
    pub(crate) primary_path: String,
    pub(crate) rel_path: String,
    pub(crate) components: Vec<String>,
}

pub(crate) struct RouteLoadersPlan {
    pub(crate) unique_modules: Vec<PlannedRouteModule>,
    pub(crate) route_loader_idx: Vec<Option<usize>>,
}

pub(crate) struct RouteEmitOutput {
    pub(crate) routes_entry: Option<String>,
    pub(crate) route_modules: BTreeMap<String, Vec<String>>,
}

pub(crate) fn plan_route_loaders(
    module_graph: &graph::ClientModuleGraph,
    trivial_empty_hosts: &BTreeSet<&str>,
) -> RouteLoadersPlan {
    let mut unique_modules: Vec<PlannedRouteModule> = Vec::new();
    let mut dedup_loaders: HashMap<Vec<String>, usize> = HashMap::new();
    let mut route_loader_idx: Vec<Option<usize>> = Vec::with_capacity(module_graph.routes.len());

    for route in &module_graph.routes {
        let active_comps: Vec<String> = route
            .components
            .iter()
            .filter(|tag| !trivial_empty_hosts.contains(tag.as_str()))
            .cloned()
            .collect();
        let idx = if active_comps.is_empty() {
            None
        } else if let Some(&existing) = dedup_loaders.get(&active_comps) {
            Some(existing)
        } else {
            let new_idx = unique_modules.len();
            let rel_path = format!("aot/routes/{}.client.mjs", route.slug);
            unique_modules.push(PlannedRouteModule {
                slug: route.slug.clone(),
                primary_path: route.path.clone(),
                rel_path,
                components: active_comps.clone(),
            });
            dedup_loaders.insert(active_comps, new_idx);
            Some(new_idx)
        };
        route_loader_idx.push(idx);
    }

    RouteLoadersPlan {
        unique_modules,
        route_loader_idx,
    }
}

const DERIVED_ROUTE_LOADERS_JS: &str = "\
function _j(b,c){b=b||\"/\";if(!c)return b;if(c[0]===\"/\")return c;if(c.startsWith(\"./\"))c=c.slice(2);return !c?b:(b.endsWith(\"/\")?b:b+\"/\")+c;}\n\
function _bL(){const o={},n=p=>()=>Promise.resolve({routePath:p,registerRoute(){}}),m=(p,a)=>()=>Promise.all(a.map(i=>_l[i]())).then(ms=>({routePath:p,registerRoute(){_rb(()=>{for(let i=0;i<ms.length;i++)ms[i].registerRoute();});}})),stk=[];for(let g=_rootGroups.length-1;g>=0;g--){const grp=_rootGroups[g];for(let i=grp.length-1;i>=0;i--)stk.push(grp[i],\"\",[]);}while(stk.length){const ch=stk.pop(),bp=stk.pop(),idx=stk.pop(),r=_routes[idx],fp=_j(bp,r[0]),li=r[2],nc=li>=0&&!ch.includes(li)?ch.concat(li):ch;if(!Object.hasOwn(o,fp))o[fp]=!nc.length?n(fp):nc.length===1?_l[nc[0]]:m(fp,nc);const cgs=r[3];if(cgs)for(let g=cgs.length-1;g>=0;g--){const grp=cgs[g];for(let i=grp.length-1;i>=0;i--)stk.push(grp[i],fp,nc);}}return o;}\n\
export const routeLoaders=/*#__PURE__*/_bL();\n";

fn build_static_route_loaders_js(
    routes: &[graph::RouteModulePlan],
    route_loader_idx: &[Option<usize>],
) -> String {
    let mut exported_paths: HashSet<&str> = HashSet::with_capacity(routes.len());
    let mut entries: Vec<(&str, Vec<usize>)> = Vec::with_capacity(routes.len());
    let mut has_empty_chain = false;
    let mut has_multi_chain = false;
    for (idx, route) in routes.iter().enumerate() {
        if exported_paths.insert(route.path.as_str()) {
            let chain = collect_route_chain_loaders(routes, route_loader_idx, idx);
            if chain.is_empty() {
                has_empty_chain = true;
            } else if chain.len() > 1 {
                has_multi_chain = true;
            }
            entries.push((route.path.as_str(), chain));
        }
    }
    let mut out = String::with_capacity(128 + entries.len() * 32);
    if has_empty_chain {
        out.push_str("const _n=p=>()=>Promise.resolve({routePath:p,registerRoute(){}});\n");
    }
    if has_multi_chain {
        out.push_str(
            "const _c=(p,...a)=>()=>Promise.all(a.map(i=>_l[i]())).then(ms=>({routePath:p,registerRoute(){_rb(()=>{for(let i=0;i<ms.length;i++)ms[i].registerRoute();});}}));\n",
        );
    }
    out.push_str("export const routeLoaders={\n");
    for (path, chain) in entries {
        out.push_str("  ");
        push_js_string(&mut out, path);
        match chain.as_slice() {
            [] => {
                out.push_str(":_n(");
                push_js_string(&mut out, path);
                out.push_str("),\n");
            }
            [li] => {
                let _ = writeln!(out, ":_l[{li}],");
            }
            many => {
                out.push_str(":_c(");
                push_js_string(&mut out, path);
                for &li in many {
                    let _ = write!(out, ",{li}");
                }
                out.push_str("),\n");
            }
        }
    }
    out.push_str("};\n");
    out
}

fn collect_route_chain_loaders(
    routes: &[graph::RouteModulePlan],
    route_loader_idx: &[Option<usize>],
    route_idx: usize,
) -> Vec<usize> {
    let mut chain: Vec<usize> = Vec::new();
    let mut cur = Some(route_idx);
    let mut steps = 0usize;
    while let Some(idx) = cur {
        if steps > routes.len() {
            break;
        }
        steps += 1;
        if let Some(li) = route_loader_idx[idx] {
            chain.push(li);
        }
        cur = routes[idx].parent;
    }
    chain.reverse();
    let mut deduped: Vec<usize> = Vec::with_capacity(chain.len());
    for li in chain {
        if !deduped.contains(&li) {
            deduped.push(li);
        }
    }
    deduped
}

pub(crate) fn emit_route_files(
    plan: &RouteLoadersPlan,
    module_graph: &graph::ClientModuleGraph,
    ctx: &ComponentEmitCtx<'_>,
    inline_owners: &HashMap<&str, InlineOwner>,
    files: &mut Vec<JsClientFile>,
) -> Result<RouteEmitOutput, CodegenError> {
    let routes = &module_graph.routes;
    if routes.is_empty() {
        return Ok(RouteEmitOutput {
            routes_entry: None,
            route_modules: BTreeMap::new(),
        });
    }
    let module_scopes: Vec<Vec<String>> = plan
        .unique_modules
        .iter()
        .map(|umod| {
            collect_i18n_scopes_for_tags(
                umod.components.iter().map(String::as_str),
                ctx.parsed_metas,
            )
        })
        .collect();
    let active_boundaries: Vec<String> = module_graph
        .boundary_components
        .iter()
        .filter(|tag| !ctx.trivial_empty_hosts.contains(tag.as_str()))
        .cloned()
        .collect();
    let boundary_scopes = if active_boundaries.is_empty() {
        Vec::new()
    } else {
        collect_i18n_scopes_for_tags(
            active_boundaries.iter().map(String::as_str),
            ctx.parsed_metas,
        )
    };
    let has_route_i18n = module_scopes.iter().any(|s| !s.is_empty());
    let has_any_i18n = has_route_i18n || !boundary_scopes.is_empty();

    let route_decl = emit_route_declaration();
    let mut loader_js = String::with_capacity(768 + routes.len() * 128);
    loader_js.push_str("// Generated by WebUI AOT Client JS backend. Do not edit.\n");
    loader_js
        .push_str("// Bundler-splittable dynamic import() loaders for per-route AOT modules.\n\n");
    if has_any_i18n {
        loader_js.push_str("import {_ip,_rb} from ");
    } else {
        loader_js.push_str("import {_rb} from ");
    }
    push_js_string(&mut loader_js, ctx.runtime_spec);
    loader_js.push_str(";\n");

    for (li, umod) in plan.unique_modules.iter().enumerate() {
        emit_one_route_module(li, umod, ctx, inline_owners, (route_decl, files))?;
    }
    emit_route_loader_array(
        &mut loader_js,
        &plan.unique_modules,
        &module_scopes,
        has_route_i18n,
    );

    let mut table_entries = String::with_capacity(routes.len() * 72);
    let mut route_modules: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (idx, route) in routes.iter().enumerate() {
        let loader_idx = plan.route_loader_idx[idx];
        let chain = collect_route_chain_loaders(routes, &plan.route_loader_idx, idx);
        if !chain.is_empty() {
            route_modules.entry(route.path.clone()).or_insert_with(|| {
                chain
                    .iter()
                    .map(|&li| plan.unique_modules[li].rel_path.clone())
                    .collect()
            });
        }
        table_entries.push_str("  [");
        push_js_string(&mut table_entries, &route.raw_path);
        match loader_idx {
            Some(li) => {
                let _ = write!(table_entries, ",{},{li}", u8::from(route.exact));
            }
            None => {
                let _ = write!(table_entries, ",{},-1", u8::from(route.exact));
            }
        }
        if !route.child_groups.is_empty() {
            table_entries.push(',');
            push_route_groups_literal(&mut table_entries, &route.child_groups);
        }
        table_entries.push_str("],\n");
    }

    loader_js.push_str("];\nconst _d=new Set();\nconst _rootGroups=");
    push_route_groups_literal(&mut loader_js, &module_graph.root_groups);
    loader_js.push_str(";\nconst _routes=[\n");
    loader_js.push_str(&table_entries);
    let has_boundaries = !active_boundaries.is_empty();
    if has_boundaries {
        emit_boundary_module(&active_boundaries, ctx, inline_owners, (route_decl, files))?;
    }

    loader_js.push_str("];\n");
    let static_route_loaders = build_static_route_loaders_js(routes, &plan.route_loader_idx);
    if static_route_loaders.len() <= DERIVED_ROUTE_LOADERS_JS.len() {
        loader_js.push_str(&static_route_loaders);
    } else {
        loader_js.push_str(DERIVED_ROUTE_LOADERS_JS);
    }
    loader_js.push_str(
        "function _segs(p){const s=p.split(\"/\");const o=[];for(let i=0;i<s.length;i++)if(s[i])o.push(s[i]);return o;}\n\
function _validSeg(s){if(!s.includes(\"%\"))return s!==\"..\"&&!s.includes(\"\\0\");try{const d=decodeURIComponent(s);return d!==\"..\"&&!d.includes(\"\\0\");}catch{return false;}}\n\
function _matchOne(pat,ps,base,ex){const rel=!pat||!pat.startsWith(\"/\"),off=rel?base:0;if(off>ps.length)return null;const ks=_segs(pat.startsWith(\"./\")?pat.slice(2):pat);let spec=off,ri=off;for(let pi=0;pi<ks.length;pi++){const seg=ks[pi];if(seg[0]===\"*\"){for(;ri<ps.length;ri++)if(!_validSeg(ps[ri]))return null;}else if(seg[0]===\":\"&&seg.endsWith(\"?\")){if(ri<ps.length){if(!_validSeg(ps[ri]))return null;ri++;}}else if(seg[0]===\":\"){if(ri>=ps.length||!_validSeg(ps[ri]))return null;ri++;}else{if(ri>=ps.length||ps[ri]!==seg)return null;spec++;ri++;}}if(ex&&ri<ps.length)return null;return [spec,ri];}\n\
function _pick(grp,ps,base){let win=-1,wSpec=-1,wCons=base;for(let i=0;i<grp.length;i++){const idx=grp[i],e=_routes[idx],m=_matchOne(e[0],ps,base,e[1]);if(m&&m[0]>wSpec){win=idx;wSpec=m[0];wCons=m[1];}}return win<0?null:[win,wCons];}\n\
function _matchLoaders(p){const ps=_segs(p),out=[],stk=[];for(let g=_rootGroups.length-1;g>=0;g--){const hit=_pick(_rootGroups[g],ps,0);if(hit)stk.push(hit[0],hit[1]);}while(stk.length){const base=stk.pop(),idx=stk.pop(),c=_routes[idx],cgs=c[3];out.push(c[2]);if(cgs)for(let g=cgs.length-1;g>=0;g--){const hit=_pick(cgs[g],ps,base);if(hit)stk.push(hit[0],hit[1]);}}return out;}\n",
    );
    emit_route_runtime_tail(
        &mut loader_js,
        &active_boundaries,
        &boundary_scopes,
        has_route_i18n,
    );
    files.push(JsClientFile {
        path: AOT_ROUTES_MODULE_PATH.to_owned(),
        content: loader_js,
    });
    let mut declaration = emit_routes_index_declaration().to_owned();
    if has_any_i18n {
        declaration.push_str("\n/** Route and boundary scopes to retain, excluding entry, assets and lazy regions. */\nexport function getRouteI18nScopes(path: string): readonly string[];\n");
    }
    files.push(JsClientFile {
        path: "aot/routes.client.d.mts".to_owned(),
        content: declaration,
    });
    Ok(RouteEmitOutput {
        routes_entry: Some(AOT_ROUTES_MODULE_PATH.to_owned()),
        route_modules,
    })
}

fn emit_route_loader_array(
    out: &mut String,
    unique_modules: &[PlannedRouteModule],
    module_scopes: &[Vec<String>],
    has_route_i18n: bool,
) {
    if has_route_i18n {
        out.push_str("const _is=[");
        for (li, scopes) in module_scopes.iter().enumerate() {
            if li > 0 {
                out.push(',');
            }
            if scopes.is_empty() {
                out.push('0');
            } else {
                push_js_string_array(out, scopes);
            }
        }
        out.push_str("];\n");
    }
    out.push_str("const _l=[\n");
    for (li, umod) in unique_modules.iter().enumerate() {
        if has_route_i18n && !module_scopes[li].is_empty() {
            let _ = writeln!(
                out,
                "  ()=>Promise.all([import(\"./routes/{}.client.mjs\"),_ip(_is[{li}])]).then((r)=>r[0]),",
                umod.slug
            );
        } else {
            let _ = writeln!(out, "  ()=>import(\"./routes/{}.client.mjs\"),", umod.slug);
        }
    }
}

fn emit_route_runtime_tail(
    out: &mut String,
    active_boundaries: &[String],
    boundary_scopes: &[String],
    has_route_i18n: bool,
) {
    let has_boundaries = !active_boundaries.is_empty();
    let has_boundary_i18n = !boundary_scopes.is_empty();
    if has_boundaries {
        out.push_str("const _bt=");
        push_js_string_array(out, active_boundaries);
        if has_boundary_i18n {
            out.push_str(";const _bs=");
            push_js_string_array(out, boundary_scopes);
            // A registered tag cannot substitute for a collected translation scope.
            out.push_str(
                ";let _bp,_bd;const _lb=()=>(_bd?_ip(_bs):(_bp??=Promise.all([import(\"./routes/_boundaries.client.mjs\"),_ip(_bs)]).then(([m])=>{_rb(m.registerRoute);_bd=1;},(e)=>{_bp=void 0;throw e;})));if(typeof window<\"u\"){const w=window.__webui??={};w._lb=t=>_bt.includes(t)?_lb():void 0;w._lb.requiresData=true;}\n",
            );
        } else {
            out.push_str(
                ";let _bp;const _lb=()=>(_bp??=import(\"./routes/_boundaries.client.mjs\").then((m)=>{_rb(m.registerRoute);},(e)=>{_bp=void 0;throw e;}));if(typeof window<\"u\")(window.__webui??={})._lb=(t)=>(_bt.includes(t)?_lb():void 0);\n",
            );
        }
    }
    const NORMALIZE: &str = "let p=path,q=p.indexOf(\"?\");if(q>=0)p=p.slice(0,q);q=p.indexOf(\"#\");if(q>=0)p=p.slice(0,q);if(p.length>1&&p.endsWith(\"/\"))p=p.slice(0,-1);";
    if has_route_i18n || has_boundary_i18n {
        out.push_str("export function getRouteI18nScopes(path){if(typeof path!==\"string\"||!path.startsWith(\"/\"))return [];");
        // The shared boundary module may be used by pending/error views on
        // any route, even if the active component is not in the document yet.
        out.push_str(if has_boundary_i18n {
            "const ids=new Set(_bs);"
        } else {
            "const ids=new Set();"
        });
        if has_route_i18n {
            out.push_str(NORMALIZE);
            out.push_str("for(const x of _matchLoaders(p)){const s=_is[x];if(s)for(const id of s)ids.add(id);}");
        }
        out.push_str("return [...ids];}\n");
    }
    out.push_str("export async function loadRouteAotClient(path){if(typeof path!==\"string\"||!path.startsWith(\"/\"))return false;");
    out.push_str(NORMALIZE);
    if has_boundaries {
        out.push_str(if has_boundary_i18n {
            "const needB=typeof document<\"u\"&&_bt.some((t)=>document.querySelector(t));"
        } else {
            "const needB=!_bp&&typeof document<\"u\"&&_bt.some((t)=>document.querySelector(t));"
        });
    }
    out.push_str("const ls=_matchLoaders(p);if(!ls.length)");
    if has_boundaries {
        out.push_str("{if(needB)await _lb();return false;}");
    } else {
        out.push_str("return false;");
    }
    if has_route_i18n {
        out.push_str("const pend=[],reacq=[];for(let i=0;i<ls.length;i++){const x=ls[i];if(x<0)continue;if(!_d.has(x)){if(!pend.includes(x))pend.push(x);}else{const s=_is[x];if(s)for(let j=0;j<s.length;j++)reacq.push(s[j]);}}if(!pend.length&&!reacq.length)");
    } else {
        out.push_str("const pend=[];for(let i=0;i<ls.length;i++){const x=ls[i];if(x>=0&&!_d.has(x)&&!pend.includes(x))pend.push(x);}if(!pend.length)");
    }
    if has_boundaries {
        out.push_str("{if(needB)await _lb();return true;}");
    } else {
        out.push_str("return true;");
    }
    if has_boundaries || has_route_i18n {
        out.push_str("const tasks=pend.map((x)=>_l[x]());");
        if has_route_i18n {
            out.push_str("if(reacq.length)tasks.push(_ip(reacq));");
        }
        if has_boundaries {
            out.push_str("if(needB)tasks.push(_lb());");
        }
        out.push_str("const ms=await Promise.all(tasks);");
        if has_route_i18n {
            out.push_str("if(pend.length)");
        }
        out.push_str("_rb(()=>{for(let i=0;i<pend.length;i++){ms[i].registerRoute();_d.add(pend[i]);}});return true;}\n");
    } else {
        out.push_str("const ms=await Promise.all(pend.map((x)=>_l[x]()));_rb(()=>{for(let i=0;i<ms.length;i++){ms[i].registerRoute();_d.add(pend[i]);}});return true;}\n");
    }
}

fn emit_one_route_module(
    li: usize,
    umod: &PlannedRouteModule,
    ctx: &ComponentEmitCtx<'_>,
    inline_owners: &HashMap<&str, InlineOwner>,
    out_decl_and_files: (&str, &mut Vec<JsClientFile>),
) -> Result<(), CodegenError> {
    let (route_decl, files) = out_decl_and_files;
    let mut mod_state = MultiCompModuleState::default();
    let mut imported: Vec<(usize, &str)> = Vec::new();
    let mut inlined_bodies = String::new();
    let mut reg_stmts = String::new();
    let mut next_ci = 0usize;

    for tag in &umod.components {
        if inline_owners
            .get(tag.as_str())
            .is_some_and(|o| matches!(o, InlineOwner::Route(r) if *r == li))
        {
            if let Some(meta) = ctx.parsed_metas.get(tag.as_str()) {
                mod_state.fn_pools.add_ref_blocks(meta);
            }
            if let Some(entries) = ctx.owner_lazy.get(tag.as_str()) {
                mod_state.lazy_scripts.count_entries(entries, true);
            }
        }
    }

    for tag in &umod.components {
        let is_sole_owner = inline_owners
            .get(tag.as_str())
            .is_some_and(|o| matches!(o, InlineOwner::Route(r) if *r == li));
        if is_sole_owner {
            let inlined = compile_inlined_component(tag, next_ci, true, ctx, &mut mod_state)?;
            next_ci += 1;
            inlined_bodies.push_str(&inlined.body);
            reg_stmts.push_str(&inlined.reg_stmt);
        } else {
            let idx = imported.len();
            imported.push((idx, tag.as_str()));
            let _ = write!(reg_stmts, "_cr{idx}();");
        }
    }

    let mut lh_js = String::new();
    mod_state.lazy_hrefs.emit_const(
        &mut lh_js,
        ctx.shared_hrefs,
        &mut mod_state.shared_link_ids,
        &mut mod_state.shared_cf_ids,
    );

    let mut route_js =
        String::with_capacity(256 + inlined_bodies.len() + lh_js.len() + imported.len() * 64);
    route_js.push_str("// Generated by WebUI AOT Client JS backend. Do not edit.\n\n");
    mod_state
        .imports
        .emit_import(&mut route_js, ctx.runtime_spec);
    emit_multi_style_imports(
        &mut route_js,
        &MultiStyleImportSpec {
            include_build_id: mod_state.needs_build_id,
            needs_css_strategy: mod_state.needs_css_strategy,
            in_subdir: true,
            standalone_ids: &mod_state.standalone_style_ids,
            shared_link_ids: &mod_state.shared_link_ids,
            shared_cf_ids: &mod_state.shared_cf_ids,
        },
        ctx.style_units,
    );
    for (idx, tag) in &imported {
        let stem = ctx.component_stems.get(tag).map_or(*tag, String::as_str);
        let _ = writeln!(
            route_js,
            "import {{register as _cr{idx}}} from \"../components/{stem}.client.mjs\";"
        );
    }
    route_js.push_str(&lh_js);
    mod_state.lazy_scripts.emit_decls(&mut route_js);
    mod_state.fn_pools.emit_decls(&mut route_js);
    route_js.push_str(&inlined_bodies);
    route_js.push_str("\nexport const routePath=");
    push_js_string(&mut route_js, &umod.primary_path);
    route_js.push_str(";\nlet _done;\nexport function registerRoute(){if(_done)return;_done=1;");
    route_js.push_str(&reg_stmts);
    route_js.push_str("}\n");

    files.push(JsClientFile {
        path: umod.rel_path.clone(),
        content: route_js,
    });
    files.push(JsClientFile {
        path: format!("aot/routes/{}.client.d.mts", umod.slug),
        content: route_decl.to_owned(),
    });
    Ok(())
}

fn emit_boundary_module(
    components: &[String],
    ctx: &ComponentEmitCtx<'_>,
    inline_owners: &HashMap<&str, InlineOwner>,
    out_decl_and_files: (&str, &mut Vec<JsClientFile>),
) -> Result<(), CodegenError> {
    let (route_decl, files) = out_decl_and_files;
    let mut mod_state = MultiCompModuleState::default();
    let mut imported: Vec<(usize, &str)> = Vec::new();
    let mut inlined_bodies = String::new();
    let mut reg_stmts = String::new();
    let mut next_ci = 0usize;

    for tag in components {
        if inline_owners
            .get(tag.as_str())
            .is_some_and(|o| matches!(o, InlineOwner::Boundary))
        {
            if let Some(meta) = ctx.parsed_metas.get(tag.as_str()) {
                mod_state.fn_pools.add_ref_blocks(meta);
            }
            if let Some(entries) = ctx.owner_lazy.get(tag.as_str()) {
                mod_state.lazy_scripts.count_entries(entries, true);
            }
        }
    }

    for tag in components {
        let is_sole_owner = inline_owners
            .get(tag.as_str())
            .is_some_and(|o| matches!(o, InlineOwner::Boundary));
        if is_sole_owner {
            let inlined = compile_inlined_component(tag, next_ci, true, ctx, &mut mod_state)?;
            next_ci += 1;
            inlined_bodies.push_str(&inlined.body);
            reg_stmts.push_str(&inlined.reg_stmt);
        } else {
            let idx = imported.len();
            imported.push((idx, tag.as_str()));
            let _ = write!(reg_stmts, "_cr{idx}();");
        }
    }

    let mut lh_js = String::new();
    mod_state.lazy_hrefs.emit_const(
        &mut lh_js,
        ctx.shared_hrefs,
        &mut mod_state.shared_link_ids,
        &mut mod_state.shared_cf_ids,
    );

    let mut js =
        String::with_capacity(256 + inlined_bodies.len() + lh_js.len() + imported.len() * 64);
    js.push_str("// Generated by WebUI AOT Client JS backend. Do not edit.\n\n");
    mod_state.imports.emit_import(&mut js, ctx.runtime_spec);
    emit_multi_style_imports(
        &mut js,
        &MultiStyleImportSpec {
            include_build_id: mod_state.needs_build_id,
            needs_css_strategy: mod_state.needs_css_strategy,
            in_subdir: true,
            standalone_ids: &mod_state.standalone_style_ids,
            shared_link_ids: &mod_state.shared_link_ids,
            shared_cf_ids: &mod_state.shared_cf_ids,
        },
        ctx.style_units,
    );
    for (idx, tag) in &imported {
        let stem = ctx.component_stems.get(tag).map_or(*tag, String::as_str);
        let _ = writeln!(
            js,
            "import {{register as _cr{idx}}} from \"../components/{stem}.client.mjs\";"
        );
    }
    js.push_str(&lh_js);
    mod_state.lazy_scripts.emit_decls(&mut js);
    mod_state.fn_pools.emit_decls(&mut js);
    js.push_str(&inlined_bodies);
    js.push_str("\nexport const routePath=\"_boundaries\";\nlet _done;\nexport function registerRoute(){if(_done)return;_done=1;");
    js.push_str(&reg_stmts);
    js.push_str("}\n");

    files.push(JsClientFile {
        path: "aot/routes/_boundaries.client.mjs".to_owned(),
        content: js,
    });
    files.push(JsClientFile {
        path: "aot/routes/_boundaries.client.d.mts".to_owned(),
        content: route_decl.to_owned(),
    });
    Ok(())
}

fn push_route_groups_literal(out: &mut String, groups: &[Vec<usize>]) {
    out.push('[');
    for (gi, grp) in groups.iter().enumerate() {
        if gi > 0 {
            out.push(',');
        }
        out.push('[');
        for (ri, idx) in grp.iter().enumerate() {
            if ri > 0 {
                out.push(',');
            }
            let _ = write!(out, "{idx}");
        }
        out.push(']');
    }
    out.push(']');
}

const fn emit_route_declaration() -> &'static str {
    "// Generated by WebUI AOT Client JS backend. Do not edit.\n\n/** Normalized route path served by this split AOT route module. */\nexport const routePath: string;\n\n/** Idempotently register the non-entry AOT components used by this route. */\nexport function registerRoute(): void;\n"
}

const fn emit_routes_index_declaration() -> &'static str {
    "// Generated by WebUI AOT Client JS backend. Do not edit.\n\nexport interface AotRouteModule {\n  readonly routePath: string;\n  registerRoute(): void;\n}\n\n/** Dynamic import() map keyed by declared route pattern for per-route code splitting. */\nexport const routeLoaders: Readonly<Record<string, () => Promise<AotRouteModule>>>;\n\n/** Dynamically load and register the AOT client module matching `path` (concrete URL pathname or declared route pattern), returning whether a route matched. */\nexport function loadRouteAotClient(path: string): Promise<boolean>;\n"
}
