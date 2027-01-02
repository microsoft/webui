// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Deterministic lowering (`WebUIProtocol` IR -> [`CompactProtocol`]) and
//! `WUP2` section-tagged binary encoder.

use std::collections::{HashMap, HashSet};

use super::cond_bytecode::{count_condition_strings, CondId, CondPoolBuilder};
use super::encode_tables::{
    collect_catalog_strings, encode_asset_preloads_sec, encode_boundaries_sec,
    encode_client_frags_sec, encode_components_sec, encode_hydration_reads_sec,
    encode_named_roots_sec, encode_routes_sec, encode_str_list_sec, encode_style_chunks_sec,
    encode_style_closures_sec, lower_asset_preloads, lower_client_fragments, lower_components,
    lower_hydration_reads, lower_style_chunks, lower_style_closures,
};
use super::string_pool::{StrId, StringPoolBuilder};
use super::varint::{
    write_bytes_with_len, write_f64, write_section, write_u32_slice, write_varint, WupError,
};
use super::{
    CompId, CompactAttrExt, CompactBodyBlock, CompactBoundary, CompactForLoop, CompactMessage,
    CompactMessageArg, CompactOp, CompactProtocol, CompactRoute, CompactVirtualConfig, FragId,
    ATTR_FLAG_COMPLEX, ATTR_FLAG_RAW_VALUE, ATTR_FLAG_SKIP, ATTR_FLAG_START, ATTR_KIND_COND,
    ATTR_KIND_EMPTY, ATTR_KIND_MASK, ATTR_KIND_TEMPLATE, ATTR_KIND_VALUE, ATTR_WIRE_HAS_COND,
    ATTR_WIRE_HAS_TEMPLATE, ATTR_WIRE_HAS_VALUE, BOUNDARY_FLAG_DEFERRABLE,
    BOUNDARY_FLAG_MAY_REPEAT, MSG_ARG_KIND_NUMBER, MSG_ARG_KIND_PATH, MSG_ARG_KIND_TEXT, OP_ATTR,
    OP_BOUNDARY, OP_BOUNDARY_END, OP_COMPONENT, OP_COMPONENT_STYLE_SRC, OP_FOR, OP_FOR_VIRTUAL,
    OP_IF, OP_IF_LAZY, OP_MESSAGE, OP_OUTLET, OP_OUTLET_STYLE_SRC, OP_PLUGIN, OP_RAW, OP_RAW_SHORT,
    OP_ROUTE, OP_SIGNAL_BASE, PROTOCOL_V2_MAGIC, PROTOCOL_V2_VERSION, ROUTE_FLAG_EXACT,
    ROUTE_FLAG_KEEP_ALIVE, ROUTE_FLAG_STREAMING_STYLE_SOURCE, SEC_ASSET_STYLE_PRELOADS,
    SEC_BODY_BLOCK, SEC_BOUNDARIES, SEC_CLIENT_FRAGS, SEC_COMPONENTS, SEC_HEADER,
    SEC_HYDRATION_READS, SEC_MODULE_PRELOADS, SEC_NAMED_ROOTS, SEC_ROUTES, SEC_STYLE_CHUNKS,
    SEC_STYLE_CLOSURES, SEC_TOKENS, SHORT_RAW_LIMIT, SIGNAL_FLAG_RAW, SIGNAL_FLAG_RAW_TEXT_CONTEXT,
    SLOT_FLAG_CONTAINS_BOUNDARY, SLOT_FLAG_HAS_ROOT_VIRTUAL_FOR, SLOT_FLAG_HAS_ROUTES,
    SLOT_FLAG_MISSING, SLOT_FLAG_NAMED,
};
use crate::attrs::attribute_to_camel;
use crate::enums::{
    CssStrategy, InitialStateStrategy, VirtualAnchor, VirtualContainerKind, VirtualMode,
};
use crate::i18n::{MessageArgKind, MessageUse, MessageValue, MAX_MESSAGE_ARGS};
use crate::ir::{
    web_ui_fragment::Fragment, FragmentList, VirtualRepeatConfig, WebUIProtocol,
    WebUiFragmentAttribute, WebUiFragmentRoute,
};
use crate::{ProtocolError, Result};

impl CompactProtocol {
    /// Lower a build-time [`WebUIProtocol`] IR into an immutable, deterministic
    /// [`CompactProtocol`] arena.
    ///
    /// Does not run full semantic [`WebUIProtocol::validate`] so runtime error-path
    /// tests (dangling fragment targets, unbalanced streaming boundaries) lower
    /// faithfully via [`SLOT_FLAG_MISSING`] / sentinel offsets; [`WebUIProtocol::to_bytes`]
    /// validates before emitting wire bytes.
    pub fn from_ir(ir: &WebUIProtocol) -> Result<Self> {
        lower_protocol(ir).map_err(wup_encode_error)
    }

    /// Encode this [`CompactProtocol`] into deterministic `WUP2` binary bytes.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        encode_protocol_v2(self).map_err(wup_encode_error)
    }
}

#[cold]
#[inline(never)]
fn wup_encode_error(err: WupError) -> ProtocolError {
    ProtocolError::Validation(format!("WUP2 encode error: {err}"))
}

pub(crate) fn sid(ids: &HashMap<String, StrId>, value: &str) -> StrId {
    if value.is_empty() {
        StrId::EMPTY
    } else {
        ids.get(value).copied().unwrap_or(StrId::EMPTY)
    }
}

fn lower_protocol(ir: &WebUIProtocol) -> std::result::Result<CompactProtocol, WupError> {
    let mut frag_keys: Vec<&str> = ir.fragments.keys().map(String::as_str).collect();
    let (mut named_set, dangling) = collect_named_root_ids(ir, &frag_keys);
    for missing in dangling {
        frag_keys.push(missing);
        named_set.insert(missing);
    }
    // Place named roots first (`0..named_count`, smallest 1-byte varints!),
    // followed by unnamed synthetic slots — deterministic and idempotent under `to_ir()`.
    frag_keys.sort_unstable_by(|a, b| {
        let a_named = named_set.contains(a);
        let b_named = named_set.contains(b);
        b_named.cmp(&a_named).then_with(|| a.cmp(b))
    });
    let mut frag_slots: HashMap<&str, FragId> = HashMap::with_capacity(frag_keys.len());
    for (i, &k) in frag_keys.iter().enumerate() {
        let slot = u32::try_from(i).map_err(|_| WupError::VarintOverflow)?;
        frag_slots.insert(k, FragId(slot));
    }
    let mut comp_keys: Vec<&str> = ir.components.keys().map(String::as_str).collect();
    comp_keys.sort_unstable();
    let mut comp_ids: HashMap<&str, CompId> = HashMap::with_capacity(comp_keys.len());
    for (i, &k) in comp_keys.iter().enumerate() {
        comp_ids.insert(
            k,
            CompId(u32::try_from(i).map_err(|_| WupError::VarintOverflow)?),
        );
    }

    let mut spb = StringPoolBuilder::default();
    for &name in &frag_keys {
        if named_set.contains(name) {
            spb.count(name);
        }
        if let Some(list) = ir.fragments.get(name) {
            count_fragment_list_strings(list, &mut spb);
        }
    }
    collect_catalog_strings(ir, &mut spb);
    let (strings, str_ids, prop_name_overrides) = spb.finish()?;

    let mut lower_ctx = LowerBodyCtx {
        ir,
        frag_slots: &frag_slots,
        comp_ids: &comp_ids,
        str_ids: &str_ids,
        conds: CondPoolBuilder::new(),
        ops: Vec::new(),
        slot_offsets: Vec::with_capacity(frag_keys.len() + 1),
        slot_flags: Vec::with_capacity(frag_keys.len()),
        for_loops: Vec::new(),
        attr_ext: Vec::new(),
        messages: Vec::new(),
        message_args: Vec::new(),
        plugin_blob: Vec::new(),
        virtual_configs: Vec::new(),
        routes: Vec::new(),
        route_children: Vec::new(),
        route_tags: Vec::new(),
        boundaries: Vec::new(),
        precomputed_routes: None,
        precomputed_boundaries: None,
    };
    lower_ctx.lower_all_slots(&frag_keys)?;

    let named_roots: Box<[(StrId, FragId)]> = frag_keys
        .iter()
        .enumerate()
        .filter(|(_, k)| named_set.contains(**k))
        .map(|(i, k)| (sid(&str_ids, k), FragId(u32::try_from(i).unwrap_or(0))))
        .collect();
    for &(_, fid) in &named_roots {
        if let Some(flag) = lower_ctx.slot_flags.get_mut(fid.0 as usize) {
            *flag |= SLOT_FLAG_NAMED;
        }
    }

    let (cond_tape, cond_offsets) = lower_ctx.conds.finish();
    let body = CompactBodyBlock {
        strings,
        prop_name_overrides,
        slot_offsets: if frag_keys.is_empty() {
            Box::default()
        } else {
            lower_ctx.slot_offsets.into_boxed_slice()
        },
        slot_flags: lower_ctx.slot_flags.into_boxed_slice(),
        ops: lower_ctx.ops.into_boxed_slice(),
        for_loops: lower_ctx.for_loops.into_boxed_slice(),
        attr_ext: lower_ctx.attr_ext.into_boxed_slice(),
        messages: lower_ctx.messages.into_boxed_slice(),
        message_args: lower_ctx.message_args.into_boxed_slice(),
        cond_tape,
        cond_offsets,
        plugin_blob: lower_ctx.plugin_blob.into_boxed_slice(),
        virtual_configs: lower_ctx.virtual_configs.into_boxed_slice(),
    };

    let (components, component_keys) = lower_components(ir, &comp_keys, &str_ids)?;
    let (style_closures, style_closure_tags, style_closure_chunks) =
        lower_style_closures(ir, &str_ids)?;
    let (style_chunks, style_chunk_tags) = lower_style_chunks(ir, &str_ids)?;
    let (client_fragments, client_frag_deps, client_frag_state_keys) =
        lower_client_fragments(ir, &str_ids)?;
    let hydration_reads = lower_hydration_reads(ir, &comp_ids, &str_ids)?;
    let (asset_style_preloads, asset_style_hrefs) = lower_asset_preloads(ir, &str_ids)?;

    let tokens: Box<[StrId]> = ir.tokens.iter().map(|t| sid(&str_ids, t)).collect();
    let module_preloads: Box<[StrId]> = ir
        .module_preloads
        .iter()
        .map(|m| sid(&str_ids, m))
        .collect();

    Ok(CompactProtocol {
        build_id: ir.build_id.as_str().into(),
        asset_base: ir.asset_base.as_str().into(),
        css_strategy: CssStrategy::try_from(ir.css_strategy).unwrap_or_default(),
        initial_state_strategy: InitialStateStrategy::try_from(ir.initial_state_strategy)
            .unwrap_or_default(),
        component_render_css: sid(&str_ids, &ir.component_render_css),
        body,
        named_roots,
        components,
        component_keys,
        routes: lower_ctx.routes.into_boxed_slice(),
        route_children: lower_ctx.route_children.into_boxed_slice(),
        route_tags: lower_ctx.route_tags.into_boxed_slice(),
        boundaries: lower_ctx.boundaries.into_boxed_slice(),
        tokens,
        module_preloads,
        style_closures,
        style_closure_tags,
        style_closure_chunks,
        style_chunks,
        style_chunk_tags,
        client_fragments,
        client_frag_deps,
        client_frag_state_keys,
        hydration_reads,
        asset_style_preloads,
        asset_style_hrefs,
    })
}

