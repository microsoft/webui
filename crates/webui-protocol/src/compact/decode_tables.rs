// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Catalog table decoders and O(N) structural validators for `WUP2`.

use super::string_pool::{StrId, StringPool};
use super::varint::{read_u32_vec, read_u8, read_varint, WupError};
use super::{
    CompId, CompactAssetStylePreload, CompactBoundary, CompactClientFragment, CompactComponent,
    CompactHydrationReads, CompactProtocol, CompactReadField, CompactReadNode, CompactReadPath,
    CompactReadPlan, CompactReadRepeat, CompactReadRoot, CompactReadScope, CompactRoute,
    CompactStyleChunk, CompactStyleClosure, FragId,
};
use crate::enums::{CssStrategy, StateProjectionMode};

#[inline]
pub(super) fn read_str_id(input: &mut &[u8], strings: &StringPool) -> Result<StrId, WupError> {
    let id = StrId(read_varint(input)?);
    if !strings.contains(id) {
        return Err(WupError::OutOfBoundsId);
    }
    Ok(id)
}

pub(super) fn read_str_ids(
    input: &mut &[u8],
    strings: &StringPool,
    count: usize,
) -> Result<Box<[StrId]>, WupError> {
    if count > input.len() || count > (isize::MAX as usize) / size_of::<StrId>() {
        return Err(WupError::UnexpectedEof);
    }
    let mut ids = Vec::with_capacity(count);
    for _ in 0..count {
        ids.push(read_str_id(input, strings)?);
    }
    Ok(ids.into_boxed_slice())
}

#[inline]
fn read_opt_frag(input: &mut &[u8], slot_count: usize) -> Result<FragId, WupError> {
    let raw = read_varint(input)?;
    if raw == 0 {
        return Ok(FragId::NONE);
    }
    let idx = raw - 1;
    if (idx as usize) >= slot_count {
        return Err(WupError::OutOfBoundsId);
    }
    Ok(FragId(idx))
}

fn check_sorted_unique(ids: &[StrId], strings: &StringPool) -> Result<(), WupError> {
    for pair in ids.windows(2) {
        if strings.get(pair[0]) >= strings.get(pair[1]) {
            return Err(WupError::InvalidStructure);
        }
    }
    Ok(())
}

pub(crate) fn decode_named_roots_sec(
    input: &mut &[u8],
    strings: &StringPool,
    slot_count: usize,
) -> Result<Box<[(StrId, FragId)]>, WupError> {
    let n = read_varint(input)? as usize;
    if n.saturating_mul(2) > input.len() {
        return Err(WupError::UnexpectedEof);
    }
    let names = read_str_ids(input, strings, n)?;
    check_sorted_unique(&names, strings)?;
    if names.first().is_some_and(|id| id.is_empty()) {
        return Err(WupError::InvalidStructure);
    }
    let mut out = Vec::with_capacity(n);
    for &name in &names {
        let slot = read_varint(input)?;
        if (slot as usize) >= slot_count {
            return Err(WupError::OutOfBoundsId);
        }
        out.push((name, FragId(slot)));
    }
    Ok(out.into_boxed_slice())
}

pub(crate) fn decode_str_list_sec(
    input: &mut &[u8],
    strings: &StringPool,
) -> Result<Box<[StrId]>, WupError> {
    let n = read_varint(input)? as usize;
    read_str_ids(input, strings, n)
}

pub(crate) type ComponentsPair = (Box<[CompactComponent]>, Box<[StrId]>);
pub(crate) type RoutesTriple = (Box<[CompactRoute]>, Box<[u32]>, Box<[StrId]>);
pub(crate) type StyleClosuresTriple = (Box<[CompactStyleClosure]>, Box<[StrId]>, Box<[u32]>);
pub(crate) type StyleChunksPair = (Box<[CompactStyleChunk]>, Box<[StrId]>);
pub(crate) type ClientFragsTriple = (Box<[CompactClientFragment]>, Box<[StrId]>, Box<[StrId]>);
pub(crate) type AssetPreloadsPair = (Box<[CompactAssetStylePreload]>, Box<[StrId]>);

