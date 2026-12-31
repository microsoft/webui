// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::collections::HashMap;
use std::sync::Arc;

use webui_protocol::{
    web_ui_fragment::Fragment, ComponentData, ConditionExpr, FragmentList, InitialStateStrategy,
    LogicalOperator, StateProjectionMode, VirtualRepeatConfig, WebUIFragment, WebUIFragmentFor,
    WebUIFragmentIf, WebUIProtocol, WebUiFragmentRoute,
};

use super::collect::collect_state_keys_for_request;
use super::signature::{PathSegmentsBuf, SignatureStack, MAX_CACHED_SIGNATURE_SELECTIONS};
use super::{EntryContinuationPlan, RouteScopedPlanCache};
use crate::route_handler::Protocol;
use crate::route_matcher::CompiledRouteIndex;
use crate::streaming::session::{MAX_CONTINUATION_DEPTH, MAX_FROZEN_STATE_KEYS};
use crate::{HandlerError, Result};

#[test]
fn route_key_collection_scopes_to_matched_route_and_children() -> Result<()> {
    let child = WebUiFragmentRoute {
        path: "child".to_string(),
        fragment_id: "child-page".to_string(),
        ..Default::default()
    };
    let other_child = WebUiFragmentRoute {
        path: "other".to_string(),
        fragment_id: "other-child".to_string(),
        ..Default::default()
    };
    let matched_route = WebUiFragmentRoute {
        path: "/".to_string(),
        fragment_id: "route-page".to_string(),
        content_fragment_id: "route-content".to_string(),
        pending_component: "pending-card".to_string(),
        error_component: "error-card".to_string(),
        children: vec![child, other_child],
        ..Default::default()
    };
    let unmatched_sibling = WebUiFragmentRoute {
        path: "/admin".to_string(),
        fragment_id: "admin-page".to_string(),
        pending_component: "admin-pending".to_string(),
        ..Default::default()
    };
    let mut fragments = HashMap::from([
        (
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment {
                        fragment: Some(Fragment::Route(Box::new(matched_route))),
                    },
                    WebUIFragment {
                        fragment: Some(Fragment::Route(Box::new(unmatched_sibling))),
                    },
                ],
                contains_boundary: true,
            },
        ),
        (
            "route-content".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::signal("contentState", false)],
                contains_boundary: true,
            },
        ),
        (
            "pending-card".to_string(),
            FragmentList {
                // Server-only signal inside a client-only pending card must
                // not inflate top-level server state keys.
                fragments: vec![WebUIFragment::signal("pendingServerOnly", false)],
                contains_boundary: false,
            },
        ),
    ]);
    for tag in [
        "route-page",
        "error-card",
        "child-page",
        "other-child",
        "admin-page",
        "admin-pending",
    ] {
        fragments.insert(tag.to_string(), FragmentList::default());
    }
    let mut protocol = WebUIProtocol::new(fragments);
    protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
    for (tag, key) in [
        ("route-page", "routeHydration"),
        ("pending-card", "pendingHydration"),
        ("error-card", "errorHydration"),
        ("child-page", "childHydration"),
        ("other-child", "otherChildHydration"),
        ("admin-page", "adminHydration"),
        ("admin-pending", "adminPendingHydration"),
    ] {
        protocol.components.insert(
            tag.to_string(),
            ComponentData {
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec![key.to_string()],
                ..Default::default()
            },
        );
    }
    let protocol = webui_protocol::CompactProtocol::from_ir(&protocol).unwrap();
    let route_index = CompiledRouteIndex::new(&protocol);

    let root_plan =
        collect_state_keys_for_request(&protocol, "index.html", Some("/"), &route_index, 16)?;
    assert!(!root_plan.requires_full_state);
    assert!(root_plan.has_route_host);
    assert_eq!(
        root_plan.keys.iter().map(Box::as_ref).collect::<Vec<_>>(),
        [
            "$webui",
            "contentState",
            "errorHydration",
            "pendingHydration",
            "routeHydration",
        ]
    );

    let child_plan =
        collect_state_keys_for_request(&protocol, "index.html", Some("/child"), &route_index, 16)?;
    assert_eq!(
        child_plan.keys.iter().map(Box::as_ref).collect::<Vec<_>>(),
        [
            "$webui",
            "childHydration",
            "contentState",
            "errorHydration",
            "pendingHydration",
            "routeHydration",
        ]
    );
    Ok(())
}

#[test]
fn bare_for_loop_item_is_excluded_while_dotted_and_shared_bodies_stay_safe() -> Result<()> {
    let mut fragments = HashMap::from([
        (
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment {
                        fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                            item: "tag".to_string(),
                            collection: "tags".to_string(),
                            fragment_id: "for-bare".to_string(),
                            virtual_config: None,
                        }))),
                    },
                    WebUIFragment {
                        fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                            item: "row".to_string(),
                            collection: "rows".to_string(),
                            fragment_id: "for-dotted".to_string(),
                            virtual_config: None,
                        }))),
                    },
                    WebUIFragment {
                        fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                            item: "alpha".to_string(),
                            collection: "alphas".to_string(),
                            fragment_id: "shared-body".to_string(),
                            virtual_config: None,
                        }))),
                    },
                    WebUIFragment {
                        fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                            item: "beta".to_string(),
                            collection: "betas".to_string(),
                            fragment_id: "shared-body".to_string(),
                            virtual_config: None,
                        }))),
                    },
                ],
                contains_boundary: false,
            },
        ),
        (
            "for-bare".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::signal("tag", false),
                    WebUIFragment::signal("globalTitle", false),
                ],
                contains_boundary: false,
            },
        ),
        (
            "for-dotted".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::signal("row.name", false)],
                contains_boundary: false,
            },
        ),
        (
            "shared-body".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::signal("alpha", false)],
                contains_boundary: false,
            },
        ),
    ]);
    let mut protocol = WebUIProtocol::new(std::mem::take(&mut fragments));
    protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
    let route_index = CompiledRouteIndex::empty();

    let protocol = webui_protocol::CompactProtocol::from_ir(&protocol).unwrap();
    let plan = collect_state_keys_for_request(&protocol, "index.html", None, &route_index, 16)?;
    assert_eq!(
        plan.keys.iter().map(Box::as_ref).collect::<Vec<_>>(),
        [
            "$webui",
            "alpha",
            "alphas",
            "betas",
            "globalTitle",
            "row",
            "rows",
            "tags"
        ]
    );
    Ok(())
}

