// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Per-resource CSS style module planning and emission for split AOT client JS.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use webui_protocol::{ComponentData, CssStrategy, WebUIProtocol};

use crate::client::expr::RuntimeImports;
use crate::client::{graph, JsClientFile};
use crate::js_str::push_js_string;

pub(crate) struct StyleUnitInfo {
    pub(crate) id: String,
    pub(crate) file_stem: String,
    pub(crate) strategy: CssStrategy,
    pub(crate) js_literal: String,
    pub(crate) link_href: Option<String>,
    pub(crate) members: Vec<String>,
    /// True only for shared (`ref_count >= 2`) non-Link (`Style`/`Module`) units that
    /// carry inline CSS bodies worth deduplicating into `aot/styles/<stem>.client.mjs`.
    pub(crate) standalone: bool,
    /// Export index `_sm{idx}` in `aot/_shared.client.mjs` for shared Link-mode CSS chunks
    /// (`members.len() >= 2` referenced by `>= 2` components/lazy regions).
    pub(crate) shared_link_idx: Option<usize>,
}

pub(crate) struct ComponentStylePlan {
    pub(crate) unit_ids: Vec<String>,
}

impl ComponentStylePlan {
    pub(crate) fn is_pure_link(&self, units: &BTreeMap<String, StyleUnitInfo>) -> bool {
        !self.unit_ids.is_empty()
            && self.unit_ids.iter().all(|id| {
                units
                    .get(id)
                    .is_some_and(|u| u.strategy == CssStrategy::Link)
            })
    }
}

/// Mark shared (`ref_count >= 2`) non-Link style units as standalone `aot/styles/*.client.mjs`
/// modules, and shared Link-mode CSS chunks (`members.len() >= 2 && ref_count >= 2`) as
/// tree-shakeable `_sm{idx}` exports in `aot/_shared.client.mjs`.
pub(crate) fn mark_standalone_style_units(
    units: &mut BTreeMap<String, StyleUnitInfo>,
    plans: &BTreeMap<String, ComponentStylePlan>,
) {
    let mut counts: std::collections::HashMap<&str, usize> =
        std::collections::HashMap::with_capacity(units.len());
    for plan in plans.values() {
        for uid in &plan.unit_ids {
            *counts.entry(uid.as_str()).or_insert(0) += 1;
        }
    }
    let mut next_shared_link = 0usize;
    for (id, unit) in units.iter_mut() {
        let refs = counts.get(id.as_str()).copied().unwrap_or(0);
        unit.standalone = unit.strategy != CssStrategy::Link && refs >= 2;
        if unit.strategy == CssStrategy::Link
            && unit.members.len() >= 2
            && unit.link_href.is_some()
            && refs >= 2
        {
            unit.shared_link_idx = Some(next_shared_link);
            next_shared_link += 1;
        } else {
            unit.shared_link_idx = None;
        }
    }
}

/// Tree-shakeable shared Link `.webui.css` href exports emitted in `aot/_shared.client.mjs`.
///
/// - Shared Link tier chunks already exported as `_sm{idx} = [id, href, members]` are
///   reused via `_sm{idx}[1]` inside `_lh` tables instead of repeating tier href strings.
/// - Non-tier `.webui.css` hrefs referenced across `>= 2` emitted client modules are exported
///   individually as `export const _cf{idx} = "...";` so bundlers tree-shake unused lazy CSS
///   filenames to 0 B in the startup entry bundle.
#[derive(Default)]
pub(crate) struct SharedHrefTable {
    pub(crate) tier_href_to_sm: HashMap<String, usize>,
    pub(crate) href_to_cf: HashMap<String, usize>,
    pub(crate) cf_hrefs: Vec<String>,
}

