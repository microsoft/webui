// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use super::cond_bytecode::{validate_cond_slice, COND_OP_AND_SKIP, COND_OP_LIT_TRUE, COND_OP_NOT};
use super::shards::CompactShard;
use super::string_pool::StringPoolBuilder;
use super::varint::{read_varint, write_varint, WupError};
use super::*;

#[test]
fn sparse_prefix_chains_and_invalid_spans() -> Result<(), WupError> {
    // Two UTF-8 scalars that share only the first byte, then a longer string.
    let bytes = [3, 0, 7, 4, 0xc3, 0xa9, 0xaa, b'!', 2, 2, 3, 2, 1, 1, 1, 2];
    let pool = StringPool::decode(&mut &bytes[..])?;
    assert_eq!(pool.get(StrId(1)), "\u{e9}");
    assert_eq!(pool.get(StrId(2)), "\u{ea}");
    assert_eq!(pool.get(StrId(3)), "\u{ea}!");
    for cut in 0..bytes.len() {
        assert!(StringPool::decode(&mut &bytes[..cut]).is_err());
    }
    for (at, value) in [
        (2, 8),
        (3, 0),
        (6, 0xff),
        (8, 0),
        (11, 0),
        (11, 3),
        (12, 0),
        (12, 3),
        (13, 0),
        (13, 3),
        (14, 0),
        (15, 1),
        (15, 3),
    ] {
        let mut bad = bytes;
        bad[at] = value;
        assert!(StringPool::decode(&mut &bad[..]).is_err(), "{at} = {value}");
    }
    // Each entry must still end on a UTF-8 boundary, even for a valid combined blob.
    let split = [3, 0, 4, 3, b'a', 0xc3, 0xa9, 1, 2, 1, 1, 1, 1];
    assert_eq!(
        StringPool::decode(&mut &split[..]),
        Err(WupError::InvalidCharBoundary)
    );
    let bomb = [5, 0, 5, 1, b'a', 1, 1, 1, 1, 1, 4, 1, 1, 1, 1, 1, 1, 1, 1];
    assert_eq!(
        StringPool::decode(&mut &bomb[..]),
        Err(WupError::InvalidStructure)
    );
    Ok(())
}

#[test]
fn very_repetitive_pool_falls_back_to_literals_within_decode_budget() -> Result<(), WupError> {
    let mut builder = StringPoolBuilder::default();
    let prefix = "x".repeat(128);
    for i in 0..300 {
        builder.count(&format!("{prefix}{i}"));
    }
    let (pool, _, _) = builder.finish()?;
    let mut bytes = Vec::new();
    pool.encode(&mut bytes)?;
    assert!(bytes.len() > pool.blob_len());
    assert_eq!(StringPool::decode(&mut &bytes[..])?, pool);
    Ok(())
}

#[test]
fn short_raw_edges_and_packed_attributes_roundtrip_in_one_body() -> Result<(), WupError> {
    let mut builder = StringPoolBuilder::default();
    for i in 0..=SHORT_RAW_LIMIT {
        builder.count(&format!(
            "shared-prefix-content-{i:05}-different-suffix-{i}"
        ));
    }
    let (strings, _, _) = builder.finish()?;
    let mut ops: Vec<_> = [0, 127, 128, 255, 256, SHORT_RAW_LIMIT - 1, SHORT_RAW_LIMIT]
        .into_iter()
        .map(|n| CompactOp::Raw(StrId(n)))
        .collect();
    ops.push(CompactOp::Attribute {
        name: StrId(1),
        operand: SHORT_RAW_LIMIT,
        flags: ATTR_KIND_VALUE | ATTR_FLAG_RAW_VALUE | ATTR_FLAG_SKIP | ATTR_FLAG_START,
    });
    ops.push(CompactOp::AttributeExt(0));
    let body = CompactBodyBlock {
        strings,
        slot_offsets: Box::new([
            0,
            u32::try_from(ops.len()).map_err(|_| WupError::VarintOverflow)?,
        ]),
        slot_flags: Box::new([0]),
        ops: ops.into_boxed_slice(),
        attr_ext: Box::new([CompactAttrExt {
            name: StrId(128),
            value: StrId(2),
            template: FragId(0),
            cond: CondId::NONE,
            flags: ATTR_FLAG_COMPLEX,
        }]),
        ..Default::default()
    };
    let mut bytes = Vec::new();
    encode::encode_body_block(&body, &mut bytes)?;
    assert!(bytes.len() < body.strings.blob_len());
    let mut input = &bytes[..];
    let decoded = decode::decode_body_block(&mut input)?;
    assert!(input.is_empty());
    assert_eq!(body, decoded);
    let mut again = Vec::new();
    encode::encode_body_block(&decoded, &mut again)?;
    assert_eq!(again, bytes);
    Ok(())
}

