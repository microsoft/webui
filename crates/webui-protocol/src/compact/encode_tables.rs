// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Catalog table lowering and `WUP2` section encoding helpers.

use std::collections::HashMap;

use super::decode_tables::{
    AssetPreloadsPair, ClientFragsTriple, ComponentsPair, StyleChunksPair, StyleClosuresTriple,
};
use super::encode::sid;
use super::string_pool::{StrId, StringPoolBuilder};
use super::varint::{write_u32_slice, write_varint, WupError};
use super::{
    CompId, CompactAssetStylePreload, CompactBoundary, CompactClientFragment, CompactComponent,
    CompactHydrationReads, CompactReadField, CompactReadNode, CompactReadPath, CompactReadPlan,
    CompactReadRepeat, CompactReadRoot, CompactReadScope, CompactRoute, CompactStyleChunk,
    CompactStyleClosure, FragId,
};
use crate::enums::{ComponentWorkPolicy, CssStrategy, StateProjectionMode};
use crate::ir::WebUiProtocol;

pub(crate) fn collect_catalog_strings(ir: &WebUiProtocol, spb: &mut StringPoolBuilder) {
    spb.count(&ir.component_render_css);
    for t in &ir.tokens {
        spb.count(t);
    }
    for m in &ir.module_preloads {
        spb.count(m);
    }
    for (tag, c) in &ir.components {
        spb.count(tag);
        spb.count(&c.template);
        spb.count(&c.css);
        spb.count(&c.css_href);
        for k in &c.hydration_keys {
            spb.count(k);
        }
        for k in &c.navigation_keys {
            spb.count(k);
        }
    }
    for (root, cl) in &ir.style_closures {
        spb.count(root);
        for t in &cl.component_tags {
            spb.count(t);
        }
    }
    for ch in &ir.style_chunks {
        spb.count(&ch.name);
        spb.count(&ch.css);
        spb.count(&ch.css_href);
        for t in &ch.component_tags {
            spb.count(t);
        }
    }
    for (id, cf) in &ir.client_fragments {
        spb.count(id);
        spb.count(&cf.owner);
        for d in &cf.dependencies {
            spb.count(d);
        }
        for k in &cf.state_keys {
            spb.count(k);
        }
    }
    for plan in ir.hydration_reads.values() {
        for r in &plan.roots {
            spb.count(&r.key);
        }
        for n in &plan.nodes {
            for p in &n.values {
                for f in &p.path {
                    spb.count(&f.key);
                }
            }
            for rep in &n.repeats {
                for f in &rep.collection {
                    spb.count(&f.key);
                }
            }
            for sc in &n.scopes {
                spb.count(&sc.lazy_fragment);
            }
        }
    }
    for pre in &ir.component_asset_style_preloads {
        spb.count(&pre.root);
        for h in &pre.style_hrefs {
            spb.count(h);
        }
    }
}

