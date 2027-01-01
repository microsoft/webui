// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Exhaustive Stateright state-machine model check driving the REAL
//! `webui_handler::StreamingSession` across all reachable interleavings of
//! in-order `resume` / `resume_current`, out-of-order DPU `advance` (defer),
//! reverse-order resolution, `update`, and invalid out-of-order calls.
//!
//! Proves on every reachable state:
//! - Emitted wire records carry strictly monotonic, gapless `recordSequence` (0..N).
//! - Exactly one terminal record (`kind == 4, target == 0`) is emitted iff `done == true`.
//! - Every `data-ws-style` inline style source is claimed at most once per response.
//! - Recoverable out-of-order host errors never poison the session or emit partial bytes.
//! - Rejected changes to a pinned locale do not affect inline or deferred output.

#![allow(clippy::disallowed_methods)]

use std::collections::HashSet;
use std::sync::Arc;

use serde_json::{json, Value};
use stateright::{Checker, Model, Property};
use webui_handler::plugin::webui::WebUIHydrationPlugin;
use webui_handler::{
    BoundaryInstanceId, BoundaryMode, PreparedLocalePack, Protocol, SessionOptions,
    StreamingSession, WebUIHandler,
};
use webui_parser::{ComponentRegistration, HtmlParser};
use webui_protocol::{ComponentData, CssStrategy, WebUIProtocol};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum HostOp {
    Resume {
        id: u32,
        updatable: bool,
        use_current: bool,
    },
    Advance,
    Update {
        id: u32,
    },
    /// Adversarial invalid call: resuming an unknown/wrong ID must fail without poisoning.
    InvalidResume {
        id: u32,
    },
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct TraceState {
    ops: Vec<HostOp>,
    pending_cursor: Option<u32>,
    shell_at_body_end: bool,
    deferred: Vec<u32>,
    committed_updatable: Vec<u32>,
    updates_sent: u8,
    invalids_tried: u8,
    done: bool,
    invariant_violation: Option<String>,
    saw_reverse_dpu: bool,
}

struct StreamingVmModel {
    protocol: Arc<Protocol>,
    locale: PreparedLocalePack,
    handler: Arc<WebUIHandler>,
}

fn build_streaming_protocol() -> Arc<Protocol> {
    let mut parser = HtmlParser::new();
    parser
        .component_registry_mut()
        .register_component(ComponentRegistration::new(
            "stream-card",
            "<div class=\"card\">{{label}}<b>{{@badge}}</b></div>",
            Some(".card { color: teal; }"),
            true,
        ))
        .expect("register stream-card");

    let entry = concat!(
        "<!doctype html><html><head></head><body>",
        r#"<boundary name="a"><fallback><p>loading A</p></fallback><stream-card label="{{a}}"></stream-card></boundary>"#,
        r#"<boundary name="b"><fallback><p>loading B</p></fallback><stream-card label="{{b}}"></stream-card></boundary>"#,
        "</body></html>",
    );
    parser.parse("index.html", entry).expect("parse entry");

    let mut proto = WebUIProtocol::new(parser.into_fragment_records());
    proto.assign_message_slots().expect("assign slots");
    proto.build_id = "stream-model".into();
    proto.css_strategy = CssStrategy::Style as i32;
    proto.components.insert(
        "stream-card".to_string(),
        ComponentData {
            css: ".card { color: teal; }".to_string(),
            uses_shadow_dom: true,
            ..Default::default()
        },
    );
    proto.populate_style_closures(&["index.html"]);
    Arc::new(Protocol::new(proto))
}

fn extract_boundary_records(html: &str) -> Result<Vec<(u64, u64, u64)>, String> {
    let marker = r#"<script type="application/json" data-webui-boundary>"#;
    let mut records = Vec::new();
    let mut rest = html;
    while let Some(pos) = rest.find(marker) {
        rest = &rest[pos + marker.len()..];
        let Some(end) = rest.find("</script>") else {
            return Err("unclosed boundary script tag".to_string());
        };
        let payload = &rest[..end];
        let parsed: Value =
            serde_json::from_str(payload).map_err(|e| format!("invalid boundary JSON: {e}"))?;
        let arr = parsed
            .as_array()
            .ok_or_else(|| "boundary record is not a 4-tuple array".to_string())?;
        if arr.len() != 4 {
            return Err(format!("expected 4-tuple record, got len {}", arr.len()));
        }
        let seq = arr[0].as_u64().ok_or("seq not u64")?;
        let kind = arr[1].as_u64().ok_or("kind not u64")?;
        let target = arr[2].as_u64().ok_or("target not u64")?;
        records.push((seq, kind, target));
        rest = &rest[end + "</script>".len()..];
    }
    Ok(records)
}

fn count_duplicate_ws_styles(html: &str) -> Option<String> {
    let mut seen = HashSet::new();
    let marker = "data-ws-style";
    let mut rest = html;
    while let Some(pos) = rest.find(marker) {
        let tag_start = rest[..pos].rfind('<').unwrap_or(0);
        let tag_end = rest[pos..].find('>').map_or(rest.len(), |e| pos + e);
        let tag = &rest[tag_start..tag_end];
        if let Some(res_pos) = tag.find("data-webui-resource=\"") {
            let after = &tag[res_pos + "data-webui-resource=\"".len()..];
            if let Some(q) = after.find('"') {
                let key = &after[..q];
                if !seen.insert(key.to_string()) {
                    return Some(format!("duplicate data-ws-style claim for resource {key}"));
                }
            }
        }
        rest = &rest[pos + marker.len()..];
    }
    None
}

impl StreamingVmModel {
    fn replay_html_only(&self, ops: &[HostOp]) -> Option<String> {
        let mut session = StreamingSession::new(
            Arc::clone(&self.handler),
            Arc::clone(&self.protocol),
            SessionOptions::new("index.html", "/").with_locale_pack(&self.locale),
        )
        .ok()?;
        let mut full_html = String::new();
        let start = session
            .start(json!({ "a": "init-a", "b": "init-b" }))
            .ok()?;
        full_html.push_str(&String::from_utf8_lossy(&start.bytes));
        for op in ops {
            match *op {
                HostOp::Resume {
                    id,
                    updatable,
                    use_current,
                } => {
                    let mode = if updatable {
                        BoundaryMode::Updatable
                    } else {
                        BoundaryMode::Final
                    };
                    let step = if use_current {
                        session
                            .resume_current(BoundaryInstanceId::from_raw(id), mode)
                            .ok()?
                    } else {
                        session
                            .resume(
                                BoundaryInstanceId::from_raw(id),
                                json!({ "a": format!("resumed-a-{id}"), "b": format!("resumed-b-{id}") }),
                                mode,
                            )
                            .ok()?
                    };
                    full_html.push_str(&String::from_utf8_lossy(&step.bytes));
                }
                HostOp::Advance => {
                    let step = session.advance().ok()?;
                    full_html.push_str(&String::from_utf8_lossy(&step.bytes));
                }
                HostOp::Update { id } => {
                    let patch = json!({ "a": "upd-a", "b": "upd-b" });
                    let bytes = session
                        .update(BoundaryInstanceId::from_raw(id), &patch)
                        .ok()?;
                    full_html.push_str(&String::from_utf8_lossy(&bytes));
                }
                HostOp::InvalidResume { .. } => {}
            }
        }
        Some(full_html)
    }

    fn replay(&self, ops: &[HostOp]) -> TraceState {
        let mut session = StreamingSession::new(
            Arc::clone(&self.handler),
            Arc::clone(&self.protocol),
            SessionOptions::new("index.html", "/").with_locale_pack(&self.locale),
        )
        .expect("create streaming session");

        let mut full_html = String::new();
        let start = match session.start(json!({ "a": "init-a", "b": "init-b" })) {
            Ok(step) => step,
            Err(err) => {
                return TraceState {
                    ops: ops.to_vec(),
                    pending_cursor: None,
                    shell_at_body_end: false,
                    deferred: Vec::new(),
                    committed_updatable: Vec::new(),
                    updates_sent: 0,
                    invalids_tried: 0,
                    done: false,
                    invariant_violation: Some(format!("start failed: {err}")),
                    saw_reverse_dpu: false,
                };
            }
        };
        full_html.push_str(&String::from_utf8_lossy(&start.bytes));

        let mut pending_cursor = start.boundary.map(|d| d.instance_id.raw());
        let mut shell_at_body_end = pending_cursor.is_none() && !start.done;
        let mut deferred: Vec<u32> = Vec::new();
        let mut committed_updatable: Vec<u32> = Vec::new();
        let mut updates_sent = 0u8;
        let mut invalids_tried = 0u8;
        let mut done = start.done;
        let mut violation: Option<String> = None;
        let mut saw_reverse_dpu = false;

        for op in ops {
            match *op {
                HostOp::Resume {
                    id,
                    updatable,
                    use_current,
                } => {
                    let mode = if updatable {
                        BoundaryMode::Updatable
                    } else {
                        BoundaryMode::Final
                    };
                    let was_deferred = deferred.contains(&id);
                    if was_deferred && deferred.first() != Some(&id) {
                        saw_reverse_dpu = true;
                    }
                    let change = json!({"a":"discard", "b":"discard", "$webui":{"i18n":null}});
                    if session
                        .resume(BoundaryInstanceId::from_raw(id), change, mode)
                        .is_ok()
                    {
                        violation = Some(format!("resume({id}) accepted a locale in state"));
                        break;
                    }
                    let res = if use_current {
                        session.resume_current(BoundaryInstanceId::from_raw(id), mode)
                    } else {
                        session.resume(
                            BoundaryInstanceId::from_raw(id),
                            json!({ "a": format!("resumed-a-{id}"), "b": format!("resumed-b-{id}") }),
                            mode,
                        )
                    };
                    match res {
                        Ok(step) => {
                            full_html.push_str(&String::from_utf8_lossy(&step.bytes));
                            if pending_cursor == Some(id) {
                                pending_cursor = step.boundary.map(|d| d.instance_id.raw());
                            }
                            deferred.retain(|&d| d != id);
                            if updatable {
                                committed_updatable.push(id);
                            }
                            done = step.done;
                        }
                        Err(err) => {
                            violation = Some(format!("valid resume({id}) failed: {err}"));
                            break;
                        }
                    }
                }
                HostOp::Advance => {
                    let was_pending = pending_cursor;
                    match session.advance() {
                        Ok(step) => {
                            full_html.push_str(&String::from_utf8_lossy(&step.bytes));
                            if let Some(id) = was_pending {
                                deferred.push(id);
                            }
                            pending_cursor = step.boundary.map(|d| d.instance_id.raw());
                            done = step.done;
                            if pending_cursor.is_none() && !done {
                                shell_at_body_end = true;
                            }
                        }
                        Err(err) => {
                            violation = Some(format!("valid advance() failed: {err}"));
                            break;
                        }
                    }
                }
                HostOp::Update { id } => {
                    let change = json!({"$webui":{"i18n":null}});
                    if session
                        .update(BoundaryInstanceId::from_raw(id), &change)
                        .is_ok()
                    {
                        violation = Some(format!("update({id}) accepted a locale in state"));
                        break;
                    }
                    let patch = json!({ "a": "upd-a", "b": "upd-b" });
                    match session.update(BoundaryInstanceId::from_raw(id), &patch) {
                        Ok(bytes) => {
                            full_html.push_str(&String::from_utf8_lossy(&bytes));
                            updates_sent += 1;
                        }
                        Err(err) => {
                            violation = Some(format!("valid update({id}) failed: {err}"));
                            break;
                        }
                    }
                }
                HostOp::InvalidResume { id } => {
                    let res = session.resume(
                        BoundaryInstanceId::from_raw(id),
                        json!({}),
                        BoundaryMode::Final,
                    );
                    if res.is_ok() {
                        violation = Some(format!("invalid resume({id}) unexpectedly succeeded"));
                        break;
                    }
                    invalids_tried += 1;
                }
            }
        }

        // Verify that rejected InvalidResume calls had zero side effects on subsequent
        // emitted bytes by comparing against an identical trace with InvalidResume omitted.
        if violation.is_none() && done && full_html.matches("<b>Fixed</b>").count() != 2 {
            violation = Some("the pinned label was not rendered in both boundaries".into());
        }
        if violation.is_none() {
            let clean_ops: Vec<HostOp> = ops
                .iter()
                .cloned()
                .filter(|op| !matches!(op, HostOp::InvalidResume { .. }))
                .collect();
            let clean_html = self.replay_html_only(&clean_ops);
            if clean_html.as_deref() != Some(full_html.as_str()) {
                violation =
                    Some("a rejected call altered subsequent emitted streaming HTML".to_string());
            }
        }

        // Verify wire invariants on the accumulated HTML emitted so far.
        if violation.is_none() {
            match extract_boundary_records(&full_html) {
                Ok(records) => {
                    let mut terminals = 0usize;
                    for (idx, &(seq, kind, target)) in records.iter().enumerate() {
                        if seq != idx as u64 {
                            violation = Some(format!(
                                "non-monotonic/gapped recordSequence: expected {idx}, got {seq}"
                            ));
                            break;
                        }
                        if terminals > 0 {
                            violation = Some("emitted record after terminal".to_string());
                            break;
                        }
                        if kind == 4 {
                            if target != 0 {
                                violation = Some(format!("terminal target != 0: {target}"));
                                break;
                            }
                            terminals += 1;
                        }
                    }
                    if violation.is_none() {
                        if done && terminals != 1 {
                            violation =
                                Some(format!("done=true but terminal record count={terminals}"));
                        } else if !done && terminals != 0 {
                            violation =
                                Some(format!("done=false but terminal record count={terminals}"));
                        }
                    }
                }
                Err(err) => violation = Some(err),
            }
        }
        if violation.is_none() {
            violation = count_duplicate_ws_styles(&full_html);
        }

        TraceState {
            ops: ops.to_vec(),
            pending_cursor,
            shell_at_body_end,
            deferred,
            committed_updatable,
            updates_sent,
            invalids_tried,
            done,
            invariant_violation: violation,
            saw_reverse_dpu,
        }
    }
}

impl Model for StreamingVmModel {
    type State = TraceState;
    type Action = HostOp;

    fn init_states(&self) -> Vec<Self::State> {
        vec![self.replay(&[])]
    }

    fn actions(&self, state: &Self::State, actions: &mut Vec<Self::Action>) {
        if state.done || state.invariant_violation.is_some() {
            return;
        }
        if let Some(id) = state.pending_cursor {
            // Either resume in-order (Final or Updatable, with new state or resume_current)
            actions.push(HostOp::Resume {
                id,
                updatable: false,
                use_current: false,
            });
            actions.push(HostOp::Resume {
                id,
                updatable: true,
                use_current: false,
            });
            actions.push(HostOp::Resume {
                id,
                updatable: false,
                use_current: true,
            });
            // Or defer out-of-order via advance()
            actions.push(HostOp::Advance);
        } else if !state.shell_at_body_end {
            // After an in-order commit, advance() flushes the shell to the next boundary or body_end.
            actions.push(HostOp::Advance);
        } else if state.deferred.is_empty() {
            // At body_end with all deferred occurrences resolved: final advance() writes terminal.
            actions.push(HostOp::Advance);
        } else {
            // At body_end with parked deferred boundaries: resolve in ANY order (including B -> A!).
            for &id in &state.deferred {
                actions.push(HostOp::Resume {
                    id,
                    updatable: false,
                    use_current: false,
                });
                actions.push(HostOp::Resume {
                    id,
                    updatable: true,
                    use_current: true,
                });
            }
        }

        // Send at most 1 state update on any committed updatable occurrence to keep BFS bounded.
        if state.updates_sent < 1 {
            for &id in &state.committed_updatable {
                actions.push(HostOp::Update { id });
            }
        }

        // Inject at most 1 invalid out-of-order resume to prove non-poisoning recovery.
        if state.invalids_tried < 1 {
            actions.push(HostOp::InvalidResume { id: 99 });
        }
    }

    fn next_state(&self, last_state: &Self::State, action: Self::Action) -> Option<Self::State> {
        let mut next_ops = last_state.ops.clone();
        next_ops.push(action);
        Some(self.replay(&next_ops))
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::<Self>::always("streaming wire & session invariants hold", |_, s| {
                s.invariant_violation.is_none()
            }),
            Property::<Self>::sometimes(
                "can finish via reverse out-of-order DPU (B before A)",
                |_, s| s.done && s.saw_reverse_dpu,
            ),
            Property::<Self>::sometimes(
                "can finish with update after non-poisoning invalid call",
                |_, s| s.done && s.updates_sent >= 1 && s.invalids_tried >= 1,
            ),
        ]
    }
}

#[test]
fn stateright_exhaustively_verifies_streaming_vm_and_dpu_interleavings() {
    let protocol = build_streaming_protocol();
    let locale = protocol
        .prepare_locale_pack(r#"{"id":"stream-model","locale":"en","messages":["Fixed"]}"#)
        .expect("prepare immutable locale");
    let model = StreamingVmModel {
        protocol,
        locale,
        handler: Arc::new(WebUIHandler::with_plugin(|| {
            Box::new(WebUIHydrationPlugin::new())
        })),
    };
    let checker = model.checker().spawn_bfs().join();
    checker.assert_properties();
    assert!(
        checker.unique_state_count() >= 50,
        "expected exhaustive exploration of >= 50 distinct streaming VM states, explored {}",
        checker.unique_state_count()
    );
}
