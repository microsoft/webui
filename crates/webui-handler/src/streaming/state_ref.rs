// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Range-record state deduplication (`stateRef` / `stateDelta`) planning.
//!
//! Tracks the exact top-level keys retained in the browser coordinator's
//! `lastRangeState` across consecutive range records (checkpoints and spans)
//! along with per-key mutations since the previous range record. Emits strict
//! backward references whenever unchanged keys can be inherited cleanly
//! without leaking partial narrow shapes or stale values.

use webui_protocol::CompactProtocol;
use webui_state::{StateKind, StateObjectRef, StateRef};

use crate::hydration_reads::ReadSelection;
use crate::route_handler::ComponentReachabilityIndex;
use crate::STATE_INJECT_KEY;

/// Maximum individual changed keys tracked before falling back to full-dirty.
#[cfg(any(feature = "serde-json", feature = "streaming-tape"))]
const MAX_TRACKED_CHANGED_KEYS: usize = 32;

/// Minimum byte savings required before reusing a non-subset prior whole-key
/// record (which retains unrequested prior keys in browser `lastRangeState`).
const NON_SUBSET_MIN_SAVED_BYTES: usize = 256;

/// Bounded per-key dirty tracker for top-level mutations between range records.
#[derive(Default)]
pub(crate) struct ChangedStateKeys {
    all: bool,
    keys: Vec<Box<str>>,
}

impl ChangedStateKeys {
    pub(crate) fn clear(&mut self) {
        self.all = false;
        self.keys.clear();
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        !self.all && self.keys.is_empty()
    }

    #[inline]
    pub(crate) fn is_all(&self) -> bool {
        self.all
    }

    #[inline]
    pub(crate) fn mark_all(&mut self) {
        self.all = true;
        self.keys.clear();
    }

    #[cfg(any(feature = "serde-json", feature = "streaming-tape"))]
    #[inline]
    pub(crate) fn record(&mut self, key: &str) {
        if self.all {
            return;
        }
        if self.keys.iter().any(|existing| existing.as_ref() == key) {
            return;
        }
        if self.keys.len() >= MAX_TRACKED_CHANGED_KEYS {
            self.mark_all();
            return;
        }
        self.keys.push(Box::from(key));
    }

    #[inline]
    pub(crate) fn contains(&self, key: &str) -> bool {
        self.all || self.keys.iter().any(|existing| existing.as_ref() == key)
    }

    pub(crate) fn sort_keys(&mut self) {
        if self.keys.len() > 1 {
            crate::small_sort::sort(&mut self.keys);
        }
    }

    pub(crate) fn keys(&self) -> &[Box<str>] {
        &self.keys
    }
}

/// Reusable state history for the immediately preceding range record.
///
/// Invariant: when `full` is `true`, `whole_keys`, `narrow_keys`, and
/// `narrow_tags` are empty. Otherwise `whole_keys` and `narrow_keys` are
/// sorted, deduplicated, and strictly disjoint interned key IDs matching the
/// exact browser `lastRangeState` object.
#[derive(Default)]
pub(crate) struct RangeStateHistory {
    pub(super) record_sequence: Option<usize>,
    pub(super) full: bool,
    pub(super) whole_keys: Vec<u32>,
    pub(super) narrow_keys: Vec<u32>,
    pub(super) narrow_tags: Vec<u32>,
    pub(crate) changed_keys: ChangedStateKeys,
    pub(super) delta_key_ids: Vec<u32>,
    pub(super) retained_key_ids: Vec<u32>,
    pub(super) cur_narrow_tags: Vec<u32>,
    pub(super) cur_narrow_keys: Vec<u32>,
    pub(super) next_whole_keys: Vec<u32>,
}

/// Read-only inputs describing the range record being serialized.
pub(super) struct RangeStateInput<'a> {
    pub(super) protocol: &'a CompactProtocol,
    pub(super) reachability: &'a ComponentReachabilityIndex,
    pub(super) state: StateRef<'a>,
    pub(super) checkpoint_tags: &'a [u32],
    pub(super) state_key_ids: &'a [u32],
    pub(super) requires_full_state: bool,
}

