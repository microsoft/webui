// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Runtime-discovered progressive streaming hydration.

mod checkpoint;
mod error;
mod inventory;
mod owned;
pub(crate) mod preload_hoist;
mod root;
mod session;
mod snapshot;
mod state;
mod state_plan;
mod state_ref;
mod vm;

use crate::route_handler::Protocol;
use crate::{
    FlushWriter, HandlerError, RenderOptions, ResponseWriter, Result, WebUIHandler,
    WebUIProcessContext,
};

pub(crate) use error::streaming_boundary_error;
pub(crate) use inventory::{
    record_checkpoint_tag, record_checkpoint_tag_index, streaming_template_already_sent,
};
pub use owned::{BufferSink, SessionOptions, StreamStep, StreamingSession};
pub(crate) use root::{
    consume_streaming_component_root, ensure_no_pending_streaming_root,
    has_misplaced_streaming_root_openings, prepare_generated_streaming_root,
    validate_pending_streaming_root, validate_streaming_root_opening, ComponentHostOrigin,
};
#[cfg(feature = "serde-json")]
pub use session::StreamingState;
pub use session::{
    BoundaryDescriptor, BoundaryInstanceId, BoundaryKey, BoundaryMode, SpanInstanceId,
    StreamStatus, StreamingResponse, MAX_BOUNDARY_OCCURRENCES, MAX_CONTINUATION_DEPTH,
    MAX_KEYED_INSTANCES, MAX_SPAN_NESTING,
};
pub(crate) use state::StreamingRenderState;
#[cfg(not(all(feature = "slim-core", not(feature = "full-ssr"))))]
pub(crate) use state_plan::state_key_limit_error;
pub(crate) use state_plan::{
    build_route_reachability_bits, ContinuationStatePlan, EntryContinuationPlan,
};

use root::process_streaming_root_signal;
use state::{increment_streaming_record_sequence, require_streaming_head_start};

pub(crate) const STREAMING_MARKER: &str = "<meta name=\"webui-streaming\" content=\"1\">";

/// Fixed-capacity scratch used to assemble short streaming markers and record
/// headers.
///
/// Every `ResponseWriter::write` is a dynamic call that reaches the transport,
/// so composing a marker byte-piece by byte-piece costs several indirections
/// per boundary. Formatting into this stack buffer collapses each marker or
/// record header into a single write.
pub(super) struct MarkerBuffer {
    bytes: [u8; Self::CAPACITY],
    len: usize,
}

impl MarkerBuffer {
    const CAPACITY: usize = 160;

    pub(super) const fn new() -> Self {
        Self {
            bytes: [0; Self::CAPACITY],
            len: 0,
        }
    }

    pub(super) fn push_str(&mut self, text: &str) -> Result<()> {
        let end = self
            .len
            .checked_add(text.len())
            .filter(|end| *end <= Self::CAPACITY)
            .ok_or_else(marker_overflow_error)?;
        self.bytes[self.len..end].copy_from_slice(text.as_bytes());
        self.len = end;
        Ok(())
    }

    pub(super) fn push_usize(&mut self, mut value: usize) -> Result<()> {
        let mut digits = [0u8; 20];
        let mut offset = digits.len();
        loop {
            offset = offset.checked_sub(1).ok_or_else(marker_overflow_error)?;
            digits[offset] =
                b'0' + u8::try_from(value % 10).map_err(|_| marker_overflow_error())?;
            value /= 10;
            if value == 0 {
                break;
            }
        }
        let end = self
            .len
            .checked_add(digits.len() - offset)
            .filter(|end| *end <= Self::CAPACITY)
            .ok_or_else(marker_overflow_error)?;
        self.bytes[self.len..end].copy_from_slice(&digits[offset..]);
        self.len = end;
        Ok(())
    }

    pub(super) fn flush_to<W: ResponseWriter + ?Sized>(&mut self, writer: &mut W) -> Result<()> {
        let text =
            std::str::from_utf8(&self.bytes[..self.len]).map_err(|_| marker_overflow_error())?;
        let result = writer.write(text);
        self.len = 0;
        result
    }
}

