// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Public borrowed session API and shared owned continuation state.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;

#[cfg(feature = "serde-json")]
use serde_json::{Number, Value};
use webui_state::StateRef;
#[cfg(feature = "streaming-tape")]
use webui_state::{JsonTape, OwnedJsonTape};

#[cfg(any(feature = "serde-json", feature = "streaming-tape"))]
use super::error::state_update_type_error;
use super::error::{boundary_order_error, unresolved_deferred_boundaries_error};
use super::snapshot::SessionState;
use super::state::{
    increment_state_revision, increment_streaming_record_sequence, StreamingProgress,
    StreamingRenderState,
};
use super::vm::{ContinuationStatePlan, ContinuationVm, ResumeKind, StepGoal};
use super::StreamingSink;
use crate::plugin::HandlerPlugin;
use crate::route_handler::Protocol;
use crate::{
    FlushWriter, HandlerError, RenderOptions, ResponseWriter, Result, WebUIHandler,
    WebUIProcessContext,
};

/// Maximum continuation frames retained by one response.
pub const MAX_CONTINUATION_DEPTH: usize = 256;
/// Maximum nested unfinished component spans.
pub const MAX_SPAN_NESTING: usize = 32;
/// Maximum runtime boundary occurrences in one response.
pub const MAX_BOUNDARY_OCCURRENCES: usize = 512;
/// Maximum runtime boundary occurrences one response may commit as
/// [`BoundaryMode::Updatable`].
///
/// Mirrors the browser coordinator's retained-boundary cap: the client refuses
/// to retain a 129th updatable occurrence, so the server refuses to emit one
/// rather than stream a checkpoint the page would fail on.
pub(crate) const MAX_UPDATABLE_OCCURRENCES: usize = 128;
/// Maximum keyed runtime occurrences tracked for uniqueness.
pub const MAX_KEYED_INSTANCES: usize = 512;
/// Maximum top-level state keys retained by a continuation snapshot.
pub(crate) const MAX_FROZEN_STATE_KEYS: usize = 4_096;

/// Response-local runtime boundary occurrence identity.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct BoundaryInstanceId(u32);

impl BoundaryInstanceId {
    /// Rebuild an ID round-tripped through a host binding.
    #[must_use]
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    /// Return the wire integer.
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }

    pub(crate) fn index(self) -> Result<usize> {
        usize::try_from(self.0).map_err(|_| {
            HandlerError::Invariant("boundary instance ID does not fit usize".to_string())
        })
    }
}

/// Response-local generated component span identity.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SpanInstanceId(u32);

impl SpanInstanceId {
    /// Rebuild an ID round-tripped through a host binding.
    #[must_use]
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    /// Return the wire integer.
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }

    pub(crate) const fn new(raw: u32) -> Self {
        Self(raw)
    }
}

/// Valid evaluated key for a repeated boundary declaration.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum BoundaryKey {
    /// Authored key resolved to a JSON string.
    String(String),
    /// Authored key resolved to a finite JSON number.
    #[cfg(feature = "serde-json")]
    Number(Number),
    /// Authored key resolved to a finite JSON number.
    #[cfg(not(feature = "serde-json"))]
    Number(webui_state::OwnedNumber),
}

impl BoundaryKey {
    pub(crate) fn diagnostic(&self) -> String {
        match self {
            Self::String(value) => {
                let mut out = String::with_capacity(value.len() + 2);
                out.push('"');
                out.push_str(value);
                out.push('"');
                out
            }
            Self::Number(value) => value.to_string(),
        }
    }

    /// Exact total order consistent with `PartialEq`/`Eq` on `BoundaryKey`.
    pub(crate) fn cmp_key(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (self, other) {
            (Self::String(a), Self::String(b)) => a.cmp(b),
            (Self::String(_), Self::Number(_)) => Ordering::Less,
            (Self::Number(_), Self::String(_)) => Ordering::Greater,
            (Self::Number(a), Self::Number(b)) => Self::cmp_number(a, b),
        }
    }

    #[cfg(feature = "serde-json")]
    fn cmp_number(a: &Number, b: &Number) -> std::cmp::Ordering {
        let key = |n: &Number| -> (u8, u64) {
            if let Some(u) = n.as_u64() {
                (0, u)
            } else if let Some(i) = n.as_i64() {
                (1, i.cast_unsigned() ^ (1u64 << 63))
            } else {
                let f = n.as_f64().unwrap_or(0.0);
                // `serde_json::Number` compares floats with `==`, where `-0.0 == 0.0`.
                (2, if f == 0.0 { 0 } else { f.to_bits() })
            }
        };
        key(a).cmp(&key(b))
    }

    #[cfg(not(feature = "serde-json"))]
    fn cmp_number(
        a: &webui_state::OwnedNumber,
        b: &webui_state::OwnedNumber,
    ) -> std::cmp::Ordering {
        let key = |n: &webui_state::OwnedNumber| -> (u8, u64) {
            if let Some(u) = n.as_u64() {
                (0, u)
            } else if let Some(i) = n.as_i64() {
                (1, i.cast_unsigned() ^ (1u64 << 63))
            } else {
                (2, n.as_f64().map_or(0, f64::to_bits))
            }
        };
        key(a).cmp(&key(b))
    }
}

/// Borrowed or owned JSON state supplied to a streaming step.
///
/// `Value`, `&Value`, and `&Arc<Value>` convert implicitly, so callers use one
/// method name without losing ownership control.
#[cfg(feature = "serde-json")]
pub enum StreamingState<'a> {
    /// State retained by the caller; the session clones only its projection.
    Borrowed(&'a Value),
    /// State transferred to the session so changed subtrees can move.
    Owned(Value),
}

#[cfg(feature = "serde-json")]
impl<'a, T> From<&'a T> for StreamingState<'a>
where
    T: std::borrow::Borrow<Value> + ?Sized,
{
    fn from(state: &'a T) -> Self {
        Self::Borrowed(std::borrow::Borrow::borrow(state))
    }
}

#[cfg(feature = "serde-json")]
impl<'a, T> From<&'a mut T> for StreamingState<'a>
where
    T: std::borrow::Borrow<Value> + ?Sized,
{
    fn from(state: &'a mut T) -> Self {
        Self::Borrowed(std::borrow::Borrow::borrow(&*state))
    }
}

#[cfg(feature = "serde-json")]
impl From<Value> for StreamingState<'_> {
    fn from(state: Value) -> Self {
        Self::Owned(state)
    }
}

/// Internal state input covering both public `StreamingState` and tape-backed inputs.
pub(crate) enum SessionStateInput<'a> {
    #[cfg(all(not(feature = "serde-json"), not(feature = "streaming-tape")))]
    #[allow(dead_code)]
    Empty(std::marker::PhantomData<&'a ()>),
    #[cfg(feature = "serde-json")]
    Borrowed(&'a Value),
    #[cfg(feature = "serde-json")]
    Owned(Value),
    #[cfg(feature = "streaming-tape")]
    Tape(Arc<OwnedJsonTape>),
    #[cfg(feature = "streaming-tape")]
    BorrowedTape(JsonTape<'a>),
}

#[cfg(feature = "serde-json")]
impl<'a> From<StreamingState<'a>> for SessionStateInput<'a> {
    fn from(state: StreamingState<'a>) -> Self {
        match state {
            StreamingState::Borrowed(value) => Self::Borrowed(value),
            StreamingState::Owned(value) => Self::Owned(value),
        }
    }
}

/// Runtime occurrence returned when traversal suspends.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundaryDescriptor {
    /// Gapless response-local occurrence ID.
    pub instance_id: BoundaryInstanceId,
    /// Stable compiler declaration ID.
    pub declaration_id: u32,
    /// Entry or component template that owns the declaration.
    ///
    /// Interned per protocol, so producing a descriptor shares the compiled
    /// string instead of allocating a copy per occurrence.
    pub owner: Arc<str>,
    /// Free-form authored declaration name.
    ///
    /// Interned per protocol alongside [`Self::owner`].
    pub name: Arc<str>,
    /// Evaluated repeat key, when authored.
    pub key: Option<BoundaryKey>,
    /// True when this occurrence sits in a Document TreeScope HTML parent and
    /// may be deferred out of order via `advance()` and later resolved with
    /// `resume()` / `resume_current()`.
    pub deferrable: bool,
}

/// Whether a committed occurrence may receive later state updates.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BoundaryMode {
    /// Hydrate once and release boundary-local roots.
    Final,
    /// Retain live roots until terminal for later [`StreamingResponse::update`].
    Updatable,
}

/// Borrowed-writer result of one semantic streaming step.
///
/// The pair of fields names exactly one state:
///
/// | `boundary` | `done` | meaning |
/// |------------|--------|---------|
/// | `Some`     | `false`| the occurrence is waiting for [`StreamingResponse::resume`] |
/// | `None`     | `false`| the committed occurrence flushed; call [`StreamingResponse::advance`] |
/// | `None`     | `true` | the terminal record and writer end completed |
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StreamStatus {
    /// The next occurrence waiting for [`StreamingResponse::resume`].
    pub boundary: Option<BoundaryDescriptor>,
    /// True after the terminal record and writer end completed.
    pub done: bool,
}

/// A progressive response that writes directly through a [`FlushWriter`].
///
/// Steps alternate: [`Self::start`] writes the shell prefix and stops before
/// the first occurrence, [`Self::resume`] writes exactly one occurrence through
/// its checkpoint, and [`Self::advance`] writes the ordinary parent bytes that
/// follow it until the next occurrence or the terminal. Every step is one
/// independently writable, independently flushed segment.
pub struct StreamingResponse<'a, W: FlushWriter + ?Sized> {
    handler: &'a WebUIHandler,
    protocol: &'a Protocol,
    #[cfg(feature = "shards")]
    resident: Option<crate::shards::store::ResidentSnapshot>,
    options: RenderOptions<'a>,
    sink: StreamingSink<'a, W>,
    pub(crate) core: SessionCore,
}

impl WebUIHandler {
    /// Create a runtime-discovered progressive response.
    pub fn stream_response<'a, W: FlushWriter + ?Sized>(
        &'a self,
        protocol: &'a Protocol,
        options: &RenderOptions<'a>,
        writer: &'a mut W,
    ) -> Result<StreamingResponse<'a, W>> {
        self.create_streaming_response(protocol, options, writer, false)
    }

    /// Create an internal one-shot progressive response for `render_streaming`,
    /// skipping unused continuation state-plan construction.
    pub(super) fn stream_response_one_shot<'a, W: FlushWriter + ?Sized>(
        &'a self,
        protocol: &'a Protocol,
        options: &RenderOptions<'a>,
        writer: &'a mut W,
    ) -> Result<StreamingResponse<'a, W>> {
        self.create_streaming_response(protocol, options, writer, true)
    }

    fn create_streaming_response<'a, W: FlushWriter + ?Sized>(
        &'a self,
        protocol: &'a Protocol,
        options: &RenderOptions<'a>,
        writer: &'a mut W,
        one_shot: bool,
    ) -> Result<StreamingResponse<'a, W>> {
        protocol.ensure_style_metadata()?;
        #[cfg(feature = "prepared-locale")]
        if let Some(pack) = options.locale_pack {
            pack.check_build(protocol.build_id())?;
        }
        let _ = crate::route_handler::resolve_client_inventory(
            &protocol.protocol().build_id,
            options.inventory,
        )?;
        let client_style_inventory_bits = crate::route_handler::resolve_client_inventory(
            &protocol.protocol().build_id,
            options.style_inventory,
        )?;
        #[cfg(feature = "shards")]
        let resident = protocol.snapshot_for_route(
            options.entry_id,
            options.request_path,
            crate::shards::ShardPlanMode::Streaming,
        )?;
        let mut core = if one_shot {
            SessionCore::new_one_shot(self, protocol, options.entry_id)?
        } else {
            #[cfg(feature = "shards")]
            {
                SessionCore::new_with_resident(
                    self,
                    protocol,
                    options.entry_id,
                    options.request_path,
                    resident.as_ref(),
                )?
            }
            #[cfg(not(feature = "shards"))]
            {
                SessionCore::new(self, protocol, options.entry_id, options.request_path)?
            }
        };
        core.set_client_style_inventory(client_style_inventory_bits);
        Ok(StreamingResponse {
            handler: self,
            protocol,
            #[cfg(feature = "shards")]
            resident,
            options: RenderOptions {
                entry_id: options.entry_id,
                request_path: options.request_path,
                nonce: options.nonce,
                head_inject: options.head_inject,
                body_inject: options.body_inject,
                mpa_navigation: options.mpa_navigation,
                inventory: options.inventory,
                style_inventory: options.style_inventory,
                #[cfg(feature = "prepared-locale")]
                locale_pack: options.locale_pack,
            },
            sink: StreamingSink::new(writer),
            core,
        })
    }
}

