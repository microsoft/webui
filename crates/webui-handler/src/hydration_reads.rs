// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#[cfg(feature = "serde-json")]
mod owned;
mod shape;

#[cfg(feature = "serde-json")]
pub(crate) use owned::project_owned_paths;

use std::collections::HashSet;

#[cfg(feature = "serde-json")]
use serde_json::{Map, Value};
use webui_protocol::compact::{CompactReadField, CompactReadPlan, CompactReadScope};
use webui_protocol::CompactProtocol;
#[cfg(feature = "streaming-tape")]
use webui_state::{OwnedObject, OwnedValue, StateKind, StateRef};

use crate::{HandlerError, KeyView, Result, STATE_INJECT_KEY};

pub(crate) fn compact_string_length(byte_len: usize) -> bool {
    // A small string can cost less than a one-field object in both a parked
    // serde_json snapshot and the browser heap. Don't trade one for the other.
    byte_len >= 1024
}

/// Owned field segment stored in `'static` [`FrozenEventRoot`] continuations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OwnedReadField {
    pub(crate) key: Box<str>,
    pub(crate) array_index: Option<u32>,
}

/// Read-path view abstraction unifying borrowed compact field slices and owned
/// frozen field slices.
#[cfg(any(feature = "serde-json", feature = "streaming-tape"))]
pub(crate) trait ReadFieldView {
    fn key<'a>(&'a self, protocol: Option<&'a CompactProtocol>) -> &'a str;
    fn array_index(&self) -> Option<u32>;
}

#[cfg(any(feature = "serde-json", feature = "streaming-tape"))]
impl ReadFieldView for OwnedReadField {
    #[inline]
    fn key<'a>(&'a self, _protocol: Option<&'a CompactProtocol>) -> &'a str {
        &self.key
    }
    #[inline]
    fn array_index(&self) -> Option<u32> {
        self.array_index
    }
}

#[cfg(any(feature = "serde-json", feature = "streaming-tape"))]
impl ReadFieldView for CompactReadField {
    #[inline]
    fn key<'a>(&'a self, protocol: Option<&'a CompactProtocol>) -> &'a str {
        protocol.map_or("", |p| p.str(self.key))
    }
    #[inline]
    fn array_index(&self) -> Option<u32> {
        self.array_index_opt()
    }
}

#[derive(Clone, Copy)]
struct Selector<'a> {
    plan: &'a CompactReadPlan,
    node: u32,
}

pub(crate) struct ReadSelection<'a> {
    pub(crate) protocol: &'a CompactProtocol,
    // Sorted by root key name; avoids BTreeMap<&str, Vec<Selector>> monomorphization bloat.
    roots: Vec<(&'a str, Vec<Selector<'a>>)>,
    active_lazy: Option<HashSet<&'a str>>,
}

// A continuation doesn't need a second copy of the lexical repeat graph.
// Collections, conditions and other SSR inputs already retain whole roots.
// Only independent event arguments add field paths; scope edges (including
// closed lazy regions) keep the same input and never expand a repeat callsite.
#[cfg_attr(
    not(any(feature = "serde-json", feature = "streaming-tape")),
    allow(dead_code)
)]
pub(crate) struct FrozenEventRoot {
    pub(crate) key: Box<str>,
    paths: Box<[Box<[OwnedReadField]>]>,
    compact_lengths: bool,
}

