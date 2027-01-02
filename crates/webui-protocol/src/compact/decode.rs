// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Zero-recursion `WUP2` section-tagged binary decoder and O(N) structural validator.

use std::collections::HashSet;

use super::cond_bytecode::{validate_cond_slice, CondId};
use super::decode_tables::{
    decode_asset_preloads_sec, decode_boundaries_sec, decode_client_frags_sec,
    decode_components_sec, decode_hydration_reads_sec, decode_named_roots_sec, decode_routes_sec,
    decode_str_list_sec, decode_style_chunks_sec, decode_style_closures_sec,
    validate_hydration_reads,
};
use super::string_pool::{StrId, StringPool};
use super::varint::{
    read_bytes, read_f64, read_len_bytes, read_len_str, read_operand, read_u8, read_varint,
    WupError,
};
use super::{
    CompId, CompactAttrExt, CompactBodyBlock, CompactForLoop, CompactMessage, CompactMessageArg,
    CompactOp, CompactProtocol, CompactVirtualConfig, FragId, ATTR_KIND_COND, ATTR_KIND_EMPTY,
    ATTR_KIND_TEMPLATE, ATTR_KIND_VALUE, ATTR_WIRE_HAS_COND, ATTR_WIRE_HAS_TEMPLATE,
    ATTR_WIRE_HAS_VALUE, MSG_ARG_KIND_NUMBER, MSG_ARG_KIND_PATH, MSG_ARG_KIND_TEXT, OP_ATTR,
    OP_BOUNDARY, OP_BOUNDARY_END, OP_COMPONENT, OP_COMPONENT_STYLE_SRC, OP_FOR, OP_FOR_VIRTUAL,
    OP_IF, OP_IF_LAZY, OP_MESSAGE, OP_OUTLET, OP_OUTLET_STYLE_SRC, OP_PLUGIN, OP_RAW, OP_RAW_SHORT,
    OP_RAW_SHORT_MAX, OP_ROUTE, OP_SIGNAL_BASE, PROTOCOL_SHARD_V2_MAGIC, PROTOCOL_SHELL_V2_MAGIC,
    PROTOCOL_V2_MAGIC, PROTOCOL_V2_VERSION, SEC_ASSET_STYLE_PRELOADS, SEC_BODY_BLOCK,
    SEC_BOUNDARIES, SEC_CLIENT_FRAGS, SEC_COMPONENTS, SEC_HEADER, SEC_HYDRATION_READS,
    SEC_MODULE_PRELOADS, SEC_NAMED_ROOTS, SEC_ROUTES, SEC_STYLE_CHUNKS, SEC_STYLE_CLOSURES,
    SEC_TOKENS,
};
use crate::asset_base::validate_asset_base;
use crate::enums::{
    CssStrategy, InitialStateStrategy, VirtualAnchor, VirtualContainerKind, VirtualMode,
};
use crate::i18n::{MessageArgKind, MAX_MESSAGE_ARGS};
use crate::{ProtocolError, Result};

impl CompactProtocol {
    /// Decode and strictly validate a `WUP2` monolithic `protocol.bin` byte slice.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let mut cursor = check_header(bytes, &PROTOCOL_V2_MAGIC)?;
        decode_protocol_sections(&mut cursor).map_err(wup_decode_error)
    }
}

#[cold]
#[inline(never)]
fn wup_decode_error(err: WupError) -> ProtocolError {
    ProtocolError::Validation(format!("WUP2 decode error: {err}"))
}

#[cold]
#[inline(never)]
fn bad_magic_error(bytes: &[u8]) -> ProtocolError {
    if bytes.starts_with(&PROTOCOL_SHELL_V2_MAGIC) || bytes.starts_with(&PROTOCOL_SHARD_V2_MAGIC) {
        return ProtocolError::Validation(
            "received a route-split protocol shell or shard artifact where a monolithic WUP2 protocol.bin was expected".to_owned(),
        );
    }
    ProtocolError::Validation(
        "incompatible or corrupt protocol.bin (expected WebUI Protocol v2 WUP2 header); rebuild the artifact with 'webui build'".to_owned(),
    )
}

