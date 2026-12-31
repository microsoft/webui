// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Host-owned progressive sessions with pull-based byte delivery.

use std::sync::Arc;

#[cfg(feature = "serde-json")]
use serde_json::Value;
#[cfg(feature = "streaming-tape")]
use webui_state::{JsonTape, OwnedJsonTape};

#[cfg(any(feature = "serde-json", feature = "streaming-tape"))]
use super::session::SessionStateInput;
#[cfg(feature = "serde-json")]
use super::session::StreamingState;
use super::session::{
    BoundaryDescriptor, BoundaryInstanceId, BoundaryMode, SessionCall, SessionCore, StreamStatus,
};
use super::StreamingSink;
use crate::route_handler::Protocol;
use crate::{FlushWriter, RenderOptions, ResponseWriter, Result, WebUIHandler};

/// Reusable byte sink for host-owned sessions.
///
/// Records where the streaming transport flushed so a session can prove each
/// returned step ends on a real flush boundary rather than silently merging a
/// checkpoint with the bytes that follow it.
#[derive(Default)]
pub struct BufferSink {
    bytes: Vec<u8>,
    last_flush: usize,
    reserve_hint: usize,
}

impl BufferSink {
    fn reset(&mut self, reserve_hint: usize) {
        self.bytes.clear();
        self.last_flush = 0;
        self.reserve_hint = reserve_hint;
    }
}

impl ResponseWriter for BufferSink {
    fn write(&mut self, content: &str) -> Result<()> {
        if self.bytes.is_empty() && self.reserve_hint > content.len() {
            self.bytes.reserve(self.reserve_hint);
        }
        self.bytes.extend_from_slice(content.as_bytes());
        Ok(())
    }

    crate::bytes_response_writer_methods!(bytes);

    fn end(&mut self) -> Result<()> {
        Ok(())
    }
}

impl FlushWriter for BufferSink {
    fn flush(&mut self) -> Result<()> {
        self.last_flush = self.bytes.len();
        Ok(())
    }
}

/// Owned per-response configuration.
#[derive(Clone, Debug)]
pub struct SessionOptions {
    /// Entry fragment to render.
    pub entry_id: String,
    /// Request path used for route matching.
    pub request_path: String,
    /// Optional CSP nonce.
    pub nonce: Option<String>,
    /// Optional trusted HTML injected at head_end.
    pub head_inject: Option<String>,
    /// Optional trusted HTML injected at body_end.
    pub body_inject: Option<String>,
    /// Optional client template inventory (`"<build_id>:<hex>"` or raw `"<hex>"`).
    pub inventory: Option<String>,
    /// Optional client style-resource inventory (`"<build_id>:<hex>"` or raw `"<hex>"`).
    pub style_inventory: Option<String>,
    /// Immutable server translations pinned independently of request state.
    #[cfg(feature = "prepared-locale")]
    pub locale_pack: Option<crate::PreparedLocalePack>,
}

impl SessionOptions {
    /// Create options for an entry and request path.
    #[must_use]
    pub fn new(entry_id: impl Into<String>, request_path: impl Into<String>) -> Self {
        Self {
            entry_id: entry_id.into(),
            request_path: request_path.into(),
            nonce: None,
            head_inject: None,
            body_inject: None,
            inventory: None,
            style_inventory: None,
            #[cfg(feature = "prepared-locale")]
            locale_pack: None,
        }
    }

    /// Share a prepared locale pack until this session is released.
    #[cfg(feature = "prepared-locale")]
    #[must_use]
    pub fn with_locale_pack(mut self, pack: &crate::PreparedLocalePack) -> Self {
        self.locale_pack = Some(pack.clone());
        self
    }

    /// Set the client template inventory (`"<build_id>:<hex>"` or raw `"<hex>"`).
    #[must_use]
    pub fn with_inventory(mut self, inventory: impl Into<String>) -> Self {
        let inventory = inventory.into();
        self.inventory = (!inventory.is_empty()).then_some(inventory);
        self
    }

    /// Set the client style-resource inventory (`"<build_id>:<hex>"` or raw `"<hex>"`).
    #[must_use]
    pub fn with_style_inventory(mut self, style_inventory: impl Into<String>) -> Self {
        let style_inventory = style_inventory.into();
        self.style_inventory = (!style_inventory.is_empty()).then_some(style_inventory);
        self
    }
}

