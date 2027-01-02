// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Property tests for the `WUP2` compact binary wire codec in `webui-protocol`.
//!
//! Covers randomized round-trips (named/synthetic slots, optional zero enum
//! values, packed style closures, flat route trees, nested/mixed/>5-op
//! conditions, deterministic encoding, shell/shard round-trips) plus
//! adversarial raw-byte and valid-magic mutated decoding (no panics, strict
//! section ordering, bounds validation, and allocation-bomb rejection).

#![allow(clippy::disallowed_methods)]

use std::collections::HashMap;

use proptest::prelude::*;
use webui_protocol::compact::shards::CompactShard;
use webui_protocol::{
    CompactOp, CompactProtocol, ComparisonOperator, ComponentData, ComponentStyleClosure,
    ConditionExpr, CssStrategy, FragmentList, LogicalOperator, StateProjectionMode, WebUIFragment,
    WebUIProtocol,
};

fn arb_ident() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9_-]{0,12}"
}

fn arb_condition_expr() -> impl Strategy<Value = ConditionExpr> {
    let leaf = prop_oneof![
        arb_ident().prop_map(ConditionExpr::identifier),
        (
            arb_ident(),
            prop_oneof![
                Just(ComparisonOperator::Equal),
                Just(ComparisonOperator::NotEqual),
                Just(ComparisonOperator::GreaterThan),
                Just(ComparisonOperator::LessThan),
                Just(ComparisonOperator::GreaterThanOrEqual),
                Just(ComparisonOperator::LessThanOrEqual),
            ],
            arb_ident(),
        )
            .prop_map(|(l, op, r)| ConditionExpr::predicate(l, op, r)),
    ];
    leaf.prop_recursive(6, 24, 2, |inner| {
        prop_oneof![
            inner.clone().prop_map(ConditionExpr::negated),
            (
                inner.clone(),
                prop_oneof![Just(LogicalOperator::And), Just(LogicalOperator::Or)],
                inner,
            )
                .prop_map(|(l, op, r)| ConditionExpr::compound(l, op, r)),
        ]
    })
}

fn arb_component_data() -> impl Strategy<Value = ComponentData> {
    (
        any::<bool>(),
        prop::option::of(0i32..=2i32),
        prop::option::of(0i32..=2i32),
        0i32..=2i32,
        prop::collection::vec(arb_ident(), 0..4),
        prop::collection::vec(arb_ident(), 0..4),
        ".{0,32}",
    )
        .prop_map(
            |(uses_shadow_dom, navigation_mode, css_strategy, hydration_mode, hydration_keys, navigation_keys, css)| {
                ComponentData {
                    template: String::new(),
                    css,
                    css_href: String::new(),
                    is_template_host: false,
                    has_client_template: true,
                    hydration_keys,
                    navigation_keys,
                    hydration_mode,
                    navigation_mode,
                    uses_shadow_dom,
                    work_policy: 0,
                    ssr_only_html: false,
                    inert_ssr_only: false,
                    css_strategy,
                }
            },
        )
}