/// Determine the minimal set of fragment IDs that must retain string names in
/// `SEC_NAMED_ROOTS`. All internal synthetic IDs (`if-*`, `for-*`, `attr-*`,
/// route content, boundary fallbacks) are omitted from the wire and string pool.
pub(crate) fn collect_named_root_ids<'a>(
    ir: &'a WebUIProtocol,
    frag_keys: &[&'a str],
) -> (HashSet<&'a str>, HashSet<&'a str>) {
    let mut named: HashSet<&'a str> = HashSet::new();
    let mut has_incoming: HashSet<&'a str> = HashSet::with_capacity(frag_keys.len());
    let mut dangling: HashSet<&'a str> = HashSet::new();

    for tag in ir.components.keys() {
        named.insert(tag.as_str());
    }
    for root in ir.style_closures.keys() {
        named.insert(root.as_str());
    }
    for id in ir.client_fragments.keys() {
        named.insert(id.as_str());
    }

    let mut note_target = |id: &'a str| {
        if !id.is_empty() {
            has_incoming.insert(id);
            if !ir.fragments.contains_key(id) {
                dangling.insert(id);
            }
        }
    };

    for list in ir.fragments.values() {
        for item in &list.fragments {
            match item.fragment.as_ref() {
                Some(Fragment::Component(c)) => {
                    named.insert(c.fragment_id.as_str());
                    note_target(c.fragment_id.as_str());
                }
                Some(Fragment::IfCond(ic)) => {
                    note_target(ic.fragment_id.as_str());
                    if ic.lazy {
                        named.insert(ic.fragment_id.as_str());
                    }
                }
                Some(Fragment::ForLoop(fl)) => {
                    note_target(fl.fragment_id.as_str());
                }
                Some(Fragment::Attribute(attr)) if !attr.template.is_empty() => {
                    note_target(attr.template.as_str());
                }
                Some(Fragment::Boundary(b)) => {
                    named.insert(b.owner_fragment_id.as_str());
                    if !b.fallback_fragment_id.is_empty() {
                        note_target(b.fallback_fragment_id.as_str());
                    }
                }
                Some(Fragment::Route(r)) => {
                    let mut stack = vec![r.as_ref()];
                    while let Some(route) = stack.pop() {
                        if !route.fragment_id.is_empty() {
                            named.insert(route.fragment_id.as_str());
                            note_target(route.fragment_id.as_str());
                        }
                        if !route.content_fragment_id.is_empty() {
                            note_target(route.content_fragment_id.as_str());
                        }
                        if !route.pending_component.is_empty() {
                            named.insert(route.pending_component.as_str());
                        }
                        if !route.error_component.is_empty() {
                            named.insert(route.error_component.as_str());
                        }
                        stack.extend(route.children.iter());
                    }
                }
                _ => {}
            }
        }
    }

    // Any fragment with in-degree 0 (entries like `index.html`) keeps its name.
    for &key in frag_keys {
        if !has_incoming.contains(key) {
            named.insert(key);
        }
    }
    (named, dangling)
}

pub(crate) fn count_fragment_list_strings(list: &FragmentList, spb: &mut StringPoolBuilder) {
    for item in &list.fragments {
        if let Some(Fragment::Raw(r)) = item.fragment.as_ref() {
            spb.count(&r.value);
        }
    }
    count_fragment_list_non_raw_strings(list, true, spb);
}

pub(crate) fn count_fragment_list_non_raw_strings(
    list: &FragmentList,
    include_global_refs: bool,
    spb: &mut StringPoolBuilder,
) {
    for item in &list.fragments {
        match item.fragment.as_ref() {
            Some(Fragment::Signal(s)) => spb.count(&s.value),
            Some(Fragment::Message(m)) => count_message_strings(m, spb),
            Some(Fragment::Component(c)) if include_global_refs => spb.count(&c.fragment_id),
            Some(Fragment::ForLoop(fl)) => {
                spb.count(&fl.item);
                spb.count(&fl.collection);
                if let Some(vc) = fl.virtual_config.as_deref() {
                    spb.count(&vc.columns_path);
                    spb.count(&vc.count_path);
                    spb.count(&vc.start_path);
                    spb.count(&vc.row_unit);
                    spb.count(&vc.column_unit);
                    if let Some(ref sc) = vc.sticky_condition {
                        count_condition_strings(sc, |s| spb.count(s));
                    }
                }
            }
            Some(Fragment::IfCond(ic)) => {
                if let Some(ref c) = ic.condition {
                    count_condition_strings(c, |s| spb.count(s));
                }
            }
            Some(Fragment::Attribute(attr)) => count_attribute_strings(attr, spb),
            Some(Fragment::Boundary(b)) if include_global_refs => {
                spb.count(&b.owner_fragment_id);
                spb.count(&b.name);
                if let Some(ref k) = b.key {
                    spb.count(k);
                }
            }
            Some(Fragment::Route(r)) if include_global_refs => count_route_strings(r, spb),
            _ => {}
        }
    }
}

pub(crate) fn count_shell_external_route_boundary_strings(
    list: &FragmentList,
    spb: &mut StringPoolBuilder,
) {
    for item in &list.fragments {
        match item.fragment.as_ref() {
            Some(Fragment::Route(r)) => count_route_strings(r, spb),
            Some(Fragment::Boundary(b)) => {
                spb.count(&b.owner_fragment_id);
                spb.count(&b.name);
                if let Some(ref k) = b.key {
                    spb.count(k);
                }
            }
            _ => {}
        }
    }
}

fn count_route_strings(root: &WebUiFragmentRoute, spb: &mut StringPoolBuilder) {
    let mut stack = vec![root];
    while let Some(r) = stack.pop() {
        spb.count(&r.path);
        spb.count(&r.fragment_id);
        spb.count(&r.allowed_query);
        spb.count(&r.pending_component);
        spb.count(&r.error_component);
        for t in &r.cache_tags {
            spb.count(t);
        }
        for t in &r.invalidates {
            spb.count(t);
        }
        stack.extend(r.children.iter());
    }
}

struct LowerBodyCtx<'a> {
    ir: &'a WebUIProtocol,
    frag_slots: &'a HashMap<&'a str, FragId>,
    comp_ids: &'a HashMap<&'a str, CompId>,
    str_ids: &'a HashMap<String, StrId>,
    conds: CondPoolBuilder,
    ops: Vec<CompactOp>,
    slot_offsets: Vec<u32>,
    slot_flags: Vec<u8>,
    for_loops: Vec<CompactForLoop>,
    attr_ext: Vec<CompactAttrExt>,
    messages: Vec<CompactMessage>,
    message_args: Vec<CompactMessageArg>,
    plugin_blob: Vec<u8>,
    virtual_configs: Vec<CompactVirtualConfig>,
    routes: Vec<CompactRoute>,
    route_children: Vec<u32>,
    route_tags: Vec<StrId>,
    boundaries: Vec<CompactBoundary>,
    precomputed_routes: Option<&'a HashMap<(usize, usize), u32>>,
    precomputed_boundaries: Option<&'a HashMap<u32, u32>>,
}

impl<'a> LowerBodyCtx<'a> {
    fn lower_all_slots(&mut self, frag_keys: &[&str]) -> std::result::Result<(), WupError> {
        let indexed: Vec<(usize, &str)> = frag_keys.iter().copied().enumerate().collect();
        self.lower_indexed_slots(&indexed)
    }

    fn lower_indexed_slots(
        &mut self,
        indexed_keys: &[(usize, &str)],
    ) -> std::result::Result<(), WupError> {
        self.lower_indexed_slots_with_overrides(indexed_keys, None)
    }