impl SharedHrefTable {
    /// Return a view containing only tier `_smN` mappings (no `_cfN` imports from
    /// `aot/_hrefs.client.mjs`), used by eager entry-level modules so bundlers never
    /// hoist deferred CSS filenames into the Cold `/` shared runtime chunk.
    pub(crate) fn tier_only(&self) -> Self {
        Self {
            tier_href_to_sm: self.tier_href_to_sm.clone(),
            href_to_cf: HashMap::new(),
            cf_hrefs: Vec::new(),
        }
    }

    /// Emit a JS expression evaluating to `href`, referencing `_sm{idx}[1]` or `_cf{idx}`
    /// when shared and recording the needed import in `shared_link_ids` / `shared_cf_ids`.
    pub(crate) fn emit_href_expr(
        &self,
        out: &mut String,
        href: &str,
        shared_link_ids: &mut BTreeSet<usize>,
        shared_cf_ids: &mut BTreeSet<usize>,
    ) {
        if let Some(&sm) = self.tier_href_to_sm.get(href) {
            shared_link_ids.insert(sm);
            let _ = write!(out, "_sm{sm}[1]");
        } else if let Some(&cf) = self.href_to_cf.get(href) {
            shared_cf_ids.insert(cf);
            let _ = write!(out, "_cf{cf}");
        } else {
            push_js_string(out, href);
        }
    }
}

/// Build the cross-module shared Link href table (`_smN[1]` and `_cfN`) from the
/// per-module href sets collected across all emitted client modules.
pub(crate) fn build_shared_href_table(
    units: &BTreeMap<String, StyleUnitInfo>,
    module_href_sets: &[HashSet<String>],
) -> SharedHrefTable {
    let mut table = SharedHrefTable::default();
    for unit in units.values() {
        if let (Some(sm), Some(href)) = (unit.shared_link_idx, unit.link_href.as_deref()) {
            table.tier_href_to_sm.entry(href.to_owned()).or_insert(sm);
        }
    }
    let mut href_mods: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (mi, set) in module_href_sets.iter().enumerate() {
        for href in set {
            if !table.tier_href_to_sm.contains_key(href.as_str()) && href.len() >= 10 {
                href_mods.entry(href.as_str()).or_default().push(mi);
            }
        }
    }
    // Exact raw `.client.mjs` byte break-even accounting for:
    // - `export const _cfN="...";\n` in `_hrefs.client.mjs` (~22 + len bytes)
    // - `,_cfN` import specifier + `_cfN` reference per consumer (~9 bytes vs len + 2 inline)
    // - `import {} from "../_hrefs.client.mjs";\n` fixed per distinct consumer (~39 bytes)
    const EXPORT_FIXED: usize = 22;
    const PER_REF: usize = 9;
    const IMPORT_FIXED: usize = 39;

    let mut active: Vec<(&str, Vec<usize>)> = href_mods
        .into_iter()
        .filter(|(href, mods)| {
            let count = mods.len();
            count >= 2 && count * (href.len() + 2) > EXPORT_FIXED + href.len() + PER_REF * count
        })
        .collect();

    // Iteratively prune any candidate whose sole-importer overhead makes it net-negative.
    let mod_count = module_href_sets.len();
    loop {
        let mut mod_imports = vec![0usize; mod_count];
        for (_, mods) in &active {
            for &mi in mods {
                mod_imports[mi] += 1;
            }
        }
        let before = active.len();
        active.retain(|(href, mods)| {
            let count = mods.len();
            let sole_mods = mods.iter().filter(|&&mi| mod_imports[mi] == 1).count();
            let inline_bytes = count * (href.len() + 2);
            let shared_bytes =
                EXPORT_FIXED + href.len() + PER_REF * count + IMPORT_FIXED * sole_mods;
            inline_bytes > shared_bytes
        });
        if active.len() == before {
            break;
        }
    }

    // Final aggregate check: only introduce `aot/_hrefs.client.mjs` when total savings > 0.
    let mut active_mods = vec![false; mod_count];
    let mut total_inline = 0usize;
    let mut total_shared = 0usize;
    for (href, mods) in &active {
        let count = mods.len();
        total_inline += count * (href.len() + 2);
        total_shared += EXPORT_FIXED + href.len() + PER_REF * count;
        for &mi in mods {
            active_mods[mi] = true;
        }
    }
    let distinct_mods = active_mods.iter().filter(|&&used| used).count();
    total_shared += IMPORT_FIXED * distinct_mods;

    if total_inline > total_shared {
        for (href, _) in active {
            let idx = table.cf_hrefs.len();
            table.cf_hrefs.push(href.to_owned());
            table.href_to_cf.insert(href.to_owned(), idx);
        }
    }
    table
}

