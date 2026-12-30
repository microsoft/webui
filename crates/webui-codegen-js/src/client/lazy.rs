// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Split dynamic-`import()` ES module emission for `<if lazy>` regions.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use webui_protocol::{ClientFragmentData, WebUIProtocol};

use crate::client::expr::RuntimeImports;
use crate::client::styles::{
    append_component_styles_binding, emit_multi_style_imports, register_style_runtime_imports,
    ComponentStylePlan, MultiStyleImportSpec, StyleUnitInfo,
};
use crate::client::{
    compile_inlined_component, emit_block, graph, parse_meta, ComponentEmitCtx, InlineOwner,
    JsClientFile, MultiCompModuleState,
};
use crate::js_str::push_js_string;
use crate::CodegenError;

/// Relative path of the emitted `<if lazy>` dynamic loader index (when lazy regions exist).
pub const AOT_LAZY_MODULE_PATH: &str = "aot/lazy.client.mjs";

pub(crate) struct LazyPlanCtx<'a> {
    pub(crate) known_components: &'a BTreeSet<&'a str>,
    pub(crate) trivial_empty_hosts: &'a BTreeSet<&'a str>,
    pub(crate) style_units: &'a BTreeMap<String, StyleUnitInfo>,
    pub(crate) comp_style_plans: &'a BTreeMap<String, ComponentStylePlan>,
    pub(crate) lazy_scripts: &'a BTreeMap<String, Vec<(String, String)>>,
    pub(crate) template_jsons: &'a HashMap<String, String>,
}

pub(crate) struct OwnerLazyEntry {
    pub(crate) region_id: String,
    pub(crate) slug: String,
    pub(crate) owner_tag: String,
    pub(crate) trigger: u8,
    pub(crate) paths: Vec<String>,
    pub(crate) hrefs: Vec<String>,
    pub(crate) scripts: Vec<(String, String)>,
}

pub(crate) struct PlannedLazyRegion {
    pub(crate) region_id: String,
    pub(crate) slug: String,
    pub(crate) owner_tag: String,
    pub(crate) is_entry: bool,
    pub(crate) needs_owner_blocks: bool,
    pub(crate) eager_ext_ids: Vec<String>,
    pub(crate) lazy_deps: Vec<String>,
    pub(crate) comp_deps: Vec<String>,
    pub(crate) meta: parse_meta::ComponentMeta,
    pub(crate) hrefs: Vec<String>,
}

pub(crate) struct LazyPlan {
    pub(crate) regions: Vec<PlannedLazyRegion>,
    pub(crate) slug_by_id: HashMap<String, String>,
    pub(crate) trigger_map: HashMap<String, LazyTriggerInfo>,
    pub(crate) has_orphan_lazy: bool,
    pub(crate) owner_exported_blocks: HashMap<String, BTreeSet<usize>>,
    pub(crate) owner_lazy: HashMap<String, Vec<OwnerLazyEntry>>,
}

/// Adjust a module specifier emitted relative to `aot/` so it resolves identically
/// from a subdirectory (`aot/components/`, `aot/routes/`, `aot/lazy/`).
fn adjust_specifier_for_subdir(spec: &str, in_subdir: bool) -> String {
    if !in_subdir {
        return spec.to_owned();
    }
    if let Some(rest) = spec.strip_prefix("./") {
        format!("../{rest}")
    } else if spec.starts_with("../") {
        format!("../{spec}")
    } else {
        spec.to_owned()
    }
}

/// Module-level interned stylesheet href table shared across `_rll` calls in one JS module.
#[derive(Default)]
pub(crate) struct LazyHrefPool {
    pub(crate) hrefs: Vec<String>,
    index: HashMap<String, usize>,
}

impl LazyHrefPool {
    pub(crate) fn intern(&mut self, href: &str) -> usize {
        if let Some(&idx) = self.index.get(href) {
            return idx;
        }
        let idx = self.hrefs.len();
        self.hrefs.push(href.to_owned());
        self.index.insert(href.to_owned(), idx);
        idx
    }