    fn lower_indexed_slots_with_overrides(
        &mut self,
        indexed_keys: &[(usize, &str)],
        overrides: Option<&HashMap<String, FragmentList>>,
    ) -> std::result::Result<(), WupError> {
        self.slot_offsets.push(0);
        for &(global_slot, key) in indexed_keys {
            let Some(list) = overrides
                .and_then(|map| map.get(key))
                .or_else(|| self.ir.fragments.get(key))
            else {
                self.slot_flags.push(SLOT_FLAG_MISSING);
                let end = u32::try_from(self.ops.len()).map_err(|_| WupError::VarintOverflow)?;
                self.slot_offsets.push(end);
                continue;
            };
            let slot_start = self.ops.len();
            let mut flags = if list.contains_boundary {
                SLOT_FLAG_CONTAINS_BOUNDARY
            } else {
                0
            };
            let mut open_boundary_op: Option<(u32, usize)> = None;
            let mut maybe_root_virtual = false;

            for (op_pos, item) in list.fragments.iter().enumerate() {
                let Some(inner) = item.fragment.as_ref() else {
                    continue;
                };
                match inner {
                    Fragment::Route(_) => flags |= SLOT_FLAG_HAS_ROUTES,
                    Fragment::ForLoop(fl) if fl.virtual_config.is_some() => {
                        maybe_root_virtual = true;
                    }
                    Fragment::IfCond(_) => maybe_root_virtual = true,
                    _ => {}
                }
                self.lower_op(
                    inner,
                    (global_slot, op_pos, slot_start),
                    &mut open_boundary_op,
                )?;
            }
            if maybe_root_virtual && component_has_root_virtual_for(self.ir, key) {
                flags |= SLOT_FLAG_HAS_ROOT_VIRTUAL_FOR;
            }
            self.slot_flags.push(flags);
            let end = u32::try_from(self.ops.len()).map_err(|_| WupError::VarintOverflow)?;
            self.slot_offsets.push(end);
        }
        Ok(())
    }

    fn lower_op(
        &mut self,
        frag: &Fragment,
        pos: (usize, usize, usize),
        open_boundary_op: &mut Option<(u32, usize)>,
    ) -> std::result::Result<(), WupError> {
        let (global_slot, op_pos, slot_start) = pos;
        match frag {
            Fragment::Raw(r) => self.ops.push(CompactOp::Raw(sid(self.str_ids, &r.value))),
            Fragment::Signal(s) => {
                let mut flags = 0u8;
                if s.raw {
                    flags |= SIGNAL_FLAG_RAW;
                }
                if s.raw_text_context {
                    flags |= SIGNAL_FLAG_RAW_TEXT_CONTEXT;
                }
                self.ops.push(CompactOp::Signal {
                    value: sid(self.str_ids, &s.value),
                    flags,
                });
            }
            Fragment::Message(msg) => self.lower_message(msg)?,
            Fragment::Component(c) => {
                let target = self
                    .frag_slots
                    .get(c.fragment_id.as_str())
                    .copied()
                    .ok_or(WupError::OutOfBoundsId)?;
                let comp = self
                    .comp_ids
                    .get(c.fragment_id.as_str())
                    .copied()
                    .unwrap_or(CompId::NONE);
                self.ops.push(CompactOp::Component {
                    target,
                    comp,
                    streaming_style_source: c.streaming_style_source,
                });
            }
            Fragment::ForLoop(fl) => {
                let target = self
                    .frag_slots
                    .get(fl.fragment_id.as_str())
                    .copied()
                    .ok_or(WupError::OutOfBoundsId)?;
                let virtual_config = match fl.virtual_config.as_deref() {
                    Some(vc) => self.lower_virtual_config(vc)?,
                    None => u32::MAX,
                };
                let idx =
                    u32::try_from(self.for_loops.len()).map_err(|_| WupError::VarintOverflow)?;
                self.for_loops.push(CompactForLoop {
                    item: sid(self.str_ids, &fl.item),
                    collection: sid(self.str_ids, &fl.collection),
                    target,
                    virtual_config,
                });
                self.ops.push(CompactOp::ForLoop(idx));
            }
            Fragment::IfCond(ic) => {
                let target = self
                    .frag_slots
                    .get(ic.fragment_id.as_str())
                    .copied()
                    .ok_or(WupError::OutOfBoundsId)?;
                let cond = match ic.condition.as_ref() {
                    Some(c) => self.conds.intern(c, self.str_ids)?,
                    None => CondId::NONE,
                };
                self.ops.push(CompactOp::IfCond {
                    cond,
                    target,
                    lazy: ic.lazy,
                });
            }
            Fragment::Attribute(attr) => self.lower_attribute(attr)?,
            Fragment::Plugin(p) => {
                let start =
                    u32::try_from(self.plugin_blob.len()).map_err(|_| WupError::VarintOverflow)?;
                let len = u32::try_from(p.data.len()).map_err(|_| WupError::VarintOverflow)?;
                self.plugin_blob.extend_from_slice(&p.data);
                self.ops.push(CompactOp::Plugin { start, len });
            }
            Fragment::Route(r) => {
                let idx = if let Some(pre) = self.precomputed_routes {
                    *pre.get(&(global_slot, op_pos))
                        .ok_or(WupError::OutOfBoundsId)?
                } else {
                    self.lower_route_tree(r)?
                };
                self.ops.push(CompactOp::Route(idx));
            }
            Fragment::Outlet(o) => self.ops.push(CompactOp::Outlet {
                streaming_style_source: o.streaming_style_source,
            }),
            Fragment::Boundary(b) => {
                let b_idx = if let Some(pre) = self.precomputed_boundaries {
                    *pre.get(&b.declaration_id).ok_or(WupError::OutOfBoundsId)?
                } else {
                    self.lower_boundary_record(b)?
                };
                let op_pos = self.ops.len();
                *open_boundary_op = Some((b.declaration_id, op_pos));
                self.ops.push(CompactOp::Boundary {
                    idx: b_idx,
                    end_offset: u32::MAX,
                });
            }
            Fragment::BoundaryEnd(decl_id) => {
                let local_end = u32::try_from(self.ops.len() - slot_start)
                    .map_err(|_| WupError::VarintOverflow)?;
                if let Some((open_id, op_pos)) = open_boundary_op.take() {
                    if open_id == *decl_id {
                        if let Some(CompactOp::Boundary { end_offset, .. }) =
                            self.ops.get_mut(op_pos)
                        {
                            *end_offset = local_end;
                        }
                    }
                }
                self.ops.push(CompactOp::BoundaryEnd(*decl_id));
            }
        }
        Ok(())
    }

    fn lower_message(&mut self, msg: &MessageUse) -> std::result::Result<(), WupError> {
        if msg.key.is_empty() || msg.args.len() > MAX_MESSAGE_ARGS {
            return Err(WupError::InvalidStructure);
        }
        let args_start =
            u32::try_from(self.message_args.len()).map_err(|_| WupError::VarintOverflow)?;
        let args_len = u32::try_from(msg.args.len()).map_err(|_| WupError::VarintOverflow)?;
        for arg in &msg.args {
            if msg.args.len() > 1 && arg.name.is_empty() {
                return Err(WupError::InvalidStructure);
            }
            let (kind, raw_val) = match &arg.value {
                MessageValue::Path(v) => (MessageArgKind::Path, v.as_str()),
                MessageValue::Text(v) => (MessageArgKind::Text, v.as_str()),
                MessageValue::Number(v) => (MessageArgKind::Number, v.as_str()),
            };
            self.message_args.push(CompactMessageArg {
                name: sid(self.str_ids, &arg.name),
                kind,
                value: sid(self.str_ids, raw_val),
            });
        }
        let idx = u32::try_from(self.messages.len()).map_err(|_| WupError::VarintOverflow)?;
        self.messages.push(CompactMessage {
            slot: msg.slot,
            key: sid(self.str_ids, &msg.key),
            args_start,
            args_len,
        });
        self.ops.push(CompactOp::Message(idx));
        Ok(())
    }

    fn lower_attribute(
        &mut self,
        attr: &WebUiFragmentAttribute,
    ) -> std::result::Result<(), WupError> {
        let mut base_flags = 0u8;
        if attr.complex {
            base_flags |= ATTR_FLAG_COMPLEX;
        }
        if attr.attr_start {
            base_flags |= ATTR_FLAG_START;
        }
        if attr.attr_skip {
            base_flags |= ATTR_FLAG_SKIP;
        }
        if attr.raw_value {
            base_flags |= ATTR_FLAG_RAW_VALUE;
        }
        let name = sid(self.str_ids, &attr.name);
        let value = sid(self.str_ids, &attr.value);
        let template = if attr.template.is_empty() {
            FragId::NONE
        } else {
            self.frag_slots
                .get(attr.template.as_str())
                .copied()
                .ok_or(WupError::OutOfBoundsId)?
        };
        let cond = match attr.condition_tree.as_ref() {
            Some(ct) => self.conds.intern(ct, self.str_ids)?,
            None => CondId::NONE,
        };
        let present =
            u8::from(!value.is_empty()) + u8::from(!template.is_none()) + u8::from(!cond.is_none());
        if present <= 1 {
            let (kind, operand) = if !value.is_empty() {
                (ATTR_KIND_VALUE, value.0)
            } else if !template.is_none() {
                (ATTR_KIND_TEMPLATE, template.0)
            } else if !cond.is_none() {
                (ATTR_KIND_COND, cond.0)
            } else {
                (ATTR_KIND_EMPTY, 0)
            };
            self.ops.push(CompactOp::Attribute {
                name,
                operand,
                flags: base_flags | kind,
            });
        } else {
            let idx = u32::try_from(self.attr_ext.len()).map_err(|_| WupError::VarintOverflow)?;
            self.attr_ext.push(CompactAttrExt {
                name,
                value,
                template,
                cond,
                flags: base_flags,
            });
            self.ops.push(CompactOp::AttributeExt(idx));
        }
        Ok(())
    }