/// Bytes and continuation state returned by one owned semantic step.
///
/// The bytes are one semantic write segment ending on a transport flush
/// boundary: the shell prefix, exactly one committed occurrence, the parent
/// bytes between two occurrences, or the tail plus terminal. A host writes them
/// with a single `write` + `flush`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StreamStep {
    /// Complete bytes produced by this call.
    pub bytes: Vec<u8>,
    /// Next runtime occurrence waiting for resume.
    pub boundary: Option<BoundaryDescriptor>,
    /// True after terminal emission.
    pub done: bool,
}

/// A progressive response owned independently of any Rust borrow.
///
/// Exposes the same step machine as [`super::StreamingResponse`]:
/// [`Self::start`] writes the shell prefix, [`Self::resume`] writes exactly one
/// occurrence through its checkpoint, and [`Self::advance`] writes the parent
/// bytes that follow it.
pub struct StreamingSession {
    handler: Arc<WebUIHandler>,
    protocol: Arc<Protocol>,
    #[cfg(feature = "shards")]
    resident: Option<Arc<crate::shards::store::ResidentSnapshot>>,
    options: SessionOptions,
    core: SessionCore,
    sink: BufferSink,
    opening_buf: String,
    resume_capacity_hint: usize,
    advance_capacity_hint: usize,
    #[cfg(not(target_arch = "wasm32"))]
    next_capacity_hint: usize,
}

impl StreamingSession {
    const MAX_CAPACITY_HINT: usize = 16 * 1024;
    #[cfg(not(target_arch = "wasm32"))]
    const MAX_EXTERNAL_CAPACITY_HINT: usize = 512 * 1024;

    /// Create an unstarted owned session.
    pub fn new(
        handler: Arc<WebUIHandler>,
        protocol: Arc<Protocol>,
        options: SessionOptions,
    ) -> Result<Self> {
        #[cfg(feature = "shards")]
        let resident = protocol
            .snapshot_for_route(
                &options.entry_id,
                &options.request_path,
                crate::shards::ShardPlanMode::Streaming,
            )?
            .map(Arc::new);
        Self::new_inner(
            handler,
            protocol,
            options,
            #[cfg(feature = "shards")]
            resident,
        )
    }

    /// Provide a one-shot advisory buffer capacity for the immediately following
    /// step (`start`, `resume`, `resume_current`, or `advance`), avoiding
    /// repeated geometric `Vec<u8>` reallocations on large streaming chunks.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[inline]
    pub fn set_next_capacity_hint(&mut self, hint: usize) {
        self.next_capacity_hint = hint.min(Self::MAX_EXTERNAL_CAPACITY_HINT);
    }