pub(crate) fn emit_shared_and_style_files(
    protocol: &WebUIProtocol,
    style_units: &BTreeMap<String, StyleUnitInfo>,
    shared_hrefs: &SharedHrefTable,
    files: &mut Vec<JsClientFile>,
) {
    let mut shared_js = String::with_capacity(256);
    shared_js.push_str("// Generated by WebUI AOT Client JS backend. Do not edit.\n\n");
    shared_js.push_str("export const buildId=");
    let emitted_build_id =
        if protocol.build_id.starts_with("sha256:") && protocol.build_id.len() >= 23 {
            &protocol.build_id[..23]
        } else {
            &protocol.build_id
        };
    push_js_string(&mut shared_js, emitted_build_id);
    shared_js.push_str(";\n");
    if !style_units.is_empty() {
        shared_js.push_str("export const cssStrategy=");
        push_js_string(&mut shared_js, css_strategy_str(protocol.css_strategy()));
        shared_js.push_str(";\n");
    }
    for unit in style_units.values() {
        let (Some(idx), Some(href)) = (unit.shared_link_idx, unit.link_href.as_deref()) else {
            continue;
        };
        let _ = write!(shared_js, "export const _sm{idx}=[");
        push_js_string(&mut shared_js, &unit.id);
        shared_js.push(',');
        push_js_string(&mut shared_js, href);
        shared_js.push_str(",[");
        for (mi, m) in unit.members.iter().enumerate() {
            if mi > 0 {
                shared_js.push(',');
            }
            push_js_string(&mut shared_js, m);
        }
        shared_js.push_str("]];\n");
    }
    files.push(JsClientFile {
        path: "aot/_shared.client.mjs".to_owned(),
        content: shared_js,
    });
    if !shared_hrefs.cf_hrefs.is_empty() {
        let mut hrefs_js = String::with_capacity(64 + shared_hrefs.cf_hrefs.len() * 48);
        hrefs_js.push_str("// Generated by WebUI AOT Client JS backend. Do not edit.\n\n");
        for (idx, href) in shared_hrefs.cf_hrefs.iter().enumerate() {
            let _ = write!(hrefs_js, "export const _cf{idx}=");
            push_js_string(&mut hrefs_js, href);
            hrefs_js.push_str(";\n");
        }
        files.push(JsClientFile {
            path: "aot/_hrefs.client.mjs".to_owned(),
            content: hrefs_js,
        });
    }

    for unit in style_units.values() {
        if !unit.standalone {
            continue;
        }
        let mut style_js = String::with_capacity(unit.js_literal.len() + 96);
        style_js.push_str("// Generated by WebUI AOT Client JS backend. Do not edit.\n\n");
        style_js.push_str("export const id=");
        push_js_string(&mut style_js, &unit.id);
        style_js.push_str(";\nexport const resource=");
        style_js.push_str(&unit.js_literal);
        style_js.push_str(";\n");
        files.push(JsClientFile {
            path: format!("aot/styles/{}.client.mjs", unit.file_stem),
            content: style_js,
        });
    }
}

/// Record runtime import (`_cl`) needed before emitting the runtime import line.
pub(crate) fn register_style_runtime_imports(
    plan: Option<&ComponentStylePlan>,
    units: &BTreeMap<String, StyleUnitInfo>,
    imports: &mut RuntimeImports,
) {
    if plan.is_some_and(|p| p.is_pure_link(units)) {
        imports.need("_cl");
    }
}

