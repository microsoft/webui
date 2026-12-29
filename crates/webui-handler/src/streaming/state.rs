// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Request-local state shared by the continuation VM and wire serializer.

#[cfg(feature = "serde-json")]
use crate::hydration_reads::SnapshotInput;
#[cfg(feature = "serde-json")]
use serde_json::{Map, Value};
use std::collections::HashMap;
use webui_protocol::WebUIProtocol;

use super::root::{ComponentHostOrigin, PendingStreamingRoot};
#[cfg(feature = "serde-json")]
use super::state_ref::ChangedStateKeys;
use super::state_ref::RangeStateHistory;
use super::streaming_boundary_error;
use crate::{route_handler, HandlerError, Result, WebUIProcessContext};

/// Capture buffers for one boundary or generated component span.
///
/// Boundary capture lives directly on [`StreamingRenderState`]. Open spans own
/// one of these records so nested spans never leak roots into an earlier
/// checkpoint. Buffers are swapped into the serializer and recycled after the
/// record commits.
pub(crate) struct RecordCapture {
    pub(super) tags: Vec<u32>,
    pub(super) walk_roots: Vec<(u32, Option<Box<str>>)>,
    pub(super) seen: Vec<u8>,
    pub(super) needs_expansion: bool,
    pub(super) inline_style_sources: Vec<u8>,
}

impl RecordCapture {
    pub(crate) fn new(component_count: usize) -> Self {
        Self {
            tags: Vec::new(),
            walk_roots: Vec::new(),
            seen: vec![0; component_count.div_ceil(8)],
            needs_expansion: false,
            inline_style_sources: Vec::new(),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.tags.clear();
        self.walk_roots.clear();
        self.seen.fill(0);
        self.needs_expansion = false;
        self.inline_style_sources.clear();
    }
}

pub(crate) struct StreamingRenderState<'data, 'progress> {
    pub(super) component_reachability: &'data route_handler::ComponentReachabilityIndex,
    pub(super) pending_root: Option<PendingStreamingRoot<'data>>,
    pub(super) template_tag_scratch: Vec<&'data str>,
    pub(super) css_href_scratch: Vec<&'data str>,
    pub(super) style_spec_scratch: Vec<&'data str>,
    pub(super) progress: &'progress mut StreamingProgress,
}

impl std::ops::Deref for StreamingRenderState<'_, '_> {
    type Target = StreamingProgress;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.progress
    }
}

impl std::ops::DerefMut for StreamingRenderState<'_, '_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.progress
    }
}

pub(super) struct StateUpdatePlan {
    pub(super) requires_full_state: bool,
    pub(super) key_ids: Vec<u32>,
    pub(super) read_resources: Vec<u32>,
}

/// Owned state retained between calls by borrowed and host-owned sessions.
pub(crate) struct StreamingProgress {
    pub(crate) check_root_openings: bool,
    pub(super) one_shot: bool,
    pub(super) head_marker_emitted: bool,
    pub(super) active_boundary: Option<u32>,
    pub(super) current_span: Option<u32>,
    pub(super) pending_span_host: Option<u32>,
    pub(super) generated_root_ready: bool,
    pub(super) next_record_sequence: usize,
    pub(super) state_revision: usize,
    pub(super) range_state: RangeStateHistory,
    pub(super) bootstrap_sent: bool,
    pub(super) body_inject_emitted: bool,
    pub(super) body_ended: bool,
    pub(super) style_inventory_bits: Vec<u8>,
    pub(super) style_inventory_hex: String,
    pub(super) template_inventory: Vec<u8>,
    pub(super) style_resource_inventory: Vec<u8>,
    pub(super) client_style_inventory_bits: Vec<u8>,
    style_source_scope: bool,
    pub(super) emitted_style_sources: Vec<u8>,
    pub(super) inline_style_sources: Vec<u8>,
    pub(super) checkpoint_tags: Vec<u32>,
    pub(super) checkpoint_walk_roots: Vec<(u32, Option<Box<str>>)>,
    pub(super) checkpoint_seen: Vec<u8>,
    pub(super) checkpoint_needs_expansion: bool,
    pub(super) state_key_ids: Vec<u32>,
    pub(super) reachability_stack: Vec<u32>,
    pub(super) update_plans: Vec<Option<StateUpdatePlan>>,
}