    pub(crate) fn emit_const(&self, out: &mut String) {
        if self.hrefs.is_empty() {
            return;
        }
        out.push_str("const _lh=[");
        for (i, h) in self.hrefs.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            push_js_string(out, h);
        }
        out.push_str("];\n");
    }
}

fn region_has_owner_prefix(region_id: &str, owner_tag: &str) -> bool {
    region_id
        .strip_prefix(owner_tag)
        .is_some_and(|rest| rest.starts_with("::"))
}

struct LazyMetaSpec<'a> {
    region_id: &'a str,
    owner_tag: &'a str,
    trigger: u8,
    paths: &'a [String],
}

fn emit_compact_lazy_meta_value(
    out: &mut String,
    spec: &LazyMetaSpec<'_>,
    hrefs: (&[String], Option<&mut LazyHrefPool>),
) {
    let (href_list, mut pool) = hrefs;
    let emit_t = spec.trigger != 4;
    let emit_o = !region_has_owner_prefix(spec.region_id, spec.owner_tag);
    if !emit_t && !emit_o && spec.paths.is_empty() && href_list.is_empty() {
        out.push('0');
        return;
    }
    out.push('{');
    let mut first = true;
    if emit_t {
        let _ = write!(out, "t:{}", spec.trigger);
        first = false;
    }
    if emit_o {
        if !first {
            out.push(',');
        }
        out.push_str("o:");
        push_js_string(out, spec.owner_tag);
        first = false;
    }
    if !spec.paths.is_empty() {
        if !first {
            out.push(',');
        }
        out.push_str("p:[");
        for (pi, p) in spec.paths.iter().enumerate() {
            if pi > 0 {
                out.push(',');
            }
            push_js_string(out, p);
        }
        out.push(']');
        first = false;
    }
    if !href_list.is_empty() {
        if !first {
            out.push(',');
        }
        out.push_str("s:[");
        for (hi, h) in href_list.iter().enumerate() {
            if hi > 0 {
                out.push(',');
            }
            if let Some(p) = pool.as_deref_mut() {
                let idx = p.intern(h);
                let _ = write!(out, "{idx}");
            } else {
                push_js_string(out, h);
            }
        }
        out.push(']');
    }
    out.push('}');
}