/// Write `<prefix><id>-->` with a single writer call.
pub(super) fn write_range_marker<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    prefix: &str,
    id: u32,
) -> Result<()> {
    write_id_wrapped(writer, prefix, id, "-->")
}

/// Write `<prefix><id><suffix>` with a single stack-buffered writer call.
pub(super) fn write_id_wrapped<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    prefix: &str,
    id: u32,
    suffix: &str,
) -> Result<()> {
    let mut buffer = MarkerBuffer::new();
    buffer.push_str(prefix)?;
    buffer.push_usize(usize::try_from(id).map_err(|_| marker_overflow_error())?)?;
    buffer.push_str(suffix)?;
    buffer.flush_to(writer)
}

#[cold]
#[inline(never)]
fn marker_overflow_error() -> HandlerError {
    HandlerError::Invariant("streaming marker exceeded its fixed buffer".to_string())
}

struct StreamingSink<'w, W: FlushWriter + ?Sized> {
    transport: &'w mut W,
    opening_buf: String,
    opening_active: bool,
    opening_root_offset: Option<usize>,
    written: usize,
}

impl<'w, W: FlushWriter + ?Sized> StreamingSink<'w, W> {
    const INITIAL_OPENING_CAPACITY: usize = 128;
    const MAX_RETAINED_OPENING_CAPACITY: usize = 4096;

    fn new(transport: &'w mut W) -> Self {
        Self::with_opening_buf(transport, String::new())
    }

    fn with_opening_buf(transport: &'w mut W, mut opening_buf: String) -> Self {
        opening_buf.clear();
        Self {
            transport,
            opening_buf,
            opening_active: false,
            opening_root_offset: None,
            written: 0,
        }
    }

    #[inline]
    fn reset_opening_buf(&mut self) {
        self.opening_buf.clear();
        if self.opening_buf.capacity() > Self::MAX_RETAINED_OPENING_CAPACITY {
            self.opening_buf.shrink_to(Self::INITIAL_OPENING_CAPACITY);
        }
    }

    fn into_opening_buf(mut self) -> String {
        self.reset_opening_buf();
        self.opening_buf
    }

    #[inline]
    fn write_direct(&mut self, content: &str) -> Result<()> {
        self.written |= content.len();
        self.transport.write(content)
    }
}