#[test]
fn sticky_condition_collects_global_and_dotted_keys_while_excluding_bare_loop_item() -> Result<()> {
    let mut fragments = HashMap::from([
        (
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment {
                        fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                            item: "entry".to_string(),
                            collection: "entries".to_string(),
                            fragment_id: "v-global".to_string(),
                            virtual_config: Some(Box::new(VirtualRepeatConfig {
                                sticky_condition: Some(ConditionExpr::compound(
                                    ConditionExpr::identifier("stickyFlag"),
                                    LogicalOperator::And,
                                    ConditionExpr::identifier("entry"),
                                )),
                                ..Default::default()
                            })),
                        }))),
                    },
                    WebUIFragment {
                        fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                            item: "row".to_string(),
                            collection: "rows".to_string(),
                            fragment_id: "v-dotted".to_string(),
                            virtual_config: Some(Box::new(VirtualRepeatConfig {
                                sticky_condition: Some(ConditionExpr::identifier("row.isHeader")),
                                ..Default::default()
                            })),
                        }))),
                    },
                ],
                contains_boundary: false,
            },
        ),
        ("v-global".to_string(), FragmentList::default()),
        ("v-dotted".to_string(), FragmentList::default()),
    ]);
    let mut protocol = WebUIProtocol::new(std::mem::take(&mut fragments));
    protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
    let route_index = CompiledRouteIndex::empty();

    let protocol = webui_protocol::CompactProtocol::from_ir(&protocol).unwrap();
    let plan = collect_state_keys_for_request(&protocol, "index.html", None, &route_index, 16)?;
    assert_eq!(
        plan.keys.iter().map(Box::as_ref).collect::<Vec<_>>(),
        ["$webui", "entries", "row", "rows", "stickyFlag"]
    );
    Ok(())
}

#[test]
fn nested_loops_preserve_inherited_shadowed_spilled_and_shared_inner_items() -> Result<()> {
    // 5 nested loops spill LoopScope's 4-item inline buffer into overflow, plus
    // a 6th loop shadowing `l1`. Bare reads of all 5 items must stay excluded,
    // while `outerGlobal` and dotted `l4.name` fallback remain retained.
    let mut fragments = HashMap::from([
        (
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment {
                        fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                            item: "l0".to_string(),
                            collection: "c0".to_string(),
                            fragment_id: "nest-1".to_string(),
                            virtual_config: None,
                        }))),
                    },
                    WebUIFragment {
                        fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                            item: "sharedOuter".to_string(),
                            collection: "cSharedOuter".to_string(),
                            fragment_id: "shared-outer-body".to_string(),
                            virtual_config: None,
                        }))),
                    },
                ],
                contains_boundary: false,
            },
        ),
        (
            "nest-1".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                        item: "l1".to_string(),
                        collection: "c1".to_string(),
                        fragment_id: "nest-2".to_string(),
                        virtual_config: None,
                    }))),
                }],
                contains_boundary: false,
            },
        ),
        (
            "nest-2".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                        item: "l2".to_string(),
                        collection: "c2".to_string(),
                        fragment_id: "nest-3".to_string(),
                        virtual_config: None,
                    }))),
                }],
                contains_boundary: false,
            },
        ),
        (
            "nest-3".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                        item: "l3".to_string(),
                        collection: "c3".to_string(),
                        fragment_id: "nest-4".to_string(),
                        virtual_config: None,
                    }))),
                }],
                contains_boundary: false,
            },
        ),
        (
            "nest-4".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                        item: "l4".to_string(),
                        collection: "c4".to_string(),
                        fragment_id: "nest-5-shadow".to_string(),
                        virtual_config: None,
                    }))),
                }],
                contains_boundary: false,
            },
        ),
        (
            "nest-5-shadow".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                        // Repeated / shadowed item name.
                        item: "l1".to_string(),
                        collection: "c5".to_string(),
                        fragment_id: "nest-leaf".to_string(),
                        virtual_config: None,
                    }))),
                }],
                contains_boundary: false,
            },
        ),
        (
            "nest-leaf".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::signal("l0", false),
                    WebUIFragment::signal("l1", false),
                    WebUIFragment::signal("l2", false),
                    WebUIFragment::signal("l3", false),
                    WebUIFragment::signal("l4", false),
                    WebUIFragment::signal("l4.name", false),
                    WebUIFragment::signal("outerGlobal", false),
                ],
                contains_boundary: false,
            },
        ),
        // Shared fragment entered under `{sharedOuter, alpha}` and `{sharedOuter, beta}`
        // that itself enters an inner `<for item="inner">`:
        // - `sharedOuter` is guaranteed across both visits -> excluded
        // - `inner` is entered inside the shared fragment -> excluded
        // - `alpha` is absent on the second visit -> retained as global
        (
            "shared-outer-body".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment {
                        fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                            item: "alpha".to_string(),
                            collection: "cAlpha".to_string(),
                            fragment_id: "shared-mid".to_string(),
                            virtual_config: None,
                        }))),
                    },
                    WebUIFragment {
                        fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                            item: "beta".to_string(),
                            collection: "cBeta".to_string(),
                            fragment_id: "shared-mid".to_string(),
                            virtual_config: None,
                        }))),
                    },
                ],
                contains_boundary: false,
            },
        ),
        (
            "shared-mid".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                        item: "inner".to_string(),
                        collection: "cInner".to_string(),
                        fragment_id: "shared-inner-body".to_string(),
                        virtual_config: None,
                    }))),
                }],
                contains_boundary: false,
            },
        ),
        (
            "shared-inner-body".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::signal("sharedOuter", false),
                    WebUIFragment::signal("inner", false),
                    WebUIFragment::signal("alpha", false),
                ],
                contains_boundary: false,
            },
        ),
    ]);
    let mut protocol = WebUIProtocol::new(std::mem::take(&mut fragments));
    protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
    let route_index = CompiledRouteIndex::empty();

    let protocol = webui_protocol::CompactProtocol::from_ir(&protocol).unwrap();
    let plan = collect_state_keys_for_request(&protocol, "index.html", None, &route_index, 32)?;
    assert_eq!(
        plan.keys.iter().map(Box::as_ref).collect::<Vec<_>>(),
        [
            "$webui",
            "alpha",
            "c0",
            "c1",
            "c2",
            "c3",
            "c4",
            "c5",
            "cAlpha",
            "cBeta",
            "cInner",
            "cSharedOuter",
            "l4",
            "outerGlobal",
        ]
    );
    Ok(())
}