impl<W: FlushWriter + ?Sized> StreamingResponse<'_, W> {
    /// Render until the first runtime boundary occurrence or terminal.
    ///
    /// Pass an owned [`Value`] to move it into the continuation, or a reference
    /// to retain caller ownership and clone only the required projection.
    #[cfg(feature = "serde-json")]
    pub fn start<'state>(
        &mut self,
        state: impl Into<StreamingState<'state>>,
    ) -> Result<StreamStatus> {
        let (core, call) = self.parts();
        core.start(call, state.into().into())
    }

    /// Render until the first runtime boundary occurrence or terminal using an
    /// immutable parsed JSON tape without allocating a `serde_json::Value` tree.
    #[cfg(feature = "streaming-tape")]
    pub fn start_tape(&mut self, state: Arc<OwnedJsonTape>) -> Result<StreamStatus> {
        let (core, call) = self.parts();
        core.start(call, SessionStateInput::Tape(state))
    }

    /// Commit the pending occurrence through its checkpoint, then stop.
    ///
    /// The bytes written by this call are exactly the occurrence's own record —
    /// no parent or tail bytes follow it — so the host can release the
    /// occurrence the moment it resolves. Call [`Self::advance`] next.
    ///
    /// [`BoundaryMode::Updatable`] is refused once the response has committed
    /// as many updatable occurrences as the browser retains. The refusal is
    /// raised before any byte or state moves, so the same occurrence stays
    /// pending and can be committed with [`BoundaryMode::Final`] instead.
    /// Pass an owned [`Value`] to move changed subtrees, or a reference to retain
    /// caller ownership. Use [`Self::resume_current`] when no state changed.
    #[cfg(feature = "serde-json")]
    pub fn resume<'state>(
        &mut self,
        instance_id: BoundaryInstanceId,
        state: impl Into<StreamingState<'state>>,
        mode: BoundaryMode,
    ) -> Result<StreamStatus> {
        let (core, call) = self.parts();
        core.resume(call, instance_id, state.into().into(), mode)
    }

    /// Commit the pending occurrence using an immutable parsed JSON tape.
    #[cfg(feature = "streaming-tape")]
    pub fn resume_tape(
        &mut self,
        instance_id: BoundaryInstanceId,
        state: Arc<OwnedJsonTape>,
        mode: BoundaryMode,
    ) -> Result<StreamStatus> {
        let (core, call) = self.parts();
        core.resume(call, instance_id, SessionStateInput::Tape(state), mode)
    }

    /// Commit the pending occurrence using a borrowed JSON tape.
    ///
    /// Allows callers backed by a reusable scratch tape buffer to diff and
    /// overlay state changes without allocating a per-call [`OwnedJsonTape`].
    #[cfg(feature = "streaming-tape")]
    pub fn resume_borrowed_tape(
        &mut self,
        instance_id: BoundaryInstanceId,
        state: JsonTape<'_>,
        mode: BoundaryMode,
    ) -> Result<StreamStatus> {
        let (core, call) = self.parts();
        core.resume(
            call,
            instance_id,
            SessionStateInput::BorrowedTape(state),
            mode,
        )
    }

    /// Commit the pending occurrence against the retained state snapshot.
    ///
    /// This preserves the checkpoint flush and async pause point while avoiding
    /// an overlay when no top-level state changed since the preceding step.
    pub fn resume_current(
        &mut self,
        instance_id: BoundaryInstanceId,
        mode: BoundaryMode,
    ) -> Result<StreamStatus> {
        let (core, call) = self.parts();
        core.resume_current(call, instance_id, mode)
    }

    /// Write the ordinary parent bytes that follow a committed occurrence.
    ///
    /// Valid only after [`Self::resume`]. Renders the shell until the next
    /// occurrence suspends or the terminal record completes.
    pub fn advance(&mut self) -> Result<StreamStatus> {
        let (core, call) = self.parts();
        core.advance(call)
    }

    /// Emit one projected state update for a committed updatable occurrence.
    ///
    /// Valid between [`Self::resume`] and [`Self::advance`] as well as after
    /// the response has moved on, so a host can revise the occurrence it just
    /// committed while the response is still open.
    #[cfg(feature = "serde-json")]
    pub fn update(&mut self, instance_id: BoundaryInstanceId, patch: &Value) -> Result<()> {
        let (core, call) = self.parts();
        core.update(call, instance_id, patch)
    }

    pub(crate) fn render_all<S: crate::StateSource + ?Sized>(&mut self, state: &S) -> Result<()> {
        let (core, call) = self.parts();
        #[cfg(feature = "serde-json")]
        let res = core.render_all(call, state.as_state_ref(), state.as_json_value());
        #[cfg(not(feature = "serde-json"))]
        let res = core.render_all(call, state.as_state_ref());
        res
    }

    /// Whether the response has emitted its terminal and ended its writer.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.core.done
    }

    /// Number of deferred boundary occurrences still waiting for `resume()` / `resume_current()`.
    #[must_use]
    pub fn deferred_count(&self) -> usize {
        self.core.vm.deferred_count()
    }

    /// Split the response into its continuation and one call's borrowed
    /// runtime, so every entry point shares the same wiring.
    fn parts(&mut self) -> (&mut SessionCore, SessionCall<'_, '_>) {
        let Self {
            handler,
            protocol,
            #[cfg(feature = "shards")]
            resident,
            options,
            sink,
            core,
        } = self;
        (
            core,
            SessionCall {
                handler,
                protocol,
                #[cfg(feature = "shards")]
                resident: resident.as_ref(),
                options,
                writer: sink,
            },
        )
    }
}

struct PersistentRenderState {
    local_vars: crate::ScopeMap,
    component_attrs: crate::ScopeMap,
    route_base: Option<String>,
    rendered_components: HashSet<String>,
    rendered_component_bits: [u64; 2],
    document_style_resources: HashSet<String>,
    shadow_style_roots: Vec<crate::ShadowStyleRoot>,
    plugin: Option<Box<dyn HandlerPlugin>>,
    route_children: crate::RouteChildren<'static>,
    head_end_emitted: bool,
    body_start_emitted: bool,
    component_asset_styles_emitted: bool,
    body_end_emitted: bool,
    route_chain_index: usize,
    route_chain: Option<Vec<crate::route_handler::RouteChainEntry>>,
    route_document_style_targets: Vec<bool>,
    reachable_components: Option<Vec<String>>,
    json_scratch: Vec<u8>,
    scope_pool: Vec<crate::ScopeMap>,
    virtual_ssr: crate::virtual_ssr::VirtualSsrState,
}

impl PersistentRenderState {
    fn new(plugin: Option<Box<dyn HandlerPlugin>>) -> Self {
        Self {
            local_vars: crate::ScopeMap::default(),
            component_attrs: crate::ScopeMap::default(),
            route_base: None,
            rendered_components: HashSet::new(),
            rendered_component_bits: [0u64; 2],
            document_style_resources: HashSet::new(),
            shadow_style_roots: Vec::new(),
            plugin,
            route_children: Cow::Owned(Vec::new()),
            head_end_emitted: false,
            body_start_emitted: false,
            component_asset_styles_emitted: false,
            body_end_emitted: false,
            route_chain_index: 0,
            route_chain: None,
            route_document_style_targets: Vec::new(),
            reachable_components: None,
            json_scratch: Vec::new(),
            scope_pool: Vec::new(),
            virtual_ssr: crate::virtual_ssr::VirtualSsrState::default(),
        }
    }
}

/// Maximum non-pack slack bytes allowed when pinning a superseded request tape
/// solely for `$webui.i18n`. Larger superseded tapes have only the raw
/// `$webui.i18n` span compacted into a standalone tape so the old request drops.
#[cfg(feature = "streaming-tape")]
const MAX_PINNED_I18N_TAPE_SLACK_BYTES: usize = 4096;

/// Immutable `$webui.i18n` locale pack pinned at streaming `start`.
///
/// Later `resume` overlays may update ordinary state (and non-i18n `$webui`
/// fields such as `assetBase`), but cannot replace or inject the document's
/// locale pack. Nonlocalized streams store `Absent` with zero allocation, and
/// tape-backed streams share the base `Arc<OwnedJsonTape>` until a rebase would
/// leave disproportionate superseded request bytes pinned.
enum FrozenI18nPack {
    Unset,
    #[cfg(any(feature = "serde-json", feature = "streaming-tape"))]
    Absent,
    #[cfg(feature = "streaming-tape")]
    Tape(Arc<OwnedJsonTape>),
    #[cfg(feature = "streaming-tape")]
    StandaloneTape(Box<OwnedJsonTape>),
    #[cfg(feature = "serde-json")]
    Json(Value),
}

impl FrozenI18nPack {
    #[cfg(any(feature = "serde-json", feature = "streaming-tape"))]
    fn capture(state: &mut SessionState) -> Self {
        #[cfg(feature = "serde-json")]
        if let Some(pack) = state.take_json_i18n() {
            return Self::Json(pack);
        }
        #[cfg(feature = "streaming-tape")]
        if let Some(tape) = state.retained_base_tape() {
            if crate::i18n::ResolvedLocalePack::source(tape.root()).is_some() {
                return Self::Tape(Arc::clone(tape));
            }
        }
        Self::Absent
    }

    /// Release a superseded request tape after `state` rebases onto a new base
    /// tape when pinning the old tape would retain disproportionate slack.
    #[cfg(feature = "streaming-tape")]
    fn release_superseded_tape(&mut self, state: &SessionState) -> Result<()> {
        let Self::Tape(tape) = self else {
            return Ok(());
        };
        if state
            .retained_base_tape()
            .is_some_and(|base| Arc::ptr_eq(base, tape))
        {
            return Ok(());
        }
        let Some(raw_pack) = tape
            .root()
            .as_object()
            .and_then(|root| root.get(crate::STATE_INJECT_KEY))
            .and_then(StateRef::as_object)
            .and_then(|webui| webui.get_raw_json("i18n"))
        else {
            return Err(HandlerError::Invariant(
                "lost pinned streaming locale pack".into(),
            ));
        };
        let slack = tape.raw_json().len().saturating_sub(raw_pack.len());
        if slack <= MAX_PINNED_I18N_TAPE_SLACK_BYTES && slack.saturating_mul(4) <= raw_pack.len() {
            return Ok(());
        }
        let compact = OwnedJsonTape::parse_str(raw_pack)
            .map_err(super::snapshot::borrowed_tape_parse_error)?;
        *self = Self::StandaloneTape(Box::new(compact));
        Ok(())
    }

    fn as_pack_source(&self) -> Option<StateRef<'_>> {
        match self {
            Self::Unset => None,
            #[cfg(any(feature = "serde-json", feature = "streaming-tape"))]
            Self::Absent => Some(StateRef::null()),
            #[cfg(feature = "streaming-tape")]
            Self::Tape(tape) => Some(
                crate::i18n::ResolvedLocalePack::source(tape.root()).unwrap_or_else(StateRef::null),
            ),
            #[cfg(feature = "streaming-tape")]
            Self::StandaloneTape(tape) => Some(tape.root()),
            #[cfg(feature = "serde-json")]
            Self::Json(value) => Some(StateRef::from_json_value(value)),
        }
    }
}

#[derive(Clone, Copy)]
struct StepState<'state> {
    state_ref: StateRef<'state>,
    i18n_pack_source: Option<StateRef<'state>>,
    #[cfg(feature = "serde-json")]
    root_json_value: Option<&'state Value>,
}

pub(crate) struct SessionCore {
    pub(crate) vm: ContinuationVm,
    state_plan: Option<Arc<ContinuationStatePlan>>,
    frozen_state: SessionState,
    frozen_i18n: FrozenI18nPack,
    started: bool,
    pub(crate) done: bool,
    failed: bool,
    /// True between a committed occurrence and the `advance` that writes the
    /// parent bytes following it.
    awaiting_advance: bool,
    render: PersistentRenderState,
    streaming: StreamingProgress,
    deferred_scratch: Option<Box<DeferredScratch>>,
}

#[derive(Default)]
struct DeferredScratch {
    body: String,
    hoisted_links: String,
    hoisted_omitted: Vec<std::ops::Range<usize>>,
}

pub(crate) struct SessionCall<'call, 'data> {
    pub(crate) handler: &'call WebUIHandler,
    pub(crate) protocol: &'data Protocol,
    #[cfg(feature = "shards")]
    pub(crate) resident: Option<&'data crate::shards::store::ResidentSnapshot>,
    pub(crate) options: &'call RenderOptions<'data>,
    pub(crate) writer: &'call mut dyn ResponseWriter,
}

impl SessionCore {
    pub(crate) fn set_client_style_inventory(&mut self, style_inv: Vec<u8>) {
        self.streaming.client_style_inventory_bits = style_inv;
    }

    #[cfg(not(feature = "shards"))]
    pub(crate) fn new(
        handler: &WebUIHandler,
        protocol: &Protocol,
        entry_id: &str,
        request_path: &str,
    ) -> Result<Self> {
        let entry_slot = protocol
            .fragment_slot(entry_id)
            .ok_or_else(|| HandlerError::MissingFragment(entry_id.to_string()))?;
        let render = PersistentRenderState::new(handler.plugin_factory.map(|factory| factory()));
        let reads_route_state = render
            .plugin
            .as_ref()
            .is_some_and(|p| p.reads_route_component_state());
        let mut state_plan =
            protocol.continuation_state_plan_at_slot(entry_id, entry_slot, request_path)?;
        if state_plan.has_route_host && reads_route_state && !state_plan.requires_full_state {
            state_plan = ContinuationStatePlan::full_state_for_route_plugin();
        }
        Ok(Self::from_parts(
            protocol,
            entry_slot,
            render,
            Some(state_plan),
        ))
    }

