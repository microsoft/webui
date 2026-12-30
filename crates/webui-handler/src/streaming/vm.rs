// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Iterative continuation VM for runtime boundary discovery.

use std::borrow::Cow;
use std::sync::Arc;

use webui_protocol::compact::{
    CompactBoundary, CompactForLoop, CompactRoute, SIGNAL_FLAG_RAW, SLOT_FLAG_CONTAINS_BOUNDARY,
    SLOT_FLAG_HAS_ROUTES,
};
use webui_protocol::{CompId, CompactOp, CondId, FragId, StrId};
use webui_state::OwnedValue;

use super::checkpoint::RangeRecord;
use super::error::{
    boundary_in_repeat_error, boundary_limit_error, boundary_not_deferrable_error,
    boundary_order_error, continuation_limit_error, deferred_boundary_requires_body_end_error,
    duplicate_boundary_commit_error, duplicate_boundary_key_error, invalid_boundary_key_error,
    keyed_instance_limit_error, malformed_span_signal_error, span_id_overflow_error,
    span_nesting_error, updatable_limit_error,
};
use super::root::ComponentHostOrigin;
use super::session::{
    BoundaryDescriptor, BoundaryInstanceId, BoundaryKey, BoundaryMode, SpanInstanceId,
    StreamStatus, MAX_BOUNDARY_OCCURRENCES, MAX_CONTINUATION_DEPTH, MAX_KEYED_INSTANCES,
    MAX_SPAN_NESTING, MAX_UPDATABLE_OCCURRENCES,
};
use super::state::{increment_streaming_record_sequence, RecordCapture};
use super::state_plan::boundary_key_path;
pub(crate) use super::state_plan::ContinuationStatePlan;
use super::{
    consume_streaming_component_root, prepare_generated_streaming_root, record_checkpoint_tag,
    streaming_state,
};
use crate::route_matcher::RouteMatch;
use crate::{
    structural_signal_value, write_interaction_marker, HandlerError, Result, WebUIHandler,
    WebUIProcessContext,
};

const SPAN_START_PREFIX: &str = "streaming_span_start:";
const SPAN_END_PREFIX: &str = "streaming_span_end:";
const CAPTURE_POOL_LIMIT: usize = 8;
/// Frames retained by a typical entry before any growth.
///
/// Sized from the deepest continuation an ordinary page reaches (entry record,
/// a component host, and one conditional or loop body) so the common response
/// never reallocates its frame stack.
const INITIAL_FRAME_CAPACITY: usize = 16;

pub(crate) struct ContinuationVm {
    frames: Vec<Frame>,
    pending: Option<PendingBoundary>,
    active: Option<ActiveBoundary>,
    /// Compact `instance_id -> deferred_entries` index (`u16::MAX` = not deferred).
    ///
    /// Keeps empty slots for earlier inline commits at 2 bytes instead of
    /// `size_of::<Option<DeferredBoundary>>()`, while storing occupied
    /// descriptors densely without per-boundary `Box` allocations.
    deferred_index: Vec<u16>,
    deferred_entries: Vec<Option<DeferredBoundary>>,
    deferred_count: usize,
    at_body_end: bool,
    open_spans: Vec<OpenSpan>,
    capture_pool: Vec<RecordCapture>,
    next_boundary_id: u32,
    next_span_id: u32,
    // Sorted `(declaration_id, key)` pairs bounded by `MAX_KEYED_INSTANCES` (512).
    // Replaces `HashMap<u32, HashSet<BoundaryKey>>` to avoid two nested hash tables.
    keyed_instances: Vec<(u32, BoundaryKey)>,
    keyed_instance_count: usize,
    /// Fixed 64-byte bitsets covering `MAX_BOUNDARY_OCCURRENCES = 512` with zero heap allocation.
    committed_bits: [u64; 8],
    updatable_bits: [u64; 8],
    /// Occurrences already committed as [`BoundaryMode::Updatable`].
    ///
    /// The browser retains every updatable occurrence for the life of the
    /// response, so the cap is a running total rather than a live count.
    /// Keeping it as a counter makes the pre-commit check one integer compare
    /// instead of a scan of every mode already committed.
    updatable_count: usize,
    component_count: usize,
    pending_span_candidate: Option<Box<str>>,
    /// Repeats currently being walked by this step.
    ///
    /// A boundary can never execute inside a repeat, so this is zero at every
    /// point the VM hands control back to the host. Tracking it as a counter
    /// makes that an O(1) checked invariant rather than an assumption about a
    /// protocol the handler did not build.
    open_repeats: usize,
    /// Active Shadow DOM component depth (tracks ShadowRoots even when no
    /// style closures exist).
    shadow_depth: u32,
    /// Active `<outlet />` nesting depth so inline route content mounted in an
    /// enclosing layout shell's outlet does not park the shell span.
    outlet_depth: u32,
}

/// How a validated `resume` call will emit its boundary occurrence.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum ResumeKind {
    /// Stream directly inline at the live cursor with zero `<template for>` overhead.
    Inline,
    /// Emit as an out-of-order `<template for="wb{id}">` patch at `<body>` tail.
    Deferred,
}

/// Lightweight frame target extracted from a [`DeferredBoundary`] before
/// transferring its lexical scopes into the active render context.
pub(crate) struct DeferredBodyTarget {
    pub(crate) instance_id: BoundaryInstanceId,
    pub(crate) declaration_id: u32,
    pub(crate) slot: u32,
    pub(crate) body_start_index: usize,
    pub(crate) best_route: Option<Box<(usize, RouteMatch)>>,
}

/// Compact parked continuation for one deferred boundary occurrence.
pub(crate) struct DeferredBoundary {
    pub(crate) target: DeferredBodyTarget,
    pub(crate) local_vars: crate::ScopeMap,
    pub(crate) route_base: Option<Box<str>>,
    pub(crate) route_children: Vec<u32>,
    pub(crate) style_source_scope: bool,
    pub(crate) enclosing_span_instance_id: Option<u32>,
    pub(crate) enclosing_span_tag: Option<Box<str>>,
}

/// The suspended occurrence awaiting `resume` or `advance` (defer).
///
/// Only the identity is retained: the descriptor handed to the host owns its
/// authored strings, so keeping a second copy here would allocate once more per
/// occurrence for data the continuation never reads.
#[derive(Clone, Copy)]
struct PendingBoundary {
    instance_id: BoundaryInstanceId,
    declaration_id: u32,
    deferrable: bool,
}

struct ActiveBoundary {
    instance_id: BoundaryInstanceId,
    declaration_id: u32,
    mode: BoundaryMode,
    deferred: bool,
}

struct OpenSpan {
    id: SpanInstanceId,
    tag: Box<str>,
    capture: RecordCapture,
    deferred_boundaries: u32,
    outlet_depth: u32,
}

enum Frame {
    EnterFragment(u32),
    Fragment(FragmentFrame),
    ComponentEnd(Box<ComponentEndFrame>),
    IfEnd { slot: u32 },
    Repeat(Box<RepeatFrame>),
    GeneratedComponentStart { tag: Box<str> },
    GeneratedComponentEnd { tag: Box<str>, spanning: bool },
    RouteEnd(Box<RouteEndFrame>),
    Outlet(Box<OutletFrame>),
}

struct RouteEndFrame {
    saved_route_base: Box<str>,
    saved_route_children: Vec<u32>,
}

struct ComponentEndFrame {
    saved_local_vars: crate::ScopeMap,
    component_slot: u32,
    owns_css_tree: bool,
    uses_shadow_dom: bool,
    saved_style_source_scope: bool,
}

struct FragmentFrame {
    slot: u32,
    index: usize,
    best_route: Option<Box<(usize, RouteMatch)>>,
}

struct MatchedRoute {
    route_match: RouteMatch,
    preserve_base_on_zero: bool,
}

/// One in-flight `<for>` repeat.
///
/// A repeat can never contain a boundary — the build rejects that with
/// `boundary-in-repeat` and [`ContinuationVm::discover_boundary`] rejects a
/// hand-built protocol that tries — so this frame is drained inside the step
/// that created it and is never retained across a host call. Closing the
/// previous item and opening the next share one frame, so a repeat costs two
/// pushes per item instead of three without widening the frame: `index` is both
/// the next item to open and, when non-zero, one past the item still open.
struct RepeatFrame {
    slot: u32,
    item_name: Box<str>,
    items: std::vec::IntoIter<OwnedValue>,
    index: usize,
    saved_value: Option<crate::ScopeEntry>,
}

struct OutletFrame {
    routes: Vec<u32>,
    index: usize,
    best: Option<(usize, RouteMatch)>,
}