#[test]
fn shared_loop_body_across_three_callsites_preserves_common_intersection() -> Result<()> {
    // Callsites enter `shared-leaf` with scopes `{row, a, b}`, `{row, a, c}`,
    // and `{row, b, c}`. Only `row` is bound by every caller: bare `row` must
    // remain excluded while `a`, `b`, and `c` are retained as global keys.
    let mut fragments = HashMap::from([
        (
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                        item: "row".to_string(),
                        collection: "rows".to_string(),
                        fragment_id: "under-row".to_string(),
                        virtual_config: None,
                    }))),
                }],
                contains_boundary: false,
            },
        ),
        (
            "under-row".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment {
                        fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                            item: "a".to_string(),
                            collection: "cA1".to_string(),
                            fragment_id: "row-a-then-b".to_string(),
                            virtual_config: None,
                        }))),
                    },
                    WebUIFragment {
                        fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                            item: "a".to_string(),
                            collection: "cA2".to_string(),
                            fragment_id: "row-a-then-c".to_string(),
                            virtual_config: None,
                        }))),
                    },
                    WebUIFragment {
                        fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                            item: "b".to_string(),
                            collection: "cB3".to_string(),
                            fragment_id: "row-b-then-c".to_string(),
                            virtual_config: None,
                        }))),
                    },
                ],
                contains_boundary: false,
            },
        ),
        (
            "row-a-then-b".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                        item: "b".to_string(),
                        collection: "cB1".to_string(),
                        fragment_id: "shared-leaf".to_string(),
                        virtual_config: None,
                    }))),
                }],
                contains_boundary: false,
            },
        ),
        (
            "row-a-then-c".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                        item: "c".to_string(),
                        collection: "cC2".to_string(),
                        fragment_id: "shared-leaf".to_string(),
                        virtual_config: None,
                    }))),
                }],
                contains_boundary: false,
            },
        ),
        (
            "row-b-then-c".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                        item: "c".to_string(),
                        collection: "cC3".to_string(),
                        fragment_id: "shared-leaf".to_string(),
                        virtual_config: None,
                    }))),
                }],
                contains_boundary: false,
            },
        ),
        (
            "shared-leaf".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::signal("row", false),
                    WebUIFragment::signal("a", false),
                    WebUIFragment::signal("b", false),
                    WebUIFragment::signal("c", false),
                ],
                contains_boundary: false,
            },
        ),
    ]);
    let mut protocol = WebUIProtocol::new(std::mem::take(&mut fragments));
    protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
    let route_index = CompiledRouteIndex::empty();

    let protocol = webui_protocol::CompactProtocol::from_ir(&protocol).unwrap();
    let plan = collect_state_keys_for_request(&protocol, "index.html", None, &route_index, 32)?;
    assert_eq!(
        plan.keys.iter().map(Box::as_ref).collect::<Vec<_>>(),
        ["$webui", "a", "b", "c", "cA1", "cA2", "cB1", "cB3", "cC2", "cC3", "rows",]
    );
    Ok(())
}

#[test]
fn route_scoped_plan_cache_shares_parameterized_paths_and_evicts_with_clock() -> Result<()> {
    let mut fragments = HashMap::new();
    let mut route_frags = Vec::new();
    for idx in 0..5 {
        let tag = format!("route-{idx}-page");
        route_frags.push(WebUIFragment {
            fragment: Some(Fragment::Route(Box::new(WebUiFragmentRoute {
                path: format!("/r{idx}/:id"),
                fragment_id: tag.clone(),
                ..Default::default()
            }))),
        });
        fragments.insert(
            tag,
            FragmentList {
                fragments: vec![WebUIFragment::signal(format!("key{idx}"), false)],
                contains_boundary: false,
            },
        );
    }
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: route_frags,
            contains_boundary: false,
        },
    );
    let mut doc = WebUIProtocol::new(fragments);
    doc.initial_state_strategy = InitialStateStrategy::Components as i32;
    for idx in 0..5 {
        doc.components.insert(
            format!("route-{idx}-page"),
            ComponentData {
                hydration_mode: StateProjectionMode::None as i32,
                ..Default::default()
            },
        );
    }
    let protocol = Protocol::new(doc);
    let entry_slot = protocol.fragment_slot("index.html").unwrap_or(u32::MAX);
    let cache = RouteScopedPlanCache::new(3);

    // Distinct parameter values share one cached plan.
    let p0_a = cache.get_or_init(&protocol, "index.html", entry_slot, "/r0/1")?;
    let p0_b = cache.get_or_init(&protocol, "index.html", entry_slot, "/r0/999")?;
    assert!(Arc::ptr_eq(&p0_a, &p0_b));
    assert_eq!(cache.cached_len(), 1);

    // Fill capacity to 3: ring = [r0(1), r1(1), r2(1)], hand = 0.
    let p1 = cache.get_or_init(&protocol, "index.html", entry_slot, "/r1/1")?;
    let p2 = cache.get_or_init(&protocol, "index.html", entry_slot, "/r2/1")?;
    assert_eq!(cache.cached_len(), 3);

    // Insert r3: clears reference bits on [r0, r1, r2], evicts r0 ->
    // ring = [r3(1), r1(0), r2(0)], hand = 1.
    let p3 = cache.get_or_init(&protocol, "index.html", entry_slot, "/r3/1")?;
    assert_eq!(cache.cached_len(), 3, "cache must stay strictly bounded");

    // Touch r1 (at hand = 1) to grant it a second chance ->
    // ring = [r3(1), r1(1), r2(0)], hand = 1.
    let p1_hit = cache.get_or_init(&protocol, "index.html", entry_slot, "/r1/2")?;
    assert!(Arc::ptr_eq(&p1, &p1_hit));

    // Insert r4: hand skips touched r1 (clearing its bit) and evicts untouched r2 ->
    // ring = [r3(1), r1(0), r4(1)], hand = 0.
    let p4 = cache.get_or_init(&protocol, "index.html", entry_slot, "/r4/1")?;
    assert_eq!(cache.cached_len(), 3);

    // Touched r1 and newly inserted r4/r3 stay resident; untouched r2 was evicted.
    let p1_survived = cache.get_or_init(&protocol, "index.html", entry_slot, "/r1/3")?;
    assert!(
        Arc::ptr_eq(&p1, &p1_survived),
        "second-chance Clock eviction must keep touched r1 resident"
    );
    let p4_hit = cache.get_or_init(&protocol, "index.html", entry_slot, "/r4/2")?;
    assert!(
        Arc::ptr_eq(&p4, &p4_hit),
        "newly inserted route must remain cached (no cap-and-freeze)"
    );
    let p3_hit = cache.get_or_init(&protocol, "index.html", entry_slot, "/r3/2")?;
    assert!(Arc::ptr_eq(&p3, &p3_hit));
    let p2_rebuilt = cache.get_or_init(&protocol, "index.html", entry_slot, "/r2/2")?;
    assert!(
        !Arc::ptr_eq(&p2, &p2_rebuilt),
        "untouched r2 must have been evicted to make room for r4"
    );

    // Distinct unmatched / 404 paths share one cached empty-signature plan.
    let miss_a = cache.get_or_init(&protocol, "index.html", entry_slot, "/nope/1")?;
    let miss_b = cache.get_or_init(&protocol, "index.html", entry_slot, "/other/2")?;
    assert!(Arc::ptr_eq(&miss_a, &miss_b));
    assert!(!miss_a.has_route_host);
    Ok(())
}