impl StreamingProgress {
    /// Allocate request-local bitsets for indexed components and style resources.
    pub(crate) fn new(
        component_count: usize,
        style_resource_count: usize,
        check_root_openings: bool,
    ) -> Self {
        let inventory_bytes = component_count.div_ceil(8);
        let style_inventory_bytes = style_resource_count.div_ceil(8);
        Self {
            check_root_openings,
            one_shot: false,
            head_marker_emitted: false,
            active_boundary: None,
            current_span: None,
            pending_span_host: None,
            generated_root_ready: false,
            next_record_sequence: 0,
            state_revision: 0,
            range_state: RangeStateHistory::default(),
            bootstrap_sent: false,
            body_inject_emitted: false,
            body_ended: false,
            style_inventory_bits: Vec::new(),
            style_inventory_hex: String::new(),
            template_inventory: vec![0; inventory_bytes],
            style_resource_inventory: vec![0; style_inventory_bytes],
            client_style_inventory_bits: Vec::new(),
            style_source_scope: true,
            emitted_style_sources: Vec::new(),
            inline_style_sources: Vec::new(),
            checkpoint_tags: Vec::new(),
            checkpoint_walk_roots: Vec::new(),
            checkpoint_seen: vec![0; inventory_bytes],
            checkpoint_needs_expansion: false,
            state_key_ids: Vec::new(),
            reachability_stack: Vec::new(),
            update_plans: Vec::new(),
        }
    }

    #[inline]
    pub(crate) fn restore_style_source_scope(&mut self, previous: bool) {
        self.style_source_scope = previous;
    }

    pub(crate) fn swap_capture(&mut self, capture: &mut RecordCapture) {
        std::mem::swap(&mut self.checkpoint_tags, &mut capture.tags);
        std::mem::swap(&mut self.checkpoint_walk_roots, &mut capture.walk_roots);
        std::mem::swap(&mut self.checkpoint_seen, &mut capture.seen);
        std::mem::swap(
            &mut self.checkpoint_needs_expansion,
            &mut capture.needs_expansion,
        );
        std::mem::swap(
            &mut self.inline_style_sources,
            &mut capture.inline_style_sources,
        );
    }

    #[inline]
    #[must_use]
    pub(crate) fn enter_style_source_scope(&mut self, origin: ComponentHostOrigin) -> bool {
        let previous = self.style_source_scope;
        self.style_source_scope &= origin.allows_inline_style_sources();
        previous
    }

    #[inline]
    #[must_use]
    pub(crate) fn suppress_active_inline_style_sources(&mut self) -> bool {
        if self.style_source_scope
            && (self.active_boundary.is_some() || self.current_span.is_some())
        {
            self.style_source_scope = false;
            return true;
        }
        false
    }

    #[inline]
    #[must_use]
    pub(crate) fn style_source_scope(&self) -> bool {
        self.style_source_scope
    }

    #[inline]
    pub(crate) fn record_inline_style_source(
        &mut self,
        resource: &str,
        resource_index: &HashMap<String, u32>,
        ineligible: &[u8],
    ) -> bool {
        if (self.active_boundary.is_none() && self.current_span.is_none())
            || !self.style_source_scope
        {
            return false;
        }
        let Some(&index) = resource_index.get(resource) else {
            return false;
        };
        self.record_inline_style_source_index(index, ineligible)
    }

    #[cfg(feature = "serde-json")]
    #[inline]
    pub(crate) fn has_active_boundary(&self) -> bool {
        self.active_boundary.is_some()
    }

    #[cfg(feature = "serde-json")]
    #[inline]
    pub(crate) fn current_span_id(&self) -> Option<u32> {
        self.current_span
    }

    pub(crate) fn record_inline_style_source_index(
        &mut self,
        index: u32,
        ineligible: &[u8],
    ) -> bool {
        if (self.active_boundary.is_none() && self.current_span.is_none())
            || !self.style_source_scope
        {
            return false;
        }
        if route_handler::has_component(ineligible, index) {
            return false;
        }
        if self.bootstrap_sent
            && route_handler::has_component(&self.style_resource_inventory, index)
        {
            return false;
        }
        if route_handler::has_component(&self.emitted_style_sources, index) {
            return false;
        }
        route_handler::set_component(&mut self.emitted_style_sources, index);
        route_handler::set_component(&mut self.inline_style_sources, index);
        true
    }
}