proptest! {
    #[test]
    fn component_data_optional_zero_and_fields_roundtrip(comp in arb_component_data()) {
        let mut protocol = WebUIProtocol::default();
        protocol.components.insert("x-comp".to_string(), comp.clone());
        let encoded = protocol.to_bytes().expect("encode WUP2");
        let decoded = WebUIProtocol::from_bytes(&encoded).expect("decode WUP2");
        prop_assert_eq!(decoded.components.get("x-comp"), Some(&comp));
    }

    #[test]
    fn protocol_maps_conditions_and_packed_closures_roundtrip(
        tokens in prop::collection::vec(arb_ident(), 0..6),
        chunk_count in 0usize..8usize,
        raw_chunks in prop::collection::vec(0u32..8u32, 0..8),
        cond in arb_condition_expr(),
        comp_a in arb_component_data(),
        comp_b in arb_component_data(),
        strategy in prop_oneof![
            Just(CssStrategy::Link),
            Just(CssStrategy::Style),
            Just(CssStrategy::Module),
        ],
    ) {
        let chunks: Vec<u32> = if chunk_count == 0 {
            Vec::new()
        } else {
            raw_chunks
                .into_iter()
                .map(|c| c % u32::try_from(chunk_count).unwrap_or(1))
                .collect()
        };
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::signal("title", false),
                    WebUIFragment::if_cond(cond, "branch"),
                    WebUIFragment::raw("</div>"),
                ],
            },
        );
        fragments.insert(
            "branch".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![WebUIFragment::raw("ok")],
            },
        );

        let mut protocol = WebUIProtocol::with_tokens(fragments, tokens);
        protocol.set_css_strategy(strategy);
        protocol.components.insert("a-card".to_string(), comp_a);
        protocol.components.insert("b-card".to_string(), comp_b);
        for i in 0..chunk_count {
            protocol.style_chunks.push(webui_protocol::StyleChunk {
                name: format!("chunk-{i}"),
                css: ".c{display:block}".to_string(),
                css_href: format!("/chunk-{i}.css"),
                component_tags: vec!["a-card".to_string()],
                css_strategy: None,
            });
        }
        protocol.style_closures.insert(
            "index.html".to_string(),
            ComponentStyleClosure {
                component_tags: vec!["a-card".to_string(), "b-card".to_string()],
                style_chunks: chunks,
            },
        );

        let det1 = protocol.to_bytes().expect("det encode 1");
        let det2 = protocol.to_bytes().expect("det encode 2");
        prop_assert_eq!(&det1, &det2, "deterministic encoding must be reproducible");

        let compact = CompactProtocol::from_bytes(&det1).expect("decode compact");
        let decoded = compact.to_ir();
        // Named roots keep exact keys; internal synthetic `<if>` branch gets `~f{slot:06}`
        // and re-encoding must be 100% idempotent byte-for-byte.
        let det3 = decoded.to_bytes().expect("re-encode decoded IR");
        prop_assert_eq!(&det1, &det3, "WUP2 encode -> to_ir -> encode must be byte-idempotent");

        // Semantic oracle: verify every fragment op, condition tree, and catalog table matches input IR.
        prop_assert_eq!(decoded.fragments.len(), protocol.fragments.len());
        let orig_entry = &protocol.fragments["index.html"];
        let dec_entry = &decoded.fragments["index.html"];
        prop_assert_eq!(dec_entry.contains_boundary, orig_entry.contains_boundary);
        prop_assert_eq!(dec_entry.fragments.len(), orig_entry.fragments.len());
        prop_assert_eq!(&dec_entry.fragments[0], &orig_entry.fragments[0]);
        prop_assert_eq!(&dec_entry.fragments[1], &orig_entry.fragments[1]);
        prop_assert_eq!(&dec_entry.fragments[3], &orig_entry.fragments[3]);
        let (
            Some(webui_protocol::web_ui_fragment::Fragment::IfCond(orig_if)),
            Some(webui_protocol::web_ui_fragment::Fragment::IfCond(dec_if)),
        ) = (
            orig_entry.fragments[2].fragment.as_ref(),
            dec_entry.fragments[2].fragment.as_ref(),
        )
        else {
            return Err(TestCaseError::fail("expected IfCond at entry[2]"));
        };
        prop_assert_eq!(&dec_if.condition, &orig_if.condition);
        prop_assert_eq!(dec_if.lazy, orig_if.lazy);
        prop_assert_eq!(
            decoded.fragments.get(&dec_if.fragment_id),
            protocol.fragments.get(&orig_if.fragment_id),
        );
        prop_assert_eq!(decoded.components, protocol.components);
        prop_assert_eq!(decoded.style_closures, protocol.style_closures);
        prop_assert_eq!(decoded.style_chunks, protocol.style_chunks);
        prop_assert_eq!(decoded.tokens, protocol.tokens);
        prop_assert_eq!(decoded.css_strategy, protocol.css_strategy);
    }

    #[test]
    fn shared_utf8_prefixes_roundtrip_and_mutations_remain_bounded(
        suffix in ".{0,24}",
        index in any::<usize>(),
        flip in any::<u8>(),
    ) {
        let mut input = WebUIProtocol::default();
        let fragments = (0..300)
            .map(|i| {
                let accent = if i % 2 == 0 { "\u{e9}" } else { "\u{ea}" };
                WebUIFragment::raw(format!("shared-static-markup-{accent}-{i:03}-{suffix}-{i}"))
            })
            .collect();
        input.fragments.insert("index.html".into(), FragmentList {
            contains_boundary: false,
            fragments,
        });
        let mut bytes = input.to_bytes().expect("encode");
        let decoded = WebUIProtocol::from_bytes(&bytes).expect("decode");
        prop_assert_eq!(&input.fragments, &decoded.fragments);
        prop_assert_eq!(&bytes, &decoded.to_bytes().expect("deterministic"));
        let pos = index % bytes.len();
        bytes[pos] ^= flip;
        if let Ok(compact) = CompactProtocol::from_bytes(&bytes) {
            let encoded = compact.to_bytes().expect("re-encode");
            prop_assert_eq!(compact, CompactProtocol::from_bytes(&encoded).expect("re-decode"));
        }
    }

    #[test]
    fn localized_operands_roundtrip_without_interpreting_values(
        key in arb_ident(),
        path in arb_ident(),
        literal in ".{0,64}",
        slot in 0..10000u32,
    ) {
        use webui_protocol::i18n::{MessageArg, MessageUse, MessageValue};
        use webui_protocol::web_ui_fragment::Fragment;
        let site = MessageUse {
            key,
            args: vec![
                MessageArg {name:"count".into(), value:MessageValue::Path(path)},
                MessageArg {name:"label".into(), value:MessageValue::Text(literal)},
            ],
            slot,
        };
        let mut input = WebUIProtocol::default();
        input.fragments.insert("index.html".into(), FragmentList {
            contains_boundary: false,
            fragments: vec![WebUIFragment {fragment: Some(Fragment::Message(Box::new(site)))}],
        });
        let bytes = input.to_bytes().expect("encode");
        let output = WebUIProtocol::from_bytes(&bytes).expect("decode");
        prop_assert_eq!(&output.fragments, &input.fragments);
        prop_assert_eq!(output.to_bytes().expect("re-encode"), bytes);
    }

    #[test]
    fn message_masks_are_dense_and_independent_of_visit_order(
        slots in prop::collection::vec(0u16..=3, 1..140),
        extra in 0..140usize,
    ) {
        use webui_protocol::i18n::MessageArgKind;
        use webui_protocol::compact::{CompactBodyBlock, CompactMessage, CompactMessageArg};
        use webui_protocol::StrId;
        let mut messages = Vec::with_capacity(slots.len() + 1);
        let mut args = Vec::with_capacity(slots.len() * 2);
        for (slot, mask) in slots.iter().copied().enumerate().rev() {
            messages.push(CompactMessage {
                slot: slot as u32, key: StrId(0), args_start: args.len() as u32, args_len: 2,
            });
            for bit in [1, 2] {
                let kind = if mask & bit == 0 { MessageArgKind::Text } else { MessageArgKind::Path };
                args.push(CompactMessageArg { name: StrId(0), kind, value: StrId(0) });
            }
        }
        messages.push(messages[extra % slots.len()]);
        let mut body = CompactBodyBlock {
            messages: messages.into_boxed_slice(),
            message_args: args.into_boxed_slice(),
            ..Default::default()
        };
        let masks = body.message_masks().expect("dense slots");
        prop_assert_eq!(masks.as_ref(), slots.as_slice());
        body.messages[0].slot = u32::MAX;
        prop_assert!(body.message_masks().is_err());
    }

    #[test]
    fn arbitrary_bytes_never_panic_on_decode(bytes in prop::collection::vec(any::<u8>(), 0..256)) {
        if let Ok(compact) = CompactProtocol::from_bytes(&bytes) {
            let reencoded = compact.to_bytes().expect("re-encode valid decoded compact");
            let redecoded = CompactProtocol::from_bytes(&reencoded).expect("re-decode");
            prop_assert_eq!(compact, redecoded);
        }
        let _ = CompactShard::from_bytes(&bytes);
        let _ = webui_protocol::shards::decode_protocol_shell(&bytes);
    }

    #[test]
    fn mutated_wup2_header_bytes_never_panic(
        magic_kind in 0u8..3u8,
        tail in prop::collection::vec(any::<u8>(), 0..256),
    ) {
        let (magic, version) = match magic_kind {
            0 => (webui_protocol::PROTOCOL_V2_MAGIC, webui_protocol::PROTOCOL_V2_VERSION),
            1 => (webui_protocol::PROTOCOL_SHELL_V2_MAGIC, webui_protocol::PROTOCOL_SHELL_V2_VERSION),
            _ => (webui_protocol::PROTOCOL_SHARD_V2_MAGIC, webui_protocol::PROTOCOL_V2_VERSION),
        };
        let mut buf = Vec::with_capacity(12 + tail.len());
        buf.extend_from_slice(&magic);
        buf.extend_from_slice(&version.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&tail);
        let _ = CompactProtocol::from_bytes(&buf);
        let _ = CompactShard::from_bytes(&buf);
        let _ = webui_protocol::shards::decode_protocol_shell(&buf);
    }

    #[test]
    fn shard_hash_matches_independent_reference_detects_bit_flips_and_verifies_roundtrip(
        payload in prop::collection::vec(any::<u8>(), 0..1024),
        flip_pos in any::<proptest::sample::Index>(),
        bit in 0u8..8u8,
    ) {
        use webui_protocol::shards::{
            shard_hash_bytes, shard_hash_hex, shard_hash_prefixed, verify_shard_integrity,
        };
        use webui_protocol::ProtocolShardDescriptor;

        // Independent straightforward byte-by-byte reference MurmurHash3_x86_128 (seed 0)
        // mirroring Austin Appleby's canonical C++ specification directly.
        fn reference_murmur3_x86_128(data: &[u8]) -> [u8; 16] {
            const C1: u32 = 0x239b_961b;
            const C2: u32 = 0xab0e_9789;
            const C3: u32 = 0x38b3_4ae5;
            const C4: u32 = 0xa1e3_8b93;
            let read_le32 = |off: usize| -> u32 {
                u32::from(data[off])
                    | (u32::from(data[off + 1]) << 8)
                    | (u32::from(data[off + 2]) << 16)
                    | (u32::from(data[off + 3]) << 24)
            };
            let fmix = |mut h: u32| -> u32 {
                h ^= h >> 16;
                h = h.wrapping_mul(0x85eb_ca6b);
                h ^= h >> 13;
                h = h.wrapping_mul(0xc2b2_ae35);
                h ^ (h >> 16)
            };
            let (mut h1, mut h2, mut h3, mut h4) = (0u32, 0u32, 0u32, 0u32);
            let nblocks = data.len() / 16;
            for i in 0..nblocks {
                let o = i * 16;
                h1 ^= read_le32(o).wrapping_mul(C1).rotate_left(15).wrapping_mul(C2);
                h1 = h1.rotate_left(19).wrapping_add(h2).wrapping_mul(5).wrapping_add(0x561c_cd1b);
                h2 ^= read_le32(o + 4).wrapping_mul(C2).rotate_left(16).wrapping_mul(C3);
                h2 = h2.rotate_left(17).wrapping_add(h3).wrapping_mul(5).wrapping_add(0x0bca_a747);
                h3 ^= read_le32(o + 8).wrapping_mul(C3).rotate_left(17).wrapping_mul(C4);
                h3 = h3.rotate_left(15).wrapping_add(h4).wrapping_mul(5).wrapping_add(0x96cd_1c35);
                h4 ^= read_le32(o + 12).wrapping_mul(C4).rotate_left(18).wrapping_mul(C1);
                h4 = h4.rotate_left(13).wrapping_add(h1).wrapping_mul(5).wrapping_add(0x32ac_3b17);
            }
            let tail = &data[nblocks * 16..];
            let (mut k1, mut k2, mut k3, mut k4) = (0u32, 0u32, 0u32, 0u32);
            for (idx, &byte) in tail.iter().enumerate() {
                let shift = (idx % 4) * 8;
                match idx / 4 {
                    0 => k1 |= u32::from(byte) << shift,
                    1 => k2 |= u32::from(byte) << shift,
                    2 => k3 |= u32::from(byte) << shift,
                    _ => k4 |= u32::from(byte) << shift,
                }
            }
            if tail.len() > 12 {
                h4 ^= k4.wrapping_mul(C4).rotate_left(18).wrapping_mul(C1);
            }
            if tail.len() > 8 {
                h3 ^= k3.wrapping_mul(C3).rotate_left(17).wrapping_mul(C4);
            }
            if tail.len() > 4 {
                h2 ^= k2.wrapping_mul(C2).rotate_left(16).wrapping_mul(C3);
            }
            if !tail.is_empty() {
                h1 ^= k1.wrapping_mul(C1).rotate_left(15).wrapping_mul(C2);
            }
            let len = (data.len() & 0xffff_ffff) as u32;
            h1 ^= len; h2 ^= len; h3 ^= len; h4 ^= len;
            h1 = h1.wrapping_add(h2).wrapping_add(h3).wrapping_add(h4);
            h2 = h2.wrapping_add(h1); h3 = h3.wrapping_add(h1); h4 = h4.wrapping_add(h1);
            h1 = fmix(h1); h2 = fmix(h2); h3 = fmix(h3); h4 = fmix(h4);
            h1 = h1.wrapping_add(h2).wrapping_add(h3).wrapping_add(h4);
            h2 = h2.wrapping_add(h1); h3 = h3.wrapping_add(h1); h4 = h4.wrapping_add(h1);
            let mut out = [0u8; 16];
            out[0..4].copy_from_slice(&h1.to_le_bytes());
            out[4..8].copy_from_slice(&h2.to_le_bytes());
            out[8..12].copy_from_slice(&h3.to_le_bytes());
            out[12..16].copy_from_slice(&h4.to_le_bytes());
            out
        }

        let digest_a = shard_hash_bytes(&payload);
        let reference = reference_murmur3_x86_128(&payload);
        prop_assert_eq!(digest_a, reference);

        let prefixed = shard_hash_prefixed(&payload);
        let hex = shard_hash_hex(&payload);
        let expected = format!("mmh3-128:{hex}");
        prop_assert_eq!(prefixed.as_str(), expected.as_str());
        prop_assert_eq!(hex.len(), 32);

        if !payload.is_empty() {
            let desc = ProtocolShardDescriptor {
                shard_id: 1,
                name: "route".to_string(),
                href: format!("protocol-shards/shard.route.{hex}.bin"),
                content_hash: prefixed,
                byte_length: u32::try_from(payload.len()).expect("len fits u32"),
                depends_on: Vec::new(),
                record_count: 1,
            };
            prop_assert!(verify_shard_integrity(&payload, &desc).is_ok());

            let mut flipped = payload.clone();
            let idx = flip_pos.index(flipped.len());
            flipped[idx] ^= 1u8 << bit;
            prop_assert_ne!(shard_hash_bytes(&flipped), digest_a);
            prop_assert!(verify_shard_integrity(&flipped, &desc).is_err());

            // Truncated payload must also be rejected.
            prop_assert!(verify_shard_integrity(&payload[..payload.len() - 1], &desc).is_err());
        }
    }

    #[test]
    fn nested_negations_up_to_40_levels_roundtrip(depth in 1usize..=40usize) {
        let mut expr = ConditionExpr::identifier("x");
        for _ in 0..depth {
            expr = ConditionExpr::negated(expr);
        }
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![WebUIFragment::if_cond(expr, "then")],
            },
        );
        fragments.insert(
            "then".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![WebUIFragment::raw("y")],
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let bytes = protocol.to_bytes().expect("encode");
        let decoded = WebUIProtocol::from_bytes(&bytes).expect("decode");
        let reencoded = decoded.to_bytes().expect("re-encode");
        prop_assert_eq!(bytes, reencoded);
    }
}