#[derive(Clone, Copy)]
pub(super) enum StateRefDelta {
    Empty,
    KeyIds,
    ChangedKeyNames,
    FullExceptRetained,
    KeyIdsAndReads,
}

#[derive(Clone, Copy)]
pub(super) struct PlannedStateRef {
    pub(super) record_sequence: usize,
    pub(super) delta: StateRefDelta,
    pub(super) result_full: bool,
    pub(super) keep_whole_keys: bool,
}

/// Plan whether the current range record can reference the immediately
/// preceding range record via `stateRef` + `stateDelta`.
///
/// Mutates `hydration_reads` in place to strip narrow keys whose exact shape is
/// already present and unchanged in the prior record.
pub(super) fn plan_range_state_ref(
    history: &mut RangeStateHistory,
    input: &RangeStateInput<'_>,
    hydration_reads: &mut Option<ReadSelection<'_>>,
) -> Option<PlannedStateRef> {
    history.delta_key_ids.clear();
    history.retained_key_ids.clear();
    history.next_whole_keys.clear();
    let narrow_interned = collect_current_narrow_meta(history, input, hydration_reads.as_ref());

    let sequence = history.record_sequence?;
    let state_obj = input.state.as_object()?;
    if state_obj.is_empty() || history.changed_keys.is_all() {
        return None;
    }
    if !history.full && history.whole_keys.is_empty() && history.narrow_keys.is_empty() {
        return None;
    }

    if input.requires_full_state {
        return plan_to_full(history, input, state_obj, sequence);
    }
    if !narrow_interned {
        return None;
    }
    if history.full {
        return plan_from_full_to_projected(
            history,
            input,
            state_obj,
            sequence,
            hydration_reads.is_some(),
        );
    }
    plan_projected_to_projected(history, input, state_obj, sequence, hydration_reads)
}

/// Record the committed browser range state after writing the record.
///
/// An empty non-referenced range record (`{}`) leaves the prior non-empty
/// snapshot intact so later records (notably out-of-order deferred patches
/// emitted after empty enclosing shell spans) can still reuse unchanged keys
/// via `stateRef`.
pub(super) fn commit_range_state(
    history: &mut RangeStateHistory,
    record_sequence: usize,
    input: &RangeStateInput<'_>,
    planned: Option<PlannedStateRef>,
    has_narrow_state: bool,
) {
    history.delta_key_ids.clear();
    history.retained_key_ids.clear();

    let has_present_narrow = has_narrow_state
        && input.state.as_object().is_some_and(|obj| {
            history.cur_narrow_keys.iter().any(|&id| {
                input
                    .reachability
                    .hydration_key(id)
                    .is_some_and(|k| k != STATE_INJECT_KEY && obj.contains_key(k))
            })
        });

    if planned.is_none() && !has_present_narrow {
        let emitted_any = input.state.as_object().is_some_and(|obj| {
            if input.requires_full_state {
                let mut found = false;
                obj.for_each_entry(&mut |k, _| {
                    if !found && k != STATE_INJECT_KEY {
                        found = true;
                    }
                });
                found
            } else {
                input.state_key_ids.iter().any(|&id| {
                    input
                        .reachability
                        .hydration_key(id)
                        .is_some_and(|k| k != STATE_INJECT_KEY && obj.contains_key(k))
                })
            }
        });
        if !emitted_any {
            return;
        }
    }

    history.record_sequence = Some(record_sequence);
    history.changed_keys.clear();

    match planned {
        Some(plan) if plan.result_full => {
            history.full = true;
            history.whole_keys.clear();
            history.narrow_keys.clear();
            history.narrow_tags.clear();
        }
        Some(plan) => {
            history.full = false;
            if !plan.keep_whole_keys {
                std::mem::swap(&mut history.whole_keys, &mut history.next_whole_keys);
            }
            history.next_whole_keys.clear();
            history.narrow_keys.clear();
            history.narrow_tags.clear();
            if has_narrow_state {
                record_present_narrow_keys(history, input);
            }
        }
        None => {
            history.full = input.requires_full_state;
            history.whole_keys.clear();
            history.narrow_keys.clear();
            history.narrow_tags.clear();
            if !input.requires_full_state {
                history.whole_keys.extend_from_slice(input.state_key_ids);
                if has_narrow_state {
                    record_present_narrow_keys(history, input);
                }
            }
        }
    }
}