#[cold]
#[inline(never)]
fn bad_version_error(version: u16, expected: u16) -> ProtocolError {
    ProtocolError::Validation(format!(
        "unsupported WUP2 protocol version {version} (expected {expected}); rebuild with 'webui build'"
    ))
}

pub(crate) fn check_header<'a>(bytes: &'a [u8], expected_magic: &[u8; 8]) -> Result<&'a [u8]> {
    check_header_version(bytes, expected_magic, PROTOCOL_V2_VERSION)
}

pub(crate) fn check_header_version<'a>(
    bytes: &'a [u8],
    expected_magic: &[u8; 8],
    expected_version: u16,
) -> Result<&'a [u8]> {
    if bytes.len() < 12 || &bytes[..8] != expected_magic {
        return Err(bad_magic_error(bytes));
    }
    let version = u16::from_le_bytes([bytes[8], bytes[9]]);
    if version != expected_version {
        return Err(bad_version_error(version, expected_version));
    }
    let flags = u16::from_le_bytes([bytes[10], bytes[11]]);
    if flags != 0 {
        return Err(wup_decode_error(WupError::InvalidFlag));
    }
    Ok(&bytes[12..])
}

fn decode_protocol_sections(input: &mut &[u8]) -> std::result::Result<CompactProtocol, WupError> {
    let mut proto =
        decode_protocol_sections_inner(input, false, |_, _| Err(WupError::UnknownSection))?;
    let slot_count = proto.body.slot_count();
    validate_cross_section_refs_with_bound(&mut proto, slot_count, false)?;
    Ok(proto)
}

/// Shared `WUP2` section loop for both monolithic `WUPR002` and route-split `WUSHL02`.
///
/// When `is_shell` is true, `FragId` upper-bound validation is deferred until the
/// caller finishes reading `SEC_SHELL_META` and invokes
/// [`validate_cross_section_refs_with_bound`] with the full global directory size.
pub(crate) fn decode_protocol_sections_inner<F>(
    input: &mut &[u8],
    is_shell: bool,
    mut on_extra_section: F,
) -> std::result::Result<CompactProtocol, WupError>
where
    F: FnMut(u8, &mut &[u8]) -> std::result::Result<(), WupError>,
{
    let mut proto = CompactProtocol::default();
    let mut saw_header = false;
    let mut saw_body = false;
    let mut prev_sec = 0u8;

    while !input.is_empty() {
        let sec_id = read_u8(input)?;
        if sec_id <= prev_sec {
            return Err(WupError::InvalidSectionOrder);
        }
        prev_sec = sec_id;
        let mut payload = read_len_bytes(input)?;
        let frag_bound = if is_shell {
            usize::MAX
        } else {
            proto.body.slot_count()
        };
        match sec_id {
            SEC_HEADER => {
                decode_header_sec(&mut payload, &mut proto)?;
                saw_header = true;
            }
            SEC_BODY_BLOCK => {
                proto.body = decode_body_block(&mut payload)?;
                saw_body = true;
            }
            SEC_NAMED_ROOTS => {
                if !saw_body {
                    return Err(WupError::InvalidSectionOrder);
                }
                proto.named_roots =
                    decode_named_roots_sec(&mut payload, &proto.body.strings, frag_bound)?;
            }
            SEC_COMPONENTS => {
                if !saw_body {
                    return Err(WupError::InvalidSectionOrder);
                }
                (proto.components, proto.component_keys) =
                    decode_components_sec(&mut payload, &proto.body.strings)?;
            }
            SEC_ROUTES => {
                if !saw_body {
                    return Err(WupError::InvalidSectionOrder);
                }
                (proto.routes, proto.route_children, proto.route_tags) =
                    decode_routes_sec(&mut payload, &proto.body.strings, frag_bound)?;
            }
            SEC_BOUNDARIES => {
                if !saw_body {
                    return Err(WupError::InvalidSectionOrder);
                }
                proto.boundaries =
                    decode_boundaries_sec(&mut payload, &proto.body.strings, frag_bound)?;
            }
            SEC_TOKENS => {
                proto.tokens = decode_str_list_sec(&mut payload, &proto.body.strings)?;
            }
            SEC_MODULE_PRELOADS => {
                proto.module_preloads = decode_str_list_sec(&mut payload, &proto.body.strings)?;
            }
            SEC_STYLE_CLOSURES => {
                (
                    proto.style_closures,
                    proto.style_closure_tags,
                    proto.style_closure_chunks,
                ) = decode_style_closures_sec(&mut payload, &proto.body.strings)?;
            }
            SEC_STYLE_CHUNKS => {
                (proto.style_chunks, proto.style_chunk_tags) =
                    decode_style_chunks_sec(&mut payload, &proto.body.strings)?;
            }
            SEC_CLIENT_FRAGS => {
                (
                    proto.client_fragments,
                    proto.client_frag_deps,
                    proto.client_frag_state_keys,
                ) = decode_client_frags_sec(&mut payload, &proto.body.strings)?;
            }
            SEC_HYDRATION_READS => {
                proto.hydration_reads = decode_hydration_reads_sec(
                    &mut payload,
                    &proto.body.strings,
                    proto.components.len(),
                )?;
            }
            SEC_ASSET_STYLE_PRELOADS => {
                (proto.asset_style_preloads, proto.asset_style_hrefs) =
                    decode_asset_preloads_sec(&mut payload, &proto.body.strings)?;
            }
            other => on_extra_section(other, &mut payload)?,
        }
        if !payload.is_empty() {
            return Err(WupError::TrailingBytes);
        }
    }

    if !saw_header || !saw_body {
        return Err(WupError::InvalidStructure);
    }
    if !proto.body.strings.contains(proto.component_render_css) {
        return Err(WupError::OutOfBoundsId);
    }
    if !proto.asset_base.is_empty() && validate_asset_base(&proto.asset_base).is_err() {
        return Err(WupError::InvalidStructure);
    }
    Ok(proto)
}

