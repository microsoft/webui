// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Split dynamic-`import()` ES module emission for `<if lazy>` regions.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use webui_protocol::{ClientFragmentData, WebUIProtocol};

use crate::client::expr::RuntimeImports;
use crate::client::html_compact::HtmlStartNs;
use crate::client::styles::{
    append_component_styles_binding, emit_multi_style_imports, register_style_runtime_imports,
    ComponentStylePlan, MultiStyleImportSpec, SharedHrefTable, StyleUnitInfo,
};
use crate::client::{
    compile_inlined_component, emit_block, graph, parse_meta, push_js_string_array,
    ComponentEmitCtx, InlineOwner, JsClientFile, MultiCompModuleState,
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
    pub(crate) parsed_metas: &'a HashMap<&'a str, parse_meta::ComponentMeta>,
}

pub(crate) struct OwnerLazyEntry {
    pub(crate) region_id: String,
    pub(crate) slug: String,
    pub(crate) owner_tag: String,
    pub(crate) trigger: u8,
    pub(crate) paths: Vec<String>,
    pub(crate) hrefs: Vec<String>,
    pub(crate) scripts: Vec<(String, String)>,
    pub(crate) i18n_scopes: Vec<String>,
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
    pub(crate) i18n_scopes: Vec<String>,
}

pub(crate) struct LazyPlan {
    pub(crate) regions: Vec<PlannedLazyRegion>,
    pub(crate) slug_by_id: HashMap<String, String>,
    pub(crate) trigger_map: HashMap<String, LazyTriggerInfo>,
    pub(crate) has_orphan_lazy: bool,
    pub(crate) owner_exported_blocks: HashMap<String, BTreeSet<usize>>,
    pub(crate) owner_lazy: HashMap<String, Vec<OwnerLazyEntry>>,
    pub(crate) empty_global_externals: HashSet<String>,
    pub(crate) global_externals: HashSet<String>,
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

    pub(crate) fn emit_const(
        &self,
        out: &mut String,
        shared_hrefs: &SharedHrefTable,
        sm_ids: &mut BTreeSet<usize>,
        cf_ids: &mut BTreeSet<usize>,
    ) {
        if self.hrefs.is_empty() {
            return;
        }
        out.push_str("const _lh=[");
        for (i, h) in self.hrefs.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            shared_hrefs.emit_href_expr(out, h, sm_ids, cf_ids);
        }
        out.push_str("];\n");
    }
}

/// Module-level pool of lazy script dynamic `import()` thunks (`const _lN=()=>import(...);`),
/// emitting local bindings ONLY for script specifiers referenced `>= 2` times in the module
/// and inlining single-use script loaders directly inside `_rll` entries.
#[derive(Default)]
pub(crate) struct LazyScriptPool {
    counts: HashMap<String, usize>,
    locals: Vec<String>,
    local_idx: HashMap<String, usize>,
}

impl LazyScriptPool {
    pub(crate) fn count_entries(&mut self, entries: &[OwnerLazyEntry], in_subdir: bool) {
        for e in entries {
            for (_, spec) in &e.scripts {
                let adj = adjust_specifier_for_subdir(spec, in_subdir);
                *self.counts.entry(adj).or_insert(0) += 1;
            }
        }
    }

    pub(crate) fn emit_ref(&mut self, out: &mut String, spec: &str, in_subdir: bool) {
        let adj = adjust_specifier_for_subdir(spec, in_subdir);
        if self.counts.get(&adj).copied().unwrap_or(0) >= 2 {
            let idx = if let Some(&existing) = self.local_idx.get(&adj) {
                existing
            } else {
                let next = self.locals.len();
                self.locals.push(adj.clone());
                self.local_idx.insert(adj, next);
                next
            };
            let _ = write!(out, "_ls{idx}");
        } else {
            out.push_str("()=>import(");
            push_js_string(out, &adj);
            out.push(')');
        }
    }