/// Emit per-component `_rll(...)` (and optional `_rls(...)`) statements inside
/// a component or inlined owner module so startup/route chunks never eagerly load
/// unrelated routes' lazy manifests.
pub(crate) fn emit_owner_lazy_statements(
    out: &mut String,
    entries: &[OwnerLazyEntry],
    ci_and_subdir: (usize, bool),
    mut shared_hrefs: Option<&mut LazyHrefPool>,
    imports: &mut RuntimeImports,
) {
    if entries.is_empty() {
        return;
    }
    let (ci, in_subdir) = ci_and_subdir;
    let lazy_prefix = if in_subdir { "../lazy/" } else { "./lazy/" };
    let mut local_pool: Option<LazyHrefPool> = None;
    let mut use_shared_pool = false;
    let total_hrefs: usize = entries.iter().map(|e| e.hrefs.len()).sum();
    if total_hrefs > 0 {
        if shared_hrefs.is_some() {
            use_shared_pool = true;
        } else {
            let mut uniq: HashSet<&str> = HashSet::with_capacity(total_hrefs);
            for e in entries {
                for h in &e.hrefs {
                    uniq.insert(h.as_str());
                }
            }
            if uniq.len() < total_hrefs {
                local_pool = Some(LazyHrefPool::default());
            }
        }
    }

    imports.need("_rll");
    out.push_str("_rll({");
    for (i, e) in entries.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_js_string(out, &e.region_id);
        let _ = write!(out, ":()=>import(\"{lazy_prefix}{}.client.mjs\")", e.slug);
    }
    out.push_str("},{");
    for (i, e) in entries.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_js_string(out, &e.region_id);
        out.push(':');
        let active_pool = if use_shared_pool {
            shared_hrefs.as_deref_mut()
        } else {
            local_pool.as_mut()
        };
        emit_compact_lazy_meta_value(
            out,
            &LazyMetaSpec {
                region_id: &e.region_id,
                owner_tag: &e.owner_tag,
                trigger: e.trigger,
                paths: &e.paths,
            },
            (&e.hrefs, active_pool),
        );
    }
    if use_shared_pool {
        out.push_str("},_lh);");
    } else if let Some(pool) = local_pool {
        out.push_str("},[");
        for (i, h) in pool.hrefs.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            push_js_string(out, h);
        }
        out.push_str("]);");
    } else {
        out.push_str("});");
    }

    let has_scripts = entries.iter().any(|e| !e.scripts.is_empty());
    if has_scripts {
        imports.need("_rls");
        let mut unique_scripts: BTreeMap<&str, (String, usize)> = BTreeMap::new();
        for e in entries {
            for (tag, spec) in &e.scripts {
                unique_scripts
                    .entry(tag.as_str())
                    .and_modify(|(_, c)| *c += 1)
                    .or_insert_with(|| (adjust_specifier_for_subdir(spec, in_subdir), 1));
            }
        }
        let share_table = unique_scripts.values().any(|(_, c)| *c >= 2);
        if share_table {
            let _ = write!(out, "const _ls{ci}={{");
            for (i, (tag, (spec, _))) in unique_scripts.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                push_js_string(out, tag);
                out.push_str(":()=>import(");
                push_js_string(out, spec);
                out.push(')');
            }
            out.push_str("};");
        }
        out.push_str("_rls({");
        let mut first = true;
        for e in entries {
            if e.scripts.is_empty() {
                continue;
            }
            if !first {
                out.push(',');
            }
            first = false;
            push_js_string(out, &e.region_id);
            out.push_str(":[");
            for (si, (tag, spec)) in e.scripts.iter().enumerate() {
                if si > 0 {
                    out.push(',');
                }
                if share_table {
                    let _ = write!(out, "_ls{ci}[");
                    push_js_string(out, tag);
                    out.push(']');
                } else {
                    let adj = adjust_specifier_for_subdir(spec, in_subdir);
                    out.push_str("()=>import(");
                    push_js_string(out, &adj);
                    out.push(')');
                }
            }
            out.push(']');
        }
        out.push_str("});");
    }
}

pub(crate) struct LazyTriggerInfo {
    pub(crate) trigger: u8,
    pub(crate) paths: Vec<String>,
}

fn collect_cond_triggers(
    meta: &parse_meta::ComponentMeta,
    out: &mut HashMap<String, LazyTriggerInfo>,
) {
    for block in std::iter::once(&meta.root).chain(meta.blocks.iter()) {
        for c in &block.conds {
            let parse_meta::BlockRef::External(id) = &c.target else {
                continue;
            };
            let mut roots: Vec<String> = Vec::new();
            for &pi in &c.cond.paths {
                if let Some(ps) = meta.paths.get(pi) {
                    if let Some(&root) = ps.segments().first() {
                        if !root.is_empty() && !roots.iter().any(|r| r == root) {
                            roots.push(root.to_owned());
                        }
                    }
                }
            }
            out.entry(id.clone()).or_insert(LazyTriggerInfo {
                trigger: c.trigger,
                paths: roots,
            });
        }
    }
}

fn collect_region_link_hrefs(
    region_id: &str,
    comp_deps: &[String],
    ctx: &LazyPlanCtx<'_>,
) -> Vec<String> {
    let mut hrefs: Vec<String> = Vec::new();
    let mut visit = |owner: &str| {
        if let Some(plan) = ctx.comp_style_plans.get(owner) {
            for uid in &plan.unit_ids {
                if let Some(href) = ctx
                    .style_units
                    .get(uid)
                    .and_then(|u| u.link_href.as_deref())
                {
                    if !hrefs.iter().any(|h| h == href) {
                        hrefs.push(href.to_owned());
                    }
                }
            }
        }
    };
    visit(region_id);
    for dep in comp_deps {
        visit(dep);
    }
    hrefs
}