fn event_paths<'a>(
    protocol: &'a CompactProtocol,
    selectors: &[Selector<'a>],
    active_lazy: Option<&HashSet<&str>>,
    mut compact_lengths: bool,
) -> Result<EventPaths<'a>> {
    let hr = &protocol.hydration_reads;
    let mut paths: Vec<&'a [CompactReadField]> = Vec::new();
    let mut pending = Vec::new();
    let mut seen = HashSet::new();
    for &Selector { plan, node } in selectors {
        let plan_nodes = hr.plan_nodes(plan);
        pending.push(node);
        seen.clear();
        while let Some(id) = pending.pop() {
            if !seen.insert(id) {
                continue;
            }
            let node = plan_nodes.get(id as usize).ok_or_else(invalid_plan)?;
            for path in hr
                .node_values(node)
                .iter()
                .map(|p| hr.path_fields(p))
                .chain(
                    hr.node_repeats(node)
                        .iter()
                        .map(|edge| hr.repeat_fields(edge)),
                )
            {
                if path.is_empty() {
                    return Ok(EventPaths {
                        paths: Vec::new(),
                        compact_lengths: false,
                    });
                }
                paths.push(path);
            }
            pending.extend(
                hr.node_scopes(node)
                    .iter()
                    .filter(|edge| scope_is_active(protocol, edge, active_lazy))
                    .map(|edge| edge.node),
            );
        }
    }
    crate::small_sort::sort_by(&mut paths, |a, b| {
        a.iter()
            .map(|f| protocol.str(f.key))
            .cmp(b.iter().map(|f| protocol.str(f.key)))
    });
    paths.dedup_by(|candidate, prefix| {
        let covered = candidate.len() >= prefix.len()
            && candidate
                .iter()
                .zip(prefix.iter())
                .all(|(a, b)| a.key == b.key && a.array_index == b.array_index);
        if covered
            && candidate.len() > prefix.len()
            && prefix
                .last()
                .is_some_and(|f| protocol.str(f.key) == "length")
        {
            compact_lengths = false;
        }
        covered
    });
    Ok(EventPaths {
        paths,
        compact_lengths,
    })
}

pub(crate) struct EventPaths<'a> {
    pub(crate) paths: Vec<&'a [CompactReadField]>,
    pub(crate) compact_lengths: bool,
}

impl FrozenEventRoot {
    #[cfg(any(feature = "serde-json", feature = "streaming-tape"))]
    pub(crate) fn is_whole(&self) -> bool {
        self.paths.is_empty()
    }

    #[cfg(feature = "serde-json")]
    pub(crate) fn snapshot(&self, input: SnapshotInput<'_>) -> Value {
        snapshot_paths(None, &self.paths, input, self.compact_lengths)
    }

    #[cfg(feature = "serde-json")]
    pub(crate) fn unchanged(&self, input: &Value, frozen: &Value) -> bool {
        if self.is_whole() {
            return input == frozen;
        }
        self.paths.iter().enumerate().all(|(index, path)| {
            path_matches(
                None,
                input,
                frozen,
                path,
                self.compact_lengths && sole_length_path(None, &self.paths, index),
            )
        })
    }

    #[cfg(feature = "streaming-tape")]
    pub(crate) fn unchanged_state_ref(&self, input: StateRef<'_>, frozen: StateRef<'_>) -> bool {
        if self.is_whole() {
            return input.value_equals(frozen);
        }
        self.paths.iter().enumerate().all(|(index, path)| {
            path_matches_state_ref(
                None,
                input,
                frozen,
                path,
                self.compact_lengths && sole_length_path(None, &self.paths, index),
            )
        })
    }

    #[cfg(feature = "streaming-tape")]
    pub(crate) fn snapshot_state_ref_owned(&self, input: StateRef<'_>) -> OwnedValue {
        if self.is_whole() {
            return input.to_owned_value();
        }
        let mut projected = OwnedValue::Null;
        for (index, path) in self.paths.iter().enumerate() {
            copy_state_ref_path_owned(
                None,
                input,
                path,
                &mut projected,
                self.compact_lengths && sole_length_path(None, &self.paths, index),
            );
        }
        projected
    }

    #[cfg(all(feature = "streaming-tape", feature = "serde-json"))]
    pub(crate) fn snapshot_state_ref(&self, input: StateRef<'_>) -> Value {
        self.snapshot_state_ref_owned(input).to_serde_value()
    }
}

#[cfg(feature = "serde-json")]
pub(crate) fn snapshot_paths<F: ReadFieldView, P: AsRef<[F]>>(
    protocol: Option<&CompactProtocol>,
    paths: &[P],
    mut input: SnapshotInput<'_>,
    compact_lengths: bool,
) -> Value {
    if let SnapshotInput::Owned(value) = input {
        project_owned_paths(protocol, value, paths, compact_lengths);
        return value.take();
    }
    let mut projected = Value::Null;
    if paths.is_empty() {
        input.store(&mut projected);
    } else {
        for (index, path) in paths.iter().enumerate() {
            input.reborrow().copy_path(
                protocol,
                path.as_ref(),
                &mut projected,
                compact_lengths && sole_length_path(protocol, paths, index),
            );
        }
    }
    projected
}