    pub(crate) fn emit_decls(&self, out: &mut String) {
        for (idx, spec) in self.locals.iter().enumerate() {
            let _ = write!(out, "const _ls{idx}=()=>import(");
            push_js_string(out, spec);
            out.push_str(");\n");
        }
    }
}

fn region_has_owner_prefix(region_id: &str, owner_tag: &str) -> bool {
    region_id
        .strip_prefix(owner_tag)
        .is_some_and(|rest| rest.starts_with("::"))
}

struct LazyFlatEntryCtx<'a> {
    lazy_prefix: &'a str,
    in_subdir: bool,
    shared_hrefs: &'a SharedHrefTable,
    sm_ids: &'a mut BTreeSet<usize>,
    cf_ids: &'a mut BTreeSet<usize>,
    href_pool: Option<&'a mut LazyHrefPool>,
    script_pool: &'a mut LazyScriptPool,
}

fn emit_lazy_flat_entry(out: &mut String, e: &OwnerLazyEntry, ctx: &mut LazyFlatEntryCtx<'_>) {
    let mut paths_js = String::from("0");
    if !e.paths.is_empty() {
        paths_js.clear();
        paths_js.push('[');
        for (i, p) in e.paths.iter().enumerate() {
            if i > 0 {
                paths_js.push(',');
            }
            push_js_string(&mut paths_js, p);
        }
        paths_js.push(']');
    }

    let mut styles_js = String::from("0");
    if !e.hrefs.is_empty() {
        styles_js.clear();
        styles_js.push('[');
        for (i, h) in e.hrefs.iter().enumerate() {
            if i > 0 {
                styles_js.push(',');
            }
            if let Some(pool) = ctx.href_pool.as_deref_mut() {
                let idx = pool.intern(h);
                let _ = write!(styles_js, "{idx}");
            } else {
                ctx.shared_hrefs
                    .emit_href_expr(&mut styles_js, h, ctx.sm_ids, ctx.cf_ids);
            }
        }
        styles_js.push(']');
    }

    let mut scripts_js = String::from("0");
    if !e.scripts.is_empty() {
        scripts_js.clear();
        scripts_js.push('[');
        for (i, (_, spec)) in e.scripts.iter().enumerate() {
            if i > 0 {
                scripts_js.push(',');
            }
            ctx.script_pool
                .emit_ref(&mut scripts_js, spec, ctx.in_subdir);
        }
        scripts_js.push(']');
    }

    let trigger_js = if e.trigger != 4 {
        e.trigger.to_string()
    } else {
        "0".to_owned()
    };
    let mut owner_js = String::from("0");
    if !region_has_owner_prefix(&e.region_id, &e.owner_tag) {
        owner_js.clear();
        push_js_string(&mut owner_js, &e.owner_tag);
    }

    let slots = [paths_js, styles_js, scripts_js, trigger_js, owner_js];
    let mut end = slots.len();
    if e.i18n_scopes.is_empty() {
        while end > 0 && slots[end - 1] == "0" {
            end -= 1;
        }
    }

    out.push('[');
    push_js_string(out, &e.region_id);
    let _ = write!(
        out,
        ",()=>import(\"{}{}.client.mjs\")",
        ctx.lazy_prefix, e.slug
    );
    for slot in &slots[..end] {
        out.push(',');
        out.push_str(slot);
    }
    if !e.i18n_scopes.is_empty() {
        out.push(',');
        push_js_string_array(out, &e.i18n_scopes);
    }
    out.push(']');
}

pub(crate) struct OwnerLazyEmitCtx<'a> {
    pub(crate) in_subdir: bool,
    pub(crate) shared_hrefs: &'a SharedHrefTable,
    pub(crate) sm_ids: &'a mut BTreeSet<usize>,
    pub(crate) cf_ids: &'a mut BTreeSet<usize>,
    pub(crate) shared_pool: Option<&'a mut LazyHrefPool>,
    pub(crate) script_pool: &'a mut LazyScriptPool,
    pub(crate) imports: &'a mut RuntimeImports,
}