/// What the current [`ContinuationVm::advance`] call is walking toward.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum StepGoal {
    /// Write ordinary parent/shell bytes until the next occurrence or terminal.
    NextBoundary,
    /// Write the pending occurrence through its checkpoint, then stop.
    CommitBoundary,
}

/// Borrowed runtime shared by every record one step walks.
#[derive(Clone, Copy)]
struct StepRuntime<'call, 'data> {
    goal: StepGoal,
    handler: &'call WebUIHandler,
    protocol: &'data crate::Protocol,
}

/// Opaque handle holding parked shell frames while a deferred boundary renders.
pub(super) struct SavedFrames(Vec<Frame>);

impl ContinuationVm {
    pub(crate) fn new(entry_id: &str, protocol: &crate::Protocol) -> Result<Self> {
        let entry_slot = protocol
            .fragment_slot(entry_id)
            .ok_or_else(|| HandlerError::MissingFragment(entry_id.to_string()))?;
        let mut frames = Vec::with_capacity(INITIAL_FRAME_CAPACITY);
        frames.push(Frame::EnterFragment(entry_slot));
        Ok(Self {
            frames,
            pending: None,
            active: None,
            deferred_index: Vec::new(),
            deferred_entries: Vec::new(),
            deferred_count: 0,
            at_body_end: false,
            open_spans: Vec::new(),
            capture_pool: Vec::new(),
            next_boundary_id: 0,
            next_span_id: 0,
            keyed_instances: Vec::new(),
            keyed_instance_count: 0,
            committed_bits: [0; 8],
            updatable_bits: [0; 8],
            updatable_count: 0,
            component_count: protocol.component_index().len(),
            pending_span_candidate: None,
            open_repeats: 0,
            shadow_depth: 0,
            outlet_depth: 0,
        })
    }

    #[inline]
    pub(crate) fn deferred_count(&self) -> usize {
        self.deferred_count
    }

    #[inline]
    pub(crate) fn is_at_body_end(&self) -> bool {
        self.at_body_end
    }

    #[inline]
    pub(crate) fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn validate_defer(&self) -> Result<()> {
        let Some(pending) = self.pending else {
            return Err(boundary_order_error(
                "advance",
                "there is no pending boundary occurrence to defer",
            ));
        };
        if !pending.deferrable {
            return Err(boundary_not_deferrable_error(pending.declaration_id));
        }
        Ok(())
    }

    pub(crate) fn validate_resume(&self, instance_id: BoundaryInstanceId) -> Result<ResumeKind> {
        if let Some(pending) = self.pending {
            if pending.instance_id == instance_id {
                return Ok(ResumeKind::Inline);
            }
        }
        let index = instance_id.index()?;
        let is_deferred = self
            .deferred_index
            .get(index)
            .copied()
            .filter(|&slot| slot != u16::MAX)
            .and_then(|slot| self.deferred_entries.get(slot as usize))
            .is_some_and(Option::is_some);
        if is_deferred {
            if self.at_body_end {
                return Ok(ResumeKind::Deferred);
            }
            return Err(deferred_boundary_requires_body_end_error(instance_id.raw()));
        }
        if self.pending.is_none() {
            return Err(boundary_order_error(
                "resume",
                "there is no pending boundary occurrence",
            ));
        }
        Err(boundary_order_error(
            "resume",
            "the supplied instance ID is stale or does not match the pending occurrence",
        ))
    }

    /// Reject an `Updatable` commit the browser could not retain.
    ///
    /// Checked before the resume writes a byte or takes the pending
    /// occurrence, so a rejected attempt leaves the response exactly as it was
    /// and the host can commit the same occurrence as
    /// [`BoundaryMode::Final`] instead.
    pub(crate) fn validate_resume_mode(&self, mode: BoundaryMode) -> Result<()> {
        if mode == BoundaryMode::Updatable && self.updatable_count >= MAX_UPDATABLE_OCCURRENCES {
            return Err(updatable_limit_error(MAX_UPDATABLE_OCCURRENCES));
        }
        Ok(())
    }

    #[cfg(any(feature = "serde-json", feature = "streaming-tape"))]
    pub(crate) fn validate_update(&self, instance_id: BoundaryInstanceId) -> Result<usize> {
        let index = instance_id.index()?;
        let word = index >> 6;
        let bit = 1u64 << (index & 63);
        let Some(&committed) = self.committed_bits.get(word) else {
            return Err(boundary_order_error(
                "update",
                "the target boundary occurrence has not committed",
            ));
        };
        if committed & bit == 0 {
            return Err(boundary_order_error(
                "update",
                "the target boundary occurrence has not committed",
            ));
        }
        if self.updatable_bits[word] & bit == 0 {
            return Err(super::error::boundary_not_updatable_error(index));
        }
        Ok(index)
    }

    fn activate_boundary(
        &mut self,
        active: ActiveBoundary,
        context: &mut WebUIProcessContext<'_, '_, '_>,
    ) -> Result<()> {
        let streaming = streaming_state(context)?;
        streaming.active_boundary = Some(active.instance_id.raw());
        streaming.checkpoint_tags.clear();
        streaming.checkpoint_walk_roots.clear();
        streaming.checkpoint_seen.fill(0);
        streaming.checkpoint_needs_expansion = false;
        self.active = Some(active);
        Ok(())
    }

    pub(crate) fn begin_resume(
        &mut self,
        instance_id: BoundaryInstanceId,
        mode: BoundaryMode,
        context: &mut WebUIProcessContext<'_, '_, '_>,
    ) -> Result<()> {
        if self.validate_resume(instance_id)? != ResumeKind::Inline {
            return Err(boundary_order_error(
                "resume",
                "the supplied instance ID is not the pending cursor boundary",
            ));
        }
        let Some(pending) = self.pending.take() else {
            return Err(boundary_order_error(
                "resume",
                "there is no pending boundary occurrence",
            ));
        };
        super::write_range_marker(context.writer, "<!--wb:", instance_id.raw())?;
        self.activate_boundary(
            ActiveBoundary {
                instance_id: pending.instance_id,
                declaration_id: pending.declaration_id,
                mode,
                deferred: false,
            },
            context,
        )
    }

    pub(crate) fn take_deferred(
        &mut self,
        instance_id: BoundaryInstanceId,
    ) -> Result<DeferredBoundary> {
        let index = instance_id.index()?;
        let slot = self
            .deferred_index
            .get_mut(index)
            .map(|entry| std::mem::replace(entry, u16::MAX))
            .filter(|&slot| slot != u16::MAX);
        let Some(deferred) = slot
            .and_then(|slot| self.deferred_entries.get_mut(slot as usize))
            .and_then(Option::take)
        else {
            return Err(boundary_order_error(
                "resume",
                "the supplied deferred boundary occurrence is missing or already committed",
            ));
        };
        self.deferred_count = self.deferred_count.saturating_sub(1);
        if self.deferred_count == 0 {
            self.deferred_index.clear();
            self.deferred_entries.clear();
        }
        Ok(deferred)
    }

    pub(super) fn take_frames(&mut self) -> SavedFrames {
        SavedFrames(std::mem::take(&mut self.frames))
    }

    pub(super) fn restore_frames(&mut self, saved: SavedFrames) {
        self.frames = saved.0;
    }

    pub(crate) fn begin_deferred_body(
        &mut self,
        target: DeferredBodyTarget,
        mode: BoundaryMode,
        context: &mut WebUIProcessContext<'_, '_, '_>,
    ) -> Result<()> {
        self.activate_boundary(
            ActiveBoundary {
                instance_id: target.instance_id,
                declaration_id: target.declaration_id,
                mode,
                deferred: true,
            },
            context,
        )?;
        self.frames.clear();
        self.frames.push(Frame::Fragment(FragmentFrame {
            slot: target.slot,
            index: target.body_start_index,
            best_route: target.best_route,
        }));
        Ok(())
    }

    pub(crate) fn record_committed_boundary(
        &mut self,
        instance_id: BoundaryInstanceId,
        mode: BoundaryMode,
    ) -> Result<()> {
        let index = instance_id.index()?;
        let word = index >> 6;
        let bit = 1u64 << (index & 63);
        let Some(committed) = self.committed_bits.get_mut(word) else {
            return Err(boundary_limit_error(MAX_BOUNDARY_OCCURRENCES));
        };
        if *committed & bit != 0 {
            return Err(duplicate_boundary_commit_error(instance_id.raw()));
        }
        *committed |= bit;
        // Counted only when a checkpoint reaches the client so refused commits
        // never consume the browser's updatable retention budget.
        if mode == BoundaryMode::Updatable {
            self.updatable_bits[word] |= bit;
            self.updatable_count = self.updatable_count.saturating_add(1);
        }
        Ok(())
    }