pub(crate) fn lower_components(
    ir: &WebUiProtocol,
    comp_keys: &[&str],
    str_ids: &HashMap<String, StrId>,
) -> Result<ComponentsPair, WupError> {
    let mut comps = Vec::with_capacity(comp_keys.len());
    let mut keys = Vec::new();
    for &tag in comp_keys {
        let Some(c) = ir.components.get(tag) else {
            continue;
        };
        let hyd_enum =
            StateProjectionMode::try_from(c.hydration_mode).unwrap_or(StateProjectionMode::All);
        let hyd_mode = u16::try_from(hyd_enum as i32).unwrap_or(2) & 0b11;
        let nav_bits: u16 = match c.navigation_mode {
            None => 0,
            Some(v) => match StateProjectionMode::try_from(v).unwrap_or(StateProjectionMode::All) {
                StateProjectionMode::None => 1,
                StateProjectionMode::Keys => 2,
                StateProjectionMode::All => 3,
            },
        };
        let wp = u16::try_from(c.work_policy() as i32).unwrap_or(0) & 0b111;
        let css_ov: u16 = match c.css_strategy.and_then(|v| CssStrategy::try_from(v).ok()) {
            None => 0,
            Some(CssStrategy::Link) => 1,
            Some(CssStrategy::Style) => 2,
            Some(CssStrategy::Module) => 3,
        };
        let flags = hyd_mode
            | (nav_bits << 2)
            | (u16::from(c.uses_shadow_dom) << 4)
            | (wp << 5)
            | (u16::from(c.ssr_only_html) << 8)
            | (u16::from(c.inert_ssr_only) << 9)
            | (css_ov << 10)
            | (u16::from(c.is_template_host) << 12)
            | (u16::from(c.has_client_template) << 13);

        let hydration_keys_start =
            u32::try_from(keys.len()).map_err(|_| WupError::VarintOverflow)?;
        for k in &c.hydration_keys {
            keys.push(sid(str_ids, k));
        }
        let hydration_keys_len =
            u32::try_from(c.hydration_keys.len()).map_err(|_| WupError::VarintOverflow)?;

        let navigation_keys_start =
            u32::try_from(keys.len()).map_err(|_| WupError::VarintOverflow)?;
        for k in &c.navigation_keys {
            keys.push(sid(str_ids, k));
        }
        let navigation_keys_len =
            u32::try_from(c.navigation_keys.len()).map_err(|_| WupError::VarintOverflow)?;

        comps.push(CompactComponent {
            tag: sid(str_ids, tag),
            template: sid(str_ids, &c.template),
            css: sid(str_ids, &c.css),
            css_href: sid(str_ids, &c.css_href),
            flags,
            hydration_keys_start,
            hydration_keys_len,
            navigation_keys_start,
            navigation_keys_len,
        });
    }
    Ok((comps.into_boxed_slice(), keys.into_boxed_slice()))
}

pub(crate) fn lower_style_closures(
    ir: &WebUiProtocol,
    str_ids: &HashMap<String, StrId>,
) -> Result<StyleClosuresTriple, WupError> {
    let mut keys: Vec<&str> = ir.style_closures.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let mut closures = Vec::with_capacity(keys.len());
    let mut tags = Vec::new();
    let mut chunks = Vec::new();
    for root in keys {
        let Some(cl) = ir.style_closures.get(root) else {
            continue;
        };
        let tags_start = u32::try_from(tags.len()).map_err(|_| WupError::VarintOverflow)?;
        for t in &cl.component_tags {
            tags.push(sid(str_ids, t));
        }
        let tags_len =
            u32::try_from(cl.component_tags.len()).map_err(|_| WupError::VarintOverflow)?;
        let chunks_start = u32::try_from(chunks.len()).map_err(|_| WupError::VarintOverflow)?;
        chunks.extend_from_slice(&cl.style_chunks);
        let chunks_len =
            u32::try_from(cl.style_chunks.len()).map_err(|_| WupError::VarintOverflow)?;
        closures.push(CompactStyleClosure {
            root: sid(str_ids, root),
            tags_start,
            tags_len,
            chunks_start,
            chunks_len,
        });
    }
    Ok((
        closures.into_boxed_slice(),
        tags.into_boxed_slice(),
        chunks.into_boxed_slice(),
    ))
}

pub(crate) fn lower_style_chunks(
    ir: &WebUiProtocol,
    str_ids: &HashMap<String, StrId>,
) -> Result<StyleChunksPair, WupError> {
    let mut chunks = Vec::with_capacity(ir.style_chunks.len());
    let mut tags = Vec::new();
    for ch in &ir.style_chunks {
        let tags_start = u32::try_from(tags.len()).map_err(|_| WupError::VarintOverflow)?;
        for t in &ch.component_tags {
            tags.push(sid(str_ids, t));
        }
        let tags_len =
            u32::try_from(ch.component_tags.len()).map_err(|_| WupError::VarintOverflow)?;
        chunks.push(CompactStyleChunk {
            name: sid(str_ids, &ch.name),
            css: sid(str_ids, &ch.css),
            css_href: sid(str_ids, &ch.css_href),
            css_strategy: ch.css_strategy.and_then(|v| CssStrategy::try_from(v).ok()),
            tags_start,
            tags_len,
        });
    }
    Ok((chunks.into_boxed_slice(), tags.into_boxed_slice()))
}