    #[cfg(feature = "shards")]
    pub(crate) fn new_with_resident(
        handler: &WebUIHandler,
        protocol: &Protocol,
        entry_id: &str,
        request_path: &str,
        resident: Option<&crate::shards::store::ResidentSnapshot>,
    ) -> Result<Self> {
        let entry_slot = protocol
            .fragment_slot(entry_id)
            .ok_or_else(|| HandlerError::MissingFragment(entry_id.to_string()))?;
        let render = PersistentRenderState::new(handler.plugin_factory.map(|factory| factory()));
        let reads_route_state = render
            .plugin
            .as_ref()
            .is_some_and(|p| p.reads_route_component_state());
        let mut state_plan = if let Some(snap) = resident {
            crate::streaming::state_plan::PreparedContinuationStatePlan::new_for_request_with_resident(
                protocol,
                entry_id,
                request_path,
                snap,
            )
            .resolve()
            .map(Arc::clone)?
        } else {
            protocol.continuation_state_plan_at_slot(entry_id, entry_slot, request_path)?
        };
        if state_plan.has_route_host && reads_route_state && !state_plan.requires_full_state {
            state_plan = ContinuationStatePlan::full_state_for_route_plugin();
        }
        Ok(Self::from_parts(
            protocol,
            entry_slot,
            render,
            Some(state_plan),
        ))
    }

    pub(crate) fn new_one_shot(
        handler: &WebUIHandler,
        protocol: &Protocol,
        entry_id: &str,
    ) -> Result<Self> {
        let entry_slot = protocol
            .fragment_slot(entry_id)
            .ok_or_else(|| HandlerError::MissingFragment(entry_id.to_string()))?;
        let render = PersistentRenderState::new(handler.plugin_factory.map(|factory| factory()));
        Ok(Self::from_parts(protocol, entry_slot, render, None))
    }

    fn from_parts(
        protocol: &Protocol,
        entry_slot: u32,
        render: PersistentRenderState,
        state_plan: Option<Arc<ContinuationStatePlan>>,
    ) -> Self {
        let component_count = protocol.component_index().len();
        Self {
            vm: ContinuationVm::new_at_slot(entry_slot, component_count),
            state_plan,
            frozen_state: SessionState::empty(),
            frozen_i18n: FrozenI18nPack::Unset,
            started: false,
            done: false,
            failed: false,
            awaiting_advance: false,
            render,
            streaming: StreamingProgress::new(
                component_count,
                protocol.style_resource_index().len(),
                protocol.check_streaming_root_openings(),
            ),
            deferred_scratch: None,
        }
    }

    #[cfg(any(feature = "serde-json", feature = "streaming-tape"))]
    pub(crate) fn start(
        &mut self,
        call: SessionCall<'_, '_>,
        state: SessionStateInput<'_>,
    ) -> Result<StreamStatus> {
        self.require_usable("start")?;
        if self.started {
            return Err(boundary_order_error(
                "start",
                "the streaming response has already started",
            ));
        }
        let plan = self.state_plan.as_ref().ok_or_else(|| {
            HandlerError::Invariant("streaming session is missing its state plan".to_string())
        })?;
        #[cfg(feature = "prepared-locale")]
        if call.options.locale_pack.is_some() {
            let root = match &state {
                #[cfg(feature = "serde-json")]
                SessionStateInput::Borrowed(value) => StateRef::from_json_value(value),
                #[cfg(feature = "serde-json")]
                SessionStateInput::Owned(value) => StateRef::from_json_value(value),
                #[cfg(feature = "streaming-tape")]
                SessionStateInput::Tape(tape) => tape.root(),
                #[cfg(feature = "streaming-tape")]
                SessionStateInput::BorrowedTape(tape) => tape.root(),
            };
            crate::i18n::ResolvedLocalePack::reject_duplicate(root)?;
        }
        self.frozen_state.init(state, plan)?;
        self.frozen_i18n = FrozenI18nPack::capture(&mut self.frozen_state);
        self.started = true;
        self.run_step(call, StepGoal::NextBoundary, None)
    }

    #[cfg(any(feature = "serde-json", feature = "streaming-tape"))]
    pub(crate) fn resume(
        &mut self,
        call: SessionCall<'_, '_>,
        instance_id: BoundaryInstanceId,
        state: SessionStateInput<'_>,
        mode: BoundaryMode,
    ) -> Result<StreamStatus> {
        self.resume_inner(call, instance_id, Some(state), mode)
    }

    #[cfg(feature = "streaming-tape")]
    pub(crate) fn retained_base_tape(&self) -> Option<&Arc<OwnedJsonTape>> {
        self.frozen_state.retained_base_tape()
    }

    #[cfg(feature = "streaming-tape")]
    #[inline]
    pub(crate) fn has_object_state(&self) -> bool {
        self.started && self.frozen_state.is_object_or_empty_projected()
    }

    pub(crate) fn resume_current(
        &mut self,
        call: SessionCall<'_, '_>,
        instance_id: BoundaryInstanceId,
        mode: BoundaryMode,
    ) -> Result<StreamStatus> {
        self.resume_inner(call, instance_id, None, mode)
    }

    fn resume_inner(
        &mut self,
        call: SessionCall<'_, '_>,
        instance_id: BoundaryInstanceId,
        state: Option<SessionStateInput<'_>>,
        mode: BoundaryMode,
    ) -> Result<StreamStatus> {
        self.require_resumable()?;
        let kind = self.vm.validate_resume(instance_id)?;
        self.vm.validate_resume_mode(mode)?;
        if let Some(state) = state {
            let plan = self.state_plan.as_ref().ok_or_else(|| {
                HandlerError::Invariant("streaming session is missing its state plan".to_string())
            })?;
            let changed = self.frozen_state.overlay_tracking(
                state,
                plan,
                &mut self.streaming.range_state.changed_keys,
            )?;
            #[cfg(feature = "streaming-tape")]
            self.frozen_i18n
                .release_superseded_tape(&self.frozen_state)?;
            self.record_state_change(changed)?;
        }
        match kind {
            ResumeKind::Inline => {
                self.run_step(call, StepGoal::CommitBoundary, Some((instance_id, mode)))
            }
            ResumeKind::Deferred => self.run_deferred_resume(call, instance_id, mode),
        }
    }

    pub(crate) fn advance(&mut self, call: SessionCall<'_, '_>) -> Result<StreamStatus> {
        self.require_usable("advance")?;
        self.require_started("advance")?;
        if self.done {
            return Err(boundary_order_error(
                "advance",
                "the streaming response has already completed",
            ));
        }
        if self.awaiting_advance {
            return self.run_step(call, StepGoal::NextBoundary, None);
        }
        if self.vm.has_pending() {
            self.vm.validate_defer()?;
            let handler = call.handler;
            let protocol = call.protocol;
            return self.execute_step(call, false, |vm, context| {
                vm.defer_pending(handler, protocol, context)?;
                let status = vm.advance(StepGoal::NextBoundary, handler, protocol, context)?;
                if !status.done {
                    context.writer.stream_flush()?;
                }
                Ok(status)
            });
        }
        if self.vm.is_at_body_end() {
            let remaining = self.vm.deferred_count();
            if remaining > 0 {
                return Err(unresolved_deferred_boundaries_error(remaining));
            }
            return self.run_step(call, StepGoal::NextBoundary, None);
        }
        Err(boundary_order_error(
            "advance",
            "there is no committed or pending boundary to advance past",
        ))
    }

    /// Render a one-shot streaming response in one prepared process context.
    ///
    /// The synchronous helper has no async host handoff, so retaining the
    /// caller's state borrow for the complete traversal avoids both a state clone
    /// and per-boundary context teardown, while coalescing transport flushes to
    /// committed `<boundary>` checkpoints and the terminal record.
    pub(crate) fn render_all(
        &mut self,
        call: SessionCall<'_, '_>,
        state: StateRef<'_>,
        #[cfg(feature = "serde-json")] json_value: Option<&Value>,
    ) -> Result<()> {
        self.require_usable("render_streaming")?;
        if self.started {
            return Err(boundary_order_error(
                "render_streaming",
                "the streaming response has already started",
            ));
        }
        #[cfg(feature = "prepared-locale")]
        if call.options.locale_pack.is_some() {
            crate::i18n::ResolvedLocalePack::reject_duplicate(state)?;
        }
        self.started = true;
        self.streaming.one_shot = true;
        let handler = call.handler;
        let protocol = call.protocol;
        let result = self.with_context(
            call,
            StepState {
                state_ref: state,
                i18n_pack_source: None,
                #[cfg(feature = "serde-json")]
                root_json_value: json_value,
            },
            |vm, context| {
                let mut status = vm.advance(StepGoal::NextBoundary, handler, protocol, context)?;
                while !status.done {
                    let Some(boundary) = status.boundary.as_ref() else {
                        return Err(HandlerError::Invariant(
                            "unfinished streaming step has no pending boundary".to_string(),
                        ));
                    };
                    vm.validate_resume(boundary.instance_id)?;
                    vm.validate_resume_mode(BoundaryMode::Final)?;
                    vm.begin_resume(boundary.instance_id, BoundaryMode::Final, context)?;
                    status = vm.advance(StepGoal::NextBoundary, handler, protocol, context)?;
                }
                Ok(())
            },
        );
        match result {
            Ok(()) if !self.render.shadow_style_roots.is_empty() => {
                self.failed = true;
                self.frozen_state = SessionState::empty();
                Err(HandlerError::Invariant(
                    "a Shadow CSS tree escaped its component instance".to_string(),
                ))
            }
            Ok(()) => {
                self.done = true;
                self.frozen_state = SessionState::empty();
                Ok(())
            }
            Err(error) => {
                self.failed = true;
                self.frozen_state = SessionState::empty();
                Err(error)
            }
        }
    }

    #[cfg(feature = "serde-json")]
    pub(crate) fn update(
        &mut self,
        call: SessionCall<'_, '_>,
        instance_id: BoundaryInstanceId,
        patch: &Value,
    ) -> Result<()> {
        self.update_state_ref(
            call,
            instance_id,
            StateRef::from_json_value(patch),
            Some(patch),
        )
    }

    #[cfg(feature = "streaming-tape")]
    pub(crate) fn update_borrowed_tape(
        &mut self,
        call: SessionCall<'_, '_>,
        instance_id: BoundaryInstanceId,
        patch: webui_state::JsonTape<'_>,
    ) -> Result<()> {
        self.update_state_ref(
            call,
            instance_id,
            webui_state::StateSource::as_state_ref(&patch),
            #[cfg(feature = "serde-json")]
            None,
        )
    }

    #[cfg(any(feature = "serde-json", feature = "streaming-tape"))]
    fn update_state_ref(
        &mut self,
        call: SessionCall<'_, '_>,
        instance_id: BoundaryInstanceId,
        patch: StateRef<'_>,
        #[cfg(feature = "serde-json")] json_patch: Option<&Value>,
    ) -> Result<()> {
        self.require_usable("update")?;
        self.require_started("update")?;
        if self.done {
            return Err(boundary_order_error(
                "update",
                "the streaming response has already completed",
            ));
        }
        if patch.as_object().is_none() {
            return Err(state_update_type_error());
        }
        let target = self.vm.validate_update(instance_id)?;
        let handler = call.handler;
        let result = self.with_context(
            call,
            StepState {
                state_ref: patch,
                i18n_pack_source: None,
                #[cfg(feature = "serde-json")]
                root_json_value: json_patch,
            },
            |_, context| {
                let sequence = super::streaming_state(context)?.next_record_sequence;
                handler.emit_streaming_state_update(sequence, target, context)?;
                increment_streaming_record_sequence("update", super::streaming_state(context)?)
            },
        );
        if result.is_err() {
            self.failed = true;
            self.frozen_state = SessionState::empty();
            self.frozen_i18n = FrozenI18nPack::Unset;
        }
        result
    }

    fn run_step(
        &mut self,
        call: SessionCall<'_, '_>,
        goal: StepGoal,
        resume: Option<(BoundaryInstanceId, BoundaryMode)>,
    ) -> Result<StreamStatus> {
        let handler = call.handler;
        let protocol = call.protocol;
        self.execute_step(call, goal == StepGoal::CommitBoundary, |vm, context| {
            if let Some((instance_id, mode)) = resume {
                vm.begin_resume(instance_id, mode, context)?;
            }
            let status = vm.advance(goal, handler, protocol, context)?;
            if !status.done {
                context.writer.stream_flush()?;
            }
            Ok(status)
        })
    }