    /// Defer the pending cursor boundary: emit its DPU placeholder (`<?marker>`
    /// or `<?start>...fallback...<?end>`), park its compact continuation, and
    /// advance the frame past its inline body in O(1).
    pub(crate) fn defer_pending<'data>(
        &mut self,
        handler: &WebUIHandler,
        protocol: &'data crate::Protocol,
        context: &mut WebUIProcessContext<'data, '_, '_>,
    ) -> Result<()> {
        self.validate_defer()?;
        if self.shadow_depth > 0 || !context.shadow_style_roots.is_empty() {
            let declaration_id = self.pending.map_or(0, |p| p.declaration_id);
            return Err(boundary_not_deferrable_error(declaration_id));
        }
        let Some(pending) = self.pending.take() else {
            return Err(boundary_order_error(
                "advance",
                "there is no pending boundary occurrence to defer",
            ));
        };
        let Some(Frame::Fragment(mut frame)) = self.frames.pop() else {
            return Err(HandlerError::Invariant(
                "pending boundary lost its enclosing fragment frame".to_string(),
            ));
        };
        let (body, local_slot) = slot_body(
            protocol,
            #[cfg(feature = "shards")]
            context.resident_shards,
            frame.slot,
        )?;
        let ops = body.slot_ops(local_slot);
        let start_index = frame.index.checked_sub(1).ok_or_else(|| {
            HandlerError::Invariant("pending boundary has invalid start index".to_string())
        })?;
        let Some(&CompactOp::Boundary {
            idx: b_idx,
            end_offset,
        }) = ops.get(start_index)
        else {
            return Err(HandlerError::Invariant(
                "pending boundary start marker is missing".to_string(),
            ));
        };
        if end_offset == u32::MAX {
            return Err(HandlerError::Invariant(
                "pending boundary is missing its matching end marker".to_string(),
            ));
        }
        let end_index = end_offset as usize;
        let start_boundary = protocol.protocol().boundaries[b_idx as usize];

        let raw_id = pending.instance_id.raw();
        if start_boundary.fallback_frag.is_none() {
            super::write_id_wrapped(context.writer, "<?marker name=\"wb", raw_id, "\">")?;
        } else {
            super::write_id_wrapped(context.writer, "<?start name=\"wb", raw_id, "\">")?;
            let saved_plugin = context.plugin.take();
            let saved_plugin_hooks = std::mem::replace(&mut context.plugin_hooks, 0);
            let render_result = self.render_boundary_free(context, |ctx| {
                handler.process_fragment_slot(start_boundary.fallback_frag, ctx)
            });
            context.plugin = saved_plugin;
            context.plugin_hooks = saved_plugin_hooks;
            render_result?;
            context.writer.write("<?end>")?;
        }

        let index = pending.instance_id.index()?;
        let route_base = if context.route_base == "/" {
            None
        } else {
            Some(context.route_base.as_ref().into())
        };
        let route_children = if context.route_children.is_empty() {
            Vec::new()
        } else {
            context.route_children.as_ref().to_vec()
        };
        let local_vars = if context.local_vars.is_empty() {
            crate::ScopeMap::default()
        } else {
            context.local_vars.clone()
        };
        let style_source_scope = streaming_state(context)?.style_source_scope();
        let entry_slot = u16::try_from(self.deferred_entries.len())
            .ok()
            .filter(|&slot| slot != u16::MAX)
            .ok_or_else(|| boundary_limit_error(MAX_BOUNDARY_OCCURRENCES))?;
        if self.deferred_index.len() <= index {
            self.deferred_index.resize(index + 1, u16::MAX);
        }
        let (enclosing_span_instance_id, enclosing_span_tag) = self
            .open_spans
            .last_mut()
            .filter(|span| span.outlet_depth == self.outlet_depth)
            .map_or((None, None), |span| {
                span.deferred_boundaries = span.deferred_boundaries.saturating_add(1);
                (Some(span.id.raw()), Some(span.tag.clone()))
            });
        self.deferred_entries.push(Some(DeferredBoundary {
            target: DeferredBodyTarget {
                instance_id: pending.instance_id,
                declaration_id: pending.declaration_id,
                slot: frame.slot,
                body_start_index: frame.index,
                best_route: frame.best_route.clone(),
            },
            local_vars,
            route_base,
            route_children,
            style_source_scope,
            enclosing_span_instance_id,
            enclosing_span_tag,
        }));
        self.deferred_index[index] = entry_slot;
        self.deferred_count = self.deferred_count.saturating_add(1);
        frame.index = end_index + 1;
        self.push(Frame::Fragment(frame))
    }

    /// Walk the continuation until `goal` is met.
    ///
    /// [`StepGoal::CommitBoundary`] stops on the active occurrence's checkpoint
    /// so its bytes are one independently writable step;
    /// [`StepGoal::NextBoundary`] writes ordinary parent/shell bytes until the
    /// next occurrence suspends or the terminal record completes.
    pub(crate) fn advance<'data>(
        &mut self,
        goal: StepGoal,
        handler: &WebUIHandler,
        protocol: &'data crate::Protocol,
        context: &mut WebUIProcessContext<'data, '_, '_>,
    ) -> Result<StreamStatus> {
        let runtime = StepRuntime {
            goal,
            handler,
            protocol,
        };
        while let Some(frame) = self.frames.pop() {
            match frame {
                Frame::EnterFragment(slot) => {
                    let (body, local_slot) = slot_body(
                        protocol,
                        #[cfg(feature = "shards")]
                        context.resident_shards,
                        slot,
                    )?;
                    let ops = body.slot_ops(local_slot);
                    let has_routes = (body.slot_flags(local_slot) & SLOT_FLAG_HAS_ROUTES) != 0;
                    let frame = open_fragment(slot, ops, has_routes, context);
                    if let Some(status) = self.run_fragment(frame, (body, ops), runtime, context)? {
                        return Ok(status);
                    }
                }
                Frame::Fragment(frame) => {
                    let (body, local_slot) = slot_body(
                        protocol,
                        #[cfg(feature = "shards")]
                        context.resident_shards,
                        frame.slot,
                    )?;
                    let ops = body.slot_ops(local_slot);
                    if let Some(status) = self.run_fragment(frame, (body, ops), runtime, context)? {
                        return Ok(status);
                    }
                }
                Frame::ComponentEnd(frame) => self.end_component(*frame, protocol, context)?,
                Frame::IfEnd { slot } => {
                    let needs_name =
                        (context.plugin_hooks & crate::plugin::PLUGIN_HOOK_CONTROL_FLOW_NAME) != 0;
                    let mut id_buf = [0u8; 16];
                    let fragment_id = if needs_name {
                        crate::plugin_fragment_id(
                            protocol.protocol(),
                            #[cfg(feature = "shards")]
                            context.resident_shards,
                            FragId(slot),
                            &mut id_buf,
                        )
                    } else {
                        ""
                    };
                    if let Some(plugin) = context.plugin.as_mut() {
                        plugin.pop_scope();
                        plugin.on_if_end(fragment_id, context.writer)?;
                    }
                }
                Frame::Repeat(frame) => self.step_repeat(frame, protocol, context)?,
                Frame::GeneratedComponentStart { tag } => {
                    self.start_generated_component(tag, handler, protocol, context)?;
                }
                Frame::GeneratedComponentEnd { tag, spanning } => {
                    context.writer.write("</")?;
                    context.writer.write(&tag)?;
                    context.writer.write(">")?;
                    if spanning {
                        self.finish_span(&tag, handler, context)?;
                    }
                }
                Frame::RouteEnd(frame) => {
                    context.writer.write("</webui-route>")?;
                    context.route_base = Cow::Owned(frame.saved_route_base.into_string());
                    context.route_children = Cow::Owned(frame.saved_route_children);
                }
                Frame::Outlet(frame) => self.step_outlet(frame, handler, protocol, context)?,
            }
        }

        if self.pending.is_some() || self.active.is_some() || self.deferred_count != 0 {
            return Err(HandlerError::Invariant(
                "pending boundary lost its continuation".to_string(),
            ));
        }
        if self.open_repeats != 0 {
            return Err(HandlerError::Invariant(
                "traversal completed while a repeat was still open".to_string(),
            ));
        }
        if !self.open_spans.is_empty() {
            return Err(malformed_span_signal_error(
                "component span",
                "traversal completed before every component span closed",
            ));
        }
        if self.pending_span_candidate.is_some() {
            return Err(malformed_span_signal_error(
                "component span",
                "traversal completed with an unfinished component host",
            ));
        }
        if !context
            .streaming
            .as_ref()
            .is_some_and(|streaming| streaming.head_marker_emitted)
        {
            return Err(HandlerError::MissingStreamingHeadStart { before: "terminal" });
        }
        if !context
            .streaming
            .as_ref()
            .is_some_and(|streaming| streaming.body_ended)
        {
            return Err(HandlerError::MissingStreamingBodyEnd);
        }
        context.writer.stream_flush()?;
        context.writer.end()?;
        Ok(StreamStatus {
            boundary: None,
            done: true,
        })
    }

    /// Walk one fragment record until it descends, suspends, commits, or ends.
    ///
    /// The record is resolved by the caller — once per step for the whole
    /// descend/unwind cycle — and inert fragments never touch the frame stack,
    /// so a boundary body costs no record lookups at all. Only a construct that
    /// owns a child record (component, condition, loop, route, outlet), a
    /// discovered boundary, or the checkpoint that ends a committed boundary
    /// parks the frame and returns to the caller.
    fn run_fragment<'data>(
        &mut self,
        mut frame: FragmentFrame,
        source: (&'data webui_protocol::CompactBodyBlock, &'data [CompactOp]),
        runtime: StepRuntime<'_, 'data>,
        context: &mut WebUIProcessContext<'data, '_, '_>,
    ) -> Result<Option<StreamStatus>> {
        let (body, ops) = source;
        let StepRuntime {
            goal,
            handler,
            protocol,
        } = runtime;
        let compact = protocol.protocol();
        context.body = body;
        let check_streaming_openings = streaming_state(context)?.check_root_openings;
        loop {
            let index = frame.index;
            let Some(&op) = ops.get(index) else {
                super::ensure_no_pending_streaming_root(
                    context,
                    "the end of the containing fragment",
                )?;
                return Ok(None);
            };
            super::validate_pending_streaming_root(op, context)?;
            if check_streaming_openings {
                super::validate_streaming_root_opening(body, &ops[..index], op)?;
            }
            frame.index = index + 1;

            match op {
                CompactOp::Raw(id) => context.writer.write(body.str(id))?,
                CompactOp::Signal { value, flags } => {
                    if self.deferred_count > 0
                        && structural_signal_value(body.str(value), flags) == Some("body_end")
                    {
                        self.pause_at_body_end(context)?;
                        frame.index = index;
                        self.push(Frame::Fragment(frame))?;
                        self.at_body_end = true;
                        return Ok(Some(StreamStatus {
                            boundary: None,
                            done: false,
                        }));
                    }
                    self.process_signal(value, flags, handler, context)?;
                }
                CompactOp::Attribute { .. } | CompactOp::AttributeExt(_) => {
                    handler.process_attribute_op(op, context)?;
                }
                CompactOp::Plugin { start, len } => {
                    if let Some(active) = context.plugin.as_mut() {
                        active.on_element_data(body.plugin_bytes(start, len), context.writer)?;
                    }
                }
                CompactOp::BoundaryEnd(declaration_id) => {
                    self.finish_boundary(declaration_id, handler, context)?;
                    if goal == StepGoal::CommitBoundary {
                        self.push(Frame::Fragment(frame))?;
                        return Ok(Some(StreamStatus {
                            boundary: None,
                            done: false,
                        }));
                    }
                }
                CompactOp::Boundary { idx, .. } => {
                    let boundary = compact.boundaries[idx as usize];
                    let descriptor =
                        self.discover_boundary(&boundary, handler, protocol, context)?;
                    self.push(Frame::Fragment(frame))?;
                    return Ok(Some(StreamStatus {
                        boundary: Some(descriptor),
                        done: false,
                    }));
                }
                CompactOp::Component {
                    target,
                    comp,
                    streaming_style_source,
                } => {
                    let origin = ComponentHostOrigin::ParserProduced {
                        style_source: streaming_style_source,
                    };
                    if !slot_contains_boundary(context, target) {
                        self.render_boundary_free(context, |context| {
                            handler.process_component(target, comp, origin, context)
                        })?;
                        context.body = body;
                        continue;
                    }
                    self.push(Frame::Fragment(frame))?;
                    self.begin_component((target, comp), origin, (handler, protocol), context)?;
                    return Ok(None);
                }
                CompactOp::IfCond { cond, target, lazy } => {
                    if !slot_contains_boundary(context, target) {
                        self.render_boundary_free(context, |context| {
                            handler.process_if(cond, target, lazy, context)
                        })?;
                        context.body = body;
                        continue;
                    }
                    self.push(Frame::Fragment(frame))?;
                    self.begin_if((cond, target, lazy), (handler, protocol), context)?;
                    return Ok(None);
                }
                CompactOp::ForLoop(fl_idx) => {
                    let for_loop = body.for_loops[fl_idx as usize];
                    if !slot_contains_boundary(context, for_loop.target) {
                        self.render_boundary_free(context, |context| {
                            handler.process_for_loop(for_loop, context)
                        })?;
                        context.body = body;
                        continue;
                    }
                    self.push(Frame::Fragment(frame))?;
                    self.begin_repeat(for_loop, handler, protocol, context)?;
                    return Ok(None);
                }
                CompactOp::Route(route_idx) => {
                    let route = &compact.routes[route_idx as usize];
                    let route_match = frame
                        .best_route
                        .as_deref()
                        .filter(|(best_idx, _)| *best_idx == index)
                        .map(|(_, route_match)| MatchedRoute {
                            route_match: route_match.clone(),
                            preserve_base_on_zero: false,
                        });
                    self.push(Frame::Fragment(frame))?;
                    self.render_route(route, route_match, protocol, context)?;
                    return Ok(None);
                }
                CompactOp::Outlet { .. } => {
                    self.push(Frame::Fragment(frame))?;
                    self.begin_outlet(context)?;
                    return Ok(None);
                }
            }
        }
    }

    /// Run a proven boundary-free subgraph through the normal borrowed renderer.
    ///
    /// Outside an active authored boundary, rendered components belong to the
    /// innermost generated span. Swap that span's capture into the context for
    /// the duration of the atomic walk so its inventory and projection remain
    /// local to the span completion record.
    fn render_boundary_free<'data, 'state, 'output, T>(
        &mut self,
        context: &mut WebUIProcessContext<'data, 'state, 'output>,
        operation: impl FnOnce(&mut WebUIProcessContext<'data, 'state, 'output>) -> Result<T>,
    ) -> Result<T> {
        let captures_span = context
            .streaming
            .as_ref()
            .is_some_and(|streaming| streaming.active_boundary.is_none())
            && !self.open_spans.is_empty();
        if !captures_span {
            return operation(context);
        }
        let Some(span) = self.open_spans.last_mut() else {
            return operation(context);
        };
        streaming_state(context)?.swap_capture(&mut span.capture);
        let result = operation(context);
        let restored = streaming_state(context).map(|streaming| {
            streaming.swap_capture(&mut span.capture);
        });
        match (result, restored) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(error), _) | (Ok(_), Err(error)) => Err(error),
        }
    }

    fn process_signal<'data>(
        &mut self,
        value_id: StrId,
        flags: u8,
        handler: &WebUIHandler,
        context: &mut WebUIProcessContext<'data, '_, '_>,
    ) -> Result<()> {
        let signal_str = context.body.str(value_id);
        if let Some(value) = structural_signal_value(signal_str, flags) {
            if let Some(tag) = value.strip_prefix(SPAN_START_PREFIX) {
                if self.pending_span_candidate.is_some() {
                    return Err(malformed_span_signal_error(
                        tag,
                        "a component span start arrived before the previous host opening completed",
                    ));
                }
                context.writer.stream_begin_component()?;
                self.pending_span_candidate = Some(tag.into());
                return Ok(());
            }
            if let Some(tag) = value.strip_prefix(SPAN_END_PREFIX) {
                return self.finish_span(tag, handler, context);
            }
            if let Some(tag) = value.strip_prefix(super::root::STREAMING_ROOT_PREFIX) {
                if let Some(candidate) = self.pending_span_candidate.as_ref() {
                    if candidate.as_ref() != tag {
                        return Err(malformed_span_signal_error(
                            tag,
                            "component root does not match its pending span host",
                        ));
                    }
                    context.writer.stream_mark_component_root()?;
                    return Ok(());
                }
            }
        }
        if (flags & SIGNAL_FLAG_RAW) != 0
            && structural_signal_value(signal_str, flags)
                .is_some_and(|value| value.starts_with("shadow_styles:"))
        {
            self.render_boundary_free(context, |context| {
                handler.process_signal(value_id, flags, context)
            })
        } else {
            handler.process_signal(value_id, flags, context)
        }
    }

    fn begin_component<'data>(
        &mut self,
        target_comp: (FragId, CompId),
        origin: ComponentHostOrigin,
        runtime: (&WebUIHandler, &'data crate::Protocol),
        context: &mut WebUIProcessContext<'data, '_, '_>,
    ) -> Result<()> {
        let (target, comp) = target_comp;
        let (handler, protocol) = runtime;
        let compact = protocol.protocol();
        #[cfg(feature = "shards")]
        let fragment_id = crate::resolve_slot_name(compact, context.resident_shards, target)
            .ok_or_else(|| unknown_fragment_slot_error(target.0))?;
        #[cfg(not(feature = "shards"))]
        let fragment_id = crate::resolve_slot_name(compact, target)
            .ok_or_else(|| unknown_fragment_slot_error(target.0))?;
        let contains_boundary = slot_contains_boundary(context, target);
        if let Some(candidate) = self.pending_span_candidate.take() {
            if candidate.as_ref() != fragment_id {
                return Err(malformed_span_signal_error(
                    fragment_id,
                    "component fragment does not match its buffered span opening",
                ));
            }
            if !contains_boundary {
                return Err(malformed_span_signal_error(
                    fragment_id,
                    "component span signals require a boundary-containing fragment record",
                ));
            }
            let active_boundary = streaming_state(context)?.active_boundary.is_some();
            let enclosing_span = streaming_state(context)?.current_span;
            let span_id = self.open_span(fragment_id, context, false)?;
            context.writer.stream_commit_component(
                Some(span_id.raw()),
                if active_boundary {
                    enclosing_span
                } else {
                    None
                },
                true,
            )?;
            streaming_state(context)?.current_span = Some(span_id.raw());
            self.record_component(fragment_id, context)?;
        } else {
            consume_streaming_component_root(fragment_id, origin, context)?;
            let pending_span = streaming_state(context)?.pending_span_host.take();
            if let Some(span_id) = pending_span {
                let Some(open) = self.open_spans.last() else {
                    return Err(malformed_span_signal_error(
                        fragment_id,
                        "component host references a span that is not open",
                    ));
                };
                if open.id.raw() != span_id {
                    return Err(malformed_span_signal_error(
                        fragment_id,
                        "component host span ID does not match the open span",
                    ));
                }
                streaming_state(context)?.current_span = Some(span_id);
            }
            self.record_component(fragment_id, context)?;
        }

        if !context.rendered_components.contains(fragment_id) {
            handler.emit_css_module(fragment_id, context)?;
            context.rendered_components.insert(fragment_id.to_owned());
        }
        let slot = target.0;
        let uses_shadow_dom = compact
            .component(comp)
            .is_some_and(|data| data.uses_shadow_dom());
        let owns_css_tree = uses_shadow_dom && !compact.style_closures.is_empty();
        if owns_css_tree {
            WebUIHandler::push_shadow_style_root(fragment_id, context)?;
        }
        if uses_shadow_dom {
            self.shadow_depth = self.shadow_depth.saturating_add(1);
        }
        let saved_local_vars = std::mem::take(&mut context.local_vars);
        let mut saved_component_attrs = std::mem::replace(
            &mut context.component_attrs,
            crate::take_scope_map(&mut context.scope_pool),
        );
        context
            .component_borrowed_attrs
            .clone_into_owned(&mut saved_component_attrs);
        context.component_borrowed_attrs.clear();
        context.local_vars = saved_component_attrs;
        context.collecting_component_attrs = false;
        if let Some(plugin) = context.plugin.as_mut() {
            plugin.push_scope();
        }
        let saved_style_source_scope = streaming_state(context)?.enter_style_source_scope(origin);
        self.push(Frame::ComponentEnd(Box::new(ComponentEndFrame {
            saved_local_vars,
            component_slot: slot,
            owns_css_tree,
            uses_shadow_dom,
            saved_style_source_scope,
        })))?;
        self.push(Frame::EnterFragment(slot))?;
        Ok(())
    }

    fn end_component(
        &mut self,
        frame: ComponentEndFrame,
        protocol: &crate::Protocol,
        context: &mut WebUIProcessContext<'_, '_, '_>,
    ) -> Result<()> {
        if let Some(plugin) = context.plugin.as_mut() {
            plugin.pop_scope();
        }
        let used_locals = std::mem::replace(&mut context.local_vars, frame.saved_local_vars);
        crate::recycle_scope_map(&mut context.scope_pool, used_locals);
        context.component_attrs.clear();
        context.component_borrowed_attrs.clear();
        context.collecting_component_attrs = false;
        streaming_state(context)?.restore_style_source_scope(frame.saved_style_source_scope);
        if frame.uses_shadow_dom {
            self.shadow_depth = self.shadow_depth.saturating_sub(1);
        }
        if frame.owns_css_tree {
            let component = protocol
                .fragment_id(frame.component_slot)
                .ok_or_else(|| unknown_fragment_slot_error(frame.component_slot))?;
            WebUIHandler::pop_shadow_style_root(component, context)?;
        }
        Ok(())
    }

    fn begin_if(
        &mut self,
        if_spec: (CondId, FragId, bool),
        runtime: (&WebUIHandler, &crate::Protocol),
        context: &mut WebUIProcessContext<'_, '_, '_>,
    ) -> Result<()> {
        let (cond, target, lazy) = if_spec;
        let (handler, protocol) = runtime;
        if cond.is_none() {
            return Err(missing_if_condition_error());
        }
        let condition_met = handler.evaluate_condition(cond, context)?;
        #[cfg(feature = "shards")]
        let lazy_name =
            crate::resolve_slot_name(protocol.protocol(), context.resident_shards, target)
                .unwrap_or("");
        #[cfg(not(feature = "shards"))]
        let lazy_name = crate::resolve_slot_name(protocol.protocol(), target).unwrap_or("");
        if condition_met && lazy && !lazy_name.is_empty() {
            record_checkpoint_tag(context, lazy_name);
        }
        let mut id_buf = [0u8; 16];
        let frag_name =
            if (context.plugin_hooks & crate::plugin::PLUGIN_HOOK_CONTROL_FLOW_NAME) != 0 {
                crate::plugin_fragment_id(
                    protocol.protocol(),
                    #[cfg(feature = "shards")]
                    context.resident_shards,
                    target,
                    &mut id_buf,
                )
            } else {
                ""
            };
        if let Some(plugin) = context.plugin.as_mut() {
            plugin.on_if_start(frag_name, context.writer)?;
        }
        if condition_met {
            if lazy && !lazy_name.is_empty() {
                handler.emit_component_style_closure(
                    lazy_name,
                    crate::StyleClosureInstall::Lazy,
                    context,
                )?;
            }
            if let Some(plugin) = context.plugin.as_mut() {
                plugin.push_scope();
            }
            let slot = target.0;
            self.push(Frame::IfEnd { slot })?;
            self.push(Frame::EnterFragment(slot))?;
        } else if let Some(plugin) = context.plugin.as_mut() {
            plugin.on_if_end(frag_name, context.writer)?;
        }
        Ok(())
    }

    fn begin_repeat(
        &mut self,
        for_loop: CompactForLoop,
        handler: &WebUIHandler,
        protocol: &crate::Protocol,
        context: &mut WebUIProcessContext<'_, '_, '_>,
    ) -> Result<()> {
        let compact = protocol.protocol();
        let collection = context.body.str(for_loop.collection);
        let item_name = context.body.str(for_loop.item);
        let items = match handler.resolve_value_owned(collection, context) {
            Some(OwnedValue::Array(items)) => items,
            Some(_) => return Err(non_array_collection_error(collection)),
            None => Vec::new(),
        };
        if context.plugin.is_some() {
            let needs_name =
                (context.plugin_hooks & crate::plugin::PLUGIN_HOOK_CONTROL_FLOW_NAME) != 0;
            let mut id_buf = [0u8; 16];
            let frag_name = if needs_name {
                crate::plugin_fragment_id(
                    compact,
                    #[cfg(feature = "shards")]
                    context.resident_shards,
                    for_loop.target,
                    &mut id_buf,
                )
            } else {
                ""
            };
            if let Some(plugin) = context.plugin.as_mut() {
                plugin.on_for_start(frag_name, context.writer)?;
            }
        }
        let saved_value = context.local_vars.remove(item_name);
        if !items.is_empty() {
            context.local_vars.insert(
                item_name.to_owned(),
                crate::ScopeEntry::Present(OwnedValue::Null),
            );
        }
        self.open_repeats = self
            .open_repeats
            .checked_add(1)
            .ok_or_else(|| continuation_limit_error(MAX_CONTINUATION_DEPTH))?;
        self.push(Frame::Repeat(Box::new(RepeatFrame {
            slot: for_loop.target.0,
            item_name: item_name.into(),
            items: items.into_iter(),
            index: 0,
            saved_value,
        })))
    }

    /// Close the item the repeat just rendered, then open the next one.
    fn step_repeat(
        &mut self,
        mut frame: Box<RepeatFrame>,
        protocol: &crate::Protocol,
        context: &mut WebUIProcessContext<'_, '_, '_>,
    ) -> Result<()> {
        // The frame is only re-pushed after an item opens, so a non-zero index
        // means the previous item's body has just finished.
        if let Some(open) = frame.index.checked_sub(1) {
            if let Some(plugin) = context.plugin.as_mut() {
                plugin.pop_scope();
                plugin.on_repeat_item_end(open, context.writer)?;
            }
        }
        if let Some(item) = frame.items.next() {
            let index = frame.index;
            frame.index = index.wrapping_add(1);
            if let Some(plugin) = context.plugin.as_mut() {
                plugin.on_repeat_item_start(index, context.writer)?;
                plugin.push_scope();
            }
            if let Some(entry) = context.local_vars.get_mut(frame.item_name.as_ref()) {
                *entry = crate::ScopeEntry::Present(item);
            }
            let slot = frame.slot;
            self.push(Frame::Repeat(frame))?;
            self.push(Frame::EnterFragment(slot))?;
            return Ok(());
        }
        match frame.saved_value {
            Some(value) => {
                context.local_vars.insert(frame.item_name.into(), value);
            }
            None => {
                context.local_vars.remove(frame.item_name.as_ref());
            }
        }
        self.open_repeats = self.open_repeats.saturating_sub(1);
        if context.plugin.is_some() {
            let needs_name =
                (context.plugin_hooks & crate::plugin::PLUGIN_HOOK_CONTROL_FLOW_NAME) != 0;
            let mut id_buf = [0u8; 16];
            let fragment_id = if needs_name {
                crate::plugin_fragment_id(
                    protocol.protocol(),
                    #[cfg(feature = "shards")]
                    context.resident_shards,
                    FragId(frame.slot),
                    &mut id_buf,
                )
            } else {
                ""
            };
            if let Some(plugin) = context.plugin.as_mut() {
                plugin.on_for_end(fragment_id, context.writer)?;
            }
        }
        Ok(())
    }

    fn discover_boundary(
        &mut self,
        boundary: &CompactBoundary,
        handler: &WebUIHandler,
        protocol: &crate::Protocol,
        context: &WebUIProcessContext<'_, '_, '_>,
    ) -> Result<BoundaryDescriptor> {
        let bname = protocol.protocol().str(boundary.name);
        if self.pending.is_some()
            || self.active.is_some()
            || context
                .streaming
                .as_ref()
                .is_some_and(|s| s.active_boundary.is_some())
        {
            return Err(boundary_order_error(
                "boundary",
                "a nested boundary occurrence is not valid",
            ));
        }
        if self.open_repeats != 0 {
            return Err(boundary_in_repeat_error(bname));
        }
        let index = usize::try_from(self.next_boundary_id)
            .map_err(|_| boundary_limit_error(MAX_BOUNDARY_OCCURRENCES))?;
        if index >= MAX_BOUNDARY_OCCURRENCES {
            return Err(boundary_limit_error(MAX_BOUNDARY_OCCURRENCES));
        }
        let instance_id = BoundaryInstanceId::from_raw(self.next_boundary_id);
        self.next_boundary_id = self
            .next_boundary_id
            .checked_add(1)
            .ok_or_else(|| boundary_limit_error(MAX_BOUNDARY_OCCURRENCES))?;
        let key = self.evaluate_boundary_key(boundary, handler, context)?;
        if boundary.may_repeat() {
            let Some(key) = key.as_ref() else {
                return Err(invalid_boundary_key_error(
                    boundary.declaration_id,
                    bname,
                    "a declaration that may repeat has no key",
                ));
            };
            if self.keyed_instance_count >= MAX_KEYED_INSTANCES {
                return Err(keyed_instance_limit_error(MAX_KEYED_INSTANCES));
            }
            let decl_id = boundary.declaration_id;
            match self.keyed_instances.binary_search_by(|(id, existing)| {
                id.cmp(&decl_id).then_with(|| existing.cmp_key(key))
            }) {
                Ok(_) => {
                    return Err(duplicate_boundary_key_error(
                        boundary.declaration_id,
                        bname,
                        &key.diagnostic(),
                    ));
                }
                Err(pos) => self.keyed_instances.insert(pos, (decl_id, key.clone())),
            }
            self.keyed_instance_count += 1;
        }
        let declaration = protocol
            .boundary_declaration(boundary.declaration_id)
            .ok_or_else(|| {
                HandlerError::Invariant(format!(
                    "boundary declaration {} is missing from protocol index",
                    boundary.declaration_id
                ))
            })?;
        let owner = Arc::clone(&declaration.owner);
        let name = Arc::clone(&declaration.name);
        let deferrable = boundary.deferrable()
            && self.shadow_depth == 0
            && context.shadow_style_roots.is_empty();
        let descriptor = BoundaryDescriptor {
            instance_id,
            declaration_id: boundary.declaration_id,
            owner,
            name,
            key,
            deferrable,
        };
        self.pending = Some(PendingBoundary {
            instance_id,
            declaration_id: boundary.declaration_id,
            deferrable,
        });
        Ok(descriptor)
    }

    fn pause_at_body_end(&self, context: &mut WebUIProcessContext<'_, '_, '_>) -> Result<()> {
        super::state::require_streaming_head_start(context, "body_end")?;
        if context
            .streaming
            .as_ref()
            .is_some_and(|streaming| streaming.active_boundary.is_some())
        {
            return Err(super::streaming_boundary_error(
                "body_end",
                "body ended while a boundary body was still rendering",
            ));
        }
        if !self.open_spans.is_empty() {
            return Err(malformed_span_signal_error(
                "component span",
                "body ended before every component span closed",
            ));
        }
        if !context
            .streaming
            .as_ref()
            .is_some_and(|streaming| streaming.body_inject_emitted)
        {
            if let Some(html) = context.body_inject {
                context.writer.write(html)?;
            }
            if let Some(html) = context.state_inject.body_end {
                context.writer.write(html)?;
            }
            streaming_state(context)?.body_inject_emitted = true;
        }
        Ok(())
    }

    fn evaluate_boundary_key(
        &self,
        boundary: &CompactBoundary,
        handler: &WebUIHandler,
        context: &WebUIProcessContext<'_, '_, '_>,
    ) -> Result<Option<BoundaryKey>> {
        if boundary.key.is_empty() {
            return Ok(None);
        }
        let raw = context.protocol.str(boundary.key);
        let bname = context.protocol.str(boundary.name);
        let path = boundary_key_path(raw);
        let Some(value) = handler.resolve_value_owned(path, context) else {
            return Err(invalid_boundary_key_error(
                boundary.declaration_id,
                bname,
                "the expression did not resolve",
            ));
        };
        match value {
            webui_state::OwnedValue::Str(value) => {
                Ok(Some(BoundaryKey::String(value.into_string())))
            }
            webui_state::OwnedValue::Int(v) => {
                #[cfg(feature = "serde-json")]
                {
                    Ok(Some(BoundaryKey::Number(v.into())))
                }
                #[cfg(not(feature = "serde-json"))]
                {
                    Ok(Some(BoundaryKey::Number(webui_state::OwnedNumber::Int(v))))
                }
            }
            webui_state::OwnedValue::Uint(v) => {
                #[cfg(feature = "serde-json")]
                {
                    Ok(Some(BoundaryKey::Number(v.into())))
                }
                #[cfg(not(feature = "serde-json"))]
                {
                    Ok(Some(BoundaryKey::Number(webui_state::OwnedNumber::Uint(v))))
                }
            }
            webui_state::OwnedValue::Float(v) => {
                #[cfg(feature = "serde-json")]
                {
                    serde_json::Number::from_f64(v)
                        .map(|n| Some(BoundaryKey::Number(n)))
                        .ok_or_else(|| {
                            invalid_boundary_key_error(
                                boundary.declaration_id,
                                bname,
                                "the expression resolved to a non-finite number",
                            )
                        })
                }
                #[cfg(not(feature = "serde-json"))]
                {
                    webui_state::OwnedNumber::from_f64(v)
                        .map(|n| Some(BoundaryKey::Number(n)))
                        .ok_or_else(|| {
                            invalid_boundary_key_error(
                                boundary.declaration_id,
                                bname,
                                "the expression resolved to a non-finite number",
                            )
                        })
                }
            }
            _ => Err(invalid_boundary_key_error(
                boundary.declaration_id,
                bname,
                "the expression resolved to a non-number/non-string value",
            )),
        }
    }

    fn finish_boundary(
        &mut self,
        declaration_id: u32,
        handler: &WebUIHandler,
        context: &mut WebUIProcessContext<'_, '_, '_>,
    ) -> Result<()> {
        let Some(active) = self.active.take() else {
            return Err(boundary_order_error(
                "boundary",
                "a boundary end marker has no active occurrence",
            ));
        };
        if active.declaration_id != declaration_id
            || streaming_state(context)?.active_boundary != Some(active.instance_id.raw())
        {
            return Err(boundary_order_error(
                "boundary",
                "the active boundary occurrence changed before its body completed",
            ));
        }
        if active.deferred {
            // The outer deferred-commit step hoists preloads, decides whether
            // the boundary is scriptless, wraps `<template for="wb{id}">`, and
            // emits any checkpoint record onto the real transport writer.
            return Ok(());
        }
        let light_virtual_css = context.virtual_ssr.take_light_style_rules();
        crate::virtual_ssr::write_virtual_ssr_style_tag(
            context.writer,
            context.nonce,
            false,
            &light_virtual_css,
        )?;
        super::write_range_marker(context.writer, "<!--/wb:", active.instance_id.raw())?;
        let enclosing_span_instance_id = streaming_state(context)?.current_span;
        handler.emit_streaming_range_record(
            RangeRecord::Boundary {
                instance_id: active.instance_id.raw(),
                declaration_id: active.declaration_id,
                enclosing_span_instance_id,
                enclosing_span_tag: None,
                updatable: active.mode == BoundaryMode::Updatable,
                deferred: false,
            },
            context,
        )?;
        increment_streaming_record_sequence("boundary", streaming_state(context)?)?;
        streaming_state(context)?.active_boundary = None;
        self.record_committed_boundary(active.instance_id, active.mode)
    }

    fn start_span(
        &mut self,
        tag: &str,
        context: &mut WebUIProcessContext<'_, '_, '_>,
    ) -> Result<()> {
        let id = self.open_span(tag, context, true)?;
        streaming_state(context)?.pending_span_host = Some(id.raw());
        Ok(())
    }

    fn open_span(
        &mut self,
        tag: &str,
        context: &mut WebUIProcessContext<'_, '_, '_>,
        write_marker: bool,
    ) -> Result<SpanInstanceId> {
        if tag.is_empty() {
            return Err(malformed_span_signal_error(
                SPAN_START_PREFIX,
                "component span start is missing its tag",
            ));
        }
        if self.open_spans.len() >= MAX_SPAN_NESTING {
            return Err(span_nesting_error(MAX_SPAN_NESTING));
        }
        let id = SpanInstanceId::new(self.next_span_id);
        self.next_span_id = self
            .next_span_id
            .checked_add(1)
            .ok_or_else(span_id_overflow_error)?;
        if write_marker {
            super::write_range_marker(context.writer, "<!--ws:", id.raw())?;
        }
        let mut capture = self
            .capture_pool
            .pop()
            .unwrap_or_else(|| RecordCapture::new(self.component_count));
        capture.clear();
        self.open_spans.push(OpenSpan {
            id,
            tag: tag.into(),
            capture,
            deferred_boundaries: 0,
            outlet_depth: self.outlet_depth,
        });
        Ok(id)
    }

    fn finish_span(
        &mut self,
        tag: &str,
        handler: &WebUIHandler,
        context: &mut WebUIProcessContext<'_, '_, '_>,
    ) -> Result<()> {
        let Some(mut span) = self.open_spans.pop() else {
            return Err(malformed_span_signal_error(
                tag,
                "component span end has no matching start",
            ));
        };
        if span.tag.as_ref() != tag {
            return Err(malformed_span_signal_error(
                tag,
                "component span end does not match the innermost open host",
            ));
        }
        if streaming_state(context)?.active_boundary.is_some() {
            return Err(malformed_span_signal_error(
                tag,
                "component host closed before its boundary body committed",
            ));
        }
        let light_virtual_css = context.virtual_ssr.take_light_style_rules();
        crate::virtual_ssr::write_virtual_ssr_style_tag(
            context.writer,
            context.nonce,
            false,
            &light_virtual_css,
        )?;
        super::write_range_marker(context.writer, "<!--/ws:", span.id.raw())?;
        streaming_state(context)?.swap_capture(&mut span.capture);
        let result = handler.emit_streaming_range_record(
            RangeRecord::Span {
                instance_id: span.id.raw(),
                pending_deferred: span.deferred_boundaries,
            },
            context,
        );
        streaming_state(context)?.swap_capture(&mut span.capture);
        result?;
        increment_streaming_record_sequence("span completion", streaming_state(context)?)?;
        streaming_state(context)?.current_span = self.open_spans.last().map(|open| open.id.raw());
        streaming_state(context)?.pending_span_host = None;
        if self.capture_pool.len() < CAPTURE_POOL_LIMIT {
            span.capture.clear();
            self.capture_pool.push(span.capture);
        }
        Ok(())
    }

    fn record_component(
        &mut self,
        tag: &str,
        context: &mut WebUIProcessContext<'_, '_, '_>,
    ) -> Result<()> {
        if context
            .streaming
            .as_ref()
            .is_some_and(|streaming| streaming.active_boundary.is_some())
        {
            record_checkpoint_tag(context, tag);
            return Ok(());
        }
        let Some(span) = self.open_spans.last_mut() else {
            return Err(super::error::streaming_root_outside_boundary_error(tag));
        };
        streaming_state(context)?.swap_capture(&mut span.capture);
        record_checkpoint_tag(context, tag);
        streaming_state(context)?.swap_capture(&mut span.capture);
        Ok(())
    }

    fn start_generated_component<'data>(
        &mut self,
        tag: Box<str>,
        handler: &WebUIHandler,
        protocol: &'data crate::Protocol,
        context: &mut WebUIProcessContext<'data, '_, '_>,
    ) -> Result<()> {
        let compact = protocol.protocol();
        #[cfg(feature = "shards")]
        let target = if let Some(res) = context.resident_shards {
            res.directory.slot(&tag).map(FragId)
        } else {
            compact.named_root(&tag)
        };
        #[cfg(not(feature = "shards"))]
        let target = compact.named_root(&tag);
        let target = target.ok_or_else(|| HandlerError::MissingFragment(tag.to_string()))?;
        let comp = compact.component_id(&tag).unwrap_or(CompId::NONE);
        let spanning = slot_contains_boundary(context, target);
        let enclosed = context.streaming.as_ref().is_some_and(|streaming| {
            streaming.active_boundary.is_some() || streaming.current_span.is_some()
        });
        if !spanning && !enclosed {
            return Err(super::error::streaming_root_outside_boundary_error(&tag));
        }
        if spanning {
            self.start_span(&tag, context)?;
        }
        context.writer.write("<")?;
        context.writer.write(&tag)?;
        if let Some(plugin) = context.plugin.as_ref() {
            #[cfg(feature = "serde-json")]
            crate::plugin::dispatch_route_component_state(
                plugin.as_ref(),
                (context.state, context.root_json_value),
                &context.materialized_route_state,
                context.writer,
            )?;
            #[cfg(not(feature = "serde-json"))]
            crate::plugin::dispatch_route_component_state(
                plugin.as_ref(),
                context.state,
                context.writer,
            )?;
        }
        write_interaction_marker(&tag, context)?;
        prepare_generated_streaming_root(&tag, context)?;
        context.writer.write(">")?;
        self.push(Frame::GeneratedComponentEnd { tag, spanning })?;
        self.begin_component(
            (target, comp),
            ComponentHostOrigin::HandlerGenerated {
                buffered_style_source: false,
            },
            (handler, protocol),
            context,
        )
    }

    fn render_route(
        &mut self,
        route: &CompactRoute,
        matched: Option<MatchedRoute>,
        protocol: &crate::Protocol,
        context: &mut WebUIProcessContext<'_, '_, '_>,
    ) -> Result<()> {
        let compact = protocol.protocol();
        context.writer.write("<webui-route path=\"")?;
        context.writer.write(compact.str(route.path))?;
        context.writer.write("\"")?;
        let comp_name = compact.str(route.target_name);
        if !comp_name.is_empty() {
            context.writer.write(" component=\"")?;
            context.writer.write(comp_name)?;
            context.writer.write("\"")?;
        }
        if route.exact() {
            context.writer.write(" exact")?;
        }
        crate::route_renderer::write_route_navigation_attrs(context.writer, compact, route)?;
        let Some(matched) = matched else {
            return context
                .writer
                .write(" style=\"display:none\"></webui-route>");
        };

        let route_index = context.route_chain_index;
        context.route_chain_index = context
            .route_chain_index
            .checked_add(1)
            .ok_or_else(route_chain_limit_error)?;
        context.writer.write(" data-ri=\"")?;
        crate::write_usize(context.writer, route_index)?;
        context.writer.write("\" active>")?;

        let next_base =
            if matched.preserve_base_on_zero && matched.route_match.consumed_segments == 0 {
                context.route_base.clone().into_owned()
            } else {
                crate::route_matcher::compute_route_base(
                    context.request_path,
                    matched.route_match.consumed_segments,
                )
            };
        let saved_route_base = std::mem::replace(&mut context.route_base, Cow::Owned(next_base))
            .into_owned()
            .into_boxed_str();
        let saved_route_children = std::mem::replace(
            &mut context.route_children,
            Cow::Owned(compact.route_child_indices(route).to_vec()),
        )
        .into_owned();
        self.push(Frame::RouteEnd(Box::new(RouteEndFrame {
            saved_route_base,
            saved_route_children,
        })))?;
        if !comp_name.is_empty() {
            self.push(Frame::GeneratedComponentStart {
                tag: comp_name.into(),
            })?;
        }
        if !route.content_frag.is_none() {
            self.push(Frame::EnterFragment(route.content_frag.0))?;
        }
        Ok(())
    }

    fn begin_outlet(&mut self, context: &mut WebUIProcessContext<'_, '_, '_>) -> Result<()> {
        let routes = std::mem::take(&mut context.route_children).into_owned();
        if routes.is_empty() {
            return Ok(());
        }
        let compact = context.protocol;
        let request_segments = crate::route_matcher::split_request_path(context.request_path);
        let mut best: Option<(usize, RouteMatch)> = None;
        for (index, &route_idx) in routes.iter().enumerate() {
            let Some(route) = compact.routes.get(route_idx as usize) else {
                continue;
            };
            if let Some(route_match) = crate::route_matcher::match_route_indexed_with_segments(
                context.route_index,
                compact.str(route.path),
                &context.route_base,
                &request_segments,
                route.exact(),
            ) {
                if best
                    .as_ref()
                    .is_none_or(|(_, current)| route_match.specificity > current.specificity)
                {
                    best = Some((index, route_match));
                }
            }
        }
        self.outlet_depth = self.outlet_depth.saturating_add(1);
        self.push(Frame::Outlet(Box::new(OutletFrame {
            routes,
            index: 0,
            best,
        })))
    }

    fn step_outlet(
        &mut self,
        mut frame: Box<OutletFrame>,
        handler: &WebUIHandler,
        protocol: &crate::Protocol,
        context: &mut WebUIProcessContext<'_, '_, '_>,
    ) -> Result<()> {
        if frame.index >= frame.routes.len() {
            self.outlet_depth = self.outlet_depth.saturating_sub(1);
            return Ok(());
        }
        let index = frame.index;
        frame.index += 1;
        let route_idx = frame.routes[index];
        let route_match = frame.best.as_ref().and_then(|(selected, route_match)| {
            (*selected == index).then(|| MatchedRoute {
                route_match: route_match.clone(),
                preserve_base_on_zero: true,
            })
        });
        self.push(Frame::Outlet(frame))?;
        let _ = handler;
        let route = &protocol.protocol().routes[route_idx as usize];
        self.render_route(route, route_match, protocol, context)
    }

    fn push(&mut self, frame: Frame) -> Result<()> {
        if self.frames.len() >= MAX_CONTINUATION_DEPTH {
            return Err(continuation_limit_error(MAX_CONTINUATION_DEPTH));
        }
        self.frames.push(frame);
        Ok(())
    }
}