pub(crate) fn lower_client_fragments(
    ir: &WebUiProtocol,
    str_ids: &HashMap<String, StrId>,
) -> Result<ClientFragsTriple, WupError> {
    let mut keys: Vec<&str> = ir.client_fragments.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let mut frags = Vec::with_capacity(keys.len());
    let mut deps = Vec::new();
    let mut state_keys = Vec::new();
    // Deduplicate identical state_keys slices across sibling lazy regions!
    let mut key_set_dedup: HashMap<Vec<StrId>, (u32, u32)> = HashMap::new();

    for id in keys {
        let Some(cf) = ir.client_fragments.get(id) else {
            continue;
        };
        let deps_start = u32::try_from(deps.len()).map_err(|_| WupError::VarintOverflow)?;
        for d in &cf.dependencies {
            deps.push(sid(str_ids, d));
        }
        let deps_len =
            u32::try_from(cf.dependencies.len()).map_err(|_| WupError::VarintOverflow)?;

        let ks: Vec<StrId> = cf.state_keys.iter().map(|k| sid(str_ids, k)).collect();
        let (state_keys_start, state_keys_len) = if ks.is_empty() {
            (0, 0)
        } else if let Some(&span) = key_set_dedup.get(&ks) {
            span
        } else {
            let s = u32::try_from(state_keys.len()).map_err(|_| WupError::VarintOverflow)?;
            let l = u32::try_from(ks.len()).map_err(|_| WupError::VarintOverflow)?;
            state_keys.extend_from_slice(&ks);
            key_set_dedup.insert(ks, (s, l));
            (s, l)
        };

        frags.push(CompactClientFragment {
            id: sid(str_ids, id),
            owner: sid(str_ids, &cf.owner),
            entry: cf.entry,
            state_mode: cf
                .state_mode
                .map(|v| StateProjectionMode::try_from(v).unwrap_or(StateProjectionMode::All)),
            deps_start,
            deps_len,
            state_keys_start,
            state_keys_len,
        });
    }
    Ok((
        frags.into_boxed_slice(),
        deps.into_boxed_slice(),
        state_keys.into_boxed_slice(),
    ))
}

