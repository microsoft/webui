// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use super::cond_bytecode::{validate_cond_slice, COND_OP_AND_SKIP, COND_OP_LIT_TRUE, COND_OP_NOT};
use super::shards::CompactShard;
use super::string_pool::StringPoolBuilder;
use super::varint::{read_varint, write_varint, WupError};
use super::*;

#[test]
fn component_columns_preserve_disjoint_key_runs_and_reject_bad_ids() -> Result<(), WupError> {
    let strings = StringPool::decode(&mut &[4, 4, b'a', b'b', b'c', b'd', 1, 1, 1, 1][..])?;
    let bytes = [
        2, 0x1f, 1, 2, 0, 1, // count, presence, tags, flags
        3, 0, 0, 4, 0, 3, // template, CSS, CSS href
        0, 2, 1, 3, // hydration lengths, then keys
        1, 0, 4, // navigation lengths, then keys
    ];
    let decode = |mut input: &[u8]| decode_tables::decode_components_sec(&mut input, &strings);
    let (rows, keys) = decode(&bytes)?;
    assert_eq!(&*keys, &[StrId(1), StrId(3), StrId(4)]);
    assert_eq!(rows[0].template, StrId(3));
    assert_eq!(rows[1].css, StrId(4));
    assert_eq!(rows[1].css_href, StrId(3));
    assert_eq!(
        (rows[1].hydration_keys_start, rows[1].hydration_keys_len),
        (0, 2)
    );
    assert_eq!(
        (rows[0].navigation_keys_start, rows[0].navigation_keys_len),
        (2, 1)
    );
    assert_eq!(
        (rows[1].navigation_keys_start, rows[1].navigation_keys_len),
        (3, 0)
    );

    for cut in 0..bytes.len() {
        assert!(decode(&bytes[..cut]).is_err());
    }
    for pos in [2, 6, 9, 11, 15, 18] {
        let mut bad = bytes;
        bad[pos] = 5;
        assert_eq!(decode(&bad), Err(WupError::OutOfBoundsId));
    }
    assert_eq!(
        decode(&[2, 8, 1, 2, 0, 0, 0xff, 0xff, 0xff, 0xff, 0x0f, 1]),
        Err(WupError::VarintOverflow)
    );
    let (rows, keys) = decode(&[2, 16, 1, 2, 0, 0, 1, 0, 3])?;
    assert_eq!(&*keys, &[StrId(3)]);
    assert_eq!(rows[0].navigation_keys_start, 0);
    assert_eq!(rows[1].hydration_keys_len, 0);
    assert_eq!(rows[0].template, StrId::EMPTY);
    Ok(())
}