    /// Borrow `(entry_id, request_path)` configured for this session.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn route_keys(&self) -> (&str, &str) {
        (&self.options.entry_id, &self.options.request_path)
    }

    #[cfg(feature = "shards")]
    pub(crate) fn new_with_resident(
        handler: Arc<WebUIHandler>,
        protocol: Arc<Protocol>,
        options: SessionOptions,
        resident: Option<Arc<crate::shards::store::ResidentSnapshot>>,
    ) -> Result<Self> {
        Self::new_inner(handler, protocol, options, resident)
    }

    fn new_inner(
        handler: Arc<WebUIHandler>,
        protocol: Arc<Protocol>,
        options: SessionOptions,
        #[cfg(feature = "shards")] resident: Option<Arc<crate::shards::store::ResidentSnapshot>>,
    ) -> Result<Self> {
        #[cfg(feature = "prepared-locale")]
        if let Some(pack) = &options.locale_pack {
            pack.check_build(protocol.build_id())?;
        }
        let _ = crate::route_handler::resolve_client_inventory(
            &protocol.protocol().build_id,
            options.inventory.as_deref(),
        )?;
        let client_style_inventory_bits = crate::route_handler::resolve_client_inventory(
            &protocol.protocol().build_id,
            options.style_inventory.as_deref(),
        )?;
        #[cfg(feature = "shards")]
        let mut core = SessionCore::new_with_resident(
            &handler,
            &protocol,
            &options.entry_id,
            &options.request_path,
            resident.as_deref(),
        )?;
        #[cfg(not(feature = "shards"))]
        let mut core = SessionCore::new(
            &handler,
            &protocol,
            &options.entry_id,
            &options.request_path,
        )?;
        core.set_client_style_inventory(client_style_inventory_bits);
        Ok(Self {
            handler,
            protocol,
            #[cfg(feature = "shards")]
            resident,
            options,
            core,
            sink: BufferSink::default(),
            opening_buf: String::new(),
            resume_capacity_hint: 0,
            advance_capacity_hint: 0,
            #[cfg(not(target_arch = "wasm32"))]
            next_capacity_hint: 0,
        })
    }

    /// Borrow the bytes written by the most recent `*_in_place` step.
    #[inline]
    #[must_use]
    pub fn last_bytes(&self) -> &[u8] {
        &self.sink.bytes
    }

    /// Render until the first runtime boundary occurrence or terminal.
    ///
    /// Pass an owned [`Value`] to move it into the continuation, or a reference
    /// to retain caller ownership and clone only the required projection.
    #[cfg(feature = "serde-json")]
    pub fn start<'state>(
        &mut self,
        state: impl Into<StreamingState<'state>>,
    ) -> Result<StreamStep> {
        let state: SessionStateInput<'state> = state.into().into();
        self.step(0, StepHint::None, move |core, call| core.start(call, state))
    }

    /// Render until the first runtime boundary occurrence or terminal, leaving
    /// the emitted bytes in the session's reusable buffer ([`Self::last_bytes`]).
    #[cfg(feature = "serde-json")]
    pub fn start_in_place<'state>(
        &mut self,
        state: impl Into<StreamingState<'state>>,
    ) -> Result<StreamStatus> {
        let state: SessionStateInput<'state> = state.into().into();
        self.run_in_place(0, move |core, call| core.start(call, state))
    }

    /// Render until the first runtime boundary occurrence or terminal using an
    /// immutable parsed JSON tape without allocating a `serde_json::Value` tree.
    #[cfg(feature = "streaming-tape")]
    pub fn start_tape(&mut self, state: Arc<OwnedJsonTape>) -> Result<StreamStep> {
        self.step(0, StepHint::None, move |core, call| {
            core.start(call, SessionStateInput::Tape(state))
        })
    }

    /// Render until the first runtime boundary occurrence or terminal using an
    /// immutable parsed JSON tape, leaving bytes in [`Self::last_bytes`].
    #[cfg(feature = "streaming-tape")]
    pub fn start_tape_in_place(&mut self, state: Arc<OwnedJsonTape>) -> Result<StreamStatus> {
        self.run_in_place(0, move |core, call| {
            core.start(call, SessionStateInput::Tape(state))
        })
    }

    /// Commit the pending or deferred occurrence through its checkpoint, then stop.
    ///
    /// The returned bytes hold that occurrence's record and nothing that
    /// follows it. Call [`Self::advance`] for the parent bytes (or for terminal
    /// emission once all deferred occurrences have been resumed).
    ///
    /// [`BoundaryMode::Updatable`] is refused once the response has committed
    /// as many updatable occurrences as the browser retains. The refusal
    /// produces no bytes and leaves the occurrence pending, so it can be
    /// committed with [`BoundaryMode::Final`] instead.
    /// Pass an owned [`Value`] to move changed subtrees, or a reference to retain
    /// caller ownership. Equal values preserve the prior state-reference base.
    /// Use [`Self::resume_current`] when no state changed.
    #[cfg(feature = "serde-json")]
    pub fn resume<'state>(
        &mut self,
        instance_id: BoundaryInstanceId,
        state: impl Into<StreamingState<'state>>,
        mode: BoundaryMode,
    ) -> Result<StreamStep> {
        let state: SessionStateInput<'state> = state.into().into();
        let hint = self.resume_capacity_hint;
        self.step(hint, StepHint::Resume, move |core, call| {
            core.resume(call, instance_id, state, mode)
        })
    }

    /// Commit the pending or deferred occurrence, leaving bytes in [`Self::last_bytes`].
    #[cfg(feature = "serde-json")]
    pub fn resume_in_place<'state>(
        &mut self,
        instance_id: BoundaryInstanceId,
        state: impl Into<StreamingState<'state>>,
        mode: BoundaryMode,
    ) -> Result<StreamStatus> {
        let state: SessionStateInput<'state> = state.into().into();
        self.run_in_place(0, move |core, call| {
            core.resume(call, instance_id, state, mode)
        })
    }

    /// Commit the pending occurrence using an immutable parsed JSON tape.
    #[cfg(feature = "streaming-tape")]
    pub fn resume_tape(
        &mut self,
        instance_id: BoundaryInstanceId,
        state: Arc<OwnedJsonTape>,
        mode: BoundaryMode,
    ) -> Result<StreamStep> {
        let hint = self.resume_capacity_hint;
        self.step(hint, StepHint::Resume, move |core, call| {
            core.resume(call, instance_id, SessionStateInput::Tape(state), mode)
        })
    }

    /// Commit the pending or deferred occurrence using a borrowed JSON tape.
    ///
    /// Allows callers backed by a reusable scratch tape buffer to diff and
    /// overlay state changes without allocating a per-call [`OwnedJsonTape`].
    #[cfg(feature = "streaming-tape")]
    pub fn resume_borrowed_tape(
        &mut self,
        instance_id: BoundaryInstanceId,
        state: JsonTape<'_>,
        mode: BoundaryMode,
    ) -> Result<StreamStep> {
        let hint = self.resume_capacity_hint;
        self.step(hint, StepHint::Resume, move |core, call| {
            core.resume(
                call,
                instance_id,
                SessionStateInput::BorrowedTape(state),
                mode,
            )
        })
    }

    /// Commit the pending or deferred occurrence using a borrowed JSON tape,
    /// leaving bytes in [`Self::last_bytes`].
    #[cfg(feature = "streaming-tape")]
    pub fn resume_borrowed_tape_in_place(
        &mut self,
        instance_id: BoundaryInstanceId,
        state: JsonTape<'_>,
        mode: BoundaryMode,
    ) -> Result<StreamStatus> {
        self.run_in_place(0, move |core, call| {
            core.resume(
                call,
                instance_id,
                SessionStateInput::BorrowedTape(state),
                mode,
            )
        })
    }

    /// Borrow the session's currently retained base tape, if any.
    #[cfg(feature = "streaming-tape")]
    #[must_use]
    pub fn retained_base_tape(&self) -> Option<&Arc<OwnedJsonTape>> {
        self.core.retained_base_tape()
    }

    /// True when the session has started with an object (or empty projected)
    /// snapshot, so an empty `{}` overlay is a guaranteed no-op.
    #[cfg(feature = "streaming-tape")]
    #[must_use]
    #[inline]
    pub fn has_object_state(&self) -> bool {
        self.core.has_object_state()
    }

    /// Commit the pending or deferred occurrence against the session's retained state.
    ///
    /// The call still returns immediately after the checkpoint flush, preserving
    /// the host's async pause point before [`Self::advance`], but avoids a state
    /// overlay when no data changed since the preceding step.
    pub fn resume_current(
        &mut self,
        instance_id: BoundaryInstanceId,
        mode: BoundaryMode,
    ) -> Result<StreamStep> {
        let hint = self.resume_capacity_hint;
        self.step(hint, StepHint::Resume, |core, call| {
            core.resume_current(call, instance_id, mode)
        })
    }

    /// Commit against the retained state, leaving bytes in [`Self::last_bytes`].
    pub fn resume_current_in_place(
        &mut self,
        instance_id: BoundaryInstanceId,
        mode: BoundaryMode,
    ) -> Result<StreamStatus> {
        self.run_in_place(0, |core, call| core.resume_current(call, instance_id, mode))
    }

    /// Write the ordinary parent bytes that follow a committed occurrence, defer
    /// a pending `deferrable` boundary out of order, or emit the terminal once
    /// all deferred occurrences are resumed.
    ///
    /// Valid after [`Self::resume`] / [`Self::resume_current`], on a pending
    /// `deferrable` boundary to emit its placeholder and park it, or at
    /// `body_end` when [`Self::deferred_count`] is zero.
    pub fn advance(&mut self) -> Result<StreamStep> {
        let hint = self.advance_capacity_hint;
        self.step(hint, StepHint::Advance, SessionCore::advance)
    }

    /// Advance or defer, leaving bytes in [`Self::last_bytes`].
    pub fn advance_in_place(&mut self) -> Result<StreamStatus> {
        self.run_in_place(0, SessionCore::advance)
    }

    /// Emit an update for one committed updatable runtime occurrence.
    ///
    /// Valid after [`Self::resume`] / [`Self::resume_current`] (including
    /// before [`Self::advance`] or while resolving deferred occurrences), so a
    /// host can revise any committed updatable occurrence while the response
    /// stays open.
    #[cfg(feature = "serde-json")]
    pub fn update(&mut self, instance_id: BoundaryInstanceId, patch: &Value) -> Result<Vec<u8>> {
        self.run_in_place(0, |core, call| core.update(call, instance_id, patch))?;
        Ok(std::mem::take(&mut self.sink.bytes))
    }

    /// Emit a state update using a borrowed JSON tape without allocating a `serde_json::Value`.
    #[cfg(feature = "streaming-tape")]
    pub fn update_borrowed_tape(
        &mut self,
        instance_id: BoundaryInstanceId,
        patch: JsonTape<'_>,
    ) -> Result<Vec<u8>> {
        self.run_in_place(0, |core, call| {
            core.update_borrowed_tape(call, instance_id, patch)
        })?;
        Ok(std::mem::take(&mut self.sink.bytes))
    }

    /// Emit a state update using a borrowed JSON tape, leaving bytes in [`Self::last_bytes`].
    #[cfg(feature = "streaming-tape")]
    pub fn update_borrowed_tape_in_place(
        &mut self,
        instance_id: BoundaryInstanceId,
        patch: JsonTape<'_>,
    ) -> Result<()> {
        self.run_in_place(0, |core, call| {
            core.update_borrowed_tape(call, instance_id, patch)
        })
    }

    /// Emit a state update, leaving bytes in [`Self::last_bytes`].
    #[cfg(feature = "serde-json")]
    pub fn update_in_place(
        &mut self,
        instance_id: BoundaryInstanceId,
        patch: &Value,
    ) -> Result<()> {
        self.run_in_place(0, |core, call| core.update(call, instance_id, patch))
    }

    /// Whether terminal emission completed.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.core.done
    }

    /// Number of deferred boundary occurrences still waiting for `resume()` / `resume_current()`.
    #[must_use]
    pub fn deferred_count(&self) -> usize {
        self.core.vm.deferred_count()
    }

    fn run_in_place<T>(
        &mut self,
        reserve_hint: usize,
        operation: impl FnOnce(&mut SessionCore, SessionCall<'_, '_>) -> Result<T>,
    ) -> Result<T> {
        self.sink.reset(reserve_hint);
        let options = render_options(&self.options);
        let mut sink =
            StreamingSink::with_opening_buf(&mut self.sink, std::mem::take(&mut self.opening_buf));
        let result = operation(
            &mut self.core,
            SessionCall {
                handler: &self.handler,
                protocol: &self.protocol,
                #[cfg(feature = "shards")]
                resident: self.resident.as_deref(),
                options: &options,
                writer: &mut sink,
            },
        );
        self.opening_buf = sink.into_opening_buf();
        match result {
            Ok(value) => {
                verify_flush_boundary(&self.sink)?;
                Ok(value)
            }
            Err(error) => {
                self.sink.reset(0);
                Err(error)
            }
        }
    }

    fn step(
        &mut self,
        reserve_hint: usize,
        hint_kind: StepHint,
        operation: impl FnOnce(&mut SessionCore, SessionCall<'_, '_>) -> Result<StreamStatus>,
    ) -> Result<StreamStep> {
        #[cfg(not(target_arch = "wasm32"))]
        let effective_hint = {
            let external_hint = std::mem::take(&mut self.next_capacity_hint);
            if external_hint > 0 {
                external_hint
            } else {
                reserve_hint
            }
        };
        #[cfg(target_arch = "wasm32")]
        let effective_hint = reserve_hint;
        let status = self.run_in_place(effective_hint, operation)?;
        let bytes = std::mem::take(&mut self.sink.bytes);
        if !bytes.is_empty() {
            let capped = bytes.len().min(Self::MAX_CAPACITY_HINT);
            match hint_kind {
                StepHint::Resume => self.resume_capacity_hint = capped,
                StepHint::Advance => self.advance_capacity_hint = capped,
                #[cfg(any(feature = "serde-json", feature = "streaming-tape"))]
                StepHint::None => {}
            }
        }
        Ok(StreamStep {
            bytes,
            boundary: status.boundary,
            done: status.done,
        })
    }
}