fn decode_header_sec(
    input: &mut &[u8],
    proto: &mut CompactProtocol,
) -> std::result::Result<(), WupError> {
    let gflags = read_u8(input)?;
    if (gflags & !0b0000_1111) != 0 {
        return Err(WupError::InvalidFlag);
    }
    proto.css_strategy =
        CssStrategy::try_from(i32::from(gflags & 0b11)).map_err(|_| WupError::InvalidFlag)?;
    proto.initial_state_strategy = InitialStateStrategy::try_from(i32::from((gflags >> 2) & 0b11))
        .map_err(|_| WupError::InvalidFlag)?;
    proto.build_id = read_len_str(input)?.into();
    proto.asset_base = read_len_str(input)?.into();
    proto.component_render_css = StrId(read_varint(input)?);
    Ok(())
}

// Accumulate wire lengths directly into the retained offsets. A temporary
// length array leaves a hole between long-lived allocations in WASM.
fn read_offsets(
    input: &mut &[u8],
    count: usize,
) -> std::result::Result<(Box<[u32]>, usize), WupError> {
    if count == 0 {
        return Ok((Box::default(), 0));
    }
    if count > input.len() || count >= (isize::MAX as usize) / size_of::<u32>() {
        return Err(WupError::UnexpectedEof);
    }
    let mut offsets = Vec::with_capacity(count + 1);
    let mut total = 0u32;
    offsets.push(total);
    for _ in 0..count {
        total = total
            .checked_add(read_varint(input)?)
            .ok_or(WupError::VarintOverflow)?;
        offsets.push(total);
    }
    Ok((offsets.into_boxed_slice(), total as usize))
}