impl<'data, 'progress> StreamingRenderState<'data, 'progress> {
    #[inline]
    pub(crate) fn new(
        progress: &'progress mut StreamingProgress,
        component_reachability: &'data route_handler::ComponentReachabilityIndex,
    ) -> Self {
        Self {
            component_reachability,
            pending_root: None,
            template_tag_scratch: Vec::new(),
            css_href_scratch: Vec::new(),
            style_spec_scratch: Vec::new(),
            progress,
        }
    }

    #[cfg(feature = "serde-json")]
    #[inline]
    pub(crate) fn component_name(&self, index: u32) -> Option<&'data str> {
        self.component_reachability.name(index)
    }
}

pub(super) fn require_streaming_head_start(
    context: &WebUIProcessContext<'_, '_, '_>,
    before: &'static str,
) -> Result<()> {
    if context
        .streaming
        .as_ref()
        .is_some_and(|streaming| streaming.head_marker_emitted)
    {
        Ok(())
    } else {
        Err(HandlerError::MissingStreamingHeadStart { before })
    }
}

pub(super) fn increment_streaming_record_sequence(
    signal: &str,
    streaming: &mut StreamingRenderState<'_, '_>,
) -> Result<()> {
    streaming.next_record_sequence =
        streaming
            .next_record_sequence
            .checked_add(1)
            .ok_or_else(|| {
                streaming_boundary_error(signal, "record sequence overflowed the platform limit")
            })?;
    Ok(())
}

#[cfg(feature = "serde-json")]
impl SnapshotInput<'_> {
    fn overlay(self, target: &mut Map<String, Value>, key: &str) -> bool {
        let slot = match target.get_mut(key) {
            Some(slot) if slot == self.value() => return false,
            Some(slot) => slot,
            None => target.entry(key).or_insert(Value::Null),
        };
        self.store(slot);
        true
    }
}

#[cfg(feature = "serde-json")]
#[inline]
fn overlay_whole_key(
    target: &mut Map<String, Value>,
    key: &str,
    value: SnapshotInput<'_>,
    changed_keys: &mut ChangedStateKeys,
) -> bool {
    if value.overlay(target, key) {
        changed_keys.record(key);
        return true;
    }
    false
}

#[cfg(feature = "serde-json")]
#[inline]
fn overlay_event_root(
    target: &mut Map<String, Value>,
    root: &crate::hydration_reads::FrozenEventRoot,
    value: SnapshotInput<'_>,
    changed_keys: &mut ChangedStateKeys,
) -> bool {
    let key = root.key.as_ref();
    if root.is_whole() {
        return overlay_whole_key(target, key, value, changed_keys);
    }
    if !target
        .get(key)
        .is_some_and(|frozen| root.unchanged(value.value(), frozen))
    {
        target.insert(key.to_owned(), root.snapshot(value));
        changed_keys.record(key);
        return true;
    }
    false
}

#[cfg(feature = "serde-json")]
#[inline]
fn overlay_selected_entry(
    target: &mut Map<String, Value>,
    key: &str,
    value: SnapshotInput<'_>,
    plan: &super::vm::ContinuationStatePlan,
    changed_keys: &mut ChangedStateKeys,
) -> bool {
    if plan.contains_key(key) {
        return overlay_whole_key(target, key, value, changed_keys);
    }
    let Some(root) = plan.find_event(key) else {
        return false;
    };
    overlay_event_root(target, root, value, changed_keys)
}