    fn lower_virtual_config(
        &mut self,
        vc: &VirtualRepeatConfig,
    ) -> std::result::Result<u32, WupError> {
        let sticky_condition = match vc.sticky_condition.as_ref() {
            Some(c) => self.conds.intern(c, self.str_ids)?,
            None => CondId::NONE,
        };
        let idx =
            u32::try_from(self.virtual_configs.len()).map_err(|_| WupError::VarintOverflow)?;
        self.virtual_configs.push(CompactVirtualConfig {
            mode: VirtualMode::try_from(vc.mode).unwrap_or_default(),
            anchor: VirtualAnchor::try_from(vc.anchor).unwrap_or_default(),
            container_kind: VirtualContainerKind::try_from(vc.container_kind).unwrap_or_default(),
            is_aria_grid: vc.is_aria_grid,
            row_size: vc.row_size,
            column_size: vc.column_size,
            table_cols: vc.table_cols,
            columns_literal: vc.columns_literal,
            columns_path: sid(self.str_ids, &vc.columns_path),
            count_path: sid(self.str_ids, &vc.count_path),
            start_path: sid(self.str_ids, &vc.start_path),
            sticky_condition,
            row_unit: sid(self.str_ids, &vc.row_unit),
            column_unit: sid(self.str_ids, &vc.column_unit),
            ssr_window_rows: vc.ssr_window_rows,
        });
        Ok(idx)
    }

    /// Lower a route subtree iteratively in pre-order DFS into flat `routes` + `route_children`.
    fn lower_route_tree(
        &mut self,
        root: &WebUiFragmentRoute,
    ) -> std::result::Result<u32, WupError> {
        let root_idx = u32::try_from(self.routes.len()).map_err(|_| WupError::VarintOverflow)?;
        // Iterative pre-order: allocate node, record child indices on parent.
        let mut stack: Vec<(Option<usize>, &WebUiFragmentRoute)> = vec![(None, root)];
        let mut pending_children: Vec<Vec<u32>> = Vec::new();
        let base_idx = self.routes.len();

        while let Some((parent_rel, node)) = stack.pop() {
            let my_abs = self.routes.len();
            let my_rel = my_abs - base_idx;
            let my_u32 = u32::try_from(my_abs).map_err(|_| WupError::VarintOverflow)?;
            if let Some(p) = parent_rel {
                pending_children[p].push(my_u32);
            }
            pending_children.push(Vec::with_capacity(node.children.len()));

            let target_frag = if node.fragment_id.is_empty() {
                FragId::NONE
            } else {
                self.frag_slots
                    .get(node.fragment_id.as_str())
                    .copied()
                    .ok_or(WupError::OutOfBoundsId)?
            };
            let content_frag = if node.content_fragment_id.is_empty() {
                FragId::NONE
            } else {
                self.frag_slots
                    .get(node.content_fragment_id.as_str())
                    .copied()
                    .ok_or(WupError::OutOfBoundsId)?
            };
            let mut flags = 0u8;
            if node.exact {
                flags |= ROUTE_FLAG_EXACT;
            }
            if node.keep_alive {
                flags |= ROUTE_FLAG_KEEP_ALIVE;
            }
            if node.streaming_style_source {
                flags |= ROUTE_FLAG_STREAMING_STYLE_SOURCE;
            }
            let cache_tags_start =
                u32::try_from(self.route_tags.len()).map_err(|_| WupError::VarintOverflow)?;
            for tag in &node.cache_tags {
                self.route_tags.push(sid(self.str_ids, tag));
            }
            let cache_tags_len =
                u32::try_from(node.cache_tags.len()).map_err(|_| WupError::VarintOverflow)?;
            let invalidates_start =
                u32::try_from(self.route_tags.len()).map_err(|_| WupError::VarintOverflow)?;
            for inv in &node.invalidates {
                self.route_tags.push(sid(self.str_ids, inv));
            }
            let invalidates_len =
                u32::try_from(node.invalidates.len()).map_err(|_| WupError::VarintOverflow)?;

            self.routes.push(CompactRoute {
                path: sid(self.str_ids, &node.path),
                target_frag,
                target_name: sid(self.str_ids, &node.fragment_id),
                content_frag,
                allowed_query: sid(self.str_ids, &node.allowed_query),
                pending_component: sid(self.str_ids, &node.pending_component),
                error_component: sid(self.str_ids, &node.error_component),
                flags,
                children_start: 0,
                children_len: 0,
                cache_tags_start,
                cache_tags_len,
                invalidates_start,
                invalidates_len,
            });

            // Push children in reverse so pre-order visits them in original declaration order.
            for child in node.children.iter().rev() {
                stack.push((Some(my_rel), child));
            }
        }

        for (rel, kids) in pending_children.into_iter().enumerate() {
            let start =
                u32::try_from(self.route_children.len()).map_err(|_| WupError::VarintOverflow)?;
            let len = u32::try_from(kids.len()).map_err(|_| WupError::VarintOverflow)?;
            if !kids.is_empty() {
                self.route_children.extend_from_slice(&kids);
            }
            let r = &mut self.routes[base_idx + rel];
            r.children_start = start;
            r.children_len = len;
        }

        Ok(root_idx)
    }

    fn lower_boundary_record(
        &mut self,
        b: &crate::ir::WebUiFragmentBoundary,
    ) -> std::result::Result<u32, WupError> {
        let owner_frag = self
            .frag_slots
            .get(b.owner_fragment_id.as_str())
            .copied()
            .ok_or(WupError::OutOfBoundsId)?;
        let fallback_frag = if b.fallback_fragment_id.is_empty() {
            FragId::NONE
        } else {
            self.frag_slots
                .get(b.fallback_fragment_id.as_str())
                .copied()
                .ok_or(WupError::OutOfBoundsId)?
        };
        let mut flags = 0u8;
        if b.may_repeat {
            flags |= BOUNDARY_FLAG_MAY_REPEAT;
        }
        if b.deferrable {
            flags |= BOUNDARY_FLAG_DEFERRABLE;
        }
        let b_idx = u32::try_from(self.boundaries.len()).map_err(|_| WupError::VarintOverflow)?;
        self.boundaries.push(CompactBoundary {
            declaration_id: b.declaration_id,
            owner_frag,
            owner_name: sid(self.str_ids, &b.owner_fragment_id),
            fallback_frag,
            name: sid(self.str_ids, &b.name),
            key: b
                .key
                .as_deref()
                .map_or(StrId::EMPTY, |k| sid(self.str_ids, k)),
            flags,
        });
        Ok(b_idx)
    }
}

/// Output of [`lower_sharded_protocol`]: the shell catalog+body, per-shard
/// self-contained [`CompactBodyBlock`]s, and the exact global route index map.
#[cfg(feature = "shards")]
pub(crate) struct LoweredShardedProtocol {
    pub(crate) catalog: CompactProtocol,
    pub(crate) shell_global_slots: Vec<u32>,
    /// Index `shard_id - 1` holds `(global_slots, body)` for shard `shard_id`.
    pub(crate) shard_bodies: Vec<(Vec<u32>, CompactBodyBlock)>,
    /// Maps `(global_slot, op_pos)` of every `Fragment::Route` to its root index
    /// inside `catalog.routes`.
    pub(crate) route_idx_by_pos: HashMap<(usize, usize), u32>,
}

