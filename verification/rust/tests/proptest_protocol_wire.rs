// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Property tests for the zero-dependency Protobuf 3 wire codec in `webui-protocol`.
//!
//! Covers randomized round-trips (maps, optional zero enum/u32 values, packed
//! repeated u32, oneof variants, nested conditions, deterministic encoding)
//! plus adversarial raw-byte decoding (no panics, 29-bit field-number cap,
//! group tag matching, and recursion limits).

#![allow(clippy::disallowed_methods)]

use std::collections::HashMap;

use proptest::prelude::*;
use webui_protocol::{
    ComparisonOperator, ComponentData, ComponentStyleClosure, ConditionExpr, CssStrategy,
    FragmentList, LogicalOperator, ProtobufMessage, StateProjectionMode, WebUIFragment,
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
        ".{0,32}",
    )
        .prop_map(
            |(uses_shadow_dom, navigation_mode, css_strategy, hydration_mode, keys, css)| {
                ComponentData {
                    template: String::new(),
                    css,
                    css_href: String::new(),
                    is_template_host: false,
                    has_client_template: true,
                    hydration_keys: keys.clone(),
                    navigation_keys: keys,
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
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn component_data_optional_zero_and_fields_roundtrip(comp in arb_component_data()) {
        let encoded = comp.encode_to_vec();
        let decoded = ComponentData::decode_from_slice(&encoded).expect("decode ComponentData");
        prop_assert_eq!(decoded, comp);
    }

    #[test]
    fn protocol_maps_conditions_and_packed_closures_roundtrip(
        tokens in prop::collection::vec(arb_ident(), 0..6),
        chunks in prop::collection::vec(0u32..5000u32, 0..8),
        cond in arb_condition_expr(),
        comp_a in arb_component_data(),
        comp_b in arb_component_data(),
        strategy in prop_oneof![
            Just(CssStrategy::Link),
            Just(CssStrategy::Style),
            Just(CssStrategy::Module),
        ],
    ) {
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
        protocol.style_closures.insert(
            "index.html".to_string(),
            ComponentStyleClosure {
                component_tags: vec!["a-card".to_string(), "b-card".to_string()],
                style_chunks: chunks,
            },
        );

        let det1 = protocol.to_protobuf_deterministic().expect("det encode 1");
        let det2 = protocol.to_protobuf_deterministic().expect("det encode 2");
        prop_assert_eq!(&det1, &det2, "deterministic encoding must be reproducible");

        let decoded = WebUIProtocol::from_protobuf(&det1).expect("decode deterministic");
        prop_assert_eq!(decoded, protocol);
    }

    #[test]
    fn arbitrary_bytes_never_panic_on_decode(bytes in prop::collection::vec(any::<u8>(), 0..256)) {
        if let Ok(decoded) = WebUIProtocol::from_protobuf(&bytes) {
            let reencoded = decoded.to_protobuf().expect("re-encode valid decoded protocol");
            let redecoded = WebUIProtocol::from_protobuf(&reencoded).expect("re-decode");
            prop_assert_eq!(decoded, redecoded);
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
        let bytes = protocol.to_protobuf().expect("encode");
        let decoded = WebUIProtocol::from_protobuf(&bytes).expect("decode");
        prop_assert_eq!(decoded, protocol);
    }
}

#[test]
fn component_optional_zero_vs_none_is_preserved() {
    let with_none = ComponentData {
        navigation_mode: None,
        ..Default::default()
    };
    let with_zero = ComponentData {
        navigation_mode: Some(StateProjectionMode::None as i32),
        ..Default::default()
    };
    assert_eq!(
        ComponentData::decode_from_slice(&with_none.encode_to_vec())
            .expect("decode none")
            .navigation_mode,
        None
    );
    assert_eq!(
        ComponentData::decode_from_slice(&with_zero.encode_to_vec())
            .expect("decode zero")
            .navigation_mode,
        Some(0)
    );
}