/// Retain only narrow hydration-read root keys that actually exist in `input.state`
/// (component-local prop names absent from the root state object are never emitted
/// in the record JSON and therefore cannot leak into later `stateRef` consumers).
fn record_present_narrow_keys(history: &mut RangeStateHistory, input: &RangeStateInput<'_>) {
    let Some(obj) = input.state.as_object() else {
        return;
    };
    for &id in &history.cur_narrow_keys {
        if input
            .reachability
            .hydration_key(id)
            .is_some_and(|key| key != STATE_INJECT_KEY && obj.contains_key(key))
        {
            history.narrow_keys.push(id);
        }
    }
    if !history.narrow_keys.is_empty() {
        history
            .narrow_tags
            .extend_from_slice(&history.cur_narrow_tags);
    }
}

fn collect_current_narrow_meta(
    history: &mut RangeStateHistory,
    input: &RangeStateInput<'_>,
    reads: Option<&ReadSelection<'_>>,
) -> bool {
    history.cur_narrow_keys.clear();
    history.cur_narrow_tags.clear();
    let Some(reads) = reads else {
        return true;
    };
    for key in reads.root_keys() {
        let Some(id) = input.reachability.state_key_id(key) else {
            history.cur_narrow_keys.clear();
            return false;
        };
        history.cur_narrow_keys.push(id);
    }
    crate::small_sort::sort(&mut history.cur_narrow_keys);
    history.cur_narrow_keys.dedup();

    for &tag_id in input.checkpoint_tags {
        let Some(name) = input.reachability.name(tag_id) else {
            continue;
        };
        let relevant = match input.protocol.client_fragment(name) {
            Some(frag) => {
                frag.entry
                    || input
                        .protocol
                        .component_id(input.protocol.str(frag.owner))
                        .and_then(|cid| input.protocol.hydration_read_plan(cid))
                        .is_some()
            }
            None => input
                .protocol
                .component_id(name)
                .and_then(|cid| input.protocol.hydration_read_plan(cid))
                .is_some(),
        };
        if relevant {
            history.cur_narrow_tags.push(tag_id);
        }
    }
    crate::small_sort::sort(&mut history.cur_narrow_tags);
    history.cur_narrow_tags.dedup();
    true
}

fn plan_to_full(
    history: &mut RangeStateHistory,
    input: &RangeStateInput<'_>,
    state_obj: StateObjectRef<'_>,
    sequence: usize,
) -> Option<PlannedStateRef> {
    if history.full {
        if history.changed_keys.is_empty() {
            return Some(PlannedStateRef {
                record_sequence: sequence,
                delta: StateRefDelta::Empty,
                result_full: true,
                keep_whole_keys: false,
            });
        }
        let mut has_unchanged = false;
        state_obj.for_each_entry(&mut |key, _| {
            if !has_unchanged && key != STATE_INJECT_KEY && !history.changed_keys.contains(key) {
                has_unchanged = true;
            }
        });
        if !has_unchanged {
            return None;
        }
        history.changed_keys.sort_keys();
        return Some(PlannedStateRef {
            record_sequence: sequence,
            delta: StateRefDelta::ChangedKeyNames,
            result_full: true,
            keep_whole_keys: false,
        });
    }

    // Prior record was projected (whole + optional narrow). Inherit every
    // unchanged whole key present in `state_obj`; emit everything else whole
    // (which overwrites any prior partial narrow keys and dirty whole keys).
    for &id in &history.whole_keys {
        let Some(key) = input.reachability.hydration_key(id) else {
            continue;
        };
        if key != STATE_INJECT_KEY
            && !history.changed_keys.contains(key)
            && state_obj.contains_key(key)
        {
            history.retained_key_ids.push(id);
        }
    }
    if history.retained_key_ids.is_empty() {
        return None;
    }
    Some(PlannedStateRef {
        record_sequence: sequence,
        delta: StateRefDelta::FullExceptRetained,
        result_full: true,
        keep_whole_keys: false,
    })
}