pub(crate) fn lower_hydration_reads(
    ir: &WebUiProtocol,
    comp_ids: &HashMap<&str, CompId>,
    str_ids: &HashMap<String, StrId>,
) -> Result<CompactHydrationReads, WupError> {
    if ir.hydration_reads.is_empty() {
        return Ok(CompactHydrationReads::default());
    }
    let mut owners: Vec<(&str, CompId)> = ir
        .hydration_reads
        .keys()
        .filter_map(|k| comp_ids.get(k.as_str()).map(|&cid| (k.as_str(), cid)))
        .collect();
    owners.sort_unstable_by_key(|(_, cid)| *cid);

    let mut plans = Vec::with_capacity(owners.len());
    let mut roots = Vec::new();
    let mut nodes = Vec::new();
    let mut paths = Vec::new();
    let mut repeats = Vec::new();
    let mut scopes = Vec::new();
    let mut path_fields = Vec::new();
    let mut repeat_fields = Vec::new();

    for (owner_name, owner_cid) in owners {
        let Some(plan) = ir.hydration_reads.get(owner_name) else {
            continue;
        };
        let roots_start = u32::try_from(roots.len()).map_err(|_| WupError::VarintOverflow)?;
        for r in &plan.roots {
            roots.push(CompactReadRoot {
                key: sid(str_ids, &r.key),
                node: r.node,
                reaches_event: r.reaches_event,
            });
        }
        let roots_len = u32::try_from(plan.roots.len()).map_err(|_| WupError::VarintOverflow)?;

        let nodes_start = u32::try_from(nodes.len()).map_err(|_| WupError::VarintOverflow)?;
        for n in &plan.nodes {
            let vals_start = u32::try_from(paths.len()).map_err(|_| WupError::VarintOverflow)?;
            for p in &n.values {
                let fs = u32::try_from(path_fields.len()).map_err(|_| WupError::VarintOverflow)?;
                for f in &p.path {
                    path_fields.push(CompactReadField {
                        key: sid(str_ids, &f.key),
                        array_index: f.array_index.unwrap_or(u32::MAX),
                    });
                }
                let fl = u32::try_from(p.path.len()).map_err(|_| WupError::VarintOverflow)?;
                paths.push(CompactReadPath {
                    fields_start: fs,
                    fields_len: fl,
                    truthy: p.truthy,
                });
            }
            let vals_len = u32::try_from(n.values.len()).map_err(|_| WupError::VarintOverflow)?;

            let reps_start = u32::try_from(repeats.len()).map_err(|_| WupError::VarintOverflow)?;
            for rep in &n.repeats {
                let fs =
                    u32::try_from(repeat_fields.len()).map_err(|_| WupError::VarintOverflow)?;
                for f in &rep.collection {
                    repeat_fields.push(CompactReadField {
                        key: sid(str_ids, &f.key),
                        array_index: f.array_index.unwrap_or(u32::MAX),
                    });
                }
                let fl =
                    u32::try_from(rep.collection.len()).map_err(|_| WupError::VarintOverflow)?;
                repeats.push(CompactReadRepeat {
                    fields_start: fs,
                    fields_len: fl,
                    item: rep.item,
                });
            }
            let reps_len = u32::try_from(n.repeats.len()).map_err(|_| WupError::VarintOverflow)?;

            let scopes_start = u32::try_from(scopes.len()).map_err(|_| WupError::VarintOverflow)?;
            for sc in &n.scopes {
                scopes.push(CompactReadScope {
                    node: sc.node,
                    lazy_fragment: sid(str_ids, &sc.lazy_fragment),
                });
            }
            let scopes_len = u32::try_from(n.scopes.len()).map_err(|_| WupError::VarintOverflow)?;

            nodes.push(CompactReadNode {
                vals_start,
                vals_len,
                reps_start,
                reps_len,
                scopes_start,
                scopes_len,
                reads_event: n.reads_event,
            });
        }
        let nodes_len = u32::try_from(plan.nodes.len()).map_err(|_| WupError::VarintOverflow)?;
        plans.push(CompactReadPlan {
            owner: owner_cid,
            roots_start,
            roots_len,
            nodes_start,
            nodes_len,
            has_lazy_edges: plan.has_lazy_edges,
        });
    }

    // Place all `paths` fields contiguously before all `repeats` fields,
    // matching `decode_hydration_reads_sec` offset reconstruction 1:1.
    let rep_field_base = u32::try_from(path_fields.len()).map_err(|_| WupError::VarintOverflow)?;
    for rep in &mut repeats {
        rep.fields_start = rep
            .fields_start
            .checked_add(rep_field_base)
            .ok_or(WupError::VarintOverflow)?;
    }
    path_fields.extend(repeat_fields);
    let fields = path_fields;

    Ok(CompactHydrationReads {
        plans: plans.into_boxed_slice(),
        roots: roots.into_boxed_slice(),
        nodes: nodes.into_boxed_slice(),
        paths: paths.into_boxed_slice(),
        repeats: repeats.into_boxed_slice(),
        scopes: scopes.into_boxed_slice(),
        fields: fields.into_boxed_slice(),
    })
}