impl<W: FlushWriter + ?Sized> ResponseWriter for StreamingSink<'_, W> {
    #[inline]
    fn reserve(&mut self, additional: usize) {
        if self.opening_active {
            self.opening_buf.reserve(additional);
        } else {
            self.transport.reserve(additional);
        }
    }

    fn write(&mut self, content: &str) -> Result<()> {
        if self.opening_active {
            self.opening_buf.push_str(content);
            return Ok(());
        }
        self.write_direct(content)
    }

    #[inline]
    fn write_u64(&mut self, value: u64) -> Result<()> {
        if self.opening_active {
            let mut buf = [0u8; 20];
            if let Ok(s) = std::str::from_utf8(webui_state::format_u64_bytes(value, &mut buf)) {
                self.opening_buf.push_str(s);
            }
            return Ok(());
        }
        self.written |= 1;
        self.transport.write_u64(value)
    }

    #[inline]
    fn write_i64(&mut self, value: i64) -> Result<()> {
        if self.opening_active {
            let mut buf = [0u8; 21];
            if let Ok(s) = std::str::from_utf8(webui_state::format_i64_bytes(value, &mut buf)) {
                self.opening_buf.push_str(s);
            }
            return Ok(());
        }
        self.written |= 1;
        self.transport.write_i64(value)
    }

    fn write_escaped(&mut self, content: &str) -> Result<()> {
        if self.opening_active {
            crate::append_escaped_to_string(&mut self.opening_buf, content);
            return Ok(());
        }
        self.written |= content.len();
        self.transport.write_escaped(content)
    }

    fn write_escaped_attribute(&mut self, name: &str, value: &str) -> Result<()> {
        if self.opening_active {
            self.opening_buf.push(' ');
            self.opening_buf.push_str(name);
            self.opening_buf.push_str("=\"");
            crate::append_escaped_to_string(&mut self.opening_buf, value);
            self.opening_buf.push('"');
            return Ok(());
        }
        self.written |= 1;
        self.transport.write_escaped_attribute(name, value)
    }

    fn write_attribute(&mut self, name: &str, value: &str) -> Result<()> {
        if self.opening_active {
            crate::response_writer::append_attribute_to_string(&mut self.opening_buf, name, value);
            return Ok(());
        }
        self.written |= 1;
        self.transport.write_attribute(name, value)
    }

    #[inline]
    fn write_prefixed_escaped_attribute(&mut self, prefix: &str, value: &str) -> Result<()> {
        if self.opening_active {
            self.opening_buf.reserve(prefix.len() + value.len() + 1);
            self.opening_buf.push_str(prefix);
            crate::append_escaped_to_string(&mut self.opening_buf, value);
            self.opening_buf.push('"');
            return Ok(());
        }
        self.written |= 1;
        self.transport
            .write_prefixed_escaped_attribute(prefix, value)
    }

    #[inline]
    fn write_prefixed_attribute(&mut self, prefix: &str, value: &str) -> Result<()> {
        if self.opening_active {
            self.opening_buf.reserve(prefix.len() + value.len() + 1);
            self.opening_buf.push_str(prefix);
            self.opening_buf.push_str(value);
            self.opening_buf.push('"');
            return Ok(());
        }
        self.written |= 1;
        self.transport.write_prefixed_attribute(prefix, value)
    }

    #[inline]
    fn write_raw_utf8_bytes(&mut self, bytes: &[u8]) -> Option<Result<()>> {
        if self.opening_active {
            return None;
        }
        self.written |= bytes.len();
        self.transport.write_raw_utf8_bytes(bytes)
    }

    #[inline]
    fn as_byte_buf_mut(&mut self) -> Option<&mut Vec<u8>> {
        if self.opening_active {
            return None;
        }
        if let Some(buf) = self.transport.as_byte_buf_mut() {
            self.written |= 1;
            return Some(buf);
        }
        None
    }

    #[inline]
    fn as_string_mut(&mut self) -> Option<&mut String> {
        if self.opening_active {
            return None;
        }
        if let Some(out) = self.transport.as_string_mut() {
            self.written |= 1;
            return Some(out);
        }
        None
    }

    fn write_boolean_attribute(&mut self, name: &str) -> Result<()> {
        if self.opening_active {
            crate::response_writer::append_boolean_attribute_to_string(&mut self.opening_buf, name);
            return Ok(());
        }
        self.written |= 1;
        self.transport.write_boolean_attribute(name)
    }

    fn write_component_style_link(
        &mut self,
        base: Option<&str>,
        href: &str,
        resource: &str,
    ) -> Result<()> {
        if self.opening_active {
            crate::response_writer::append_component_style_link_to_string(
                &mut self.opening_buf,
                base,
                href,
                resource,
            );
            return Ok(());
        }
        self.written |= 1;
        self.transport
            .write_component_style_link(base, href, resource)
    }

    fn end(&mut self) -> Result<()> {
        self.transport.end()
    }

    fn stream_flush(&mut self) -> Result<()> {
        if self.opening_active {
            return Err(streaming_invariant_error(
                "streaming flush attempted while a component opening was buffered",
            ));
        }
        // A flush at a position already delivered would cost a syscall without
        // releasing a byte, so semantic steps that produced no output between
        // two checkpoints collapse into the earlier flush.
        if self.written == 0 {
            return Ok(());
        }
        self.written = 0;
        self.transport.flush()
    }

    fn stream_begin_component(&mut self) -> Result<()> {
        if self.opening_active {
            return Err(streaming_invariant_error(
                "nested component opening buffers are not valid",
            ));
        }
        self.opening_buf.clear();
        if self.opening_buf.capacity() == 0 {
            self.opening_buf.reserve(Self::INITIAL_OPENING_CAPACITY);
        }
        self.opening_active = true;
        self.opening_root_offset = None;
        Ok(())
    }

    fn stream_mark_component_root(&mut self) -> Result<()> {
        if !self.opening_active {
            return Err(streaming_invariant_error(
                "component root marker has no buffered opening",
            ));
        }
        if self
            .opening_root_offset
            .replace(self.opening_buf.len())
            .is_some()
        {
            return Err(streaming_invariant_error(
                "component opening contains duplicate root markers",
            ));
        }
        Ok(())
    }

    fn stream_commit_component(
        &mut self,
        span_id: Option<u32>,
        enclosing_span_id: Option<u32>,
        deferred: bool,
    ) -> Result<()> {
        if !self.opening_active {
            return Err(streaming_invariant_error(
                "component opening commit has no buffered bytes",
            ));
        }
        self.opening_active = false;
        let Some(root_offset) = self.opening_root_offset.take() else {
            self.reset_opening_buf();
            return Err(streaming_invariant_error(
                "buffered component opening has no compiler root marker",
            ));
        };
        if let Some(id) = span_id {
            write_range_marker(self.transport, "<!--ws:", id)?;
            self.written |= 1;
        }
        let head = &self.opening_buf[..root_offset];
        if !head.is_empty() {
            self.written |= head.len();
            self.transport.write(head)?;
        }
        if deferred {
            self.written |= 1;
            if span_id.is_none() && enclosing_span_id.is_none() {
                self.transport.write(" data-ws")?;
            } else {
                let mut marker = MarkerBuffer::new();
                marker.push_str(" data-ws")?;
                if let Some(id) = span_id {
                    marker.push_str(" data-ws-span=\"")?;
                    marker.push_usize(usize::try_from(id).map_err(|_| marker_overflow_error())?)?;
                    marker.push_str("\"")?;
                }
                if let Some(id) = enclosing_span_id {
                    marker.push_str(" data-ws-enclosing=\"")?;
                    marker.push_usize(usize::try_from(id).map_err(|_| marker_overflow_error())?)?;
                    marker.push_str("\"")?;
                }
                marker.flush_to(self.transport)?;
            }
        }
        let tail = &self.opening_buf[root_offset..];
        if !tail.is_empty() {
            self.written |= tail.len();
            self.transport.write(tail)?;
        }
        self.reset_opening_buf();
        Ok(())
    }
}