/// Lower a finalized monolithic [`WebUIProtocol`] into a shell [`CompactProtocol`]
/// (catalog + shell-owned fragments) and one self-contained [`CompactBodyBlock`]
/// per non-shell shard, preserving global `FragId`, `CompId`, `Route`, and
/// `Boundary` indices across all shards.
///
/// Optional `fragment_overrides` substitute per-slot [`FragmentList`]s (such as
/// shard-local `Raw` coalescing overrides) without cloning `ir`.
#[cfg(feature = "shards")]
pub(crate) fn lower_sharded_protocol(
    ir: &WebUIProtocol,
    sorted_ids: &[String],
    owner_shard_id: &[u32],
    shard_count: usize,
    (entry_id, fragment_overrides): (Option<&str>, Option<&HashMap<String, FragmentList>>),
) -> std::result::Result<LoweredShardedProtocol, WupError> {
    let mut frag_slots: HashMap<&str, FragId> = HashMap::with_capacity(sorted_ids.len());
    for (i, id) in sorted_ids.iter().enumerate() {
        let slot = u32::try_from(i).map_err(|_| WupError::VarintOverflow)?;
        frag_slots.insert(id.as_str(), FragId(slot));
    }
    let mut comp_keys: Vec<&str> = ir.components.keys().map(String::as_str).collect();
    comp_keys.sort_unstable();
    let mut comp_ids: HashMap<&str, CompId> = HashMap::with_capacity(comp_keys.len());
    for (i, &k) in comp_keys.iter().enumerate() {
        comp_ids.insert(
            k,
            CompId(u32::try_from(i).map_err(|_| WupError::VarintOverflow)?),
        );
    }

    // Build shell StringPool: catalog + all global routes/boundaries + shell-owned fragments + named roots.
    let named_set = ir.named_root_ids_with_entry(entry_id);
    let mut shell_spb = StringPoolBuilder::default();
    collect_catalog_strings(ir, &mut shell_spb);
    let mut shell_indexed: Vec<(usize, &str)> = Vec::new();
    let mut shell_global_slots: Vec<u32> = Vec::new();

    for (slot, id) in sorted_ids.iter().enumerate() {
        if named_set.contains(id.as_str()) {
            shell_spb.count(id);
        }
        let Some(list) = fragment_overrides
            .and_then(|map| map.get(id.as_str()))
            .or_else(|| ir.fragments.get(id.as_str()))
        else {
            continue;
        };
        if owner_shard_id[slot] == 0 {
            count_fragment_list_strings(list, &mut shell_spb);
            shell_indexed.push((slot, id.as_str()));
            shell_global_slots.push(u32::try_from(slot).map_err(|_| WupError::VarintOverflow)?);
        } else {
            // Non-shell route and boundary metadata live in the shell's global tables.
            count_shell_external_route_boundary_strings(list, &mut shell_spb);
        }
    }
    let (shell_strings, shell_str_ids, shell_prop_overrides) = shell_spb.finish()?;

    // Lower ALL global routes and boundaries into the shell context first so every
    // shard op references the exact same global `Route` / `Boundary` index.
    let mut shell_ctx = new_lower_body_ctx(
        ir,
        (&frag_slots, &comp_ids, &shell_str_ids),
        shell_indexed.len(),
    );
    let (route_idx_by_pos, boundary_idx_by_decl) = lower_global_routes_and_boundaries(
        &mut shell_ctx,
        sorted_ids
            .iter()
            .enumerate()
            .map(|(i, id)| (i, id.as_str())),
        fragment_overrides,
    )?;

    // Now lower shell-owned slots referencing the precomputed global routes & boundaries.
    shell_ctx.precomputed_routes = Some(&route_idx_by_pos);
    shell_ctx.precomputed_boundaries = Some(&boundary_idx_by_decl);
    shell_ctx.lower_indexed_slots_with_overrides(&shell_indexed, fragment_overrides)?;

    let catalog = assemble_shell_catalog(
        ir,
        shell_ctx,
        (
            shell_strings,
            shell_prop_overrides,
            shell_indexed.is_empty(),
        ),
        (&comp_keys, &comp_ids, &shell_str_ids),
        (
            sorted_ids
                .iter()
                .enumerate()
                .map(|(i, id)| (i, id.as_str())),
            &named_set,
        ),
    )?;

    // Lower each non-shell shard into its own isolated StringPool + CompactBodyBlock.
    let mut shard_bodies = Vec::with_capacity(shard_count);
    for shard_id in 1..=shard_count {
        let sid_u32 = u32::try_from(shard_id).map_err(|_| WupError::VarintOverflow)?;
        let mut spb = StringPoolBuilder::default();
        let mut indexed: Vec<(usize, &str)> = Vec::new();
        let mut global_slots: Vec<u32> = Vec::new();
        for (slot, id) in sorted_ids.iter().enumerate() {
            if owner_shard_id[slot] == sid_u32 {
                if let Some(list) = fragment_overrides
                    .and_then(|map| map.get(id.as_str()))
                    .or_else(|| ir.fragments.get(id.as_str()))
                {
                    count_fragment_list_strings_body_only(list, &mut spb);
                }
                indexed.push((slot, id.as_str()));
                global_slots.push(u32::try_from(slot).map_err(|_| WupError::VarintOverflow)?);
            }
        }
        let (strings, str_ids, prop_name_overrides) = spb.finish()?;
        let mut ctx = new_lower_body_ctx(ir, (&frag_slots, &comp_ids, &str_ids), indexed.len());
        ctx.precomputed_routes = Some(&route_idx_by_pos);
        ctx.precomputed_boundaries = Some(&boundary_idx_by_decl);
        ctx.lower_indexed_slots_with_overrides(&indexed, fragment_overrides)?;
        let body = finish_body_block(ctx, strings, prop_name_overrides, indexed.is_empty());
        shard_bodies.push((global_slots, body));
    }

    Ok(LoweredShardedProtocol {
        catalog,
        shell_global_slots,
        shard_bodies,
        route_idx_by_pos,
    })
}

type GlobalMetadataMaps = (HashMap<(usize, usize), u32>, HashMap<u32, u32>);

type LowerCtxTables<'a> = (
    &'a HashMap<&'a str, FragId>,
    &'a HashMap<&'a str, CompId>,
    &'a HashMap<String, StrId>,
);

fn new_lower_body_ctx<'a>(
    ir: &'a WebUIProtocol,
    (frag_slots, comp_ids, str_ids): LowerCtxTables<'a>,
    slot_cap: usize,
) -> LowerBodyCtx<'a> {
    LowerBodyCtx {
        ir,
        frag_slots,
        comp_ids,
        str_ids,
        conds: CondPoolBuilder::new(),
        ops: Vec::new(),
        slot_offsets: Vec::with_capacity(slot_cap + 1),
        slot_flags: Vec::with_capacity(slot_cap),
        for_loops: Vec::new(),
        attr_ext: Vec::new(),
        messages: Vec::new(),
        message_args: Vec::new(),
        plugin_blob: Vec::new(),
        virtual_configs: Vec::new(),
        routes: Vec::new(),
        route_children: Vec::new(),
        route_tags: Vec::new(),
        boundaries: Vec::new(),
        precomputed_routes: None,
        precomputed_boundaries: None,
    }
}

fn finish_body_block(
    ctx: LowerBodyCtx<'_>,
    strings: super::string_pool::StringPool,
    prop_name_overrides: Box<[StrId]>,
    empty_slots: bool,
) -> CompactBodyBlock {
    let (cond_tape, cond_offsets) = ctx.conds.finish();
    CompactBodyBlock {
        strings,
        prop_name_overrides,
        slot_offsets: if empty_slots {
            Box::default()
        } else {
            ctx.slot_offsets.into_boxed_slice()
        },
        slot_flags: ctx.slot_flags.into_boxed_slice(),
        ops: ctx.ops.into_boxed_slice(),
        for_loops: ctx.for_loops.into_boxed_slice(),
        attr_ext: ctx.attr_ext.into_boxed_slice(),
        messages: ctx.messages.into_boxed_slice(),
        message_args: ctx.message_args.into_boxed_slice(),
        cond_tape,
        cond_offsets,
        plugin_blob: ctx.plugin_blob.into_boxed_slice(),
        virtual_configs: ctx.virtual_configs.into_boxed_slice(),
    }
}

fn lower_global_routes_and_boundaries<'a>(
    ctx: &mut LowerBodyCtx<'_>,
    slots: impl Iterator<Item = (usize, &'a str)>,
    overrides: Option<&HashMap<String, FragmentList>>,
) -> std::result::Result<GlobalMetadataMaps, WupError> {
    let mut route_idx_by_pos: HashMap<(usize, usize), u32> = HashMap::new();
    let mut boundary_idx_by_decl: HashMap<u32, u32> = HashMap::new();
    for (slot, id) in slots {
        let Some(list) = overrides
            .and_then(|map| map.get(id))
            .or_else(|| ctx.ir.fragments.get(id))
        else {
            continue;
        };
        for (op_pos, item) in list.fragments.iter().enumerate() {
            match item.fragment.as_ref() {
                Some(Fragment::Route(r)) => {
                    let idx = ctx.lower_route_tree(r)?;
                    route_idx_by_pos.insert((slot, op_pos), idx);
                }
                Some(Fragment::Boundary(b)) => {
                    let idx = ctx.lower_boundary_record(b)?;
                    boundary_idx_by_decl.insert(b.declaration_id, idx);
                }
                _ => {}
            }
        }
    }
    Ok((route_idx_by_pos, boundary_idx_by_decl))
}

type ShellCatalogTables<'a> = (
    &'a [&'a str],
    &'a HashMap<&'a str, CompId>,
    &'a HashMap<String, StrId>,
);

fn assemble_shell_catalog<'a>(
    ir: &'a WebUIProtocol,
    mut shell_ctx: LowerBodyCtx<'_>,
    (shell_strings, shell_prop_overrides, empty_slots): (
        super::string_pool::StringPool,
        Box<[StrId]>,
        bool,
    ),
    (comp_keys, comp_ids, shell_str_ids): ShellCatalogTables<'a>,
    (slots, named_set): (impl Iterator<Item = (usize, &'a str)>, &HashSet<&'a str>),
) -> std::result::Result<CompactProtocol, WupError> {
    let mut named_roots: Vec<(StrId, FragId)> = slots
        .filter(|(_, k)| named_set.contains(k))
        .map(|(i, k)| (sid(shell_str_ids, k), FragId(u32::try_from(i).unwrap_or(0))))
        .collect();
    named_roots.sort_unstable_by(|a, b| shell_strings.get(a.0).cmp(shell_strings.get(b.0)));

    let routes = std::mem::take(&mut shell_ctx.routes).into_boxed_slice();
    let route_children = std::mem::take(&mut shell_ctx.route_children).into_boxed_slice();
    let route_tags = std::mem::take(&mut shell_ctx.route_tags).into_boxed_slice();
    let boundaries = std::mem::take(&mut shell_ctx.boundaries).into_boxed_slice();
    let shell_body = finish_body_block(shell_ctx, shell_strings, shell_prop_overrides, empty_slots);

    let (components, component_keys) = lower_components(ir, comp_keys, shell_str_ids)?;
    let (style_closures, style_closure_tags, style_closure_chunks) =
        lower_style_closures(ir, shell_str_ids)?;
    let (style_chunks, style_chunk_tags) = lower_style_chunks(ir, shell_str_ids)?;
    let (client_fragments, client_frag_deps, client_frag_state_keys) =
        lower_client_fragments(ir, shell_str_ids)?;
    let hydration_reads = lower_hydration_reads(ir, comp_ids, shell_str_ids)?;
    let (asset_style_preloads, asset_style_hrefs) = lower_asset_preloads(ir, shell_str_ids)?;
    let tokens: Box<[StrId]> = ir.tokens.iter().map(|t| sid(shell_str_ids, t)).collect();
    let module_preloads: Box<[StrId]> = ir
        .module_preloads
        .iter()
        .map(|m| sid(shell_str_ids, m))
        .collect();

    Ok(CompactProtocol {
        build_id: ir.build_id.as_str().into(),
        asset_base: ir.asset_base.as_str().into(),
        css_strategy: CssStrategy::try_from(ir.css_strategy).unwrap_or_default(),
        initial_state_strategy: InitialStateStrategy::try_from(ir.initial_state_strategy)
            .unwrap_or_default(),
        component_render_css: sid(shell_str_ids, &ir.component_render_css),
        body: shell_body,
        named_roots: named_roots.into_boxed_slice(),
        components,
        component_keys,
        routes,
        route_children,
        route_tags,
        boundaries,
        tokens,
        module_preloads,
        style_closures,
        style_closure_tags,
        style_closure_chunks,
        style_chunks,
        style_chunk_tags,
        client_fragments,
        client_frag_deps,
        client_frag_state_keys,
        hydration_reads,
        asset_style_preloads,
        asset_style_hrefs,
    })
}