pub(crate) fn lower_asset_preloads(
    ir: &WebUiProtocol,
    str_ids: &HashMap<String, StrId>,
) -> Result<AssetPreloadsPair, WupError> {
    let mut preloads = Vec::with_capacity(ir.component_asset_style_preloads.len());
    let mut hrefs = Vec::new();
    for p in &ir.component_asset_style_preloads {
        let s = u32::try_from(hrefs.len()).map_err(|_| WupError::VarintOverflow)?;
        for h in &p.style_hrefs {
            hrefs.push(sid(str_ids, h));
        }
        let l = u32::try_from(p.style_hrefs.len()).map_err(|_| WupError::VarintOverflow)?;
        preloads.push(CompactAssetStylePreload {
            root: sid(str_ids, &p.root),
            hrefs_start: s,
            hrefs_len: l,
        });
    }
    Ok((preloads.into_boxed_slice(), hrefs.into_boxed_slice()))
}

// ── Section encoders ────────────────────────────────────────────────────

pub(crate) fn encode_named_roots_sec(
    roots: &[(StrId, FragId)],
    out: &mut Vec<u8>,
) -> Result<(), WupError> {
    let n = u32::try_from(roots.len()).map_err(|_| WupError::VarintOverflow)?;
    write_varint(n, out);
    for &(name, _) in roots {
        write_varint(name.0, out);
    }
    for &(_, slot) in roots {
        write_varint(slot.0, out);
    }
    Ok(())
}

pub(crate) fn encode_str_list_sec(items: &[StrId], out: &mut Vec<u8>) -> Result<(), WupError> {
    let n = u32::try_from(items.len()).map_err(|_| WupError::VarintOverflow)?;
    write_varint(n, out);
    for &id in items {
        write_varint(id.0, out);
    }
    Ok(())
}

pub(crate) fn encode_components_sec(
    comps: &[CompactComponent],
    keys: &[StrId],
    out: &mut Vec<u8>,
) -> Result<(), WupError> {
    let n = u32::try_from(comps.len()).map_err(|_| WupError::VarintOverflow)?;
    write_varint(n, out);
    let mut mask = 0u8;
    if comps.iter().any(|c| !c.template.is_empty()) {
        mask |= 1 << 0;
    }
    if comps.iter().any(|c| !c.css.is_empty()) {
        mask |= 1 << 1;
    }
    if comps.iter().any(|c| !c.css_href.is_empty()) {
        mask |= 1 << 2;
    }
    if comps.iter().any(|c| c.hydration_keys_len > 0) {
        mask |= 1 << 3;
    }
    if comps.iter().any(|c| c.navigation_keys_len > 0) {
        mask |= 1 << 4;
    }
    out.push(mask);
    for c in comps {
        write_varint(c.tag.0, out);
    }
    for c in comps {
        write_varint(u32::from(c.flags), out);
    }
    if (mask & (1 << 0)) != 0 {
        for c in comps {
            write_varint(c.template.0, out);
        }
    }
    if (mask & (1 << 1)) != 0 {
        for c in comps {
            write_varint(c.css.0, out);
        }
    }
    if (mask & (1 << 2)) != 0 {
        for c in comps {
            write_varint(c.css_href.0, out);
        }
    }
    if (mask & (1 << 3)) != 0 {
        for c in comps {
            write_varint(c.hydration_keys_len, out);
        }
        for c in comps {
            let s = c.hydration_keys_start as usize;
            let e = s + c.hydration_keys_len as usize;
            for &k in &keys[s..e] {
                write_varint(k.0, out);
            }
        }
    }
    if (mask & (1 << 4)) != 0 {
        for c in comps {
            write_varint(c.navigation_keys_len, out);
        }
        for c in comps {
            let s = c.navigation_keys_start as usize;
            let e = s + c.navigation_keys_len as usize;
            for &k in &keys[s..e] {
                write_varint(k.0, out);
            }
        }
    }
    let _ = ComponentWorkPolicy::Eager;
    Ok(())
}