// Canonical paths are sorted and prefix-free. A length leaf is exclusive
// exactly when neither neighbor reads the same parent.
#[cfg(any(feature = "serde-json", feature = "streaming-tape"))]
fn sole_length_path<F: ReadFieldView, P: AsRef<[F]>>(
    protocol: Option<&CompactProtocol>,
    paths: &[P],
    index: usize,
) -> bool {
    let Some((last, parent)) = paths[index].as_ref().split_last() else {
        return false;
    };
    let same_parent = |other: &[F]| {
        other.len() >= parent.len()
            && other.iter().zip(parent.iter()).all(|(a, b)| {
                a.key(protocol) == b.key(protocol) && a.array_index() == b.array_index()
            })
    };
    last.key(protocol) == "length"
        && (index == 0 || !same_parent(paths[index - 1].as_ref()))
        && paths
            .get(index + 1)
            .is_none_or(|next| !same_parent(next.as_ref()))
}

#[cfg(feature = "serde-json")]
fn string_length_shape(len: usize) -> Value {
    let mut fields = Map::with_capacity(1);
    fields.insert("length".into(), Value::from(len));
    Value::Object(fields)
}

#[cfg(feature = "streaming-tape")]
fn owned_string_length_shape(len: usize) -> OwnedValue {
    let mut fields = OwnedObject::with_capacity(1);
    fields.insert("length", OwnedValue::from(len));
    OwnedValue::Object(fields)
}

impl<'a> ReadSelection<'a> {
    #[inline]
    fn get_root(&self, key: &str) -> Option<&[Selector<'a>]> {
        self.roots
            .binary_search_by(|(k, _)| k.cmp(&key))
            .ok()
            .map(|idx| self.roots[idx].1.as_slice())
    }

    pub(crate) fn can_compact_strings(&self, key: &str) -> bool {
        // A closed lazy body may later read the actual string, not its length.
        self.get_root(key)
            .is_some_and(|selectors| selectors.iter().all(|s| !s.plan.has_lazy_edges))
    }