/// Shared style-import flags for a module that may inline multiple components.
pub(crate) struct MultiStyleImportSpec<'a> {
    pub(crate) include_build_id: bool,
    pub(crate) needs_css_strategy: bool,
    pub(crate) in_subdir: bool,
    pub(crate) standalone_ids: &'a BTreeMap<&'a str, usize>,
    pub(crate) shared_link_ids: &'a BTreeSet<usize>,
    pub(crate) shared_cf_ids: &'a BTreeSet<usize>,
}

/// Emit `_shared.client.mjs` and deduplicated standalone `styles/*.client.mjs` imports.
pub(crate) fn emit_multi_style_imports(
    out: &mut String,
    spec: &MultiStyleImportSpec<'_>,
    units: &BTreeMap<String, StyleUnitInfo>,
) {
    let prefix = if spec.in_subdir { "../" } else { "./" };
    if spec.include_build_id || spec.needs_css_strategy || !spec.shared_link_ids.is_empty() {
        out.push_str("import {");
        let mut first = true;
        if spec.include_build_id {
            out.push_str("buildId");
            first = false;
        }
        if spec.needs_css_strategy {
            if !first {
                out.push(',');
            }
            out.push_str("cssStrategy");
            first = false;
        }
        for &idx in spec.shared_link_ids {
            if !first {
                out.push(',');
            }
            first = false;
            let _ = write!(out, "_sm{idx}");
        }
        let _ = writeln!(out, "}} from \"{prefix}_shared.client.mjs\";");
    }
    if !spec.shared_cf_ids.is_empty() {
        out.push_str("import {");
        for (i, &idx) in spec.shared_cf_ids.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(out, "_cf{idx}");
        }
        let _ = writeln!(out, "}} from \"{prefix}_hrefs.client.mjs\";");
    }
    for (&unit_id, &si) in spec.standalone_ids {
        if let Some(unit) = units.get(unit_id).filter(|u| u.standalone) {
            let _ = writeln!(
                out,
                "import {{id as _si{si},resource as _sr{si}}} from \"{prefix}styles/{}.client.mjs\";",
                unit.file_stem
            );
        }
    }
}

/// Emit `../_shared.client.mjs` and any standalone `../styles/*.client.mjs` imports.
pub(crate) fn emit_style_module_imports(
    out: &mut String,
    plan: Option<&ComponentStylePlan>,
    units: &BTreeMap<String, StyleUnitInfo>,
    extra_shared: (&BTreeSet<usize>, &BTreeSet<usize>),
    shared_hrefs: &SharedHrefTable,
) {
    let needs_css_strategy = plan.is_some_and(|p| !p.is_pure_link(units));
    let mut standalone_ids: BTreeMap<&str, usize> = BTreeMap::new();
    let mut shared_link_ids: BTreeSet<usize> = extra_shared.0.clone();
    let mut shared_cf_ids: BTreeSet<usize> = extra_shared.1.clone();
    if let Some(plan) = plan {
        if needs_css_strategy {
            for (si, unit_id) in plan.unit_ids.iter().enumerate() {
                if units.get(unit_id.as_str()).is_some_and(|u| u.standalone) {
                    standalone_ids.insert(unit_id.as_str(), si);
                }
            }
        } else {
            for unit_id in &plan.unit_ids {
                if let Some(unit) = units.get(unit_id.as_str()) {
                    if let Some(idx) = unit.shared_link_idx {
                        shared_link_ids.insert(idx);
                    } else if let Some(href) = unit.link_href.as_deref() {
                        if let Some(&cf) = shared_hrefs.href_to_cf.get(href) {
                            shared_cf_ids.insert(cf);
                        }
                    }
                }
            }
        }
    }
    emit_multi_style_imports(
        out,
        &MultiStyleImportSpec {
            include_build_id: true,
            needs_css_strategy,
            in_subdir: true,
            standalone_ids: &standalone_ids,
            shared_link_ids: &shared_link_ids,
            shared_cf_ids: &shared_cf_ids,
        },
        units,
    );
}