#[test]
fn unmatched_all_projection_route_does_not_force_full_state_on_matched_route() -> Result<()> {
    let mut fragments = HashMap::from([
        (
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment {
                        fragment: Some(Fragment::Route(Box::new(WebUiFragmentRoute {
                            path: "/narrow".to_string(),
                            fragment_id: "narrow-page".to_string(),
                            ..Default::default()
                        }))),
                    },
                    WebUIFragment {
                        fragment: Some(Fragment::Route(Box::new(WebUiFragmentRoute {
                            path: "/opaque".to_string(),
                            fragment_id: "opaque-page".to_string(),
                            ..Default::default()
                        }))),
                    },
                ],
                contains_boundary: true,
            },
        ),
        (
            "narrow-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::signal("narrowKey", false)],
                contains_boundary: true,
            },
        ),
        ("opaque-page".to_string(), FragmentList::default()),
    ]);
    let mut doc = WebUIProtocol::new(std::mem::take(&mut fragments));
    doc.initial_state_strategy = InitialStateStrategy::Components as i32;
    doc.components.insert(
        "narrow-page".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::Keys as i32,
            hydration_keys: vec!["narrowKey".to_string()],
            ..Default::default()
        },
    );
    doc.components.insert(
        "opaque-page".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::All as i32,
            ..Default::default()
        },
    );
    let protocol = Protocol::new(doc);

    let narrow = protocol.continuation_state_plan("index.html", "/narrow")?;
    assert!(!narrow.requires_full_state);
    assert_eq!(
        narrow.keys.iter().map(Box::as_ref).collect::<Vec<_>>(),
        ["$webui", "narrowKey"]
    );

    let opaque = protocol.continuation_state_plan("index.html", "/opaque")?;
    assert!(opaque.requires_full_state);
    assert!(opaque.keys.is_empty());
    Ok(())
}

#[test]
fn templateless_route_components_and_nested_inline_content_retain_server_roots() -> Result<()> {
    let nested_leaf = WebUiFragmentRoute {
        path: "leaf".to_string(),
        fragment_id: "html-only-leaf".to_string(),
        ..Default::default()
    };
    let inline_child = WebUiFragmentRoute {
        path: "section".to_string(),
        fragment_id: String::new(),
        content_fragment_id: "section-inline".to_string(),
        children: vec![nested_leaf],
        ..Default::default()
    };
    let parent = WebUiFragmentRoute {
        path: "/docs".to_string(),
        fragment_id: String::new(),
        content_fragment_id: "docs-inline".to_string(),
        children: vec![inline_child],
        ..Default::default()
    };
    let mut fragments = HashMap::from([
        (
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::Route(Box::new(parent))),
                }],
                contains_boundary: true,
            },
        ),
        (
            "docs-inline".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::signal("docsHeader", false)],
                contains_boundary: false,
            },
        ),
        (
            "section-inline".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::signal("sectionTitle", false)],
                contains_boundary: false,
            },
        ),
        (
            "html-only-leaf".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::signal("leafBody", false)],
                contains_boundary: true,
            },
        ),
    ]);
    let mut doc = WebUIProtocol::new(std::mem::take(&mut fragments));
    doc.initial_state_strategy = InitialStateStrategy::Components as i32;
    doc.components.insert(
        "html-only-leaf".to_string(),
        ComponentData {
            has_client_template: false,
            hydration_mode: StateProjectionMode::None as i32,
            ..Default::default()
        },
    );
    let protocol = Protocol::new(doc);

    let plan = protocol.continuation_state_plan("index.html", "/docs/section/leaf")?;
    assert!(!plan.requires_full_state);
    assert!(plan.has_route_host);
    assert_eq!(
        plan.keys.iter().map(Box::as_ref).collect::<Vec<_>>(),
        ["$webui", "docsHeader", "leafBody", "sectionTitle"]
    );
    Ok(())
}

#[test]
fn cyclic_routed_fragment_graph_terminates_cleanly() -> Result<()> {
    let mut fragments = HashMap::from([
        (
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::Route(Box::new(WebUiFragmentRoute {
                        path: "/loop".to_string(),
                        fragment_id: "loop-a".to_string(),
                        ..Default::default()
                    }))),
                }],
                contains_boundary: false,
            },
        ),
        (
            "loop-a".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::signal("loopKeyA", false),
                    WebUIFragment::component("loop-b"),
                ],
                contains_boundary: false,
            },
        ),
        (
            "loop-b".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::signal("loopKeyB", false),
                    WebUIFragment::component("loop-a"),
                ],
                contains_boundary: false,
            },
        ),
    ]);
    let mut doc = WebUIProtocol::new(std::mem::take(&mut fragments));
    doc.initial_state_strategy = InitialStateStrategy::Components as i32;
    for tag in ["loop-a", "loop-b"] {
        doc.components.insert(
            tag.to_string(),
            ComponentData {
                hydration_mode: StateProjectionMode::None as i32,
                ..Default::default()
            },
        );
    }
    let protocol = Protocol::new(doc);
    let plan = protocol.continuation_state_plan("index.html", "/loop")?;
    assert_eq!(
        plan.keys.iter().map(Box::as_ref).collect::<Vec<_>>(),
        ["$webui", "loopKeyA", "loopKeyB"]
    );
    Ok(())
}

#[test]
fn signature_stack_and_path_segments_spill_cleanly_without_duplicates() {
    let mut stack = SignatureStack::with_root(0);
    for i in 1u32..12 {
        stack.push((i, i as usize, i as usize));
    }
    let mut popped = Vec::new();
    while let Some(item) = stack.pop() {
        popped.push(item);
    }
    assert_eq!(
        popped,
        (0u32..12)
            .rev()
            .map(|i| (i, i as usize, i as usize))
            .collect::<Vec<_>>(),
        "spilled SignatureStack must drain each pushed item exactly once"
    );
    stack.push((99, 3, 1));
    assert_eq!(stack.pop(), Some((99, 3, 1)));
    assert_eq!(stack.pop(), None);

    let long_path = (0..20)
        .map(|i| format!("seg{i}"))
        .collect::<Vec<_>>()
        .join("/");
    let segs = PathSegmentsBuf::split(&long_path);
    assert_eq!(segs.as_slice().len(), 20);
    assert_eq!(segs.as_slice()[0], "seg0");
    assert_eq!(segs.as_slice()[19], "seg19");
}