    fn execute_step<'data>(
        &mut self,
        call: SessionCall<'_, 'data>,
        awaiting_advance_on_open: bool,
        operation: impl for<'state, 'output> FnOnce(
            &mut ContinuationVm,
            &mut WebUIProcessContext<'data, 'state, 'output>,
        ) -> Result<StreamStatus>,
    ) -> Result<StreamStatus> {
        let state = std::mem::replace(&mut self.frozen_state, SessionState::empty());
        let i18n = std::mem::replace(&mut self.frozen_i18n, FrozenI18nPack::Unset);
        let result = {
            let view = state.view();
            self.with_context(
                call,
                StepState {
                    state_ref: view.as_state_ref(),
                    i18n_pack_source: i18n.as_pack_source(),
                    #[cfg(feature = "serde-json")]
                    root_json_value: view.as_json_value(),
                },
                operation,
            )
        };
        match result {
            Ok(status) => {
                if status.done && !self.render.shadow_style_roots.is_empty() {
                    self.failed = true;
                    return Err(HandlerError::Invariant(
                        "a Shadow CSS tree escaped its component instance".to_string(),
                    ));
                }
                if !status.done {
                    self.frozen_state = state;
                    self.frozen_i18n = i18n;
                }
                self.done = status.done;
                self.awaiting_advance = awaiting_advance_on_open && !status.done;
                Ok(status)
            }
            Err(error) => {
                self.failed = true;
                Err(error)
            }
        }
    }

    #[inline(never)]
    fn run_deferred_resume(
        &mut self,
        call: SessionCall<'_, '_>,
        instance_id: BoundaryInstanceId,
        mode: BoundaryMode,
    ) -> Result<StreamStatus> {
        let deferred = self.vm.take_deferred(instance_id)?;
        let declaration_id = deferred.target.declaration_id;
        let state = std::mem::replace(&mut self.frozen_state, SessionState::empty());
        let i18n = std::mem::replace(&mut self.frozen_i18n, FrozenI18nPack::Unset);
        let SessionCall {
            handler,
            protocol,
            #[cfg(feature = "shards")]
            resident,
            options,
            writer: real_writer,
        } = call;

        let enclosing_span_instance_id = deferred.enclosing_span_instance_id;
        let enclosing_span_tag = deferred.enclosing_span_tag;
        let decl = protocol.boundary_declaration(declaration_id);
        let can_stream_direct = decl.is_some_and(|d| {
            !d.may_emit_link
                && (mode == BoundaryMode::Updatable
                    || enclosing_span_instance_id.is_some()
                    || d.hydration_class
                        != crate::route_handler::BoundaryHydrationClass::Conditional)
        });
        let static_scriptless = enclosing_span_instance_id.is_none()
            && can_stream_direct
            && mode == BoundaryMode::Final
            && decl.is_some_and(|d| {
                d.hydration_class == crate::route_handler::BoundaryHydrationClass::StaticScriptless
            });

        let saved_frames = self.vm.take_frames();
        let saved_local_vars = std::mem::replace(&mut self.render.local_vars, deferred.local_vars);
        let saved_route_base = std::mem::replace(
            &mut self.render.route_base,
            deferred.route_base.map(String::from),
        );
        let saved_route_children = std::mem::replace(
            &mut self.render.route_children,
            Cow::Owned(deferred.route_children),
        );
        let saved_style_scope = self.streaming.style_source_scope();
        self.streaming
            .restore_style_source_scope(deferred.style_source_scope);
        let saved_current_span =
            std::mem::replace(&mut self.streaming.current_span, enclosing_span_instance_id);
        let target = deferred.target;

        let commit_result = if can_stream_direct {
            let direct_call = SessionCall {
                handler,
                protocol,
                #[cfg(feature = "shards")]
                resident,
                options,
                writer: real_writer,
            };
            let view = state.view();
            self.with_context(
                direct_call,
                StepState {
                    state_ref: view.as_state_ref(),
                    i18n_pack_source: i18n.as_pack_source(),
                    #[cfg(feature = "serde-json")]
                    root_json_value: view.as_json_value(),
                },
                |vm, context| {
                    emit_deferred_direct(
                        vm,
                        context,
                        DirectDeferredArgs {
                            handler,
                            protocol,
                            target,
                            instance_id,
                            declaration_id,
                            enclosing_span_instance_id,
                            enclosing_span_tag: enclosing_span_tag.as_deref(),
                            mode,
                            static_scriptless,
                        },
                    )
                },
            )
        } else {
            let mut scratch = self.deferred_scratch.take().unwrap_or_default();
            scratch.body.clear();
            scratch.hoisted_links.clear();
            scratch.hoisted_omitted.clear();
            let body_buf = std::mem::take(&mut scratch.body);
            let mut dispatch = DeferredDispatchWriter::new(real_writer, body_buf);
            let dispatch_call = SessionCall {
                handler,
                protocol,
                #[cfg(feature = "shards")]
                resident,
                options,
                writer: &mut dispatch,
            };
            let view = state.view();
            let res = self.with_context(
                dispatch_call,
                StepState {
                    state_ref: view.as_state_ref(),
                    i18n_pack_source: i18n.as_pack_source(),
                    #[cfg(feature = "serde-json")]
                    root_json_value: view.as_json_value(),
                },
                |vm, context| {
                    vm.begin_deferred_body(target, mode, context)?;
                    let step = vm.advance(StepGoal::CommitBoundary, handler, protocol, context)?;
                    if step.done || step.boundary.is_some() {
                        return Err(HandlerError::Invariant(
                            "deferred boundary body did not stop at its end marker".to_string(),
                        ));
                    }
                    let body = context.writer.stream_take_deferred_body().ok_or_else(|| {
                        HandlerError::Invariant(
                            "deferred dispatch writer lost its body buffer".to_string(),
                        )
                    })?;
                    let emit_res = emit_deferred_patch(
                        vm,
                        context,
                        DeferredPatchArgs {
                            handler,
                            instance_id,
                            declaration_id,
                            enclosing_span_instance_id,
                            enclosing_span_tag: enclosing_span_tag.as_deref(),
                            mode,
                            body: &body,
                        },
                        (&mut scratch.hoisted_links, &mut scratch.hoisted_omitted),
                    );
                    scratch.body = body;
                    emit_res
                },
            );
            if scratch.body.capacity() == 0 {
                if let Some(body) = dispatch.body.take() {
                    scratch.body = body;
                }
            }
            if self.vm.deferred_count() > 0 {
                const MAX_RETAINED_DEFERRED_BODY_CAPACITY: usize = 8 * 1024;
                const MAX_RETAINED_HOISTED_LINKS_CAPACITY: usize = 2 * 1024;
                const MAX_RETAINED_OMITTED_RANGES_CAPACITY: usize = 32;
                scratch.body.clear();
                if scratch.body.capacity() > MAX_RETAINED_DEFERRED_BODY_CAPACITY {
                    scratch.body = String::new();
                }
                scratch.hoisted_links.clear();
                if scratch.hoisted_links.capacity() > MAX_RETAINED_HOISTED_LINKS_CAPACITY {
                    scratch.hoisted_links = String::new();
                }
                scratch.hoisted_omitted.clear();
                if scratch.hoisted_omitted.capacity() > MAX_RETAINED_OMITTED_RANGES_CAPACITY {
                    scratch.hoisted_omitted = Vec::new();
                }
                self.deferred_scratch = Some(scratch);
            }
            res
        };

        self.vm.restore_frames(saved_frames);
        let used_locals = std::mem::replace(&mut self.render.local_vars, saved_local_vars);
        crate::recycle_scope_map(&mut self.render.scope_pool, used_locals);
        self.render.route_base = saved_route_base;
        self.render.route_children = saved_route_children;
        self.streaming.restore_style_source_scope(saved_style_scope);
        self.streaming.current_span = saved_current_span;

        match commit_result {
            Ok(()) => {
                self.frozen_state = state;
                self.frozen_i18n = i18n;
                self.awaiting_advance = false;
                Ok(StreamStatus {
                    boundary: None,
                    done: false,
                })
            }
            Err(error) => {
                self.failed = true;
                Err(error)
            }
        }
    }

    fn record_state_change(&mut self, changed: bool) -> Result<()> {
        if changed {
            increment_state_revision(&mut self.streaming)?;
        }
        Ok(())
    }

    fn with_context<'data: 'state, 'state, T>(
        &mut self,
        call: SessionCall<'_, 'data>,
        step_state: StepState<'state>,
        operation: impl for<'output> FnOnce(
            &mut ContinuationVm,
            &mut WebUIProcessContext<'data, 'state, 'output>,
        ) -> Result<T>,
    ) -> Result<T> {
        let StepState {
            state_ref,
            i18n_pack_source,
            #[cfg(feature = "serde-json")]
            root_json_value,
        } = step_state;
        let SessionCall {
            protocol,
            #[cfg(feature = "shards")]
            resident,
            options,
            writer,
            ..
        } = call;
        let component_asset_style_manifest = protocol.component_asset_style_manifest()?;
        let state_inject = crate::StateInject::resolve(state_ref)?;
        let i18n_pack_source = i18n_pack_source.map(crate::i18n::LocalePackSource::Frozen);
        #[cfg(feature = "prepared-locale")]
        let i18n_pack_source = options
            .locale_pack
            .map(crate::i18n::LocalePackSource::Prepared)
            .or(i18n_pack_source);
        let render = &mut self.render;
        let mut streaming =
            StreamingRenderState::new(&mut self.streaming, protocol.component_reachability());
        let plugin = render.plugin.take();
        let plugin_hooks = plugin.as_ref().map_or(0, |p| p.active_hooks());
        let mut context = WebUIProcessContext {
            prepared_protocol: protocol,
            protocol: protocol.protocol(),
            body: &protocol.protocol().body,
            #[cfg(feature = "shards")]
            resident_shards: resident,
            component_asset_style_manifest,
            component_asset_style_links: protocol.component_asset_style_links(),
            component_asset_style_hrefs: protocol.component_asset_style_hrefs(),
            state: state_ref,
            #[cfg(feature = "serde-json")]
            root_json_value,
            #[cfg(feature = "serde-json")]
            materialized_route_state: std::cell::OnceCell::new(),
            writer,
            local_vars: std::mem::take(&mut render.local_vars),
            local_borrowed_vars: super::super::BorrowedScope::default(),
            loop_vars: Vec::new(),
            visible_loop_scope: super::super::VisibleLoopScope::EMPTY,
            component_attrs: std::mem::take(&mut render.component_attrs),
            component_borrowed_attrs: super::super::BorrowedScope::default(),
            collecting_component_attrs: false,
            request_path: options.request_path,
            route_base: render
                .route_base
                .take()
                .map_or(Cow::Borrowed("/"), Cow::Owned),
            rendered_components: std::mem::take(&mut render.rendered_components),
            rendered_component_bits: render.rendered_component_bits,
            plugin,
            plugin_hooks,
            route_children: std::mem::take(&mut render.route_children),
            entry_id: options.entry_id,
            nonce: options.nonce.filter(|nonce| !nonce.is_empty()),
            component_index: protocol.component_index(),
            style_resource_index: protocol.style_resource_index(),
            style_resources_requiring_escape: protocol.style_resources_requiring_escape(),
            inline_style_source_ineligible: protocol.inline_style_source_ineligible(),
            prepared_shadow_styles: protocol.prepared_shadow_styles(),
            style_chunk_index: protocol.style_chunk_index(),
            css_strategy_mask: protocol.css_strategy_mask(),
            head_inject: options.head_inject.filter(|html| !html.is_empty()),
            body_inject: options.body_inject.filter(|html| !html.is_empty()),
            mpa_navigation: options.mpa_navigation,
            mpa_route_patterns: options
                .mpa_navigation
                .and_then(|_| protocol.mpa_route_patterns(options.entry_id)),
            client_style_inventory: options.style_inventory.filter(|s| !s.is_empty()),
            has_style_only_inlined: protocol.has_style_only_inlined(),
            state_inject,
            locale_pack: None,
            i18n_pack_source,
            head_end_emitted: render.head_end_emitted,
            body_start_emitted: render.body_start_emitted,
            component_asset_styles_emitted: render.component_asset_styles_emitted,
            body_end_emitted: render.body_end_emitted,
            route_index: protocol.route_index(),
            route_chain_index: render.route_chain_index,
            route_chain: std::mem::take(&mut render.route_chain),
            route_document_style_targets: std::mem::take(&mut render.route_document_style_targets),
            reachable_components: std::mem::take(&mut render.reachable_components),
            streaming: Some(&mut streaming),
            json_scratch: std::mem::take(&mut render.json_scratch),
            scope_pool: std::mem::take(&mut render.scope_pool),
            document_style_resources: std::mem::take(&mut render.document_style_resources),
            buffered_style_source_scope: false,
            buffered_inline_style_sources: Vec::new(),
            shadow_style_roots: std::mem::take(&mut render.shadow_style_roots),
            borrowed_scope_pool: Vec::new(),
            virtual_ssr: std::mem::take(&mut render.virtual_ssr),
        };
        let result = operation(&mut self.vm, &mut context);
        render.virtual_ssr = std::mem::take(&mut context.virtual_ssr);
        render.local_vars = std::mem::take(&mut context.local_vars);
        render.component_attrs = std::mem::take(&mut context.component_attrs);
        render.route_base = match std::mem::replace(&mut context.route_base, Cow::Borrowed("/")) {
            Cow::Owned(base) => Some(base),
            Cow::Borrowed(_) => None,
        };
        render.rendered_components = std::mem::take(&mut context.rendered_components);
        render.rendered_component_bits = context.rendered_component_bits;
        render.plugin = context.plugin.take();
        render.route_children =
            Cow::Owned(std::mem::take(&mut context.route_children).into_owned());
        render.head_end_emitted = context.head_end_emitted;
        render.body_start_emitted = context.body_start_emitted;
        render.component_asset_styles_emitted = context.component_asset_styles_emitted;
        render.body_end_emitted = context.body_end_emitted;
        render.route_chain_index = context.route_chain_index;
        render.route_chain = std::mem::take(&mut context.route_chain);
        render.route_document_style_targets =
            std::mem::take(&mut context.route_document_style_targets);
        render.reachable_components = std::mem::take(&mut context.reachable_components);
        render.json_scratch = std::mem::take(&mut context.json_scratch);
        render.scope_pool = std::mem::take(&mut context.scope_pool);
        render.shadow_style_roots = std::mem::take(&mut context.shadow_style_roots);
        render.document_style_resources = std::mem::take(&mut context.document_style_resources);
        result
    }

    fn require_usable(&self, operation: &str) -> Result<()> {
        if self.failed {
            return Err(boundary_order_error(
                operation,
                "the session is poisoned by a previous render or transport failure; start a new response",
            ));
        }
        Ok(())
    }

    fn require_started(&self, operation: &str) -> Result<()> {
        if !self.started {
            return Err(boundary_order_error(
                operation,
                "start must be called before this operation",
            ));
        }
        Ok(())
    }

    /// Reject a `resume` that is out of order without writing a byte.
    ///
    /// Ordering is checked before any render work, so a rejected call leaves
    /// the response exactly as it was and the host can retry with the right
    /// instance ID or the missing `advance`.
    fn require_resumable(&self) -> Result<()> {
        self.require_usable("resume")?;
        self.require_started("resume")?;
        if self.done {
            return Err(boundary_order_error(
                "resume",
                "the streaming response has already completed",
            ));
        }
        if self.awaiting_advance {
            return Err(boundary_order_error(
                "resume",
                "the previously committed boundary has not been advanced past; call advance \
                 before resuming the next occurrence",
            ));
        }
        Ok(())
    }
}