pub(crate) fn emit_pure_link_expr(
    out: &mut String,
    tag: &str,
    plan: &ComponentStylePlan,
    units: &BTreeMap<String, StyleUnitInfo>,
    shared_hrefs: &SharedHrefTable,
) {
    out.push_str("_cl(");
    push_js_string(out, tag);
    out.push_str(",[");
    let mut first = true;
    for uid in &plan.unit_ids {
        let Some(unit) = units.get(uid.as_str()) else {
            continue;
        };
        let Some(href) = unit.link_href.as_deref() else {
            continue;
        };
        if !first {
            out.push(',');
        }
        first = false;
        if let Some(idx) = unit.shared_link_idx {
            let _ = write!(out, "_sm{idx}");
            continue;
        }
        if unit.id == tag {
            out.push('0');
        } else {
            push_js_string(out, &unit.id);
        }
        out.push(',');
        if let Some(&cf) = shared_hrefs.href_to_cf.get(href) {
            let _ = write!(out, "_cf{cf}");
        } else {
            push_js_string(out, href);
        }
        if unit.members.len() >= 2 {
            out.push_str(",[");
            for (mi, m) in unit.members.iter().enumerate() {
                if mi > 0 {
                    out.push(',');
                }
                push_js_string(out, m);
            }
            out.push(']');
        }
    }
    out.push_str("])");
}

pub(crate) fn append_component_styles_export(
    out: &mut String,
    tag: &str,
    plan: Option<&ComponentStylePlan>,
    units: &BTreeMap<String, StyleUnitInfo>,
    shared_hrefs: &SharedHrefTable,
) {
    let mut standalone_ids: BTreeMap<&str, usize> = BTreeMap::new();
    if let Some(plan) = plan {
        for (si, unit_id) in plan.unit_ids.iter().enumerate() {
            if units.get(unit_id.as_str()).is_some_and(|u| u.standalone) {
                standalone_ids.insert(unit_id.as_str(), si);
            }
        }
    }
    append_component_styles_binding(
        out,
        ("export const componentStyles", tag),
        plan,
        units,
        (&standalone_ids, shared_hrefs),
    );
}

pub(crate) fn append_component_styles_binding(
    out: &mut String,
    binding_and_tag: (&str, &str),
    plan: Option<&ComponentStylePlan>,
    units: &BTreeMap<String, StyleUnitInfo>,
    extras: (&BTreeMap<&str, usize>, &SharedHrefTable),
) {
    let (standalone_ids, shared_hrefs) = extras;
    let (binding, tag) = binding_and_tag;
    out.push_str(binding);
    let Some(plan) = plan else {
        out.push_str("=void 0;\n");
        return;
    };
    if plan.is_pure_link(units) {
        out.push('=');
        emit_pure_link_expr(out, tag, plan, units, shared_hrefs);
        out.push_str(";\n");
        return;
    }
    out.push_str("={version:1,strategy:cssStrategy,resources:{");
    for (si, uid) in plan.unit_ids.iter().enumerate() {
        let Some(unit) = units.get(uid.as_str()) else {
            continue;
        };
        if si > 0 {
            out.push(',');
        }
        if unit.standalone {
            let idx = standalone_ids.get(uid.as_str()).copied().unwrap_or(si);
            let _ = write!(out, "[_si{idx}]:_sr{idx}");
        } else {
            push_js_string(out, &unit.id);
            out.push(':');
            out.push_str(&unit.js_literal);
        }
    }
    out.push_str("},closures:{");
    push_js_string(out, tag);
    out.push_str(":[");
    for (si, uid) in plan.unit_ids.iter().enumerate() {
        let Some(unit) = units.get(uid.as_str()) else {
            continue;
        };
        if si > 0 {
            out.push(',');
        }
        if unit.standalone {
            let idx = standalone_ids.get(uid.as_str()).copied().unwrap_or(si);
            let _ = write!(out, "_si{idx}");
        } else {
            push_js_string(out, &unit.id);
        }
    }
    out.push_str("]}};\n");
}