/// Precomputed global protocol indices shared across all shard bucket wire-size
/// comparisons in a single coalescing pass (eliminates repeated `O(N log N)`
/// sorting across `S` shards and ensures shell measurements include all
/// external route/boundary metadata).
pub(crate) struct BucketMeasureIndex<'a> {
    ir: &'a WebUIProtocol,
    named_set: HashSet<&'a str>,
    frag_keys: Vec<&'a str>,
    frag_slots: HashMap<&'a str, FragId>,
    comp_keys: Vec<&'a str>,
    comp_ids: HashMap<&'a str, CompId>,
    slot_route_indices: HashMap<usize, Vec<u32>>,
    boundary_idx_by_decl: HashMap<u32, u32>,
}

impl<'a> BucketMeasureIndex<'a> {
    pub(crate) fn new(ir: &'a WebUIProtocol, entry_id: Option<&'a str>) -> Option<Self> {
        let named_set = ir.named_root_ids_with_entry(entry_id);
        let mut frag_keys: Vec<&'a str> = ir.fragments.keys().map(String::as_str).collect();
        frag_keys.sort_unstable_by(|a, b| {
            let a_named = named_set.contains(a);
            let b_named = named_set.contains(b);
            b_named.cmp(&a_named).then_with(|| a.cmp(b))
        });
        let mut frag_slots: HashMap<&'a str, FragId> = HashMap::with_capacity(frag_keys.len());
        for (i, &k) in frag_keys.iter().enumerate() {
            frag_slots.insert(k, FragId(u32::try_from(i).ok()?));
        }
        let mut comp_keys: Vec<&'a str> = ir.components.keys().map(String::as_str).collect();
        comp_keys.sort_unstable();
        let mut comp_ids: HashMap<&'a str, CompId> = HashMap::with_capacity(comp_keys.len());
        for (i, &k) in comp_keys.iter().enumerate() {
            comp_ids.insert(k, CompId(u32::try_from(i).ok()?));
        }

        // Precompute production global route and boundary indices once so non-shell
        // shard measurements encode exact global operand varints in O(|shard|) time.
        let mut slot_route_indices: HashMap<usize, Vec<u32>> = HashMap::new();
        let mut boundary_idx_by_decl: HashMap<u32, u32> = HashMap::new();
        let mut next_route_idx = 0u32;
        let mut next_boundary_idx = 0u32;
        for (slot, &id) in frag_keys.iter().enumerate() {
            let Some(list) = ir.fragments.get(id) else {
                continue;
            };
            for item in &list.fragments {
                match item.fragment.as_ref() {
                    Some(Fragment::Route(r)) => {
                        slot_route_indices
                            .entry(slot)
                            .or_default()
                            .push(next_route_idx);
                        next_route_idx = next_route_idx.checked_add(count_route_tree_nodes(r)?)?;
                    }
                    Some(Fragment::Boundary(b)) => {
                        boundary_idx_by_decl.insert(b.declaration_id, next_boundary_idx);
                        next_boundary_idx = next_boundary_idx.checked_add(1)?;
                    }
                    _ => {}
                }
            }
        }

        Some(Self {
            ir,
            named_set,
            frag_keys,
            frag_slots,
            comp_keys,
            comp_ids,
            slot_route_indices,
            boundary_idx_by_decl,
        })
    }