    pub(crate) fn contains(&self, key: &str) -> bool {
        self.roots.binary_search_by(|(k, _)| k.cmp(&key)).is_ok()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    pub(crate) fn root_keys(&self) -> impl Iterator<Item = &'a str> + '_ {
        self.roots.iter().map(|&(k, _)| k)
    }

    pub(crate) fn retain_roots(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.roots.retain(|&(key, _)| keep(key));
    }

    fn prepare_paths(&self, key: &str, selectors: &[Selector<'a>]) -> Result<EventPaths<'a>> {
        event_paths(
            self.protocol,
            selectors,
            self.active_lazy.as_ref(),
            self.can_compact_strings(key),
        )
    }

    #[cfg(feature = "serde-json")]
    pub(crate) fn take_present(
        &self,
        source: &mut Map<String, Value>,
        projected: &mut Map<String, Value>,
    ) -> Result<()> {
        if source.is_empty() {
            return Ok(());
        }
        for &(key, ref selectors) in &self.roots {
            if let Some((key, mut value)) = source.remove_entry(key) {
                let reads = self.prepare_paths(&key, selectors)?;
                projected.insert(
                    key,
                    snapshot_paths(
                        Some(self.protocol),
                        &reads.paths,
                        SnapshotInput::Owned(&mut value),
                        reads.compact_lengths,
                    ),
                );
            }
        }
        Ok(())
    }

    pub(crate) fn into_frozen(self) -> Result<Box<[FrozenEventRoot]>> {
        self.roots
            .iter()
            .map(|&(key, ref selectors)| {
                let reads = self.prepare_paths(key, selectors)?;
                Ok(FrozenEventRoot {
                    key: key.into(),
                    paths: reads
                        .paths
                        .into_iter()
                        .map(|path| {
                            path.iter()
                                .map(|f| OwnedReadField {
                                    key: self.protocol.str(f.key).into(),
                                    array_index: f.array_index_opt(),
                                })
                                .collect::<Box<[_]>>()
                        })
                        .collect(),
                    compact_lengths: reads.compact_lengths,
                })
            })
            .collect()
    }
}

#[cfg(feature = "serde-json")]
pub(crate) enum SnapshotInput<'a> {
    Borrowed(&'a Value),
    Owned(&'a mut Value),
}

#[cfg(feature = "serde-json")]
impl SnapshotInput<'_> {
    pub(crate) fn value(&self) -> &Value {
        match self {
            Self::Borrowed(value) => value,
            Self::Owned(value) => value,
        }
    }

    pub(crate) fn reborrow(&mut self) -> SnapshotInput<'_> {
        match self {
            Self::Borrowed(value) => SnapshotInput::Borrowed(value),
            Self::Owned(value) => SnapshotInput::Owned(value),
        }
    }

    pub(crate) fn child(self, index: impl serde_json::value::Index) -> Option<Self> {
        match self {
            Self::Borrowed(value) => value.get(index).map(Self::Borrowed),
            Self::Owned(value) => value.get_mut(index).map(Self::Owned),
        }
    }

    pub(crate) fn store(self, target: &mut Value) {
        match self {
            Self::Borrowed(value) => target.clone_from(value),
            Self::Owned(value) => *target = value.take(),
        }
    }

    #[cfg(feature = "streaming-tape")]
    pub(crate) fn into_owned(self) -> Value {
        match self {
            Self::Borrowed(value) => value.clone(),
            Self::Owned(value) => value.take(),
        }
    }

    fn copy_path<F: ReadFieldView>(
        mut self,
        protocol: Option<&CompactProtocol>,
        path: &[F],
        mut target: &mut Value,
        compact: bool,
    ) {
        for (position, field) in path.iter().enumerate() {
            let key = field.key(protocol);
            match self.value() {
                Value::Object(_) => {
                    if target.is_null() {
                        *target = Value::Object(Map::new());
                    }
                    let Some(child) = self.child(key) else {
                        return;
                    };
                    self = child;
                    target = &mut target[key];
                }
                Value::Array(items) => {
                    if target.is_null() {
                        *target = Value::Array(vec![Value::Null; items.len()]);
                    }
                    let Some(index) = field.array_index().map(|i| i as usize) else {
                        return;
                    };
                    let Some(child) = self.child(index) else {
                        return;
                    };
                    self = child;
                    target = &mut target[index];
                }
                Value::String(text) if key == "length" && position + 1 == path.len() => {
                    if compact && compact_string_length(text.len()) {
                        *target = string_length_shape(text.len());
                    } else {
                        self.store(target);
                    }
                    return;
                }
                _ => return,
            }
        }
        self.store(target);
    }
}

// Compare the same structure we would copy. Do not clone a large authored
// leaf (or walk any unused sibling) to discover that a resume changed nothing.
#[cfg(feature = "serde-json")]
fn path_matches<F: ReadFieldView>(
    protocol: Option<&CompactProtocol>,
    mut input: &Value,
    mut frozen: &Value,
    path: &[F],
    compact: bool,
) -> bool {
    for (position, field) in path.iter().enumerate() {
        let key = field.key(protocol);
        let (next, prior) = match (input, frozen) {
            (Value::Object(a), Value::Object(b)) => (a.get(key), b.get(key)),
            (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
                let Some(index) = field.array_index() else {
                    return true;
                };
                (a.get(index as usize), b.get(index as usize))
            }
            (Value::Array(_) | Value::Object(_), _) => return false,
            (Value::String(text), _) if key == "length" && position + 1 == path.len() => {
                if compact && compact_string_length(text.len()) {
                    return frozen.get("length") == Some(&Value::from(text.len()));
                }
                return input == frozen;
            }
            _ => return frozen.is_null() || (input.is_string() && input == frozen),
        };
        match (next, prior) {
            (Some(a), Some(b)) => (input, frozen) = (a, b),
            (None, None) => return true,
            _ => return false,
        }
    }
    input == frozen
}

#[cfg(feature = "streaming-tape")]
fn copy_state_ref_path_owned<F: ReadFieldView>(
    protocol: Option<&CompactProtocol>,
    mut current: StateRef<'_>,
    path: &[F],
    mut target: &mut OwnedValue,
    compact: bool,
) {
    for (position, field) in path.iter().enumerate() {
        let key = field.key(protocol);
        match current.kind() {
            StateKind::Object(obj) => {
                if matches!(target, OwnedValue::Null) {
                    *target = OwnedValue::Object(OwnedObject::new());
                }
                let Some(child) = obj.get(key) else {
                    return;
                };
                current = child;
                let Some(target_obj) = target.as_object_mut() else {
                    return;
                };
                if !target_obj.contains_key(key) {
                    target_obj.insert(key, OwnedValue::Null);
                }
                let Some(next) = target_obj.get_mut(key) else {
                    return;
                };
                target = next;
            }
            StateKind::Array(items) => {
                if matches!(target, OwnedValue::Null) {
                    *target = OwnedValue::Array(vec![OwnedValue::Null; items.len()]);
                }
                let Some(index) = field.array_index().map(|i| i as usize) else {
                    return;
                };
                let Some(child) = items.get(index) else {
                    return;
                };
                current = child;
                let Some(next) = target.as_array_mut().and_then(|arr| arr.get_mut(index)) else {
                    return;
                };
                target = next;
            }
            StateKind::Str(text) if key == "length" && position + 1 == path.len() => {
                if compact && compact_string_length(text.len()) {
                    *target = owned_string_length_shape(text.len());
                } else {
                    *target = OwnedValue::from(text);
                }
                return;
            }
            _ => return,
        }
    }
    *target = current.to_owned_value();
}

#[cfg(feature = "streaming-tape")]
fn path_matches_state_ref<F: ReadFieldView>(
    protocol: Option<&CompactProtocol>,
    mut input: StateRef<'_>,
    mut frozen: StateRef<'_>,
    path: &[F],
    compact: bool,
) -> bool {
    for (position, field) in path.iter().enumerate() {
        let key = field.key(protocol);
        let (next, prior) = match (input.kind(), frozen.kind()) {
            (StateKind::Object(a), StateKind::Object(b)) => (a.get(key), b.get(key)),
            (StateKind::Array(a), StateKind::Array(b)) if a.len() == b.len() => {
                let Some(index) = field.array_index() else {
                    return true;
                };
                (a.get(index as usize), b.get(index as usize))
            }
            (StateKind::Array(_) | StateKind::Object(_), _) => return false,
            (StateKind::Str(text), _) if key == "length" && position + 1 == path.len() => {
                if compact && compact_string_length(text.len()) {
                    return match frozen.kind() {
                        StateKind::Str(prior_text) => prior_text.len() == text.len(),
                        StateKind::Object(prior_obj) => prior_obj
                            .get("length")
                            .and_then(StateRef::as_u64)
                            .is_some_and(|len| len == text.len() as u64),
                        _ => false,
                    };
                }
                return input.value_equals(frozen);
            }
            _ => {
                return match frozen.kind() {
                    StateKind::Array(_) | StateKind::Object(_) => false,
                    StateKind::Str(_) if key == "length" && position + 1 == path.len() => false,
                    _ => true,
                };
            }
        };
        match (next, prior) {
            (Some(a), Some(b)) => (input, frozen) = (a, b),
            (None, None) => return true,
            _ => return false,
        }
    }
    input.value_equals(frozen)
}

pub(crate) fn has_narrow_roots<'a>(
    protocol: &CompactProtocol,
    mut tags: impl Iterator<Item = &'a str>,
    whole: KeyView<'_>,
) -> bool {
    let hr = &protocol.hydration_reads;
    !hr.plans.is_empty()
        && tags.any(|tag| {
            let owner = protocol
                .client_fragment(tag)
                .map_or(tag, |frag| protocol.str(frag.owner));
            protocol
                .component_id(owner)
                .and_then(|cid| protocol.hydration_read_plan(cid))
                .is_some_and(|plan| {
                    hr.plan_roots(plan).iter().any(|root| {
                        let key = protocol.str(root.key);
                        root.reaches_event && key != STATE_INJECT_KEY && !whole.contains(key)
                    })
                })
        })
}

/// Explicit limit parameters for bounded event-root selection.
#[derive(Clone, Copy)]
pub(crate) struct RootLimit {
    /// Maximum number of additional event-read roots permitted beyond `whole`.
    pub(crate) max_new: usize,
    /// Total root cap reported if `max_new` is exceeded.
    pub(crate) total: usize,
}

pub(crate) fn select<'a, 'b>(
    protocol: &'a CompactProtocol,
    tags: impl Iterator<Item = &'b str> + Clone,
    whole: KeyView<'_>,
    allow_lazy_updates: bool,
) -> Result<Option<ReadSelection<'a>>> {
    select_checked(protocol, tags, whole, allow_lazy_updates, None)
}