struct DeferredDispatchWriter<'a> {
    real: &'a mut dyn ResponseWriter,
    body: Option<String>,
}

impl<'a> DeferredDispatchWriter<'a> {
    fn new(real: &'a mut dyn ResponseWriter, body: String) -> Self {
        Self {
            real,
            body: Some(body),
        }
    }
}

impl ResponseWriter for DeferredDispatchWriter<'_> {
    fn write(&mut self, content: &str) -> Result<()> {
        match &mut self.body {
            Some(out) => {
                out.push_str(content);
                Ok(())
            }
            None => self.real.write(content),
        }
    }

    fn write_escaped(&mut self, content: &str) -> Result<()> {
        match &mut self.body {
            Some(out) => {
                crate::append_escaped_to_string(out, content);
                Ok(())
            }
            None => self.real.write_escaped(content),
        }
    }

    fn write_escaped_attribute(&mut self, name: &str, value: &str) -> Result<()> {
        match &mut self.body {
            Some(out) => {
                out.push(' ');
                out.push_str(name);
                out.push_str("=\"");
                crate::append_escaped_to_string(out, value);
                out.push('"');
                Ok(())
            }
            None => self.real.write_escaped_attribute(name, value),
        }
    }

    fn write_attribute(&mut self, name: &str, value: &str) -> Result<()> {
        match &mut self.body {
            Some(out) => {
                crate::response_writer::append_attribute_to_string(out, name, value);
                Ok(())
            }
            None => self.real.write_attribute(name, value),
        }
    }

    fn write_boolean_attribute(&mut self, name: &str) -> Result<()> {
        match &mut self.body {
            Some(out) => {
                crate::response_writer::append_boolean_attribute_to_string(out, name);
                Ok(())
            }
            None => self.real.write_boolean_attribute(name),
        }
    }

    fn write_component_style_link(
        &mut self,
        base: Option<&str>,
        href: &str,
        resource: &str,
    ) -> Result<()> {
        match &mut self.body {
            Some(out) => {
                crate::response_writer::append_component_style_link_to_string(
                    out, base, href, resource,
                );
                Ok(())
            }
            None => self.real.write_component_style_link(base, href, resource),
        }
    }

    fn end(&mut self) -> Result<()> {
        match self.body {
            Some(_) => Ok(()),
            None => self.real.end(),
        }
    }

    fn stream_flush(&mut self) -> Result<()> {
        match self.body {
            Some(_) => Ok(()),
            None => self.real.stream_flush(),
        }
    }

    fn stream_take_deferred_body(&mut self) -> Option<String> {
        self.body.take()
    }
}

struct DirectDeferredArgs<'a> {
    handler: &'a WebUIHandler,
    protocol: &'a Protocol,
    target: super::vm::DeferredBodyTarget,
    instance_id: BoundaryInstanceId,
    declaration_id: u32,
    enclosing_span_instance_id: Option<u32>,
    enclosing_span_tag: Option<&'a str>,
    mode: BoundaryMode,
    static_scriptless: bool,
}

#[inline(never)]
fn emit_deferred_direct<'data>(
    vm: &mut ContinuationVm,
    context: &mut WebUIProcessContext<'data, '_, '_>,
    args: DirectDeferredArgs<'data>,
) -> Result<()> {
    let raw_id = args.instance_id.raw();
    if args.static_scriptless {
        super::write_id_wrapped(context.writer, "<template for=\"wb", raw_id, "\">")?;
    } else {
        let mut marker = super::MarkerBuffer::new();
        marker.push_str("<template for=\"wb")?;
        marker.push_usize(raw_id as usize)?;
        marker.push_str("\"><!--wb:")?;
        marker.push_usize(raw_id as usize)?;
        marker.push_str("-->")?;
        marker.flush_to(context.writer)?;
    }

    vm.begin_deferred_body(args.target, args.mode, context)?;
    let step = vm.advance(
        StepGoal::CommitBoundary,
        args.handler,
        args.protocol,
        context,
    )?;
    if step.done || step.boundary.is_some() {
        return Err(HandlerError::Invariant(
            "deferred boundary body did not stop at its end marker".to_string(),
        ));
    }

    if args.static_scriptless {
        context.writer.write("</template>\n")?;
        let streaming = super::streaming_state(context)?;
        streaming.inline_style_sources.clear();
        streaming.active_boundary = None;
        super::flush_streaming_transport(context)?;
    } else {
        let light_virtual_css = context.virtual_ssr.take_light_style_rules();
        crate::virtual_ssr::write_virtual_ssr_style_tag(
            context.writer,
            context.nonce,
            false,
            &light_virtual_css,
        )?;
        super::write_range_marker(context.writer, "<!--/wb:", raw_id)?;
        args.handler.emit_streaming_range_record(
            super::checkpoint::RangeRecord::Boundary {
                instance_id: raw_id,
                declaration_id: args.declaration_id,
                enclosing_span_instance_id: args.enclosing_span_instance_id,
                enclosing_span_tag: args.enclosing_span_tag,
                updatable: args.mode == BoundaryMode::Updatable,
                deferred: true,
            },
            context,
        )?;
        increment_streaming_record_sequence("boundary", super::streaming_state(context)?)?;
        super::streaming_state(context)?.active_boundary = None;
    }
    vm.record_committed_boundary(args.instance_id, args.mode)
}

struct DeferredPatchArgs<'a> {
    handler: &'a WebUIHandler,
    instance_id: BoundaryInstanceId,
    declaration_id: u32,
    enclosing_span_instance_id: Option<u32>,
    enclosing_span_tag: Option<&'a str>,
    mode: BoundaryMode,
    body: &'a str,
}

