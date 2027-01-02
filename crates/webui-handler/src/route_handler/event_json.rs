// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

// Serialize a validated partial-navigation response directly into one JSON
// buffer, borrowing whole leaves verbatim and delegating narrow event-argument
// roots to the shared `hydration_reads::shape` walker over `JsonTape`.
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
        // Whole event root (`path = []`) copies validated raw bytes verbatim
        // without parsing into a `JsonTape`.
        let whole_raw = r#"{ "a": 1.0, "b": [1e2, -0] }"#;
        assert_eq!(render(whole_raw, &[&[]], true)?, whole_raw.as_bytes());
        Ok(())
    }
}