/// Emit one unified `_rll([...], _lh?)` statement inside a component or inlined owner module
/// (merging loaders, trigger metadata, styles, and deferred scripts with each region ID emitted once).
pub(crate) fn emit_owner_lazy_statements(
    out: &mut String,
    entries: &[OwnerLazyEntry],
    ctx: &mut OwnerLazyEmitCtx<'_>,
) {
    if entries.is_empty() {
        return;
    }
    let lazy_prefix = if ctx.in_subdir { "../lazy/" } else { "./lazy/" };
    let mut local_pool: Option<LazyHrefPool> = None;
    let mut use_shared_pool = false;
    let total_hrefs: usize = entries.iter().map(|e| e.hrefs.len()).sum();
    if total_hrefs > 0 {
        if ctx.shared_pool.is_some() {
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

    ctx.imports.need("_rll");
    out.push_str("_rll([");
    for (i, e) in entries.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let active_pool = if use_shared_pool {
            ctx.shared_pool.as_deref_mut()
        } else {
            local_pool.as_mut()
        };
        emit_lazy_flat_entry(
            out,
            e,
            &mut LazyFlatEntryCtx {
                lazy_prefix,
                in_subdir: ctx.in_subdir,
                shared_hrefs: ctx.shared_hrefs,
                sm_ids: ctx.sm_ids,
                cf_ids: ctx.cf_ids,
                href_pool: active_pool,
                script_pool: ctx.script_pool,
            },
        );
    }
    if use_shared_pool {
        out.push_str("],_lh);");
    } else if let Some(pool) = local_pool {
        out.push_str("],[");
        for (i, h) in pool.hrefs.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            ctx.shared_hrefs
                .emit_href_expr(out, h, ctx.sm_ids, ctx.cf_ids);
        }
        out.push_str("]);");
    } else {
        out.push_str("]);");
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
            empty_global_externals: HashSet::new(),
            global_externals: HashSet::new(),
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
            empty_global_externals: HashSet::new(),
            global_externals: HashSet::new(),
        });
    }

    let mut trigger_map: HashMap<String, LazyTriggerInfo> = HashMap::new();
    for tag in protocol.components.keys() {
        if let Some(meta) = ctx.parsed_metas.get(tag.as_str()) {
            collect_cond_triggers(meta, &mut trigger_map);
        } else if let Some(json) = ctx.template_jsons.get(tag).filter(|j| !j.is_empty()) {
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
        let mut meta = parse_meta::parse_component_meta(region_id, frag_json)?;
        meta.assign_messages(false)?;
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
            i18n_scopes: Vec::new(),
        });
    }

    compute_lazy_region_i18n_scopes(&mut regions, ctx.parsed_metas);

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
                    i18n_scopes: r.i18n_scopes.clone(),
                });
        } else {
            has_orphan_lazy = true;
        }
    }

    let empty_global_externals: HashSet<String> = regions
        .iter()
        .filter(|r| r.meta.root.is_empty_global_event_block())
        .map(|r| r.region_id.clone())
        .collect();
    let global_externals = compute_global_externals(&regions, ctx.parsed_metas);

    Ok(LazyPlan {
        regions,
        slug_by_id,
        trigger_map,
        has_orphan_lazy,
        owner_exported_blocks,
        owner_lazy,
        empty_global_externals,
        global_externals,
    })
}

fn compute_global_externals(
    regions: &[PlannedLazyRegion],
    parsed_metas: &HashMap<&str, parse_meta::ComponentMeta>,
) -> HashSet<String> {
    let mut global_externals: HashSet<String> = HashSet::new();
    let mut changed = true;
    while changed {
        changed = false;
        for r in regions {
            if global_externals.contains(&r.region_id) {
                continue;
            }
            let owner_blocks = parsed_metas
                .get(r.owner_tag.as_str())
                .map(|m| m.blocks.as_slice());
            if emit_block::block_tree_has_global_events(
                &r.meta.root,
                &r.meta.blocks,
                owner_blocks,
                &global_externals,
            ) {
                global_externals.insert(r.region_id.clone());
                changed = true;
            }
        }
    }
    global_externals
}