pub(crate) fn encode_routes_sec(
    routes: &[CompactRoute],
    route_children: &[u32],
    route_tags: &[StrId],
    out: &mut Vec<u8>,
) -> Result<(), WupError> {
    let n = u32::try_from(routes.len()).map_err(|_| WupError::VarintOverflow)?;
    write_varint(n, out);
    for r in routes {
        write_varint(r.path.0, out);
        write_varint(
            if r.target_frag.is_none() {
                0
            } else {
                r.target_frag.0 + 1
            },
            out,
        );
        write_varint(r.target_name.0, out);
        write_varint(
            if r.content_frag.is_none() {
                0
            } else {
                r.content_frag.0 + 1
            },
            out,
        );
        write_varint(r.allowed_query.0, out);
        write_varint(r.pending_component.0, out);
        write_varint(r.error_component.0, out);
        out.push(r.flags);
        write_varint(r.children_len, out);
        write_varint(r.cache_tags_len, out);
        write_varint(r.invalidates_len, out);
    }
    for r in routes {
        let s = r.children_start as usize;
        let e = s + r.children_len as usize;
        write_u32_slice(&route_children[s..e], out);
    }
    for r in routes {
        let s = r.cache_tags_start as usize;
        let e = s + r.cache_tags_len as usize;
        for &t in &route_tags[s..e] {
            write_varint(t.0, out);
        }
        let s = r.invalidates_start as usize;
        let e = s + r.invalidates_len as usize;
        for &t in &route_tags[s..e] {
            write_varint(t.0, out);
        }
    }
    Ok(())
}

pub(crate) fn encode_boundaries_sec(
    boundaries: &[CompactBoundary],
    out: &mut Vec<u8>,
) -> Result<(), WupError> {
    let n = u32::try_from(boundaries.len()).map_err(|_| WupError::VarintOverflow)?;
    write_varint(n, out);
    for b in boundaries {
        write_varint(b.declaration_id, out);
        write_varint(b.owner_frag.0, out);
        write_varint(b.owner_name.0, out);
        write_varint(
            if b.fallback_frag.is_none() {
                0
            } else {
                b.fallback_frag.0 + 1
            },
            out,
        );
        write_varint(b.name.0, out);
        write_varint(b.key.0, out);
        out.push(b.flags);
    }
    Ok(())
}

pub(crate) fn encode_style_closures_sec(
    closures: &[CompactStyleClosure],
    tags: &[StrId],
    chunks: &[u32],
    out: &mut Vec<u8>,
) -> Result<(), WupError> {
    let n = u32::try_from(closures.len()).map_err(|_| WupError::VarintOverflow)?;
    write_varint(n, out);
    let has_chunks = !chunks.is_empty();
    out.push(u8::from(has_chunks));
    for cl in closures {
        write_varint(cl.root.0, out);
    }
    for cl in closures {
        write_varint(cl.tags_len, out);
    }
    for &t in tags {
        write_varint(t.0, out);
    }
    if has_chunks {
        for cl in closures {
            write_varint(cl.chunks_len, out);
        }
        write_u32_slice(chunks, out);
    }
    Ok(())
}

pub(crate) fn encode_style_chunks_sec(
    chunks: &[CompactStyleChunk],
    tags: &[StrId],
    out: &mut Vec<u8>,
) -> Result<(), WupError> {
    let n = u32::try_from(chunks.len()).map_err(|_| WupError::VarintOverflow)?;
    write_varint(n, out);
    for ch in chunks {
        write_varint(ch.name.0, out);
        write_varint(ch.css.0, out);
        write_varint(ch.css_href.0, out);
        let sf: u8 = match ch.css_strategy {
            None => 0,
            Some(CssStrategy::Link) => 1,
            Some(CssStrategy::Style) => 2,
            Some(CssStrategy::Module) => 3,
        };
        out.push(sf);
        write_varint(ch.tags_len, out);
    }
    for &t in tags {
        write_varint(t.0, out);
    }
    Ok(())
}