fn plan_from_full_to_projected(
    history: &mut RangeStateHistory,
    input: &RangeStateInput<'_>,
    state_obj: StateObjectRef<'_>,
    sequence: usize,
    has_narrow_state: bool,
) -> Option<PlannedStateRef> {
    if has_narrow_state {
        return None;
    }
    // Every key that changed since the previous full record must be covered by
    // `state_key_ids` so `lastRangeState` never retains a stale value.
    for changed in history.changed_keys.keys() {
        let id = input.reachability.state_key_id(changed.as_ref())?;
        if input.state_key_ids.binary_search(&id).is_err() {
            return None;
        }
    }

    let mut saved_bytes = 0usize;
    let mut extra_bytes: Option<usize> = Some(0);
    state_obj.for_each_entry(&mut |key, value| {
        if key == STATE_INJECT_KEY || extra_bytes.is_none() {
            return;
        }
        let in_current = input
            .reachability
            .state_key_id(key)
            .is_some_and(|id| input.state_key_ids.binary_search(&id).is_ok());
        if in_current {
            if !history.changed_keys.contains(key) {
                saved_bytes =
                    saved_bytes.saturating_add(estimate_saved_entry_bytes(state_obj, key, value));
            }
        } else {
            extra_bytes = extra_bytes.and_then(|acc| {
                bound_extra_entry_bytes(state_obj, key, value).map(|b| acc.saturating_add(b))
            });
        }
    });
    let extra_bytes = extra_bytes?;
    if saved_bytes < NON_SUBSET_MIN_SAVED_BYTES || saved_bytes < extra_bytes {
        return None;
    }

    for &id in input.state_key_ids {
        if let Some(key) = input.reachability.hydration_key(id) {
            if history.changed_keys.contains(key) {
                history.delta_key_ids.push(id);
            }
        }
    }
    let delta = if history.delta_key_ids.is_empty() {
        StateRefDelta::Empty
    } else {
        StateRefDelta::KeyIds
    };
    Some(PlannedStateRef {
        record_sequence: sequence,
        delta,
        result_full: true,
        keep_whole_keys: false,
    })
}

fn plan_projected_to_projected(
    history: &mut RangeStateHistory,
    input: &RangeStateInput<'_>,
    state_obj: StateObjectRef<'_>,
    sequence: usize,
    hydration_reads: &mut Option<ReadSelection<'_>>,
) -> Option<PlannedStateRef> {
    // Fast path: identical projected whole-key set with no narrow keys and no
    // dirty mutations since the prior record — short-circuit on the first key
    // present in `state_obj` without merging or copying `whole_keys`.
    if history.changed_keys.is_empty()
        && history.narrow_keys.is_empty()
        && history.cur_narrow_keys.is_empty()
        && history.whole_keys.as_slice() == input.state_key_ids
    {
        let has_reused = history.whole_keys.iter().any(|&id| {
            input
                .reachability
                .hydration_key(id)
                .is_some_and(|key| state_obj.contains_key(key))
        });
        return has_reused.then_some(PlannedStateRef {
            record_sequence: sequence,
            delta: StateRefDelta::Empty,
            result_full: false,
            keep_whole_keys: true,
        });
    }

    // Never leak an unrequested partial narrow key from the prior record.
    for &nk in &history.narrow_keys {
        if input.state_key_ids.binary_search(&nk).is_err()
            && history.cur_narrow_keys.binary_search(&nk).is_err()
        {
            return None;
        }
    }

    let (reused_whole_count, saved_bytes, extra_bytes, has_extra_whole) =
        partition_whole_keys(history, input, state_obj)?;

    // Check which narrow keys from `hydration_reads` are already present with
    // the exact same shape and unchanged value in the prior record.
    let mut reused_narrow_count = 0usize;
    let mut remaining_narrow_count = 0usize;
    for &nk in &history.cur_narrow_keys {
        let key = input.reachability.hydration_key(nk)?;
        if can_reuse_narrow_key(history, input, nk, key) {
            if state_obj.contains_key(key) {
                reused_narrow_count += 1;
            }
        } else {
            remaining_narrow_count += 1;
        }
    }

    if reused_whole_count == 0 && reused_narrow_count == 0 {
        return None;
    }
    if has_extra_whole && (saved_bytes < NON_SUBSET_MIN_SAVED_BYTES || saved_bytes < extra_bytes) {
        return None;
    }

    // Strip reused narrow keys from `hydration_reads` now that the reference is
    // committed; remaining narrow keys overwrite prior partial keys cleanly.
    if let Some(reads) = hydration_reads.as_mut() {
        if reused_narrow_count > 0 {
            let prev_narrow = &history.narrow_keys;
            let prev_tags = &history.narrow_tags;
            let cur_tags = &history.cur_narrow_tags;
            let changed = &history.changed_keys;
            reads.retain_roots(|key| {
                let Some(nk) = input.reachability.state_key_id(key) else {
                    return true;
                };
                !(prev_narrow.binary_search(&nk).is_ok()
                    && !changed.contains(key)
                    && narrow_shape_matches(
                        input.protocol,
                        input.reachability,
                        prev_tags,
                        cur_tags,
                        key,
                    ))
            });
        }
    }

    let has_narrow_delta =
        remaining_narrow_count > 0 && hydration_reads.as_ref().is_some_and(|r| !r.is_empty());
    let delta = match (history.delta_key_ids.is_empty(), has_narrow_delta) {
        (true, false) => StateRefDelta::Empty,
        (false, false) => StateRefDelta::KeyIds,
        (_, true) => StateRefDelta::KeyIdsAndReads,
    };

    Some(PlannedStateRef {
        record_sequence: sequence,
        delta,
        result_full: false,
        keep_whole_keys: false,
    })
}