#[test]
fn route_tag_runs_keep_cache_and_invalidation_order() -> Result<(), WupError> {
    let strings = StringPool::decode(&mut &[3, 3, b'a', b'b', b'c', 1, 1, 1][..])?;
    let bytes = [
        2, // two routes, one child
        1, 0, 0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, // child index
        1, 2, 3, 2, // cache and invalidation tags in route order
    ];
    let mut input = &bytes[..];
    let (routes, children, tags) = decode_tables::decode_routes_sec(&mut input, &strings, 0)?;
    assert!(input.is_empty());
    assert_eq!(&*children, &[1]);
    assert_eq!(&*tags, &[StrId(1), StrId(2), StrId(3), StrId(2)]);
    assert_eq!(
        (routes[0].invalidates_start, routes[0].invalidates_len),
        (1, 2)
    );
    assert_eq!(
        (routes[1].cache_tags_start, routes[1].cache_tags_len),
        (3, 0)
    );
    assert_eq!(
        (routes[1].invalidates_start, routes[1].invalidates_len),
        (3, 1)
    );
    assert!(decode_tables::decode_routes_sec(&mut &bytes[..bytes.len() - 1], &strings, 0).is_err());
    Ok(())
}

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
fn sparse_writer_respects_pool_prefix_and_savings_boundaries() -> Result<(), WupError> {
    // Each adjacent pair shares exactly `prefix` bytes. At 256 entries and
    // 80 bytes each, 128 shared 16-byte prefixes save exactly 10%.
    for (count, prefix, width, shared) in [
        (255, 16, 32, false),
        (256, 15, 32, false),
        (256, 16, 32, true),
        (256, 16, 80, false),
        (256, 16, 79, true),
    ] {
        let mut builder = StringPoolBuilder::default();
        for i in 0..count {
            let tail = if i % 2 == 0 { "a" } else { "b" };
            builder.count(&format!(
                "{:0prefix$}{}",
                i / 2,
                tail.repeat(width - prefix)
            ));
        }
        let (pool, _, _) = builder.finish()?;
        let mut bytes = Vec::new();
        pool.encode(&mut bytes)?;
        let mut input = &bytes[..];
        assert_eq!(read_varint(&mut input)?, count);
        assert_eq!(
            read_varint(&mut input)? == 0,
            shared,
            "{count}/{prefix}/{width}"
        );
        assert_eq!(StringPool::decode(&mut &bytes[..])?, pool);
    }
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

#[cfg(feature = "compiler-ir")]
#[test]
fn boundary_validation_rejects_non_adjacent_duplicate_owner_name_and_accepts_distinct_pairs(
) -> Result<(), WupError> {
    use crate::ir::{web_ui_fragment::Fragment, FragmentList, WebUiFragmentBoundary};
    use crate::WebUIFragment;
    use std::collections::HashMap;

    let make_boundary = |id: u32, owner: &str, name: &str| {
        [
            WebUIFragment {
                fragment: Some(Fragment::Boundary(Box::new(WebUiFragmentBoundary {
                    declaration_id: id,
                    owner_fragment_id: owner.to_string(),
                    name: name.to_string(),
                    key: None,
                    may_repeat: false,
                    fallback_fragment_id: String::new(),
                    deferrable: true,
                }))),
            },
            WebUIFragment::raw("body"),
            WebUIFragment {
                fragment: Some(Fragment::BoundaryEnd(id)),
            },
        ]
    };

    let encode_specs = |specs: &[(&str, &[(u32, &str, &str)])]| -> Vec<u8> {
        let mut fragments = HashMap::new();
        for &(slot, decls) in specs {
            let mut frags = Vec::new();
            for &(id, owner, name) in decls {
                frags.extend(make_boundary(id, owner, name));
            }
            fragments.insert(
                slot.to_string(),
                FragmentList {
                    fragments: frags,
                    contains_boundary: true,
                },
            );
        }
        let ir = crate::WebUIProtocol::new(fragments);
        let compact = CompactProtocol::from_ir(&ir).expect("lower IR");
        compact.to_bytes().expect("encode WUP2")
    };

    let roundtrip = |specs: &[(&str, &[(u32, &str, &str)])]| -> Result<(), WupError> {
        let bytes = encode_specs(specs);
        let (mut proto, _) = decode::decode_protocol_sections(&bytes[12..], false)?;
        let slot_count = proto.body.slot_count();
        decode::validate_cross_section_refs_with_bound(&mut proto, slot_count, false)
    };

    // Singleton boundary is accepted.
    roundtrip(&[("index.html", &[(1, "index.html", "hero")])])?;

    // Distinct pairs (same owner different name, and different owner same name) are accepted.
    roundtrip(&[
        (
            "index.html",
            &[(1, "index.html", "hero"), (2, "index.html", "sidebar")],
        ),
        ("other.html", &[(3, "other.html", "hero")]),
    ])?;

    // Non-adjacent duplicate (owner_frag, name) separated by a distinct pair must fail.
    let dup_bytes = encode_specs(&[(
        "index.html",
        &[
            (1, "index.html", "dup"),
            (2, "index.html", "middle"),
            (3, "index.html", "dup"),
        ],
    )]);
    assert_eq!(
        dup_bytes.as_slice(),
        include_bytes!("../../../../fuzz/corpus/fuzz_protocol_decode/seed_wup2_dup_boundary.bin")
    );
    let (mut proto, _) = decode::decode_protocol_sections(&dup_bytes[12..], false)?;
    let slot_count = proto.body.slot_count();
    let err = decode::validate_cross_section_refs_with_bound(&mut proto, slot_count, false)
        .expect_err("non-adjacent duplicate boundary pair must be rejected");
    assert_eq!(err, WupError::UnbalancedBoundary);
    Ok(())
}