/// Decode and locally validate a [`CompactBodyBlock`] (shared by monolithic, shell, and shards).
pub(crate) fn decode_body_block(
    input: &mut &[u8],
) -> std::result::Result<CompactBodyBlock, WupError> {
    let strings = StringPool::decode(input)?;

    let prop_count = read_varint(input)? as usize;
    if prop_count > strings.len() || prop_count > input.len() {
        return Err(WupError::InvalidStructure);
    }
    let mut prop_name_overrides = Vec::with_capacity(prop_count);
    for _ in 0..prop_count {
        let id = StrId(read_varint(input)?);
        if !strings.contains(id) {
            return Err(WupError::OutOfBoundsId);
        }
        prop_name_overrides.push(id);
    }

    let slot_count = read_varint(input)? as usize;
    let (slot_offsets, total_ops) = read_offsets(input, slot_count)?;
    let slot_flags_slice = read_bytes(input, slot_count)?;
    if slot_flags_slice
        .iter()
        .any(|&f| (f & !super::SLOT_FLAGS_WIRE_MASK) != 0)
    {
        return Err(WupError::InvalidFlag);
    }

    let codes = read_bytes(input, total_ops)?;
    // A byte column can fit in a 32-bit host even when the expanded arena cannot.
    if codes.len() > (isize::MAX as usize) / size_of::<CompactOp>() {
        return Err(WupError::InvalidStructure);
    }
    let mut op_tape = read_len_bytes(input)?;
    let cond_count = read_varint(input)? as usize;
    let (cond_tape, cond_offsets) = if cond_count == 0 {
        (Box::default(), Box::default())
    } else {
        let tape = read_len_bytes(input)?;
        let (offsets, total) = read_offsets(input, cond_count)?;
        if total != tape.len() {
            return Err(WupError::InvalidStructure);
        }
        for span in offsets.windows(2) {
            validate_cond_slice(&tape[span[0] as usize..span[1] as usize], &strings)?;
        }
        (tape.into(), offsets)
    };

    let plugin_blob = read_len_bytes(input)?.to_vec().into_boxed_slice();
    let vcfg_count = read_varint(input)? as usize;
    let mut virtual_configs = Vec::with_capacity(vcfg_count.min(input.len() / 17 + 1));
    for _ in 0..vcfg_count {
        virtual_configs.push(decode_virtual_config(input, &strings, cond_count)?);
    }

    let DecodedOpTape {
        ops,
        for_loops,
        attr_ext,
        messages,
        message_args,
    } = decode_op_tape(
        codes,
        &mut op_tape,
        &OpTapeBounds {
            strings: &strings,
            cond_count,
            plugin_blob_len: plugin_blob.len(),
            vcfg_count: virtual_configs.len(),
        },
    )?;
    if !op_tape.is_empty() {
        return Err(WupError::TrailingBytes);
    }

    Ok(CompactBodyBlock {
        strings,
        prop_name_overrides: prop_name_overrides.into_boxed_slice(),
        slot_offsets,
        slot_flags: slot_flags_slice.to_vec().into_boxed_slice(),
        ops: ops.into_boxed_slice(),
        for_loops: for_loops.into_boxed_slice(),
        attr_ext: attr_ext.into_boxed_slice(),
        messages: messages.into_boxed_slice(),
        message_args: message_args.into_boxed_slice(),
        cond_tape,
        cond_offsets,
        plugin_blob,
        virtual_configs: virtual_configs.into_boxed_slice(),
    })
}