/// Partition `history.whole_keys` and `input.state_key_ids` in one sorted merge.
///
/// Populates `history.delta_key_ids` (whole keys to emit in `stateDelta`) and
/// `history.next_whole_keys` (`history.whole_keys ∪ input.state_key_ids`).
/// Returns `None` if an extra prior whole key is dirty or overlaps `cur_narrow_keys`.
fn partition_whole_keys(
    history: &mut RangeStateHistory,
    input: &RangeStateInput<'_>,
    state_obj: StateObjectRef<'_>,
) -> Option<(usize, usize, usize, bool)> {
    let prev = &history.whole_keys;
    let cur = input.state_key_ids;
    let mut pi = 0usize;
    let mut ci = 0usize;
    let mut reused_present = 0usize;
    let mut extra_bytes = 0usize;
    let mut has_extra = false;

    while pi < prev.len() || ci < cur.len() {
        let take_prev = pi < prev.len() && (ci == cur.len() || prev[pi] < cur[ci]);
        let take_cur = ci < cur.len() && (pi == prev.len() || cur[ci] < prev[pi]);
        if take_prev {
            let id = prev[pi];
            pi += 1;
            let key = input.reachability.hydration_key(id)?;
            // Do not retain an unrequested prior key that changed or became narrow.
            if history.changed_keys.contains(key)
                || history.cur_narrow_keys.binary_search(&id).is_ok()
            {
                return None;
            }
            history.next_whole_keys.push(id);
            if let Some(value) = state_obj.get(key) {
                has_extra = true;
                let bounded = bound_extra_entry_bytes(state_obj, key, value)?;
                extra_bytes = extra_bytes.saturating_add(bounded);
            }
        } else if take_cur {
            let id = cur[ci];
            ci += 1;
            history.delta_key_ids.push(id);
            history.next_whole_keys.push(id);
        } else {
            let id = cur[ci];
            pi += 1;
            ci += 1;
            history.next_whole_keys.push(id);
            let key = input.reachability.hydration_key(id)?;
            if history.changed_keys.contains(key) {
                history.delta_key_ids.push(id);
            } else if state_obj.contains_key(key) {
                reused_present += 1;
            }
        }
    }

    // Only price shared (saved) keys when non-subset extra keys exist and need
    // the cost gate; exact-subset reuse skips value traversal completely.
    let saved_bytes = if has_extra && reused_present > 0 {
        estimate_shared_whole_saved_bytes(
            history,
            input,
            state_obj,
            extra_bytes.max(NON_SUBSET_MIN_SAVED_BYTES),
        )
    } else {
        0
    };

    Some((reused_present, saved_bytes, extra_bytes, has_extra))
}