/// Merge the caller's state for this step into the retained continuation
/// snapshot.
///
/// Merging is *patch*, not replace: a key the caller omits keeps the value the
/// snapshot already holds, and no key is ever removed. Only the projected
/// surface is considered, so state a continuation never reads is not retained.
///
/// A value that is already identical is left alone, so a host resuming with the
/// same surface every step copies nothing — the comparison walks the shared
/// shape and stops at the first difference, while a copy would allocate a fresh
/// tree for data the snapshot already holds. Keys that do change reuse their
/// existing entry, letting [`serde_json::Value::clone_from`] reuse the previous
/// value's buffers.
#[cfg(feature = "serde-json")]
pub(super) fn overlay_selected_state(
    target: &mut Map<String, Value>,
    mut input: SnapshotInput<'_>,
    plan: &super::vm::ContinuationStatePlan,
    changed_keys: &mut ChangedStateKeys,
) -> bool {
    let Some(source_len) = input.value().as_object().map(Map::len) else {
        return false;
    };
    if source_len == 0 || plan.total_key_count() == 0 {
        return false;
    }
    if !crate::serde_json_preserves_order() && plan.prefer_incoming_scan_for_json(source_len) {
        let mut changed = false;
        match input {
            SnapshotInput::Borrowed(Value::Object(source)) => {
                for (key, value) in source {
                    if overlay_selected_entry(
                        target,
                        key,
                        SnapshotInput::Borrowed(value),
                        plan,
                        changed_keys,
                    ) {
                        changed = true;
                    }
                }
            }
            SnapshotInput::Owned(Value::Object(source)) => {
                for (key, value) in source {
                    if overlay_selected_entry(
                        target,
                        key,
                        SnapshotInput::Owned(value),
                        plan,
                        changed_keys,
                    ) {
                        changed = true;
                    }
                }
            }
            _ => {}
        }
        return changed;
    }
    let mut changed = false;
    for key in &plan.keys {
        if let Some(value) = input.reborrow().child(key.as_ref()) {
            if overlay_whole_key(target, key, value, changed_keys) {
                changed = true;
            }
        }
    }
    for root in &plan.events {
        if let Some(value) = input.reborrow().child(root.key.as_ref()) {
            if overlay_event_root(target, root, value, changed_keys) {
                changed = true;
            }
        }
    }
    changed
}

/// Merge every top-level key of the caller's state into the retained snapshot.
///
/// Same patch semantics as [`overlay_selected_state`]: omitted keys keep their
/// snapshot value, nothing is removed, and an unchanged subtree is neither
/// copied nor reallocated.
#[cfg(feature = "serde-json")]
pub(crate) fn overlay_full_state(
    frozen: &mut serde_json::Value,
    state: &serde_json::Value,
    changed_keys: &mut ChangedStateKeys,
) -> bool {
    let serde_json::Value::Object(source) = state else {
        return false;
    };
    let mut changed = false;
    if !frozen.is_object() {
        *frozen = serde_json::Value::Object(serde_json::Map::new());
        changed_keys.mark_all();
        changed = true;
    }
    let serde_json::Value::Object(target) = frozen else {
        return changed;
    };
    for (key, value) in source {
        match target.get_mut(key) {
            Some(slot) => {
                if slot != value {
                    slot.clone_from(value);
                    changed_keys.record(key);
                    changed = true;
                }
            }
            None => {
                target.insert(key.clone(), value.clone());
                changed_keys.record(key);
                changed = true;
            }
        }
    }
    changed
}

/// Move every top-level caller-owned value into the continuation snapshot.
#[cfg(feature = "serde-json")]
pub(crate) fn overlay_full_state_owned(
    frozen: &mut serde_json::Value,
    state: serde_json::Value,
    changed_keys: &mut ChangedStateKeys,
) -> bool {
    let serde_json::Value::Object(source) = state else {
        return false;
    };
    if !frozen.is_object() {
        *frozen = serde_json::Value::Object(serde_json::Map::new());
        changed_keys.mark_all();
    }
    let serde_json::Value::Object(target) = frozen else {
        return false;
    };
    let mut changed = false;
    for (key, value) in source {
        match target.get_mut(&key) {
            Some(slot) => {
                if slot != &value {
                    *slot = value;
                    changed_keys.record(&key);
                    changed = true;
                }
            }
            None => {
                changed_keys.record(&key);
                target.insert(key, value);
                changed = true;
            }
        }
    }
    changed
}

pub(crate) fn increment_state_revision(progress: &mut StreamingProgress) -> Result<()> {
    progress.state_revision = progress
        .state_revision
        .checked_add(1)
        .ok_or_else(state_revision_overflow_error)?;
    Ok(())
}

#[cold]
#[inline(never)]
fn state_revision_overflow_error() -> HandlerError {
    HandlerError::Invariant("streaming state revision overflowed the platform limit".to_string())
}

pub(crate) fn protocol_fragment<'a>(
    protocol: &'a WebUIProtocol,
    id: &str,
) -> Result<&'a webui_protocol::FragmentList> {
    protocol
        .fragments
        .get(id)
        .ok_or_else(|| HandlerError::MissingFragment(id.to_string()))
}