fn emit_lazy_meta_entry(
    out: &mut String,
    region_id: &str,
    owner_tag: &str,
    info: Option<&LazyTriggerInfo>,
    hrefs: (&[String], Option<&mut LazyHrefPool>),
) {
    let trigger = info.map_or(4, |t| t.trigger);
    let paths = info.map_or(&[][..], |t| t.paths.as_slice());
    out.push_str("  ");
    push_js_string(out, region_id);
    out.push(':');
    emit_compact_lazy_meta_value(
        out,
        &LazyMetaSpec {
            region_id,
            owner_tag,
            trigger,
            paths,
        },
        hrefs,
    );
    out.push_str(",\n");
}

pub(crate) fn plan_lazy_files(
    protocol: &WebUIProtocol,
    ctx: &LazyPlanCtx<'_>,
) -> Result<LazyPlan, CodegenError> {
    let mut owner_exported_blocks: HashMap<String, BTreeSet<usize>> = HashMap::new();
    let mut owner_lazy: HashMap<String, Vec<OwnerLazyEntry>> = HashMap::new();
    if protocol.client_fragments.is_empty() {
        return Ok(LazyPlan {
            regions: Vec::new(),
            slug_by_id: HashMap::new(),
            trigger_map: HashMap::new(),
            has_orphan_lazy: false,
            owner_exported_blocks,
            owner_lazy,
        });
    }

    let ordered: BTreeMap<&str, &ClientFragmentData> = protocol
        .client_fragments
        .iter()
        .filter(|(id, _)| ctx.template_jsons.get(*id).is_some_and(|j| !j.is_empty()))
        .map(|(id, frag)| (id.as_str(), frag))
        .collect();
    if ordered.is_empty() {
        return Ok(LazyPlan {
            regions: Vec::new(),
            slug_by_id: HashMap::new(),
            trigger_map: HashMap::new(),
            has_orphan_lazy: false,
            owner_exported_blocks,
            owner_lazy,
        });
    }

    let mut trigger_map: HashMap<String, LazyTriggerInfo> = HashMap::new();
    for tag in protocol.components.keys() {
        if let Some(json) = ctx.template_jsons.get(tag).filter(|j| !j.is_empty()) {
            if let Ok(meta) = parse_meta::parse_component_meta(tag, json) {
                collect_cond_triggers(&meta, &mut trigger_map);
            }
        }
    }

    let mut used_slugs: HashSet<String> = HashSet::with_capacity(ordered.len());
    let mut slug_by_id: HashMap<String, String> = HashMap::with_capacity(ordered.len());
    for &region_id in ordered.keys() {
        let base = graph::sanitize_file_stem(region_id, "lazy");
        let slug = graph::unique_slug(&base, &mut used_slugs);
        slug_by_id.insert(region_id.to_owned(), slug);
    }

    let mut regions: Vec<PlannedLazyRegion> = Vec::with_capacity(ordered.len());
    for (&region_id, &frag) in &ordered {
        let frag_json = ctx.template_jsons.get(region_id).map_or("", String::as_str);
        let meta = parse_meta::parse_component_meta(region_id, frag_json)?;
        collect_cond_triggers(&meta, &mut trigger_map);
        let (owner_refs, eager_ext_ids) = collect_fragment_block_refs(&meta, &ordered);
        let owner_tag = meta.owner.as_deref().unwrap_or(frag.owner.as_str());
        let needs_owner_blocks = !owner_refs.is_empty();
        if needs_owner_blocks {
            if !ctx.known_components.contains(owner_tag) {
                return Err(CodegenError::InvalidProtocol(format!(
                    "lazy fragment <{region_id}> references owner block(s) on unknown component <{owner_tag}>"
                )));
            }
            owner_exported_blocks
                .entry(owner_tag.to_owned())
                .or_default()
                .extend(owner_refs);
        }

        let mut comp_set: BTreeSet<String> = BTreeSet::new();
        let mut lazy_deps: BTreeSet<String> = BTreeSet::new();
        for dep in &frag.dependencies {
            if ctx.known_components.contains(dep.as_str()) {
                comp_set.insert(dep.clone());
            } else if dep != region_id
                && slug_by_id.contains_key(dep.as_str())
                && !eager_ext_ids.iter().any(|e| e == dep)
            {
                lazy_deps.insert(dep.clone());
            }
        }
        let mut seeds: Vec<&str> = vec![region_id];
        for d in &comp_set {
            seeds.push(d.as_str());
        }
        let mut closure: BTreeSet<String> = BTreeSet::new();
        graph::collect_component_closure(protocol, &seeds, ctx.known_components, &mut closure);
        comp_set.extend(closure);
        comp_set.retain(|tag| !ctx.trivial_empty_hosts.contains(tag.as_str()));

        let dep_refs: Vec<&str> = comp_set.iter().map(String::as_str).collect();
        let comp_deps = graph::sort_parent_first(&dep_refs, protocol);
        let hrefs = collect_region_link_hrefs(region_id, &comp_deps, ctx);

        regions.push(PlannedLazyRegion {
            region_id: region_id.to_owned(),
            slug: slug_by_id[region_id].clone(),
            owner_tag: owner_tag.to_owned(),
            is_entry: frag.entry,
            needs_owner_blocks,
            eager_ext_ids,
            lazy_deps: lazy_deps.into_iter().collect(),
            comp_deps,
            meta,
            hrefs,
        });
    }

    let mut has_orphan_lazy = false;
    for r in &regions {
        if !r.is_entry {
            continue;
        }
        let info = trigger_map.get(&r.region_id);
        if ctx.known_components.contains(r.owner_tag.as_str()) {
            let scripts = ctx
                .lazy_scripts
                .get(&r.region_id)
                .cloned()
                .unwrap_or_default();
            owner_lazy
                .entry(r.owner_tag.clone())
                .or_default()
                .push(OwnerLazyEntry {
                    region_id: r.region_id.clone(),
                    slug: r.slug.clone(),
                    owner_tag: r.owner_tag.clone(),
                    trigger: info.map_or(4, |t| t.trigger),
                    paths: info.map_or_else(Vec::new, |t| t.paths.clone()),
                    hrefs: r.hrefs.clone(),
                    scripts,
                });
        } else {
            has_orphan_lazy = true;
        }
    }

    Ok(LazyPlan {
        regions,
        slug_by_id,
        trigger_map,
        has_orphan_lazy,
        owner_exported_blocks,
        owner_lazy,
    })
}