/// Sum lower-bound saved bytes across unchanged shared whole keys (`prev ∩ cur`),
/// stopping early once `target_bytes` is met.
fn estimate_shared_whole_saved_bytes(
    history: &RangeStateHistory,
    input: &RangeStateInput<'_>,
    state_obj: StateObjectRef<'_>,
    target_bytes: usize,
) -> usize {
    let prev = &history.whole_keys;
    let cur = input.state_key_ids;
    let mut pi = 0usize;
    let mut ci = 0usize;
    let mut saved_bytes = 0usize;

    while pi < prev.len() && ci < cur.len() {
        match prev[pi].cmp(&cur[ci]) {
            std::cmp::Ordering::Less => pi += 1,
            std::cmp::Ordering::Greater => ci += 1,
            std::cmp::Ordering::Equal => {
                let id = cur[ci];
                pi += 1;
                ci += 1;
                let Some(key) = input.reachability.hydration_key(id) else {
                    continue;
                };
                if history.changed_keys.contains(key) {
                    continue;
                }
                if let Some(value) = state_obj.get(key) {
                    saved_bytes = saved_bytes
                        .saturating_add(estimate_saved_entry_bytes(state_obj, key, value));
                    if saved_bytes >= target_bytes {
                        break;
                    }
                }
            }
        }
    }
    saved_bytes
}

fn can_reuse_narrow_key(
    history: &RangeStateHistory,
    input: &RangeStateInput<'_>,
    key_id: u32,
    key: &str,
) -> bool {
    history.narrow_keys.binary_search(&key_id).is_ok()
        && !history.changed_keys.contains(key)
        && narrow_shape_matches(
            input.protocol,
            input.reachability,
            &history.narrow_tags,
            &history.cur_narrow_tags,
            key,
        )
}

/// Prove that `prev_tags` and `cur_tags` select the exact same narrow read
/// shape for `key`, with zero heap allocations.
fn narrow_shape_matches(
    protocol: &CompactProtocol,
    reachability: &ComponentReachabilityIndex,
    prev_tags: &[u32],
    cur_tags: &[u32],
    key: &str,
) -> bool {
    if prev_tags == cur_tags {
        return true;
    }
    let Some(lazy_prev) =
        owners_reading_key_subset(protocol, reachability, prev_tags, cur_tags, key)
    else {
        return false;
    };
    let Some(lazy_cur) =
        owners_reading_key_subset(protocol, reachability, cur_tags, prev_tags, key)
    else {
        return false;
    };
    !(lazy_prev || lazy_cur)
        || active_lazy_entries_match(protocol, reachability, prev_tags, cur_tags)
}

fn owner_for_tag<'a>(
    protocol: &'a CompactProtocol,
    reachability: &'a ComponentReachabilityIndex,
    tag_id: u32,
) -> Option<&'a str> {
    let name = reachability.name(tag_id)?;
    Some(
        protocol
            .client_fragment(name)
            .map_or(name, |frag| protocol.str(frag.owner)),
    )
}

/// Returns `Some(has_lazy_edges)` if every owner in `lhs_tags` reading `key`
/// also appears in `rhs_tags`, or `None` if an owner is missing.
fn owners_reading_key_subset(
    protocol: &CompactProtocol,
    reachability: &ComponentReachabilityIndex,
    lhs_tags: &[u32],
    rhs_tags: &[u32],
    key: &str,
) -> Option<bool> {
    let mut needs_lazy = false;
    for &tag_id in lhs_tags {
        let Some(owner) = owner_for_tag(protocol, reachability, tag_id) else {
            continue;
        };
        let Some(plan) = protocol
            .component_id(owner)
            .and_then(|cid| protocol.hydration_read_plan(cid))
        else {
            continue;
        };
        if !protocol
            .hydration_reads
            .plan_roots(plan)
            .iter()
            .any(|root| protocol.str(root.key) == key)
        {
            continue;
        }
        needs_lazy |= plan.has_lazy_edges;
        let in_rhs = rhs_tags
            .iter()
            .any(|&other_id| owner_for_tag(protocol, reachability, other_id) == Some(owner));
        if !in_rhs {
            return None;
        }
    }
    Some(needs_lazy)
}