#[derive(Clone, Copy)]
enum StepHint {
    #[cfg(any(feature = "serde-json", feature = "streaming-tape"))]
    None,
    Resume,
    Advance,
}

/// Reject a step whose buffered bytes extend past the last transport flush.
///
/// A host-owned session hands the caller a byte buffer instead of a live
/// transport, so a step that produced bytes after its checkpoint flushed would
/// silently merge two semantic segments into one host write. The check is one
/// integer compare per step.
fn verify_flush_boundary(sink: &BufferSink) -> Result<()> {
    if sink.last_flush == sink.bytes.len() {
        return Ok(());
    }
    Err(unflushed_step_error())
}

#[cold]
#[inline(never)]
fn unflushed_step_error() -> crate::HandlerError {
    crate::HandlerError::Invariant(
        "a streaming step buffered bytes past its last flush boundary".to_string(),
    )
}

fn render_options(options: &SessionOptions) -> RenderOptions<'_> {
    RenderOptions {
        entry_id: &options.entry_id,
        request_path: &options.request_path,
        nonce: options.nonce.as_deref(),
        head_inject: options.head_inject.as_deref(),
        body_inject: options.body_inject.as_deref(),
        mpa_navigation: None,
        inventory: options.inventory.as_deref(),
        style_inventory: options.style_inventory.as_deref(),
        #[cfg(feature = "prepared-locale")]
        locale_pack: options.locale_pack.as_ref(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::Value;

    use super::{BufferSink, SessionOptions, StreamingSession};
    use crate::route_handler::Protocol;
    use crate::{BoundaryMode, FlushWriter, ResponseWriter, WebUIHandler};

    #[test]
    fn owned_streaming_session_supports_synchronized_hosts() {
        fn assert_send<T: Send>() {}
        fn assert_send_sync<T: Send + Sync>() {}

        assert_send::<StreamingSession>();
        assert_send_sync::<Mutex<StreamingSession>>();
        assert_send_sync::<Arc<WebUIHandler>>();
    }

    #[test]
    fn buffer_sink_tracks_the_transport_flush_boundary() {
        // The invariant every owned step is checked against: bytes written
        // after the last flush would merge two semantic segments into one host
        // write.
        let mut sink = BufferSink::default();
        sink.write("checkpoint").expect("write");
        sink.flush().expect("flush");
        assert!(super::verify_flush_boundary(&sink).is_ok());
        sink.write("tail").expect("write");
        assert!(super::verify_flush_boundary(&sink).is_err());
        sink.reset(0);
        assert!(super::verify_flush_boundary(&sink).is_ok());
    }

    #[test]
    fn streaming_sink_escapes_directly_tracks_flushes_and_bounds_opening_buffer() {
        let mut transport = BufferSink::default();

        // Empty escaped write must not mark transport dirty.
        let mut opening_buf = {
            let mut sink = super::StreamingSink::new(&mut transport);
            sink.write_escaped("").expect("empty escaped write");
            sink.stream_flush().expect("no-op flush");
            sink.into_opening_buf()
        };
        assert_eq!(transport.last_flush, 0);

        // Escaped text, attribute, and style-link writes mark dirty and escape directly.
        opening_buf = {
            let mut sink = super::StreamingSink::with_opening_buf(&mut transport, opening_buf);
            sink.write_escaped("a&<b>").expect("escaped text");
            sink.write_escaped_attribute("title", "x\"y'z/w")
                .expect("escaped attr");
            sink.write_component_style_link(Some("/cdn/"), "a&b.css", "r<1>")
                .expect("style link");
            sink.stream_flush().expect("flush");
            sink.into_opening_buf()
        };
        assert_eq!(transport.last_flush, transport.bytes.len());
        let first = String::from_utf8(std::mem::take(&mut transport.bytes)).expect("utf8");
        assert_eq!(
            first,
            "a&amp;&lt;b&gt; title=\"x&quot;y&#x27;z&#x2F;w\"<link rel=\"stylesheet\" href=\"&#x2F;cdn&#x2F;a&amp;b.css\" data-webui-resource=\"r&lt;1&gt;\" data-webui-strategy=\"link\">"
        );

        // Buffered component opening escapes attributes, injects deferred attrs, and reuses capacity.
        opening_buf = {
            let mut sink = super::StreamingSink::with_opening_buf(&mut transport, opening_buf);
            sink.stream_begin_component().expect("begin");
            sink.write("<x-card").expect("open");
            sink.write_escaped_attribute("label", "a&b")
                .expect("buffered escaped attr");
            sink.stream_mark_component_root().expect("mark root");
            sink.write(">").expect("close open");
            sink.stream_commit_component(Some(3), Some(1), true)
                .expect("commit");
            sink.stream_flush().expect("flush component");
            sink.into_opening_buf()
        };
        let second = String::from_utf8(std::mem::take(&mut transport.bytes)).expect("utf8");
        assert_eq!(
            second,
            "<!--ws:3--><x-card label=\"a&amp;b\" data-ws data-ws-span=\"3\" data-ws-enclosing=\"1\">"
        );

        // Outlier opening buffer shrinks back to bounded capacity on step completion.
        let retained = {
            let mut sink = super::StreamingSink::with_opening_buf(&mut transport, opening_buf);
            sink.stream_begin_component().expect("begin huge");
            sink.write(&"a".repeat(8192)).expect("huge open");
            sink.stream_mark_component_root().expect("mark huge root");
            sink.write(">").expect("close huge");
            sink.stream_commit_component(None, None, false)
                .expect("commit huge");
            sink.into_opening_buf()
        };
        assert!(retained.is_empty());
        assert!(
            retained.capacity()
                <= super::StreamingSink::<BufferSink>::MAX_RETAINED_OPENING_CAPACITY
        );
    }

    #[test]
    fn every_owned_step_ends_on_a_flush_boundary() {
        let mut parser = webui_parser::HtmlParser::new();
        parser
            .parse(
                "index.html",
                concat!(
                    "<html><head></head><body>",
                    r#"<boundary name="first"><p>1</p></boundary>"#,
                    "<hr>",
                    r#"<boundary name="second"><p>2</p></boundary>"#,
                    "<footer>tail</footer></body></html>",
                ),
            )
            .expect("parse");
        let protocol = Arc::new(Protocol::new(webui_protocol::WebUIProtocol::new(
            parser.into_fragment_records(),
        )));
        let mut session = StreamingSession::new(
            Arc::new(WebUIHandler::new()),
            protocol,
            SessionOptions::new("index.html", "/"),
        )
        .expect("session");

        let state = Arc::new(Value::Object(serde_json::Map::new()));
        let mut step = session.start(&state).expect("start");
        let mut steps = 1usize;
        while !step.done {
            step = match step.boundary.as_ref() {
                Some(boundary) => session
                    .resume(boundary.instance_id, &state, BoundaryMode::Final)
                    .expect("resume"),
                None => session.advance().expect("advance"),
            };
            steps += 1;
        }
        // start, commit, advance, commit, advance.
        assert_eq!(steps, 5);
        assert!(session.is_done());
    }

    #[cfg(feature = "streaming-tape")]
    #[test]
    fn update_borrowed_tape_matches_value_update_and_lifecycle_errors() {
        use webui_protocol::{ComponentData, InitialStateStrategy, StateProjectionMode};
        use webui_state::JsonTapeBuf;

        let make_protocol = |projected: bool| {
            let mut parser = webui_parser::HtmlParser::new();
            parser
                .component_registry_mut()
                .register_component(webui_parser::ComponentRegistration::new(
                    "live-card",
                    "<template shadowrootmode=\"open\"><p>{{title}}</p><span>{{count}}</span></template>",
                    None,
                    true,
                ))
                .expect("register component");
            parser
                .parse(
                    "index.html",
                    concat!(
                        "<html><head></head><body>",
                        r#"<boundary name="card"><live-card></live-card></boundary>"#,
                        "</body></html>",
                    ),
                )
                .expect("parse");
            let mut proto = webui_protocol::WebUIProtocol::new(parser.into_fragment_records());
            if projected {
                proto.initial_state_strategy = InitialStateStrategy::Components as i32;
                proto.components.insert(
                    "live-card".to_string(),
                    ComponentData {
                        hydration_mode: StateProjectionMode::Keys as i32,
                        hydration_keys: vec!["count".to_string(), "title".to_string()],
                        uses_shadow_dom: true,
                        ..Default::default()
                    },
                );
            } else {
                proto.components.insert(
                    "live-card".to_string(),
                    ComponentData {
                        uses_shadow_dom: true,
                        ..Default::default()
                    },
                );
            }
            proto.populate_style_closures(&["index.html"]);
            Arc::new(Protocol::new(proto))
        };

        for projected in [false, true] {
            let protocol = make_protocol(projected);
            let handler = Arc::new(WebUIHandler::new());
            let mut value_session = StreamingSession::new(
                Arc::clone(&handler),
                Arc::clone(&protocol),
                SessionOptions::new("index.html", "/"),
            )
            .expect("value session");
            let mut tape_session = StreamingSession::new(
                Arc::clone(&handler),
                Arc::clone(&protocol),
                SessionOptions::new("index.html", "/"),
            )
            .expect("tape session");

            let mut scratch = JsonTapeBuf::new();

            // 1. Invalid lifecycle: update before start must fail identically.
            let pre_patch = r#"{"title":"early","count":1}"#;
            let pre_val: Value = serde_json::from_str(pre_patch).expect("json");
            let pre_tape = scratch.parse(pre_patch).expect("tape");
            assert!(value_session
                .update(crate::BoundaryInstanceId::from_raw(1), &pre_val)
                .is_err());
            assert!(tape_session
                .update_borrowed_tape(crate::BoundaryInstanceId::from_raw(1), pre_tape)
                .is_err());

            // 2. Start & commit updatable boundary.
            let initial_json = r#"{"title":"v0","count":0,"secret":"drop-when-projected"}"#;
            let initial_val: Value = serde_json::from_str(initial_json).expect("json");
            let v_start = value_session.start(&initial_val).expect("v start");
            let t_start = tape_session
                .start_tape(Arc::new(
                    webui_state::OwnedJsonTape::parse_str(initial_json).expect("owned tape"),
                ))
                .expect("t start");
            assert_eq!(v_start.bytes, t_start.bytes);
            let id = v_start.boundary.expect("boundary").instance_id;

            let v_res = value_session
                .resume(id, &initial_val, BoundaryMode::Updatable)
                .expect("v resume");
            let t_res = tape_session
                .resume_borrowed_tape(
                    id,
                    scratch.parse(initial_json).expect("tape"),
                    BoundaryMode::Updatable,
                )
                .expect("t resume");
            assert_eq!(v_res.bytes, t_res.bytes);

            // 3. Multiple patches (escaped strings, nulls, dropped keys) reusing the same scratch
            // JsonTapeBuf must match byte-for-byte (with `preserve_order` unified across the
            // workspace, `serde_json::Map` keeps insertion order when `keys.len() >= map.len()`,
            // while tape projection emits sorted allowlist order).
            for patch_str in [
                r#"{"count":42,"secret":"never-leaked","title":"v1 </script> \"quoted\" & <escaped>"}"#,
                r#"{"count":99,"title":null}"#,
            ] {
                let patch_val: Value = serde_json::from_str(patch_str).expect("json");
                let patch_tape = scratch.parse(patch_str).expect("tape");
                let v_bytes = value_session.update(id, &patch_val).expect("v update");
                let t_bytes = tape_session
                    .update_borrowed_tape(id, patch_tape)
                    .expect("t update");
                assert_eq!(
                    v_bytes, t_bytes,
                    "update_borrowed_tape diverged from update(&Value) (projected={projected})"
                );
            }

            // 4. Invalid target & non-object patch must produce identical errors without advancing sequence.
            let invalid_target = crate::BoundaryInstanceId::from_raw(999);
            let valid_patch = r#"{"title":"bad-target","count":1}"#;
            let valid_val: Value = serde_json::from_str(valid_patch).expect("json");
            let valid_tape = scratch.parse(valid_patch).expect("tape");
            let v_bad_id = value_session
                .update(invalid_target, &valid_val)
                .unwrap_err();
            let t_bad_id = tape_session
                .update_borrowed_tape(invalid_target, valid_tape)
                .unwrap_err();
            assert_eq!(v_bad_id.to_string(), t_bad_id.to_string());

            let non_obj = "[1, 2, 3]";
            let non_obj_val: Value = serde_json::from_str(non_obj).expect("json");
            let non_obj_tape = scratch.parse(non_obj).expect("tape");
            let v_non_obj = value_session.update(id, &non_obj_val).unwrap_err();
            let t_non_obj = tape_session
                .update_borrowed_tape(id, non_obj_tape)
                .unwrap_err();
            assert_eq!(v_non_obj.to_string(), t_non_obj.to_string());

            // Follow-up valid update proves rejected calls did not advance the record sequence.
            let seq_patch = r#"{"count":100,"title":"post-error"}"#;
            let seq_val: Value = serde_json::from_str(seq_patch).expect("json");
            let seq_tape = scratch.parse(seq_patch).expect("tape");
            assert_eq!(
                value_session.update(id, &seq_val).expect("v seq"),
                tape_session
                    .update_borrowed_tape(id, seq_tape)
                    .expect("t seq")
            );

            // 5. Complete stream and verify post-completion update is rejected identically.
            assert!(value_session.advance().expect("v done").done);
            assert!(tape_session.advance().expect("t done").done);
            let post_val: Value = serde_json::from_str(r#"{"count":100}"#).expect("json");
            let post_tape = scratch.parse(r#"{"count":100}"#).expect("tape");
            assert!(value_session.update(id, &post_val).is_err());
            assert!(tape_session.update_borrowed_tape(id, post_tape).is_err());
        }
    }
}