/// Park a freshly entered record, pre-selecting its best route match only when
/// the compiled fragment list actually contains `<route>` children.
fn open_fragment(
    slot: u32,
    ops: &[CompactOp],
    has_routes: bool,
    context: &WebUIProcessContext<'_, '_, '_>,
) -> FragmentFrame {
    let best_route = if has_routes {
        crate::route_renderer::find_best_route_match(
            context.protocol,
            ops,
            context.request_path,
            &context.route_base,
            context.route_index,
        )
        .map(Box::new)
    } else {
        None
    };
    FragmentFrame {
        slot,
        index: 0,
        best_route,
    }
}

#[inline]
fn slot_contains_boundary(context: &WebUIProcessContext<'_, '_, '_>, target: FragId) -> bool {
    #[cfg(feature = "shards")]
    if let Some(res) = context.resident_shards {
        return res
            .directory
            .records
            .get(target.0 as usize)
            .is_some_and(|r| {
                (r.flags & webui_protocol::shards::SHARD_FLAG_CONTAINS_BOUNDARY) != 0
            });
    }
    (context.protocol.body.slot_flags(target.0 as usize) & SLOT_FLAG_CONTAINS_BOUNDARY) != 0
}

/// Borrow the owning [`webui_protocol::CompactBodyBlock`] and dense local slot
/// for a continuation frame.
#[allow(clippy::needless_lifetimes)]
fn slot_body<'a>(
    protocol: &'a crate::Protocol,
    #[cfg(feature = "shards")] resident: Option<&'a crate::shards::store::ResidentSnapshot>,
    slot: u32,
) -> Result<(&'a webui_protocol::CompactBodyBlock, usize)> {
    let fid = FragId(slot);
    #[cfg(feature = "shards")]
    let resolved = crate::resolve_slot_body(protocol.protocol(), resident, fid)?;
    #[cfg(not(feature = "shards"))]
    let resolved = crate::resolve_slot_body(protocol.protocol(), fid)?;
    resolved.ok_or_else(|| unknown_fragment_slot_error(slot))
}