fn active_lazy_entries_match(
    protocol: &CompactProtocol,
    reachability: &ComponentReachabilityIndex,
    prev_tags: &[u32],
    cur_tags: &[u32],
) -> bool {
    let is_lazy = |tag_id: u32| {
        reachability
            .name(tag_id)
            .and_then(|name| protocol.client_fragment(name))
            .is_some_and(|frag| frag.entry)
    };
    prev_tags
        .iter()
        .copied()
        .filter(|&id| is_lazy(id))
        .eq(cur_tags.iter().copied().filter(|&id| is_lazy(id)))
}

/// Lower-bound JSON byte size for a shared (saved) root entry.
///
/// Exact in O(1) on `JsonTape`; on `serde_json::Value` / `StateObject`, counts
/// only actually visited nodes without extrapolation so savings are never
/// overestimated.
fn estimate_saved_entry_bytes(obj: StateObjectRef<'_>, key: &str, value: StateRef<'_>) -> usize {
    let overhead = key.len().saturating_add(4);
    if let Some(raw) = obj.get_raw_json(key) {
        return overhead.saturating_add(raw.len());
    }
    overhead.saturating_add(walk_value_bytes(value, 4_096, false).unwrap_or(0))
}

/// Conservative upper-bound JSON byte size for an unrequested retained root entry.
///
/// Exact in O(1) on `JsonTape`. On `serde_json::Value` / `StateObject`, walks
/// every array element and object member completely up to a bounded node budget
/// (no prefix sampling); returns `None` when the traversal exceeds the budget so
/// callers fall back conservatively to emitting a fresh projection.
fn bound_extra_entry_bytes(
    obj: StateObjectRef<'_>,
    key: &str,
    value: StateRef<'_>,
) -> Option<usize> {
    let overhead = key.len().saturating_add(4);
    if let Some(raw) = obj.get_raw_json(key) {
        return Some(overhead.saturating_add(raw.len()));
    }
    walk_value_bytes(value, 1_024, true).map(|bytes| overhead.saturating_add(bytes))
}

#[cold]
#[inline(never)]
fn walk_value_bytes(
    root: StateRef<'_>,
    max_visits: usize,
    require_complete: bool,
) -> Option<usize> {
    let mut total = 0usize;
    let mut visits = 0usize;
    let mut stack: Vec<StateRef<'_>> = Vec::with_capacity(16);
    stack.push(root);

    while let Some(value) = stack.pop() {
        visits += 1;
        if visits > max_visits {
            return if require_complete { None } else { Some(total) };
        }
        match value.kind() {
            StateKind::Null => total = total.saturating_add(4),
            StateKind::Bool(b) => total = total.saturating_add(if b { 4 } else { 5 }),
            StateKind::Int(_) | StateKind::Uint(_) | StateKind::Float(_) => {
                // Conservative upper bound for `require_complete`, conservative
                // lower bound (1 digit) for saved-bytes estimation.
                total = total.saturating_add(if require_complete { 24 } else { 1 });
            }
            StateKind::Str(text) => {
                total = total.saturating_add(text.len().saturating_add(2));
            }
            StateKind::Array(arr) => {
                let len = arr.len();
                total = total.saturating_add(2usize.saturating_add(len.saturating_sub(1)));
                let remaining = max_visits.saturating_sub(visits.saturating_add(stack.len()));
                if require_complete {
                    if len > remaining {
                        return None;
                    }
                    for item in arr.iter() {
                        stack.push(item);
                    }
                } else {
                    for item in arr.iter().take(remaining) {
                        stack.push(item);
                    }
                }
            }
            StateKind::Object(map) => {
                let len = map.len();
                total = total.saturating_add(2usize.saturating_add(len.saturating_sub(1)));
                let remaining = max_visits.saturating_sub(visits.saturating_add(stack.len()));
                if require_complete && len > remaining {
                    return None;
                }
                let limit = if require_complete {
                    len
                } else {
                    len.min(remaining)
                };
                push_object_entries(map, limit, &mut total, &mut stack);
            }
        }
    }
    Some(total)
}