pub(crate) fn decode_components_sec(
    input: &mut &[u8],
    strings: &StringPool,
) -> Result<ComponentsPair, WupError> {
    let n = read_varint(input)? as usize;
    let mask = read_u8(input)?;
    if (mask & !0x1f) != 0 {
        return Err(WupError::InvalidFlag);
    }
    // Each component needs a tag, flags and one ID or length per present column.
    let columns = 2 + mask.count_ones() as usize;
    if n > input.len() / columns || n > (isize::MAX as usize) / size_of::<CompactComponent>() {
        return Err(WupError::UnexpectedEof);
    }
    let tags = read_str_ids(input, strings, n)?;
    check_sorted_unique(&tags, strings)?;

    // Fill the final rows column by column instead of allocating parallel arrays.
    let mut comps = Vec::with_capacity(n);
    for &tag in &tags {
        let f = read_varint(input)?;
        if (f & !0x3fff) != 0 || (f & 0b11) == 3 || ((f >> 5) & 0b111) > 4 {
            return Err(WupError::InvalidFlag);
        }
        comps.push(CompactComponent {
            tag,
            template: StrId::EMPTY,
            css: StrId::EMPTY,
            css_href: StrId::EMPTY,
            flags: u16::try_from(f).map_err(|_| WupError::InvalidFlag)?,
            hydration_keys_start: 0,
            hydration_keys_len: 0,
            navigation_keys_start: 0,
            navigation_keys_len: 0,
        });
    }
    if mask & (1 << 0) != 0 {
        for comp in &mut comps {
            comp.template = read_str_id(input, strings)?;
        }
    }
    if mask & (1 << 1) != 0 {
        for comp in &mut comps {
            comp.css = read_str_id(input, strings)?;
        }
    }
    if mask & (1 << 2) != 0 {
        for comp in &mut comps {
            comp.css_href = read_str_id(input, strings)?;
        }
    }
    let mut keys = Vec::new();
    if mask & (1 << 3) != 0 {
        read_key_spans(input, strings, &mut comps, false, &mut keys)?;
    }
    if mask & (1 << 4) != 0 {
        read_key_spans(input, strings, &mut comps, true, &mut keys)?;
    }
    Ok((comps.into_boxed_slice(), keys.into_boxed_slice()))
}

fn read_key_spans(
    input: &mut &[u8],
    strings: &StringPool,
    comps: &mut [CompactComponent],
    navigation: bool,
    pool: &mut Vec<StrId>,
) -> Result<(), WupError> {
    let mut cursor = u32::try_from(pool.len()).map_err(|_| WupError::VarintOverflow)?;
    for comp in comps {
        let (start, len) = read_span(input, &mut cursor)?;
        if navigation {
            comp.navigation_keys_start = start;
            comp.navigation_keys_len = len;
        } else {
            comp.hydration_keys_start = start;
            comp.hydration_keys_len = len;
        }
    }
    let total = cursor as usize - pool.len();
    if total > input.len() || cursor as usize > (isize::MAX as usize) / size_of::<StrId>() {
        return Err(WupError::UnexpectedEof);
    }
    pool.reserve_exact(total);
    for _ in 0..total {
        pool.push(read_str_id(input, strings)?);
    }
    Ok(())
}

fn read_span(input: &mut &[u8], cursor: &mut u32) -> Result<(u32, u32), WupError> {
    let start = *cursor;
    let len = read_varint(input)?;
    *cursor = start.checked_add(len).ok_or(WupError::VarintOverflow)?;
    Ok((start, len))
}