fn decode_virtual_config(
    input: &mut &[u8],
    strings: &StringPool,
    cond_count: usize,
) -> std::result::Result<CompactVirtualConfig, WupError> {
    let packed = read_u8(input)?;
    if (packed & 0x80) != 0 {
        return Err(WupError::InvalidFlag);
    }
    let mode =
        VirtualMode::try_from(i32::from(packed & 0b11)).map_err(|_| WupError::InvalidFlag)?;
    let anchor = VirtualAnchor::try_from(i32::from((packed >> 2) & 0b1))
        .map_err(|_| WupError::InvalidFlag)?;
    let container_kind = VirtualContainerKind::try_from(i32::from((packed >> 3) & 0b11))
        .map_err(|_| WupError::InvalidFlag)?;
    let is_aria_grid = (packed & (1 << 5)) != 0;
    let has_ssr_rows = (packed & (1 << 6)) != 0;

    let row_size = read_f64(input)?;
    let column_size = read_f64(input)?;
    let table_cols = read_varint(input)?;
    let columns_literal = read_varint(input)?;
    let columns_path = StrId(read_varint(input)?);
    let count_path = StrId(read_varint(input)?);
    let start_path = StrId(read_varint(input)?);
    let sticky_raw = read_varint(input)?;
    let row_unit = StrId(read_varint(input)?);
    let column_unit = StrId(read_varint(input)?);
    let ssr_window_rows = if has_ssr_rows {
        Some(read_varint(input)?)
    } else {
        None
    };

    for s in [columns_path, count_path, start_path, row_unit, column_unit] {
        if !strings.contains(s) {
            return Err(WupError::OutOfBoundsId);
        }
    }
    let sticky_condition = if sticky_raw == 0 {
        CondId::NONE
    } else {
        let id = sticky_raw - 1;
        if (id as usize) >= cond_count {
            return Err(WupError::OutOfBoundsId);
        }
        CondId(id)
    };

    Ok(CompactVirtualConfig {
        mode,
        anchor,
        container_kind,
        is_aria_grid,
        row_size,
        column_size,
        table_cols,
        columns_literal,
        columns_path,
        count_path,
        start_path,
        sticky_condition,
        row_unit,
        column_unit,
        ssr_window_rows,
    })
}

pub(crate) struct DecodedOpTape {
    pub(crate) ops: Vec<CompactOp>,
    pub(crate) for_loops: Vec<CompactForLoop>,
    pub(crate) attr_ext: Vec<CompactAttrExt>,
    pub(crate) messages: Vec<CompactMessage>,
    pub(crate) message_args: Vec<CompactMessageArg>,
}

struct OpTapeBounds<'a> {
    strings: &'a StringPool,
    cond_count: usize,
    plugin_blob_len: usize,
    vcfg_count: usize,
}