struct ResolvedStyleUnit<'a> {
    name: &'a str,
    strategy: CssStrategy,
    resource: &'a str,
    members: Option<&'a [String]>,
}

fn resolve_chunk_unit_info(
    protocol: &WebUIProtocol,
    chunk_idx: u32,
) -> Option<ResolvedStyleUnit<'_>> {
    let chunk = protocol.style_chunks.get(chunk_idx as usize)?;
    let strategy = protocol.style_chunk_css_strategy(chunk);
    let resource = match strategy {
        CssStrategy::Link => {
            if chunk.css_href.is_empty() {
                return None;
            }
            chunk.css_href.as_str()
        }
        CssStrategy::Style | CssStrategy::Module => {
            if chunk.css.is_empty() {
                return None;
            }
            chunk.css.as_str()
        }
    };
    Some(ResolvedStyleUnit {
        name: chunk.name.as_str(),
        strategy,
        resource,
        members: Some(chunk.component_tags.as_slice()),
    })
}

fn ensure_style_unit(
    unit: ResolvedStyleUnit<'_>,
    units: &mut BTreeMap<String, StyleUnitInfo>,
    used_stems: &mut HashSet<String>,
) -> bool {
    if !units.contains_key(unit.name) {
        if let Some(entry) =
            format_style_resource(unit.name, unit.strategy, unit.resource, unit.members)
        {
            let base = graph::sanitize_file_stem(unit.name, "style");
            let file_stem = graph::unique_slug(&base, used_stems);
            let link_href = (unit.strategy == CssStrategy::Link && !unit.resource.is_empty())
                .then(|| unit.resource.to_owned());
            let members = unit.members.map(ToOwned::to_owned).unwrap_or_default();
            units.insert(
                unit.name.to_owned(),
                StyleUnitInfo {
                    id: unit.name.to_owned(),
                    file_stem,
                    strategy: unit.strategy,
                    js_literal: entry,
                    link_href,
                    members,
                    standalone: false,
                    shared_link_idx: None,
                },
            );
        }
    }
    units.contains_key(unit.name)
}

fn collect_closure_units(
    protocol: &WebUIProtocol,
    owner: &str,
    chunk_index: &std::collections::HashMap<&str, u32>,
    units: &mut BTreeMap<String, StyleUnitInfo>,
    used_stems: &mut HashSet<String>,
) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let Some(closure) = protocol.style_closures.get(owner) else {
        return ids;
    };
    let unit_count = WebUIProtocol::style_closure_unit_count(closure);
    ids.reserve(unit_count);
    for position in 0..unit_count {
        let Some(unit) = protocol.style_closure_unit(closure, chunk_index, position) else {
            continue;
        };
        // When CSS bundling absorbed `unit.name` into a `StyleChunk`, its standalone
        // per-component `.css` file is pruned by `prune_superseded_standalone_css`.
        // Resolve the AOT style module directly to the owning chunk so SPA mounts
        // never request a pruned standalone `.css` href.
        let resolved = if unit.chunk.is_none() {
            if let Some(&chunk_idx) = chunk_index.get(unit.name) {
                resolve_chunk_unit_info(protocol, chunk_idx)
            } else {
                unit.resource.map(|resource| ResolvedStyleUnit {
                    name: unit.name,
                    strategy: unit.strategy,
                    resource,
                    members: None,
                })
            }
        } else {
            let members = unit.chunk.and_then(|idx| protocol.style_chunk_members(idx));
            unit.resource.map(|resource| ResolvedStyleUnit {
                name: unit.name,
                strategy: unit.strategy,
                resource,
                members,
            })
        };
        let Some(resolved) = resolved else {
            continue;
        };
        if ids.iter().any(|existing| existing == resolved.name) {
            continue;
        }
        let name = resolved.name;
        if ensure_style_unit(resolved, units, used_stems) {
            ids.push(name.to_owned());
        }
    }
    ids
}