pub(crate) fn emit_lazy_files(
    plan: &LazyPlan,
    ctx: &ComponentEmitCtx<'_>,
    inline_owners: &HashMap<&str, InlineOwner>,
    lazy_scripts: &BTreeMap<String, Vec<(String, String)>>,
    files: &mut Vec<JsClientFile>,
) -> Result<(), CodegenError> {
    if plan.regions.is_empty() {
        return Ok(());
    }

    let has_scripts = lazy_scripts.values().any(|entries| !entries.is_empty());
    let mut loader_js = String::with_capacity(384 + plan.regions.len() * 96);
    loader_js.push_str("// Generated by WebUI AOT Client JS backend. Do not edit.\n");
    loader_js
        .push_str("// Bundler-splittable dynamic import() loaders for <if lazy> AOT regions.\n\n");
    if has_scripts {
        loader_js.push_str("import {_rll,_rls} from ");
    } else {
        loader_js.push_str("import {_rll} from ");
    }
    push_js_string(&mut loader_js, ctx.runtime_spec);
    loader_js.push_str(";\n\nexport const lazyLoaders={\n");

    let mut meta_js = String::with_capacity(128 + plan.regions.len() * 96);
    meta_js.push_str("export const lazyMeta={\n");
    let mut index_href_pool = {
        let mut total = 0usize;
        let mut uniq: HashSet<&str> = HashSet::new();
        for r in &plan.regions {
            if r.is_entry {
                total += r.hrefs.len();
                for h in &r.hrefs {
                    uniq.insert(h.as_str());
                }
            }
        }
        (uniq.len() < total).then(LazyHrefPool::default)
    };

    let region_decl = emit_lazy_region_declaration(ctx.runtime_spec);

    for r in &plan.regions {
        emit_one_lazy_region(r, plan, ctx, inline_owners, (&region_decl, files))?;
        if r.is_entry {
            loader_js.push_str("  ");
            push_js_string(&mut loader_js, &r.region_id);
            let _ = writeln!(loader_js, ":()=>import(\"./lazy/{}.client.mjs\"),", r.slug);
            emit_lazy_meta_entry(
                &mut meta_js,
                &r.region_id,
                &r.owner_tag,
                plan.trigger_map.get(&r.region_id),
                (&r.hrefs, index_href_pool.as_mut()),
            );
        }
    }

    meta_js.push_str("};\n");
    loader_js.push_str("};\n");
    if let Some(ref pool) = index_href_pool {
        pool.emit_const(&mut loader_js);
    }
    loader_js.push_str(&meta_js);
    let rll_call = if index_href_pool.is_some() {
        "_rll(lazyLoaders,lazyMeta,_lh);"
    } else {
        "_rll(lazyLoaders,lazyMeta);"
    };
    if has_scripts {
        let mut unique_scripts: BTreeMap<&str, &str> = BTreeMap::new();
        for entries in lazy_scripts.values() {
            for (tag, spec) in entries {
                unique_scripts.entry(tag.as_str()).or_insert(spec.as_str());
            }
        }
        loader_js.push_str("const _ls={\n");
        for (tag, spec) in &unique_scripts {
            loader_js.push_str("  ");
            push_js_string(&mut loader_js, tag);
            loader_js.push_str(":()=>import(");
            push_js_string(&mut loader_js, spec);
            loader_js.push_str("),\n");
        }
        loader_js.push_str("};\nexport const lazyRegionScripts={\n");
        for (region_id, entries) in lazy_scripts {
            if entries.is_empty() {
                continue;
            }
            loader_js.push_str("  ");
            push_js_string(&mut loader_js, region_id);
            loader_js.push_str(":[");
            for (i, (tag, _)) in entries.iter().enumerate() {
                if i > 0 {
                    loader_js.push(',');
                }
                loader_js.push_str("_ls[");
                push_js_string(&mut loader_js, tag);
                loader_js.push(']');
            }
            loader_js.push_str("],\n");
        }
        loader_js.push_str("};\n");
        let _ = writeln!(
            loader_js,
            "let _wired;\nexport function registerAotLazyLoaders(){{if(_wired)return;_wired=1;{rll_call}_rls(lazyRegionScripts);}}\nexport async function loadLazyAotRegion(id){{if(!Object.hasOwn(lazyLoaders,id))return false;const m=await lazyLoaders[id]();m.register();return true;}}"
        );
    } else {
        let _ = writeln!(
            loader_js,
            "let _wired;\nexport function registerAotLazyLoaders(){{if(_wired)return;_wired=1;{rll_call}}}\nexport async function loadLazyAotRegion(id){{if(!Object.hasOwn(lazyLoaders,id))return false;const m=await lazyLoaders[id]();m.register();return true;}}"
        );
    }
    files.push(JsClientFile {
        path: AOT_LAZY_MODULE_PATH.to_owned(),
        content: loader_js,
    });
    files.push(JsClientFile {
        path: "aot/lazy.client.d.mts".to_owned(),
        content: emit_lazy_index_declaration(ctx.runtime_spec),
    });

    Ok(())
}