#[cold]
#[inline(never)]
fn unknown_fragment_slot_error(slot: u32) -> HandlerError {
    HandlerError::Invariant(format!("continuation frame references unknown slot {slot}"))
}

#[cold]
#[inline(never)]
fn missing_if_condition_error() -> HandlerError {
    HandlerError::Rendering("if fragment is missing its condition".to_string())
}

#[cold]
#[inline(never)]
fn non_array_collection_error(collection: &str) -> HandlerError {
    HandlerError::TypeError(format!("collection `{collection}` is not an array"))
}

#[cold]
#[inline(never)]
fn route_chain_limit_error() -> HandlerError {
    HandlerError::Invariant("route chain index overflowed usize".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use webui_protocol::{
        web_ui_fragment::Fragment, FragmentList, WebUIFragment, WebUIFragmentBoundary,
        WebUIProtocol,
    };

    /// A hand-built protocol that puts a boundary in a repeat body is rejected
    /// by the VM rather than retained as resumable repeat state.
    ///
    /// The parser rejects this at build time, but the handler decodes protocols
    /// it did not build (FFI, WASM, cached artifacts), so the continuation
    /// defends the invariant it relies on.
    #[test]
    fn boundary_discovered_inside_a_repeat_is_rejected() {
        let fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::signal("$structural:head_start", true),
                        WebUIFragment::for_loop("item", "items", "for-1"),
                        WebUIFragment::signal("$structural:body_end", true),
                    ],
                    contains_boundary: true,
                },
            ),
            (
                "for-1".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment {
                        fragment: Some(Fragment::Boundary(Box::new(WebUIFragmentBoundary {
                            declaration_id: 0,
                            owner_fragment_id: "index.html".to_string(),
                            name: "row".to_string(),
                            key: None,
                            may_repeat: false,
                            fallback_fragment_id: String::new(),
                            deferrable: false,
                        }))),
                    }],
                    contains_boundary: true,
                },
            ),
        ]);
        let protocol = crate::Protocol::new(WebUIProtocol::new(fragments));
        let handler = WebUIHandler::new();
        let mut sink = super::super::BufferSink::default();
        let options = crate::RenderOptions::new("index.html", "/");
        let mut response = match handler.stream_response(&protocol, &options, &mut sink) {
            Ok(response) => response,
            Err(error) => panic!("building the response failed: {error}"),
        };
        let error = response
            .start(&serde_json::json!({ "items": [1, 2] }))
            .expect_err("a boundary inside a repeat must be rejected");
        assert!(
            error.to_string().contains("<for> repeat body"),
            "unexpected error: {error}"
        );
    }
}