/// Build per-resource style modules and per-component/lazy-region closure plans so
/// each module imports ONLY the CSS resources in its own style closure.
pub(crate) fn build_split_style_plans(
    protocol: &WebUIProtocol,
    emitted_components: &BTreeMap<&str, &ComponentData>,
) -> (
    BTreeMap<String, StyleUnitInfo>,
    BTreeMap<String, ComponentStylePlan>,
) {
    let chunk_index = protocol.style_chunk_index();
    let mut units: BTreeMap<String, StyleUnitInfo> = BTreeMap::new();
    let mut used_stems: HashSet<String> = HashSet::new();
    let mut plans: BTreeMap<String, ComponentStylePlan> = BTreeMap::new();

    for (&owner, &comp) in emitted_components {
        let mut ids =
            collect_closure_units(protocol, owner, &chunk_index, &mut units, &mut used_stems);
        if ids.is_empty() && !protocol.style_closures.contains_key(owner) {
            if let Some(&chunk_idx) = chunk_index.get(owner) {
                if let Some(resolved) = resolve_chunk_unit_info(protocol, chunk_idx) {
                    let name = resolved.name;
                    if ensure_style_unit(resolved, &mut units, &mut used_stems) {
                        ids.push(name.to_owned());
                    }
                }
            } else if let (Some(resource), strategy) = protocol.component_data_style_resource(comp)
            {
                let resolved = ResolvedStyleUnit {
                    name: owner,
                    strategy,
                    resource,
                    members: None,
                };
                if ensure_style_unit(resolved, &mut units, &mut used_stems) {
                    ids.push(owner.to_owned());
                }
            }
        }
        if !ids.is_empty() {
            plans.insert(owner.to_owned(), ComponentStylePlan { unit_ids: ids });
        }
    }

    // Also plan CSS closures for lazy `<if>` client fragments (critical for inlined
    // Light CSS and exclusive lazy Link/Style closures).
    let mut fragment_ids: Vec<&str> = protocol
        .client_fragments
        .keys()
        .map(String::as_str)
        .collect();
    fragment_ids.sort_unstable();
    for region_id in fragment_ids {
        if plans.contains_key(region_id) {
            continue;
        }
        let ids = collect_closure_units(
            protocol,
            region_id,
            &chunk_index,
            &mut units,
            &mut used_stems,
        );
        if !ids.is_empty() {
            plans.insert(region_id.to_owned(), ComponentStylePlan { unit_ids: ids });
        }
    }

    (units, plans)
}

fn css_strategy_str(strategy: CssStrategy) -> &'static str {
    match strategy {
        CssStrategy::Link => "link",
        CssStrategy::Style => "style",
        CssStrategy::Module => "module",
    }
}

fn format_style_resource(
    id: &str,
    strategy: CssStrategy,
    resource: &str,
    members: Option<&[String]>,
) -> Option<String> {
    if resource.is_empty() {
        return None;
    }
    let mut out = String::new();
    match strategy {
        CssStrategy::Link => {
            out.push_str("{kind:\"link\",href:");
            push_js_string(&mut out, resource);
        }
        CssStrategy::Style => {
            out.push_str("{kind:\"style\",css:");
            push_js_string(&mut out, resource);
        }
        CssStrategy::Module => {
            out.push_str("{kind:\"module\",specifier:");
            push_js_string(&mut out, id);
            out.push_str(",css:");
            push_js_string(&mut out, resource);
        }
    }
    if let Some(m) = members {
        if m.len() >= 2 {
            out.push_str(",members:[");
            for (i, tag) in m.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                push_js_string(&mut out, tag);
            }
            out.push(']');
        }
    }
    out.push('}');
    Some(out)
}