#[test]
fn malformed_columns_and_stale_shards_fail_closed() -> Result<(), WupError> {
    // A forged slot total must not reserve an op arena; condition lengths
    // must cover the tape exactly before any slice is evaluated.
    for body in [
        &[0, 0, 0, 2, 0xff, 0xff, 0xff, 0xff, 0x0f, 1][..],
        &[0, 0, 0, 1, 0xff, 0xff, 0xff, 0xff, 0x0f, 0][..],
        &[0, 0, 0, 0, 0, 1, 1, COND_OP_LIT_TRUE, 2, 0, 0][..],
        &[0, 0, 0, 0, 0, 1, 1, COND_OP_LIT_TRUE, 0, 0, 0][..],
    ] {
        assert!(decode::decode_body_block(&mut &body[..]).is_err());
    }
    for (opcode, operands) in [
        (OP_RAW_SHORT, &[][..]),
        (OP_RAW_SHORT, &[1][..]),
        (OP_RAW_SHORT_MAX, &[255][..]),
        (OP_ATTR | ATTR_WIRE_HAS_VALUE, &[0][..]),
        (OP_ATTR, &[1][..]),
        (OP_OUTLET, &[1][..]),
        (0x0c, &[0, 0][..]),
    ] {
        let mut body = vec![0, 0, 0, 1, 1, 0, opcode];
        varint::write_bytes_with_len(operands, &mut body)?;
        body.extend_from_slice(&[0, 0, 0]);
        assert!(decode::decode_body_block(&mut &body[..]).is_err());
    }
    let err = CompactShard::from_bytes(b"\x00WUSHD02\x03\x00\x00\x00").expect_err("stale");
    assert!(err.to_string().contains("webui build"));
    Ok(())
}

#[test]
fn short_and_long_conditions_check_jump_boundaries() -> Result<(), WupError> {
    for len in [63, 64, 65] {
        let mut code = vec![COND_OP_LIT_TRUE, COND_OP_AND_SKIP, 1, COND_OP_LIT_TRUE];
        code.resize(len, COND_OP_NOT);
        validate_cond_slice(&code, &StringPool::default())?;
        code[3] = cond_bytecode::COND_OP_IDENT;
        code[4] = 0;
        assert_eq!(
            validate_cond_slice(&code, &StringPool::default()),
            Err(WupError::InvalidJump)
        );
    }
    Ok(())
}

#[test]
fn operand_varints_preserve_full_range_and_reject_overflow() {
    for n in [0, 127, 128, 16_383, 16_384, 1 << 21, 1 << 28, u32::MAX] {
        let mut bytes = Vec::new();
        write_varint(n, &mut bytes);
        for cut in 0..bytes.len() {
            assert!(read_varint(&mut &bytes[..cut]).is_err());
        }
        assert_eq!(read_varint(&mut &bytes[..]), Ok(n));
    }
    for high in [0x10, 0x80, 0xff] {
        assert_eq!(
            read_varint(&mut &[0xff, 0xff, 0xff, 0xff, high][..]),
            Err(WupError::VarintOverflow)
        );
    }
}