#[test]
fn component_optional_zero_vs_none_is_preserved() {
    let mut proto = WebUIProtocol::default();
    proto.components.insert(
        "c-none".to_string(),
        ComponentData {
            navigation_mode: None,
            ..Default::default()
        },
    );
    proto.components.insert(
        "c-zero".to_string(),
        ComponentData {
            navigation_mode: Some(StateProjectionMode::None as i32),
            ..Default::default()
        },
    );
    let decoded = WebUIProtocol::from_bytes(&proto.to_bytes().expect("encode")).expect("decode");
    assert_eq!(decoded.components["c-none"].navigation_mode, None);
    assert_eq!(decoded.components["c-zero"].navigation_mode, Some(0));
    assert_eq!(std::mem::size_of::<CompactOp>(), 12);
}

#[test]
fn compact_shard_v2_roundtrip_preserves_structure() {
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            contains_boundary: false,
            fragments: vec![WebUIFragment::raw("<main>shard</main>")],
        },
    );
    let base = CompactProtocol::from_ir(&WebUIProtocol::new(fragments)).expect("lower");

    let shard = CompactShard {
        build_id: "sha256:test".into(),
        shard_id: 7,
        name: "route-mail".into(),
        depends_on: Box::from([0u32, 3u32]),
        global_slots: Box::from([42u32]),
        body: base.body,
    };
    let shard_bytes = shard.to_bytes().expect("encode shard");
    assert_eq!(&shard_bytes[..8], b"\x00WUSHD02");
    assert_eq!(
        CompactShard::from_bytes(&shard_bytes).expect("decode shard"),
        shard
    );
}