fn emit_one_lazy_region(
    r: &PlannedLazyRegion,
    plan: &LazyPlan,
    ctx: &ComponentEmitCtx<'_>,
    inline_owners: &HashMap<&str, InlineOwner>,
    out_decl_and_files: (&str, &mut Vec<JsClientFile>),
) -> Result<(), CodegenError> {
    let (region_decl, files) = out_decl_and_files;
    let mut external_blocks: HashMap<String, String> =
        HashMap::with_capacity(r.eager_ext_ids.len());
    for (ei, ext_id) in r.eager_ext_ids.iter().enumerate() {
        external_blocks.insert(ext_id.clone(), format!("_eb{ei}"));
    }

    let mut mod_state = MultiCompModuleState::default();
    mod_state.imports.need("_rlz");
    let mut body = String::with_capacity(1024);
    let has_lbs = emit_block::emit_lazy_fragment(
        &mut body,
        &r.meta,
        &external_blocks,
        &mut mod_state.fn_pools,
        &mut mod_state.imports,
    )?;

    let style_plan = ctx.comp_style_plans.get(&r.region_id);
    register_style_runtime_imports(style_plan, ctx.style_units, &mut mod_state.imports);
    mod_state.record_style_plan(style_plan, ctx.style_units);

    let mut imported_deps: Vec<(usize, &str)> = Vec::new();
    let mut inlined_bodies = String::new();
    let mut reg_stmts = String::new();
    let mut next_ci = 1usize;

    for tag in &r.comp_deps {
        let is_sole_owner = inline_owners
            .get(tag.as_str())
            .is_some_and(|o| matches!(o, InlineOwner::Lazy(id) if id == &r.region_id));
        if is_sole_owner {
            let inlined = compile_inlined_component(tag, next_ci, true, ctx, &mut mod_state)?;
            next_ci += 1;
            inlined_bodies.push_str(&inlined.body);
            reg_stmts.push_str(&inlined.reg_stmt);
        } else {
            let di = imported_deps.len();
            imported_deps.push((di, tag.as_str()));
            let _ = write!(reg_stmts, "_d{di}();");
        }
    }

    let mut mod_js = String::with_capacity(
        body.len()
            + inlined_bodies.len()
            + 384
            + (imported_deps.len() + r.lazy_deps.len() + r.eager_ext_ids.len()) * 64,
    );
    mod_js.push_str("// Generated by WebUI AOT Client JS backend. Do not edit.\n");
    mod_js.push_str("// Zero-eval, strict CSP & Trusted Types compliant lazy <if> ES module.\n\n");
    mod_state.imports.emit_import(&mut mod_js, ctx.runtime_spec);
    emit_multi_style_imports(
        &mut mod_js,
        &MultiStyleImportSpec {
            include_build_id: mod_state.needs_build_id,
            needs_css_strategy: mod_state.needs_css_strategy,
            in_subdir: true,
            standalone_ids: &mod_state.standalone_style_ids,
            shared_link_ids: &mod_state.shared_link_ids,
        },
        ctx.style_units,
    );
    if r.needs_owner_blocks {
        let owner_stem = ctx
            .component_stems
            .get(r.owner_tag.as_str())
            .map_or(r.owner_tag.as_str(), String::as_str);
        let _ = writeln!(
            mod_js,
            "import {{_eb as _ownerBlocks}} from \"../components/{owner_stem}.client.mjs\";"
        );
    }
    for (di, tag) in &imported_deps {
        let stem = ctx.component_stems.get(tag).map_or(*tag, String::as_str);
        let _ = writeln!(
            mod_js,
            "import {{register as _d{di}}} from \"../components/{stem}.client.mjs\";"
        );
    }
    mod_state.lazy_hrefs.emit_const(&mut mod_js);
    for (ei, ext_id) in r.eager_ext_ids.iter().enumerate() {
        if let Some(ext_slug) = plan.slug_by_id.get(ext_id.as_str()) {
            let _ = writeln!(
                mod_js,
                "import {{block as _eb{ei},register as _er{ei}}} from \"./{ext_slug}.client.mjs\";"
            );
        }
    }
    for (li, dep_id) in r.lazy_deps.iter().enumerate() {
        if let Some(dep_slug) = plan.slug_by_id.get(dep_id.as_str()) {
            let _ = writeln!(
                mod_js,
                "import {{register as _l{li}}} from \"./{dep_slug}.client.mjs\";"
            );
        }
    }
    mod_state.fn_pools.emit_decls(&mut mod_js);
    mod_js.push_str(&inlined_bodies);
    mod_js.push_str(&body);
    append_component_styles_binding(
        &mut mod_js,
        ("export const componentStyles", &r.region_id),
        style_plan,
        ctx.style_units,
        &mod_state.standalone_style_ids,
    );
    mod_js.push_str("export const regionId=");
    push_js_string(&mut mod_js, &r.region_id);
    mod_js.push_str(
        ";\nexport const block=_b0_r;\nlet _done;\nexport function register(){if(_done)return;_done=1;",
    );
    mod_js.push_str(&reg_stmts);
    for ei in 0..r.eager_ext_ids.len() {
        let _ = write!(mod_js, "_er{ei}();");
    }
    for li in 0..r.lazy_deps.len() {
        let _ = write!(mod_js, "_l{li}();");
    }
    match (has_lbs, style_plan.is_some()) {
        (true, true) => mod_js.push_str("_rlz(regionId,_b0_r,_lbs,componentStyles);}\n"),
        (true, false) => mod_js.push_str("_rlz(regionId,_b0_r,_lbs);}\n"),
        (false, true) => mod_js.push_str("_rlz(regionId,_b0_r,0,componentStyles);}\n"),
        (false, false) => mod_js.push_str("_rlz(regionId,_b0_r);}\n"),
    }

    files.push(JsClientFile {
        path: format!("aot/lazy/{}.client.mjs", r.slug),
        content: mod_js,
    });
    files.push(JsClientFile {
        path: format!("aot/lazy/{}.client.d.mts", r.slug),
        content: region_decl.to_owned(),
    });
    Ok(())
}