fn decode_op_tape(
    codes: &[u8],
    input: &mut &[u8],
    bounds: &OpTapeBounds<'_>,
) -> std::result::Result<DecodedOpTape, WupError> {
    let OpTapeBounds {
        strings,
        cond_count,
        plugin_blob_len,
        vcfg_count,
    } = *bounds;
    let mut ops = Vec::with_capacity(codes.len());
    let mut for_loops = Vec::new();
    let mut attr_ext = Vec::new();
    let mut messages = Vec::new();
    let mut message_args = Vec::new();

    for &opcode in codes {
        let op = match opcode {
            OP_RAW_SHORT..=OP_RAW_SHORT_MAX | OP_RAW => {
                let id = if opcode == OP_RAW {
                    StrId(read_operand(input)?)
                } else {
                    StrId(u32::from(u16::from_le_bytes([
                        read_u8(input)?,
                        opcode - OP_RAW_SHORT,
                    ])))
                };
                if !strings.contains(id) {
                    return Err(WupError::OutOfBoundsId);
                }
                CompactOp::Raw(id)
            }
            0x02..=0x05 => {
                let id = StrId(read_operand(input)?);
                if !strings.contains(id) {
                    return Err(WupError::OutOfBoundsId);
                }
                CompactOp::Signal {
                    value: id,
                    flags: opcode - OP_SIGNAL_BASE,
                }
            }
            OP_COMPONENT | OP_COMPONENT_STYLE_SRC => {
                let target = FragId(read_operand(input)?);
                let comp_raw = read_operand(input)?;
                let comp = if comp_raw == 0 {
                    CompId::NONE
                } else {
                    CompId(comp_raw - 1)
                };
                CompactOp::Component {
                    target,
                    comp,
                    streaming_style_source: opcode == OP_COMPONENT_STYLE_SRC,
                }
            }
            OP_FOR | OP_FOR_VIRTUAL => {
                let item = StrId(read_operand(input)?);
                let collection = StrId(read_operand(input)?);
                let target = FragId(read_operand(input)?);
                if !strings.contains(item) || !strings.contains(collection) {
                    return Err(WupError::OutOfBoundsId);
                }
                let virtual_config = if opcode == OP_FOR_VIRTUAL {
                    let vc = read_operand(input)?;
                    if (vc as usize) >= vcfg_count {
                        return Err(WupError::OutOfBoundsId);
                    }
                    vc
                } else {
                    u32::MAX
                };
                let idx = u32::try_from(for_loops.len()).map_err(|_| WupError::VarintOverflow)?;
                for_loops.push(CompactForLoop {
                    item,
                    collection,
                    target,
                    virtual_config,
                });
                CompactOp::ForLoop(idx)
            }
            OP_IF | OP_IF_LAZY => {
                let cond_raw = read_operand(input)?;
                let cond = if cond_raw == 0 {
                    CondId::NONE
                } else {
                    let id = cond_raw - 1;
                    if (id as usize) >= cond_count {
                        return Err(WupError::OutOfBoundsId);
                    }
                    CondId(id)
                };
                let target = FragId(read_operand(input)?);
                CompactOp::IfCond {
                    cond,
                    target,
                    lazy: opcode == OP_IF_LAZY,
                }
            }
            OP_ATTR..=u8::MAX => {
                decode_attr_op(opcode & !OP_ATTR, input, strings, cond_count, &mut attr_ext)?
            }
            OP_PLUGIN => {
                let start = read_varint(input)?;
                let len = read_varint(input)?;
                let end = (start as usize)
                    .checked_add(len as usize)
                    .ok_or(WupError::OutOfBoundsId)?;
                if end > plugin_blob_len {
                    return Err(WupError::OutOfBoundsId);
                }
                CompactOp::Plugin { start, len }
            }
            OP_ROUTE => CompactOp::Route(read_varint(input)?),
            OP_OUTLET | OP_OUTLET_STYLE_SRC => CompactOp::Outlet {
                streaming_style_source: opcode == OP_OUTLET_STYLE_SRC,
            },
            OP_BOUNDARY => CompactOp::Boundary {
                idx: read_varint(input)?,
                end_offset: u32::MAX,
            },
            OP_BOUNDARY_END => CompactOp::BoundaryEnd(read_varint(input)?),
            OP_MESSAGE => decode_message_op(input, strings, &mut messages, &mut message_args)?,
            _ => return Err(WupError::InvalidOpcode),
        };
        ops.push(op);
    }

    Ok(DecodedOpTape {
        ops,
        for_loops,
        attr_ext,
        messages,
        message_args,
    })
}

fn decode_message_op(
    input: &mut &[u8],
    strings: &StringPool,
    messages: &mut Vec<CompactMessage>,
    message_args: &mut Vec<CompactMessageArg>,
) -> std::result::Result<CompactOp, WupError> {
    let slot = read_varint(input)?;
    let key = StrId(read_varint(input)?);
    if key.is_empty() {
        return Err(WupError::InvalidStructure);
    }
    if !strings.contains(key) {
        return Err(WupError::OutOfBoundsId);
    }
    let args_len = read_varint(input)? as usize;
    if args_len > MAX_MESSAGE_ARGS {
        return Err(WupError::InvalidStructure);
    }
    if args_len.saturating_mul(3) > input.len() {
        return Err(WupError::UnexpectedEof);
    }
    let args_start = u32::try_from(message_args.len()).map_err(|_| WupError::VarintOverflow)?;
    for _ in 0..args_len {
        let kind = match read_u8(input)? {
            MSG_ARG_KIND_PATH => MessageArgKind::Path,
            MSG_ARG_KIND_TEXT => MessageArgKind::Text,
            MSG_ARG_KIND_NUMBER => MessageArgKind::Number,
            _ => return Err(WupError::InvalidFlag),
        };
        let name = StrId(read_varint(input)?);
        let value = StrId(read_varint(input)?);
        if !strings.contains(name) || !strings.contains(value) {
            return Err(WupError::OutOfBoundsId);
        }
        if args_len > 1 && name.is_empty() {
            return Err(WupError::InvalidStructure);
        }
        message_args.push(CompactMessageArg { name, kind, value });
    }
    let idx = u32::try_from(messages.len()).map_err(|_| WupError::VarintOverflow)?;
    let args_len_u32 = u32::try_from(args_len).map_err(|_| WupError::VarintOverflow)?;
    messages.push(CompactMessage {
        slot,
        key,
        args_start,
        args_len: args_len_u32,
    });
    Ok(CompactOp::Message(idx))
}