pub(crate) fn select_checked<'a, 'b>(
    protocol: &'a CompactProtocol,
    tags: impl Iterator<Item = &'b str> + Clone,
    whole: KeyView<'_>,
    allow_lazy_updates: bool,
    root_limit: Option<RootLimit>,
) -> Result<Option<ReadSelection<'a>>> {
    if !has_narrow_roots(protocol, tags.clone(), whole) {
        return Ok(None);
    }
    let mut plans = Vec::new();
    let mut owners = HashSet::new();
    let mut active_lazy = (!allow_lazy_updates).then(HashSet::new);
    for tag in tags {
        let owner = match protocol.client_fragment(tag) {
            Some(fragment) => {
                if fragment.entry {
                    if let Some(active) = &mut active_lazy {
                        active.insert(protocol.str(fragment.id));
                    }
                }
                protocol.str(fragment.owner)
            }
            None => tag,
        };
        if let Some(cid) = protocol.component_id(owner) {
            if let Some(plan) = protocol.hydration_read_plan(cid) {
                if owners.insert(cid.0) {
                    plans.push(plan);
                }
            }
        }
    }

    select_plan_roots(protocol, plans, active_lazy, whole, root_limit)
}

// Keep the plan walk independent of each caller's tag iterator in WASM.
#[cfg_attr(target_arch = "wasm32", inline(never))]
fn select_plan_roots<'a>(
    protocol: &'a CompactProtocol,
    plans: Vec<&'a CompactReadPlan>,
    active_lazy: Option<HashSet<&'a str>>,
    whole: KeyView<'_>,
    root_limit: Option<RootLimit>,
) -> Result<Option<ReadSelection<'a>>> {
    let hr = &protocol.hydration_reads;
    let mut roots: Vec<(&str, Vec<Selector<'_>>)> = Vec::new();
    let mut search = EventSearch::default();
    for &plan in &plans {
        for root in hr.plan_roots(plan) {
            let key = protocol.str(root.key);
            if root.reaches_event
                && key != STATE_INJECT_KEY
                && !whole.contains(key)
                && (!plan.has_lazy_edges
                    || active_lazy.is_none()
                    || search.reaches_event(protocol, plan, root.node, active_lazy.as_ref())?)
            {
                if let Err(pos) = roots.binary_search_by(|(k, _)| k.cmp(&key)) {
                    roots.insert(pos, (key, Vec::new()));
                    if let Some(limit) = root_limit {
                        if roots.len() > limit.max_new {
                            return Err(crate::streaming::state_key_limit_error(limit.total));
                        }
                    }
                }
            }
        }
    }
    if roots.is_empty() {
        return Ok(None);
    }
    for plan in plans {
        for root in hr.plan_roots(plan) {
            let key = protocol.str(root.key);
            if let Ok(pos) = roots.binary_search_by(|(k, _)| k.cmp(&key)) {
                roots[pos].1.push(Selector {
                    plan,
                    node: root.node,
                });
            }
        }
    }
    Ok(Some(ReadSelection {
        protocol,
        roots,
        active_lazy,
    }))
}