#[test]
fn content_only_and_shared_component_siblings_select_only_matched_index() -> Result<()> {
    const ROUTES: usize = 20;
    const KEYS_PER_ROUTE: usize = 60;
    let mut fragments = HashMap::new();
    let mut entry_routes = Vec::with_capacity(ROUTES);
    for r in 0..ROUTES {
        let content_id = format!("inline-route-{r}");
        entry_routes.push(WebUIFragment {
            fragment: Some(Fragment::Route(Box::new(WebUiFragmentRoute {
                path: format!("/inline-{r}"),
                fragment_id: String::new(),
                content_fragment_id: content_id.clone(),
                ..Default::default()
            }))),
        });
        let mut body = Vec::with_capacity(KEYS_PER_ROUTE);
        for k in 0..KEYS_PER_ROUTE {
            body.push(WebUIFragment::signal(format!("ir{r}_k{k}"), false));
        }
        fragments.insert(
            content_id,
            FragmentList {
                fragments: body,
                contains_boundary: false,
            },
        );
    }
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: entry_routes,
            contains_boundary: false,
        },
    );
    let mut doc = WebUIProtocol::new(fragments);
    doc.initial_state_strategy = InitialStateStrategy::Components as i32;
    let protocol = Protocol::new(doc);

    let plan = protocol.continuation_state_plan("index.html", "/inline-7")?;
    assert!(!plan.requires_full_state);
    assert!(plan.keys.iter().any(|k| k.as_ref() == "ir7_k0"));
    assert!(!plan.keys.iter().any(|k| k.as_ref() == "ir0_k0"));
    assert_eq!(plan.keys.len(), KEYS_PER_ROUTE + 1);

    let mut shared_fragments = HashMap::from([
        (
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment {
                        fragment: Some(Fragment::Route(Box::new(WebUiFragmentRoute {
                            path: "/first".to_string(),
                            fragment_id: "shared-view".to_string(),
                            content_fragment_id: "first-content".to_string(),
                            ..Default::default()
                        }))),
                    },
                    WebUIFragment {
                        fragment: Some(Fragment::Route(Box::new(WebUiFragmentRoute {
                            path: "/second".to_string(),
                            fragment_id: "shared-view".to_string(),
                            content_fragment_id: "second-content".to_string(),
                            ..Default::default()
                        }))),
                    },
                ],
                contains_boundary: false,
            },
        ),
        (
            "shared-view".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::signal("sharedKey", false)],
                contains_boundary: false,
            },
        ),
        (
            "first-content".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::signal("firstOnly", false)],
                contains_boundary: false,
            },
        ),
        (
            "second-content".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::signal("secondOnly", false)],
                contains_boundary: false,
            },
        ),
    ]);
    let mut shared_doc = WebUIProtocol::new(std::mem::take(&mut shared_fragments));
    shared_doc.initial_state_strategy = InitialStateStrategy::Components as i32;
    shared_doc.components.insert(
        "shared-view".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::None as i32,
            ..Default::default()
        },
    );
    let shared_protocol = Protocol::new(shared_doc);
    let first_plan = shared_protocol.continuation_state_plan("index.html", "/first")?;
    assert_eq!(
        first_plan.keys.iter().map(Box::as_ref).collect::<Vec<_>>(),
        ["$webui", "firstOnly", "sharedKey"]
    );
    let second_plan = shared_protocol.continuation_state_plan("index.html", "/second")?;
    assert_eq!(
        second_plan.keys.iter().map(Box::as_ref).collect::<Vec<_>>(),
        ["$webui", "secondOnly", "sharedKey"]
    );
    Ok(())
}

#[test]
fn shared_routed_loop_body_with_different_visit_bases_does_not_collide_in_cache() -> Result<()> {
    let make_protocol = || {
        let opt_child = WebUiFragmentRoute {
            path: ":id?".to_string(),
            fragment_id: String::new(),
            content_fragment_id: "opt-content".to_string(),
            ..Default::default()
        };
        let parent = WebUiFragmentRoute {
            path: "/a".to_string(),
            fragment_id: String::new(),
            content_fragment_id: "a-content".to_string(),
            children: vec![opt_child],
            ..Default::default()
        };
        let fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment {
                        fragment: Some(Fragment::Route(Box::new(parent))),
                    }],
                    contains_boundary: false,
                },
            ),
            (
                "a-content".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment {
                        fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                            item: "alpha".to_string(),
                            collection: "alphas".to_string(),
                            fragment_id: "shared-body".to_string(),
                            virtual_config: None,
                        }))),
                    }],
                    contains_boundary: false,
                },
            ),
            (
                "opt-content".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment {
                        fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                            item: "beta".to_string(),
                            collection: "betas".to_string(),
                            fragment_id: "shared-body".to_string(),
                            virtual_config: None,
                        }))),
                    }],
                    contains_boundary: false,
                },
            ),
            (
                "shared-body".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment {
                        fragment: Some(Fragment::Route(Box::new(WebUiFragmentRoute {
                            path: "child".to_string(),
                            fragment_id: String::new(),
                            content_fragment_id: "child-content".to_string(),
                            ..Default::default()
                        }))),
                    }],
                    contains_boundary: false,
                },
            ),
            (
                "child-content".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::signal("alpha", false)],
                    contains_boundary: false,
                },
            ),
        ]);
        let mut doc = WebUIProtocol::new(fragments);
        doc.initial_state_strategy = InitialStateStrategy::Components as i32;
        Protocol::new(doc)
    };

    let p1 = make_protocol();
    let narrow = p1.continuation_state_plan("index.html", "/a/child")?;
    let wide = p1.continuation_state_plan("index.html", "/a/x/child")?;
    assert!(!Arc::ptr_eq(&narrow, &wide));
    assert!(!narrow.keys.iter().any(|k| k.as_ref() == "alpha"));
    assert!(wide.keys.iter().any(|k| k.as_ref() == "alpha"));

    let p2 = make_protocol();
    let wide_rev = p2.continuation_state_plan("index.html", "/a/x/child")?;
    let narrow_rev = p2.continuation_state_plan("index.html", "/a/child")?;
    assert!(!Arc::ptr_eq(&wide_rev, &narrow_rev));
    assert!(wide_rev.keys.iter().any(|k| k.as_ref() == "alpha"));
    assert!(!narrow_rev.keys.iter().any(|k| k.as_ref() == "alpha"));
    Ok(())
}

#[test]
fn non_component_strategy_uses_lock_free_static_memo_for_routed_entries() -> Result<()> {
    let mut fragments = HashMap::from([
        (
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment {
                        fragment: Some(Fragment::Route(Box::new(WebUiFragmentRoute {
                            path: "/a".to_string(),
                            fragment_id: "page-a".to_string(),
                            ..Default::default()
                        }))),
                    },
                    WebUIFragment {
                        fragment: Some(Fragment::Route(Box::new(WebUiFragmentRoute {
                            path: "/b".to_string(),
                            fragment_id: "page-b".to_string(),
                            ..Default::default()
                        }))),
                    },
                ],
                contains_boundary: false,
            },
        ),
        ("page-a".to_string(), FragmentList::default()),
        ("page-b".to_string(), FragmentList::default()),
    ]);
    let mut doc = WebUIProtocol::new(std::mem::take(&mut fragments));
    doc.initial_state_strategy = InitialStateStrategy::Full as i32;
    let protocol = Protocol::new(doc);

    let slot = protocol.fragment_slot("index.html").unwrap_or(u32::MAX);
    assert!(matches!(
        EntryContinuationPlan::new(&protocol, "index.html", slot),
        EntryContinuationPlan::Static(_)
    ));
    let a = protocol.continuation_state_plan("index.html", "/a")?;
    let b = protocol.continuation_state_plan("index.html", "/b")?;
    assert!(a.requires_full_state);
    assert!(Arc::ptr_eq(&a, &b));
    Ok(())
}