fn decode_attr_op(
    wf: u8,
    input: &mut &[u8],
    strings: &StringPool,
    cond_count: usize,
    attr_ext: &mut Vec<CompactAttrExt>,
) -> std::result::Result<CompactOp, WupError> {
    let name = StrId(read_operand(input)?);
    if !strings.contains(name) {
        return Err(WupError::OutOfBoundsId);
    }
    let has_val = (wf & ATTR_WIRE_HAS_VALUE) != 0;
    let has_tpl = (wf & ATTR_WIRE_HAS_TEMPLATE) != 0;
    let has_cond = (wf & ATTR_WIRE_HAS_COND) != 0;
    let base = wf & 0x0f;

    let value = if has_val {
        let v = StrId(read_operand(input)?);
        if !strings.contains(v) {
            return Err(WupError::OutOfBoundsId);
        }
        v
    } else {
        StrId::EMPTY
    };
    let template = if has_tpl {
        FragId(read_operand(input)?)
    } else {
        FragId::NONE
    };
    let cond = if has_cond {
        let c = read_operand(input)?;
        if (c as usize) >= cond_count {
            return Err(WupError::OutOfBoundsId);
        }
        CondId(c)
    } else {
        CondId::NONE
    };

    let present = u8::from(has_val) + u8::from(has_tpl) + u8::from(has_cond);
    if present <= 1 {
        let (kind, operand) = if has_val {
            (ATTR_KIND_VALUE, value.0)
        } else if has_tpl {
            (ATTR_KIND_TEMPLATE, template.0)
        } else if has_cond {
            (ATTR_KIND_COND, cond.0)
        } else {
            (ATTR_KIND_EMPTY, 0)
        };
        Ok(CompactOp::Attribute {
            name,
            operand,
            flags: base | kind,
        })
    } else {
        let idx = u32::try_from(attr_ext.len()).map_err(|_| WupError::VarintOverflow)?;
        attr_ext.push(CompactAttrExt {
            name,
            value,
            template,
            cond,
            flags: base,
        });
        Ok(CompactOp::AttributeExt(idx))
    }
}