#[inline(never)]
fn emit_deferred_patch(
    vm: &mut ContinuationVm,
    context: &mut WebUIProcessContext<'_, '_, '_>,
    args: DeferredPatchArgs<'_>,
    scratch: (&mut String, &mut Vec<std::ops::Range<usize>>),
) -> Result<()> {
    let (hoisted_links, omitted_ranges) = scratch;
    super::preload_hoist::extract_hoisted_links(
        args.body,
        context.nonce,
        hoisted_links,
        omitted_ranges,
    );
    let light_virtual_css = context.virtual_ssr.take_light_style_rules();
    let has_virtual_seeds = context.virtual_ssr.has_seeds();
    let scriptless = args.enclosing_span_instance_id.is_none()
        && args.mode == BoundaryMode::Final
        && super::streaming_state(context)?.checkpoint_tags.is_empty()
        && !has_virtual_seeds
        && light_virtual_css.is_empty();

    if !hoisted_links.is_empty() {
        context.writer.write(hoisted_links)?;
    }
    super::write_id_wrapped(
        context.writer,
        "<template for=\"wb",
        args.instance_id.raw(),
        "\">",
    )?;
    if scriptless {
        super::preload_hoist::write_body_excluding_ranges(
            context.writer,
            args.body,
            omitted_ranges,
        )?;
        // Trailing newline ensures `tpl.nextSibling` is immediately non-null on
        // non-DPU browsers when `</template>` closes on an open HTTP stream.
        context.writer.write("</template>\n")?;
        let streaming = super::streaming_state(context)?;
        streaming.inline_style_sources.clear();
        streaming.active_boundary = None;
        super::flush_streaming_transport(context)?;
    } else {
        super::write_range_marker(context.writer, "<!--wb:", args.instance_id.raw())?;
        super::preload_hoist::write_body_excluding_ranges(
            context.writer,
            args.body,
            omitted_ranges,
        )?;
        crate::virtual_ssr::write_virtual_ssr_style_tag(
            context.writer,
            context.nonce,
            false,
            &light_virtual_css,
        )?;
        super::write_range_marker(context.writer, "<!--/wb:", args.instance_id.raw())?;
        args.handler.emit_streaming_range_record(
            super::checkpoint::RangeRecord::Boundary {
                instance_id: args.instance_id.raw(),
                declaration_id: args.declaration_id,
                enclosing_span_instance_id: args.enclosing_span_instance_id,
                enclosing_span_tag: args.enclosing_span_tag,
                updatable: args.mode == BoundaryMode::Updatable,
                deferred: true,
            },
            context,
        )?;
        increment_streaming_record_sequence("boundary", super::streaming_state(context)?)?;
        super::streaming_state(context)?.active_boundary = None;
    }
    vm.record_committed_boundary(args.instance_id, args.mode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FlushWriter, ResponseWriter};
    use webui_parser::{ComponentRegistration, HtmlParser};
    use webui_protocol::{ComponentData, InitialStateStrategy, StateProjectionMode, WebUIProtocol};
    use webui_test_utils::test_json;

    const ISLAND_TAG: &str = "state-island";

    struct TestSink {
        output: String,
    }

    impl ResponseWriter for TestSink {
        fn write(&mut self, content: &str) -> Result<()> {
            self.output.push_str(content);
            Ok(())
        }

        fn end(&mut self) -> Result<()> {
            Ok(())
        }
    }

    impl FlushWriter for TestSink {
        fn flush(&mut self) -> Result<()> {
            Ok(())
        }
    }

    /// A sink whose bytes stay readable while the response holds it, so a test
    /// can prove a refused step wrote nothing.
    #[derive(Clone, Default)]
    struct SharedSink(std::rc::Rc<std::cell::RefCell<String>>);

    impl ResponseWriter for SharedSink {
        fn write(&mut self, content: &str) -> Result<()> {
            self.0.borrow_mut().push_str(content);
            Ok(())
        }

        fn end(&mut self) -> Result<()> {
            Ok(())
        }
    }

    impl FlushWriter for SharedSink {
        fn flush(&mut self) -> Result<()> {
            Ok(())
        }
    }

    /// Build a parser-produced entry with `boundaries` runtime occurrences,
    /// each hosting one island component.
    fn boundary_protocol(boundaries: usize, hydration_mode: StateProjectionMode) -> Protocol {
        let mut html = String::from("<!doctype html><html><head></head><body>");
        for sequence in 0..boundaries {
            html.push_str("<boundary name=\"b");
            html.push_str(&sequence.to_string());
            html.push_str("\"><article><");
            html.push_str(ISLAND_TAG);
            html.push_str("></");
            html.push_str(ISLAND_TAG);
            html.push_str("></article></boundary>");
        }
        html.push_str("</body></html>");

        let mut parser = HtmlParser::new();
        match parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                ISLAND_TAG,
                "<button>{{title}}</button>",
                None,
                true,
            )) {
            Ok(()) => {}
            Err(error) => panic!("registering the island failed: {error}"),
        }
        if let Err(error) = parser.parse("index.html", &html) {
            panic!("parsing the streaming entry failed: {error}");
        }
        let mut document = WebUIProtocol::new(parser.into_fragment_records());
        document.initial_state_strategy = InitialStateStrategy::Components as i32;
        document.components.insert(
            ISLAND_TAG.to_string(),
            ComponentData {
                is_template_host: true,
                has_client_template: true,
                uses_shadow_dom: true,
                hydration_mode: hydration_mode as i32,
                hydration_keys: if matches!(hydration_mode, StateProjectionMode::Keys) {
                    vec!["count".to_string(), "title".to_string()]
                } else {
                    Vec::new()
                },
                ..Default::default()
            },
        );
        document.populate_style_closures(&["index.html"]);
        Protocol::new(document)
    }

    /// A state whose payload is large enough that a per-boundary copy would be
    /// unmistakable in both time and allocation.
    fn large_state(rows: usize) -> Value {
        let mut items = Vec::with_capacity(rows);
        for row in 0..rows {
            items.push(test_json!({
                "id": row,
                "label": format!("row-{row}"),
                "tags": ["alpha", "beta", "gamma"],
            }));
        }
        test_json!({
            "count": 42,
            "title": "large state",
            "rows": items,
        })
    }

    /// Heap address of the retained snapshot's `rows` buffer, or `None` when
    /// the snapshot does not hold it.
    fn rows_address(state: &Value) -> Option<usize> {
        state
            .get("rows")
            .and_then(Value::as_array)
            .map(|rows| rows.as_ptr().addr())
    }

    fn options<'a>() -> RenderOptions<'a> {
        RenderOptions::new("index.html", "/")
    }

    #[allow(clippy::disallowed_methods)]
    fn event_protocol(entry: &str, template: &str, whole: &[&str]) -> Protocol {
        use webui_parser::plugin::{webui::WebUIParserPlugin, ParserPluginArtifacts};

        let mut parser = HtmlParser::with_plugin(Box::new(WebUIParserPlugin::new()));
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(ISLAND_TAG, template, None, true))
            .unwrap();
        parser.parse("index.html", entry).unwrap();
        let ParserPluginArtifacts::ComponentTemplates(templates) =
            parser.take_plugin_artifacts().unwrap()
        else {
            panic!("expected compiled WebUI template");
        };
        let mut document = WebUIProtocol::new(parser.into_fragment_records());
        document.initial_state_strategy = InitialStateStrategy::Components as i32;
        for artifact in templates {
            let data = ComponentData {
                uses_shadow_dom: artifact.uses_shadow_dom,
                is_template_host: artifact.template_json.contains(r#""th":1"#),
                has_client_template: !artifact.template_json.is_empty(),
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: whole.iter().map(|key| (*key).to_owned()).collect(),
                ..Default::default()
            };
            for mut lazy in artifact.lazy_templates {
                lazy.data.inherit_owner_state(&data);
                document.client_fragments.insert(lazy.id, lazy.data);
            }
            document
                .hydration_reads
                .insert(artifact.tag_name.clone(), artifact.hydration_reads.unwrap());
            document.components.insert(artifact.tag_name, data);
        }
        document.populate_style_closures(&["index.html"]);
        Protocol::new(document)
    }

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn parked_streams_freeze_event_reads_not_their_unused_siblings() -> Result<()> {
        const STREAMS: usize = 16;
        let protocol = event_protocol(
            concat!(
                "<html><head></head><body>",
                r#"<boundary name="a"><state-island></state-island></boundary>"#,
                r#"<boundary name="b"><state-island></state-island></boundary>"#,
                "</body></html>",
            ),
            r#"<button @click="{open(selection.target.id)}">Select</button>"#,
            &[],
        );
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let options = options();
        let measure = |unused_bytes| -> Result<(usize, String)> {
            let mut sinks = std::array::from_fn::<_, STREAMS, _>(|_| SharedSink::default());
            let output = sinks[0].clone();
            let mut streams = Vec::with_capacity(STREAMS);
            for (index, sink) in sinks.iter_mut().enumerate() {
                let mut stream = handler.stream_response(&protocol, &options, sink)?;
                let input = test_json!({
                    "selection": { "target": { "id": "selected", "unused": "x".repeat(unused_bytes) } }
                });
                let first = if index % 2 == 0 {
                    stream.start(&input)?
                } else {
                    stream.start(input)?
                };
                let first = first.boundary.unwrap();
                stream.resume_current(first.instance_id, BoundaryMode::Updatable)?;
                assert!(stream.advance()?.boundary.is_some());
                streams.push(stream);
            }
            // Actual live String allocations under the affected root, not its
            // serialized length, process RSS, or the writer's capacity.
            let retained = streams
                .iter()
                .map(|stream| {
                    let target = &stream.core.frozen_state.as_json()["selection"]["target"];
                    assert_eq!(target["id"], "selected");
                    target
                        .as_object()
                        .unwrap()
                        .values()
                        .map(|value| match value {
                            Value::String(text) => text.capacity(),
                            _ => 0,
                        })
                        .sum::<usize>()
                })
                .sum();
            let wire = output.0.borrow().clone();
            Ok((retained, wire))
        };
        let (small, small_wire) = measure(0)?;
        let (large, large_wire) = measure(256 * 1024)?;
        assert!(small_wire.contains(r#""state":{"selection":{"target":{"id":"selected"}}}"#));
        assert!(large_wire == small_wire);
        eprintln!(
            "parked={STREAMS} frozen_string_bytes={small}/{large} wire_bytes={}",
            small_wire.len()
        );
        assert_eq!(large, small, "an unread sibling grew the parked streams");
        Ok(())
    }

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn owned_event_snapshot_reuses_root_and_nested_array_buffers() -> Result<()> {
        const ROWS: usize = 1_000_000;
        let protocol = event_protocol(
            r#"<html><head></head><body><boundary name="a"><state-island></state-island></boundary></body></html>"#,
            r#"<button @click="{open(rows.0.id, rows.10, rows.2.id, rows.0.absent, rows.0.empty, rows.length, meta.grid.1.2.length, meta.grid.1.10, meta.grid.1.10.id)}">Open</button>"#,
            &[],
        );
        let mut input = test_json!({"meta":{"grid":[42, null], "unused":true}});
        let mut rows = vec![Value::Null; ROWS];
        rows[0] = test_json!({"id":1,"unused":3,"empty":null});
        rows[2] = test_json!({"id":2,"unused":4});
        rows[10] = test_json!({"keep":"whole row"});
        rows[ROWS - 1] = test_json!({"discard":true});
        let mut inner = vec![Value::Null; 12];
        inner[2] = test_json!("word");
        inner[10] = test_json!({"id":10,"keep":"whole argument"});
        input["rows"] = Value::Array(rows);
        input["meta"]["grid"][1] = Value::Array(inner);
        let buffers = |value: &Value| {
            [
                &value["rows"],
                &value["meta"]["grid"],
                &value["meta"]["grid"][1],
            ]
            .map(|array| {
                let slots = array.as_array().unwrap();
                (slots.as_ptr().addr(), slots.len())
            })
        };
        let original = buffers(&input);
        let handler = WebUIHandler::new();
        let options = options();
        let mut borrowed_sink = SharedSink::default();
        let mut borrowed = handler.stream_response(&protocol, &options, &mut borrowed_sink)?;
        assert!(borrowed.start(&input)?.boundary.is_some());
        let mut owned_sink = SharedSink::default();
        let mut owned = handler.stream_response(&protocol, &options, &mut owned_sink)?;
        assert!(owned.start(input)?.boundary.is_some());
        let frozen = owned.core.frozen_state.as_json();
        assert!(
            frozen == borrowed.core.frozen_state.as_json(),
            "owned and borrowed projections differ"
        );
        assert_eq!(frozen["rows"][0], test_json!({"id":1,"empty":null}));
        assert_eq!(frozen["rows"][2], test_json!({"id":2}));
        assert_eq!(frozen["rows"][10], test_json!({"keep":"whole row"}));
        assert!(frozen["rows"][ROWS - 1].is_null());
        assert_eq!(frozen["meta"]["grid"][1][2], "word");
        assert_eq!(
            frozen["meta"]["grid"][1][10],
            test_json!({"id":10,"keep":"whole argument"})
        );
        let retained = buffers(frozen);
        assert_eq!(retained, original, "must reuse every owned array backing");
        let reused_slots: usize = retained.iter().map(|(_, len)| *len).sum();
        eprintln!(
            "reused {} array buffers, {reused_slots} slots, {} bytes of element storage",
            retained.len(),
            reused_slots * std::mem::size_of::<Value>()
        );
        Ok(())
    }

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn length_only_stream_snapshot_compacts_long_strings_and_compares_byte_lengths() -> Result<()> {
        let protocol = event_protocol(
            concat!(
                "<html><head></head><body>",
                r#"<boundary name="a"><state-island></state-island></boundary>"#,
                r#"<boundary name="b"><state-island></state-island></boundary>"#,
                r#"<boundary name="c"><state-island></state-island></boundary>"#,
                "</body></html>",
            ),
            concat!(
                r#"<button @click="{open(payload.body.length, payload.short.length, payload.whole, payload.whole.length, payload.mix.length, payload.mix.other, payload.list.length, payload.rows.0.length, server.length, guard.length, overlap.length, overlap.length.child)}">Open</button>"#,
                r#"<if condition="guard"><em>truthy</em></if>"#,
                "<b>{{server}}</b>",
            ),
            &[],
        );
        let text = "🦀".repeat(1024);
        let input = test_json!({
            "payload":{"body":text, "short":"abc", "whole":text, "mix":text, "list":[1,2], "rows":[text]},
            "server":text, "guard":text, "overlap":text,
        });
        let selection = crate::hydration_reads::select(
            protocol.protocol(),
            std::iter::once(ISLAND_TAG),
            crate::KeyView::Borrowed(&[]),
            false,
        )?
        .unwrap();
        let mut projected = serde_json::Map::new();
        selection.take_present(&mut input.as_object().unwrap().clone(), &mut projected)?;
        let present = Value::Object(projected);
        let handler = WebUIHandler::new();
        let options = options();
        for owned in [false, true] {
            let mut sink = SharedSink::default();
            let bytes = sink.clone();
            let mut stream = handler.stream_response(&protocol, &options, &mut sink)?;
            let start = if owned {
                stream.start(input.clone())?
            } else {
                stream.start(&input)?
            };
            let a = start.boundary.unwrap();
            let frozen = stream.core.frozen_state.as_json();
            assert!(
                frozen == &present,
                "owned present roots and frozen snapshot must agree"
            );
            assert_eq!(frozen["payload"]["body"], test_json!({"length":text.len()}));
            assert_eq!(frozen["payload"]["short"], "abc");
            assert_eq!(frozen["payload"]["whole"], text);
            assert_eq!(frozen["payload"]["mix"], text);
            assert_eq!(frozen["payload"]["list"], test_json!([null, null]));
            assert_eq!(
                frozen["payload"]["rows"][0],
                test_json!({"length":text.len()})
            );
            assert_eq!(frozen["server"], text);
            assert_eq!(frozen["guard"], text);
            assert_eq!(frozen["overlap"], text);
            stream.resume_current(a.instance_id, BoundaryMode::Final)?;
            assert!(bytes.0.borrow().contains(&format!("<b>{text}</b>")));

            let b = stream.advance()?.boundary.unwrap();
            let mut equal = input.clone();
            equal["payload"]["body"] = Value::String("é".repeat(text.len() / 2));
            stream.resume(b.instance_id, equal, BoundaryMode::Final)?;
            assert!(bytes.0.borrow().contains(r#""stateRef":0"#));
            let c = stream.advance()?.boundary.unwrap();
            stream.resume(
                c.instance_id,
                test_json!({"payload":{"body":"x".repeat(text.len()+1)}}),
                BoundaryMode::Final,
            )?;
            assert_eq!(
                stream.core.frozen_state.as_json()["payload"],
                test_json!({"body":{"length":text.len()+1}})
            );
            assert_eq!(stream.core.frozen_state.as_json()["server"], text);
            assert!(stream.advance()?.done);
        }
        Ok(())
    }

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn resumed_event_snapshot_preserves_whole_roots_and_deferred_reads() -> Result<()> {
        let protocol = event_protocol(
            concat!(
                "<html><head></head><body>",
                r#"<boundary name="a"><state-island></state-island></boundary>"#,
                r#"<boundary name="b"><state-island></state-island></boundary>"#,
                r#"<boundary name="c"><state-island></state-island></boundary>"#,
                r#"<boundary name="d"><state-island></state-island></boundary>"#,
                "</body></html>",
            ),
            concat!(
                "<b>{{server.title}}</b>",
                r#"<if condition="flags"><i>nonempty flags</i></if>"#,
                r#"<button @click="{open(selection.args.id, selection.args, selection.rows.1.id, selection.name.length, server.id, flags.enabled, authored.id, deferredText.length)}">A</button>"#,
                r#"<if condition="show" lazy><button @click="{open(preview.id)}">B</button></if>"#,
            ),
            &["authored"],
        );
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let mut sink = SharedSink::default();
        let bytes = sink.clone();
        let mut response = handler.stream_response(&protocol, &options(), &mut sink)?;
        let args = test_json!({"id": 1, "description": "x".repeat(8192)});
        let input = test_json!({
            "selection": {"args": args, "rows": [{"unused": 9}, {"id": 2, "unused": 1}], "name": "abc"},
            "flags": {"other": true},
            "server": {"title": "SSR", "id": 5, "other": 10},
            "authored": {"id": 1, "other": 7},
            "preview": {"id":"original", "unused": 3},
            "deferredText": "é".repeat(2048),
            "show": false,
        });
        let address = input["selection"]["args"]["description"]
            .as_str()
            .unwrap()
            .as_ptr();
        let a = response.start(input)?.boundary.unwrap().instance_id;
        let frozen = response.core.frozen_state.as_json();
        assert_eq!(
            frozen["selection"]["args"]["description"]
                .as_str()
                .unwrap()
                .as_ptr(),
            address
        );
        assert_eq!(frozen["selection"]["rows"], test_json!([null, {"id":2}]));
        assert_eq!(frozen["selection"]["name"], "abc");
        assert_eq!(frozen["preview"], test_json!({"id":"original"}));
        assert_eq!(frozen["deferredText"].as_str().map(str::len), Some(4096));
        assert_eq!(frozen["flags"]["other"], true);
        assert_eq!(frozen["server"]["other"], 10);
        assert_eq!(frozen["authored"]["other"], 7);
        response.resume_current(a, BoundaryMode::Updatable)?;
        assert!(bytes.0.borrow().contains("nonempty flags"));
        assert!(!bytes.0.borrow().contains(r#""id":"original""#));
        response.update(a, &test_json!({"preview":{"id":"patch", "unused":3}}))?;
        assert!(bytes
            .0
            .borrow()
            .contains(r#"[1,2,0,{"preview":{"id":"patch"}}]"#));
        let b = response.advance()?.boundary.unwrap().instance_id;
        response.resume(b, test_json!({"show":true}), BoundaryMode::Final)?;
        assert!(bytes.0.borrow().contains(r#""preview":{"id":"original"}"#));

        let c = response.advance()?.boundary.unwrap().instance_id;
        let same = test_json!({"selection":{"args":args, "rows":[42, {"id":2}], "name":"abc", "unused":"new"}});
        response.resume(c, &same, BoundaryMode::Final)?;
        assert!(bytes.0.borrow().contains(r#""stateRef":2"#));
        assert_eq!(
            response.core.frozen_state.as_json()["selection"]["args"]["description"]
                .as_str()
                .unwrap()
                .as_ptr(),
            address
        );

        let d = response.advance()?.boundary.unwrap().instance_id;
        response.resume(
            d,
            test_json!({"selection":{"args":null}, "flags":{}}),
            BoundaryMode::Final,
        )?;
        assert_eq!(
            response.core.frozen_state.as_json()["selection"],
            test_json!({"args":null})
        );
        assert_eq!(
            response.core.frozen_state.as_json()["preview"],
            test_json!({"id":"original"})
        );
        assert!(bytes.0.borrow().contains(r#""selection":{"args":null}"#));
        assert!(response.advance()?.done);
        Ok(())
    }

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn streamed_signal_roots_named_like_literals_match_buffered_html() -> Result<()> {
        use webui_protocol::{web_ui_fragment::Fragment, WebUIFragment};

        let mut document = event_protocol(
            concat!(
                "<html><head></head><body>",
                r#"<boundary name="a"><state-island></state-island></boundary>"#,
                "<p>{{true.label}}/{{false.label}}/{{null.label}}/</p>",
                r#"<if condition="role == 'editor'"><i>editor</i></if></body></html>"#,
            ),
            r#"<button @click="{open(true.id, false.id, null.id)}">Open</button>"#,
            &[],
        )
        .protocol()
        .to_ir();
        // Also test a numeric-root signal key directly in the IR (rejected by
        // the parser, still treated as a state lookup rather than a literal by
        // both buffered and streaming renderers).
        let list = document
            .fragments
            .get_mut("index.html")
            .expect("index fragments");
        let close_p_idx = list
            .fragments
            .iter()
            .position(|f| {
                matches!(f.fragment.as_ref(), Some(Fragment::Raw(r)) if r.value.contains("</p>"))
            })
            .expect("</p> raw fragment");
        if let Some(Fragment::Raw(r)) = list.fragments[close_p_idx].fragment.as_mut() {
            let split_at = r.value.find("</p>").expect("</p>");
            let tail = r.value.split_off(split_at);
            list.fragments
                .insert(close_p_idx + 1, WebUIFragment::signal("123.label", false));
            list.fragments
                .insert(close_p_idx + 2, WebUIFragment::raw(tail));
        }
        let protocol = Protocol::new(document);
        let input = test_json!({
            "true": {"id": 1, "label": "first"},
            "false": {"id": 2, "label": "second"},
            "null": {"id": 3, "label": "third"},
            "123": {"label": "numeric"},
            "role": "editor",
            "'editor'": "not a state lookup",
        });
        let handler = WebUIHandler::new();
        let options = options();
        let mut buffered = TestSink {
            output: String::new(),
        };
        handler.render(&protocol, &input, &options, &mut buffered)?;
        let expected = "<p>first/second/third/numeric</p>";
        assert!(buffered.output.contains(expected));
        let mut streamed = TestSink {
            output: String::new(),
        };
        let mut stream = handler.stream_response(&protocol, &options, &mut streamed)?;
        let a = stream.start(input)?.boundary.unwrap();
        assert!(!stream
            .core
            .frozen_state
            .as_json()
            .as_object()
            .unwrap()
            .contains_key("'editor'"));
        stream.resume_current(a.instance_id, BoundaryMode::Final)?;
        assert!(stream.advance()?.done);
        drop(stream);
        assert!(
            streamed.output.contains(expected),
            "missing SSR text: {}",
            streamed.output
        );
        Ok(())
    }

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn unmatched_route_keys_are_not_retained_in_frozen_state() -> Result<()> {
        let mut parser = HtmlParser::new();
        for (tag, html) in [
            (
                "alpha-page",
                r#"<boundary name="alpha"><p>{{alphaKey}}</p></boundary>"#,
            ),
            (
                "beta-page",
                r#"<boundary name="beta"><p>{{betaKey}}</p></boundary>"#,
            ),
        ] {
            parser
                .component_registry_mut()
                .register_component(ComponentRegistration {
                    tag_name: tag,
                    html_content: html,
                    css_content: None,
                    is_client_owned: false,
                    script_path: None,
                })
                .expect("component registration should succeed");
        }
        parser
            .parse(
                "index.html",
                concat!(
                    "<html><head></head><body>",
                    r#"<route path="/alpha" component="alpha-page"></route>"#,
                    r#"<route path="/beta" component="beta-page"></route>"#,
                    "</body></html>",
                ),
            )
            .expect("entry parse should succeed");
        let mut document = WebUIProtocol::new(parser.into_fragment_records());
        document.initial_state_strategy = InitialStateStrategy::Components as i32;
        document.components.insert(
            "alpha-page".to_string(),
            ComponentData {
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec!["alphaKey".to_string()],
                uses_shadow_dom: true,
                ..Default::default()
            },
        );
        document.components.insert(
            "beta-page".to_string(),
            ComponentData {
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec!["betaKey".to_string()],
                uses_shadow_dom: true,
                ..Default::default()
            },
        );
        document.populate_style_closures(&["index.html"]);
        let protocol = Protocol::new(document);
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let mut sink = SharedSink::default();
        let mut stream = handler.stream_response(
            &protocol,
            &RenderOptions::new("index.html", "/alpha"),
            &mut sink,
        )?;
        let boundary = stream
            .start(test_json!({
                "alphaKey": "kept",
                "betaKey": "must-not-be-retained"
            }))?
            .boundary
            .unwrap();
        let frozen = stream.core.frozen_state.as_json();
        assert_eq!(frozen.get("alphaKey"), Some(&test_json!("kept")));
        assert!(
            frozen.get("betaKey").is_none(),
            "unmatched route state key must not be retained in frozen continuation state: {frozen}"
        );
        stream.resume_current(boundary.instance_id, BoundaryMode::Final)?;
        assert!(stream.advance()?.done);
        Ok(())
    }

    #[cfg(feature = "fast-plugins")]
    #[test]
    #[allow(clippy::disallowed_methods)]
    fn unmatched_route_callback_does_not_change_event_snapshot_or_state_ref() -> Result<()> {
        let protocol = event_protocol(
            concat!(
                "<html><head></head><body>",
                r#"<boundary name="a"><state-island></state-island></boundary>"#,
                r#"<boundary name="b"><state-island></state-island></boundary>"#,
                r#"<route path="/other/:id" component="state-island"></route></body></html>"#,
            ),
            r#"<template shadowrootmode="open" @click="{open(selection.id)}"><p>Open</p></template>"#,
            &[],
        );
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::fast_v2::FastV2HydrationPlugin::new())
        });
        let mut sink = SharedSink::default();
        let bytes = sink.clone();
        let mut stream = handler.stream_response(&protocol, &options(), &mut sink)?;
        let a = stream
            .start(test_json!({"selection":{"id":1, "unused":"x".repeat(256 * 1024)}}))?
            .boundary
            .unwrap();
        let held = stream.core.frozen_state.as_json()["selection"]["unused"]
            .as_str()
            .map_or(0, str::len);
        stream.resume_current(a.instance_id, BoundaryMode::Final)?;
        let b = stream.advance()?.boundary.unwrap();
        stream.resume(
            b.instance_id,
            test_json!({"selection":{"id":1, "unused":"changed"}}),
            BoundaryMode::Final,
        )?;
        let retained_selection = stream.core.frozen_state.as_json()["selection"].clone();
        assert!(stream.advance()?.done);
        let wire = bytes.0.borrow();
        assert_eq!(wire.matches(r#""state":{"selection":{"id":1}}"#).count(), 1);
        assert_eq!(wire.matches(r#""stateRef":0"#).count(), 1);
        assert_eq!(
            held, 0,
            "unmatched routes must not retain an unread sibling"
        );
        assert_eq!(retained_selection, test_json!({"id":1}));
        assert_eq!(
            *stream.core.frozen_state.as_json(),
            test_json!({}),
            "completed streaming session must release its frozen state"
        );
        Ok(())
    }

    #[cfg(feature = "fast-plugins")]
    #[test]
    #[allow(clippy::disallowed_methods)]
    fn matched_inline_route_content_can_call_a_nested_route_plugin() -> Result<()> {
        use webui_protocol::{web_ui_fragment::Fragment, FragmentList, WebUIFragment};

        // The authoring parser requires a route component, but decoded and
        // hand-built protocol routes can link directly to a content record.
        let protocol = event_protocol(
            r#"<html><head></head><body><route path="/users/:id" component="state-island"></route></body></html>"#,
            r#"<boundary name="a"><button @click="{open(selection.id)}">Select</button></boundary>"#,
            &[],
        );
        let mut document = protocol.protocol().to_ir();
        let parent = document
            .fragments
            .get_mut("index.html")
            .unwrap()
            .fragments
            .iter_mut()
            .find_map(|f| match &mut f.fragment {
                Some(Fragment::Route(route)) => Some(route),
                _ => None,
            })
            .unwrap();
        parent.fragment_id.clear();
        parent.content_fragment_id = "inline".into();
        document.fragments.insert(
            "inline".into(),
            FragmentList {
                contains_boundary: true,
                fragments: vec![WebUIFragment::route("detail", ISLAND_TAG)],
            },
        );
        let protocol = Protocol::new(document);
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::fast_v2::FastV2HydrationPlugin::new())
        });
        for (path, should_call) in [("/users/42/detail", true), ("/", false)] {
            let mut sink = SharedSink::default();
            let bytes = sink.clone();
            let mut stream = handler.stream_response(
                &protocol,
                &RenderOptions::new("index.html", path),
                &mut sink,
            )?;
            let step = stream.start(test_json!({"selection":"callback-visible"}))?;
            assert!(stream.core.render.route_chain.as_ref().unwrap().is_empty());
            assert_eq!(step.boundary.is_some(), should_call);
            assert_eq!(
                bytes
                    .0
                    .borrow()
                    .contains(r#"<state-island selection="callback-visible""#),
                should_call
            );
            assert_eq!(
                stream.core.frozen_state.as_json()["selection"].is_string(),
                should_call
            );
        }
        Ok(())
    }

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn routed_streams_freeze_event_paths_unless_the_plugin_reads_route_state() -> Result<()> {
        let protocol = event_protocol(
            r#"<html><head></head><body><route path="/users/:id" component="state-island"></route></body></html>"#,
            r#"<boundary name="a"><button @click="{open(selection.id)}">Select</button></boundary>"#,
            &[],
        );
        let options = RenderOptions::new("index.html", "/users/42");
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let mut sink = SharedSink::default();
        let bytes = sink.clone();
        let mut stream = handler.stream_response(&protocol, &options, &mut sink)?;
        let boundary = stream
            .start(test_json!({
                "selection": {"id": "routed", "unused": "x".repeat(256 * 1024)}
            }))?
            .boundary
            .unwrap();
        assert_eq!(
            stream.core.frozen_state.as_json()["selection"],
            test_json!({"id":"routed"})
        );
        stream.resume_current(boundary.instance_id, BoundaryMode::Final)?;
        assert!(stream.advance()?.done);
        assert!(bytes.0.borrow().contains(r#""selection":{"id":"routed"}"#));

        #[cfg(feature = "fast-plugins")]
        {
            // FAST's route hook writes primitive state on the generated host.
            // The checkpoint's selection.id cannot observe this primitive at all.
            let handler = WebUIHandler::with_plugin(|| {
                Box::new(crate::plugin::fast_v2::FastV2HydrationPlugin::new())
            });
            let mut sink = SharedSink::default();
            let bytes = sink.clone();
            let mut response = handler.stream_response(&protocol, &options, &mut sink)?;
            assert!(response
                .start(test_json!({"selection":"callback-visible"}))?
                .boundary
                .is_some());
            assert!(bytes
                .0
                .borrow()
                .contains(r#"<state-island selection="callback-visible""#));
        }
        Ok(())
    }

    #[test]
    fn session_parks_owned_routes_and_retains_scope_pool() -> Result<()> {
        let protocol = boundary_protocol(2, StateProjectionMode::Keys);
        let handler = WebUIHandler::new();
        let state = test_json!({ "count": 3, "title": "pooled" });
        let render_options = options();
        let mut sink = TestSink {
            output: String::new(),
        };
        let mut response = handler.stream_response(&protocol, &render_options, &mut sink)?;

        let first = response.start(&state)?;
        assert!(matches!(response.core.render.route_children, Cow::Owned(_)));
        let Some(boundary) = first.boundary else {
            panic!("the first boundary should suspend");
        };

        response.resume(boundary.instance_id, &state, BoundaryMode::Final)?;
        assert!(matches!(response.core.render.route_children, Cow::Owned(_)));
        let pooled_capacity = response
            .core
            .render
            .scope_pool
            .first()
            .map(crate::ScopeMap::capacity)
            .unwrap_or_else(|| panic!("the completed component should recycle its scope map"));

        response.advance()?;
        assert!(matches!(response.core.render.route_children, Cow::Owned(_)));
        assert_eq!(
            response
                .core
                .render
                .scope_pool
                .first()
                .map(crate::ScopeMap::capacity),
            Some(pooled_capacity),
            "a suspension step must preserve the scope-map pool"
        );
        Ok(())
    }

    #[test]
    fn render_streaming_projects_full_state_once_per_response() -> Result<()> {
        // Full-state protocols retain the caller's whole tree. Committing each
        // occurrence against the snapshot the response already holds must not
        // re-copy that tree, so the retained buffer keeps its identity for the
        // entire response no matter how many boundaries commit.
        let protocol = boundary_protocol(8, StateProjectionMode::All);
        let handler = WebUIHandler::new();
        let state = large_state(256);
        let render_options = options();
        let mut sink = TestSink {
            output: String::new(),
        };
        let mut response = handler.stream_response(&protocol, &render_options, &mut sink)?;

        let mut status = response.start(&state)?;
        let snapshot = rows_address(response.core.frozen_state.as_json());
        assert!(
            snapshot.is_some(),
            "a full-state protocol must retain the caller's payload"
        );
        assert_ne!(
            snapshot,
            rows_address(&state),
            "the response owns its snapshot rather than borrowing the caller's tree"
        );

        let mut committed = 0usize;
        while !status.done {
            status = match status.boundary.as_ref() {
                Some(boundary) => {
                    let next =
                        response.resume(boundary.instance_id, &state, BoundaryMode::Final)?;
                    committed += 1;
                    assert!(
                        next.boundary.is_none() && !next.done,
                        "a commit step stops at its checkpoint and waits for advance"
                    );
                    assert_eq!(
                        rows_address(response.core.frozen_state.as_json()),
                        snapshot,
                        "committing occurrence {committed} must not re-copy the retained snapshot"
                    );
                    next
                }
                None => response.advance()?,
            };
        }
        assert_eq!(committed, 8, "every authored boundary must commit");

        // The one-shot helper fuses commit and advance into one continuation
        // setup, so its bytes must match the split steps it stands in for.
        let mut helper_sink = TestSink {
            output: String::new(),
        };
        handler.render_streaming(&protocol, &state, &render_options, &mut helper_sink)?;
        assert_eq!(
            helper_sink.output, sink.output,
            "render_streaming must resume against the retained snapshot"
        );
        Ok(())
    }

    #[test]
    fn fused_helper_matches_split_step_bytes_and_flushes() -> Result<()> {
        // `render_streaming` skips the host hand-off between a commit and the
        // parent bytes that follow it. That is a scheduling shortcut only: the
        // emitted bytes and the positions at which they are flushed must match
        // the split step machine exactly.
        #[derive(Default)]
        struct FlushSink {
            output: String,
            flushes: Vec<usize>,
        }

        impl ResponseWriter for FlushSink {
            fn write(&mut self, content: &str) -> Result<()> {
                self.output.push_str(content);
                Ok(())
            }

            fn end(&mut self) -> Result<()> {
                Ok(())
            }
        }

        impl FlushWriter for FlushSink {
            fn flush(&mut self) -> Result<()> {
                self.flushes.push(self.output.len());
                Ok(())
            }
        }

        let protocol = boundary_protocol(4, StateProjectionMode::Keys);
        let handler = WebUIHandler::new();
        let state = test_json!({ "count": 3, "title": "fused" });
        let render_options = options();

        let mut split = FlushSink::default();
        {
            let mut response = handler.stream_response(&protocol, &render_options, &mut split)?;
            let mut status = response.start(&state)?;
            while !status.done {
                status = match status.boundary.as_ref() {
                    Some(boundary) => {
                        response.resume(boundary.instance_id, &state, BoundaryMode::Final)?
                    }
                    None => response.advance()?,
                };
            }
        }

        let mut fused = FlushSink::default();
        handler.render_streaming(&protocol, &state, &render_options, &mut fused)?;

        assert_eq!(fused.output, split.output, "bytes must match");
        // One-shot `render_streaming` omits the pre-boundary shell flush because
        // boundary 0 is committed immediately without an async pause, then matches
        // every boundary commit and terminal flush position identically.
        assert_eq!(
            fused.flushes.as_slice(),
            &split.flushes[1..],
            "boundary-commit and terminal flush positions must match"
        );
        Ok(())
    }

    #[test]
    fn resume_overlays_new_state_and_reuses_unchanged_subtrees() -> Result<()> {
        // The public resume keeps its patch semantics: a changed key lands in
        // the snapshot, an omitted key survives, and an unchanged subtree is
        // left in place instead of being copied again.
        let protocol = boundary_protocol(2, StateProjectionMode::All);
        let handler = WebUIHandler::new();
        let state = large_state(64);
        let render_options = options();
        let mut sink = TestSink {
            output: String::new(),
        };
        let mut response = handler.stream_response(&protocol, &render_options, &mut sink)?;

        let status = response.start(&state)?;
        let snapshot = rows_address(response.core.frozen_state.as_json());
        let Some(boundary) = status.boundary.as_ref() else {
            panic!("the first occurrence must suspend");
        };

        let mut next = state.clone();
        if let Some(object) = next.as_object_mut() {
            object.insert("title".to_string(), Value::String("second".to_string()));
            object.remove("count");
        }
        let status = response.resume(boundary.instance_id, &next, BoundaryMode::Final)?;

        assert_eq!(
            response.core.frozen_state.as_json().get("title"),
            Some(&Value::String("second".to_string())),
            "a changed key must land in the snapshot"
        );
        assert_eq!(
            response.core.frozen_state.as_json().get("count"),
            Some(&test_json!(42)),
            "an omitted key keeps the value the snapshot already holds"
        );
        assert_eq!(
            rows_address(response.core.frozen_state.as_json()),
            snapshot,
            "an unchanged subtree must not be copied again"
        );
        assert!(
            status.boundary.is_none() && !status.done,
            "the commit step stops at its checkpoint"
        );
        assert!(
            response.advance()?.boundary.is_some(),
            "the second occurrence follows the parent bytes"
        );
        Ok(())
    }

    #[test]
    fn semantic_steps_reuse_projection_scratch() -> Result<()> {
        // The record projection scratch lives in the retained progress as plain
        // integers, so after the first record every later step reuses the same
        // allocation instead of rebuilding one per step.
        let protocol = boundary_protocol(6, StateProjectionMode::Keys);
        let handler = WebUIHandler::new();
        let state = test_json!({ "count": 1, "title": "scratch", "unused": "x" });
        let render_options = options();
        let mut sink = TestSink {
            output: String::new(),
        };
        let mut response = handler.stream_response(&protocol, &render_options, &mut sink)?;

        let mut status = response.start(&state)?;
        let mut retained: Option<(usize, usize)> = None;
        while !status.done {
            let Some(boundary) = status.boundary.as_ref() else {
                status = response.advance()?;
                continue;
            };
            status = response.resume(boundary.instance_id, &state, BoundaryMode::Updatable)?;
            let progress = &response.core.streaming;
            let observed = (
                progress.state_key_ids.capacity(),
                progress.state_key_ids.as_ptr().addr(),
            );
            assert!(
                observed.0 > 0,
                "the projection scratch must survive the record that filled it"
            );
            match retained {
                None => retained = Some(observed),
                Some(previous) => assert_eq!(
                    observed, previous,
                    "a later step must reuse the projection buffer, not allocate a new one"
                ),
            }
        }
        Ok(())
    }

    #[test]
    fn updates_reuse_their_committed_projection_buffer() -> Result<()> {
        // An update writes through the plan captured at commit time: no key
        // list is rebuilt, so the plan's buffer keeps its identity across every
        // update it serves.
        let protocol = boundary_protocol(2, StateProjectionMode::Keys);
        let handler = WebUIHandler::new();
        let state = test_json!({ "count": 1, "title": "updates" });
        let render_options = options();
        let mut sink = TestSink {
            output: String::new(),
        };
        let mut response = handler.stream_response(&protocol, &render_options, &mut sink)?;

        let status = response.start(&state)?;
        let Some(boundary) = status.boundary.as_ref() else {
            panic!("the first occurrence must suspend");
        };
        let instance_id = boundary.instance_id;
        response.resume(instance_id, &state, BoundaryMode::Updatable)?;

        let mut retained: Option<(usize, usize)> = None;
        for _ in 0..4 {
            response.update(instance_id, &state)?;
            let progress = &response.core.streaming;
            let Some(Some(plan)) = progress.update_plans.first() else {
                panic!("an updatable occurrence must retain its projection plan");
            };
            let observed = (plan.key_ids.capacity(), plan.key_ids.as_ptr().addr());
            assert!(!plan.requires_full_state, "keyed islands project keys");
            assert!(observed.0 > 0, "the plan must retain its key buffer");
            match retained {
                None => retained = Some(observed),
                Some(previous) => assert_eq!(
                    observed, previous,
                    "every update must reuse the committed projection buffer"
                ),
            }
        }
        assert_eq!(
            sink.output.matches(",2,0,{").count(),
            4,
            "each update emits exactly one typed state-update record"
        );
        Ok(())
    }

    /// Drive `count` occurrences to completion in `mode`, returning the status
    /// the response stopped on.
    fn commit_occurrences<W: FlushWriter + ?Sized>(
        response: &mut StreamingResponse<'_, W>,
        status: StreamStatus,
        state: &Value,
        count: usize,
        mode: BoundaryMode,
    ) -> Result<StreamStatus> {
        let mut status = status;
        for committed in 0..count {
            let Some(boundary) = status.boundary.as_ref() else {
                panic!("occurrence {committed} must suspend before it can commit");
            };
            let instance_id = boundary.instance_id;
            response.resume(instance_id, state, mode)?;
            status = response.advance()?;
        }
        Ok(status)
    }

    #[test]
    fn updatable_commits_stop_at_the_browser_retention_cap() -> Result<()> {
        // The browser retains every updatable occurrence for the life of the
        // response and refuses the one past its cap, so the server refuses to
        // emit that checkpoint at all. The refusal lands before a byte is
        // written and before the caller's state reaches the snapshot, leaving
        // the same occurrence pending so the host can commit it as final.
        let protocol = boundary_protocol(MAX_UPDATABLE_OCCURRENCES + 1, StateProjectionMode::Keys);
        let handler = WebUIHandler::new();
        let state = test_json!({ "count": 1, "title": "retained" });
        let render_options = options();
        let mut sink = SharedSink::default();
        let written = SharedSink::clone(&sink).0;
        let mut response = handler.stream_response(&protocol, &render_options, &mut sink)?;

        let status = response.start(&state)?;
        let status = commit_occurrences(
            &mut response,
            status,
            &state,
            MAX_UPDATABLE_OCCURRENCES,
            BoundaryMode::Updatable,
        )?;

        let Some(boundary) = status.boundary.as_ref() else {
            panic!("the occurrence past the cap must suspend like any other");
        };
        let instance_id = boundary.instance_id;
        let bytes_before = written.borrow().len();
        let refused = test_json!({ "count": 2, "title": "refused" });
        let rejected = response.resume(instance_id, &refused, BoundaryMode::Updatable);
        match rejected {
            Err(HandlerError::StreamingBoundary(error)) => {
                assert_eq!(error.signal, "resume");
                assert!(
                    error.reason.contains("BoundaryMode::Final"),
                    "the refusal must name the recovery: {}",
                    error.reason
                );
            }
            _ => panic!("committing past the cap must fail with a typed boundary error"),
        }
        assert_eq!(
            written.borrow().len(),
            bytes_before,
            "a refused commit must not write a byte"
        );
        assert_eq!(
            response.core.frozen_state.as_json().get("title"),
            Some(&Value::String("retained".to_string())),
            "a refused commit must not merge its state into the snapshot"
        );

        // The occurrence is untouched, so the same ID commits as final.
        let status = response.resume(instance_id, &state, BoundaryMode::Final)?;
        assert!(
            status.boundary.is_none() && !status.done,
            "the retried commit stops at its own checkpoint"
        );
        assert!(
            written.borrow().len() > bytes_before,
            "the retry writes its checkpoint"
        );
        assert!(
            response.advance()?.done,
            "the response still reaches its terminal"
        );
        Ok(())
    }

    #[test]
    fn final_commits_do_not_consume_the_updatable_cap() -> Result<()> {
        // Only occurrences the browser retains count against the cap: a final
        // boundary releases its roots at hydration, so a response may commit
        // any number of them and still use its full updatable budget.
        let protocol = boundary_protocol(MAX_UPDATABLE_OCCURRENCES + 2, StateProjectionMode::Keys);
        let handler = WebUIHandler::new();
        let state = test_json!({ "count": 1, "title": "mixed" });
        let render_options = options();
        let mut sink = TestSink {
            output: String::new(),
        };
        let mut response = handler.stream_response(&protocol, &render_options, &mut sink)?;

        let status = response.start(&state)?;
        let status = commit_occurrences(&mut response, status, &state, 2, BoundaryMode::Final)?;
        let status = commit_occurrences(
            &mut response,
            status,
            &state,
            MAX_UPDATABLE_OCCURRENCES,
            BoundaryMode::Updatable,
        )?;
        assert!(
            status.done && response.is_done(),
            "final commits must leave the whole updatable budget available"
        );
        Ok(())
    }

    #[test]
    fn owned_sessions_enforce_the_same_updatable_cap() -> Result<()> {
        // The owned session shares the borrowed session's continuation, so the
        // cap, the refusal, and the final-mode retry behave identically.
        let protocol = Arc::new(boundary_protocol(
            MAX_UPDATABLE_OCCURRENCES + 1,
            StateProjectionMode::Keys,
        ));
        let mut session = crate::streaming::StreamingSession::new(
            Arc::new(WebUIHandler::new()),
            protocol,
            crate::streaming::SessionOptions::new("index.html", "/"),
        )?;
        let state = test_json!({ "count": 1, "title": "owned" });

        let mut step = session.start(&state)?;
        for committed in 0..MAX_UPDATABLE_OCCURRENCES {
            let Some(boundary) = step.boundary.as_ref() else {
                panic!("occurrence {committed} must suspend before it can commit");
            };
            let instance_id = boundary.instance_id;
            session.resume(instance_id, &state, BoundaryMode::Updatable)?;
            step = session.advance()?;
        }

        let Some(boundary) = step.boundary.as_ref() else {
            panic!("the occurrence past the cap must suspend like any other");
        };
        let instance_id = boundary.instance_id;
        assert!(
            session
                .resume(instance_id, &state, BoundaryMode::Updatable)
                .is_err(),
            "an owned session refuses the occurrence past the cap"
        );
        let step = session.resume(instance_id, &state, BoundaryMode::Final)?;
        assert!(
            !step.bytes.is_empty(),
            "the retried commit still delivers its checkpoint bytes"
        );
        assert!(
            session.advance()?.done,
            "the owned response still reaches its terminal"
        );
        Ok(())
    }
}