#[test]
fn concurrent_routed_cache_misses_share_one_cached_plan() -> Result<()> {
    let mut fragments = HashMap::from([
        (
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::Route(Box::new(WebUiFragmentRoute {
                        path: "/items/:id".to_string(),
                        fragment_id: "item-page".to_string(),
                        ..Default::default()
                    }))),
                }],
                contains_boundary: false,
            },
        ),
        (
            "item-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::signal("itemTitle", false)],
                contains_boundary: false,
            },
        ),
    ]);
    let mut doc = WebUIProtocol::new(std::mem::take(&mut fragments));
    doc.initial_state_strategy = InitialStateStrategy::Components as i32;
    doc.components.insert(
        "item-page".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::None as i32,
            ..Default::default()
        },
    );
    let protocol = Protocol::new(doc);
    let entry_slot = protocol.fragment_slot("index.html").unwrap_or(u32::MAX);
    let cache = RouteScopedPlanCache::new(4);
    let barrier = std::sync::Barrier::new(8);

    let addresses: Vec<usize> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|idx| {
                let protocol = &protocol;
                let cache = &cache;
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    let path = format!("/items/{idx}");
                    cache
                        .get_or_init(protocol, "index.html", entry_slot, &path)
                        .map(|plan| Arc::as_ptr(&plan).addr())
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|handle| handle.join().ok())
            .collect::<Result<Vec<_>>>()
    })?;

    assert_eq!(addresses.len(), 8);
    assert_eq!(cache.cached_len(), 1);
    assert!(addresses.iter().all(|&addr| addr == addresses[0]));
    Ok(())
}

#[test]
fn self_referencing_relative_route_falls_back_bounded_without_caching() -> Result<()> {
    let mut fragments = HashMap::from([
        (
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::IfCond(Box::new(WebUIFragmentIf {
                        condition: Some(ConditionExpr::identifier("enterCycle")),
                        fragment_id: "guarded-cycle".to_string(),
                        lazy: false,
                    }))),
                }],
                contains_boundary: false,
            },
        ),
        (
            "guarded-cycle".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::Route(Box::new(WebUiFragmentRoute {
                        path: "x".to_string(),
                        fragment_id: "self-route".to_string(),
                        ..Default::default()
                    }))),
                }],
                contains_boundary: false,
            },
        ),
        (
            "self-route".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::Route(Box::new(WebUiFragmentRoute {
                        path: "x".to_string(),
                        fragment_id: "self-route".to_string(),
                        ..Default::default()
                    }))),
                }],
                contains_boundary: false,
            },
        ),
    ]);
    let mut doc = WebUIProtocol::new(std::mem::take(&mut fragments));
    doc.initial_state_strategy = InitialStateStrategy::Components as i32;
    doc.components.insert(
        "self-route".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::None as i32,
            ..Default::default()
        },
    );
    let protocol = Protocol::new(doc);
    let entry_slot = protocol.fragment_slot("index.html").unwrap_or(u32::MAX);
    let cache = RouteScopedPlanCache::new(4);
    let deep_path = "/x".repeat(MAX_CONTINUATION_DEPTH + 16);

    // Planning stops at MAX_CONTINUATION_DEPTH with a conservative full-state
    // fallback and bypasses the cache so a false `<if>` branch never fails
    // session creation while an executed cycle is still rejected by the VM.
    let plan = cache.get_or_init(&protocol, "index.html", entry_slot, &deep_path)?;
    assert!(plan.requires_full_state);
    assert_eq!(
        cache.cached_len(),
        0,
        "oversized deep route walk must not cache an unbounded signature"
    );
    Ok(())
}

#[test]
fn route_inside_pending_component_retains_child_hydration_keys() -> Result<()> {
    let mut fragments = HashMap::from([
        (
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::Route(Box::new(WebUiFragmentRoute {
                        path: "/a".to_string(),
                        fragment_id: "page-a".to_string(),
                        pending_component: "pending-shell".to_string(),
                        ..Default::default()
                    }))),
                }],
                contains_boundary: false,
            },
        ),
        ("page-a".to_string(), FragmentList::default()),
        (
            "pending-shell".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::Route(Box::new(WebUiFragmentRoute {
                        path: "/a".to_string(),
                        fragment_id: "pending-child".to_string(),
                        ..Default::default()
                    }))),
                }],
                contains_boundary: false,
            },
        ),
        ("pending-child".to_string(), FragmentList::default()),
    ]);
    let mut doc = WebUIProtocol::new(std::mem::take(&mut fragments));
    doc.initial_state_strategy = InitialStateStrategy::Components as i32;
    doc.components.insert(
        "page-a".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::None as i32,
            ..Default::default()
        },
    );
    doc.components.insert(
        "pending-shell".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::None as i32,
            ..Default::default()
        },
    );
    doc.components.insert(
        "pending-child".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::Keys as i32,
            hydration_keys: vec!["pendingChildKey".to_string()],
            ..Default::default()
        },
    );
    let protocol = Protocol::new(doc);

    let plan = protocol.continuation_state_plan("index.html", "/a")?;
    assert!(!plan.requires_full_state);
    assert_eq!(
        plan.keys.iter().map(Box::as_ref).collect::<Vec<_>>(),
        ["$webui", "pendingChildKey"]
    );
    Ok(())
}

#[test]
fn wide_shallow_route_graph_succeeds_uncached_without_rejecting_session() -> Result<()> {
    // 257 sibling `<if>` branches each hosting a matching `<route path="/a">`:
    // active nesting depth is 1 (valid), while total selections exceed
    // MAX_CACHED_SIGNATURE_SELECTIONS (256). The session must succeed uncached.
    const BRANCHES: usize = MAX_CACHED_SIGNATURE_SELECTIONS + 5;
    let mut fragments = HashMap::new();
    let mut entry_frags = Vec::with_capacity(BRANCHES);
    for i in 0..BRANCHES {
        let if_id = format!("if-branch-{i}");
        entry_frags.push(WebUIFragment {
            fragment: Some(Fragment::IfCond(Box::new(WebUIFragmentIf {
                condition: Some(ConditionExpr::identifier("showBranch")),
                fragment_id: if_id.clone(),
                lazy: false,
            }))),
        });
        fragments.insert(
            if_id,
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::Route(Box::new(WebUiFragmentRoute {
                        path: "/a".to_string(),
                        fragment_id: "shared-target".to_string(),
                        ..Default::default()
                    }))),
                }],
                contains_boundary: false,
            },
        );
    }
    fragments.insert(
        "shared-target".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::signal("targetKey", false)],
            contains_boundary: false,
        },
    );
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: entry_frags,
            contains_boundary: false,
        },
    );
    let mut doc = WebUIProtocol::new(fragments);
    doc.initial_state_strategy = InitialStateStrategy::Components as i32;
    doc.components.insert(
        "shared-target".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::None as i32,
            ..Default::default()
        },
    );
    let protocol = Protocol::new(doc);
    let entry_slot = protocol.fragment_slot("index.html").unwrap_or(u32::MAX);
    let cache = RouteScopedPlanCache::new(4);

    let plan = cache.get_or_init(&protocol, "index.html", entry_slot, "/a")?;
    assert!(!plan.requires_full_state);
    assert!(plan.has_route_host);
    assert_eq!(
        plan.keys.iter().map(Box::as_ref).collect::<Vec<_>>(),
        ["$webui", "showBranch", "targetKey"]
    );
    assert_eq!(
        cache.cached_len(),
        0,
        "wide shallow signature must bypass caching rather than pinning an oversized key"
    );
    Ok(())
}

