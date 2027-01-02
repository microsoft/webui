// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

// Serialize a validated partial-navigation response directly into one JSON
// buffer, borrowing whole leaves verbatim and delegating narrow event-argument
// roots to the shared raw-span `hydration_reads::shape` walker.
use super::{
    partial_serialize_error, HandlerError, PartialResponseBody, ReadSelection, SelectedRawState,
};
use webui_state::write_json_str;

// Write into the final response buffer: whole navigation keys copy their
// validated raw slices verbatim without intermediate strings or `Value` trees,
// and narrow event roots share `ReadSelection::write_single_event_root_raw`.
pub(super) fn serialize(
    response: &PartialResponseBody<'_>,
    state: SelectedRawState<'_>,
    events: Option<&ReadSelection<'_>>,
) -> std::result::Result<String, HandlerError> {
    let mut out = Vec::with_capacity(512);
    out.push(b'{');
    response.write_fields_json(&mut out);
    out.extend_from_slice(br#""state":"#);
    let entries = match state {
        SelectedRawState::Full(raw) => {
            out.extend_from_slice(raw.as_bytes());
            out.push(b'}');
            return String::from_utf8(out)
                .map_err(|error| partial_serialize_error(&error.to_string()));
        }
        SelectedRawState::Keys(entries) => entries,
    };
    out.push(b'{');
    for (i, (key, raw)) in entries.into_iter().enumerate() {
        if i != 0 {
            out.push(b',');
        }
        write_json_str(&mut out, &key);
        out.push(b':');
        if let Some(reads) = events.filter(|reads| reads.contains(&key)) {
            reads.write_single_event_root_raw(&key, raw, &mut out)?;
        } else {
            out.extend_from_slice(raw.as_bytes());
        }
    }
    out.extend_from_slice(b"}}");
    String::from_utf8(out).map_err(|error| partial_serialize_error(&error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hydration_reads;
    use crate::KeyView;
    use std::collections::HashMap;
    use webui_protocol::{
        CompactProtocol, HydrationReadField, HydrationReadNode, HydrationReadPath,
        HydrationReadPlan, HydrationReadRoot, WebUIProtocol,
    };

    fn protocol_with_event_paths(paths: &[&[&str]], has_lazy_edges: bool) -> CompactProtocol {
        let mut ir = WebUIProtocol::new(HashMap::new());
        ir.initial_state_strategy = webui_protocol::InitialStateStrategy::Components as i32;
        ir.components.insert(
            "x-card".to_string(),
            webui_protocol::ComponentData {
                has_client_template: true,
                hydration_mode: webui_protocol::StateProjectionMode::None as i32,
                ..Default::default()
            },
        );
        let values = paths
            .iter()
            .map(|path| HydrationReadPath {
                path: path
                    .iter()
                    .map(|key| HydrationReadField {
                        key: (*key).to_string(),
                        array_index: None,
                    })
                    .collect(),
                truthy: false,
            })
            .collect();
        ir.hydration_reads.insert(
            "x-card".to_string(),
            HydrationReadPlan {
                roots: vec![HydrationReadRoot {
                    key: "msg".to_string(),
                    node: 0,
                    reaches_event: true,
                }],
                nodes: vec![HydrationReadNode {
                    values,
                    reads_event: true,
                    ..Default::default()
                }],
                has_lazy_edges,
            },
        );
        CompactProtocol::from_ir(&ir).unwrap()
    }

    #[test]
    fn raw_length_compacts_decoded_bytes_only_for_a_sole_terminal_read() -> Result<(), HandlerError>
    {
        let render =
            |text: &str, paths: &[&[&str]], compact: bool| -> Result<Vec<u8>, HandlerError> {
                let compact_proto = protocol_with_event_paths(paths, !compact);
                let reads = hydration_reads::select(
                    &compact_proto,
                    ["x-card"].into_iter(),
                    KeyView::Borrowed(&[]),
                    false,
                )?
                .expect("expected narrow event read selection");
                let mut out = Vec::new();
                reads.write_single_event_root_raw("msg", text, &mut out)?;
                Ok(out)
            };
        let long = format!(r#""{}""#, r#"\ud83d\ude42"#.repeat(1024));
        assert_eq!(render(&long, &[&["length"]], true)?, br#"{"length":4096}"#);
        let short = format!(r#""{}""#, r#"\u0061"#.repeat(200));
        assert_eq!(render(&short, &[&["length"]], true)?, short.as_bytes());
        assert_eq!(
            render(&long, &[&["length"], &["other"]], true)?,
            long.as_bytes()
        );
        assert_eq!(render(&long, &[&["length"]], false)?, long.as_bytes());
        // Verify verbatim raw leaf spelling and escaped-key lookup via shared tape projector.
        let nested = r#"{"\u0061": { "n": 1e2 }, "drop": [1, 2]}"#;
        assert_eq!(render(nested, &[&["a"]], true)?, br#"{"a":{ "n": 1e2 }}"#);
        // Whole event root (`path = []`) copies validated raw bytes verbatim.
        let whole_raw = r#"{ "a": 1.0, "b": [1e2, -0] }"#;
        assert_eq!(render(whole_raw, &[&[]], true)?, whole_raw.as_bytes());
        // Empty plan (no expanded value/repeat paths) preserves the whole root
        // verbatim for both scalars and objects, matching `FrozenEventRoot::is_whole`.
        assert_eq!(render("42e0", &[], true)?, b"42e0");
        assert_eq!(render(whole_raw, &[], true)?, whole_raw.as_bytes());
        Ok(())
    }

    #[test]
    fn projects_indexed_arrays_whole_repeats_and_duplicate_keys_verbatim(
    ) -> Result<(), HandlerError> {
        use webui_protocol::HydrationReadRepeat;

        // 1. Indexed array padding + noncanonical whitespace/number spellings.
        let mut ir = WebUIProtocol::new(HashMap::new());
        ir.initial_state_strategy = webui_protocol::InitialStateStrategy::Components as i32;
        ir.components.insert(
            "x-card".to_string(),
            webui_protocol::ComponentData {
                has_client_template: true,
                hydration_mode: webui_protocol::StateProjectionMode::None as i32,
                ..Default::default()
            },
        );
        ir.hydration_reads.insert(
            "x-card".to_string(),
            HydrationReadPlan {
                roots: vec![HydrationReadRoot {
                    key: "msg".to_string(),
                    node: 0,
                    reaches_event: true,
                }],
                nodes: vec![HydrationReadNode {
                    values: vec![
                        HydrationReadPath {
                            path: vec![
                                HydrationReadField {
                                    key: "1".to_string(),
                                    array_index: Some(1),
                                },
                                HydrationReadField {
                                    key: "id".to_string(),
                                    array_index: None,
                                },
                            ],
                            truthy: false,
                        },
                        HydrationReadPath {
                            path: vec![HydrationReadField {
                                key: "3".to_string(),
                                array_index: Some(3),
                            }],
                            truthy: false,
                        },
                    ],
                    reads_event: true,
                    ..Default::default()
                }],
                has_lazy_edges: false,
            },
        );
        let proto = CompactProtocol::from_ir(&ir).unwrap();
        let reads = hydration_reads::select(
            &proto,
            ["x-card"].into_iter(),
            KeyView::Borrowed(&[]),
            false,
        )?
        .expect("indexed array selection");
        let mut out = Vec::new();
        let raw_arr = r#"[ { "drop": [1,2] } , { "id" : 1e2 , "unused" : "big" } , 99 , -0.0 , { "tail": 1 } ]"#;
        reads.write_single_event_root_raw("msg", raw_arr, &mut out)?;
        assert_eq!(out, br#"[null,{"id":1e2},null,-0.0,null]"#);

        // 2. Whole repeat collection preserves noncanonical whitespace/number spellings verbatim.
        let mut repeat_ir = WebUIProtocol::new(HashMap::new());
        repeat_ir.initial_state_strategy = webui_protocol::InitialStateStrategy::Components as i32;
        repeat_ir.components.insert(
            "x-card".to_string(),
            webui_protocol::ComponentData {
                has_client_template: true,
                hydration_mode: webui_protocol::StateProjectionMode::None as i32,
                ..Default::default()
            },
        );
        repeat_ir.hydration_reads.insert(
            "x-card".to_string(),
            HydrationReadPlan {
                roots: vec![HydrationReadRoot {
                    key: "msg".to_string(),
                    node: 0,
                    reaches_event: true,
                }],
                nodes: vec![
                    HydrationReadNode {
                        repeats: vec![HydrationReadRepeat {
                            collection: vec![HydrationReadField {
                                key: "rows".to_string(),
                                array_index: None,
                            }],
                            item: 1,
                        }],
                        reads_event: true,
                        ..Default::default()
                    },
                    HydrationReadNode {
                        reads_event: true,
                        ..Default::default()
                    },
                ],
                has_lazy_edges: false,
            },
        );
        let repeat_proto = CompactProtocol::from_ir(&repeat_ir).unwrap();
        let repeat_reads = hydration_reads::select(
            &repeat_proto,
            ["x-card"].into_iter(),
            KeyView::Borrowed(&[]),
            false,
        )?
        .expect("repeat selection");
        out.clear();
        let repeat_raw = r#"{ "rows" : [ { "n" : 1.0 } , { "n" : 2e3 } ] , "drop" : [1,2,3] }"#;
        repeat_reads.write_single_event_root_raw("msg", repeat_raw, &mut out)?;
        assert_eq!(out, br#"{"rows":[ { "n" : 1.0 } , { "n" : 2e3 } ]}"#);

        // 3. Duplicate-key replacement: last-key-wins and suppresses stale children from earlier occurrence.
        let dup_proto = protocol_with_event_paths(&[&["a", "x"], &["a", "y"]], false);
        let dup_reads = hydration_reads::select(
            &dup_proto,
            ["x-card"].into_iter(),
            KeyView::Borrowed(&[]),
            false,
        )?
        .expect("dup key selection");
        out.clear();
        let dup_raw = r#"{"a":{"x": 1.0, "y": 2e1}, "drop": 0, "a":{"y": -0.0, "z": 9}}"#;
        dup_reads.write_single_event_root_raw("msg", dup_raw, &mut out)?;
        assert_eq!(out, br#"{"a":{"y":-0.0}}"#);
        Ok(())
    }

    #[test]
    fn skips_large_discarded_siblings_and_expands_large_scope_graph() -> Result<(), HandlerError> {
        use webui_protocol::HydrationReadScope;

        // Large discarded sibling (both object member and oversized discarded key)
        // must project cleanly without allocating tape nodes for unselected subtrees.
        let proto = protocol_with_event_paths(&[&["id"]], false);
        let reads = hydration_reads::select(
            &proto,
            ["x-card"].into_iter(),
            KeyView::Borrowed(&[]),
            false,
        )?
        .expect("narrow id selection");
        let mut big = String::with_capacity(128 * 1024);
        big.push_str(r#"{"id": 42e0, ""#);
        for _ in 0..512 {
            big.push_str("unused_key_segment_");
        }
        big.push_str(r#"": 0, "unused": ["#);
        for i in 0..2_000 {
            if i > 0 {
                big.push(',');
            }
            big.push_str(r#"{"nested":[1,2,3,"payload"]}"#);
        }
        big.push_str("]}");
        let mut out = Vec::new();
        reads.write_single_event_root_raw("msg", &big, &mut out)?;
        assert_eq!(out, br#"{"id":42e0}"#);

        // Large scope graph (2,000 chained scopes + cycle back-edge) must expand
        // in O(N) via hashed visited tracking rather than scanning a Vec.
        let chain_len = 2_000u32;
        let mut nodes = Vec::with_capacity(chain_len as usize);
        for idx in 0..chain_len {
            let next = if idx + 1 < chain_len { idx + 1 } else { 0 };
            let values = if idx + 1 == chain_len {
                vec![HydrationReadPath {
                    path: vec![HydrationReadField {
                        key: "leaf".to_string(),
                        array_index: None,
                    }],
                    truthy: false,
                }]
            } else {
                Vec::new()
            };
            nodes.push(HydrationReadNode {
                values,
                scopes: vec![HydrationReadScope {
                    node: next,
                    lazy_fragment: String::new(),
                }],
                reads_event: idx + 1 == chain_len,
                ..Default::default()
            });
        }
        let mut ir = WebUIProtocol::new(HashMap::new());
        ir.initial_state_strategy = webui_protocol::InitialStateStrategy::Components as i32;
        ir.components.insert(
            "x-card".to_string(),
            webui_protocol::ComponentData {
                has_client_template: true,
                hydration_mode: webui_protocol::StateProjectionMode::None as i32,
                ..Default::default()
            },
        );
        ir.hydration_reads.insert(
            "x-card".to_string(),
            HydrationReadPlan {
                roots: vec![HydrationReadRoot {
                    key: "msg".to_string(),
                    node: 0,
                    reaches_event: true,
                }],
                nodes,
                has_lazy_edges: false,
            },
        );
        let scope_proto = CompactProtocol::from_ir(&ir).unwrap();
        let scope_reads = hydration_reads::select(
            &scope_proto,
            ["x-card"].into_iter(),
            KeyView::Borrowed(&[]),
            false,
        )?
        .expect("large scope selection");
        out.clear();
        scope_reads.write_single_event_root_raw("msg", r#"{"leaf": 7e1, "drop": 9}"#, &mut out)?;
        assert_eq!(out, br#"{"leaf":7e1}"#);
        Ok(())
    }
}