fn push_object_entries<'a>(
    map: StateObjectRef<'a>,
    limit: usize,
    total: &mut usize,
    stack: &mut Vec<StateRef<'a>>,
) {
    #[cfg(feature = "serde-json")]
    if let Some(json_map) = map.as_json_map() {
        for (k, v) in json_map.iter().take(limit) {
            *total = total.saturating_add(k.len().saturating_add(3));
            stack.push(StateRef::from_json_value(v));
        }
        return;
    }
    for index in 0..limit {
        if let Some((k, v)) = map.entry_at(index) {
            *total = total.saturating_add(k.len().saturating_add(3));
            stack.push(v);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn walk_value_bytes_bounds_queued_work_for_wide_arrays_objects_and_siblings() {
        // Wide 100,000-element saved array must stay bounded by `max_visits` without
        // queueing all 100,000 child refs, and still return a valid positive lower bound.
        let wide_arr = Value::Array(vec![json!(1); 100_000]);
        let saved_arr = walk_value_bytes(StateRef::from_json_value(&wide_arr), 256, false);
        assert!(saved_arr.is_some_and(|bytes| bytes >= 100_000));

        // Wide 2,000-key saved object must stay O(limit) and bounded.
        let wide_obj = Value::Object((0..2_000).map(|i| (format!("k{i:04}"), json!(i))).collect());
        let saved_obj = walk_value_bytes(StateRef::from_json_value(&wide_obj), 256, false);
        assert!(saved_obj.is_some_and(|bytes| bytes >= 2_000));

        // Sibling arrays whose combined pending children exceed `max_visits` (even
        // though each individual array is smaller than `max_visits`) must fail closed.
        let siblings = Value::Array((0..20).map(|_| Value::Array(vec![json!(1); 100])).collect());
        assert_eq!(
            walk_value_bytes(StateRef::from_json_value(&siblings), 1_024, true),
            None
        );

        // Small complete extra value fits inside the budget and returns an upper bound.
        let small = json!({"a": [1, 2, "ok"]});
        assert!(walk_value_bytes(StateRef::from_json_value(&small), 1_024, true).is_some());
    }

    #[test]
    fn projected_to_projected_unchanged_key_set_fast_path_preserves_history() {
        let mut protocol = webui_protocol::WebUIProtocol::default();
        protocol.components.insert(
            "x-card".to_string(),
            webui_protocol::ComponentData {
                hydration_keys: vec!["items".to_string()],
                ..Default::default()
            },
        );
        let handler = crate::Protocol::new(protocol);
        let reachability = handler.component_reachability();
        let items_id = reachability.state_key_id("items").expect("interned key");
        let state_val = json!({ "items": [1, 2, 3], "other": "ignored" });
        let state_ref = StateRef::from_json_value(&state_val);
        let state_obj = state_ref.as_object().expect("object");

        let mut history = RangeStateHistory::default();
        history.record_sequence = Some(1);
        history.whole_keys.push(items_id);

        let key_ids = [items_id];
        let input = RangeStateInput {
            protocol: handler.protocol(),
            reachability,
            state: state_ref,
            checkpoint_tags: &[],
            state_key_ids: &key_ids,
            requires_full_state: false,
        };
        let mut reads = None;
        let plan = plan_projected_to_projected(&mut history, &input, state_obj, 1, &mut reads)
            .expect("unchanged exact-key-set fast path should plan a delta ref");
        assert!(plan.keep_whole_keys);
        assert!(matches!(plan.delta, StateRefDelta::Empty));
        assert!(!plan.result_full);

        // Committing the planned checkpoint must preserve `whole_keys` across consecutive boundaries.
        commit_range_state(&mut history, 2, &input, Some(plan), false);
        assert_eq!(history.whole_keys.as_slice(), &[items_id]);
        assert_eq!(history.record_sequence, Some(2));
        assert!(!history.full);

        // Once a key mutates, the fast path must not claim an Empty delta.
        history.changed_keys.record("items");
        let dirty_plan =
            plan_projected_to_projected(&mut history, &input, state_obj, 2, &mut reads);
        assert!(
            dirty_plan.is_none() || !dirty_plan.as_ref().is_some_and(|p| p.keep_whole_keys),
            "mutated key must bypass the unchanged fast path"
        );
    }
}