pub(crate) fn decode_routes_sec(
    input: &mut &[u8],
    strings: &StringPool,
    slot_count: usize,
) -> Result<RoutesTriple, WupError> {
    let n = read_varint(input)? as usize;
    if n.saturating_mul(11) > input.len() {
        return Err(WupError::UnexpectedEof);
    }
    let mut routes = Vec::with_capacity(n);
    let mut total_tags = 0;
    for _ in 0..n {
        let path = read_str_id(input, strings)?;
        let target_frag = read_opt_frag(input, slot_count)?;
        let target_name = read_str_id(input, strings)?;
        let content_frag = read_opt_frag(input, slot_count)?;
        let allowed_query = read_str_id(input, strings)?;
        let pending_component = read_str_id(input, strings)?;
        let error_component = read_str_id(input, strings)?;
        let flags = read_u8(input)?;
        if (flags & !0b111) != 0 {
            return Err(WupError::InvalidFlag);
        }
        let children_len = read_varint(input)?;
        let (cache_tags_start, cache_tags_len) = read_span(input, &mut total_tags)?;
        let (invalidates_start, invalidates_len) = read_span(input, &mut total_tags)?;
        routes.push(CompactRoute {
            path,
            target_frag,
            target_name,
            content_frag,
            allowed_query,
            pending_component,
            error_component,
            flags,
            children_start: 0,
            children_len,
            cache_tags_start,
            cache_tags_len,
            invalidates_start,
            invalidates_len,
        });
    }

    let mut has_parent = vec![false; n];
    let mut route_children = Vec::new();
    for (idx, r) in routes.iter_mut().enumerate() {
        let start = u32::try_from(route_children.len()).map_err(|_| WupError::VarintOverflow)?;
        let len = r.children_len as usize;
        if len > input.len() {
            return Err(WupError::UnexpectedEof);
        }
        for _ in 0..len {
            let child = read_varint(input)?;
            // Pre-order DFS requires child index > parent index, guaranteeing acyclicity in O(1),
            // and each route may have at most one parent (strict tree, never a diamond DAG).
            if (child as usize) <= idx
                || (child as usize) >= n
                || std::mem::replace(&mut has_parent[child as usize], true)
            {
                return Err(WupError::InvalidRouteTree);
            }
            route_children.push(child);
        }
        r.children_start = start;
    }

    let route_tags = read_str_ids(input, strings, total_tags as usize)?;
    Ok((
        routes.into_boxed_slice(),
        route_children.into_boxed_slice(),
        route_tags,
    ))
}

pub(crate) fn decode_boundaries_sec(
    input: &mut &[u8],
    strings: &StringPool,
    slot_count: usize,
) -> Result<Box<[CompactBoundary]>, WupError> {
    let n = read_varint(input)? as usize;
    if n.saturating_mul(7) > input.len() {
        return Err(WupError::UnexpectedEof);
    }
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let declaration_id = read_varint(input)?;
        let owner_raw = read_varint(input)?;
        if (owner_raw as usize) >= slot_count {
            return Err(WupError::OutOfBoundsId);
        }
        let owner_name = read_str_id(input, strings)?;
        let fallback_frag = read_opt_frag(input, slot_count)?;
        let name = read_str_id(input, strings)?;
        if strings.get(name).trim().is_empty() {
            return Err(WupError::InvalidStructure);
        }
        let key = read_str_id(input, strings)?;
        if !key.is_empty() && strings.get(key).trim().is_empty() {
            return Err(WupError::InvalidStructure);
        }
        let flags = read_u8(input)?;
        if (flags & !0b11) != 0 {
            return Err(WupError::InvalidFlag);
        }
        out.push(CompactBoundary {
            declaration_id,
            owner_frag: FragId(owner_raw),
            owner_name,
            fallback_frag,
            name,
            key,
            flags,
        });
    }
    Ok(out.into_boxed_slice())
}

pub(crate) fn decode_style_closures_sec(
    input: &mut &[u8],
    strings: &StringPool,
) -> Result<StyleClosuresTriple, WupError> {
    let n = read_varint(input)? as usize;
    let has_chunks = read_u8(input)?;
    if has_chunks > 1 || n.saturating_mul(2) > input.len() {
        return Err(WupError::InvalidFlag);
    }
    let roots = read_str_ids(input, strings, n)?;
    check_sorted_unique(&roots, strings)?;

    if n > (isize::MAX as usize) / size_of::<CompactStyleClosure>() {
        return Err(WupError::VarintOverflow);
    }
    let mut closures = Vec::with_capacity(n);
    let mut total_tags = 0;
    for &root in &roots {
        let (tags_start, tags_len) = read_span(input, &mut total_tags)?;
        closures.push(CompactStyleClosure {
            root,
            tags_start,
            tags_len,
            chunks_start: 0,
            chunks_len: 0,
        });
    }
    let tags = read_str_ids(input, strings, total_tags as usize)?;
    let mut total_chunks = 0;
    if has_chunks == 1 {
        for closure in &mut closures {
            (closure.chunks_start, closure.chunks_len) = read_span(input, &mut total_chunks)?;
        }
    }
    let chunks = read_u32_vec(input, total_chunks as usize)?;
    Ok((closures.into_boxed_slice(), tags, chunks.into_boxed_slice()))
}