fn collect_fragment_block_refs(
    meta: &parse_meta::ComponentMeta,
    ordered: &BTreeMap<&str, &ClientFragmentData>,
) -> (BTreeSet<usize>, Vec<String>) {
    let mut owner_refs: BTreeSet<usize> = BTreeSet::new();
    let mut eager_ext_set: BTreeSet<String> = BTreeSet::new();
    let mut inspect = |target: &parse_meta::BlockRef| match target {
        parse_meta::BlockRef::Owner(idx) => {
            owner_refs.insert(*idx);
        }
        parse_meta::BlockRef::External(id) => {
            if ordered.get(id.as_str()).is_some_and(|frag| !frag.entry) {
                eager_ext_set.insert(id.clone());
            }
        }
        parse_meta::BlockRef::Local(_) => {}
    };
    for block in std::iter::once(&meta.root).chain(meta.blocks.iter()) {
        for c in &block.conds {
            inspect(&c.target);
        }
        for r in &block.repeats {
            inspect(&r.target);
        }
    }
    (owner_refs, eager_ext_set.into_iter().collect())
}

fn emit_lazy_region_declaration(runtime_spec: &str) -> String {
    let mut out = String::with_capacity(320);
    out.push_str(
        "// Generated by WebUI AOT Client JS backend. Do not edit.\n\nimport type { AotBlockSpec } from ",
    );
    push_js_string(&mut out, runtime_spec);
    out.push_str(
        ";\n\n/** Compiler-assigned lazy <if> region identity. */\nexport const regionId: string;\n\n/** Compiled monomorphic AOT block descriptor for this lazy region. */\nexport const block: AotBlockSpec;\n\n/** Idempotently register this lazy block and its dependent components. */\nexport function register(): void;\n",
    );
    out
}

fn emit_lazy_index_declaration(runtime_spec: &str) -> String {
    let mut out = String::with_capacity(420);
    out.push_str(
        "// Generated by WebUI AOT Client JS backend. Do not edit.\n\nimport type { AotBlockSpec } from ",
    );
    push_js_string(&mut out, runtime_spec);
    out.push_str(
        ";\n\nexport interface AotLazyModule {\n  readonly regionId: string;\n  readonly block: AotBlockSpec;\n  register(): void;\n}\n\n/** Dynamic import() map keyed by lazy <if> region ID. */\nexport const lazyLoaders: Readonly<Record<string, () => Promise<AotLazyModule>>>;\n\n/** Register all dynamic <if lazy> loaders with the AOT runtime. */\nexport function registerAotLazyLoaders(): void;\n\n/** Preload and register a specific lazy <if> region module by ID. */\nexport function loadLazyAotRegion(id: string): Promise<boolean>;\n",
    );
    out
}