/// Validate all cross-section indices (`FragId`, `CompId`, `Route`, `Boundary`,
/// balanced boundary tapes + precomputed `end_offset`, `style_chunks`, and
/// `hydration_reads`) in one non-recursive O(N) pass.
pub(crate) fn validate_cross_section_refs_with_bound(
    proto: &mut CompactProtocol,
    global_slot_count: usize,
    is_shell: bool,
) -> std::result::Result<(), WupError> {
    let local_slot_count = proto.body.slot_count();
    let comp_count = proto.components.len();
    let route_count = proto.routes.len();
    let boundary_count = proto.boundaries.len();

    for fl in &proto.body.for_loops {
        if (fl.target.0 as usize) >= global_slot_count {
            return Err(WupError::OutOfBoundsId);
        }
    }
    for ext in &proto.body.attr_ext {
        if !ext.template.is_none() && (ext.template.0 as usize) >= global_slot_count {
            return Err(WupError::OutOfBoundsId);
        }
    }

    for r in &proto.routes {
        if (!r.target_frag.is_none() && (r.target_frag.0 as usize) >= global_slot_count)
            || (!r.content_frag.is_none() && (r.content_frag.0 as usize) >= global_slot_count)
        {
            return Err(WupError::OutOfBoundsId);
        }
    }
    for b in &proto.boundaries {
        if (b.owner_frag.0 as usize) >= global_slot_count
            || (!b.fallback_frag.is_none() && (b.fallback_frag.0 as usize) >= global_slot_count)
        {
            return Err(WupError::OutOfBoundsId);
        }
    }

    for &chunk_idx in &proto.style_closure_chunks {
        if (chunk_idx as usize) >= proto.style_chunks.len() {
            return Err(WupError::OutOfBoundsId);
        }
    }
    if !is_shell {
        // Synchronize `SLOT_FLAG_NAMED` strictly from validated `named_roots`.
        for flag in &mut proto.body.slot_flags {
            *flag &= !super::SLOT_FLAG_NAMED;
        }
    }
    for &(_, fid) in &proto.named_roots {
        if (fid.0 as usize) >= global_slot_count {
            return Err(WupError::OutOfBoundsId);
        }
        if !is_shell {
            proto.body.slot_flags[fid.0 as usize] |= super::SLOT_FLAG_NAMED;
        }
    }

    let mut seen_decl_ids: Option<HashSet<u32>> = None;
    let mut seen_owner_names: Option<HashSet<(u32, u32)>> = None;

    for slot in 0..local_slot_count {
        let start = proto.body.slot_offsets[slot] as usize;
        let end = proto.body.slot_offsets[slot + 1] as usize;
        let mut open: Option<(u32, usize)> = None;
        let mut has_routes = false;
        for op_idx in start..end {
            match proto.body.ops[op_idx] {
                CompactOp::Component { target, comp, .. } => {
                    if (target.0 as usize) >= global_slot_count {
                        return Err(WupError::OutOfBoundsId);
                    }
                    if !comp.is_none() && (comp.0 as usize) >= comp_count {
                        return Err(WupError::OutOfBoundsId);
                    }
                }
                CompactOp::IfCond { target, .. } => {
                    if (target.0 as usize) >= global_slot_count {
                        return Err(WupError::OutOfBoundsId);
                    }
                }
                CompactOp::Attribute { operand, flags, .. }
                    if (flags & super::ATTR_KIND_MASK) == ATTR_KIND_TEMPLATE =>
                {
                    if (operand as usize) >= global_slot_count {
                        return Err(WupError::OutOfBoundsId);
                    }
                }
                CompactOp::Route(r_idx) => {
                    if (r_idx as usize) >= route_count {
                        return Err(WupError::OutOfBoundsId);
                    }
                    has_routes = true;
                }
                CompactOp::Boundary { idx, .. } => {
                    if (idx as usize) >= boundary_count || open.is_some() {
                        return Err(WupError::UnbalancedBoundary);
                    }
                    let b = proto.boundaries[idx as usize];
                    if !seen_decl_ids
                        .get_or_insert_with(HashSet::new)
                        .insert(b.declaration_id)
                    {
                        return Err(WupError::UnbalancedBoundary);
                    }
                    if !seen_owner_names
                        .get_or_insert_with(HashSet::new)
                        .insert((b.owner_frag.0, b.name.0))
                    {
                        return Err(WupError::UnbalancedBoundary);
                    }
                    open = Some((b.declaration_id, op_idx));
                }
                CompactOp::BoundaryEnd(decl_id) => {
                    let Some((open_id, open_op_idx)) = open.take() else {
                        return Err(WupError::UnbalancedBoundary);
                    };
                    if open_id != decl_id {
                        return Err(WupError::UnbalancedBoundary);
                    }
                    let local_end =
                        u32::try_from(op_idx - start).map_err(|_| WupError::VarintOverflow)?;
                    if let CompactOp::Boundary { end_offset, .. } = &mut proto.body.ops[open_op_idx]
                    {
                        *end_offset = local_end;
                    }
                }
                _ => {}
            }
        }
        if open.is_some() {
            return Err(WupError::UnbalancedBoundary);
        }
        if has_routes {
            proto.body.slot_flags[slot] |= super::SLOT_FLAG_HAS_ROUTES;
        }
    }

    if !proto.hydration_reads.plans.is_empty() {
        validate_hydration_reads(proto)?;
    }
    Ok(())
}