#[test]
fn leaf_splat_route_shares_one_cached_plan_across_url_depths() -> Result<()> {
    let mut fragments = HashMap::from([
        (
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment {
                        fragment: Some(Fragment::Route(Box::new(WebUiFragmentRoute {
                            path: "/hot".to_string(),
                            fragment_id: "hot-page".to_string(),
                            ..Default::default()
                        }))),
                    },
                    WebUIFragment {
                        fragment: Some(Fragment::Route(Box::new(WebUiFragmentRoute {
                            path: "/files/*rest".to_string(),
                            fragment_id: "files-page".to_string(),
                            ..Default::default()
                        }))),
                    },
                ],
                contains_boundary: false,
            },
        ),
        (
            "hot-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::signal("hotKey", false)],
                contains_boundary: false,
            },
        ),
        (
            "files-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::signal("filesKey", false)],
                contains_boundary: false,
            },
        ),
    ]);
    let mut doc = WebUIProtocol::new(std::mem::take(&mut fragments));
    doc.initial_state_strategy = InitialStateStrategy::Components as i32;
    for tag in ["hot-page", "files-page"] {
        doc.components.insert(
            tag.to_string(),
            ComponentData {
                hydration_mode: StateProjectionMode::None as i32,
                ..Default::default()
            },
        );
    }
    let protocol = Protocol::new(doc);
    let entry_slot = protocol.fragment_slot("index.html").unwrap_or(u32::MAX);
    let cache = RouteScopedPlanCache::new(2);

    let hot = cache.get_or_init(&protocol, "index.html", entry_slot, "/hot")?;
    let d1 = cache.get_or_init(&protocol, "index.html", entry_slot, "/files/a")?;
    let d2 = cache.get_or_init(&protocol, "index.html", entry_slot, "/files/a/b")?;
    let d4 = cache.get_or_init(&protocol, "index.html", entry_slot, "/files/a/b/c/d")?;
    assert!(Arc::ptr_eq(&d1, &d2));
    assert!(Arc::ptr_eq(&d1, &d4));
    assert_eq!(cache.cached_len(), 2);
    let hot_again = cache.get_or_init(&protocol, "index.html", entry_slot, "/hot")?;
    assert!(Arc::ptr_eq(&hot, &hot_again));
    Ok(())
}

#[test]
fn pending_and_error_targets_reject_unregistered_and_allow_client_only_components() -> Result<()> {
    // Unknown pending_component absent from fragments, components, and client_fragments fails.
    let bad_fragments = HashMap::from([
        (
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::Route(Box::new(WebUiFragmentRoute {
                        path: "/a".to_string(),
                        fragment_id: "page-a".to_string(),
                        pending_component: "ghost-pending".to_string(),
                        ..Default::default()
                    }))),
                }],
                contains_boundary: false,
            },
        ),
        ("page-a".to_string(), FragmentList::default()),
    ]);
    let mut bad_doc = WebUIProtocol::new(bad_fragments);
    bad_doc.initial_state_strategy = InitialStateStrategy::Components as i32;
    bad_doc.components.insert(
        "page-a".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::None as i32,
            ..Default::default()
        },
    );
    let bad_protocol = Protocol::new(bad_doc);
    match bad_protocol
        .continuation_state_plan("index.html", "/a")
        .err()
    {
        Some(HandlerError::MissingFragment(id)) => assert_eq!(id, "ghost-pending"),
        other => panic!("expected MissingFragment for unregistered pending target, got {other:?}"),
    }

    // Registered client-only error_component (in `protocol.components`, no server fragment) succeeds.
    let ok_fragments = HashMap::from([
        (
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::Route(Box::new(WebUiFragmentRoute {
                        path: "/a".to_string(),
                        fragment_id: "page-a".to_string(),
                        error_component: "client-only-error".to_string(),
                        ..Default::default()
                    }))),
                }],
                contains_boundary: false,
            },
        ),
        ("page-a".to_string(), FragmentList::default()),
    ]);
    let mut ok_doc = WebUIProtocol::new(ok_fragments);
    ok_doc.initial_state_strategy = InitialStateStrategy::Components as i32;
    ok_doc.components.insert(
        "page-a".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::None as i32,
            ..Default::default()
        },
    );
    ok_doc.components.insert(
        "client-only-error".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::Keys as i32,
            hydration_keys: vec!["errorNotice".to_string()],
            ..Default::default()
        },
    );
    let ok_protocol = Protocol::new(ok_doc);
    let plan = ok_protocol.continuation_state_plan("index.html", "/a")?;
    assert_eq!(
        plan.keys.iter().map(Box::as_ref).collect::<Vec<_>>(),
        ["$webui", "errorNotice"]
    );
    Ok(())
}

#[test]
fn full_state_static_plan_validates_missing_route_targets_up_front() {
    let mut fragments = HashMap::from([(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment {
                fragment: Some(Fragment::Route(Box::new(WebUiFragmentRoute {
                    path: "/broken".to_string(),
                    fragment_id: "missing-route-page".to_string(),
                    ..Default::default()
                }))),
            }],
            contains_boundary: false,
        },
    )]);
    let mut doc = WebUIProtocol::new(std::mem::take(&mut fragments));
    doc.initial_state_strategy = InitialStateStrategy::Full as i32;
    let protocol = Protocol::new(doc);

    match protocol.continuation_state_plan("index.html", "/").err() {
        Some(HandlerError::MissingFragment(id)) => assert_eq!(id, "missing-route-page"),
        other => panic!("expected MissingFragment up front for Full strategy, got {other:?}"),
    }
}

#[test]
fn queued_all_projection_component_wins_over_intermediate_key_cap_overflow() -> Result<()> {
    // Parent route declares an `All` pending_component (queued earlier on the
    // LIFO stack, so visited AFTER the matched child route whose
    // `MAX_FROZEN_STATE_KEYS` keys + `$webui` exceed `MAX_FROZEN_STATE_KEYS`).
    // Final plan must retain full state rather than rejecting mid-walk.
    let child = WebUiFragmentRoute {
        path: "wide".to_string(),
        fragment_id: "wide-child".to_string(),
        ..Default::default()
    };
    let parent = WebUiFragmentRoute {
        path: "/p".to_string(),
        fragment_id: "parent-route".to_string(),
        pending_component: "all-pending".to_string(),
        children: vec![child],
        ..Default::default()
    };
    let fragments = HashMap::from([
        (
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::Route(Box::new(parent))),
                }],
                contains_boundary: false,
            },
        ),
        ("parent-route".to_string(), FragmentList::default()),
        ("wide-child".to_string(), FragmentList::default()),
        ("all-pending".to_string(), FragmentList::default()),
    ]);
    let mut doc = WebUIProtocol::new(fragments);
    doc.initial_state_strategy = InitialStateStrategy::Components as i32;
    doc.components.insert(
        "parent-route".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::None as i32,
            ..Default::default()
        },
    );
    doc.components.insert(
        "wide-child".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::Keys as i32,
            hydration_keys: (0..MAX_FROZEN_STATE_KEYS)
                .map(|i| format!("k{i}"))
                .collect(),
            ..Default::default()
        },
    );
    doc.components.insert(
        "all-pending".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::All as i32,
            ..Default::default()
        },
    );
    let protocol = Protocol::new(doc);

    let plan = protocol.continuation_state_plan("index.html", "/p/wide")?;
    assert!(
        plan.requires_full_state,
        "queued StateProjectionMode::All component must yield full-state plan instead of failing key cap"
    );
    assert!(plan.keys.is_empty());
    Ok(())
}