pub(crate) fn decode_style_chunks_sec(
    input: &mut &[u8],
    strings: &StringPool,
) -> Result<StyleChunksPair, WupError> {
    let n = read_varint(input)? as usize;
    if n.saturating_mul(5) > input.len() {
        return Err(WupError::UnexpectedEof);
    }
    let mut chunks = Vec::with_capacity(n);
    let mut total_tags = 0;
    for _ in 0..n {
        let name = read_str_id(input, strings)?;
        let css = read_str_id(input, strings)?;
        let css_href = read_str_id(input, strings)?;
        let sf = read_u8(input)?;
        let css_strategy = match sf {
            0 => None,
            1 => Some(CssStrategy::Link),
            2 => Some(CssStrategy::Style),
            3 => Some(CssStrategy::Module),
            _ => return Err(WupError::InvalidFlag),
        };
        let (tags_start, tags_len) = read_span(input, &mut total_tags)?;
        chunks.push(CompactStyleChunk {
            name,
            css,
            css_href,
            css_strategy,
            tags_start,
            tags_len,
        });
    }
    let tags = read_str_ids(input, strings, total_tags as usize)?;
    Ok((chunks.into_boxed_slice(), tags))
}

pub(crate) fn decode_client_frags_sec(
    input: &mut &[u8],
    strings: &StringPool,
) -> Result<ClientFragsTriple, WupError> {
    let n = read_varint(input)? as usize;
    if n.saturating_mul(6) > input.len() {
        return Err(WupError::UnexpectedEof);
    }
    let mut ids = Vec::with_capacity(n);
    let mut frags = Vec::with_capacity(n);
    let mut total_deps = 0;
    for _ in 0..n {
        let id = read_str_id(input, strings)?;
        ids.push(id);
        let owner = read_str_id(input, strings)?;
        let flags = read_u8(input)?;
        if (flags & !0b111) != 0 {
            return Err(WupError::InvalidFlag);
        }
        let entry = (flags & 1) != 0;
        let state_mode = match (flags >> 1) & 0b11 {
            0 => None,
            1 => Some(StateProjectionMode::None),
            2 => Some(StateProjectionMode::Keys),
            3 => Some(StateProjectionMode::All),
            _ => return Err(WupError::InvalidFlag),
        };
        let (deps_start, deps_len) = read_span(input, &mut total_deps)?;
        let state_keys_start = read_varint(input)?;
        let state_keys_len = read_varint(input)?;
        frags.push(CompactClientFragment {
            id,
            owner,
            entry,
            state_mode,
            deps_start,
            deps_len,
            state_keys_start,
            state_keys_len,
        });
    }
    check_sorted_unique(&ids, strings)?;

    let deps = read_str_ids(input, strings, total_deps as usize)?;
    let state_keys = decode_str_list_sec(input, strings)?;
    for f in &frags {
        let end = (f.state_keys_start as usize)
            .checked_add(f.state_keys_len as usize)
            .ok_or(WupError::OutOfBoundsId)?;
        if end > state_keys.len() {
            return Err(WupError::OutOfBoundsId);
        }
    }
    Ok((frags.into_boxed_slice(), deps, state_keys))
}