#[derive(Default)]
struct EventSearch {
    pending: Vec<u32>,
    seen: Vec<u32>,
}

impl EventSearch {
    fn reaches_event(
        &mut self,
        protocol: &CompactProtocol,
        plan: &CompactReadPlan,
        node: u32,
        active_lazy: Option<&HashSet<&str>>,
    ) -> Result<bool> {
        let hr = &protocol.hydration_reads;
        let plan_nodes = hr.plan_nodes(plan);
        self.pending.clear();
        self.seen.clear();
        self.pending.push(node);
        while let Some(id) = self.pending.pop() {
            match self.seen.binary_search(&id) {
                Ok(_) => continue,
                Err(pos) => self.seen.insert(pos, id),
            }
            let node = plan_nodes.get(id as usize).ok_or_else(invalid_plan)?;
            if node.reads_event {
                return Ok(true);
            }
            self.pending.extend(
                hr.node_scopes(node)
                    .iter()
                    .filter(|edge| scope_is_active(protocol, edge, active_lazy))
                    .map(|edge| edge.node),
            );
            self.pending
                .extend(hr.node_repeats(node).iter().map(|edge| edge.item));
        }
        Ok(false)
    }
}

fn scope_is_active(
    protocol: &CompactProtocol,
    edge: &CompactReadScope,
    active_lazy: Option<&HashSet<&str>>,
) -> bool {
    edge.lazy_fragment.is_empty()
        || active_lazy.is_none_or(|ids| ids.contains(protocol.str(edge.lazy_fragment)))
}

#[cold]
#[inline(never)]
fn invalid_plan() -> HandlerError {
    HandlerError::Invariant("invalid compiled hydration read plan".to_owned())
}