#[cold]
#[inline(never)]
fn streaming_invariant_error(reason: &'static str) -> HandlerError {
    HandlerError::Invariant(reason.to_string())
}

#[inline]
pub(super) fn streaming_state<'a, 'data, 'output>(
    context: &'a mut WebUIProcessContext<'data, '_, 'output>,
) -> Result<&'a mut StreamingRenderState<'data, 'output>> {
    context.streaming.as_deref_mut().ok_or_else(|| {
        streaming_invariant_error("streaming signal processed outside a streaming render")
    })
}

pub(super) fn flush_streaming_transport(
    context: &mut WebUIProcessContext<'_, '_, '_>,
) -> Result<()> {
    if context.streaming.is_none() {
        return Err(HandlerError::Invariant(
            "streaming flush requested outside a streaming render".to_string(),
        ));
    }
    context.writer.stream_flush()
}

impl WebUIHandler {
    pub(crate) fn process_streaming_signal<'data>(
        &self,
        value: &'data str,
        context: &mut WebUIProcessContext<'data, '_, '_>,
    ) -> Result<bool> {
        if context
            .streaming
            .as_ref()
            .is_some_and(|streaming| streaming.body_ended)
        {
            return Err(streaming_boundary_error(
                value,
                "structural signal arrived after body_end",
            ));
        }

        if value == "head_start" {
            if context
                .streaming
                .as_ref()
                .is_some_and(|streaming| streaming.head_marker_emitted)
            {
                return Err(HandlerError::DuplicateStreamingHeadStart);
            }
            context.writer.write(STREAMING_MARKER)?;
            streaming_state(context)?.head_marker_emitted = true;
            return Ok(true);
        }

        if value.starts_with(root::STREAMING_ROOT_PREFIX) {
            process_streaming_root_signal(value, context)?;
            return Ok(true);
        }

        if value == "body_end" {
            require_streaming_head_start(context, "body_end")?;
            if context
                .streaming
                .as_ref()
                .is_some_and(|streaming| streaming.active_boundary.is_some())
            {
                return Err(streaming_boundary_error(
                    value,
                    "body ended while a boundary body was still rendering",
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
            let sequence = streaming_state(context)?.next_record_sequence;
            self.emit_streaming_terminal(sequence, context)?;
            {
                let streaming = streaming_state(context)?;
                increment_streaming_record_sequence("terminal", streaming)?;
                streaming.body_ended = true;
            }
            context.body_end_emitted = true;
            return Ok(true);
        }

        if value == "head_end" {
            require_streaming_head_start(context, "head_end")?;
        } else if value == "body_start" {
            require_streaming_head_start(context, "body_start")?;
        }
        Ok(false)
    }

    /// Render every runtime boundary in document order as final.
    ///
    /// Uses one prepared render context and borrows the caller's state for the
    /// complete traversal, avoiding state cloning and per-boundary context
    /// teardown while coalescing transport flushes to committed `<boundary>`
    /// checkpoints and the terminal record (omitting pre-boundary shell and
    /// non-boundary component-span flushes). Hosts that need shell-first
    /// delivery, asynchronous work between occurrences, out-of-order deferral,
    /// or state updates should use [`Self::stream_response`] or
    /// [`StreamingSession`].
    pub fn render_streaming<'a, S: crate::StateSource + ?Sized, W: FlushWriter + ?Sized>(
        &self,
        protocol: &'a Protocol,
        state: &S,
        options: &RenderOptions<'a>,
        writer: &'a mut W,
    ) -> Result<()> {
        self.stream_response_one_shot(protocol, options, writer)?
            .render_all(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Sink(String);

    impl ResponseWriter for Sink {
        fn write(&mut self, content: &str) -> Result<()> {
            self.0.push_str(content);
            Ok(())
        }

        fn end(&mut self) -> Result<()> {
            Ok(())
        }
    }

    impl FlushWriter for Sink {
        fn flush(&mut self) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn streaming_sink_caps_opening_buffer_on_commit_and_error() -> Result<()> {
        let mut out = Sink::default();
        let mut sink = StreamingSink::new(&mut out);
        sink.stream_begin_component()?;
        let large_opening = format!("<div data-pad=\"{}\">", "x".repeat(8192));
        sink.write(&large_opening)?;
        sink.stream_mark_component_root()?;
        assert!(sink.opening_buf.capacity() > StreamingSink::<Sink>::MAX_RETAINED_OPENING_CAPACITY);

        sink.stream_commit_component(None, None, false)?;
        assert!(sink.opening_buf.is_empty());
        assert!(
            sink.opening_buf.capacity() <= StreamingSink::<Sink>::MAX_RETAINED_OPENING_CAPACITY,
            "expected opening_buf capacity to shrink after commit, got {}",
            sink.opening_buf.capacity()
        );

        // Missing root marker also clears and caps the opening buffer on error.
        sink.stream_begin_component()?;
        sink.write(&large_opening)?;
        assert!(sink.stream_commit_component(None, None, false).is_err());
        assert!(sink.opening_buf.is_empty());
        assert!(
            sink.opening_buf.capacity() <= StreamingSink::<Sink>::MAX_RETAINED_OPENING_CAPACITY
        );
        assert_eq!(out.0, large_opening);
        Ok(())
    }
}