#[test]
fn frozen_state_key_cap_enforces_4096_boundary_without_overallocating() -> Result<()> {
    assert_eq!(MAX_FROZEN_STATE_KEYS, 4_096);

    let build_protocol = |authored_keys: usize| -> Protocol {
        let fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::component("wide-host")],
                    contains_boundary: true,
                },
            ),
            ("wide-host".to_string(), FragmentList::default()),
        ]);
        let mut doc = WebUIProtocol::new(fragments);
        doc.initial_state_strategy = InitialStateStrategy::Components as i32;
        doc.components.insert(
            "wide-host".to_string(),
            ComponentData {
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: (0..authored_keys).map(|i| format!("k{i:04}")).collect(),
                ..Default::default()
            },
        );
        Protocol::new(doc)
    };

    // Normal small route only retains discovered keys (`$webui` + 3).
    let small = build_protocol(3).continuation_state_plan("index.html", "/")?;
    assert_eq!(small.keys.len(), 4);

    // Exact ceiling (`4_095` authored + `$webui` = `4_096`) succeeds.
    let at_cap =
        build_protocol(MAX_FROZEN_STATE_KEYS - 1).continuation_state_plan("index.html", "/")?;
    assert_eq!(at_cap.keys.len(), MAX_FROZEN_STATE_KEYS);
    assert!(at_cap.contains_key("k0000"));
    assert!(at_cap.contains_key("k4094"));
    assert!(!at_cap.contains_key("k4095"));

    // One key past the ceiling (`4_096` authored + `$webui` = `4_097`) fails closed.
    let err = build_protocol(MAX_FROZEN_STATE_KEYS)
        .continuation_state_plan("index.html", "/")
        .err()
        .expect("4,097 keys must exceed MAX_FROZEN_STATE_KEYS");
    assert!(
        err.to_string().contains("exceeds 4096 top-level keys"),
        "unexpected error: {err}"
    );

    // Verify incoming-first scan crossover avoids regressing hash-indexed tapes.
    assert!(!at_cap.prefer_incoming_scan_for_json(0));
    assert!(at_cap.prefer_incoming_scan_for_json(100));
    assert!(!at_cap.prefer_incoming_scan_for_json(MAX_FROZEN_STATE_KEYS));
    #[cfg(feature = "streaming-tape")]
    {
        let medium = build_protocol(99).continuation_state_plan("index.html", "/")?;
        assert!(!medium.prefer_incoming_scan_for_tape(0));
        assert!(medium.prefer_incoming_scan_for_tape(10));
        assert!(
            !medium.prefer_incoming_scan_for_tape(80),
            "hash-indexed 80-key tape should probe incoming rather than binary-search 80 times"
        );
        assert!(at_cap.prefer_incoming_scan_for_tape(20));
        assert!(!at_cap.prefer_incoming_scan_for_tape(500));
    }
    Ok(())
}

#[test]
fn route_scoped_plan_cache_eviction_invalidates_exact_path_fast_entries() -> Result<()> {
    let mut fragments = HashMap::new();
    let mut route_frags = Vec::new();
    for idx in 0..4 {
        let tag = format!("fast-route-{idx}");
        route_frags.push(WebUIFragment {
            fragment: Some(Fragment::Route(Box::new(WebUiFragmentRoute {
                path: format!("/fast-{idx}/:id"),
                fragment_id: tag.clone(),
                ..Default::default()
            }))),
        });
        fragments.insert(
            tag,
            FragmentList {
                fragments: vec![WebUIFragment::signal(format!("fastKey{idx}"), false)],
                contains_boundary: false,
            },
        );
    }
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: route_frags,
            contains_boundary: false,
        },
    );
    let mut doc = WebUIProtocol::new(fragments);
    doc.initial_state_strategy = InitialStateStrategy::Components as i32;
    for idx in 0..4 {
        doc.components.insert(
            format!("fast-route-{idx}"),
            ComponentData {
                hydration_mode: StateProjectionMode::None as i32,
                ..Default::default()
            },
        );
    }
    let protocol = Protocol::new(doc);
    let entry_slot = protocol.fragment_slot("index.html").unwrap_or(u32::MAX);
    let cache = RouteScopedPlanCache::new(2);

    // Populate slots 0 and 1 and record exact paths `/fast-0/a` and `/fast-1/a`.
    let p0 = cache.get_or_init(&protocol, "index.html", entry_slot, "/fast-0/a")?;
    let p1 = cache.get_or_init(&protocol, "index.html", entry_slot, "/fast-1/a")?;
    assert!(p0.contains_key("fastKey0"));
    assert!(p1.contains_key("fastKey1"));

    // Repeat exact path `/fast-0/a` hits the exact-path fast cache.
    let p0_fast = cache.get_or_init(&protocol, "index.html", entry_slot, "/fast-0/a")?;
    assert!(Arc::ptr_eq(&p0, &p0_fast));

    // Evict slot 0 with `/fast-2/a` and slot 1 with `/fast-3/a`.
    let p2 = cache.get_or_init(&protocol, "index.html", entry_slot, "/fast-2/a")?;
    assert!(p2.contains_key("fastKey2"));
    let p3 = cache.get_or_init(&protocol, "index.html", entry_slot, "/fast-3/a")?;
    assert!(p3.contains_key("fastKey3"));

    // Querying evicted exact paths must NEVER return the new occupant's plan!
    let p0_rebuilt = cache.get_or_init(&protocol, "index.html", entry_slot, "/fast-0/a")?;
    assert!(p0_rebuilt.contains_key("fastKey0"));
    assert!(!p0_rebuilt.contains_key("fastKey2"));
    assert!(!p0_rebuilt.contains_key("fastKey3"));
    assert!(!Arc::ptr_eq(&p0, &p0_rebuilt));

    // Also exercise FIFO wrap-around beyond 16 exact paths on a single cached signature.
    for n in 0..32 {
        let path = format!("/fast-0/item-{n}");
        let plan = cache.get_or_init(&protocol, "index.html", entry_slot, &path)?;
        assert!(plan.contains_key("fastKey0"));
        assert!(!plan.contains_key("fastKey3"));
    }
    Ok(())
}