fn compute_lazy_region_i18n_scopes(
    regions: &mut [PlannedLazyRegion],
    parsed_metas: &HashMap<&str, parse_meta::ComponentMeta>,
) {
    if !regions.iter().any(|r| !r.meta.i18n.id.is_empty())
        && !parsed_metas.values().any(|meta| !meta.i18n.id.is_empty())
    {
        return;
    }
    let idx_by_id: HashMap<&str, usize> = regions
        .iter()
        .enumerate()
        .map(|(i, r)| (r.region_id.as_str(), i))
        .collect();
    let mut computed: Vec<Vec<String>> = Vec::with_capacity(regions.len());
    for start in 0..regions.len() {
        let mut scopes: BTreeSet<&str> = BTreeSet::new();
        let mut visited: HashSet<usize> = HashSet::new();
        let mut stack: Vec<usize> = vec![start];
        while let Some(ri) = stack.pop() {
            if !visited.insert(ri) {
                continue;
            }
            let r = &regions[ri];
            if !r.meta.i18n.id.is_empty() {
                scopes.insert(r.meta.i18n.id.as_str());
            }
            if r.needs_owner_blocks {
                if let Some(owner_meta) = parsed_metas.get(r.owner_tag.as_str()) {
                    if !owner_meta.i18n.id.is_empty() {
                        scopes.insert(owner_meta.i18n.id.as_str());
                    }
                }
            }
            for dep in &r.comp_deps {
                if let Some(dep_meta) = parsed_metas.get(dep.as_str()) {
                    if !dep_meta.i18n.id.is_empty() {
                        scopes.insert(dep_meta.i18n.id.as_str());
                    }
                }
            }
            for ext_id in &r.eager_ext_ids {
                if let Some(&ext_idx) = idx_by_id.get(ext_id.as_str()) {
                    stack.push(ext_idx);
                }
            }
            for dep_id in &r.lazy_deps {
                if let Some(&dep_idx) = idx_by_id.get(dep_id.as_str()) {
                    stack.push(dep_idx);
                }
            }
        }
        computed.push(scopes.into_iter().map(str::to_owned).collect());
    }
    for (region, scopes) in regions.iter_mut().zip(computed) {
        region.i18n_scopes = scopes;
    }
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

    let region_decl = emit_lazy_region_declaration(ctx.runtime_spec);
    let region_ns = compute_lazy_region_namespaces(plan, ctx);

    let mut index_entries: Vec<OwnerLazyEntry> = Vec::new();
    for r in &plan.regions {
        let root_ns = region_ns
            .get(&r.region_id)
            .copied()
            .flatten()
            .unwrap_or(HtmlStartNs::Ambiguous);
        emit_one_lazy_region(
            (r, root_ns),
            plan,
            ctx,
            inline_owners,
            (&region_decl, files),
        )?;
        if r.is_entry {
            let info = plan.trigger_map.get(&r.region_id);
            index_entries.push(OwnerLazyEntry {
                region_id: r.region_id.clone(),
                slug: r.slug.clone(),
                owner_tag: r.owner_tag.clone(),
                trigger: info.map_or(4, |t| t.trigger),
                paths: info.map_or_else(Vec::new, |t| t.paths.clone()),
                hrefs: r.hrefs.clone(),
                scripts: lazy_scripts.get(&r.region_id).cloned().unwrap_or_default(),
                i18n_scopes: r.i18n_scopes.clone(),
            });
        }
    }

    let mut index_href_pool = {
        let mut total = 0usize;
        let mut uniq: HashSet<&str> = HashSet::new();
        for e in &index_entries {
            total += e.hrefs.len();
            for h in &e.hrefs {
                uniq.insert(h.as_str());
            }
        }
        (uniq.len() < total).then(LazyHrefPool::default)
    };
    let mut index_scripts = LazyScriptPool::default();
    index_scripts.count_entries(&index_entries, false);
    let mut sm_ids: BTreeSet<usize> = BTreeSet::new();
    let mut cf_ids: BTreeSet<usize> = BTreeSet::new();

    let mut entries_js = String::with_capacity(128 + index_entries.len() * 96);
    entries_js.push_str("const _le=[\n");
    for e in &index_entries {
        entries_js.push_str("  ");
        emit_lazy_flat_entry(
            &mut entries_js,
            e,
            &mut LazyFlatEntryCtx {
                lazy_prefix: "./lazy/",
                in_subdir: false,
                shared_hrefs: ctx.eager_hrefs,
                sm_ids: &mut sm_ids,
                cf_ids: &mut cf_ids,
                href_pool: index_href_pool.as_mut(),
                script_pool: &mut index_scripts,
            },
        );
        entries_js.push_str(",\n");
    }
    entries_js.push_str("];\n");

    let mut lh_js = String::new();
    if let Some(ref pool) = index_href_pool {
        pool.emit_const(&mut lh_js, ctx.eager_hrefs, &mut sm_ids, &mut cf_ids);
    }

    let mut loader_js = String::with_capacity(384 + entries_js.len() + lh_js.len());
    loader_js.push_str("// Generated by WebUI AOT Client JS backend. Do not edit.\n");
    loader_js
        .push_str("// Bundler-splittable dynamic import() loaders for <if lazy> AOT regions.\n\n");
    let has_i18n = index_entries.iter().any(|e| !e.i18n_scopes.is_empty());
    loader_js.push_str(if has_i18n {
        "import {_ip,_rll} from "
    } else {
        "import {_rll} from "
    });
    push_js_string(&mut loader_js, ctx.runtime_spec);
    loader_js.push_str(";\n");
    let empty_standalone: BTreeMap<&str, usize> = BTreeMap::new();
    emit_multi_style_imports(
        &mut loader_js,
        &MultiStyleImportSpec {
            include_build_id: false,
            needs_css_strategy: false,
            in_subdir: false,
            standalone_ids: &empty_standalone,
            shared_link_ids: &sm_ids,
            shared_cf_ids: &cf_ids,
        },
        ctx.style_units,
    );
    loader_js.push('\n');
    loader_js.push_str(&lh_js);
    index_scripts.emit_decls(&mut loader_js);
    loader_js.push_str(&entries_js);
    let rll_call = if index_href_pool.is_some() {
        "_rll(_le,_lh);"
    } else {
        "_rll(_le);"
    };
    // Direct callers of the index do not pass through the runtime's `_rll` gate.
    let loader = if has_i18n {
        "e[7]?async()=>(await Promise.all([e[1](),_ip(e[7])]))[0]:e[1]"
    } else {
        "e[1]"
    };
    let _ = writeln!(
        loader_js,
        "export const lazyLoaders=/*#__PURE__*/Object.fromEntries(_le.map(e=>[e[0],{loader}]));\n\
let _wired;\n\
export function registerAotLazyLoaders(){{if(_wired)return;_wired=1;{rll_call}}}\n\
export async function loadLazyAotRegion(id){{if(!Object.hasOwn(lazyLoaders,id))return false;const m=await lazyLoaders[id]();m.register();return true;}}"
    );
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

fn compute_lazy_region_namespaces(
    plan: &LazyPlan,
    ctx: &ComponentEmitCtx<'_>,
) -> HashMap<String, Option<HtmlStartNs>> {
    let mut ext_ns: HashMap<String, Option<HtmlStartNs>> = HashMap::new();
    for meta in ctx.parsed_metas.values() {
        emit_block::collect_external_block_namespaces(meta, HtmlStartNs::Html, &mut ext_ns);
    }
    for _ in 0..=plan.regions.len() {
        let mut changed = false;
        for r in &plan.regions {
            if let Some(Some(ns)) = ext_ns.get(&r.region_id).copied() {
                if emit_block::collect_external_block_namespaces(&r.meta, ns, &mut ext_ns) {
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    ext_ns
}

fn emit_one_lazy_region(
    region_and_ns: (&PlannedLazyRegion, HtmlStartNs),
    plan: &LazyPlan,
    ctx: &ComponentEmitCtx<'_>,
    inline_owners: &HashMap<&str, InlineOwner>,
    out_decl_and_files: (&str, &mut Vec<JsClientFile>),
) -> Result<(), CodegenError> {
    let (r, root_ns) = region_and_ns;
    let (region_decl, files) = out_decl_and_files;
    let mut external_blocks: HashMap<String, String> =
        HashMap::with_capacity(r.eager_ext_ids.len());
    for (ei, ext_id) in r.eager_ext_ids.iter().enumerate() {
        external_blocks.insert(ext_id.clone(), format!("_eb{ei}"));
    }

    let mut mod_state = MultiCompModuleState::default();
    mod_state.fn_pools.add_ref_blocks(&r.meta);
    for tag in &r.comp_deps {
        if inline_owners
            .get(tag.as_str())
            .is_some_and(|o| matches!(o, InlineOwner::Lazy(id) if id == &r.region_id))
        {
            if let Some(meta) = ctx.parsed_metas.get(tag.as_str()) {
                mod_state.fn_pools.add_ref_blocks(meta);
            }
        }
    }
    mod_state.imports.need("_rlz");
    let mut body = String::with_capacity(1024);
    let owner_blocks = ctx
        .parsed_metas
        .get(r.owner_tag.as_str())
        .map(|m| m.blocks.as_slice());
    let has_lbs = emit_block::emit_lazy_fragment(
        &mut body,
        &emit_block::LazyFragmentEmitSpec {
            meta: &r.meta,
            root_start_ns: root_ns,
            external_blocks: &external_blocks,
            owner_blocks,
            empty_global_externals: &plan.empty_global_externals,
            global_externals: &plan.global_externals,
        },
        &mut mod_state.fn_pools,
        &mut mod_state.imports,
    )?;

    let style_plan = ctx.comp_style_plans.get(&r.region_id);
    register_style_runtime_imports(style_plan, ctx.style_units, &mut mod_state.imports);
    mod_state.record_style_plan(style_plan, ctx.style_units, ctx.shared_hrefs);

    let mut imported_deps: Vec<(usize, &str)> = Vec::new();
    let mut inlined_tags: Vec<&str> = Vec::new();
    for tag in &r.comp_deps {
        let is_sole_owner = inline_owners
            .get(tag.as_str())
            .is_some_and(|o| matches!(o, InlineOwner::Lazy(id) if id == &r.region_id));
        if is_sole_owner {
            inlined_tags.push(tag.as_str());
            if let Some(entries) = ctx.owner_lazy.get(tag.as_str()) {
                mod_state.lazy_scripts.count_entries(entries, true);
            }
        }
    }
    let mut inlined_bodies = String::new();
    let mut reg_stmts = String::new();
    let mut next_ci = 1usize;

    for tag in &r.comp_deps {
        if inlined_tags.contains(&tag.as_str()) {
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

    let mut lh_js = String::new();
    mod_state.lazy_hrefs.emit_const(
        &mut lh_js,
        ctx.shared_hrefs,
        &mut mod_state.shared_link_ids,
        &mut mod_state.shared_cf_ids,
    );

    let mut mod_js = String::with_capacity(
        body.len()
            + inlined_bodies.len()
            + lh_js.len()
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
            shared_cf_ids: &mod_state.shared_cf_ids,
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
    mod_js.push_str(&lh_js);
    mod_state.lazy_scripts.emit_decls(&mut mod_js);
    mod_state.fn_pools.emit_decls(&mut mod_js);
    mod_js.push_str(&inlined_bodies);
    mod_js.push_str(&body);
    append_component_styles_binding(
        &mut mod_js,
        ("export const componentStyles", &r.region_id),
        style_plan,
        ctx.style_units,
        (&mod_state.standalone_style_ids, ctx.shared_hrefs),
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