    /// Measure the exact encoded wire byte length of one shard bucket's payload
    /// (`SEC_BODY_BLOCK` for non-shell shards, or full protocol catalog + shell
    /// body sections including all external routes/boundaries for shell bucket
    /// `0`), optionally substituting `overrides` for mutated slots.
    pub(crate) fn encoded_bucket_wire_len(
        &self,
        is_shell: bool,
        slot_ids: &[&'a str],
        overrides: Option<&HashMap<String, FragmentList>>,
    ) -> Option<usize> {
        if is_shell {
            self.encoded_shell_wire_len(slot_ids, overrides)
        } else {
            self.encoded_shard_wire_len(slot_ids, overrides)
        }
    }

    fn encoded_shell_wire_len(
        &self,
        slot_ids: &[&'a str],
        overrides: Option<&HashMap<String, FragmentList>>,
    ) -> Option<usize> {
        let shell_set: HashSet<&str> = slot_ids.iter().copied().collect();
        let mut spb = StringPoolBuilder::default();
        collect_catalog_strings(self.ir, &mut spb);
        let mut indexed = Vec::with_capacity(slot_ids.len());
        for (slot, &id) in self.frag_keys.iter().enumerate() {
            if self.named_set.contains(id) {
                spb.count(id);
            }
            if shell_set.contains(id) {
                if let Some(list) = overrides
                    .and_then(|map| map.get(id))
                    .or_else(|| self.ir.fragments.get(id))
                {
                    count_fragment_list_strings(list, &mut spb);
                }
                indexed.push((slot, id));
            } else if let Some(list) = self.ir.fragments.get(id) {
                count_shell_external_route_boundary_strings(list, &mut spb);
            }
        }
        let (strings, str_ids, prop_overrides) = spb.finish().ok()?;
        let mut ctx = new_lower_body_ctx(
            self.ir,
            (&self.frag_slots, &self.comp_ids, &str_ids),
            indexed.len(),
        );
        // Lower ALL global routes & boundaries across every shard via the same
        // helper as `lower_sharded_protocol` so external operand varint shifts
        // (e.g. StrId 127 -> 128) are reflected accurately.
        let (route_idx_by_pos, boundary_idx_by_decl) = lower_global_routes_and_boundaries(
            &mut ctx,
            self.frag_keys.iter().copied().enumerate(),
            overrides,
        )
        .ok()?;
        ctx.precomputed_routes = Some(&route_idx_by_pos);
        ctx.precomputed_boundaries = Some(&boundary_idx_by_decl);
        ctx.lower_indexed_slots_with_overrides(&indexed, overrides)
            .ok()?;

        let catalog = assemble_shell_catalog(
            self.ir,
            ctx,
            (strings, prop_overrides, indexed.is_empty()),
            (&self.comp_keys, &self.comp_ids, &str_ids),
            (self.frag_keys.iter().copied().enumerate(), &self.named_set),
        )
        .ok()?;
        let mut buf = Vec::new();
        encode_protocol_sections(&catalog, &mut buf).ok()?;
        Some(buf.len())
    }

    fn encoded_shard_wire_len(
        &self,
        slot_ids: &[&'a str],
        overrides: Option<&HashMap<String, FragmentList>>,
    ) -> Option<usize> {
        let mut spb = StringPoolBuilder::default();
        let mut indexed = Vec::with_capacity(slot_ids.len());
        let mut local_routes: HashMap<(usize, usize), u32> = HashMap::new();
        for &id in slot_ids {
            let Some(&fid) = self.frag_slots.get(id) else {
                continue;
            };
            let global_slot = fid.0 as usize;
            if let Some(list) = overrides
                .and_then(|map| map.get(id))
                .or_else(|| self.ir.fragments.get(id))
            {
                count_fragment_list_strings_body_only(list, &mut spb);
                if let Some(route_ids) = self.slot_route_indices.get(&global_slot) {
                    let mut route_ord = 0usize;
                    for (op_pos, item) in list.fragments.iter().enumerate() {
                        if matches!(item.fragment.as_ref(), Some(Fragment::Route(_))) {
                            if let Some(&global_idx) = route_ids.get(route_ord) {
                                local_routes.insert((global_slot, op_pos), global_idx);
                            }
                            route_ord += 1;
                        }
                    }
                }
            }
            indexed.push((global_slot, id));
        }
        indexed.sort_unstable_by_key(|&(slot, _)| slot);

        let (strings, str_ids, prop_overrides) = spb.finish().ok()?;
        let mut ctx = new_lower_body_ctx(
            self.ir,
            (&self.frag_slots, &self.comp_ids, &str_ids),
            indexed.len(),
        );
        ctx.precomputed_routes = Some(&local_routes);
        ctx.precomputed_boundaries = Some(&self.boundary_idx_by_decl);
        ctx.lower_indexed_slots_with_overrides(&indexed, overrides)
            .ok()?;

        let body = finish_body_block(ctx, strings, prop_overrides, indexed.is_empty());
        let mut buf = Vec::new();
        encode_body_block(&body, &mut buf).ok()?;
        Some(buf.len())
    }
}

fn count_route_tree_nodes(root: &WebUiFragmentRoute) -> Option<u32> {
    let mut stack = vec![root];
    let mut count = 0u32;
    while let Some(node) = stack.pop() {
        count = count.checked_add(1)?;
        stack.extend(node.children.iter());
    }
    Some(count)
}

/// Like `count_fragment_list_strings`, excluding `Route`/`Boundary` metadata
/// strings which live in the shell's global `StringPool`.
pub(crate) fn count_fragment_list_strings_body_only(
    list: &FragmentList,
    spb: &mut StringPoolBuilder,
) {
    for item in &list.fragments {
        if let Some(Fragment::Raw(r)) = item.fragment.as_ref() {
            spb.count(&r.value);
        }
    }
    count_fragment_list_non_raw_strings(list, false, spb);
}

fn count_message_strings(msg: &MessageUse, spb: &mut StringPoolBuilder) {
    spb.count(&msg.key);
    for arg in &msg.args {
        spb.count(&arg.name);
        match &arg.value {
            MessageValue::Path(v) | MessageValue::Text(v) | MessageValue::Number(v) => {
                spb.count(v);
            }
        }
    }
}

fn count_attribute_strings(attr: &WebUiFragmentAttribute, spb: &mut StringPoolBuilder) {
    if attr.attr_skip {
        spb.count(&attr.name);
    } else {
        let stripped = attr.name.strip_prefix(':').unwrap_or(&attr.name);
        let camel = attribute_to_camel(stripped);
        spb.register_prop_override(&attr.name, camel);
    }
    spb.count(&attr.value);
    if let Some(ref ct) = attr.condition_tree {
        count_condition_strings(ct, |s| spb.count(s));
    }
}

#[derive(Default)]
struct TagDepthScanner {
    depth: usize,
    in_tag: bool,
    in_comment: bool,
    comment_open: u8,
    comment_dashes: u8,
    closing: bool,
    void_tag: bool,
    quote: Option<u8>,
    last_non_ws_slash: bool,
}

impl TagDepthScanner {
    fn feed(&mut self, raw: &str) {
        let bytes = raw.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if self.in_comment {
                i = self.advance_in_comment(bytes, i);
                continue;
            }
            if self.comment_open > 0 {
                i = self.advance_comment_open(raw, bytes, i);
                continue;
            }
            if self.in_tag {
                i = self.advance_in_tag(bytes, i);
                continue;
            }
            let Some(rel) = bytes[i..].iter().position(|&b| b == b'<') else {
                break;
            };
            i += rel;
            let tail = &bytes[i..];
            if tail.starts_with(b"<!--") {
                self.in_comment = true;
                self.comment_dashes = 0;
                i += 4;
                continue;
            }
            if tail.len() < 4 && b"<!--".starts_with(tail) {
                self.comment_open = u8::try_from(tail.len()).unwrap_or(0);
                break;
            }
            i = self.enter_tag(raw, i);
        }
    }

    fn advance_in_comment(&mut self, bytes: &[u8], mut i: usize) -> usize {
        while i < bytes.len() {
            match bytes[i] {
                b'-' => self.comment_dashes = (self.comment_dashes + 1).min(2),
                b'>' if self.comment_dashes == 2 => {
                    self.in_comment = false;
                    self.comment_dashes = 0;
                    return i + 1;
                }
                _ => self.comment_dashes = 0,
            }
            i += 1;
        }
        i
    }

    fn advance_comment_open(&mut self, raw: &str, bytes: &[u8], mut i: usize) -> usize {
        while i < bytes.len() && self.comment_open > 0 {
            let expected = b"<!--"[self.comment_open as usize];
            if bytes[i] == expected {
                self.comment_open += 1;
                i += 1;
                if self.comment_open == 4 {
                    self.comment_open = 0;
                    self.in_comment = true;
                    self.comment_dashes = 0;
                    return i;
                }
            } else {
                let matched = self.comment_open;
                self.comment_open = 0;
                // A previous `<` at end of chunk followed by `/` or ASCII tag name enters a tag.
                if matched == 1 && (bytes[i] == b'/' || bytes[i].is_ascii_alphabetic()) {
                    return self.enter_tag_after_lt(raw, i);
                }
                return i;
            }
        }
        i
    }

    fn enter_tag(&mut self, raw: &str, start: usize) -> usize {
        self.enter_tag_after_lt(raw, start + 1)
    }

    fn enter_tag_after_lt(&mut self, raw: &str, start: usize) -> usize {
        let bytes = raw.as_bytes();
        let mut cursor = start;
        let closing = bytes.get(cursor) == Some(&b'/');
        if closing {
            cursor += 1;
        }
        if !bytes.get(cursor).is_some_and(u8::is_ascii_alphabetic) {
            return start;
        }
        let name_start = cursor;
        while cursor < bytes.len()
            && !bytes[cursor].is_ascii_whitespace()
            && bytes[cursor] != b'/'
            && bytes[cursor] != b'>'
        {
            cursor += 1;
        }
        self.in_tag = true;
        self.closing = closing;
        self.void_tag = !closing && crate::html_scan::is_void_element(&raw[name_start..cursor]);
        self.quote = None;
        self.last_non_ws_slash = false;
        cursor
    }

    fn advance_in_tag(&mut self, bytes: &[u8], mut i: usize) -> usize {
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = self.quote {
                if b == q {
                    self.quote = None;
                }
                i += 1;
                continue;
            }
            match b {
                b'"' | b'\'' => {
                    self.quote = Some(b);
                    self.last_non_ws_slash = false;
                }
                b'>' => {
                    self.in_tag = false;
                    if self.closing {
                        self.depth = self.depth.saturating_sub(1);
                    } else if !self.void_tag && !self.last_non_ws_slash {
                        self.depth += 1;
                    }
                    return i + 1;
                }
                b'/' => self.last_non_ws_slash = true,
                _ if !b.is_ascii_whitespace() => self.last_non_ws_slash = false,
                _ => {}
            }
            i += 1;
        }
        i
    }
}

fn component_has_root_virtual_for(protocol: &WebUIProtocol, root_id: &str) -> bool {
    let Some(root_list) = protocol.fragments.get(root_id) else {
        return false;
    };
    let mut visited: HashSet<&str> = HashSet::new();
    visited.insert(root_id);
    let mut pending: Vec<&[crate::ir::WebUiFragment]> = Vec::new();
    let mut current: &[crate::ir::WebUiFragment] = &root_list.fragments;
    loop {
        let mut scanner = TagDepthScanner::default();
        for frag in current {
            match frag.fragment.as_ref() {
                Some(Fragment::Raw(raw)) => scanner.feed(&raw.value),
                Some(Fragment::ForLoop(fl))
                    if scanner.depth == 0
                        && !scanner.in_tag
                        && !scanner.in_comment
                        && scanner.comment_open == 0
                        && fl.virtual_config.is_some() =>
                {
                    return true;
                }
                Some(Fragment::IfCond(if_frag))
                    if scanner.depth == 0
                        && !scanner.in_tag
                        && !scanner.in_comment
                        && scanner.comment_open == 0
                        && visited.insert(if_frag.fragment_id.as_str()) =>
                {
                    if let Some(sub) = protocol.fragments.get(&if_frag.fragment_id) {
                        pending.push(&sub.fragments);
                    }
                }
                _ => {}
            }
        }
        let Some(next) = pending.pop() else {
            return false;
        };
        current = next;
    }
}

// ── WUP2 Binary Serialization ───────────────────────────────────────────

pub(crate) fn encode_protocol_v2(
    proto: &CompactProtocol,
) -> std::result::Result<Vec<u8>, WupError> {
    let est = proto.body.strings.blob_len() + proto.body.ops.len() * 4 + 256;
    let mut buf = Vec::with_capacity(est);
    buf.extend_from_slice(&PROTOCOL_V2_MAGIC);
    buf.extend_from_slice(&PROTOCOL_V2_VERSION.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // header flags
    encode_protocol_sections(proto, &mut buf)?;
    Ok(buf)
}

/// Write all `WUP2` protocol sections (`0x01`..`0x0D`) into `buf` (without magic header).
pub(crate) fn encode_protocol_sections(
    proto: &CompactProtocol,
    buf: &mut Vec<u8>,
) -> std::result::Result<(), WupError> {
    write_section(SEC_HEADER, buf, |out| {
        let gflags = u8::try_from(proto.css_strategy as i32).unwrap_or(0)
            | (u8::try_from(proto.initial_state_strategy as i32).unwrap_or(0) << 2);
        out.push(gflags);
        write_bytes_with_len(proto.build_id.as_bytes(), out)?;
        write_bytes_with_len(proto.asset_base.as_bytes(), out)?;
        write_varint(proto.component_render_css.0, out);
        Ok(())
    })?;

    write_section(SEC_BODY_BLOCK, buf, |out| {
        encode_body_block(&proto.body, out)
    })?;

    if !proto.named_roots.is_empty() {
        write_section(SEC_NAMED_ROOTS, buf, |out| {
            encode_named_roots_sec(&proto.named_roots, out)
        })?;
    }
    if !proto.components.is_empty() {
        write_section(SEC_COMPONENTS, buf, |out| {
            encode_components_sec(&proto.components, &proto.component_keys, out)
        })?;
    }
    if !proto.routes.is_empty() {
        write_section(SEC_ROUTES, buf, |out| {
            encode_routes_sec(&proto.routes, &proto.route_children, &proto.route_tags, out)
        })?;
    }
    if !proto.boundaries.is_empty() {
        write_section(SEC_BOUNDARIES, buf, |out| {
            encode_boundaries_sec(&proto.boundaries, out)
        })?;
    }
    if !proto.tokens.is_empty() {
        write_section(SEC_TOKENS, buf, |out| {
            encode_str_list_sec(&proto.tokens, out)
        })?;
    }
    if !proto.module_preloads.is_empty() {
        write_section(SEC_MODULE_PRELOADS, buf, |out| {
            encode_str_list_sec(&proto.module_preloads, out)
        })?;
    }
    if !proto.style_closures.is_empty() {
        write_section(SEC_STYLE_CLOSURES, buf, |out| {
            encode_style_closures_sec(
                &proto.style_closures,
                &proto.style_closure_tags,
                &proto.style_closure_chunks,
                out,
            )
        })?;
    }
    if !proto.style_chunks.is_empty() {
        write_section(SEC_STYLE_CHUNKS, buf, |out| {
            encode_style_chunks_sec(&proto.style_chunks, &proto.style_chunk_tags, out)
        })?;
    }
    if !proto.client_fragments.is_empty() {
        write_section(SEC_CLIENT_FRAGS, buf, |out| {
            encode_client_frags_sec(
                &proto.client_fragments,
                &proto.client_frag_deps,
                &proto.client_frag_state_keys,
                out,
            )
        })?;
    }
    if !proto.hydration_reads.plans.is_empty() {
        write_section(SEC_HYDRATION_READS, buf, |out| {
            encode_hydration_reads_sec(&proto.hydration_reads, out)
        })?;
    }
    if !proto.asset_style_preloads.is_empty() {
        write_section(SEC_ASSET_STYLE_PRELOADS, buf, |out| {
            encode_asset_preloads_sec(&proto.asset_style_preloads, &proto.asset_style_hrefs, out)
        })?;
    }
    Ok(())
}

/// Encode a self-contained [`CompactBodyBlock`] (shared by monolithic, shell, and shards).
pub(crate) fn encode_body_block(
    body: &CompactBodyBlock,
    out: &mut Vec<u8>,
) -> std::result::Result<(), WupError> {
    body.strings.encode(out)?;
    let prop_count =
        u32::try_from(body.prop_name_overrides.len()).map_err(|_| WupError::VarintOverflow)?;
    write_varint(prop_count, out);
    for &id in &body.prop_name_overrides {
        write_varint(id.0, out);
    }

    let slot_count = u32::try_from(body.slot_count()).map_err(|_| WupError::VarintOverflow)?;
    write_varint(slot_count, out);
    for pair in body.slot_offsets.windows(2) {
        write_varint(pair[1] - pair[0], out);
    }
    out.extend_from_slice(&body.slot_flags);

    // The slot counts frame the opcode column. Only the operands need a length.
    let mut operands = Vec::with_capacity(body.ops.len() * 3);
    for &op in &body.ops {
        encode_op(op, body, out, &mut operands)?;
    }
    write_bytes_with_len(&operands, out)?;

    let cond_count = u32::try_from(body.cond_offsets.len().saturating_sub(1))
        .map_err(|_| WupError::VarintOverflow)?;
    write_varint(cond_count, out);
    if cond_count > 0 {
        write_bytes_with_len(&body.cond_tape, out)?;
        for pair in body.cond_offsets.windows(2) {
            write_varint(pair[1] - pair[0], out);
        }
    }

    write_bytes_with_len(&body.plugin_blob, out)?;
    let vcfg_count =
        u32::try_from(body.virtual_configs.len()).map_err(|_| WupError::VarintOverflow)?;
    write_varint(vcfg_count, out);
    for vc in &body.virtual_configs {
        encode_virtual_config(vc, out);
    }
    Ok(())
}

fn encode_op(
    op: CompactOp,
    body: &CompactBodyBlock,
    codes: &mut Vec<u8>,
    out: &mut Vec<u8>,
) -> std::result::Result<(), WupError> {
    match op {
        CompactOp::Raw(id) if id.0 < SHORT_RAW_LIMIT => {
            let [low, high, _, _] = id.0.to_le_bytes();
            codes.push(OP_RAW_SHORT | high);
            out.push(low);
        }
        CompactOp::Raw(id) => {
            codes.push(OP_RAW);
            write_varint(id.0, out);
        }
        CompactOp::Signal { value, flags } => {
            codes.push(OP_SIGNAL_BASE + (flags & 0b11));
            write_varint(value.0, out);
        }
        CompactOp::Component {
            target,
            comp,
            streaming_style_source,
        } => {
            codes.push(if streaming_style_source {
                OP_COMPONENT_STYLE_SRC
            } else {
                OP_COMPONENT
            });
            write_varint(target.0, out);
            write_varint(if comp.is_none() { 0 } else { comp.0 + 1 }, out);
        }
        CompactOp::ForLoop(idx) => {
            let fl = body.for_loops[idx as usize];
            let is_virtual = fl.virtual_config != u32::MAX;
            codes.push(if is_virtual { OP_FOR_VIRTUAL } else { OP_FOR });
            write_varint(fl.item.0, out);
            write_varint(fl.collection.0, out);
            write_varint(fl.target.0, out);
            if is_virtual {
                write_varint(fl.virtual_config, out);
            }
        }
        CompactOp::IfCond { cond, target, lazy } => {
            codes.push(if lazy { OP_IF_LAZY } else { OP_IF });
            write_varint(if cond.is_none() { 0 } else { cond.0 + 1 }, out);
            write_varint(target.0, out);
        }
        CompactOp::Attribute {
            name,
            operand,
            flags,
        } => {
            let base = flags & 0x0f;
            let presence = match flags & ATTR_KIND_MASK {
                ATTR_KIND_VALUE => ATTR_WIRE_HAS_VALUE,
                ATTR_KIND_TEMPLATE => ATTR_WIRE_HAS_TEMPLATE,
                ATTR_KIND_COND => ATTR_WIRE_HAS_COND,
                _ => 0,
            };
            codes.push(OP_ATTR | base | presence);
            write_varint(name.0, out);
            if presence != 0 {
                write_varint(operand, out);
            }
        }
        CompactOp::AttributeExt(idx) => {
            let ext = body.attr_ext[idx as usize];
            let mut wf = ext.flags & 0x0f;
            if !ext.value.is_empty() {
                wf |= ATTR_WIRE_HAS_VALUE;
            }
            if !ext.template.is_none() {
                wf |= ATTR_WIRE_HAS_TEMPLATE;
            }
            if !ext.cond.is_none() {
                wf |= ATTR_WIRE_HAS_COND;
            }
            codes.push(OP_ATTR | wf);
            write_varint(ext.name.0, out);
            if !ext.value.is_empty() {
                write_varint(ext.value.0, out);
            }
            if !ext.template.is_none() {
                write_varint(ext.template.0, out);
            }
            if !ext.cond.is_none() {
                write_varint(ext.cond.0, out);
            }
        }
        CompactOp::Plugin { start, len } => {
            codes.push(OP_PLUGIN);
            write_varint(start, out);
            write_varint(len, out);
        }
        CompactOp::Route(idx) => {
            codes.push(OP_ROUTE);
            write_varint(idx, out);
        }
        CompactOp::Outlet {
            streaming_style_source,
        } => {
            codes.push(if streaming_style_source {
                OP_OUTLET_STYLE_SRC
            } else {
                OP_OUTLET
            });
        }
        CompactOp::Boundary { idx, .. } => {
            codes.push(OP_BOUNDARY);
            write_varint(idx, out);
        }
        CompactOp::BoundaryEnd(decl_id) => {
            codes.push(OP_BOUNDARY_END);
            write_varint(decl_id, out);
        }
        CompactOp::Message(idx) => {
            codes.push(OP_MESSAGE);
            encode_message_op(idx, body, out)?;
        }
    }
    Ok(())
}

fn encode_message_op(
    idx: u32,
    body: &CompactBodyBlock,
    out: &mut Vec<u8>,
) -> std::result::Result<(), WupError> {
    let msg = body
        .messages
        .get(idx as usize)
        .ok_or(WupError::OutOfBoundsId)?;
    if msg.key.is_empty() {
        return Err(WupError::InvalidStructure);
    }
    if !body.strings.contains(msg.key) {
        return Err(WupError::OutOfBoundsId);
    }
    let args_len = msg.args_len as usize;
    if args_len > MAX_MESSAGE_ARGS {
        return Err(WupError::InvalidStructure);
    }
    let args_end = (msg.args_start as usize)
        .checked_add(args_len)
        .ok_or(WupError::OutOfBoundsId)?;
    let args = body
        .message_args
        .get(msg.args_start as usize..args_end)
        .ok_or(WupError::OutOfBoundsId)?;

    write_varint(msg.slot, out);
    write_varint(msg.key.0, out);
    write_varint(msg.args_len, out);
    for arg in args {
        if !body.strings.contains(arg.name) || !body.strings.contains(arg.value) {
            return Err(WupError::OutOfBoundsId);
        }
        if args_len > 1 && arg.name.is_empty() {
            return Err(WupError::InvalidStructure);
        }
        let kind_byte = match arg.kind {
            MessageArgKind::Path => MSG_ARG_KIND_PATH,
            MessageArgKind::Text => MSG_ARG_KIND_TEXT,
            MessageArgKind::Number => MSG_ARG_KIND_NUMBER,
        };
        out.push(kind_byte);
        write_varint(arg.name.0, out);
        write_varint(arg.value.0, out);
    }
    Ok(())
}

fn encode_virtual_config(vc: &CompactVirtualConfig, out: &mut Vec<u8>) {
    let packed = u8::try_from(vc.mode as i32).unwrap_or(0)
        | (u8::try_from(vc.anchor as i32).unwrap_or(0) << 2)
        | (u8::try_from(vc.container_kind as i32).unwrap_or(0) << 3)
        | (u8::from(vc.is_aria_grid) << 5)
        | (u8::from(vc.ssr_window_rows.is_some()) << 6);
    out.push(packed);
    write_f64(vc.row_size, out);
    write_f64(vc.column_size, out);
    write_u32_slice(
        &[
            vc.table_cols,
            vc.columns_literal,
            vc.columns_path.0,
            vc.count_path.0,
            vc.start_path.0,
            if vc.sticky_condition.is_none() {
                0
            } else {
                vc.sticky_condition.0 + 1
            },
            vc.row_unit.0,
            vc.column_unit.0,
        ],
        out,
    );
    if let Some(rows) = vc.ssr_window_rows {
        write_varint(rows, out);
    }
}