pub(crate) fn decode_hydration_reads_sec(
    input: &mut &[u8],
    strings: &StringPool,
    comp_count: usize,
) -> Result<CompactHydrationReads, WupError> {
    let plan_n = read_varint(input)? as usize;
    if plan_n.saturating_mul(4) > input.len() {
        return Err(WupError::UnexpectedEof);
    }
    let mut plans = Vec::with_capacity(plan_n);
    let mut total_roots = 0usize;
    let mut total_nodes = 0usize;
    let mut prev_owner: Option<u32> = None;

    for _ in 0..plan_n {
        let owner = read_varint(input)?;
        if (owner as usize) >= comp_count {
            return Err(WupError::OutOfBoundsId);
        }
        if prev_owner.is_some_and(|p| owner <= p) {
            return Err(WupError::InvalidStructure);
        }
        prev_owner = Some(owner);
        let roots_len = read_varint(input)?;
        let nodes_len = read_varint(input)?;
        let flag = read_u8(input)?;
        if flag > 1 {
            return Err(WupError::InvalidFlag);
        }
        let roots_start = u32::try_from(total_roots).map_err(|_| WupError::VarintOverflow)?;
        let nodes_start = u32::try_from(total_nodes).map_err(|_| WupError::VarintOverflow)?;
        total_roots = total_roots
            .checked_add(roots_len as usize)
            .ok_or(WupError::VarintOverflow)?;
        total_nodes = total_nodes
            .checked_add(nodes_len as usize)
            .ok_or(WupError::VarintOverflow)?;
        plans.push(CompactReadPlan {
            owner: CompId(owner),
            roots_start,
            roots_len,
            nodes_start,
            nodes_len,
            has_lazy_edges: flag == 1,
        });
    }

    if total_roots.saturating_mul(2) > input.len() {
        return Err(WupError::UnexpectedEof);
    }
    let mut roots = Vec::with_capacity(total_roots);
    for _ in 0..total_roots {
        let key = read_str_id(input, strings)?;
        let packed = read_varint(input)?;
        roots.push(CompactReadRoot {
            key,
            node: packed >> 1,
            reaches_event: (packed & 1) != 0,
        });
    }

    if total_nodes.saturating_mul(4) > input.len() {
        return Err(WupError::UnexpectedEof);
    }
    let mut nodes = Vec::with_capacity(total_nodes);
    let mut total_paths = 0usize;
    let mut total_reps = 0usize;
    let mut total_scopes = 0usize;
    for _ in 0..total_nodes {
        let vals_len = read_varint(input)?;
        let reps_len = read_varint(input)?;
        let scopes_len = read_varint(input)?;
        let re = read_u8(input)?;
        if re > 1 {
            return Err(WupError::InvalidFlag);
        }
        let vals_start = u32::try_from(total_paths).map_err(|_| WupError::VarintOverflow)?;
        let reps_start = u32::try_from(total_reps).map_err(|_| WupError::VarintOverflow)?;
        let scopes_start = u32::try_from(total_scopes).map_err(|_| WupError::VarintOverflow)?;
        total_paths = total_paths
            .checked_add(vals_len as usize)
            .ok_or(WupError::VarintOverflow)?;
        total_reps = total_reps
            .checked_add(reps_len as usize)
            .ok_or(WupError::VarintOverflow)?;
        total_scopes = total_scopes
            .checked_add(scopes_len as usize)
            .ok_or(WupError::VarintOverflow)?;
        nodes.push(CompactReadNode {
            vals_start,
            vals_len,
            reps_start,
            reps_len,
            scopes_start,
            scopes_len,
            reads_event: re == 1,
        });
    }

    if total_paths > input.len() {
        return Err(WupError::UnexpectedEof);
    }
    let mut paths = Vec::with_capacity(total_paths);
    let mut total_fields = 0usize;
    for _ in 0..total_paths {
        let packed = read_varint(input)?;
        let fields_len = packed >> 1;
        let fields_start = u32::try_from(total_fields).map_err(|_| WupError::VarintOverflow)?;
        total_fields = total_fields
            .checked_add(fields_len as usize)
            .ok_or(WupError::VarintOverflow)?;
        paths.push(CompactReadPath {
            fields_start,
            fields_len,
            truthy: (packed & 1) != 0,
        });
    }

    if total_reps.saturating_mul(2) > input.len() {
        return Err(WupError::UnexpectedEof);
    }
    let mut repeats = Vec::with_capacity(total_reps);
    for _ in 0..total_reps {
        let fields_len = read_varint(input)?;
        let item = read_varint(input)?;
        let fields_start = u32::try_from(total_fields).map_err(|_| WupError::VarintOverflow)?;
        total_fields = total_fields
            .checked_add(fields_len as usize)
            .ok_or(WupError::VarintOverflow)?;
        repeats.push(CompactReadRepeat {
            fields_start,
            fields_len,
            item,
        });
    }

    if total_scopes.saturating_mul(2) > input.len() {
        return Err(WupError::UnexpectedEof);
    }
    let mut scopes = Vec::with_capacity(total_scopes);
    for _ in 0..total_scopes {
        let node = read_varint(input)?;
        let lazy_fragment = read_str_id(input, strings)?;
        scopes.push(CompactReadScope {
            node,
            lazy_fragment,
        });
    }

    if total_fields > input.len() {
        return Err(WupError::UnexpectedEof);
    }
    let mut fields = Vec::with_capacity(total_fields);
    for _ in 0..total_fields {
        let packed = read_varint(input)?;
        let key = StrId(packed >> 1);
        if !strings.contains(key) {
            return Err(WupError::OutOfBoundsId);
        }
        let array_index = if (packed & 1) != 0 {
            read_varint(input)?
        } else {
            u32::MAX
        };
        fields.push(CompactReadField { key, array_index });
    }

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

pub(crate) fn validate_hydration_reads(proto: &CompactProtocol) -> Result<(), WupError> {
    let hr = &proto.hydration_reads;
    for plan in &hr.plans {
        let rs = plan.roots_start as usize;
        let re = rs + plan.roots_len as usize;
        let plan_roots = &hr.roots[rs..re];
        for pair in plan_roots.windows(2) {
            if proto.str(pair[0].key) >= proto.str(pair[1].key) {
                return Err(WupError::InvalidStructure);
            }
        }
        for r in plan_roots {
            let k = proto.str(r.key);
            if k.is_empty() || k.contains('.') || r.node >= plan.nodes_len {
                return Err(WupError::InvalidStructure);
            }
        }
        let ns = plan.nodes_start as usize;
        let ne = ns + plan.nodes_len as usize;
        for n in &hr.nodes[ns..ne] {
            let rps = n.reps_start as usize;
            let rpe = rps + n.reps_len as usize;
            for rep in &hr.repeats[rps..rpe] {
                if rep.item >= plan.nodes_len {
                    return Err(WupError::OutOfBoundsId);
                }
            }
            let scs = n.scopes_start as usize;
            let sce = scs + n.scopes_len as usize;
            for sc in &hr.scopes[scs..sce] {
                if sc.node >= plan.nodes_len {
                    return Err(WupError::OutOfBoundsId);
                }
                if !sc.lazy_fragment.is_empty() {
                    if !plan.has_lazy_edges {
                        return Err(WupError::InvalidStructure);
                    }
                    let lazy_name = proto.str(sc.lazy_fragment);
                    let valid = proto.client_fragment(lazy_name).is_some_and(|cf| {
                        cf.entry && proto.component_id(proto.str(cf.owner)).is_some()
                    });
                    if !valid {
                        return Err(WupError::InvalidStructure);
                    }
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn decode_asset_preloads_sec(
    input: &mut &[u8],
    strings: &StringPool,
) -> Result<AssetPreloadsPair, WupError> {
    let n = read_varint(input)? as usize;
    if n.saturating_mul(2) > input.len() {
        return Err(WupError::UnexpectedEof);
    }
    let mut preloads = Vec::with_capacity(n);
    let mut total_hrefs = 0;
    for _ in 0..n {
        let root = read_str_id(input, strings)?;
        let (hrefs_start, hrefs_len) = read_span(input, &mut total_hrefs)?;
        preloads.push(CompactAssetStylePreload {
            root,
            hrefs_start,
            hrefs_len,
        });
    }
    let hrefs = read_str_ids(input, strings, total_hrefs as usize)?;
    Ok((preloads.into_boxed_slice(), hrefs))
}