pub(crate) fn encode_client_frags_sec(
    frags: &[CompactClientFragment],
    deps: &[StrId],
    state_keys: &[StrId],
    out: &mut Vec<u8>,
) -> Result<(), WupError> {
    let n = u32::try_from(frags.len()).map_err(|_| WupError::VarintOverflow)?;
    write_varint(n, out);
    for f in frags {
        write_varint(f.id.0, out);
        write_varint(f.owner.0, out);
        let sm: u8 = match f.state_mode {
            None => 0,
            Some(StateProjectionMode::None) => 1,
            Some(StateProjectionMode::Keys) => 2,
            Some(StateProjectionMode::All) => 3,
        };
        out.push(u8::from(f.entry) | (sm << 1));
        write_varint(f.deps_len, out);
        write_varint(f.state_keys_start, out);
        write_varint(f.state_keys_len, out);
    }
    for &d in deps {
        write_varint(d.0, out);
    }
    let sk_len = u32::try_from(state_keys.len()).map_err(|_| WupError::VarintOverflow)?;
    write_varint(sk_len, out);
    for &k in state_keys {
        write_varint(k.0, out);
    }
    Ok(())
}

pub(crate) fn encode_hydration_reads_sec(
    hr: &CompactHydrationReads,
    out: &mut Vec<u8>,
) -> Result<(), WupError> {
    let plan_n = u32::try_from(hr.plans.len()).map_err(|_| WupError::VarintOverflow)?;
    write_varint(plan_n, out);
    for p in &hr.plans {
        write_varint(p.owner.0, out);
        write_varint(p.roots_len, out);
        write_varint(p.nodes_len, out);
        out.push(u8::from(p.has_lazy_edges));
    }
    for r in &hr.roots {
        write_varint(r.key.0, out);
        let packed = (r.node << 1) | u32::from(r.reaches_event);
        write_varint(packed, out);
    }
    for n in &hr.nodes {
        write_varint(n.vals_len, out);
        write_varint(n.reps_len, out);
        write_varint(n.scopes_len, out);
        out.push(u8::from(n.reads_event));
    }
    for p in &hr.paths {
        let packed = (p.fields_len << 1) | u32::from(p.truthy);
        write_varint(packed, out);
    }
    for rep in &hr.repeats {
        write_varint(rep.fields_len, out);
        write_varint(rep.item, out);
    }
    for sc in &hr.scopes {
        write_varint(sc.node, out);
        write_varint(sc.lazy_fragment.0, out);
    }
    let write_field = |f: &CompactReadField, out: &mut Vec<u8>| {
        let has_idx = u32::from(f.array_index != u32::MAX);
        let packed = (f.key.0 << 1) | has_idx;
        write_varint(packed, out);
        if has_idx != 0 {
            write_varint(f.array_index, out);
        }
    };
    for p in &hr.paths {
        for f in hr.path_fields(p) {
            write_field(f, out);
        }
    }
    for rep in &hr.repeats {
        for f in hr.repeat_fields(rep) {
            write_field(f, out);
        }
    }
    Ok(())
}

pub(crate) fn encode_asset_preloads_sec(
    preloads: &[CompactAssetStylePreload],
    hrefs: &[StrId],
    out: &mut Vec<u8>,
) -> Result<(), WupError> {
    let n = u32::try_from(preloads.len()).map_err(|_| WupError::VarintOverflow)?;
    write_varint(n, out);
    for p in preloads {
        write_varint(p.root.0, out);
        write_varint(p.hrefs_len, out);
    }
    for &h in hrefs {
        write_varint(h.0, out);
    }
    Ok(())
}
