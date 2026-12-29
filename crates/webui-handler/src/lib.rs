// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! WebUI Handler implementation for Rust.
//!
//! This crate provides functionality to process and render WebUI protocols
//! into final HTML output based on provided data.

#[cfg(feature = "serde-json")]
#[doc(hidden)]
pub mod aot_runtime;
pub mod css_module;
#[cfg(all(feature = "slim-core", not(feature = "full-ssr")))]
mod feature_stubs;
pub(crate) mod html_encode;
#[cfg(not(all(feature = "slim-core", not(feature = "full-ssr"))))]
mod hydration_reads;
#[cfg(all(feature = "slim-core", not(feature = "full-ssr")))]
use feature_stubs::hydration_reads;
#[cfg(not(all(feature = "slim-core", not(feature = "full-ssr"))))]
mod lazy;
#[cfg(all(feature = "slim-core", not(feature = "full-ssr")))]
use feature_stubs::lazy;
mod lazy_pack;
#[cfg(feature = "packs")]
pub mod lazy_packs;
#[cfg(not(all(feature = "slim-core", not(feature = "full-ssr"))))]
pub mod mpa;
#[cfg(all(feature = "slim-core", not(feature = "full-ssr")))]
pub use feature_stubs::mpa;
pub mod plugin;
mod render_capacity;
mod response_writer;
pub mod route_handler;
pub mod route_matcher;
pub(crate) mod route_renderer;
#[cfg(feature = "shards")]
pub mod shards;
#[cfg(feature = "shards")]
pub use shards::{MissingShardError, PreparedShardRoute, ShardPlanMode, ShardRef};
pub(crate) mod small_sort;
pub(crate) mod streaming;
mod template_assets;
#[cfg(not(all(feature = "slim-core", not(feature = "full-ssr"))))]
pub(crate) mod virtual_ssr;
#[cfg(all(feature = "slim-core", not(feature = "full-ssr")))]
pub(crate) use feature_stubs::virtual_ssr;

#[doc(hidden)]
pub use html_encode::{append_escaped_to_bytes, append_escaped_to_string};
#[doc(hidden)]
pub use render_capacity::RenderCapacityHints;
#[doc(hidden)]
pub use response_writer::{
    append_attribute_to_bytes, append_attribute_to_string, append_boolean_attribute_to_bytes,
    append_boolean_attribute_to_string, append_component_style_link_to_string,
};
#[cfg(test)]
extern crate self as webui_handler;

pub use mpa::{
    collect_get_route_patterns, render_mpa_head_tags, write_mpa_head_tags, MpaNavigationConfig,
    SpeculationAction, SpeculationEagerness,
};
pub use route_handler::Protocol;
#[cfg(feature = "derive")]
#[doc(hidden)]
pub use webui_state::__derive::WebUIStateFacade;
#[cfg(feature = "derive")]
pub use webui_state::__derive::WebUIStateHandler as WebUIState;
#[doc(hidden)]
pub use webui_state::{
    format_i64_bytes, format_u64_bytes, serde_json_preserves_order, write_json_str, write_json_u64,
};
pub use webui_state::{
    with_thread_local_tape, JsonTape, JsonTapeBuf, OwnedJsonTape, PatchedStateObject,
    StateArrayRef, StateKind, StateObject, StateObjectRef, StateRef, StateSeq, StateSource,
    TapeError, MAX_RETAINED_TAPE_BYTES,
};
#[doc(hidden)]
pub use webui_state::{
    FieldTag, TypedAbsent, TypedField, TypedIterOutcome, TypedIterable, TypedLength, TypedMaybe,
};

/// Minimal HTML escaper for the 6 XSS-critical characters
/// (`& < > " ' /`). Returns `Cow::Borrowed` when no escaping is
/// needed (zero allocation on the happy path), `Cow::Owned` when
/// any character had to be replaced.
///
/// Re-exported here so external callers of `RenderOptions::with_head_inject`
/// / `with_body_inject` can pre-escape untrusted content with the
/// same escaper the handler uses internally for SSR text content,
/// without having to pull in a separate HTML-escape crate.
pub use html_encode::encode_safe;

use plugin::{
    BootstrapExtensionContext, HandlerPlugin, WebUiTemplatePayload, PLUGIN_HOOK_ELEMENT_DATA,
    PLUGIN_HOOK_NON_RAW_BINDING, PLUGIN_HOOK_REPEAT_ITEM_END, PLUGIN_HOOK_SCOPE,
};
use route_handler::{ComponentReachabilityIndex, PreparedShadowStyle};
use route_matcher::CompiledRouteIndex;
#[cfg(feature = "serde-json")]
use serde::Serialize;
#[cfg(feature = "serde-json")]
use serde_json::Value;
use std::borrow::Cow;
use std::cell::{Cell, OnceCell};
use std::collections::{HashMap, HashSet};
use std::fmt;
#[cfg(test)]
use std::fmt::Write as _;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::OnceLock;
#[cfg(feature = "serde-json")]
pub use streaming::StreamingState;
use streaming::{
    consume_streaming_component_root, ensure_no_pending_streaming_root,
    prepare_generated_streaming_root, record_checkpoint_tag, streaming_template_already_sent,
    validate_pending_streaming_root, validate_streaming_root_opening, ComponentHostOrigin,
    StreamingRenderState,
};
pub use streaming::{
    BoundaryDescriptor, BoundaryInstanceId, BoundaryKey, BoundaryMode, BufferSink, SessionOptions,
    SpanInstanceId, StreamStatus, StreamStep, StreamingResponse, StreamingSession,
    MAX_BOUNDARY_OCCURRENCES, MAX_CONTINUATION_DEPTH, MAX_KEYED_INSTANCES, MAX_SPAN_NESTING,
};
use webui_expressions::{evaluate_with_state_resolver, ExpressionError};
use webui_protocol::{
    web_ui_fragment::Fragment, ComponentAssetStylePreload, ComponentWorkPolicy, FragmentList,
    InitialStateStrategy, StateProjectionMode, WebUIFragment, WebUIProtocol,
};
use webui_state::find_in_state_ref;
use webui_state::{write_state_ref_json, OwnedValue};

/// Error types for the WebUI handler.
#[derive(Debug)]
pub enum HandlerError {
    Rendering(String),

    /// Host-supplied state JSON could not be parsed or validated.
    ///
    /// This is a caller input error, not a render failure. Bindings map it to
    /// their own state-error type, so it must stay distinguishable from
    /// [`HandlerError::Rendering`] without inspecting the message text.
    InvalidState(String),

    Invariant(String),

    MissingFragment(String),

    MissingData(String),

    TypeError(String),

    Protocol(webui_protocol::ProtocolError),

    Evaluation(String),

    Io(std::io::Error),

    Writer(String),

    PluginData(String),

    /// The HTTP client disconnected before the render completed.
    ///
    /// Streaming `ResponseWriter` implementations return this from
    /// `write()` once their channel/socket is closed, so the handler
    /// can abort the render rather than do CPU work that has nowhere
    /// to go. Allocation-free (the variant carries no payload).
    ClientDisconnected,

    /// The streaming writer's flush exceeded its configured deadline.
    ///
    /// Indicates a slow/unresponsive consumer (slow-loris client,
    /// stuck proxy, etc.). The render thread is freed; downstream
    /// telemetry should distinguish this from `ClientDisconnected`
    /// so ops can alert on slow-client attacks.
    StreamTimeout,

    /// A streaming-boundary signal was malformed or arrived out of order.
    ///
    /// The payload is boxed so this cold, streaming-only variant does not
    /// widen [`HandlerError`] — and therefore `Result<(), HandlerError>`
    /// threaded through the entire hot legacy render path — with two inline
    /// `String`s.
    StreamingBoundary(Box<StreamingBoundaryError>),

    /// A streaming render ended without its structural `body_end` signal.
    MissingStreamingBodyEnd,

    /// Streaming initialization cannot be emitted before document content.
    MissingStreamingHeadStart {
        /// Structural point that made initialization too late.
        before: &'static str,
    },

    /// A malformed protocol emitted streaming initialization more than once.
    DuplicateStreamingHeadStart,

    /// A sharded protocol render attempted to read a declared fragment whose
    /// owning shard is not currently resident.
    #[cfg(feature = "shards")]
    MissingShard(Box<shards::MissingShardError>),
}

impl fmt::Display for HandlerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rendering(msg) => write!(f, "Rendering error: {msg}"),
            Self::InvalidState(msg) => write!(f, "invalid state JSON: {msg}"),
            Self::Invariant(msg) => write!(f, "Rendering invariant error: {msg}"),
            Self::MissingFragment(msg) => write!(f, "Missing fragment: {msg}"),
            Self::MissingData(msg) => write!(f, "Missing data field: {msg}"),
            Self::TypeError(msg) => write!(f, "Type error: {msg}"),
            Self::Protocol(err) => write!(f, "Protocol error: {err}"),
            Self::Evaluation(msg) => write!(f, "Evaluation error: {msg}"),
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::Writer(msg) => write!(f, "Writer error: {msg}"),
            Self::PluginData(msg) => write!(f, "Plugin data error: {msg}"),
            Self::ClientDisconnected => f.write_str("client disconnected"),
            Self::StreamTimeout => f.write_str("streaming flush timed out"),
            Self::StreamingBoundary(err) => {
                write!(
                    f,
                    "invalid streaming boundary signal `{}`: {}",
                    err.signal, err.reason
                )
            }
            Self::MissingStreamingBodyEnd => f.write_str(
                "streaming render ended before `body_end`; no terminal boundary record was emitted",
            ),
            Self::MissingStreamingHeadStart { before } => write!(
                f,
                "streaming protocol is missing the required `head_start` signal before `{before}`; \
                 rebuild the protocol with streaming-boundary parser support"
            ),
            Self::DuplicateStreamingHeadStart => {
                f.write_str("streaming protocol emitted duplicate `head_start` signals")
            }
            #[cfg(feature = "shards")]
            Self::MissingShard(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for HandlerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Protocol(err) => Some(err),
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<webui_protocol::ProtocolError> for HandlerError {
    fn from(err: webui_protocol::ProtocolError) -> Self {
        Self::Protocol(err)
    }
}

impl From<std::io::Error> for HandlerError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

/// Boxed payload for [`HandlerError::StreamingBoundary`].
///
/// Kept behind a `Box` so the streaming-validation variant contributes only a
/// pointer-sized payload to [`HandlerError`], keeping the common
/// `Result<(), HandlerError>` small on the ordinary render path where these
/// boundary errors never occur.
#[derive(Debug)]
pub struct StreamingBoundaryError {
    /// The logical structural token (the internal namespace is stripped).
    pub signal: String,
    /// Actionable validation failure.
    pub reason: String,
}

pub type Result<T> = std::result::Result<T, HandlerError>;

#[cold]
#[inline(never)]
fn invalid_fragment_range_error(
    range: &std::ops::Range<usize>,
    fragment_count: usize,
) -> HandlerError {
    HandlerError::Invariant(format!(
        "fragment range {}..{} exceeds fragment count {fragment_count}",
        range.start, range.end
    ))
}

#[cold]
#[inline(never)]
fn route_style_plan_missing_error() -> HandlerError {
    HandlerError::Invariant(
        "matched route style targets were computed without a route chain".to_string(),
    )
}

#[cold]
#[inline(never)]
fn route_style_plan_length_error(routes: usize, targets: usize) -> HandlerError {
    HandlerError::Invariant(format!(
        "matched route style target count {targets} does not match route count {routes}"
    ))
}

/// Interface for writing rendered output
pub trait ResponseWriter {
    /// Write content to the output
    fn write(&mut self, content: &str) -> Result<()>;

    /// Write untrusted text with the same HTML escaping as [`encode_safe`].
    ///
    /// Buffered writers may override this to append encoded text directly
    /// without allocating an intermediate string.
    fn write_escaped(&mut self, content: &str) -> Result<()> {
        self.write(&encode_safe(content))
    }

    /// Write a quoted HTML attribute, escaping its untrusted value.
    ///
    /// The name must already be a valid, trusted attribute name. Implementations
    /// must preserve the six entity replacements used by [`encode_safe`].
    fn write_escaped_attribute(&mut self, name: &str, value: &str) -> Result<()> {
        self.write_attribute(name, &encode_safe(value))
    }

    /// Write one complete quoted HTML attribute.
    #[doc(hidden)]
    fn write_attribute(&mut self, name: &str, value: &str) -> Result<()> {
        self.write(" ")?;
        self.write(name)?;
        self.write("=\"")?;
        self.write(value)?;
        self.write("\"")
    }

    /// Write one complete boolean HTML attribute.
    #[doc(hidden)]
    fn write_boolean_attribute(&mut self, name: &str) -> Result<()> {
        self.write(" ")?;
        self.write(name)
    }

    /// Write a compiler-owned stylesheet link with its selected base, if any.
    #[doc(hidden)]
    fn write_component_style_link(
        &mut self,
        base: Option<&str>,
        href: &str,
        resource: &str,
    ) -> Result<()> {
        self.write("<link rel=\"stylesheet\" href=\"")?;
        if let Some(base) = base {
            self.write_escaped(base)?;
        }
        self.write_escaped(href)?;
        self.write("\" data-webui-resource=\"")?;
        self.write(&encode_safe(resource))?;
        self.write("\" data-webui-strategy=\"link\">")
    }

    /// Hint that at least `additional` more bytes are about to be written.
    ///
    /// Buffered writers may override this to pre-allocate space (for example
    /// before rendering a `<for>` repeat whose length is known at runtime).
    #[inline]
    fn reserve(&mut self, _additional: usize) {}

    /// Write an unsigned 64-bit integer as ASCII decimal digits.
    #[doc(hidden)]
    #[inline]
    fn write_u64(&mut self, value: u64) -> Result<()> {
        let mut buf = [0u8; 20];
        let digits = webui_state::format_u64_bytes(value, &mut buf);
        match std::str::from_utf8(digits) {
            Ok(s) => self.write(s),
            Err(_) => self.write("0"),
        }
    }

    /// Write a signed 64-bit integer as ASCII decimal digits.
    #[doc(hidden)]
    #[inline]
    fn write_i64(&mut self, value: i64) -> Result<()> {
        let mut buf = [0u8; 21];
        let digits = webui_state::format_i64_bytes(value, &mut buf);
        match std::str::from_utf8(digits) {
            Ok(s) => self.write(s),
            Err(_) => self.write("0"),
        }
    }

    /// Write a pre-formatted attribute prefix (`" name=\""`), an HTML-escaped value, and closing `'"'`.
    #[doc(hidden)]
    #[inline]
    fn write_prefixed_escaped_attribute(&mut self, prefix: &str, value: &str) -> Result<()> {
        self.write(prefix)?;
        self.write_escaped(value)?;
        self.write("\"")
    }

    /// Write a pre-formatted attribute prefix (`" name=\""`), an already-safe value, and closing `'"'`.
    #[doc(hidden)]
    #[inline]
    fn write_prefixed_attribute(&mut self, prefix: &str, value: &str) -> Result<()> {
        self.write(prefix)?;
        self.write(value)?;
        self.write("\"")
    }

    /// Write already-validated UTF-8 JSON bytes directly if the writer is byte-backed.
    ///
    /// Returns `Some(result)` when handled directly without a UTF-8 scan; the default
    /// `None` lets callers fall back to `std::str::from_utf8` + `self.write`.
    #[doc(hidden)]
    #[inline]
    fn write_raw_utf8_bytes(&mut self, _bytes: &[u8]) -> Option<Result<()>> {
        None
    }

    /// Borrow an underlying contiguous UTF-8 byte buffer when the writer
    /// appends directly into a `Vec<u8>`, allowing AOT streaming components to
    /// monomorphize writes without virtual dispatch.
    #[doc(hidden)]
    #[inline]
    fn as_byte_buf_mut(&mut self) -> Option<&mut Vec<u8>> {
        None
    }

    /// Borrow an underlying contiguous `String` buffer when the writer appends
    /// directly into a `String`, allowing AOT streaming components to
    /// monomorphize writes without virtual dispatch.
    #[doc(hidden)]
    #[inline]
    fn as_string_mut(&mut self) -> Option<&mut String> {
        None
    }

    /// Finalize the output
    fn end(&mut self) -> Result<()>;

    /// Hand buffered bytes to the transport at a committed streaming boundary.
    ///
    /// Internal hook used only by the progressive streaming render path so the
    /// request-local sink can flush its concrete transport without a shared-cell
    /// borrow or a second virtual dispatch on every write. Ordinary writers keep
    /// the no-op default; hosts must not override or depend on this — implement
    /// [`FlushWriter`] and use [`WebUIHandler::render_streaming`] instead.
    #[doc(hidden)]
    fn stream_flush(&mut self) -> Result<()> {
        Ok(())
    }

    #[doc(hidden)]
    fn stream_begin_component(&mut self) -> Result<()> {
        Err(HandlerError::Invariant(
            "component opening buffering requires a streaming sink".to_string(),
        ))
    }

    #[doc(hidden)]
    fn stream_mark_component_root(&mut self) -> Result<()> {
        Err(HandlerError::Invariant(
            "component root buffering requires a streaming sink".to_string(),
        ))
    }

    #[doc(hidden)]
    fn stream_commit_component(
        &mut self,
        span_id: Option<u32>,
        enclosing_span_id: Option<u32>,
        deferred: bool,
    ) -> Result<()> {
        let _ = (span_id, enclosing_span_id, deferred);
        Err(HandlerError::Invariant(
            "component opening commit requires a streaming sink".to_string(),
        ))
    }

    #[doc(hidden)]
    fn stream_take_deferred_body(&mut self) -> Option<String> {
        None
    }
}

/// Serialize every application state key except a sorted base projection.
///
/// Streaming uses this only when a prior keyed projection is a proven subset
/// of the current full-state projection. The browser merges the emitted delta
/// over that exact prior range state.
struct StateWithoutSelectedKeys<'a> {
    value: StateRef<'a>,
    keys: KeyView<'a>,
}

impl StateWithoutSelectedKeys<'_> {
    fn write_json(&self, out: &mut Vec<u8>) {
        let Some(obj) = self.value.as_object() else {
            out.extend_from_slice(b"{}");
            return;
        };
        out.push(b'{');
        let mut first = true;
        obj.for_each_entry(&mut |key, value| {
            if key != STATE_INJECT_KEY && !self.keys.contains(key) {
                if !std::mem::replace(&mut first, false) {
                    out.push(b',');
                }
                write_json_str(out, key);
                out.push(b':');
                write_state_ref_json(out, value);
            }
        });
        out.push(b'}');
    }
}

/// A response writer that can hand buffered bytes to its transport immediately.
///
/// Progressive hydration requires this semantic flush at every committed
/// boundary. Hosts that cannot provide it must use [`WebUIHandler::render`].
pub trait FlushWriter: ResponseWriter {
    /// Hand all currently buffered bytes to the underlying transport.
    fn flush(&mut self) -> Result<()>;
}

/// Options controlling how the handler renders a protocol.
///
/// The handler performs server-side route matching: matched routes are rendered
/// visible with content; non-matched routes are rendered hidden and empty.
pub struct RenderOptions<'a> {
    /// The fragment ID to start rendering from (e.g., `"index.html"`).
    pub entry_id: &'a str,
    /// The URL path to match routes against (e.g., `"/contacts/42"`).
    pub request_path: &'a str,
    /// Optional CSP nonce for generated scripts and module-preload hints.
    /// When set, generated scripts and hints include `nonce="VALUE"` and a
    /// `<meta name="webui-nonce">` tag is emitted for the client router.
    pub nonce: Option<&'a str>,
    /// Optional HTML to emit immediately before the document's
    /// `</head>` close. Used for per-request `<link rel="preload">`
    /// hints, CSP `<meta>` tags beyond the built-in nonce, etc.
    /// Inserted at the structural `head_end` boundary identified by
    /// the parser — never matched against a byte pattern, so cannot
    /// be tricked by `</head>` literals appearing in HTML comments,
    /// `srcdoc` attributes, or inline scripts.
    pub head_inject: Option<&'a str>,
    /// Optional HTML to emit immediately before the document's
    /// `</body>` close. Used for dev livereload `<script>`, analytics
    /// snippets, OpenTelemetry trace IDs, etc.
    /// Same structural-boundary guarantee as [`head_inject`](Self::head_inject).
    pub body_inject: Option<&'a str>,
    /// Optional opt-in zero-JS MPA navigation preset (CSP-nonced Speculation
    /// Rules scoped to declared GET `<route>` patterns + optional
    /// `@view-transition { navigation: auto; }`) for pages without `WebUIRouter`.
    pub mpa_navigation: Option<&'a MpaNavigationConfig>,
    /// Optional client template inventory (`"<build_id>:<hex>"` or raw `"<hex>"`).
    ///
    /// Templates whose bit is set are omitted from `#webui-data.templates` while
    /// preserving full SSR HTML, CSS links, and per-request `state`. Build-guarded
    /// `"<build_id>:<hex>"` tokens with a mismatched build ID fall back cleanly to
    /// a cold render.
    pub inventory: Option<&'a str>,
    /// Optional client style-resource inventory (`"<build_id>:<hex>"` or raw `"<hex>"`).
    pub style_inventory: Option<&'a str>,
}

/// Reserved top-level state key carrying host-supplied render metadata.
///
/// The leading `$` marks this key as reserved host metadata rather than
/// ordinary application state.
///
/// Recognized members, each an optional string:
///
/// | Member | Effect |
/// | --- | --- |
/// | `headEnd` | HTML emitted immediately before `</head>` |
/// | `bodyStart` | HTML emitted immediately after `<body>` |
/// | `bodyEnd` | HTML emitted immediately before `</body>` |
/// | `assetBase` | Asset base for this response, overriding the protocol's build default. Document renders also write it to `<meta name="webui-asset-base">` in the head |
///
/// The key is always honored — it is part of the render state the host
/// already supplies — and is stripped from the client hydration payload.
/// Malformed HTML members are ignored, but a present `assetBase` must pass
/// [`webui_protocol::validate_asset_base`] or the render fails with
/// [`HandlerError::InvalidState`].
pub const STATE_INJECT_KEY: &str = webui_protocol::STATE_INJECT_KEY;

/// Reserved member of [`STATE_INJECT_KEY`] that overrides the asset base.
const ASSET_BASE_MEMBER: &str = "assetBase";

/// Host-supplied render metadata resolved once per render from
/// [`STATE_INJECT_KEY`].
///
/// Resolution happens when the render context is built, so each structural
/// hook costs one `Option` check instead of a state map lookup. Every field
/// borrows from the caller's state value — no clone, no allocation.
#[derive(Clone, Copy, Default)]
pub(crate) struct StateInject<'state> {
    pub(crate) head_end: Option<&'state str>,
    pub(crate) body_start: Option<&'state str>,
    pub(crate) body_end: Option<&'state str>,
    /// Validated request override for the protocol's build-default asset base.
    pub(crate) asset_base: Option<&'state str>,
}

impl<'state> StateInject<'state> {
    /// Resolve the reserved namespace from a render state value.
    ///
    /// Returns the empty set when the key is absent. HTML members that are
    /// missing, null, empty, or not strings are inert rather than errors: they
    /// are an optional side channel, and a render must not fail because a host
    /// wrote the wrong shape into one. `assetBase` is different, because a
    /// wrong base silently breaks every stylesheet and lazy region in the
    /// response: when present and not `null` it must be a valid base.
    ///
    /// # Errors
    ///
    /// Returns [`HandlerError::InvalidState`] when `assetBase` is present but
    /// is not a string or fails [`webui_protocol::validate_asset_base`].
    pub(crate) fn resolve(state: StateRef<'state>) -> Result<Self> {
        let Some(root) = state.as_object() else {
            return Ok(Self::default());
        };
        if !root.has_webui_key() {
            return Ok(Self::default());
        }
        let Some(map) = root.get(STATE_INJECT_KEY).and_then(StateRef::as_object) else {
            return Ok(Self::default());
        };
        let field = |name: &str| {
            map.get(name)
                .and_then(StateRef::as_str)
                .filter(|html| !html.is_empty())
        };
        let asset_base = match map.get(ASSET_BASE_MEMBER) {
            None => None,
            Some(val) => match val.kind() {
                StateKind::Null => None,
                StateKind::Str(base) => {
                    webui_protocol::validate_asset_base(base).map_err(invalid_asset_base_state)?;
                    Some(base)
                }
                _ => return Err(asset_base_not_a_string(val)),
            },
        };
        Ok(Self {
            head_end: field("headEnd"),
            body_start: field("bodyStart"),
            body_end: field("bodyEnd"),
            asset_base,
        })
    }

    /// The asset base for this render: the request override, else the
    /// protocol's build default, else none.
    #[inline]
    pub(crate) fn effective_asset_base<'r>(self, protocol: &'r WebUIProtocol) -> Option<&'r str>
    where
        'state: 'r,
    {
        self.asset_base
            .or_else(|| Some(protocol.asset_base.as_str()).filter(|base| !base.is_empty()))
    }
}

#[cold]
#[inline(never)]
fn invalid_asset_base_state(error: webui_protocol::AssetBaseError) -> HandlerError {
    HandlerError::InvalidState(format!(
        "`{STATE_INJECT_KEY}.{ASSET_BASE_MEMBER}`: {error}. Omit the member to use the build's asset base"
    ))
}

#[cold]
#[inline(never)]
fn asset_base_not_a_string(value: StateRef<'_>) -> HandlerError {
    let kind = match value.kind() {
        StateKind::Bool(_) => "a boolean",
        StateKind::Int(_) | StateKind::Uint(_) | StateKind::Float(_) => "a number",
        StateKind::Array(_) => "an array",
        _ => "an object",
    };
    HandlerError::InvalidState(format!(
        "`{STATE_INJECT_KEY}.{ASSET_BASE_MEMBER}` must be a string, but it is {kind}. Use a URL or path ending in '/', e.g. 'https://cdn.example.com/app/' or '/static/', or omit the member to use the build's asset base"
    ))
}

/// Write a compiler-emitted asset href as `base + path`, HTML-escaped.
///
/// The base and path are written separately so prefixing never allocates.
/// Only base-relative paths take the base.
#[inline]
pub(crate) fn write_asset_href(
    writer: &mut dyn ResponseWriter,
    base: Option<&str>,
    path: &str,
) -> Result<()> {
    if let Some(base) = base.filter(|_| is_base_relative(path)) {
        writer.write_escaped(base)?;
    }
    writer.write_escaped(path)
}

/// Whether `href` is a path relative to the asset base.
///
/// Root-relative paths, URLs with a scheme, and protocol-relative references
/// already name their location, so the asset base never prefixes them.
#[inline]
pub(crate) fn is_base_relative(href: &str) -> bool {
    !href.starts_with('/')
        && href
            .find([':', '/'])
            .is_none_or(|end| href.as_bytes()[end] == b'/')
}

impl<'a> RenderOptions<'a> {
    /// Create render options for the given entry fragment and request path.
    #[must_use]
    pub fn new(entry_id: &'a str, request_path: &'a str) -> Self {
        Self {
            entry_id,
            request_path,
            nonce: None,
            head_inject: None,
            body_inject: None,
            mpa_navigation: None,
            inventory: None,
            style_inventory: None,
        }
    }

    /// Set the CSP nonce for generated scripts and module-preload hints.
    /// Pass an empty string to disable (`None` semantics) — empty `<meta name="webui-nonce"
    /// content="">` would be browser-ignored noise.
    #[must_use]
    pub fn with_nonce(mut self, nonce: &'a str) -> Self {
        self.nonce = if nonce.is_empty() { None } else { Some(nonce) };
        self
    }

    /// Set HTML to emit immediately before `</head>`.
    /// Pass an empty string to disable (`None` semantics).
    ///
    /// # Safety (XSS warning)
    ///
    /// The provided HTML is written verbatim — **no HTML escaping is
    /// performed**. Callers MUST ensure the content is fully trusted
    /// (typically a `&'static str` or build-time-derived bytes such as
    /// dev livereload script, image preload `<link>` tags, or A/B test
    /// markers). Passing user-controlled or attacker-influenced content
    /// here is a direct cross-site scripting vulnerability. If your
    /// caller path may include untrusted data, escape with the host's
    /// HTML escaper (e.g. [`webui_handler::encode_safe`](crate::encode_safe))
    /// **before** calling this builder.
    #[must_use]
    pub fn with_head_inject(mut self, html: &'a str) -> Self {
        self.head_inject = if html.is_empty() { None } else { Some(html) };
        self
    }

    /// Set HTML to emit immediately before `</body>`.
    /// Pass an empty string to disable (`None` semantics).
    ///
    /// # Safety (XSS warning)
    ///
    /// Same contract as [`with_head_inject`](Self::with_head_inject):
    /// the HTML is written verbatim with **no escaping**, so callers
    /// MUST ensure the content is fully trusted. Untrusted content is
    /// a direct XSS vector.
    #[must_use]
    pub fn with_body_inject(mut self, html: &'a str) -> Self {
        self.body_inject = if html.is_empty() { None } else { Some(html) };
        self
    }

    /// Enable the opt-in zero-JS MPA navigation preset (Speculation Rules +
    /// optional `@view-transition { navigation: auto; }`) at `head_end`.
    #[must_use]
    pub fn with_mpa_navigation(mut self, config: &'a MpaNavigationConfig) -> Self {
        self.mpa_navigation = Some(config);
        self
    }

    /// Set the client template inventory (`"<build_id>:<hex>"` or raw `"<hex>"`)
    /// to omit already-cached templates from `#webui-data`.
    #[must_use]
    pub fn with_inventory(mut self, inventory: &'a str) -> Self {
        self.inventory = if inventory.is_empty() {
            None
        } else {
            Some(inventory)
        };
        self
    }

    /// Set the client style-resource inventory (`"<build_id>:<hex>"` or raw `"<hex>"`)
    /// to omit already-cached style definitions from `#webui-data.componentStyles`.
    #[must_use]
    pub fn with_style_inventory(mut self, style_inventory: &'a str) -> Self {
        self.style_inventory = if style_inventory.is_empty() {
            None
        } else {
            Some(style_inventory)
        };
        self
    }
}

/// The main WebUI handler that processes protocols and renders them.
///
/// The handler is stateless: plugin instances are created per-render from
/// the stored factory function, allowing concurrent renders with `&self`.
pub struct WebUIHandler {
    plugin_factory: Option<fn() -> Box<dyn HandlerPlugin>>,
    #[cfg(feature = "serde-json")]
    aot_streaming_hook: Option<aot_runtime::AotStreamingComponentHook>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum StyleClosureInstall {
    Static,
    Routed,
    Lazy,
}

pub(crate) struct ShadowStyleRoot {
    component_index: u32,
    prepared_style_slot: u16,
    static_closure_emitted: bool,
    routed_resources: Vec<u32>,
}

const NO_PREPARED_SHADOW_STYLE: u16 = u16::MAX;

impl ShadowStyleRoot {
    fn new(component_index: u32, prepared_style_slot: u16) -> Self {
        Self {
            component_index,
            prepared_style_slot,
            static_closure_emitted: false,
            routed_resources: Vec::new(),
        }
    }
}

fn prepared_shadow_style_slot(styles: &[PreparedShadowStyle], index: u32) -> Option<u16> {
    let slot = styles
        .binary_search_by_key(&index, |style| style.component_index)
        .ok()?;
    u16::try_from(slot).ok()
}

struct LoopBinding<'protocol, 'state> {
    name: &'protocol str,
    value: StateRef<'state>,
}

#[derive(Clone, Copy)]
struct VisibleLoopScope {
    start: usize,
    end: usize,
}

impl VisibleLoopScope {
    const EMPTY: Self = Self { start: 0, end: 0 };
}

/// Entry stored in an owned [`ScopeMap`].
///
/// `Absent` represents an explicitly forwarded component binding whose parent
/// expression did not resolve. It shadows outer/global state of the same name
/// while preserving missing-binding semantics (omitted whole-binding
/// attributes, empty text signals, falsy conditions).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ScopeEntry {
    Present(OwnedValue),
    Absent,
}

/// Entry stored in a zero-allocation [`BorrowedScope`].
#[derive(Clone, Copy)]
pub(crate) enum BorrowedScopeValue<'state> {
    Present(StateRef<'state>),
    Absent,
}

/// Map backing a render scope: component props or loop/local variables.
pub(crate) type ScopeMap = HashMap<String, ScopeEntry, BuildHasherDefault<ScopeKeyHasher>>;

/// Multiply-rotate hasher (the FxHash scheme used by rustc) for [`ScopeMap`].
///
/// Scope keys are prop and variable names from the compiled protocol, never
/// request data, so SipHash's flooding resistance buys nothing here. Large
/// pages insert and probe these maps tens of thousands of times per render,
/// where SipHash was a measurable share of render time.
#[derive(Clone, Copy, Default)]
pub(crate) struct ScopeKeyHasher(u64);

impl ScopeKeyHasher {
    const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;

    #[inline]
    fn add_word(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(Self::SEED);
    }
}

impl Hasher for ScopeKeyHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let (words, tail) = bytes.as_chunks::<8>();
        for word in words {
            self.add_word(u64::from_le_bytes(*word));
        }
        if !tail.is_empty() {
            let mut word = [0u8; 8];
            word[..tail.len()].copy_from_slice(tail);
            self.add_word(u64::from_le_bytes(word));
        }
    }

    #[inline]
    fn write_u8(&mut self, byte: u8) {
        self.add_word(u64::from(byte));
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy)]
struct LocalValueSources<'ctx, 'protocol, 'state> {
    owned: &'ctx ScopeMap,
    borrowed: &'ctx BorrowedScope<'protocol, 'state>,
}

/// Route level an `<outlet />` matches against.
pub(crate) type RouteChildren<'protocol> = Cow<'protocol, [webui_protocol::WebUiFragmentRoute]>;

#[derive(Default)]
pub(crate) struct BorrowedScope<'protocol, 'state> {
    inline: [Option<(&'protocol str, BorrowedScopeValue<'state>)>; INLINE_SCOPE_SLOTS],
    inline_len: usize,
    overflow: Vec<(&'protocol str, BorrowedScopeValue<'state>)>,
}

impl<'protocol, 'state> BorrowedScope<'protocol, 'state> {
    pub(crate) fn get(&self, name: &str) -> Option<BorrowedScopeValue<'state>> {
        if self.inline_len == 0 {
            return None;
        }
        if let Some((entry_name, value)) = self.inline[0].as_ref() {
            if *entry_name == name {
                return Some(*value);
            }
        }
        for (entry_name, value) in self.inline[1..self.inline_len].iter().flatten() {
            if *entry_name == name {
                return Some(*value);
            }
        }
        self.overflow
            .iter()
            .find_map(|(entry_name, value)| (*entry_name == name).then_some(*value))
    }

    fn insert(
        &mut self,
        name: &'protocol str,
        value: BorrowedScopeValue<'state>,
    ) -> Option<BorrowedScopeValue<'state>> {
        for (entry_name, current) in self.inline[..self.inline_len].iter_mut().flatten() {
            if *entry_name == name {
                return Some(std::mem::replace(current, value));
            }
        }
        for (entry_name, current) in &mut self.overflow {
            if *entry_name == name {
                return Some(std::mem::replace(current, value));
            }
        }
        if self.inline_len < INLINE_SCOPE_SLOTS {
            self.inline[self.inline_len] = Some((name, value));
            self.inline_len += 1;
        } else {
            self.overflow.push((name, value));
        }
        None
    }

    fn remove(&mut self, name: &str) -> Option<BorrowedScopeValue<'state>> {
        if let Some(index) = self.inline[..self.inline_len].iter().position(|entry| {
            entry
                .as_ref()
                .is_some_and(|(entry_name, _)| *entry_name == name)
        }) {
            let removed = self.inline[index].take().map(|(_, value)| value);
            if let Some(entry) = self.overflow.pop() {
                self.inline[index] = Some(entry);
            } else {
                self.inline_len -= 1;
                self.inline[index] = self.inline[self.inline_len].take();
            }
            return removed;
        }
        let index = self
            .overflow
            .iter()
            .position(|(entry_name, _)| *entry_name == name)?;
        Some(self.overflow.swap_remove(index).1)
    }

    fn clear(&mut self) {
        for entry in &mut self.inline[..self.inline_len] {
            *entry = None;
        }
        self.inline_len = 0;
        self.overflow.clear();
    }

    fn clone_into_owned(&self, target: &mut ScopeMap) {
        for (name, value) in self.inline[..self.inline_len].iter().flatten() {
            let owned = match value {
                BorrowedScopeValue::Present(v) => ScopeEntry::Present(v.to_owned_value()),
                BorrowedScopeValue::Absent => ScopeEntry::Absent,
            };
            target.insert((*name).to_owned(), owned);
        }
        for (name, value) in &self.overflow {
            let owned = match value {
                BorrowedScopeValue::Present(v) => ScopeEntry::Present(v.to_owned_value()),
                BorrowedScopeValue::Absent => ScopeEntry::Absent,
            };
            target.insert((*name).to_owned(), owned);
        }
    }
}

/// A fragment list paired with the render metadata prepared for it when the
/// runtime [`Protocol`] was loaded.
///
/// `fragments` still points at the protocol's own storage, so passing this by
/// value never copies or clones a fragment graph.
#[derive(Clone, Copy)]
pub(crate) struct RenderFragmentList<'protocol> {
    fragments: &'protocol [WebUIFragment],
    metadata: &'protocol [RenderFragmentMetadata],
    attr_names: &'protocol str,
    contains_boundary: bool,
    /// True when this list contains at least one `<webui-route>` fragment.
    /// Renders skip the sibling route pre-scan entirely when it is false.
    has_routes: bool,
}

impl<'protocol> RenderFragmentList<'protocol> {
    /// Render slot the fragment at `index` descends into, if any.
    #[inline]
    pub(crate) fn target(self, index: usize) -> Option<usize> {
        let target = self.metadata.get(index)?.target;
        (target != NO_RENDER_SLOT).then_some(target as usize)
    }

    /// Matching `BoundaryEnd` index for the `Boundary` start fragment at `index`.
    #[inline]
    pub(crate) fn boundary_end_index(self, index: usize) -> Option<usize> {
        let end = self.metadata.get(index)?.detail;
        (end != NO_RENDER_SLOT).then_some(end as usize)
    }

    #[inline]
    pub(crate) fn has_routes(self) -> bool {
        self.has_routes
    }

    fn component_target(self, index: usize) -> ComponentRenderTarget {
        let Some(prepared) = self.metadata.get(index) else {
            return ComponentRenderTarget::UNRESOLVED;
        };
        let mut flags = 0u8;
        if (prepared.detail & COMPONENT_CSS_TREE_KNOWN_BIT) != 0 {
            flags |= ComponentRenderTarget::CSS_TREE_KNOWN;
        }
        if (prepared.detail & COMPONENT_OWNS_CSS_TREE_BIT) != 0 {
            flags |= ComponentRenderTarget::OWNS_CSS_TREE;
        }
        ComponentRenderTarget {
            fragment_slot: prepared.target,
            component_index: prepared.attr_start,
            shadow_style_slot: (prepared.detail & 0xFFFF) as u16,
            flags,
        }
    }

    /// Canonical camelCase component prop name prepared for an attribute fragment.
    fn component_attr_name(self, index: usize) -> Option<&'protocol str> {
        let prepared = self.metadata.get(index)?;
        if prepared.attr_start == NO_ATTR_NAME {
            return None;
        }
        let start = prepared.attr_start as usize;
        self.attr_names.get(start..start + prepared.detail as usize)
    }
}

/// Sentinel for "this fragment does not descend into another fragment list".
const NO_RENDER_SLOT: u32 = u32::MAX;
/// Sentinel for "this fragment is not an attribute fragment".
const NO_ATTR_NAME: u32 = u32::MAX;
/// Sentinel for "this component has no precomputed component index".
const NO_COMPONENT_INDEX: u32 = u32::MAX;
/// Number of inline component bits tracked per render without hashing.
const INLINE_RENDERED_COMPONENT_BITS: usize = 128;
/// Bit flags packed into `RenderFragmentMetadata::detail` for `Fragment::Component`.
const COMPONENT_OWNS_CSS_TREE_BIT: u32 = 1 << 16;
const COMPONENT_CSS_TREE_KNOWN_BIT: u32 = 1 << 17;

#[derive(Clone, Copy)]
struct ComponentRenderTarget {
    fragment_slot: u32,
    component_index: u32,
    shadow_style_slot: u16,
    flags: u8,
}

impl ComponentRenderTarget {
    const OWNS_CSS_TREE: u8 = 1 << 0;
    const CSS_TREE_KNOWN: u8 = 1 << 1;

    const UNRESOLVED: Self = Self {
        fragment_slot: NO_RENDER_SLOT,
        component_index: NO_COMPONENT_INDEX,
        shadow_style_slot: NO_PREPARED_SHADOW_STYLE,
        flags: 0,
    };

    #[inline]
    fn fragment(self) -> Option<usize> {
        (self.fragment_slot != NO_RENDER_SLOT).then_some(self.fragment_slot as usize)
    }

    #[inline]
    fn component_bit_index(self) -> Option<usize> {
        let index = self.component_index as usize;
        (self.component_index != NO_COMPONENT_INDEX && index < INLINE_RENDERED_COMPONENT_BITS)
            .then_some(index)
    }

    #[inline]
    fn css_tree_known(self) -> bool {
        (self.flags & Self::CSS_TREE_KNOWN) != 0
    }

    #[inline]
    fn owns_css_tree(self) -> bool {
        (self.flags & Self::OWNS_CSS_TREE) != 0
    }
}

/// Per-fragment values hoisted out of the render loop at protocol load time.
///
/// Deliberately a flat 12-byte `Copy` record with no owned allocations: a large
/// protocol keeps one contiguous arena instead of one heap block per fragment.
#[derive(Clone, Copy)]
struct RenderFragmentMetadata {
    /// Numeric slot of the fragment list this fragment renders into, avoiding a
    /// string hash lookup per component, loop, condition, and template attribute.
    /// [`NO_RENDER_SLOT`] when the fragment renders inline.
    target: u32,
    /// Offset into the index's shared attribute-name arena, or [`NO_ATTR_NAME`].
    attr_start: u32,
    /// Attribute name length or, for a component, its prepared Shadow style slot.
    detail: u32,
}

/// Per-slot render plan compiled lazily on first visit to a fragment list.
pub(crate) struct PreparedFragmentSlot {
    pub(crate) metadata: Box<[RenderFragmentMetadata]>,
    /// Prepared component prop names for this fragment list, empty when the
    /// list has no non-skipped component attribute fragments.
    pub(crate) attr_names: Box<str>,
    pub(crate) has_routes: bool,
    pub(crate) has_root_virtual_for: bool,
}

/// Build-time render plan for every fragment list in a protocol, compiled
/// lazily per fragment slot on first render visit.
///
/// Cold boots only pay CPU and RAM for the fragment lists the active route
/// actually visits, while warm native multi-threaded servers read each slot
/// lock-free via [`OnceLock`].
pub(crate) struct RenderFragmentIndex {
    slots: Box<[OnceLock<Box<PreparedFragmentSlot>>]>,
    /// Lazily computed only when a Shadow DOM component renders.
    has_virtual_repeats: OnceLock<bool>,
}

type ResolvedSlotEntry<'protocol> = (&'protocol FragmentList, &'protocol PreparedFragmentSlot);

/// A [`RenderFragmentIndex`] bound to the runtime [`Protocol`] for one render.
///
/// Fragment lists and their prepared metadata are memoized in an inline slot
/// cache for the duration of the render so hot loops avoid repeated hash
/// lookups and atomic loads.
pub(crate) struct ResolvedRenderFragmentIndex<'protocol> {
    cache: [Cell<Option<ResolvedSlotEntry<'protocol>>>; INLINE_RENDER_FRAGMENT_LISTS],
    /// Memo slots for protocols with more fragment lists than the inline cache
    /// holds, allocated on first use so a small render never pays for it and a
    /// large one never falls back to hashing the fragment ID on every descent.
    spilled: OnceCell<Box<[Cell<Option<ResolvedSlotEntry<'protocol>>>]>>,
    protocol: &'protocol Protocol,
    #[cfg(feature = "shards")]
    resident: Option<&'protocol crate::shards::store::ResidentSnapshot>,
}

fn prepare_fragment_metadata(
    list: &FragmentList,
    frag_idx: usize,
    fragment: &WebUIFragment,
    protocol: &Protocol,
    attr_names: &mut String,
) -> RenderFragmentMetadata {
    let inner = fragment.fragment.as_ref();
    let target = fragment_target_id(fragment)
        .and_then(|target| protocol.fragment_slot(target))
        .unwrap_or(NO_RENDER_SLOT);
    let (attr_start, detail) = match inner {
        // `attr_skip` attributes are never collected into component props, so
        // preparing a name for them would be pure cost for unused data.
        Some(Fragment::Attribute(attribute)) if !attribute.attr_skip => {
            #[allow(clippy::cast_possible_truncation)]
            let start = attr_names.len() as u32;
            let before = attr_names.len();
            push_component_attr_name(attr_names, component_attr_source(attribute));
            #[allow(clippy::cast_possible_truncation)]
            let len = (attr_names.len() - before) as u32;
            (start, len)
        }
        Some(Fragment::Component(component)) => {
            let comp_idx = protocol
                .component_index()
                .get(&component.fragment_id)
                .copied()
                .unwrap_or(NO_COMPONENT_INDEX);
            let prepared_shadow_styles = protocol.prepared_shadow_styles();
            let slot = if prepared_shadow_styles.is_empty() || comp_idx == NO_COMPONENT_INDEX {
                NO_PREPARED_SHADOW_STYLE
            } else {
                prepared_shadow_style_slot(prepared_shadow_styles, comp_idx)
                    .unwrap_or(NO_PREPARED_SHADOW_STYLE)
            };
            let mut detail = u32::from(slot) | COMPONENT_CSS_TREE_KNOWN_BIT;
            if WebUIHandler::component_owns_css_tree(&component.fragment_id, protocol.protocol()) {
                detail |= COMPONENT_OWNS_CSS_TREE_BIT;
            }
            (comp_idx, detail)
        }
        Some(Fragment::Boundary(boundary)) => {
            let end = list.fragments[frag_idx + 1..]
                .iter()
                .position(|f| {
                    matches!(
                        f.fragment.as_ref(),
                        Some(Fragment::BoundaryEnd(id)) if *id == boundary.declaration_id
                    )
                })
                .and_then(|offset| u32::try_from(frag_idx + 1 + offset).ok())
                .unwrap_or(NO_RENDER_SLOT);
            (NO_ATTR_NAME, end)
        }
        _ => (NO_ATTR_NAME, 0),
    };
    RenderFragmentMetadata {
        target,
        attr_start,
        detail,
    }
}

#[cold]
#[inline(never)]
pub(crate) fn compile_fragment_slot(
    id: &str,
    list: &FragmentList,
    protocol: &Protocol,
) -> PreparedFragmentSlot {
    let mut metadata = Vec::with_capacity(list.fragments.len());
    // Start empty: lists without non-skipped component attributes allocate 0 bytes,
    // and lists with attributes grow only to their exact prop-name length.
    let mut attr_names = String::new();
    let mut has_routes = false;
    let mut maybe_root_virtual = false;
    for (frag_idx, fragment) in list.fragments.iter().enumerate() {
        match fragment.fragment.as_ref() {
            Some(Fragment::Route(_)) => has_routes = true,
            Some(Fragment::ForLoop(repeat)) if repeat.virtual_config.is_some() => {
                maybe_root_virtual = true;
            }
            Some(Fragment::IfCond(_)) => maybe_root_virtual = true,
            _ => {}
        }
        metadata.push(prepare_fragment_metadata(
            list,
            frag_idx,
            fragment,
            protocol,
            &mut attr_names,
        ));
    }
    let has_root_virtual_for =
        maybe_root_virtual && component_has_root_virtual_for(protocol.protocol(), id);
    PreparedFragmentSlot {
        metadata: metadata.into_boxed_slice(),
        attr_names: attr_names.into_boxed_str(),
        has_routes,
        has_root_virtual_for,
    }
}

impl RenderFragmentIndex {
    /// Allocate the uninitialized per-slot table without scanning any fragments.
    pub(crate) fn new(slot_count: usize) -> Self {
        Self {
            slots: (0..slot_count).map(|_| OnceLock::new()).collect(),
            has_virtual_repeats: OnceLock::new(),
        }
    }

    /// Allocate a lightweight shell-global [`RenderFragmentIndex`] with a
    /// precomputed `has_virtual_repeats` flag (sharded shells store fragment
    /// bodies and lazy per-slot plans directly inside each [`LoadedShard`]).
    #[cfg(feature = "shards")]
    pub(crate) fn new_sharded_global(has_virtual_repeats: bool) -> Self {
        Self {
            slots: Box::default(),
            has_virtual_repeats: crate::shards::store::initialized_once_lock(has_virtual_repeats),
        }
    }

    #[inline]
    fn get_or_init_slot(
        &self,
        slot: usize,
        id: &str,
        list: &FragmentList,
        protocol: &Protocol,
    ) -> Option<&PreparedFragmentSlot> {
        let cell = self.slots.get(slot)?;
        if let Some(prepared) = cell.get() {
            return Some(prepared.as_ref());
        }
        Some(Self::init_slot_cold(cell, id, list, protocol))
    }

    #[cold]
    #[inline(never)]
    fn init_slot_cold<'a>(
        cell: &'a OnceLock<Box<PreparedFragmentSlot>>,
        id: &str,
        list: &FragmentList,
        protocol: &Protocol,
    ) -> &'a PreparedFragmentSlot {
        cell.get_or_init(|| Box::new(compile_fragment_slot(id, list, protocol)))
            .as_ref()
    }

    /// Whether fragment `slot` directly contains at least one `<route>` fragment.
    #[inline]
    pub(crate) fn has_routes(&self, slot: usize, protocol: &Protocol) -> bool {
        #[cfg(feature = "shards")]
        if let Some(store) = protocol.sharded_store() {
            return store.has_direct_route(slot);
        }
        let Some(id) = protocol.fragment_ids().get(slot) else {
            return false;
        };
        let Some(list) = protocol.protocol().fragments.get(id.as_ref()) else {
            return false;
        };
        self.get_or_init_slot(slot, id.as_ref(), list, protocol)
            .is_some_and(|prepared| prepared.has_routes)
    }

    /// Whether any fragment in `protocol` contains a virtualized `<for>` loop.
    #[inline]
    pub(crate) fn has_virtual_repeats(&self, protocol: &Protocol) -> bool {
        *self.has_virtual_repeats.get_or_init(|| {
            protocol.protocol().fragments.values().any(|list| {
                list.fragments.iter().any(|fragment| {
                    matches!(
                        fragment.fragment.as_ref(),
                        Some(Fragment::ForLoop(repeat)) if repeat.virtual_config.is_some()
                    )
                })
            })
        })
    }

    #[cfg(test)]
    pub(crate) fn initialized_slot_count(&self) -> usize {
        self.slots
            .iter()
            .filter(|cell| cell.get().is_some())
            .count()
    }

    #[cfg_attr(feature = "shards", allow(dead_code))]
    pub(crate) fn resolve<'protocol>(
        &'protocol self,
        protocol: &'protocol Protocol,
    ) -> ResolvedRenderFragmentIndex<'protocol> {
        ResolvedRenderFragmentIndex {
            cache: std::array::from_fn(|_| Cell::new(None)),
            spilled: OnceCell::new(),
            protocol,
            #[cfg(feature = "shards")]
            resident: None,
        }
    }

    #[cfg(feature = "shards")]
    pub(crate) fn resolve_with_resident<'protocol>(
        &'protocol self,
        protocol: &'protocol Protocol,
        resident: Option<&'protocol crate::shards::store::ResidentSnapshot>,
    ) -> ResolvedRenderFragmentIndex<'protocol> {
        ResolvedRenderFragmentIndex {
            cache: std::array::from_fn(|_| Cell::new(None)),
            spilled: OnceCell::new(),
            protocol,
            resident,
        }
    }
}

impl<'protocol> ResolvedRenderFragmentIndex<'protocol> {
    #[inline]
    pub(crate) fn index(&self, id: &str) -> Option<usize> {
        let ids = self.protocol.fragment_ids();
        // Avoid SipHash overhead on small protocols where binary search hits L1
        // in 1-5 comparisons; switch to O(1) hash lookup on larger protocols.
        if ids.len() <= 32 {
            ids.binary_search_by(|candidate| candidate.as_ref().cmp(id))
                .ok()
        } else {
            self.protocol.fragment_slot(id).map(|slot| slot as usize)
        }
    }

    pub(crate) fn id(&self, index: usize) -> Option<&'protocol str> {
        self.protocol.fragment_ids().get(index).map(AsRef::as_ref)
    }

    #[cfg(feature = "shards")]
    #[inline]
    pub(crate) fn resident(&self) -> Option<&'protocol crate::shards::store::ResidentSnapshot> {
        self.resident
    }

    /// Memo slot for `index`, spilling past the inline cache on demand.
    #[inline]
    fn slot(&self, index: usize) -> Option<&Cell<Option<ResolvedSlotEntry<'protocol>>>> {
        if index < INLINE_RENDER_FRAGMENT_LISTS {
            return self.cache.get(index);
        }
        let spilled = self.spilled.get_or_init(|| {
            let overflow = self
                .protocol
                .fragment_ids()
                .len()
                .saturating_sub(INLINE_RENDER_FRAGMENT_LISTS);
            (0..overflow).map(|_| Cell::new(None)).collect()
        });
        spilled.get(index - INLINE_RENDER_FRAGMENT_LISTS)
    }

    #[inline]
    fn resolve_entry(&self, index: usize) -> Option<ResolvedSlotEntry<'protocol>> {
        if let Some(cell) = self.slot(index) {
            if let Some(cached) = cell.get() {
                return Some(cached);
            }
            let entry = self.resolve_entry_miss(index)?;
            cell.set(Some(entry));
            return Some(entry);
        }
        self.resolve_entry_miss(index)
    }

    #[inline(never)]
    fn resolve_entry_miss(&self, index: usize) -> Option<ResolvedSlotEntry<'protocol>> {
        let id = self.protocol.fragment_ids().get(index)?;
        #[cfg(feature = "shards")]
        if let Some(res) = self.resident {
            return res.resolve_entry(index, id.as_ref(), self.protocol);
        }
        let fragment_list = self.protocol.protocol().fragments.get(id.as_ref())?;
        let prepared = self.protocol.render_fragments().get_or_init_slot(
            index,
            id.as_ref(),
            fragment_list,
            self.protocol,
        )?;
        Some((fragment_list, prepared))
    }

    #[inline]
    pub(crate) fn list(&self, index: usize) -> Option<RenderFragmentList<'protocol>> {
        let (fragment_list, prepared) = self.resolve_entry(index)?;
        Some(RenderFragmentList {
            fragments: &fragment_list.fragments,
            metadata: &prepared.metadata,
            attr_names: &prepared.attr_names,
            contains_boundary: fragment_list.contains_boundary,
            has_routes: prepared.has_routes,
        })
    }

    /// Whether component `id` directly hosts a root-level virtual `<for>`.
    #[inline]
    pub(crate) fn has_root_virtual_for(&self, id: &str) -> bool {
        let Some(slot) = self.index(id) else {
            return false;
        };
        self.resolve_entry(slot)
            .is_some_and(|(_, prepared)| prepared.has_root_virtual_for)
    }

    #[inline]
    pub(crate) fn has_virtual_repeats(&self) -> bool {
        self.protocol
            .render_fragments()
            .has_virtual_repeats(self.protocol)
    }

    #[cfg(test)]
    pub(crate) fn list_by_id(&self, id: &str) -> Option<RenderFragmentList<'protocol>> {
        self.index(id).and_then(|index| self.list(index))
    }
}

/// Name that a component prop is derived from for an attribute fragment.
///
/// The render path strips a leading `:` twice on the complex-value branch and
/// once on every other branch. Every field that selects the branch is a
/// build-time constant, so the choice is made here and the prepared name stays
/// byte-identical to the per-render conversion it replaces.
pub(crate) fn component_attr_source(attribute: &webui_protocol::WebUIFragmentAttribute) -> &str {
    let takes_complex_branch = attribute.condition_tree.is_none()
        && attribute.template.is_empty()
        && !attribute.value.is_empty()
        && !attribute.raw_value
        && attribute.complex;
    if takes_complex_branch {
        attribute.name.trim_prefix(':')
    } else {
        &attribute.name
    }
}

/// Route level one step below `children[index]`.
///
/// A borrowed level yields a borrowed sublevel, so descending through a route
/// tree during a render never copies a `WebUiFragmentRoute`. A level a
/// streaming continuation already materialized transfers its child level.
fn descend_into<'protocol>(
    children: &mut RouteChildren<'protocol>,
    index: usize,
) -> RouteChildren<'protocol> {
    match children {
        Cow::Borrowed(routes) => match routes.get(index) {
            Some(route) => Cow::Borrowed(&route.children),
            None => Cow::Borrowed(&[]),
        },
        Cow::Owned(routes) => match routes.get_mut(index) {
            Some(route) => Cow::Owned(std::mem::take(&mut route.children)),
            None => Cow::Borrowed(&[]),
        },
    }
}

/// Fragment ID a fragment descends into, or `None` when it renders inline.
fn fragment_target_id(fragment: &WebUIFragment) -> Option<&str> {
    match fragment.fragment.as_ref()? {
        Fragment::Component(component) => Some(&component.fragment_id),
        Fragment::ForLoop(for_loop) => Some(&for_loop.fragment_id),
        Fragment::IfCond(if_cond) => Some(&if_cond.fragment_id),
        Fragment::Attribute(attribute) if !attribute.template.is_empty() => {
            Some(&attribute.template)
        }
        Fragment::Boundary(boundary) if !boundary.fallback_fragment_id.is_empty() => {
            Some(&boundary.fallback_fragment_id)
        }
        _ => None,
    }
}

/// Context object for processing WebUI fragments
pub(crate) struct WebUIProcessContext<'protocol, 'state, 'output> {
    pub(crate) protocol: &'protocol WebUIProtocol,
    /// Render plan prepared once when the runtime [`Protocol`] was loaded.
    /// Fragment lists resolve through numeric slots instead of per-fragment
    /// string hashing.
    pub(crate) render_fragments: ResolvedRenderFragmentIndex<'protocol>,
    /// Build-constant component asset style metadata serialized once when the
    /// runtime [`Protocol`] is created.
    pub(crate) component_asset_style_manifest: &'protocol str,
    /// Deduplicated document-scoped component asset styles for Light DOM.
    pub(crate) component_asset_style_links: &'protocol str,
    /// Hrefs behind `component_asset_style_links`, written individually when
    /// an asset base prefixes them.
    pub(crate) component_asset_style_hrefs: &'protocol [String],
    pub(crate) state: StateRef<'state>,
    /// Original root `&serde_json::Value` when the caller rendered directly
    /// from a `serde_json::Value`, allowing legacy `&Value` plugin hooks to
    /// borrow without cloning.
    #[cfg(feature = "serde-json")]
    pub(crate) root_json_value: Option<&'state Value>,
    /// Lazily materialized owned `Value` shared across nested routes when a
    /// legacy `HandlerPlugin` only implements `write_route_component_state(&Value)`.
    #[cfg(feature = "serde-json")]
    pub(crate) materialized_route_state: OnceCell<Value>,
    pub(crate) writer: &'output mut dyn ResponseWriter,
    pub(crate) local_vars: ScopeMap,
    /// Component-local values that still point into immutable request state.
    local_borrowed_vars: BorrowedScope<'protocol, 'state>,
    /// Borrowed loop bindings, in lexical order.
    loop_vars: Vec<LoopBinding<'protocol, 'state>>,
    /// Range of `loop_vars` visible to the current fragment scope. Component
    /// bodies hide outer loop monikers while still allowing their own loops.
    visible_loop_scope: VisibleLoopScope,
    /// Accumulates component attribute values between attrStart and the component fragment.
    pub(crate) component_attrs: ScopeMap,
    /// State-backed component attributes accumulated without cloning.
    component_borrowed_attrs: BorrowedScope<'protocol, 'state>,
    /// True only while parser-produced component opening-tag attributes are
    /// being accumulated. Native element attributes render directly and never
    /// enter `component_attrs`.
    collecting_component_attrs: bool,
    /// URL path for server-side route matching. Borrowed from
    /// `RenderOptions<'a>::request_path` — zero-copy.
    pub(crate) request_path: &'protocol str,
    /// Base path for resolving relative route paths (`./`).
    /// Updated as the handler descends into nested matched routes.
    /// `Cow` keeps the initial `"/"` literal zero-copy; nested-route
    /// descent owns the recomputed path.
    pub(crate) route_base: Cow<'protocol, str>,
    /// Component names visited during rendering (for selective f-template emission
    /// and CSS module dedup — only the first render of each component emits
    /// its `<script type="importmap">` data-URI tag).
    pub(crate) rendered_components: HashSet<String>,
    /// Inline bitset caching rendered status for the first 128 indexed components
    /// so repeated component instances skip SipHash `HashSet<String>` probes.
    pub(crate) rendered_component_bits: [u64; 2],
    /// Per-render plugin instance created from the handler's factory.
    pub(crate) plugin: Option<Box<dyn HandlerPlugin>>,
    /// Cached [`HandlerPlugin::active_hooks`] bitmask for the active plugin (0 when none).
    pub(crate) plugin_hooks: u8,
    /// Current position in the route tree for outlet-based rendering.
    /// Contains the children of the currently matched route fragment.
    ///
    /// A matched route's `children` is a recursive prost subtree, so the
    /// borrowed variant avoids deep-cloning the whole remaining route tree on
    /// every matched route of every request. Only a suspended streaming
    /// continuation, which outlives the borrow, materializes the owned variant.
    pub(crate) route_children: RouteChildren<'protocol>,
    /// Entry fragment ID — used to compute the initial inventory at head_end.
    /// Borrowed from `RenderOptions<'a>::entry_id` — zero-copy.
    pub(crate) entry_id: &'protocol str,
    /// CSP nonce for inline `<script>` tags (None = no nonce attribute).
    /// Borrowed from `RenderOptions<'a>::nonce` — zero-copy.
    pub(crate) nonce: Option<&'protocol str>,
    /// Component-name → bit-position map built once when the runtime
    /// [`Protocol`] is created and shared by every render.
    pub(crate) component_index: &'protocol HashMap<String, u32>,
    /// Style-resource ID → request-local dedup bit built with [`Protocol`].
    pub(crate) style_resource_index: &'protocol HashMap<String, u32>,
    /// Inline style resources whose CSS contains a case-insensitive `</style`.
    ///
    /// Computed once when [`Protocol`] loads so repeated component instances can
    /// write ordinary CSS without rescanning identical bytes on every request.
    pub(crate) style_resources_requiring_escape: &'protocol HashSet<String>,
    /// Bitset of style resources that cannot be referenced via `css: null`
    /// because their CSS contains `</style`, CR, or NUL.
    pub(crate) inline_style_source_ineligible: &'protocol [u8],
    /// Prepared markup for static Shadow style hooks.
    pub(crate) prepared_shadow_styles: &'protocol [PreparedShadowStyle],
    /// Component tag → covering bundle chunk, built once per render.
    ///
    /// Empty (and allocation-free) for unbundled builds. Every style delivery
    /// path resolves closure members through this so they all agree on what a
    /// chunk already ships.
    pub(crate) style_chunk_index: HashMap<&'protocol str, u32>,
    /// Bitmask of effective CSS strategies present in the protocol.
    pub(crate) css_strategy_mask: u8,
    /// HTML emitted at the structural `head_end` boundary (before
    /// `</head>`), after the built-in nonce/CSS emissions.
    /// Zero-copy borrow of the caller's `RenderOptions<'a>::head_inject`
    /// (no per-render clone — saves an allocation when the host passes
    /// a `&'static str` such as a dev livereload script).
    pub(crate) head_inject: Option<&'protocol str>,
    /// HTML emitted at the structural `body_end` boundary (before
    /// `</body>`), after the built-in template metadata emissions.
    /// Same zero-copy borrow as [`head_inject`](Self::head_inject).
    pub(crate) body_inject: Option<&'protocol str>,
    /// Host HTML resolved once per render from the reserved
    /// [`STATE_INJECT_KEY`] state namespace. Emitted after the built-in
    /// emissions at each structural boundary, and after the corresponding
    /// `RenderOptions` inject at `head_end` and `body_end`.
    pub(crate) state_inject: StateInject<'state>,
    /// Tracks whether the `head_end` hook has already fired in this
    /// render. Defends against malformed protocols that emit the
    /// signal more than once (e.g., a template with multiple `<head>`
    /// tags) — without this, host-supplied `head_inject` HTML, CSS
    /// resources, and the CSP `<meta>` nonce would be
    /// duplicated, which can be a CSP-bypass / cache-bloat vector.
    pub(crate) head_end_emitted: bool,
    /// Tracks whether the `body_start` hook has already fired in this
    /// render. Defends against malformed protocols emitting the signal
    /// twice — without this, state-supplied `bodyStart` HTML would be
    /// duplicated.
    pub(crate) body_start_emitted: bool,
    /// Tracks whether compiler-owned component asset styles were emitted at
    /// either the head or body fallback boundary.
    pub(crate) component_asset_styles_emitted: bool,
    /// Tracks whether the `body_end` hook has already fired in this
    /// render. Defends against malformed protocols emitting the
    /// signal twice — without this, hydration `<script>` blocks and
    /// host-supplied `body_inject` would be duplicated.
    pub(crate) body_end_emitted: bool,
    /// Immutable authored route patterns compiled when [`Protocol`] is loaded.
    pub(crate) route_index: &'protocol CompiledRouteIndex,
    /// Counter for `data-ri` attributes on matched route elements.
    /// Incremented each time a matched route is rendered, allowing O(1) element
    /// binding on the client side instead of DOM-walking.
    pub(crate) route_chain_index: usize,
    /// Matched route metadata computed at most once when head styles or body
    /// bootstrap first need it, then shared by streaming checkpoints.
    pub(crate) route_chain: Option<Vec<crate::route_handler::RouteChainEntry>>,
    /// Whether each matched route closure installs into the Document CSS tree.
    ///
    /// Kept parallel to `route_chain`; the route graph computes both in one walk.
    pub(crate) route_document_style_targets: Vec<bool>,
    /// Request-reachable components in deterministic first-discovery order.
    ///
    /// Resolved once at `head_end` for Shadow Link preloads, then consumed at
    /// `body_end` for hydration metadata so the fragment graph is not walked
    /// twice per request.
    pub(crate) reachable_components: Option<Vec<String>>,
    /// Present only for the opt-in progressive streaming render path.
    pub(crate) streaming: Option<&'output mut StreamingRenderState<'protocol, 'output>>,
    /// Reusable serialization scratch buffer, owned by the render context.
    /// The bootstrap/field/template helpers borrow it so each render reuses one
    /// buffer across JSON fields, native template attributes, and streaming
    /// checkpoints instead of allocating per value. It grows lazily
    /// and is dropped with the context at request end — no per-thread
    /// high-water buffer is retained between requests.
    pub(crate) json_scratch: Vec<u8>,
    /// Small request-local pool of cleared scope maps reused across sibling
    /// component roots. `process_component` recycles each finished component's
    /// local/attr map here instead of dropping it, so a sibling reuses the
    /// bucket capacity rather than reallocating a fresh `HashMap`. Bounded
    /// ([`SCOPE_POOL_CAP`]) and dropped with the context at request end.
    pub(crate) scope_pool: Vec<ScopeMap>,
    /// Resources delivered into the Document CSS tree. The empty set does not
    /// allocate, and streaming retains it across checkpoints.
    pub(crate) document_style_resources: HashSet<String>,
    /// Whether buffered SSR may record static inline `<style>` tags so
    /// `#webui-data` can reference them with `css: null`.
    pub(crate) buffered_style_source_scope: bool,
    /// Bitset of style resource indices emitted inline during a buffered SSR
    /// render. Indexed by `style_resource_index`; empty when unused.
    pub(crate) buffered_inline_style_sources: Vec<u8>,
    /// Active Shadow roots and their route-activated resource indexes. The
    /// route vector allocates only when a matched Light route contributes CSS.
    pub(crate) shadow_style_roots: Vec<ShadowStyleRoot>,
    /// Capacity-preserving pool for borrowed component scope maps.
    borrowed_scope_pool: Vec<BorrowedScope<'protocol, 'state>>,
    /// Per-render virtualized `<for>` seeds and nonce-scoped spacer CSS.
    pub(crate) virtual_ssr: virtual_ssr::VirtualSsrState,
    /// Optional opt-in zero-JS MPA navigation preset emitted at `head_end`.
    /// Placed at the tail of the context so hot-path field offsets stay intact.
    pub(crate) mpa_navigation: Option<&'protocol MpaNavigationConfig>,
    pub(crate) mpa_route_patterns: Option<&'protocol mpa::MpaRoutePatterns>,
    pub(crate) client_style_inventory: Option<&'protocol str>,
    /// True only when the protocol carries style-only compile-time inlined
    /// Light-DOM leaf CSS entries (no `fragments` record), keeping the common
    /// `body_end` / streaming checkpoint path zero-overhead.
    pub(crate) has_style_only_inlined: bool,
}

impl WebUIProcessContext<'_, '_, '_> {
    #[inline]
    pub(crate) fn record_buffered_inline_style_source(&mut self, resource: &str) {
        let Some(&index) = self.style_resource_index.get(resource) else {
            return;
        };
        if route_handler::has_component(self.inline_style_source_ineligible, index)
            || route_handler::has_component(&self.buffered_inline_style_sources, index)
        {
            return;
        }
        route_handler::set_component(&mut self.buffered_inline_style_sources, index);
    }
}

/// Compiler-owned signal namespace. The leading `}}}` cannot be produced by
/// authored double- or triple-brace expressions because it closes the binding.
pub(crate) const STRUCTURAL_SIGNAL_PREFIX: &str = "}}}webui:";

pub(crate) fn structural_signal_value(
    signal: &webui_protocol::WebUIFragmentSignal,
) -> Option<&str> {
    if !signal.raw {
        return None;
    }
    signal.value.strip_prefix(STRUCTURAL_SIGNAL_PREFIX)
}

fn is_html_void_tag(name: &str) -> bool {
    const VOID_TAGS: [&str; 14] = [
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param",
        "source", "track", "wbr",
    ];
    VOID_TAGS.iter().any(|tag| name.eq_ignore_ascii_case(tag))
}

#[derive(Default)]
struct TagDepthScanner {
    depth: usize,
    in_tag: bool,
    closing: bool,
    void_tag: bool,
    quote: Option<u8>,
    last_non_ws_slash: bool,
}

impl TagDepthScanner {
    fn feed(&mut self, raw: &str) {
        let bytes = raw.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if self.in_tag {
                i = self.advance_in_tag(bytes, i);
                continue;
            }
            let Some(rel) = webui_protocol::byte_scan::find_byte(b'<', &bytes[i..]) else {
                break;
            };
            i += rel;
            if bytes[i..].starts_with(b"<!--") {
                i = webui_protocol::html_scan::find_comment_end(bytes, i + 4);
                continue;
            }
            i = self.enter_tag(raw, i);
        }
    }

    fn enter_tag(&mut self, raw: &str, start: usize) -> usize {
        let bytes = raw.as_bytes();
        let mut cursor = start + 1;
        let closing = bytes.get(cursor) == Some(&b'/');
        if closing {
            cursor += 1;
        }
        if !bytes.get(cursor).is_some_and(u8::is_ascii_alphabetic) {
            return start + 1;
        }
        let name_start = cursor;
        while cursor < bytes.len()
            && !bytes[cursor].is_ascii_whitespace()
            && bytes[cursor] != b'/'
            && bytes[cursor] != b'>'
        {
            cursor += 1;
        }
        self.in_tag = true;
        self.closing = closing;
        self.void_tag = !closing && is_html_void_tag(&raw[name_start..cursor]);
        self.quote = None;
        self.last_non_ws_slash = false;
        cursor
    }

    fn advance_in_tag(&mut self, bytes: &[u8], mut i: usize) -> usize {
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = self.quote {
                if b == q {
                    self.quote = None;
                }
                i += 1;
                continue;
            }
            match b {
                b'"' | b'\'' => {
                    self.quote = Some(b);
                    self.last_non_ws_slash = false;
                }
                b'>' => {
                    self.in_tag = false;
                    if self.closing {
                        self.depth = self.depth.saturating_sub(1);
                    } else if !self.void_tag && !self.last_non_ws_slash {
                        self.depth += 1;
                    }
                    return i + 1;
                }
                b'/' => self.last_non_ws_slash = true,
                _ if !b.is_ascii_whitespace() => self.last_non_ws_slash = false,
                _ => {}
            }
            i += 1;
        }
        i
    }
}

pub(crate) fn component_has_root_virtual_for(protocol: &WebUIProtocol, tag: &str) -> bool {
    let Some(list) = protocol.fragments.get(tag) else {
        return false;
    };
    let mut visited: HashSet<&str> = HashSet::new();
    visited.insert(tag);
    let mut pending: Vec<&[WebUIFragment]> = Vec::new();
    let mut current: &[WebUIFragment] = &list.fragments;
    loop {
        let mut scanner = TagDepthScanner::default();
        for frag in current {
            match frag.fragment.as_ref() {
                Some(Fragment::Raw(raw)) => scanner.feed(&raw.value),
                Some(Fragment::ForLoop(fl))
                    if scanner.depth == 0 && !scanner.in_tag && fl.virtual_config.is_some() =>
                {
                    return true;
                }
                Some(Fragment::IfCond(if_frag))
                    if scanner.depth == 0
                        && !scanner.in_tag
                        && visited.insert(if_frag.fragment_id.as_str()) =>
                {
                    if let Some(sub) = protocol.fragments.get(&if_frag.fragment_id) {
                        pending.push(&sub.fragments);
                    }
                }
                _ => {}
            }
        }
        let Some(next) = pending.pop() else {
            return false;
        };
        current = next;
    }
}

pub(crate) fn write_interaction_marker(
    tag: &str,
    context: &mut WebUIProcessContext<'_, '_, '_>,
) -> Result<()> {
    if matches!(
        context
            .protocol
            .components
            .get(tag)
            .and_then(|component| ComponentWorkPolicy::try_from(component.work_policy).ok()),
        Some(ComponentWorkPolicy::Interaction | ComponentWorkPolicy::LazyRenderInteraction)
    ) {
        context.writer.write(" data-webui-interaction")?;
    }
    if context.render_fragments.has_root_virtual_for(tag) {
        context.writer.write(" data-wv-list")?;
    }
    Ok(())
}

/// Find the end of a leading doctype without treating quoted `>` bytes in
/// legacy PUBLIC or SYSTEM identifiers as the declaration close.
pub(crate) fn doctype_prefix_end(raw: &str) -> Option<usize> {
    const PREFIX: &[u8] = b"<!doctype";

    let bytes = raw.as_bytes();
    let mut cursor = usize::from(bytes.starts_with(b"\xEF\xBB\xBF")) * 3;
    while bytes
        .get(cursor)
        .is_some_and(|byte| byte.is_ascii_whitespace())
    {
        cursor += 1;
    }

    let prefix_end = cursor.checked_add(PREFIX.len())?;
    if !bytes.get(cursor..prefix_end)?.eq_ignore_ascii_case(PREFIX) {
        return None;
    }
    let separator = *bytes.get(prefix_end)?;
    if separator != b'>' && !separator.is_ascii_whitespace() {
        return None;
    }

    let mut quote = None;
    for (offset, byte) in bytes[prefix_end..].iter().copied().enumerate() {
        match quote {
            Some(active) if byte == active => quote = None,
            Some(_) => {}
            None if matches!(byte, b'\'' | b'"') => quote = Some(byte),
            None if byte == b'>' => return Some(prefix_end + offset + 1),
            None => {}
        }
    }
    None
}

/// Maximum scope maps retained in the request-local pool. Small: sibling
/// component roots rarely nest deeply, so the cap keeps retained capacity bounded.
const SCOPE_POOL_CAP: usize = 8;
/// Borrowed component scopes typically contain only a handful of attributes.
const INLINE_SCOPE_SLOTS: usize = 4;
/// Fragment lists memoized inline per render. Sized to cover the distinct lists
/// a typical app touches in one render while keeping the per-render zeroing cost
/// negligible; larger protocols fall back to the protocol map for the overflow
/// slots instead of eagerly materializing every list.
/// Inline memo slots for fragment lists.
///
/// Deliberately small: the array is zeroed on every render, so a shallow render
/// touching two fragments should not pay to clear slots it will never read.
/// Deeper renders spill into a lazily allocated slice, which keeps them fully
/// memoized without charging that cost to the common shallow case.
const INLINE_RENDER_FRAGMENT_LISTS: usize = 8;
/// Style-closure units deduplicated inline before falling back to hashing.
const INLINE_STYLE_UNITS: usize = 8;
const COMPONENT_ASSET_MANIFEST_ID: &str = "webui-component-assets";

/// Delivery units already emitted by one style-closure walk.
///
/// Every Shadow root walks its closure on every render and most closures hold
/// only a few units, so a linear scan over an inline array replaces a hash set
/// allocated per walk. Larger closures continue in a hash set.
struct EmittedStyleUnits<'a> {
    inline: [&'a str; INLINE_STYLE_UNITS],
    inline_len: usize,
    overflow: HashSet<&'a str>,
}

impl<'a> EmittedStyleUnits<'a> {
    fn new() -> Self {
        Self {
            inline: [""; INLINE_STYLE_UNITS],
            inline_len: 0,
            overflow: HashSet::new(),
        }
    }

    /// Record `name`, returning `false` when it was already emitted.
    fn insert(&mut self, name: &'a str) -> bool {
        if self.inline[..self.inline_len].contains(&name) {
            return false;
        }
        if self.inline_len < INLINE_STYLE_UNITS {
            self.inline[self.inline_len] = name;
            self.inline_len += 1;
            return true;
        }
        self.overflow.insert(name)
    }
}

fn serialize_component_asset_style_manifest(preloads: &[ComponentAssetStylePreload]) -> String {
    if preloads.is_empty() {
        return String::new();
    }
    let mut buf = Vec::with_capacity(preloads.len() * 48);
    buf.push(b'{');
    for (idx, entry) in preloads.iter().enumerate() {
        if idx > 0 {
            buf.push(b',');
        }
        write_json_str(&mut buf, &entry.root);
        buf.extend_from_slice(b":[");
        for (href_idx, href) in entry.style_hrefs.iter().enumerate() {
            if href_idx > 0 {
                buf.push(b',');
            }
            write_json_str(&mut buf, href);
        }
        buf.push(b']');
    }
    buf.push(b'}');
    escape_script_close_in_place(&mut buf, 0);
    String::from_utf8(buf).unwrap_or_default()
}

/// Deduplicated Light component asset stylesheet hrefs, in first-use order.
fn collect_component_asset_style_hrefs(preloads: &[ComponentAssetStylePreload]) -> Vec<String> {
    let href_count = preloads.iter().map(|entry| entry.style_hrefs.len()).sum();
    let mut seen = HashSet::with_capacity(href_count);
    let mut hrefs = Vec::with_capacity(href_count);
    for entry in preloads {
        for href in &entry.style_hrefs {
            if seen.insert(href.as_str()) {
                hrefs.push(href.clone());
            }
        }
    }
    hrefs
}

/// Pre-serialize the document stylesheet links written when no asset base
/// applies, so the common render writes them in one call.
fn serialize_component_asset_style_links(hrefs: &[String]) -> String {
    let mut links = String::with_capacity(hrefs.len().saturating_mul(48));
    for href in hrefs {
        links.push_str("<link rel=\"stylesheet\" href=\"");
        crate::html_encode::append_escaped_href_to_string(&mut links, href);
        links.push_str("\">");
    }
    links
}

/// Drop an owned component prop that a state-backed value now shadows.
///
/// `HashMap::remove` hashes its key even when the map is empty, which is the
/// case for components whose props are all state-backed.
fn remove_owned_component_attr(attrs: &mut ScopeMap, name: &str) {
    if !attrs.is_empty() {
        attrs.remove(name);
    }
}

#[inline]
fn set_borrowed_component_attr<'protocol, 'state>(
    context: &mut WebUIProcessContext<'protocol, 'state, '_>,
    name: &'protocol str,
    value: BorrowedScopeValue<'state>,
) {
    remove_owned_component_attr(&mut context.component_attrs, name);
    context.component_borrowed_attrs.insert(name, value);
}

#[inline]
fn set_owned_component_attr<'protocol, 'state>(
    context: &mut WebUIProcessContext<'protocol, 'state, '_>,
    name: &'protocol str,
    value: OwnedValue,
) {
    context.component_borrowed_attrs.remove(name);
    context
        .component_attrs
        .insert(name.to_owned(), ScopeEntry::Present(value));
}

/// Take a cleared scope map from the pool, or a fresh empty one when the pool is
/// empty. A fresh `HashMap` does not allocate until its first insert.
fn take_scope_map(pool: &mut Vec<ScopeMap>) -> ScopeMap {
    pool.pop().unwrap_or_default()
}

/// Return a spent scope map to the pool, clearing it but retaining its bucket
/// capacity for a sibling root to reuse. Drops the map once the pool is full so
/// retained memory stays bounded.
fn recycle_scope_map(pool: &mut Vec<ScopeMap>, mut map: ScopeMap) {
    if pool.len() < SCOPE_POOL_CAP {
        map.clear();
        pool.push(map);
    }
}

fn take_borrowed_scope<'protocol, 'state>(
    pool: &mut Vec<BorrowedScope<'protocol, 'state>>,
) -> BorrowedScope<'protocol, 'state> {
    pool.pop().unwrap_or_default()
}

fn recycle_borrowed_scope<'protocol, 'state>(
    pool: &mut Vec<BorrowedScope<'protocol, 'state>>,
    mut scope: BorrowedScope<'protocol, 'state>,
) {
    // Only the spill buffer has capacity worth retaining. Pooling inline
    // bindings would allocate and copy the entire scope for each sibling.
    if scope.overflow.capacity() != 0 && pool.len() < SCOPE_POOL_CAP {
        scope.clear();
        pool.push(scope);
    }
}

pub(crate) enum WebUiBootstrapState<'a> {
    Complete {
        value: StateRef<'a>,
        selection: StateSelection<'a>,
        reads: Option<hydration_reads::ReadSelection<'a>>,
    },
    Reference {
        record_sequence: usize,
        value: StateRef<'a>,
        delta: Option<StateSelection<'a>>,
        reads: Option<hydration_reads::ReadSelection<'a>>,
    },
}

pub(crate) struct WebUiBootstrap<'a> {
    pub(crate) build_id: &'a str,
    pub(crate) document_link_root: Option<&'a str>,
    pub(crate) style_inventory: &'a str,
    /// Asset base the browser resolves pack and stylesheet paths against.
    pub(crate) asset_base: Option<&'a str>,
    pub(crate) declaration_id: Option<u32>,
    pub(crate) enclosing_span_instance_id: Option<u32>,
    pub(crate) pending_deferred: Option<u32>,
    pub(crate) state: WebUiBootstrapState<'a>,
    pub(crate) chain: &'a [crate::route_handler::RouteChainEntry],
    pub(crate) nonce: Option<&'a str>,
    pub(crate) css_hrefs: &'a [&'a str],
    pub(crate) style_specs: &'a [&'a str],
    pub(crate) component_styles: &'a crate::route_handler::BorrowedComponentStyleDelta<'a>,
    pub(crate) templates: &'a [WebUiTemplatePayload<'a>],
    pub(crate) virtual_seeds: &'a [virtual_ssr::VirtualSeedV1],
}

/// Get the component attribute name, stripping `:` prefix and converting to camelCase.
///
/// Uses `webui_protocol::attrs::attribute_to_camel` which handles irregular
/// attributes (multi-word ARIA and global HTML attributes like `readonly`,
/// `tabindex`) via the shared lookup table.
///
/// Renders read prepared names out of [`RenderFragmentIndex`] instead of calling
/// this, so it remains only as the single-name form of
/// [`push_component_attr_name`] for tests.
#[cfg(test)]
fn component_attr_name(name: &str) -> String {
    let mut buffer = String::new();
    push_component_attr_name(&mut buffer, name);
    buffer
}

/// Append the canonical camelCase component prop name for `name` to `buffer`.
///
/// Strips a leading `:` and converts via `webui_protocol::attrs::attribute_to_camel`,
/// which handles irregular attributes (multi-word ARIA and global HTML attributes
/// like `readonly`, `tabindex`) through the shared lookup table.
///
/// Used while preparing the render fragment index so a protocol with thousands
/// of attribute fragments grows one arena instead of allocating per name.
pub(crate) fn push_component_attr_name(buffer: &mut String, name: &str) {
    let stripped = name.trim_prefix(':');
    // Same conversion as `webui_protocol::attrs::attribute_to_camel`, written
    // straight into the shared arena. That function returns an owned `String`,
    // so calling it here would allocate and drop one buffer per attribute while
    // preparing a protocol.
    if let Some(property) = webui_protocol::attrs::attribute_to_property(stripped) {
        buffer.push_str(property);
        return;
    }
    buffer.reserve(stripped.len());
    let mut capitalize_next = false;
    for ch in stripped.chars() {
        if ch == '-' {
            capitalize_next = true;
        } else if capitalize_next {
            buffer.push(ch.to_ascii_uppercase());
            capitalize_next = false;
        } else {
            buffer.push(ch);
        }
    }
}

#[cold]
#[inline(never)]
pub(crate) fn collect_style_only_inlined_assets<'protocol>(
    protocol: (&'protocol WebUIProtocol, &ResolvedRenderFragmentIndex<'_>),
    rendered_components: &HashSet<String>,
    component_styles: &crate::route_handler::BorrowedComponentStyleDelta<'_>,
    outputs: (
        &mut Vec<&'protocol str>,
        &mut Vec<&'protocol str>,
        &mut Vec<(&'protocol str, &'protocol str)>,
    ),
) {
    let (protocol, render_index) = protocol;
    let (css_hrefs, style_specs, deferred_modules) = outputs;
    for resource in component_styles.resource_names() {
        let Some((tag, component)) = protocol.components.get_key_value(resource) else {
            continue;
        };
        let tag = tag.as_str();
        if render_index.index(tag).is_some() {
            continue;
        }
        match protocol.component_data_css_strategy(component) {
            webui_protocol::CssStrategy::Link if !component.css_href.is_empty() => {
                let href = component.css_href.as_str();
                if !css_hrefs.contains(&href) {
                    css_hrefs.push(href);
                }
            }
            webui_protocol::CssStrategy::Module if !component.css.is_empty() => {
                if !style_specs.contains(&tag) {
                    style_specs.push(tag);
                }
                if !rendered_components.contains(tag)
                    && !deferred_modules.iter().any(|(n, _)| *n == tag)
                {
                    deferred_modules.push((tag, component.css.as_str()));
                }
            }
            _ => {}
        }
    }
}

#[cold]
#[inline(never)]
fn missing_component_attr_name_error() -> HandlerError {
    HandlerError::Invariant("prepared component attribute name is missing".to_string())
}

/// Fixed-capacity [`fmt::Write`] sink used to render JSON scalars on the stack.
///
/// `serde_json::Number` is backed by `i64`, `u64`, or `f64` (the crate is built
/// without `arbitrary_precision`), so its longest rendering is the 24-byte
/// `ryu` form of an extreme `f64`. The buffer is oversized well past that, and
/// an overflow is reported rather than truncated so callers fall back to the
/// allocating path instead of emitting a malformed value.
struct ScalarBuffer {
    buf: [u8; 48],
    len: usize,
}

impl ScalarBuffer {
    #[inline]
    const fn new() -> Self {
        Self {
            buf: [0; 48],
            len: 0,
        }
    }
}

impl fmt::Write for ScalarBuffer {
    #[inline]
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let bytes = s.as_bytes();
        let end = self.len.checked_add(bytes.len()).ok_or(fmt::Error)?;
        let slot = self.buf.get_mut(self.len..end).ok_or(fmt::Error)?;
        slot.copy_from_slice(bytes);
        self.len = end;
        Ok(())
    }
}

/// Render a JSON scalar that can never contain HTML-significant bytes.
///
/// Numbers, booleans, and `null` render identically escaped and unescaped, so
/// this bypasses both the `Value::to_string` allocation and the `encode_safe`
/// scan that the generic display path performs. Returns `None` when `value` is
/// a string, array, or object, leaving those to the caller's fallback.
#[inline]
pub(crate) fn format_plain_json_scalar<'buf>(
    buffer: &'buf mut ScalarBuffer,
    value: StateRef<'_>,
) -> Option<&'buf str> {
    value.format_plain_scalar(&mut buffer.buf)
}

/// Write a JSON scalar straight to the sink, skipping escaping and allocation.
///
/// Returns `false` when `value` needs the caller's allocating fallback.
#[inline]
fn write_plain_json_scalar(writer: &mut dyn ResponseWriter, value: StateRef<'_>) -> Result<bool> {
    let mut buffer = ScalarBuffer::new();
    match value.format_plain_scalar(&mut buffer.buf) {
        Some(rendered) => {
            writer.write(rendered)?;
            Ok(true)
        }
        None => Ok(false),
    }
}

/// Write a usize as decimal digits directly to the writer, avoiding `format!` allocation.
pub(crate) fn write_usize(writer: &mut dyn ResponseWriter, mut n: usize) -> Result<()> {
    if n == 0 {
        return writer.write("0");
    }
    // Max digits for a 64-bit usize is 20.
    let mut buf = [0u8; 20];
    let mut pos = buf.len();
    while n > 0 {
        pos -= 1;
        // n % 10 is always in 0..=9, fits in u8 without truncation.
        #[allow(clippy::cast_possible_truncation)]
        let digit = (n % 10) as u8;
        buf[pos] = b'0' + digit;
        n /= 10;
    }
    // Digits are always valid ASCII/UTF-8.
    match std::str::from_utf8(&buf[pos..]) {
        Ok(s) => writer.write(s),
        Err(_) => writer.write("0"),
    }
}

/// Streaming `std::io::Write` adapter that forwards `serde_json::to_writer`
/// output directly into a [`ResponseWriter`] while escaping every `</` pair to
/// `<\/` — even when `<` and `/` are split across consecutive `write` calls.
///
/// Avoids serializing large `#webui-data` state trees into an intermediate
/// `Vec<u8>` buffer, eliminating geometric reallocations and the second memcpy.
#[cfg(feature = "serde-json")]
pub(crate) struct ScriptSafeIoWriter<'a> {
    writer: &'a mut dyn ResponseWriter,
    pending_lt: bool,
    err: Option<HandlerError>,
}

#[cfg(feature = "serde-json")]
impl<'a> ScriptSafeIoWriter<'a> {
    #[inline]
    pub(crate) fn new(writer: &'a mut dyn ResponseWriter) -> Self {
        Self {
            writer,
            pending_lt: false,
            err: None,
        }
    }

    #[inline]
    fn emit_bytes(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        if let Some(res) = self.writer.write_raw_utf8_bytes(bytes) {
            return self.map_writer_res(res);
        }
        let s = std::str::from_utf8(bytes)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let res = self.writer.write(s);
        self.map_writer_res(res)
    }

    #[inline]
    fn map_writer_res(&mut self, res: Result<()>) -> std::io::Result<()> {
        match res {
            Ok(()) => Ok(()),
            Err(e) => {
                self.err = Some(e);
                Err(std::io::Error::other("response writer error"))
            }
        }
    }

    #[inline]
    pub(crate) fn finish(mut self) -> Result<()> {
        if let Some(err) = self.err.take() {
            return Err(err);
        }
        if self.pending_lt {
            self.pending_lt = false;
            self.writer.write("<")?;
        }
        Ok(())
    }
}

#[cfg(feature = "serde-json")]
impl std::io::Write for ScriptSafeIoWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut start = 0usize;
        if self.pending_lt {
            self.pending_lt = false;
            if buf[0] == b'/' {
                self.emit_bytes(b"<\\/")?;
                start = 1;
            } else {
                self.emit_bytes(b"<")?;
            }
        }
        let slice = &buf[start..];
        if slice.is_empty() {
            return Ok(buf.len());
        }
        // Fast path: most JSON chunks contain no `<` byte at all.
        if let Some(first_lt) = webui_protocol::byte_scan::find_byte(b'<', slice) {
            let mut pos = 0usize;
            let mut scan = first_lt;
            while scan < slice.len() {
                if let Some(rel) = webui_protocol::byte_scan::find_byte(b'<', &slice[scan..]) {
                    let lt = scan + rel;
                    if lt + 1 == slice.len() {
                        self.emit_bytes(&slice[pos..lt])?;
                        self.pending_lt = true;
                        return Ok(buf.len());
                    }
                    if slice[lt + 1] == b'/' {
                        self.emit_bytes(&slice[pos..lt])?;
                        self.emit_bytes(b"<\\/")?;
                        pos = lt + 2;
                        scan = pos;
                    } else {
                        scan = lt + 1;
                    }
                } else {
                    break;
                }
            }
            if pos < slice.len() {
                self.emit_bytes(&slice[pos..])?;
            }
        } else {
            self.emit_bytes(slice)?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Escape any `</` byte pair inside `buf[start..]` to `<\/` in place.
///
/// The common case (no `</` in serialized state JSON) runs one SIMD `memchr`
/// scan and returns immediately with zero allocation and zero shifting.
#[inline]
fn escape_script_close_in_place(buf: &mut Vec<u8>, start: usize) {
    let slice = &buf[start..];
    let Some(first_lt) = webui_protocol::byte_scan::find_byte(b'<', slice) else {
        return;
    };
    // Count `</` occurrences inside `slice[first_lt..]`; exit early if none.
    let mut extra = 0usize;
    let mut scan = first_lt;
    while let Some(rel) = webui_protocol::byte_scan::find_end_tag_opener(&slice[scan..]) {
        extra += 1;
        scan += rel + 2;
    }
    if extra == 0 {
        return;
    }
    let old_len = buf.len();
    buf.resize(old_len + extra, 0);
    // Shift backward in-place from `old_len` down to `start + first_lt`, inserting `\` before `/`.
    let mut read = old_len;
    let mut write = old_len + extra;
    let stop = start + first_lt;
    while read > stop {
        read -= 1;
        let byte = buf[read];
        write -= 1;
        buf[write] = byte;
        if byte == b'/' && read > stop && buf[read - 1] == b'<' {
            write -= 1;
            buf[write] = b'\\';
        }
    }
}

pub(crate) fn write_script_safe_json_with(
    writer: &mut dyn ResponseWriter,
    scratch: &mut Vec<u8>,
    emit: impl FnOnce(&mut Vec<u8>),
) -> Result<()> {
    if let Some(buf) = writer.as_byte_buf_mut() {
        let start = buf.len();
        emit(buf);
        escape_script_close_in_place(buf, start);
        return Ok(());
    }
    scratch.clear();
    emit(scratch);
    escape_script_close_in_place(scratch, 0);
    if let Some(result) = writer.write_raw_utf8_bytes(scratch) {
        return result;
    }
    let json = std::str::from_utf8(scratch)
        .map_err(|error| HandlerError::Rendering(format!("invalid JSON UTF-8: {error}")))?;
    writer.write(json)
}

#[cfg(feature = "serde-json")]
pub(crate) fn write_script_safe_json<T>(
    writer: &mut dyn ResponseWriter,
    scratch: &mut Vec<u8>,
    value: &T,
) -> Result<()>
where
    T: Serialize + ?Sized,
{
    if let Some(buf) = writer.as_byte_buf_mut() {
        let start = buf.len();
        serde_json::to_writer(&mut *buf, value).map_err(|error| {
            buf.truncate(start);
            HandlerError::Rendering(format!("failed to serialize JSON: {error}"))
        })?;
        escape_script_close_in_place(buf, start);
        return Ok(());
    }
    if writer.write_raw_utf8_bytes(&[]).is_some() {
        let mut adapter = ScriptSafeIoWriter::new(writer);
        let ser_res = serde_json::to_writer(&mut adapter, value);
        if let Some(writer_err) = adapter.err.take() {
            return Err(writer_err);
        }
        ser_res.map_err(|error| {
            HandlerError::Rendering(format!("failed to serialize JSON: {error}"))
        })?;
        return adapter.finish();
    }

    scratch.clear();
    serde_json::to_writer(&mut *scratch, value)
        .map_err(|error| HandlerError::Rendering(format!("failed to serialize JSON: {error}")))?;
    let json = std::str::from_utf8(scratch)
        .map_err(|error| HandlerError::Rendering(format!("invalid JSON UTF-8: {error}")))?;
    write_script_safe_json_str(writer, json)
}

pub(crate) fn write_script_safe_json_str(
    writer: &mut dyn ResponseWriter,
    json: &str,
) -> Result<()> {
    // Most serialized state has no `<`, so a single-byte scan settles it. From
    // the first `<` on, search for the `</` pair itself so markup-heavy payloads
    // don't stop at every opening or self-closing tag.
    let bytes = json.as_bytes();
    let mut start = 0;
    if let Some(mut scan) = webui_protocol::byte_scan::find_byte(b'<', bytes) {
        while let Some(offset) = webui_protocol::byte_scan::find_end_tag_opener(&bytes[scan..]) {
            let index = scan + offset;
            if index > start {
                writer.write(&json[start..index])?;
            }
            writer.write("<\\/")?;
            start = index + 2;
            scan = start;
        }
    }
    if start < json.len() {
        writer.write(&json[start..])?;
    }
    Ok(())
}

fn write_json_field_name(
    writer: &mut dyn ResponseWriter,
    wrote_field: &mut bool,
    name: &str,
) -> Result<()> {
    if *wrote_field {
        writer.write(",")?;
    }
    *wrote_field = true;
    writer.write("\"")?;
    writer.write(name)?;
    writer.write("\":")
}

fn write_json_field_with(
    writer: &mut dyn ResponseWriter,
    scratch: &mut Vec<u8>,
    wrote_field: &mut bool,
    name: &str,
    emit: impl FnOnce(&mut Vec<u8>),
) -> Result<()> {
    write_json_field_name(writer, wrote_field, name)?;
    write_script_safe_json_with(writer, scratch, emit)
}

fn write_json_str_field(
    writer: &mut dyn ResponseWriter,
    scratch: &mut Vec<u8>,
    wrote_field: &mut bool,
    name: &str,
    value: &str,
) -> Result<()> {
    write_json_field_with(writer, scratch, wrote_field, name, |buf| {
        write_json_str(buf, value);
    })
}

fn write_json_u64_field(
    writer: &mut dyn ResponseWriter,
    wrote_field: &mut bool,
    name: &str,
    value: u64,
) -> Result<()> {
    write_json_field_name(writer, wrote_field, name)?;
    let mut num = [0u8; 20];
    let bytes = webui_state::format_u64_bytes(value, &mut num);
    writer.write(std::str::from_utf8(bytes).unwrap_or("0"))
}

fn write_json_str_slice_field(
    writer: &mut dyn ResponseWriter,
    scratch: &mut Vec<u8>,
    wrote_field: &mut bool,
    name: &str,
    values: &[&str],
) -> Result<()> {
    write_json_field_with(writer, scratch, wrote_field, name, |buf| {
        buf.push(b'[');
        for (idx, &item) in values.iter().enumerate() {
            if idx > 0 {
                buf.push(b',');
            }
            write_json_str(buf, item);
        }
        buf.push(b']');
    })
}

struct ProjectedState<'a> {
    value: StateRef<'a>,
    keys: KeyView<'a>,
}

impl ProjectedState<'_> {
    fn write_json(&self, out: &mut Vec<u8>) {
        let Some(obj) = self.value.as_object() else {
            out.extend_from_slice(b"{}");
            return;
        };
        out.push(b'{');
        let mut first = true;
        #[cfg(feature = "serde-json")]
        if let Some(map) = obj.as_json_map() {
            if self.keys.len() < map.len() {
                let mut previous = None;
                for key in self.keys.iter() {
                    if key == STATE_INJECT_KEY || previous == Some(key) {
                        continue;
                    }
                    previous = Some(key);
                    if let Some(value) = map.get(key) {
                        if !std::mem::replace(&mut first, false) {
                            out.push(b',');
                        }
                        write_json_str(out, key);
                        out.push(b':');
                        write_state_ref_json(out, StateRef::from_json_value(value));
                    }
                }
            } else {
                for (key, value) in map {
                    if key == STATE_INJECT_KEY {
                        continue;
                    }
                    if self.keys.contains(key.as_str()) {
                        if !std::mem::replace(&mut first, false) {
                            out.push(b',');
                        }
                        write_json_str(out, key);
                        out.push(b':');
                        write_state_ref_json(out, StateRef::from_json_value(value));
                    }
                }
            }
            out.push(b'}');
            return;
        }

        let mut previous = None;
        for key in self.keys.iter() {
            if key == STATE_INJECT_KEY || previous == Some(key) {
                continue;
            }
            previous = Some(key);
            if let Some(value) = obj.get(key) {
                if !std::mem::replace(&mut first, false) {
                    out.push(b',');
                }
                write_json_str(out, key);
                out.push(b':');
                write_state_ref_json(out, value);
            }
        }
        out.push(b'}');
    }
}

pub(crate) struct StateWithoutReservedKey<'a> {
    pub(crate) value: StateRef<'a>,
}

impl StateWithoutReservedKey<'_> {
    pub(crate) fn write_json(&self, out: &mut Vec<u8>) {
        let Some(obj) = self.value.as_object() else {
            write_state_ref_json(out, self.value);
            return;
        };
        out.push(b'{');
        let mut first = true;
        obj.for_each_entry(&mut |key, value| {
            if key != STATE_INJECT_KEY {
                if !std::mem::replace(&mut first, false) {
                    out.push(b',');
                }
                write_json_str(out, key);
                out.push(b':');
                write_state_ref_json(out, value);
            }
        });
        out.push(b'}');
    }
}

#[inline]
fn write_json_key_colon(
    writer: &mut dyn ResponseWriter,
    scratch: &mut Vec<u8>,
    key: &str,
) -> Result<()> {
    if key
        .bytes()
        .all(|b| b >= 0x20 && b != b'"' && b != b'\\' && b != b'<')
    {
        writer.write("\"")?;
        writer.write(key)?;
        writer.write("\":")
    } else {
        write_script_safe_json_with(writer, scratch, |buf| write_json_str(buf, key))?;
        writer.write(":")
    }
}

fn write_tape_value_json(
    writer: &mut dyn ResponseWriter,
    scratch: &mut Vec<u8>,
    value: StateRef<'_>,
) -> Result<()> {
    if let Some(raw) = value.compact_raw_json() {
        return write_script_safe_json_str(writer, raw);
    }
    write_script_safe_json_with(writer, scratch, |buf| {
        if !value.write_tape_canonical_json_bytes(buf) {
            write_state_ref_json(buf, value);
        }
    })
}

fn write_tape_full_object(
    writer: &mut dyn ResponseWriter,
    scratch: &mut Vec<u8>,
    obj: StateObjectRef<'_>,
) -> Result<()> {
    if !obj.has_webui_key() {
        if let Some(raw) = obj.compact_raw_json() {
            return write_script_safe_json_str(writer, raw);
        }
    }
    writer.write("{")?;
    let mut first = true;
    let mut result = Ok(());
    obj.for_each_entry_with_raw(&mut |key, raw_opt, val| {
        if result.is_err() || key == STATE_INJECT_KEY {
            return;
        }
        result = (|| {
            if !first {
                writer.write(",")?;
            }
            first = false;
            write_json_key_colon(writer, scratch, key)?;
            if let Some(raw) = raw_opt {
                write_script_safe_json_str(writer, raw)
            } else {
                write_tape_value_json(writer, scratch, val)
            }
        })();
    });
    result?;
    writer.write("}")
}

fn write_tape_projected_object(
    writer: &mut dyn ResponseWriter,
    scratch: &mut Vec<u8>,
    obj: StateObjectRef<'_>,
    keys: KeyView<'_>,
) -> Result<()> {
    writer.write("{")?;
    let mut first = true;
    let mut previous = None;
    for key in keys.iter() {
        if key == STATE_INJECT_KEY || previous == Some(key) {
            continue;
        }
        previous = Some(key);
        if let Some((val, raw_opt)) = obj.get_with_raw(key) {
            if !first {
                writer.write(",")?;
            }
            first = false;
            write_json_key_colon(writer, scratch, key)?;
            if let Some(raw) = raw_opt {
                write_script_safe_json_str(writer, raw)?;
            } else {
                write_tape_value_json(writer, scratch, val)?;
            }
        }
    }
    writer.write("}")
}

fn write_tape_full_except_object(
    writer: &mut dyn ResponseWriter,
    scratch: &mut Vec<u8>,
    obj: StateObjectRef<'_>,
    excluded: KeyView<'_>,
) -> Result<()> {
    writer.write("{")?;
    let mut first = true;
    let mut result = Ok(());
    obj.for_each_entry_with_raw(&mut |key, raw_opt, val| {
        if result.is_err() || key == STATE_INJECT_KEY || excluded.contains(key) {
            return;
        }
        result = (|| {
            if !first {
                writer.write(",")?;
            }
            first = false;
            write_json_key_colon(writer, scratch, key)?;
            if let Some(raw) = raw_opt {
                write_script_safe_json_str(writer, raw)
            } else {
                write_tape_value_json(writer, scratch, val)
            }
        })();
    });
    result?;
    writer.write("}")
}

/// Write the complete state, stripping the reserved inject key when present.
///
/// The membership test is a single map lookup (or O(1) flag check on `JsonTape`)
/// and the common case — no reserved key — takes the fast zero-overhead path.
pub(crate) fn write_full_state(
    writer: &mut dyn ResponseWriter,
    scratch: &mut Vec<u8>,
    state: StateRef<'_>,
) -> Result<()> {
    if let Some(obj) = state.as_object() {
        if obj.supports_raw_json() {
            return write_tape_full_object(writer, scratch, obj);
        }
        if obj.has_webui_key() {
            return write_script_safe_json_with(writer, scratch, |buf| {
                StateWithoutReservedKey { value: state }.write_json(buf);
            });
        }
    } else if let Some(raw) = state.compact_raw_json() {
        return write_script_safe_json_str(writer, raw);
    }
    write_script_safe_json_with(writer, scratch, |buf| {
        write_state_ref_json(buf, state);
    })
}

pub(crate) fn write_selected_state(
    writer: &mut dyn ResponseWriter,
    scratch: &mut Vec<u8>,
    state: StateRef<'_>,
    selection: &StateSelection<'_>,
) -> Result<()> {
    let keys = match selection {
        StateSelection::Full => return write_full_state(writer, scratch, state),
        StateSelection::Keys(keys) => KeyView::Borrowed(keys.as_slice()),
        #[cfg(feature = "serde-json")]
        StateSelection::BorrowedKeys(keys) => KeyView::Borrowed(keys),
        StateSelection::KeyBoxed(keys) => KeyView::Boxed(keys),
        StateSelection::KeyIds(selection) => KeyView::Ids(*selection),
        StateSelection::FullExceptKeyIds(selection) => {
            let excluded = KeyView::Ids(*selection);
            if let Some(obj) = state.as_object() {
                if obj.supports_raw_json() {
                    return write_tape_full_except_object(writer, scratch, obj, excluded);
                }
            }
            return write_script_safe_json_with(writer, scratch, |buf| {
                StateWithoutSelectedKeys {
                    value: state,
                    keys: excluded,
                }
                .write_json(buf);
            });
        }
    };
    if keys.is_empty() {
        return writer.write("{}");
    }

    // Projection membership may use binary search, so a mis-sorted key set
    // would silently drop hydration keys. The key allowlist is produced sorted +
    // deduped at build time; this guard makes hand-built protocols that violate
    // the invariant fail loudly in tests at zero release cost.
    debug_assert!(
        keys.iter()
            .zip(keys.iter().skip(1))
            .all(|(left, right)| left <= right),
        "hydration keys must be sorted for binary-search projection"
    );
    if let Some(obj) = state.as_object() {
        if obj.supports_raw_json() {
            return write_tape_projected_object(writer, scratch, obj, keys);
        }
        #[cfg(feature = "serde-json")]
        if let Some(map) = obj.as_json_map() {
            let selects_entire_map =
                keys.len() == map.len() && keys.iter().eq(map.keys().map(String::as_str));
            if selects_entire_map {
                return write_full_state(writer, scratch, state);
            }
        }
    }
    write_script_safe_json_with(writer, scratch, |buf| {
        ProjectedState { value: state, keys }.write_json(buf);
    })
}

// Covers the common route surface without trusting protocol-derived counts for
// an eager allocation; larger key sets grow only as actual keys are visited.
pub(crate) const INITIAL_KEY_CAPACITY: usize = 16;

/// Request-scoped state selection derived from reachable component metadata.
pub(crate) enum StateSelection<'a> {
    /// Preserve the complete state value.
    Full,
    /// Project an object to a sorted, deduplicated key allowlist.
    Keys(Vec<&'a str>),
    /// Project an object to a borrowed sorted, deduplicated key allowlist (zero allocation).
    #[cfg(feature = "serde-json")]
    BorrowedKeys(&'a [&'a str]),
    /// Project an object to a sorted, deduplicated slice of owned key names.
    KeyBoxed(&'a [Box<str>]),
    /// Project using the streaming continuation's interned hydration key IDs.
    ///
    /// IDs are assigned in lexicographic order, so a sorted ID slice is a
    /// sorted key slice and the projection needs no borrowed-string buffer at
    /// all — the streaming record keeps its scratch as plain integers that
    /// survive every semantic step.
    KeyIds(HydrationKeySelection<'a>),
    /// Preserve full state except keys inherited from a referenced range state.
    FullExceptKeyIds(HydrationKeySelection<'a>),
}

impl StateSelection<'_> {
    fn key_view(&self) -> Option<KeyView<'_>> {
        match self {
            Self::Keys(keys) => Some(KeyView::Borrowed(keys)),
            #[cfg(feature = "serde-json")]
            Self::BorrowedKeys(keys) => Some(KeyView::Borrowed(keys)),
            Self::KeyBoxed(keys) => Some(KeyView::Boxed(keys)),
            Self::KeyIds(selection) => Some(KeyView::Ids(*selection)),
            Self::Full | Self::FullExceptKeyIds(_) => None,
        }
    }
}

/// A projection expressed as interned hydration key IDs.
#[derive(Clone, Copy)]
pub(crate) struct HydrationKeySelection<'a> {
    pub(crate) ids: &'a [u32],
    pub(crate) index: &'a ComponentReachabilityIndex,
}

impl<'a> HydrationKeySelection<'a> {
    fn key(self, position: usize) -> Option<&'a str> {
        let id = self.ids.get(position).copied()?;
        self.index.hydration_key(id)
    }
}

/// A sorted, deduplicated key allowlist in whichever form its producer holds.
#[derive(Clone, Copy)]
enum KeyView<'a> {
    Borrowed(&'a [&'a str]),
    Boxed(&'a [Box<str>]),
    Ids(HydrationKeySelection<'a>),
}

impl<'a> KeyView<'a> {
    fn len(self) -> usize {
        match self {
            Self::Borrowed(keys) => keys.len(),
            Self::Boxed(keys) => keys.len(),
            Self::Ids(selection) => selection.ids.len(),
        }
    }

    fn is_empty(self) -> bool {
        self.len() == 0
    }

    fn get(self, position: usize) -> Option<&'a str> {
        match self {
            Self::Borrowed(keys) => keys.get(position).copied(),
            Self::Boxed(keys) => keys.get(position).map(Box::as_ref),
            Self::Ids(selection) => selection.key(position),
        }
    }

    fn iter(self) -> impl Iterator<Item = &'a str> {
        (0..self.len()).map_while(move |position| self.get(position))
    }

    /// Sorted-membership probe used when the state object is smaller than the
    /// allowlist.
    fn contains(self, key: &str) -> bool {
        match self {
            Self::Borrowed(keys) => keys
                .binary_search_by(|candidate| str::cmp(candidate, key))
                .is_ok(),
            Self::Boxed(keys) => keys
                .binary_search_by(|candidate| str::cmp(candidate.as_ref(), key))
                .is_ok(),
            Self::Ids(selection) => selection
                .ids
                .binary_search_by(|id| {
                    selection
                        .index
                        .hydration_key(*id)
                        .map_or(std::cmp::Ordering::Less, |candidate| {
                            str::cmp(candidate, key)
                        })
                })
                .is_ok(),
        }
    }
}

#[derive(Clone, Copy)]
enum ComponentStateSurface {
    Hydration,
    Navigation,
    StreamingUpdate,
}

/// Select initial state for the components reachable on this request path.
///
/// Non-WebUI protocols preserve full state without walking component surfaces.
/// WebUI protocols project exact surfaces, while any unknown surface restores
/// the full state for correctness.
pub(crate) fn collect_hydration_state<'a, 'b>(
    protocol: &'a WebUIProtocol,
    components: impl IntoIterator<Item = &'b str>,
) -> StateSelection<'a> {
    if protocol.initial_state_strategy != InitialStateStrategy::Components as i32 {
        return StateSelection::Full;
    }
    collect_component_state(protocol, components, ComponentStateSurface::Hydration)
}

/// Fill a reusable hydration key-ID allowlist for a streaming record.
///
/// Components arrive as inventory indexes, so the projection never resolves a
/// component name, never hashes it against the compiled component map, and
/// never sorts strings: the interned runs concatenate and the integer sort
/// leaves the IDs in lexicographic key order. Returns `true` when correctness
/// requires sending full state instead.
pub(crate) fn collect_hydration_key_ids_into(
    protocol: &WebUIProtocol,
    index: &ComponentReachabilityIndex,
    components: impl IntoIterator<Item = u32>,
    ids: &mut Vec<u32>,
) -> bool {
    ids.clear();
    if protocol.initial_state_strategy != InitialStateStrategy::Components as i32 {
        return true;
    }
    for component in components {
        if index.extend_hydration_keys(component, ids) {
            ids.clear();
            return true;
        }
    }
    crate::small_sort::sort(ids);
    ids.dedup();
    false
}

/// Select state for client-created components reachable during navigation.
pub(crate) fn collect_navigation_state<'a, 'b>(
    protocol: &'a WebUIProtocol,
    components: impl IntoIterator<Item = &'b str>,
) -> StateSelection<'a> {
    collect_component_state(protocol, components, ComponentStateSurface::Navigation)
}

// The checkpoint already proved and collected authored hydration keys. Add the
// template roots used by later client renders once, when an update plan commits.
fn extend_streaming_update_keys(
    protocol: &WebUIProtocol,
    index: &ComponentReachabilityIndex,
    components: &[u32],
    ids: &mut Vec<u32>,
) -> bool {
    let authored_len = ids.len();
    for &component in components {
        let Some((mode, keys)) = index.name(component).and_then(|name| {
            component_state_projection(protocol, name, ComponentStateSurface::StreamingUpdate)
        }) else {
            return true;
        };
        match StateProjectionMode::try_from(mode) {
            Ok(StateProjectionMode::Keys | StateProjectionMode::None) => {
                for key in keys {
                    let Some(id) = index.state_key_id(key) else {
                        return true;
                    };
                    ids.push(id);
                }
            }
            _ => return true,
        }
    }
    if ids.len() != authored_len {
        crate::small_sort::sort(ids);
        ids.dedup();
    }
    false
}

fn collect_component_state<'a, 'b>(
    protocol: &'a WebUIProtocol,
    components: impl IntoIterator<Item = &'b str>,
    surface: ComponentStateSurface,
) -> StateSelection<'a> {
    let mut keys = Vec::with_capacity(INITIAL_KEY_CAPACITY);
    if collect_component_state_into(protocol, components, surface, &mut keys) {
        StateSelection::Full
    } else {
        StateSelection::Keys(keys)
    }
}

/// Fill a reusable state-key allowlist. Returns `true` when correctness
/// requires sending full state instead of the collected keys.
fn collect_component_state_into<'a, 'b>(
    protocol: &'a WebUIProtocol,
    components: impl IntoIterator<Item = &'b str>,
    surface: ComponentStateSurface,
    keys: &mut Vec<&'a str>,
) -> bool {
    keys.clear();
    for name in components {
        let Some((mode, component_keys)) = component_state_projection(protocol, name, surface)
        else {
            return true;
        };
        if mode == StateProjectionMode::All as i32 {
            return true;
        }
        if mode == StateProjectionMode::Keys as i32
            || (mode == StateProjectionMode::None as i32 && !component_keys.is_empty())
        {
            keys.extend(component_keys.iter().map(String::as_str));
        } else if mode != StateProjectionMode::None as i32 {
            return true;
        }
    }
    crate::small_sort::sort(keys);
    keys.dedup();
    false
}

fn component_state_projection<'a>(
    protocol: &'a WebUIProtocol,
    name: &str,
    surface: ComponentStateSurface,
) -> Option<(i32, &'a [String])> {
    let owner = if let Some(fragment) = protocol.client_fragments.get(name) {
        if !matches!(surface, ComponentStateSurface::Hydration) {
            return Some((fragment.state_mode?, &fragment.state_keys));
        }
        fragment.owner.as_str()
    } else {
        name
    };
    let component = protocol.components.get(owner)?;
    if matches!(surface, ComponentStateSurface::Hydration) {
        return Some((component.hydration_mode, &component.hydration_keys));
    }
    let mode = match component.navigation_mode {
        Some(mode) => mode,
        None if !component.navigation_keys.is_empty() => StateProjectionMode::Keys as i32,
        // Older streaming protocols only have an authored-state surface.
        None if matches!(surface, ComponentStateSurface::StreamingUpdate) => {
            return Some((StateProjectionMode::None as i32, &[]));
        }
        None => return None,
    };
    Some((mode, &component.navigation_keys))
}

pub(crate) fn write_webui_bootstrap(
    writer: &mut dyn ResponseWriter,
    scratch: &mut Vec<u8>,
    bootstrap: WebUiBootstrap<'_>,
) -> Result<()> {
    let mut wrote_field = false;

    writer.write("{")?;
    if !bootstrap.build_id.is_empty() {
        write_json_str_field(
            writer,
            scratch,
            &mut wrote_field,
            "buildId",
            bootstrap.build_id,
        )?;
    }
    if !bootstrap.build_id.is_empty() || !bootstrap.style_inventory.is_empty() {
        write_json_str_field(
            writer,
            scratch,
            &mut wrote_field,
            "styleInventory",
            bootstrap.style_inventory,
        )?;
    }
    if let Some(asset_base) = bootstrap.asset_base {
        write_json_str_field(writer, scratch, &mut wrote_field, "assetBase", asset_base)?;
    }
    if let Some(root) = bootstrap.document_link_root {
        write_json_str_field(writer, scratch, &mut wrote_field, "documentLinkRoot", root)?;
    }
    if let Some(declaration_id) = bootstrap.declaration_id {
        write_json_u64_field(
            writer,
            &mut wrote_field,
            "declarationId",
            u64::from(declaration_id),
        )?;
    }
    if let Some(span_id) = bootstrap.enclosing_span_instance_id {
        write_json_u64_field(
            writer,
            &mut wrote_field,
            "enclosingSpanInstanceId",
            u64::from(span_id),
        )?;
    }
    if let Some(pending) = bootstrap.pending_deferred {
        write_json_u64_field(
            writer,
            &mut wrote_field,
            "pendingDeferred",
            u64::from(pending),
        )?;
    }
    if !bootstrap.chain.is_empty() {
        write_json_field_with(writer, scratch, &mut wrote_field, "chain", |buf| {
            buf.push(b'[');
            for (idx, entry) in bootstrap.chain.iter().enumerate() {
                if idx > 0 {
                    buf.push(b',');
                }
                entry.write_json(buf);
            }
            buf.push(b']');
        })?;
    }
    // Definitions must be visible before template metadata can cause the
    // runtime to create a component root.
    write_json_field_with(
        writer,
        scratch,
        &mut wrote_field,
        "componentStyles",
        |buf| bootstrap.component_styles.write_json(buf),
    )?;
    if !bootstrap.css_hrefs.is_empty() {
        write_json_str_slice_field(
            writer,
            scratch,
            &mut wrote_field,
            "css",
            bootstrap.css_hrefs,
        )?;
    }
    if let Some(nonce) = bootstrap.nonce {
        write_json_str_field(writer, scratch, &mut wrote_field, "nonce", nonce)?;
    }
    match bootstrap.state {
        WebUiBootstrapState::Complete {
            value,
            selection,
            reads,
        } => {
            write_json_field_name(writer, &mut wrote_field, "state")?;
            if let (Some(reads), Some(keys)) = (reads, selection.key_view()) {
                reads.write(writer, scratch, value, keys)?;
            } else {
                write_selected_state(writer, scratch, value, &selection)?;
            }
        }
        WebUiBootstrapState::Reference {
            record_sequence,
            value,
            delta,
            reads,
        } => {
            write_json_u64_field(writer, &mut wrote_field, "stateRef", record_sequence as u64)?;
            if let Some(reads) = reads {
                write_json_field_name(writer, &mut wrote_field, "stateDelta")?;
                let keys = delta
                    .as_ref()
                    .and_then(StateSelection::key_view)
                    .unwrap_or(KeyView::Borrowed(&[]));
                reads.write(writer, scratch, value, keys)?;
            } else if let Some(delta) = delta {
                write_json_field_name(writer, &mut wrote_field, "stateDelta")?;
                write_selected_state(writer, scratch, value, &delta)?;
            }
        }
    }
    if !bootstrap.style_specs.is_empty() {
        write_json_str_slice_field(
            writer,
            scratch,
            &mut wrote_field,
            "styles",
            bootstrap.style_specs,
        )?;
    }
    if bootstrap
        .templates
        .iter()
        .any(|template| template.is_template_host)
    {
        write_json_field_name(writer, &mut wrote_field, "staticHosts")?;
        writer.write("[")?;
        let mut first = true;
        for template in bootstrap.templates {
            if !template.is_template_host {
                continue;
            }
            if !first {
                writer.write(",")?;
            }
            first = false;
            write_script_safe_json_with(writer, scratch, |buf| {
                write_json_str(buf, template.tag_name);
            })?;
        }
        writer.write("]")?;
    }
    if !bootstrap.virtual_seeds.is_empty() {
        write_json_field_with(writer, scratch, &mut wrote_field, "virtualSeeds", |buf| {
            buf.push(b'[');
            for (idx, seed) in bootstrap.virtual_seeds.iter().enumerate() {
                if idx > 0 {
                    buf.push(b',');
                }
                seed.write_json(buf);
            }
            buf.push(b']');
        })?;
    }
    writer.write("}")
}

fn write_webui_data_block(
    writer: &mut dyn ResponseWriter,
    scratch: &mut Vec<u8>,
    bootstrap: WebUiBootstrap<'_>,
) -> Result<()> {
    writer.write("<script type=\"application/json\" id=\"webui-data\"")?;
    if let Some(nonce) = bootstrap.nonce {
        writer.write(" nonce=\"")?;
        writer.write(nonce)?;
        writer.write("\"")?;
    }

    writer.write(">")?;
    write_webui_bootstrap(writer, scratch, bootstrap)?;
    writer.write("</script>\n")
}

fn write_component_asset_style_manifest(
    writer: &mut dyn ResponseWriter,
    manifest: &str,
    nonce: Option<&str>,
) -> Result<()> {
    if manifest.is_empty() {
        return Ok(());
    }
    writer.write("<script type=\"application/json\" id=\"")?;
    writer.write(COMPONENT_ASSET_MANIFEST_ID)?;
    writer.write("\"")?;
    if let Some(nonce) = nonce {
        writer.write(" nonce=\"")?;
        writer.write(&crate::html_encode::encode_safe(nonce))?;
        writer.write("\"")?;
    }
    writer.write(">")?;
    writer.write(manifest)?;
    writer.write("</script>")
}

#[cold]
#[inline(never)]
fn emit_mpa_head_tags(
    context: &mut WebUIProcessContext<'_, '_, '_>,
    mpa: &MpaNavigationConfig,
) -> Result<()> {
    if let Some(cached) = context.mpa_route_patterns {
        return mpa::write_mpa_head_tags_with_excludes(
            context.writer,
            &cached.allow,
            &cached.exclude,
            mpa,
            context.nonce,
        );
    }
    let collected = mpa::collect_mpa_route_patterns(context.protocol, context.entry_id);
    mpa::write_mpa_head_tags_with_excludes(
        context.writer,
        &collected.allow,
        &collected.exclude,
        mpa,
        context.nonce,
    )
}

fn write_component_asset_styles(context: &mut WebUIProcessContext<'_, '_, '_>) -> Result<()> {
    if context.component_asset_styles_emitted {
        return Ok(());
    }
    context.component_asset_styles_emitted = true;
    let hrefs = context.component_asset_style_hrefs;
    match context.state_inject.effective_asset_base(context.protocol) {
        Some(base) if !hrefs.is_empty() => {
            for href in hrefs {
                context.writer.write("<link rel=\"stylesheet\" href=\"")?;
                write_asset_href(context.writer, Some(base), href)?;
                context.writer.write("\">")?;
            }
        }
        _ => context.writer.write(context.component_asset_style_links)?,
    }
    write_component_asset_style_manifest(
        context.writer,
        context.component_asset_style_manifest,
        context.nonce,
    )
}

fn resolve_value_from_sources<'ctx, 'state>(
    path: &str,
    loop_vars: &'ctx [LoopBinding<'_, 'state>],
    visible_loop_scope: VisibleLoopScope,
    local_values: LocalValueSources<'ctx, '_, 'state>,
    state: StateRef<'state>,
) -> Option<StateRef<'ctx>>
where
    'state: 'ctx,
{
    if let Some(binding) = loop_vars
        .get(visible_loop_scope.start..visible_loop_scope.end)
        .and_then(|bindings| bindings.last())
    {
        let name = binding.name;
        if path.len() == name.len() && path == name {
            return Some(binding.value);
        }
        if path.len() > name.len()
            && path.as_bytes().get(name.len()) == Some(&b'.')
            && path.starts_with(name)
        {
            if let Some(value) = find_in_state_ref(&path[name.len() + 1..], binding.value) {
                return Some(value);
            }
            return find_in_state_ref(path, state);
        }
    }

    if let Some(first_part) = path.split('.').next() {
        if let Some(local_entry) = local_values.borrowed.get(first_part) {
            let BorrowedScopeValue::Present(local_value) = local_entry else {
                return None;
            };
            if first_part.len() == path.len() {
                return Some(local_value);
            }
            let remaining = &path[first_part.len() + 1..];
            if let Some(value) = find_in_state_ref(remaining, local_value) {
                return Some(value);
            }
            return find_in_state_ref(path, state);
        }
        if let Some(local_entry) = local_values.owned.get(first_part) {
            let ScopeEntry::Present(local_value) = local_entry else {
                return None;
            };
            let local_ref = local_value.as_state_ref();
            if first_part.len() == path.len() {
                return Some(local_ref);
            }
            let remaining = &path[first_part.len() + 1..];
            if let Some(value) = find_in_state_ref(remaining, local_ref) {
                return Some(value);
            }
            return find_in_state_ref(path, state);
        }

        for binding in loop_vars[visible_loop_scope.start..visible_loop_scope.end]
            .iter()
            .rev()
        {
            if binding.name != first_part {
                continue;
            }
            if first_part.len() == path.len() {
                return Some(binding.value);
            }
            let remaining = &path[first_part.len() + 1..];
            if let Some(value) = find_in_state_ref(remaining, binding.value) {
                return Some(value);
            }
            return find_in_state_ref(path, state);
        }
    }

    find_in_state_ref(path, state)
}

fn resolve_borrowed_collection<'state>(
    path: &str,
    loop_vars: &[LoopBinding<'_, 'state>],
    visible_loop_scope: VisibleLoopScope,
    local_values: LocalValueSources<'_, '_, 'state>,
    state: StateRef<'state>,
) -> Option<StateArrayRef<'state>> {
    let first_part = path.split('.').next()?;
    if let Some(binding) = loop_vars
        .get(visible_loop_scope.start..visible_loop_scope.end)
        .and_then(|bindings| bindings.last())
        .filter(|binding| binding.name == first_part)
    {
        if first_part.len() == path.len() {
            return binding.value.as_array();
        }
        let remaining = &path[first_part.len() + 1..];
        return match find_in_state_ref(remaining, binding.value) {
            Some(value) => value.as_array(),
            None => borrowed_state_array(path, state),
        };
    }
    if let Some(local_entry) = local_values.borrowed.get(first_part) {
        let BorrowedScopeValue::Present(local_value) = local_entry else {
            return None;
        };
        let local_match = if first_part.len() == path.len() {
            Some(local_value)
        } else {
            find_in_state_ref(&path[first_part.len() + 1..], local_value)
        };
        return match local_match {
            Some(value) => value.as_array(),
            None => borrowed_state_array(path, state),
        };
    }
    if let Some(local_entry) = local_values.owned.get(first_part) {
        let ScopeEntry::Present(local_value) = local_entry else {
            return None;
        };
        let local_ref = local_value.as_state_ref();
        let local_match = if first_part.len() == path.len() {
            Some(local_ref)
        } else {
            find_in_state_ref(&path[first_part.len() + 1..], local_ref)
        };
        if local_match.is_some() {
            return None;
        }
        return borrowed_state_array(path, state);
    }

    for binding in loop_vars[visible_loop_scope.start..visible_loop_scope.end]
        .iter()
        .rev()
    {
        if binding.name != first_part {
            continue;
        }
        if first_part.len() == path.len() {
            return binding.value.as_array();
        }
        let remaining = &path[first_part.len() + 1..];
        return match find_in_state_ref(remaining, binding.value) {
            Some(value) => value.as_array(),
            None => borrowed_state_array(path, state),
        };
    }

    borrowed_state_array(path, state)
}

fn resolve_state_backed_value<'state>(
    path: &str,
    loop_vars: &[LoopBinding<'_, 'state>],
    visible_loop_scope: VisibleLoopScope,
    local_values: LocalValueSources<'_, '_, 'state>,
    state: StateRef<'state>,
) -> Option<StateRef<'state>> {
    let first_part = path.split('.').next()?;
    if let Some(binding) = loop_vars
        .get(visible_loop_scope.start..visible_loop_scope.end)
        .and_then(|bindings| bindings.last())
        .filter(|binding| binding.name == first_part)
    {
        if first_part.len() == path.len() {
            return Some(binding.value);
        }
        let remaining = &path[first_part.len() + 1..];
        return match find_in_state_ref(remaining, binding.value) {
            Some(value) => Some(value),
            None => find_in_state_ref(path, state),
        };
    }
    if let Some(local_entry) = local_values.borrowed.get(first_part) {
        let BorrowedScopeValue::Present(local_value) = local_entry else {
            return None;
        };
        if first_part.len() == path.len() {
            return Some(local_value);
        }
        return match find_in_state_ref(&path[first_part.len() + 1..], local_value) {
            Some(value) => Some(value),
            None => find_in_state_ref(path, state),
        };
    }
    if let Some(local_entry) = local_values.owned.get(first_part) {
        let ScopeEntry::Present(local_value) = local_entry else {
            return None;
        };
        if first_part.len() == path.len() {
            return None;
        }
        let local_ref = local_value.as_state_ref();
        return match find_in_state_ref(&path[first_part.len() + 1..], local_ref) {
            Some(_) => None,
            None => find_in_state_ref(path, state),
        };
    }

    for binding in loop_vars[visible_loop_scope.start..visible_loop_scope.end]
        .iter()
        .rev()
    {
        if binding.name != first_part {
            continue;
        }
        if first_part.len() == path.len() {
            return Some(binding.value);
        }
        let remaining = &path[first_part.len() + 1..];
        return match find_in_state_ref(remaining, binding.value) {
            Some(value) => Some(value),
            None => find_in_state_ref(path, state),
        };
    }

    find_in_state_ref(path, state)
}

#[inline]
fn borrowed_state_array<'state>(
    path: &str,
    state: StateRef<'state>,
) -> Option<StateArrayRef<'state>> {
    find_in_state_ref(path, state)?.as_array()
}

struct RenderTarget<'a> {
    protocol: &'a Protocol,
    #[cfg(feature = "shards")]
    resident: Option<&'a shards::store::ResidentSnapshot>,
}

impl WebUIHandler {
    /// Create a new WebUI handler with no plugin.
    pub fn new() -> Self {
        Self {
            plugin_factory: None,
            #[cfg(feature = "serde-json")]
            aot_streaming_hook: None,
        }
    }

    /// Create a new WebUI handler with a plugin factory.
    ///
    /// Each render call creates a fresh plugin instance from the factory,
    /// enabling concurrent renders with `&self`.
    pub fn with_plugin(factory: fn() -> Box<dyn HandlerPlugin>) -> Self {
        Self {
            plugin_factory: Some(factory),
            #[cfg(feature = "serde-json")]
            aot_streaming_hook: None,
        }
    }

    /// Attach an AOT-generated streaming fast-path dispatcher for boundary-free
    /// components (used internally by `microsoft-webui-codegen-rust`).
    #[cfg(feature = "serde-json")]
    #[doc(hidden)]
    #[must_use]
    pub fn with_aot_streaming_hook(mut self, hook: aot_runtime::AotStreamingComponentHook) -> Self {
        self.aot_streaming_hook = Some(hook);
        self
    }

    #[cfg(test)]
    fn handle(
        &self,
        document: &WebUIProtocol,
        state: &Value,
        options: &RenderOptions<'_>,
        writer: &mut dyn ResponseWriter,
    ) -> Result<()> {
        let protocol = Protocol::new(document.clone());
        self.render(&protocol, state, options, writer)
    }

    /// Process a fragment by its prepared render slot, falling back to an ID
    /// lookup when the caller has no prepared slot (handler-generated hosts).
    ///
    /// The `context` parameter contains scope-local variables that are accessible during rendering,
    /// such as loop iteration variables. This is separate from the global `state`.
    pub(crate) fn process_fragment_target<'data>(
        &self,
        target: Option<usize>,
        fragment_id: &str,
        context: &mut WebUIProcessContext<'data, '_, '_>,
    ) -> Result<()> {
        let Some(index) = target.or_else(|| context.render_fragments.index(fragment_id)) else {
            return Err(HandlerError::MissingFragment(fragment_id.to_string()));
        };
        let Some(fragment_list) = context.render_fragments.list(index) else {
            return Err(HandlerError::MissingFragment(fragment_id.to_string()));
        };
        self.process_fragment(fragment_list, context)
    }

    /// Process a vector of fragments.
    ///
    /// The `context` maintains scope-specific variables that can be accessed by fragments
    /// during rendering, while `state` contains the global application state.
    fn process_fragment<'data>(
        &self,
        fragment_list: RenderFragmentList<'data>,
        context: &mut WebUIProcessContext<'data, '_, '_>,
    ) -> Result<()> {
        self.process_fragment_from(fragment_list, 0, context)
    }

    fn process_fragment_from<'data>(
        &self,
        fragment_list: RenderFragmentList<'data>,
        start: usize,
        context: &mut WebUIProcessContext<'data, '_, '_>,
    ) -> Result<()> {
        let fragments = fragment_list.fragments;
        // Pre-scan: find the best matching route among sibling routes by specificity.
        // This ensures `/contacts/add` (2 literals) beats `/contacts/:id` (1 literal).
        // Resolves relative paths (`./`) using the current route_base.
        // Lists prepared without any route fragment cannot produce a match, so
        // the scan is skipped entirely for them.
        let best_route = if fragment_list.has_routes {
            route_renderer::find_best_route_match(
                fragments,
                context.request_path,
                &context.route_base,
                context.route_index,
            )
        } else {
            None
        };
        self.process_fragment_range(fragment_list, start..fragments.len(), &best_route, context)
    }

    fn process_fragment_range<'data>(
        &self,
        fragment_list: RenderFragmentList<'data>,
        range: std::ops::Range<usize>,
        best_route: &Option<(usize, route_matcher::RouteMatch)>,
        context: &mut WebUIProcessContext<'data, '_, '_>,
    ) -> Result<()> {
        let fragments = fragment_list.fragments;
        let Some(selected) = fragments.get(range.clone()) else {
            return Err(invalid_fragment_range_error(&range, fragments.len()));
        };
        let is_streaming = context.streaming.is_some();
        let check_streaming_openings = context
            .streaming
            .as_ref()
            .is_some_and(|streaming| streaming.check_root_openings);
        for (offset, item) in selected.iter().enumerate() {
            let index = range.start + offset;
            if is_streaming {
                validate_pending_streaming_root(item, context)?;
                if check_streaming_openings {
                    validate_streaming_root_opening(&fragments[..index], item)?;
                }
            }
            // The prepared target is only read by fragments that descend, so it
            // is resolved per-arm. Hoisting it here would charge every raw text
            // fragment for a lookup it never uses.
            match item.fragment.as_ref() {
                Some(Fragment::Raw(raw)) => {
                    context.writer.write(&raw.value)?;
                }
                Some(Fragment::Component(component)) => {
                    self.process_component(
                        &component.fragment_id,
                        fragment_list.component_target(index),
                        ComponentHostOrigin::ParserProduced {
                            style_source: component.streaming_style_source,
                        },
                        context,
                    )?;
                }
                Some(Fragment::ForLoop(for_loop)) => {
                    self.process_for_loop(for_loop, fragment_list.target(index), context)?;
                }
                Some(Fragment::Signal(signal)) => {
                    self.process_signal(signal, context)?;
                }
                Some(Fragment::IfCond(if_cond)) => {
                    self.process_if(if_cond, fragment_list.target(index), context)?;
                }
                Some(Fragment::Attribute(attr)) => {
                    self.process_attribute(
                        attr,
                        fragment_list.target(index),
                        fragment_list.component_attr_name(index),
                        context,
                    )?;
                }
                Some(Fragment::Plugin(plugin_frag)) => {
                    if (context.plugin_hooks & PLUGIN_HOOK_ELEMENT_DATA) != 0 {
                        if let Some(p) = &mut context.plugin {
                            p.on_element_data(&plugin_frag.data, context.writer)?;
                        }
                    }
                }
                Some(Fragment::Route(route_frag)) => {
                    let matched = best_route
                        .as_ref()
                        .filter(|(best_idx, _)| *best_idx == index)
                        .map(|(_, rm)| rm);
                    self.process_route(route_frag, matched, context)?;
                }
                Some(Fragment::Outlet(outlet)) => {
                    self.process_outlet(outlet, context)?;
                }
                Some(Fragment::Boundary(_) | Fragment::BoundaryEnd(_)) => {}
                None => {}
            }
        }
        ensure_no_pending_streaming_root(context, "the end of the containing fragment")
    }

    /// Process an `<outlet />` directive.
    ///
    /// Matches children from the currently active route's `children` field
    /// against the request path, renders the matched child `<webui-route>`
    /// elements directly at this position (no wrapper element).
    fn process_outlet<'protocol>(
        &self,
        outlet: &webui_protocol::WebUiFragmentOutlet,
        context: &mut WebUIProcessContext<'protocol, '_, '_>,
    ) -> Result<()> {
        // Moved out so the matched child can render with the context pointing
        // at its grandchildren. The level is deliberately not put back, which
        // preserves the previous behavior exactly: a second `<outlet />` at
        // this level renders nothing. That is a latent bug tracked by #515, not
        // a property this function needs; fixing it belongs in its own change.
        let mut children = std::mem::take(&mut context.route_children);
        if children.is_empty() {
            return Ok(());
        }

        // Find the best matching child route
        let request_segments = route_matcher::split_request_path(context.request_path);
        let mut best: Option<(usize, route_matcher::RouteMatch)> = None;
        for (idx, child) in children.iter().enumerate() {
            if let Some(m) = route_matcher::match_route_indexed_with_segments(
                context.route_index,
                &child.path,
                &context.route_base,
                &request_segments,
                child.exact,
            ) {
                let is_better = best
                    .as_ref()
                    .is_none_or(|(_, prev)| m.specificity > prev.specificity);
                if is_better {
                    best = Some((idx, m));
                }
            }
        }

        let after_match = best.as_ref().map_or(0, |(idx, _)| idx + 1);
        if let Some((idx, ref rm)) = best {
            route_renderer::write_hidden_routes(context.writer, &children[..idx])?;
            let descended = descend_into(&mut children, idx);
            let Some(matched_child) = children.get(idx) else {
                return Ok(());
            };
            let comp = &matched_child.fragment_id;

            if !comp.is_empty() {
                let saved_route_base = (rm.consumed_segments > 0).then(|| {
                    let base = route_matcher::compute_route_base(
                        context.request_path,
                        rm.consumed_segments,
                    );
                    std::mem::replace(&mut context.route_base, Cow::Owned(base))
                });
                context.route_children = descended;

                // Emit matched <webui-route>
                context.writer.write("<webui-route")?;
                context.writer.write(" path=\"")?;
                context.writer.write(&matched_child.path)?;
                context.writer.write("\"")?;
                context.writer.write(" component=\"")?;
                context.writer.write(comp)?;
                context.writer.write("\"")?;
                if matched_child.exact {
                    context.writer.write(" exact")?;
                }
                route_renderer::write_route_navigation_attrs(context.writer, matched_child)?;
                // Emit data-ri for O(1) client-side element binding
                let ri = context.route_chain_index;
                context.route_chain_index += 1;
                context.writer.write(" data-ri=\"")?;
                write_usize(context.writer, ri)?;
                context.writer.write("\" active>")?;

                let allow_buffered_style_source =
                    outlet.streaming_style_source && matched_child.streaming_style_source;
                let saved_buffered_style_scope = context.buffered_style_source_scope;
                context.buffered_style_source_scope &= allow_buffered_style_source;

                if !Self::component_owns_css_tree(comp, context.protocol) {
                    self.emit_component_style_closure(comp, StyleClosureInstall::Routed, context)?;
                }
                if !matched_child.content_fragment_id.is_empty() {
                    self.process_fragment_target(
                        None,
                        &matched_child.content_fragment_id,
                        context,
                    )?;
                }

                context.writer.write("<")?;
                context.writer.write(comp)?;
                if let Some(p) = &context.plugin {
                    #[cfg(feature = "serde-json")]
                    plugin::dispatch_route_component_state(
                        p.as_ref(),
                        (context.state, context.root_json_value),
                        &context.materialized_route_state,
                        context.writer,
                    )?;
                    #[cfg(not(feature = "serde-json"))]
                    plugin::dispatch_route_component_state(
                        p.as_ref(),
                        context.state,
                        context.writer,
                    )?;
                }
                write_interaction_marker(comp, context)?;
                prepare_generated_streaming_root(comp, context)?;
                context.writer.write(">")?;

                self.process_component(
                    comp,
                    ComponentRenderTarget::UNRESOLVED,
                    ComponentHostOrigin::HandlerGenerated {
                        buffered_style_source: allow_buffered_style_source,
                    },
                    context,
                )?;

                context.buffered_style_source_scope = saved_buffered_style_scope;

                context.writer.write("</")?;
                context.writer.write(comp)?;
                context.writer.write(">")?;
                context.writer.write("</webui-route>")?;

                if let Some(saved) = saved_route_base {
                    context.route_base = saved;
                }
                // Restores the empty level the matched child was rendered
                // against, rather than the level this outlet matched. See the
                // note at the top of this function and #515.
                context.route_children = Cow::Borrowed(&[]);
            }
        }

        route_renderer::write_hidden_routes(context.writer, &children[after_match..])
    }

    /// Emit a `<script type="importmap">` tag that registers a component's
    /// CSS module under its specifier via a `data:text/css,…` URI.
    ///
    /// Requires Multiple Import Maps (Chrome 133+); each call emits an
    /// independent importmap that the browser merges at the document
    /// level. The per-render CSP nonce is applied when set (importmap
    /// scripts honor `script-src`).
    ///
    /// Example for `my-comp` with CSS `span{color:blue;}`:
    /// `<script type="importmap" nonce="..." data-webui-resource="my-comp">{"imports":{"my-comp":"data:text/css,span{color:blue;}"}}</script>`
    fn emit_css_module_importmap(
        &self,
        specifier: &str,
        css: &str,
        context: &mut WebUIProcessContext,
    ) -> Result<()> {
        let tag = crate::css_module::build_importmap_tag(specifier, css, context.nonce);
        context.writer.write(&tag)?;
        Ok(())
    }

    /// Install one compiler-ordered closure into the active CSS tree.
    fn emit_component_style_closure(
        &self,
        root: &str,
        install: StyleClosureInstall,
        context: &mut WebUIProcessContext,
    ) -> Result<()> {
        if context.protocol.style_closures.is_empty() {
            return Ok(());
        }
        let shadow_static_closure = if install != StyleClosureInstall::Static {
            match context.shadow_style_roots.last() {
                Some(shadow_root) => {
                    if !shadow_root.static_closure_emitted {
                        return Err(HandlerError::Invariant(
                            "routed styles reached a ShadowRoot before its static style hook"
                                .to_string(),
                        ));
                    }
                    let root_name = context
                        .component_index
                        .iter()
                        .find_map(|(name, index)| {
                            (*index == shadow_root.component_index).then_some(name.as_str())
                        })
                        .ok_or_else(|| {
                            HandlerError::Invariant(
                                "active Shadow style root lost its protocol index".to_string(),
                            )
                        })?;
                    Some(
                        context
                            .protocol
                            .style_closures
                            .get(root_name)
                            .ok_or_else(|| {
                                HandlerError::Invariant(format!(
                            "component style closure metadata is missing Shadow root `{root_name}`"
                        ))
                            })?,
                    )
                }
                None => None,
            }
        } else {
            None
        };
        let closure = context.protocol.style_closures.get(root).ok_or_else(|| {
            HandlerError::Invariant(format!(
                "component style closure metadata is missing root `{root}`"
            ))
        })?;
        let is_document_tree = context.shadow_style_roots.is_empty();
        let asset_base = context.state_inject.effective_asset_base(context.protocol);

        // A bundled build delivers merged chunks; otherwise every component
        // delivers its own stylesheet. Both walk the closure in the same order,
        // so the emitted cascade is identical either way. Bundling is a
        // build-wide decision, so the two never mix within one protocol.
        let unit_count = WebUIProtocol::style_closure_unit_count(closure);
        let mut emitted_resources = EmittedStyleUnits::new();

        for position in 0..unit_count {
            let unit = context
                .protocol
                .style_closure_unit(closure, &context.style_chunk_index, position)
                .ok_or_else(|| {
                    HandlerError::Invariant(format!(
                        "component style closure `{root}` references out-of-range unit {position}"
                    ))
                })?;
            let (name, chunk) = (unit.name, unit.chunk);
            if !emitted_resources.insert(name) {
                continue;
            }
            let resource = unit.resource.ok_or_else(|| match chunk {
                Some(index) => HandlerError::Invariant(format!(
                    "component style closure `{root}` references missing style chunk {index}"
                )),
                None => HandlerError::Invariant(format!(
                    "component style closure `{root}` references missing resource `{name}`"
                )),
            })?;
            if is_document_tree && !context.document_style_resources.insert(name.to_string()) {
                continue;
            }
            if let Some(static_closure) = shadow_static_closure {
                let resource_index = match chunk {
                    Some(index) => {
                        if static_closure.style_chunks.contains(&index) {
                            continue;
                        }
                        index
                    }
                    None => {
                        if static_closure.component_tags.iter().any(|tag| tag == name) {
                            continue;
                        }
                        context
                            .style_resource_index
                            .get(name)
                            .copied()
                            .ok_or_else(|| {
                                HandlerError::Invariant(format!(
                                "component style resource `{name}` is missing its protocol index"
                            ))
                            })?
                    }
                };
                let shadow_root = context.shadow_style_roots.last_mut().ok_or_else(|| {
                    HandlerError::Invariant(
                        "active Shadow style root disappeared during routed style delivery"
                            .to_string(),
                    )
                })?;
                if shadow_root.routed_resources.contains(&resource_index) {
                    continue;
                }
                shadow_root.routed_resources.push(resource_index);
            }

            match unit.strategy {
                webui_protocol::CssStrategy::Link => {
                    let base = asset_base.filter(|_| is_base_relative(resource));
                    if install == StyleClosureInstall::Lazy {
                        context.writer.write("<link rel=\"stylesheet\" href=\"")?;
                        if let Some(base) = base {
                            context.writer.write_escaped(base)?;
                        }
                        context.writer.write_escaped(resource)?;
                        context.writer.write("\" data-webui-resource=\"")?;
                        context.writer.write_escaped(name)?;
                        context
                            .writer
                            .write("\" data-webui-strategy=\"link\" data-webui-lazy-style>")?;
                    } else {
                        context
                            .writer
                            .write_component_style_link(base, resource, name)?;
                    }
                }
                strategy => {
                    context.writer.write("<style")?;
                    if let Some(nonce) = context.nonce {
                        context.writer.write(" nonce=\"")?;
                        context
                            .writer
                            .write(&crate::html_encode::encode_safe(nonce))?;
                        context.writer.write("\"")?;
                    }
                    context.writer.write(" data-webui-resource=\"")?;
                    context
                        .writer
                        .write(&crate::html_encode::encode_safe(name))?;
                    context
                        .writer
                        .write(if strategy == webui_protocol::CssStrategy::Module {
                            "\" data-webui-strategy=\"module"
                        } else {
                            "\" data-webui-strategy=\"style"
                        })?;
                    let needs_escape = context.style_resources_requiring_escape.contains(name);
                    if install == StyleClosureInstall::Lazy {
                        context.writer.write("\" data-webui-lazy-style=\"")?;
                    }
                    let emit_ws_style = if strategy == webui_protocol::CssStrategy::Style
                        && !needs_escape
                    {
                        if let Some(streaming) = context.streaming.as_deref_mut() {
                            install == StyleClosureInstall::Static
                                && !is_document_tree
                                && streaming.record_inline_style_source(
                                    name,
                                    context.style_resource_index,
                                    context.inline_style_source_ineligible,
                                )
                        } else {
                            if install != StyleClosureInstall::Lazy
                                && context.plugin.is_some()
                                && ((is_document_tree && install == StyleClosureInstall::Static)
                                    || context.buffered_style_source_scope)
                            {
                                context.record_buffered_inline_style_source(name);
                            }
                            false
                        }
                    } else {
                        false
                    };
                    if emit_ws_style {
                        context.writer.write("\" data-ws-style>")?;
                    } else {
                        context.writer.write("\">")?;
                    }
                    if needs_escape {
                        crate::html_encode::write_style_text(context.writer, resource)?;
                    } else {
                        context.writer.write(resource)?;
                    }
                    context.writer.write("</style>")?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn ensure_request_route_chain(context: &mut WebUIProcessContext) {
        if context.route_chain.is_none() {
            #[cfg(feature = "shards")]
            let plan = crate::route_handler::collect_route_chain_plan_with_resident(
                context.protocol,
                context.entry_id,
                context.request_path,
                context.route_index,
                context.render_fragments.resident(),
            );
            #[cfg(not(feature = "shards"))]
            let plan = crate::route_handler::collect_route_chain_plan(
                context.protocol,
                context.entry_id,
                context.request_path,
                context.route_index,
            );
            context.route_document_style_targets = plan.document_style_targets;
            context.route_chain = Some(plan.entries);
        }
    }

    fn emit_active_route_styles(
        &self,
        preloaded: &mut Vec<u32>,
        context: &mut WebUIProcessContext,
    ) -> Result<()> {
        Self::ensure_request_route_chain(context);
        let Some(chain) = context.route_chain.take() else {
            return Err(route_style_plan_missing_error());
        };
        let document_targets = std::mem::take(&mut context.route_document_style_targets);
        if chain.len() != document_targets.len() {
            let error = route_style_plan_length_error(chain.len(), document_targets.len());
            context.route_document_style_targets = document_targets;
            context.route_chain = Some(chain);
            return Err(error);
        }

        let result = (|| {
            for (entry, targets_document) in chain.iter().zip(&document_targets) {
                if *targets_document {
                    self.emit_component_style_closure(
                        &entry.component,
                        StyleClosureInstall::Static,
                        context,
                    )?;
                    continue;
                }

                if !route_handler::css_strategy_mask_has(
                    context.css_strategy_mask,
                    webui_protocol::CssStrategy::Link,
                ) {
                    continue;
                }
                self.emit_component_style_preloads(&entry.component, preloaded, context)?;
            }
            Ok(())
        })();

        context.route_document_style_targets = document_targets;
        context.route_chain = Some(chain);
        result
    }

    fn emit_component_style_preloads(
        &self,
        root: &str,
        preloaded: &mut Vec<u32>,
        context: &mut WebUIProcessContext,
    ) -> Result<()> {
        let Some(closure) = context.protocol.style_closures.get(root) else {
            return Ok(());
        };
        // A chunk shared by several tree-local roots needs one preload.
        let unit_count = WebUIProtocol::style_closure_unit_count(closure);
        let asset_base = context.state_inject.effective_asset_base(context.protocol);
        for position in 0..unit_count {
            let Some(unit) =
                context
                    .protocol
                    .style_closure_unit(closure, &context.style_chunk_index, position)
            else {
                continue;
            };
            if unit.strategy != webui_protocol::CssStrategy::Link {
                continue;
            }
            let Some(href) = unit.resource else {
                continue;
            };
            let name = unit.name;
            if context.document_style_resources.contains(name) {
                continue;
            }
            let Some(&resource_index) = context.style_resource_index.get(name) else {
                continue;
            };
            if preloaded.contains(&resource_index) {
                continue;
            }
            context
                .writer
                .write("<link rel=\"preload\" as=\"style\" href=\"")?;
            write_asset_href(context.writer, asset_base, href)?;
            context.writer.write("\">")?;
            preloaded.push(resource_index);
        }
        Ok(())
    }

    fn emit_reachable_shadow_preloads(
        &self,
        preloaded: &mut Vec<u32>,
        context: &mut WebUIProcessContext,
    ) -> Result<()> {
        if !route_handler::css_strategy_mask_has(
            context.css_strategy_mask,
            webui_protocol::CssStrategy::Link,
        ) {
            return Ok(());
        }
        let reachable = match context.reachable_components.take() {
            Some(components) => components,
            None => Self::request_reachable_components(context)?,
        };
        let result = (|| {
            for component in &reachable {
                if context.protocol.component_uses_shadow_dom(component) {
                    self.emit_component_style_preloads(component, preloaded, context)?;
                }
            }
            Ok(())
        })();
        context.reachable_components = Some(reachable);
        result
    }

    fn request_reachable_components(context: &WebUIProcessContext) -> Result<Vec<String>> {
        let Some(index) = context.render_fragments.protocol.lazy_index() else {
            #[cfg(feature = "shards")]
            return Ok(route_handler::collect_reachable_with_lazy_and_resident(
                context.protocol,
                (context.entry_id, context.request_path),
                context.route_index,
                None,
                context.render_fragments.resident(),
            ));
            #[cfg(not(feature = "shards"))]
            return Ok(
                route_handler::collect_reachable_component_order_for_request(
                    context.protocol,
                    context.entry_id,
                    context.request_path,
                    context.route_index,
                ),
            );
        };
        let active = lazy::select(lazy::SelectionInput {
            protocol: context.protocol,
            render: &context.render_fragments,
            index,
            state: context.state,
            entry: context.entry_id,
            request_path: context.request_path,
            routes: context.route_index,
        })?;
        #[cfg(feature = "shards")]
        return Ok(route_handler::collect_reachable_with_lazy_and_resident(
            context.protocol,
            (context.entry_id, context.request_path),
            context.route_index,
            Some(&active),
            context.render_fragments.resident(),
        ));
        #[cfg(not(feature = "shards"))]
        Ok(route_handler::collect_reachable_with_lazy(
            context.protocol,
            context.entry_id,
            context.request_path,
            context.route_index,
            Some(&active),
        ))
    }

    fn process_shadow_style_signal(
        &self,
        root: &str,
        context: &mut WebUIProcessContext,
    ) -> Result<()> {
        if !context.prepared_shadow_styles.is_empty()
            && ((context.streaming.is_none() && context.nonce.is_none())
                || (context.state_inject.asset_base.is_none()
                    && route_handler::css_strategy_mask_has(
                        context.css_strategy_mask,
                        webui_protocol::CssStrategy::Link,
                    )))
        {
            if let Some(active) = context.shadow_style_roots.last_mut() {
                if let Some(style) = context
                    .prepared_shadow_styles
                    .get(usize::from(active.prepared_style_slot))
                {
                    let can_use_prepared = match style.strategy {
                        webui_protocol::CssStrategy::Link => {
                            context.state_inject.asset_base.is_none()
                        }
                        webui_protocol::CssStrategy::Style => {
                            context.streaming.is_none() && context.nonce.is_none()
                        }
                        webui_protocol::CssStrategy::Module => false,
                    };
                    // This is the prepared style for the active CSS tree, not
                    // necessarily for the fragment containing this signal.
                    if can_use_prepared && root == style.tag.as_ref() {
                        if style.strategy == webui_protocol::CssStrategy::Style
                            && context.buffered_style_source_scope
                            && style.inline_source_eligible
                            && !route_handler::has_component(
                                &context.buffered_inline_style_sources,
                                style.style_resource_index,
                            )
                        {
                            route_handler::set_component(
                                &mut context.buffered_inline_style_sources,
                                style.style_resource_index,
                            );
                        }
                        context.writer.write(style.style_html())?;
                        active.static_closure_emitted = true;
                        return Ok(());
                    }
                }
            }
        }

        let Some(root_index) = context.component_index.get(root).copied() else {
            return Err(HandlerError::Invariant(format!(
                "Shadow style hook `{root}` references an unknown component"
            )));
        };
        if context
            .shadow_style_roots
            .last()
            .map(|shadow_root| shadow_root.component_index)
            != Some(root_index)
        {
            return Err(HandlerError::Invariant(format!(
                "Shadow style hook `{root}` does not match the active component root"
            )));
        }
        self.emit_component_style_closure(root, StyleClosureInstall::Static, context)?;
        let shadow_root = context.shadow_style_roots.last_mut().ok_or_else(|| {
            HandlerError::Invariant(
                "active Shadow style root disappeared after its static style hook".to_string(),
            )
        })?;
        shadow_root.static_closure_emitted = true;
        Ok(())
    }

    /// Emit a component's CSS module importmap on its first render
    /// (deduped by `rendered_components`) into the component's light DOM,
    /// so the browser registers it under the component's specifier
    /// before the shadow root template is parsed. See
    /// [`Self::emit_css_module_importmap`] for the emitted shape.
    ///
    /// Only components rendered on the current route get inline definitions;
    /// navigation responses carry later definitions in `componentStyles`.
    fn emit_css_module(&self, fragment_id: &str, context: &mut WebUIProcessContext) -> Result<()> {
        if !route_handler::css_strategy_mask_has(
            context.css_strategy_mask,
            webui_protocol::CssStrategy::Module,
        ) {
            return Ok(());
        }
        let metadata_already_streamed = context.streaming.as_ref().is_some_and(|streaming| {
            streaming_template_already_sent(streaming, context.component_index, fragment_id)
        });
        if !metadata_already_streamed && !context.rendered_components.contains(fragment_id) {
            if let Some(css) = context
                .protocol
                .components
                .get(fragment_id)
                .filter(|c| {
                    context.protocol.component_data_css_strategy(c)
                        == webui_protocol::CssStrategy::Module
                })
                .map(|c| c.css.as_str())
                .filter(|s| !s.is_empty())
            {
                self.emit_css_module_importmap(fragment_id, css, context)?;
            }
        }
        Ok(())
    }

    /// Process a route fragment — renders `<webui-route>` with matched/hidden state.
    fn process_route<'protocol>(
        &self,
        route_frag: &'protocol webui_protocol::WebUiFragmentRoute,
        matched: Option<&route_matcher::RouteMatch>,
        context: &mut WebUIProcessContext<'protocol, '_, '_>,
    ) -> Result<()> {
        context.writer.write("<webui-route")?;
        context.writer.write(" path=\"")?;
        context.writer.write(&route_frag.path)?;
        context.writer.write("\"")?;
        if !route_frag.fragment_id.is_empty() {
            context.writer.write(" component=\"")?;
            context.writer.write(&route_frag.fragment_id)?;
            context.writer.write("\"")?;
        }
        if route_frag.exact {
            context.writer.write(" exact")?;
        }
        route_renderer::write_route_navigation_attrs(context.writer, route_frag)?;

        if let Some(rm) = matched {
            // Emit data-ri for O(1) client-side element binding
            let ri = context.route_chain_index;
            context.route_chain_index += 1;
            context.writer.write(" data-ri=\"")?;
            write_usize(context.writer, ri)?;
            context.writer.write("\" active>")?;

            let saved_route_base = std::mem::replace(
                &mut context.route_base,
                Cow::Owned(route_matcher::compute_route_base(
                    context.request_path,
                    rm.consumed_segments,
                )),
            );
            let saved_route_children = std::mem::replace(
                &mut context.route_children,
                Cow::Borrowed(&route_frag.children),
            );

            let saved_buffered_style_scope = context.buffered_style_source_scope;
            context.buffered_style_source_scope &= route_frag.streaming_style_source;

            if !route_frag.content_fragment_id.is_empty() {
                self.process_fragment_target(None, &route_frag.content_fragment_id, context)?;
            }

            if !route_frag.fragment_id.is_empty() {
                if !Self::component_owns_css_tree(&route_frag.fragment_id, context.protocol) {
                    self.emit_component_style_closure(
                        &route_frag.fragment_id,
                        StyleClosureInstall::Routed,
                        context,
                    )?;
                }
                context.writer.write("<")?;
                context.writer.write(&route_frag.fragment_id)?;
                if let Some(p) = &context.plugin {
                    #[cfg(feature = "serde-json")]
                    plugin::dispatch_route_component_state(
                        p.as_ref(),
                        (context.state, context.root_json_value),
                        &context.materialized_route_state,
                        context.writer,
                    )?;
                    #[cfg(not(feature = "serde-json"))]
                    plugin::dispatch_route_component_state(
                        p.as_ref(),
                        context.state,
                        context.writer,
                    )?;
                }
                write_interaction_marker(&route_frag.fragment_id, context)?;
                prepare_generated_streaming_root(&route_frag.fragment_id, context)?;
                context.writer.write(">")?;

                self.process_component(
                    &route_frag.fragment_id,
                    ComponentRenderTarget::UNRESOLVED,
                    ComponentHostOrigin::HandlerGenerated {
                        buffered_style_source: route_frag.streaming_style_source,
                    },
                    context,
                )?;

                context.writer.write("</")?;
                context.writer.write(&route_frag.fragment_id)?;
                context.writer.write(">")?;
            }
            context.buffered_style_source_scope = saved_buffered_style_scope;
            context.route_base = saved_route_base;
            context.route_children = saved_route_children;
        } else {
            context.writer.write(" style=\"display:none\">")?;
        }

        context.writer.write("</webui-route>")?;
        Ok(())
    }

    /// Process a component fragment.
    fn process_component(
        &self,
        fragment_id: &str,
        target: ComponentRenderTarget,
        origin: ComponentHostOrigin,
        context: &mut WebUIProcessContext,
    ) -> Result<()> {
        if context.streaming.is_some() {
            consume_streaming_component_root(fragment_id, origin, context)?;
            // Capture only after root parity succeeds, so malformed protocols
            // cannot contribute unmarked hosts to a checkpoint.
            record_checkpoint_tag(context, fragment_id);

            // This renderer never starts a boundary. Only an opaque host
            // inside an active Style boundary can change source eligibility.
            if !origin.allows_inline_style_sources()
                && route_handler::css_strategy_mask_has(
                    context.css_strategy_mask,
                    webui_protocol::CssStrategy::Style,
                )
                && context
                    .streaming
                    .as_deref_mut()
                    .is_some_and(|streaming| streaming.suppress_active_inline_style_sources())
            {
                let result = self.render_component_body(fragment_id, target, context);
                if let Some(streaming) = context.streaming.as_deref_mut() {
                    streaming.restore_style_source_scope(true);
                }
                return result;
            }
        } else if !origin.allows_buffered_inline_style_sources()
            && route_handler::css_strategy_mask_has(
                context.css_strategy_mask,
                webui_protocol::CssStrategy::Style,
            )
            && context.buffered_style_source_scope
        {
            context.buffered_style_source_scope = false;
            let result = self.render_component_body(fragment_id, target, context);
            context.buffered_style_source_scope = true;
            return result;
        }
        self.render_component_body(fragment_id, target, context)
    }

    fn render_component_body(
        &self,
        fragment_id: &str,
        target: ComponentRenderTarget,
        context: &mut WebUIProcessContext,
    ) -> Result<()> {
        // Emit the component's CSS module importmap into its light DOM and track
        // the component as rendered on first encounter only. Repeated instances
        // of the first 128 indexed components short-circuit in one bit test,
        // avoiding a SipHash `HashSet<String>` probe per component render.
        let fast_already_rendered = target.component_bit_index().is_some_and(|bit_idx| {
            let word = bit_idx / 64;
            let bit = 1u64 << (bit_idx % 64);
            let seen = (context.rendered_component_bits[word] & bit) != 0;
            context.rendered_component_bits[word] |= bit;
            seen
        });
        if !fast_already_rendered && !context.rendered_components.contains(fragment_id) {
            self.emit_css_module(fragment_id, context)?;
            context.rendered_components.insert(fragment_id.to_string());
        }

        let owns_css_tree = if let Some(style) = context
            .prepared_shadow_styles
            .get(usize::from(target.shadow_style_slot))
        {
            if let Some(body) = style.static_link_body() {
                if context.state_inject.asset_base.is_none()
                    && context.plugin_hooks & PLUGIN_HOOK_SCOPE == 0
                {
                    context.component_attrs.clear();
                    context.component_borrowed_attrs.clear();
                    context.collecting_component_attrs = false;
                    return context.writer.write(body);
                }
            }
            context.shadow_style_roots.push(ShadowStyleRoot::new(
                style.component_index,
                target.shadow_style_slot,
            ));
            true
        } else if target.css_tree_known() {
            if target.owns_css_tree() {
                Self::push_shadow_style_root(fragment_id, context)?;
                true
            } else {
                false
            }
        } else if Self::component_owns_css_tree(fragment_id, context.protocol) {
            Self::push_shadow_style_root(fragment_id, context)?;
            true
        } else {
            false
        };

        // Save parent scope. `mem::take` leaves an alloc-free empty map behind.
        let saved_local_vars = std::mem::take(&mut context.local_vars);
        let saved_local_borrowed_vars = std::mem::take(&mut context.local_borrowed_vars);
        // The component's accumulated attrs become its local vars; the next
        // sibling accumulates into a recycled (capacity-preserving) map from the
        // request-local pool instead of a freshly allocated `HashMap`.
        let saved_component_attrs = std::mem::replace(
            &mut context.component_attrs,
            take_scope_map(&mut context.scope_pool),
        );
        let saved_component_borrowed_attrs = std::mem::replace(
            &mut context.component_borrowed_attrs,
            take_borrowed_scope(&mut context.borrowed_scope_pool),
        );
        context.local_vars = saved_component_attrs;
        context.local_borrowed_vars = saved_component_borrowed_attrs;
        context.collecting_component_attrs = false;
        let saved_loop_scope = context.visible_loop_scope;
        context.visible_loop_scope = VisibleLoopScope {
            start: context.loop_vars.len(),
            end: context.loop_vars.len(),
        };

        if (context.plugin_hooks & PLUGIN_HOOK_SCOPE) != 0 {
            if let Some(p) = &mut context.plugin {
                p.push_scope();
            }
        }

        #[cfg(feature = "serde-json")]
        let render_result = if let Some(hook) = self.aot_streaming_hook {
            if let Some(res) = Self::try_render_streaming_component_aot(hook, fragment_id, context)
            {
                res
            } else {
                self.process_fragment_target(target.fragment(), fragment_id, context)
            }
        } else {
            self.process_fragment_target(target.fragment(), fragment_id, context)
        };
        #[cfg(not(feature = "serde-json"))]
        let render_result = self.process_fragment_target(target.fragment(), fragment_id, context);
        context.visible_loop_scope = saved_loop_scope;

        if owns_css_tree {
            Self::pop_shadow_style_root(fragment_id, context)?;
        }
        render_result?;

        if (context.plugin_hooks & PLUGIN_HOOK_SCOPE) != 0 {
            if let Some(p) = &mut context.plugin {
                p.pop_scope();
            }
        }

        // Restore parent scope, recycling this component's local map (its
        // accumulated attrs) back into the pool so a sibling reuses its capacity.
        let used_locals = std::mem::replace(&mut context.local_vars, saved_local_vars);
        recycle_scope_map(&mut context.scope_pool, used_locals);
        let used_borrowed_locals =
            std::mem::replace(&mut context.local_borrowed_vars, saved_local_borrowed_vars);
        recycle_borrowed_scope(&mut context.borrowed_scope_pool, used_borrowed_locals);
        // The attr accumulator (pulled from the pool above) is cleared for the
        // next sibling while retaining its bucket capacity.
        context.component_attrs.clear();
        context.component_borrowed_attrs.clear();

        Ok(())
    }

    #[cfg(feature = "serde-json")]
    fn try_render_streaming_component_aot(
        hook: aot_runtime::AotStreamingComponentHook,
        fragment_id: &str,
        context: &mut WebUIProcessContext<'_, '_, '_>,
    ) -> Option<Result<()>> {
        let streaming = context.streaming.as_deref()?;
        // Protocols with more than `AOT_STREAMING_INVENTORY_CAPACITY` components
        // or style resources intentionally fall back to the runtime streaming
        // renderer so stack-allocated inventory bitsets never truncate.
        if context.component_index.len() > aot_runtime::AOT_STREAMING_INVENTORY_CAPACITY
            || context.style_resource_index.len() > aot_runtime::AOT_STREAMING_INVENTORY_CAPACITY
        {
            return None;
        }
        let mut ws_buf = [0u8; 48];
        let streaming_root_attr = Self::format_streaming_root_attr(
            streaming.has_active_boundary(),
            streaming.current_span_id(),
            &mut ws_buf,
        );
        let style_source_allowed = (streaming.has_active_boundary()
            || streaming.current_span_id().is_some())
            && streaming.style_source_scope();
        let mut rendered_bits = [0u64; aot_runtime::AOT_STREAMING_INVENTORY_WORDS];
        let mut inline_style_bits = [0u64; aot_runtime::AOT_STREAMING_INVENTORY_WORDS];
        let mut call = aot_runtime::AotStreamingCall {
            root: context.state,
            request_path: context.request_path,
            nonce: context.nonce,
            state_inject: aot_runtime::AotStateInject {
                head_end: context.state_inject.head_end,
                body_start: context.state_inject.body_start,
                body_end: context.state_inject.body_end,
                asset_base: context.state_inject.asset_base,
            },
            buffered_style_source_scope: style_source_allowed,
            streaming_root_attr,
            props: aot_runtime::AotStreamingProps {
                owned: &context.local_vars,
                borrowed: &context.local_borrowed_vars,
            },
            rendered_bits: &mut rendered_bits,
            inline_style_bits: &mut inline_style_bits,
        };
        let res = hook(fragment_id, &mut call, context.writer)?;
        if res.is_ok() {
            Self::sync_aot_streaming_bits(context, &rendered_bits, &inline_style_bits);
        }
        Some(res)
    }

    #[cfg(feature = "serde-json")]
    fn format_streaming_root_attr(
        has_active_boundary: bool,
        current_span: Option<u32>,
        buf: &mut [u8; 48],
    ) -> Option<&str> {
        if !has_active_boundary && current_span.is_none() {
            return None;
        }
        if has_active_boundary {
            if let Some(span_id) = current_span {
                let prefix = b" data-ws data-ws-enclosing=\"";
                let mut digits_buf = [0u8; 20];
                let digits = webui_state::format_u64_bytes(u64::from(span_id), &mut digits_buf);
                let total = prefix.len() + digits.len() + 1;
                if total <= buf.len() {
                    buf[..prefix.len()].copy_from_slice(prefix);
                    buf[prefix.len()..prefix.len() + digits.len()].copy_from_slice(digits);
                    buf[prefix.len() + digits.len()] = b'"';
                    return std::str::from_utf8(&buf[..total]).ok();
                }
            }
        }
        Some(" data-ws")
    }

    #[cfg(feature = "serde-json")]
    fn sync_aot_streaming_bits(
        context: &mut WebUIProcessContext<'_, '_, '_>,
        rendered_bits: &[u64; aot_runtime::AOT_STREAMING_INVENTORY_WORDS],
        inline_style_bits: &[u64; aot_runtime::AOT_STREAMING_INVENTORY_WORDS],
    ) {
        for (word_idx, &word) in rendered_bits.iter().enumerate() {
            let mut rem = word;
            while rem != 0 {
                let bit = rem.trailing_zeros();
                rem &= rem - 1;
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "word_idx < 4 so bit index < 256"
                )]
                let comp_idx = (word_idx as u32) * 64 + bit;
                if word_idx < context.rendered_component_bits.len() {
                    context.rendered_component_bits[word_idx] |= 1u64 << bit;
                }
                if let Some(name) = context
                    .streaming
                    .as_deref()
                    .and_then(|s| s.component_name(comp_idx))
                {
                    if !context.rendered_components.contains(name) {
                        context.rendered_components.insert(name.to_owned());
                    }
                }
                streaming::record_checkpoint_tag_index(context, comp_idx);
            }
        }
        let ineligible = context.inline_style_source_ineligible;
        if let Some(streaming) = context.streaming.as_deref_mut() {
            for (word_idx, &word) in inline_style_bits.iter().enumerate() {
                let mut rem = word;
                while rem != 0 {
                    let bit = rem.trailing_zeros();
                    rem &= rem - 1;
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "word_idx < 4 so bit index < 256"
                    )]
                    let style_idx = (word_idx as u32) * 64 + bit;
                    streaming.record_inline_style_source_index(style_idx, ineligible);
                }
            }
        }
    }

    #[inline]
    pub(crate) fn component_owns_css_tree(component: &str, protocol: &WebUIProtocol) -> bool {
        !protocol.style_closures.is_empty()
            && protocol
                .components
                .get(component)
                .is_some_and(|data| data.uses_shadow_dom)
    }

    pub(crate) fn push_shadow_style_root(
        component: &str,
        context: &mut WebUIProcessContext,
    ) -> Result<()> {
        let styles = context.prepared_shadow_styles;
        let mut root_index = None;
        if !styles.is_empty() {
            root_index = context.component_index.get(component).copied();
        }
        let prepared_style_slot = root_index
            .and_then(|index| prepared_shadow_style_slot(styles, index))
            .unwrap_or(NO_PREPARED_SHADOW_STYLE);
        // A prepared tag already proves that this root has a valid closure.
        if prepared_style_slot == NO_PREPARED_SHADOW_STYLE
            && !context.protocol.style_closures.contains_key(component)
        {
            return Err(HandlerError::Invariant(format!(
                "component style closure metadata is missing Shadow root `{component}`"
            )));
        }
        let root_index = root_index
            .or_else(|| context.component_index.get(component).copied())
            .ok_or_else(|| {
                HandlerError::Invariant(format!(
                    "Shadow component `{component}` is missing its protocol index"
                ))
            })?;
        context
            .shadow_style_roots
            .push(ShadowStyleRoot::new(root_index, prepared_style_slot));
        Ok(())
    }

    pub(crate) fn pop_shadow_style_root(
        component: &str,
        context: &mut WebUIProcessContext,
    ) -> Result<()> {
        context.shadow_style_roots.pop().ok_or_else(|| {
            HandlerError::Invariant(format!(
                "Shadow component `{component}` lost its active style root"
            ))
        })?;
        if context.render_fragments.has_virtual_repeats() {
            context
                .virtual_ssr
                .trim_shadow_stack(context.shadow_style_roots.len());
        }
        Ok(())
    }

    /// Resolve a dotted path into owned state for values retained by the context.
    fn resolve_value_owned(
        &self,
        path: &str,
        context: &WebUIProcessContext<'_, '_, '_>,
    ) -> Option<OwnedValue> {
        resolve_value_from_sources(
            path,
            &context.loop_vars,
            context.visible_loop_scope,
            LocalValueSources {
                owned: &context.local_vars,
                borrowed: &context.local_borrowed_vars,
            },
            context.state,
        )
        .map(StateRef::to_owned_value)
    }

    /// Evaluate a condition expression against the current context.
    ///
    /// Uses a resolver closure that checks local variables first, then falls
    /// back to global state — avoiding a full clone of the state tree.
    /// Missing identifier operands are falsy before logical operators are applied.
    /// Missing predicate values make the complete condition false.
    fn evaluate_condition(
        &self,
        condition: &webui_protocol::ConditionExpr,
        context: &WebUIProcessContext,
    ) -> Result<bool> {
        let loop_vars = &context.loop_vars;
        let visible_loop_scope = context.visible_loop_scope;
        let local_values = LocalValueSources {
            owned: &context.local_vars,
            borrowed: &context.local_borrowed_vars,
        };
        let state = context.state;
        match evaluate_with_state_resolver(condition, |path| {
            resolve_value_from_sources(path, loop_vars, visible_loop_scope, local_values, state)
        }) {
            Ok(result) => Ok(result),
            Err(ExpressionError::MissingValue(_)) => Ok(false),
            Err(e) => Err(HandlerError::Evaluation(e.to_string())),
        }
    }

    /// Process a for loop fragment.
    ///
    /// Creates a new context for each iteration that includes the current loop item.
    /// This allows nested templates to access both the loop variable and any parent context.
    /// Example: `for item in items` makes "item" available in the loop body.
    fn process_for_loop<'protocol, 'state>(
        &self,
        for_loop: &'protocol webui_protocol::WebUIFragmentFor,
        target: Option<usize>,
        context: &mut WebUIProcessContext<'protocol, 'state, '_>,
    ) -> Result<()> {
        if let Some(vcfg) = for_loop.virtual_config.as_deref() {
            return self.process_virtual_for_loop(
                virtual_ssr::VirtualForSpec {
                    for_loop,
                    config: vcfg,
                    target,
                },
                context,
            );
        }
        if let Some(items) = resolve_borrowed_collection(
            &for_loop.collection,
            &context.loop_vars,
            context.visible_loop_scope,
            LocalValueSources {
                owned: &context.local_vars,
                borrowed: &context.local_borrowed_vars,
            },
            context.state,
        ) {
            return self.process_borrowed_for_loop(for_loop, target, items, context);
        }
        self.process_owned_for_loop(for_loop, target, context)
    }

    fn process_borrowed_for_loop<'protocol, 'state>(
        &self,
        for_loop: &'protocol webui_protocol::WebUIFragmentFor,
        target: Option<usize>,
        items: StateArrayRef<'state>,
        context: &mut WebUIProcessContext<'protocol, 'state, '_>,
    ) -> Result<()> {
        if let Some(plugin) = &mut context.plugin {
            plugin.on_for_start(&for_loop.fragment_id, context.writer)?;
        }

        let item_name = for_loop.item.as_str();
        let saved_value = context.local_vars.remove(item_name);
        let saved_borrowed_value = context.local_borrowed_vars.remove(item_name);
        let saved_scope = context.visible_loop_scope;
        #[cfg(feature = "serde-json")]
        let handled_json_slice = if let Some(slice) = items.as_json_slice() {
            for (index, item) in slice.iter().enumerate() {
                self.run_borrowed_loop_iteration(
                    for_loop,
                    target,
                    (
                        index,
                        item_name,
                        StateRef::from_json_value(item),
                        saved_scope,
                    ),
                    context,
                )?;
            }
            true
        } else {
            false
        };
        #[cfg(not(feature = "serde-json"))]
        let handled_json_slice = false;
        if !handled_json_slice {
            for (index, item) in items.iter().enumerate() {
                self.run_borrowed_loop_iteration(
                    for_loop,
                    target,
                    (index, item_name, item, saved_scope),
                    context,
                )?;
            }
        }
        if let Some(value) = saved_value {
            context.local_vars.insert(item_name.to_string(), value);
        }
        if let Some(value) = saved_borrowed_value {
            context.local_borrowed_vars.insert(item_name, value);
        }

        if let Some(plugin) = &mut context.plugin {
            plugin.on_for_end(&for_loop.fragment_id, context.writer)?;
        }
        Ok(())
    }

    #[inline]
    fn run_borrowed_loop_iteration<'protocol, 'state>(
        &self,
        for_loop: &'protocol webui_protocol::WebUIFragmentFor,
        target: Option<usize>,
        iter_state: (usize, &'protocol str, StateRef<'state>, VisibleLoopScope),
        context: &mut WebUIProcessContext<'protocol, 'state, '_>,
    ) -> Result<()> {
        let (index, item_name, item, saved_scope) = iter_state;
        let has_scope_hook = (context.plugin_hooks & PLUGIN_HOOK_SCOPE) != 0;
        if let Some(plugin) = &mut context.plugin {
            plugin.on_repeat_item_start(index, context.writer)?;
            if has_scope_hook {
                plugin.push_scope();
            }
        }

        context.loop_vars.push(LoopBinding {
            name: item_name,
            value: item,
        });
        context.visible_loop_scope.end = context.loop_vars.len();
        self.process_fragment_target(target, &for_loop.fragment_id, context)?;
        context.loop_vars.pop();
        context.visible_loop_scope = saved_scope;

        if (context.plugin_hooks & (PLUGIN_HOOK_SCOPE | PLUGIN_HOOK_REPEAT_ITEM_END)) != 0 {
            if let Some(plugin) = &mut context.plugin {
                if has_scope_hook {
                    plugin.pop_scope();
                }
                if (context.plugin_hooks & PLUGIN_HOOK_REPEAT_ITEM_END) != 0 {
                    plugin.on_repeat_item_end(index, context.writer)?;
                }
            }
        }
        Ok(())
    }

    fn process_owned_for_loop<'protocol, 'state>(
        &self,
        for_loop: &'protocol webui_protocol::WebUIFragmentFor,
        target: Option<usize>,
        context: &mut WebUIProcessContext<'protocol, 'state, '_>,
    ) -> Result<()> {
        let collection_name = &for_loop.collection;

        // If the collection is missing, treat it as empty (0 iterations) — matches NodeJS behavior.
        // Hydration comments are always emitted regardless of collection presence.
        let items = match self.resolve_value_owned(collection_name, context) {
            Some(OwnedValue::Array(arr)) => arr,
            Some(_) => {
                return Err(HandlerError::TypeError(format!(
                    "Collection '{}' is not an array",
                    collection_name
                )))
            }
            None => Vec::new(),
        };

        if let Some(p) = &mut context.plugin {
            p.on_for_start(&for_loop.fragment_id, context.writer)?;
        }

        // Hot-loop optimisation: the loop variable name is `String`-keyed
        // in `local_vars`. The naive impl re-inserts (and so re-allocates
        // the key) on every iteration — a 1000-item loop pays 2000 String
        // clones for the key alone. Instead, we save the outer-scope
        // value (if any) ONCE before the loop, install the key ONCE with
        // an empty placeholder, then overwrite the value in-place each
        // iteration via `get_mut`. Restoration at the end happens once.
        let item_name = for_loop.item.as_str();
        let saved_value = context.local_vars.remove(item_name);
        let saved_borrowed_value = context.local_borrowed_vars.remove(item_name);
        // Pre-insert the key so per-iteration `get_mut` is infallible.
        // Cost: at most one `String::from(item_name)` for the lifetime
        // of the loop, regardless of iteration count.
        if !items.is_empty() {
            context
                .local_vars
                .insert(item_name.to_string(), ScopeEntry::Present(OwnedValue::Null));
        }
        for (i, item) in items.into_iter().enumerate() {
            if let Some(p) = &mut context.plugin {
                p.on_repeat_item_start(i, context.writer)?;
                p.push_scope();
            }

            // O(1) value swap; no key allocation.
            if let Some(slot) = context.local_vars.get_mut(item_name) {
                *slot = ScopeEntry::Present(item);
            }
            self.process_fragment_target(target, &for_loop.fragment_id, context)?;

            if let Some(p) = &mut context.plugin {
                p.pop_scope();
                p.on_repeat_item_end(i, context.writer)?;
            }
        }
        // Restore outer scope (or remove the placeholder we installed).
        match saved_value {
            Some(value) => {
                context.local_vars.insert(item_name.to_string(), value);
            }
            None => {
                context.local_vars.remove(item_name);
            }
        }
        if let Some(value) = saved_borrowed_value {
            context.local_borrowed_vars.insert(item_name, value);
        }

        if let Some(p) = &mut context.plugin {
            p.on_for_end(&for_loop.fragment_id, context.writer)?;
        }

        Ok(())
    }

    /// Process a signal fragment.
    ///
    /// Looks up the value in the context first (for local variables), then in the global state.
    /// This prioritization allows local variables (like loop items) to override global state.
    /// If the value is not found in either scope, an empty string is returned.
    #[inline]
    fn process_signal<'data>(
        &self,
        signal: &'data webui_protocol::WebUIFragmentSignal,
        context: &mut WebUIProcessContext<'data, '_, '_>,
    ) -> Result<()> {
        if signal.raw {
            self.process_raw_signal(signal, context)
        } else {
            self.process_state_signal(signal, false, context)
        }
    }

    #[inline(never)]
    fn process_raw_signal<'data>(
        &self,
        signal: &'data webui_protocol::WebUIFragmentSignal,
        context: &mut WebUIProcessContext<'data, '_, '_>,
    ) -> Result<()> {
        let Some(structural_value) = structural_signal_value(signal) else {
            return self.process_state_signal(signal, !signal.raw_text_context, context);
        };

        if let Some(root) = structural_value.strip_prefix("shadow_styles:") {
            // A Light descendant may contribute virtual CSS to this root.
            if context.render_fragments.has_virtual_repeats() {
                context.virtual_ssr.push_shadow_root();
            }
            return self.process_shadow_style_signal(root, context);
        }

        if structural_value == "shadow_virtual_styles" {
            if let Some((has_virtual, rules)) = context.virtual_ssr.pop_shadow_root_styles() {
                if has_virtual || !rules.is_empty() {
                    return virtual_ssr::write_virtual_ssr_style_tag(
                        context.writer,
                        context.nonce,
                        has_virtual,
                        &rules,
                    );
                }
            }
            return Ok(());
        }

        if context.streaming.is_some()
            && self.process_streaming_signal(structural_value, context)?
        {
            return Ok(());
        }

        // Hook: emit nonce and asset-base meta and Document-owned CSS before
        // </head>. Guarded by `head_end_emitted` so a malformed protocol cannot
        // emit meta/preloads/inject more than once per render.
        if structural_value == "head_end" && !context.head_end_emitted {
            context.head_end_emitted = true;
            if let Some(nonce) = context.nonce {
                context
                    .writer
                    .write("<meta name=\"webui-nonce\" content=\"")?;
                context
                    .writer
                    .write(&crate::html_encode::encode_safe(nonce))?;
                context.writer.write("\">")?;
            }
            // Bundlers configure their runtime public path in the entry's
            // first statements, before the runtime parses `#webui-data`, so
            // the response's base is also readable from the document head.
            if let Some(base) = context.state_inject.effective_asset_base(context.protocol) {
                context
                    .writer
                    .write("<meta name=\"webui-asset-base\" content=\"")?;
                context.writer.write_escaped(base)?;
                context.writer.write("\">")?;
            }

            // Render-policy CSS is emitted before component styles so an
            // authored declaration still wins on a tie.
            if !context.protocol.component_render_css.is_empty() {
                context.writer.write("<style data-webui-render-policy")?;
                if let Some(nonce) = context.nonce {
                    context.writer.write(" nonce=\"")?;
                    context
                        .writer
                        .write(&crate::html_encode::encode_safe(nonce))?;
                    context.writer.write("\"")?;
                }
                context.writer.write(">")?;
                context
                    .writer
                    .write(&context.protocol.component_render_css)?;
                context.writer.write("</style>")?;
            }

            if !context.protocol.style_closures.is_empty() {
                let entry_id = context.entry_id;
                self.emit_component_style_closure(entry_id, StyleClosureInstall::Static, context)?;
                let mut preloaded = Vec::new();
                self.emit_active_route_styles(&mut preloaded, context)?;
                self.emit_reachable_shadow_preloads(&mut preloaded, context)?;
            }

            // Compiler-resolved `modulepreload` hints for the shared chunks
            // the page's module entries statically import. Those chunks are
            // named only inside the entry's own bytes, so without this the
            // browser must download and parse the entry before it can even
            // discover them.
            //
            // Emitted after the CSS links on purpose: CSS is render-blocking
            // and owns first paint, while these own first interaction, so the
            // stylesheet requests go out first. The list arrives pre-ordered
            // (largest chunk first) and pre-resolved from the build, so this
            // is a straight write with no per-request work.
            //
            // The asset base never applies here. These hints name the static
            // imports of the application's own entry scripts, which stay where
            // the application put them; a prefixed hint would make the browser
            // download every shared chunk a second time from another URL.
            if !context.protocol.module_preloads.is_empty() {
                for href in &context.protocol.module_preloads {
                    context
                        .writer
                        .write("<link rel=\"modulepreload\" href=\"")?;
                    context.writer.write(href)?;
                    context.writer.write("\"")?;
                    if let Some(nonce) = context.nonce {
                        context.writer.write(" nonce=\"")?;
                        context
                            .writer
                            .write(&crate::html_encode::encode_safe(nonce))?;
                        context.writer.write("\"")?;
                    }
                    context.writer.write(">")?;
                }
            }

            write_component_asset_styles(context)?;

            if let Some(mpa) = context.mpa_navigation {
                emit_mpa_head_tags(context, mpa)?;
            }

            // Per-render `head_inject` HTML — image preloads, A/B test
            // markers, etc. supplied by the host via RenderOptions.
            // Emitted at the structural head_end boundary, after the
            // built-in nonce + CSS-link emissions, so host injects
            // appear immediately before `</head>`.
            if let Some(html) = context.head_inject {
                context.writer.write(html)?;
            }

            // Reserved-state `headEnd` HTML, last at this boundary so a
            // host that sets both channels gets a deterministic order:
            // built-in emissions, then `RenderOptions`, then state.
            if let Some(html) = context.state_inject.head_end {
                context.writer.write(html)?;
            }
        }

        // Hook: emit state-supplied HTML immediately after `<body>`. Guarded
        // by its own dedup flag so a malformed protocol cannot duplicate it.
        if structural_value == "body_start" && !context.body_start_emitted {
            context.body_start_emitted = true;
            write_component_asset_styles(context)?;
            if let Some(html) = context.state_inject.body_start {
                context.writer.write(html)?;
            }
        }

        // Hook: emit component templates and host body_inject before </body>.
        // Single guarded block so the dedup flag protects both the
        // hydration emission and the host inject from a malformed
        // protocol that fires `body_end` more than once per render.
        if structural_value == "body_end" && !context.body_end_emitted {
            context.body_end_emitted = true;
            let light_virtual_css = context.virtual_ssr.take_light_style_rules();
            virtual_ssr::write_virtual_ssr_style_tag(
                context.writer,
                context.nonce,
                false,
                &light_virtual_css,
            )?;
            if context.plugin.is_some() {
                // Emit templates for all REACHABLE components on the current route,
                // not just those rendered in this SSR pass. Components inside false
                // <if> blocks or empty <for> loops are reachable via client-side
                // state changes and need their templates available without a server
                // round-trip. The graph walker follows conditional and loop branches
                // unconditionally, but only descends into the matched route chain —
                // components on other routes are delivered via SPA partial navigation.
                // Kept as the traversal-ordered `Vec` produced upstream (already
                // deduplicated) rather than collected into a `HashSet`: downstream
                // `<head>` CSS `<link>`/style-module emission order must stay
                // deterministic across renders, not vary with the process's
                // randomized hash seed.
                let reachable = match context.reachable_components.take() {
                    Some(components) => components,
                    None => Self::request_reachable_components(context)?,
                };
                let state_selection =
                    collect_hydration_state(context.protocol, reachable.iter().map(String::as_str));
                let hydration_reads = if let Some(keys) = state_selection.key_view() {
                    hydration_reads::select(
                        context.protocol,
                        reachable.iter().map(String::as_str),
                        keys,
                        false,
                    )?
                } else {
                    None
                };

                // Emit CSS module importmaps for reachable-but-unrendered
                // components so the framework can adopt them when an `<if>`
                // condition flips true client-side.
                let has_link_strategy = route_handler::css_strategy_mask_has(
                    context.css_strategy_mask,
                    webui_protocol::CssStrategy::Link,
                );
                let has_module_strategy = route_handler::css_strategy_mask_has(
                    context.css_strategy_mask,
                    webui_protocol::CssStrategy::Module,
                );
                if has_module_strategy {
                    for name in &reachable {
                        if !context.rendered_components.contains(name) {
                            if let Some(css) = context
                                .protocol
                                .components
                                .get(name)
                                .filter(|c| {
                                    context.protocol.component_data_css_strategy(c)
                                        == webui_protocol::CssStrategy::Module
                                })
                                .map(|c| c.css.as_str())
                                .filter(|s| !s.is_empty())
                            {
                                self.emit_css_module_importmap(name, css, context)?;
                            }
                        }
                    }
                }

                // Try to collect split WebUI template payloads. If the plugin
                // returns None (non-WebUI templates, e.g. FAST), fall back to
                // separate emission.
                let template_payloads = context
                    .plugin
                    .as_ref()
                    .and_then(|p| p.collect_template_payloads(context.protocol, &reachable));

                if template_payloads.is_none() {
                    // Non-JS templates (FAST plugins) - emit separately
                    if let Some(ref p) = context.plugin {
                        let mut writer = template_assets::TemplateAssetWriter {
                            base: context.state_inject.effective_asset_base(context.protocol),
                            writer: context.writer,
                        };
                        p.emit_templates(context.protocol, &reachable, context.nonce, &mut writer)?;
                    }
                }

                let known_style_inventory = route_handler::resolve_client_inventory(
                    &context.protocol.build_id,
                    context.client_style_inventory,
                )?;

                // Chain
                Self::ensure_request_route_chain(context);
                let chain = context.route_chain.as_deref().ok_or_else(|| {
                    HandlerError::Invariant(
                        "request route chain disappeared after collection".to_string(),
                    )
                })?;

                // CSS hrefs emitted during SSR (Link-strategy components)
                let mut css_hrefs: Vec<&str> = Vec::new();
                if has_link_strategy {
                    for name in &reachable {
                        if let Some(href) = context
                            .protocol
                            .components
                            .get(name)
                            .filter(|c| {
                                context.protocol.component_data_css_strategy(c)
                                    == webui_protocol::CssStrategy::Link
                            })
                            .map(|c| c.css_href.as_str())
                            .filter(|h| !h.is_empty())
                        {
                            css_hrefs.push(href);
                        }
                    }
                }

                // Module style specifiers emitted during SSR
                let mut style_specs: Vec<&str> = Vec::new();
                if has_module_strategy {
                    for name in &reachable {
                        if context.protocol.components.get(name).is_some_and(|c| {
                            context.protocol.component_data_css_strategy(c)
                                == webui_protocol::CssStrategy::Module
                                && !c.css.is_empty()
                        }) {
                            style_specs.push(name);
                        }
                    }
                }

                let empty_payloads: [WebUiTemplatePayload<'_>; 0] = [];
                let payloads = template_payloads.as_deref().unwrap_or(&empty_payloads);
                let mut style_roots = Vec::with_capacity(reachable.len() + chain.len() * 3 + 1);
                style_roots.push(context.entry_id);
                for entry in chain {
                    style_roots.push(entry.component.as_str());
                    if !entry.pending_component.is_empty() {
                        style_roots.push(entry.pending_component.as_str());
                    }
                    if !entry.error_component.is_empty() {
                        style_roots.push(entry.error_component.as_str());
                    }
                }
                style_roots.extend(
                    reachable
                        .iter()
                        .map(String::as_str)
                        .filter(|id| route_handler::is_style_root(context.protocol, id)),
                );
                let mut component_styles =
                    crate::route_handler::collect_borrowed_component_style_delta(
                        context.protocol,
                        style_roots,
                        &known_style_inventory,
                        context.style_resource_index,
                        &context.style_chunk_index,
                    )?;
                // Include CSS resources belonging to style-only compile-time
                // inlined Light-DOM leaf components that are not in `reachable`.
                let mut deferred_inlined_modules: Vec<(&str, &str)> = Vec::new();
                if context.has_style_only_inlined && (has_link_strategy || has_module_strategy) {
                    collect_style_only_inlined_assets(
                        (context.protocol, &context.render_fragments),
                        &context.rendered_components,
                        &component_styles,
                        (
                            &mut css_hrefs,
                            &mut style_specs,
                            &mut deferred_inlined_modules,
                        ),
                    );
                }
                if !context.buffered_inline_style_sources.is_empty() {
                    component_styles.refer_to_inline_sources(
                        &context.buffered_inline_style_sources,
                        context.style_resource_index,
                    );
                }
                let style_inventory = if context.protocol.build_id.is_empty() {
                    String::new()
                } else if known_style_inventory.is_empty() {
                    route_handler::borrowed_style_inventory(
                        &component_styles,
                        context.style_resource_index,
                    )?
                } else {
                    let mut style_bits = Vec::new();
                    let mut style_hex = String::new();
                    route_handler::borrowed_style_inventory_into(
                        &component_styles,
                        context.style_resource_index,
                        &mut style_bits,
                        &mut style_hex,
                    )?;
                    route_handler::merge_inventory_bytes(&mut style_bits, &known_style_inventory);
                    route_handler::encode_inventory(&style_bits)
                };
                if !deferred_inlined_modules.is_empty() {
                    for (tag, css) in deferred_inlined_modules {
                        let importmap =
                            crate::css_module::build_importmap_tag(tag, css, context.nonce);
                        context.writer.write(&importmap)?;
                    }
                }
                write_webui_data_block(
                    context.writer,
                    &mut context.json_scratch,
                    WebUiBootstrap {
                        build_id: &context.protocol.build_id,
                        document_link_root: (has_link_strategy && context.route_index.has_routes())
                            .then_some(context.entry_id),
                        style_inventory: &style_inventory,
                        asset_base: context.state_inject.effective_asset_base(context.protocol),
                        declaration_id: None,
                        enclosing_span_instance_id: None,
                        pending_deferred: None,
                        state: WebUiBootstrapState::Complete {
                            value: context.state,
                            selection: state_selection,
                            reads: hydration_reads,
                        },
                        chain,
                        nonce: context.nonce,
                        css_hrefs: &css_hrefs,
                        style_specs: &style_specs,
                        component_styles: &component_styles,
                        templates: payloads,
                        virtual_seeds: &context.virtual_ssr.seeds,
                    },
                )?;

                // Allow plugins to extend the bootstrap after the inert data.
                if let Some(ref plugin) = context.plugin {
                    plugin.emit_bootstrap_extension(
                        BootstrapExtensionContext {
                            protocol: context.protocol,
                            components: &reachable,
                            payloads,
                            nonce: context.nonce,
                        },
                        context.writer,
                    )?;
                }
            }

            // Per-render `body_inject` HTML — dev livereload script,
            // analytics, etc. supplied by the host via RenderOptions.
            // Inside the dedup block but outside the plugin-only
            // sub-block above, so it fires regardless of whether a
            // hydration plugin is active. Appears immediately before
            // `</body>`.
            if let Some(html) = context.body_inject {
                context.writer.write(html)?;
            }

            // Reserved-state `bodyEnd` HTML, last at this boundary. Same
            // precedence as `head_end`: built-ins, `RenderOptions`, state.
            if let Some(html) = context.state_inject.body_end {
                context.writer.write(html)?;
            }
        }

        // Structural signals are never state lookups. In particular, ordinary
        // rendering ignores boundary/root markers byte-for-byte, while authored
        // raw bindings with the same visible key remain ordinary state.
        Ok(())
    }

    /// Process a plain (non-structural) signal by resolving its value and
    /// writing it to the response, HTML-encoded unless `signal.raw` is set.
    ///
    /// `owns_html_range` only controls whether the active plugin emits
    /// replaceable sibling markers around the value (`on_binding_start/end`);
    /// it never affects escaping. In particular, `signal.raw_text_context`
    /// (marker ownership inside `<style>`/`<script>`/etc.) is independent of
    /// `signal.raw` (escaping): a signal can be marker-free *and* HTML-encoded
    /// at the same time. See `WebUIFragment::raw_text_signal` for why an
    /// escaped binding inside an HTML raw-text element is an authoring
    /// footgun rather than something this function can safely correct.
    #[inline]
    fn process_state_signal(
        &self,
        signal: &webui_protocol::WebUIFragmentSignal,
        owns_html_range: bool,
        context: &mut WebUIProcessContext,
    ) -> Result<()> {
        let emit_binding_hooks =
            owns_html_range || (context.plugin_hooks & PLUGIN_HOOK_NON_RAW_BINDING) != 0;
        if emit_binding_hooks {
            if let Some(p) = &mut context.plugin {
                p.on_binding_start(&signal.value, owns_html_range, context.writer)?;
            }
        }

        if let Some(value) = resolve_value_from_sources(
            &signal.value,
            &context.loop_vars,
            context.visible_loop_scope,
            LocalValueSources {
                owned: &context.local_vars,
                borrowed: &context.local_borrowed_vars,
            },
            context.state,
        ) {
            self.write_signal_value(value, signal.raw, context.writer)?;
        }

        if emit_binding_hooks {
            if let Some(p) = &mut context.plugin {
                p.on_binding_end(&signal.value, owns_html_range, context.writer)?;
            }
        }
        Ok(())
    }

    /// Write a signal value directly to the writer, avoiding intermediate String allocation.
    /// For HTML-escaped output, writes the Cow from `encode_safe` directly.
    ///
    /// `raw` here is purely the authored escaping choice (`{{value}}` vs.
    /// `{{{value}}}`) and is applied uniformly regardless of surrounding HTML
    /// context: it does not know whether it is writing into a raw-text
    /// element (`<script>`, `<style>`, `<xmp>`, which never decode character
    /// references) or an RCDATA element (`<title>`, `<textarea>`, which do).
    #[inline]
    fn write_signal_value(
        &self,
        value: StateRef<'_>,
        raw: bool,
        writer: &mut dyn ResponseWriter,
    ) -> Result<()> {
        // Strings are the overwhelmingly common text binding — check with one tag test
        // before touching any stack scalar buffer.
        if let Some(s) = value.as_str() {
            return if raw {
                writer.write(s)
            } else {
                writer.write_escaped(s)
            };
        }
        // Numbers, booleans, and null render the same escaped or not, and never
        // need a heap buffer to reach the writer.
        if write_plain_json_scalar(writer, value)? {
            return Ok(());
        }
        write_complex_signal_value(value, raw, writer)
    }

    /// Process an if condition fragment.
    fn process_if(
        &self,
        if_cond: &webui_protocol::WebUIFragmentIf,
        target: Option<usize>,
        context: &mut WebUIProcessContext,
    ) -> Result<()> {
        let condition = if_cond
            .condition
            .as_ref()
            .ok_or_else(|| HandlerError::Rendering("If fragment missing condition".to_string()))?;
        let condition_met = self.evaluate_condition(condition, context)?;

        if let Some(p) = &mut context.plugin {
            p.on_if_start(&if_cond.fragment_id, context.writer)?;
        }

        if condition_met {
            if if_cond.lazy {
                self.emit_component_style_closure(
                    &if_cond.fragment_id,
                    StyleClosureInstall::Lazy,
                    context,
                )?;
            }
            if if_cond.lazy && context.streaming.is_some() {
                record_checkpoint_tag(context, &if_cond.fragment_id);
            }
            if (context.plugin_hooks & PLUGIN_HOOK_SCOPE) != 0 {
                if let Some(p) = &mut context.plugin {
                    p.push_scope();
                }
            }

            self.process_fragment_target(target, &if_cond.fragment_id, context)?;

            if (context.plugin_hooks & PLUGIN_HOOK_SCOPE) != 0 {
                if let Some(p) = &mut context.plugin {
                    p.pop_scope();
                }
            }
        }

        if let Some(p) = &mut context.plugin {
            p.on_if_end(&if_cond.fragment_id, context.writer)?;
        }

        Ok(())
    }

    /// Process an attribute fragment by rendering the attribute name/value pair.
    ///
    /// `template_target` and `component_name` are prepared once per protocol by
    /// [`RenderFragmentIndex`], so neither the template fragment lookup nor the
    /// camelCase prop-name conversion is repeated per render.
    fn process_attribute<'protocol, 'state>(
        &self,
        attr: &'protocol webui_protocol::WebUIFragmentAttribute,
        template_target: Option<usize>,
        component_name: Option<&'protocol str>,
        context: &mut WebUIProcessContext<'protocol, 'state, '_>,
    ) -> Result<()> {
        // Initialize component attribute accumulator on attrStart. Clearing the
        // pooled map keeps its bucket capacity instead of allocating a fresh one.
        if attr.attr_start {
            context.component_attrs.clear();
            context.component_borrowed_attrs.clear();
            context.collecting_component_attrs = true;
        }

        // Boolean attribute with condition tree
        if let Some(condition) = &attr.condition_tree {
            let condition_met = self.evaluate_condition(condition, context)?;

            if context.collecting_component_attrs && !attr.attr_skip {
                let name = component_name.ok_or_else(missing_component_attr_name_error)?;
                set_borrowed_component_attr(
                    context,
                    name,
                    BorrowedScopeValue::Present(StateRef::bool(condition_met)),
                );
            }

            if condition_met {
                context.writer.write_boolean_attribute(&attr.name)?;
            }
            return Ok(());
        }

        // Template attribute (mixed static + dynamic)
        if !attr.template.is_empty() {
            if !context.collecting_component_attrs || attr.attr_skip {
                return self.write_template_attribute(attr, template_target, context);
            }
            let raw_value =
                self.render_template_attr_value(&attr.template, template_target, context, None)?;
            context
                .writer
                .write_escaped_attribute(&attr.name, &raw_value)?;

            if context.collecting_component_attrs && !attr.attr_skip {
                let name = component_name.ok_or_else(missing_component_attr_name_error)?;
                set_owned_component_attr(context, name, OwnedValue::from(raw_value));
            }
            return Ok(());
        }

        // Simple attribute
        if attr.raw_value || !attr.value.is_empty() {
            if attr.raw_value {
                // Static attribute — value is the literal string
                context
                    .writer
                    .write_escaped_attribute(&attr.name, &attr.value)?;
                if context.collecting_component_attrs && !attr.attr_skip {
                    let name = component_name.ok_or_else(missing_component_attr_name_error)?;
                    set_owned_component_attr(context, name, OwnedValue::from(attr.value.as_str()));
                }
            } else if attr.complex {
                // Complex attribute — resolve value, don't render to HTML, store as state
                if context.collecting_component_attrs && !attr.attr_skip {
                    // Streaming starts borrowed too. The continuation VM
                    // materializes these values only when the target component
                    // can actually suspend; boundary-free components finish in
                    // this call and retain the ordinary zero-copy path.
                    let name = component_name.ok_or_else(missing_component_attr_name_error)?;
                    let state_backed_value = resolve_state_backed_value(
                        &attr.value,
                        &context.loop_vars,
                        context.visible_loop_scope,
                        LocalValueSources {
                            owned: &context.local_vars,
                            borrowed: &context.local_borrowed_vars,
                        },
                        context.state,
                    );
                    if let Some(value) = state_backed_value {
                        set_borrowed_component_attr(
                            context,
                            name,
                            BorrowedScopeValue::Present(value),
                        );
                    } else if let Some(value) = self.resolve_value_owned(&attr.value, context) {
                        set_owned_component_attr(context, name, value);
                    } else {
                        set_borrowed_component_attr(context, name, BorrowedScopeValue::Absent);
                    }
                }
            } else {
                // Dynamic attribute — resolve and render
                // As above, a boundary-bearing continuation materializes a
                // borrowed component scope before it can escape this call.
                let state_backed_value = if context.collecting_component_attrs && !attr.attr_skip {
                    resolve_state_backed_value(
                        &attr.value,
                        &context.loop_vars,
                        context.visible_loop_scope,
                        LocalValueSources {
                            owned: &context.local_vars,
                            borrowed: &context.local_borrowed_vars,
                        },
                        context.state,
                    )
                } else {
                    None
                };
                // Reuse the immutable-state lookup for both HTML output and the
                // child scope instead of resolving every component attribute twice.
                let value = match state_backed_value {
                    Some(value) => Some(value),
                    None => resolve_value_from_sources(
                        &attr.value,
                        &context.loop_vars,
                        context.visible_loop_scope,
                        LocalValueSources {
                            owned: &context.local_vars,
                            borrowed: &context.local_borrowed_vars,
                        },
                        context.state,
                    ),
                };
                if let Some(val) = value {
                    if let Some(s) = val.as_str() {
                        if attr.name == "value" {
                            html_encode::write_value_attribute(context.writer, s)?;
                        } else {
                            context.writer.write_escaped_attribute(&attr.name, s)?;
                        }
                    } else if !val.is_null() {
                        let mut scalar = ScalarBuffer::new();
                        match val.format_plain_scalar(&mut scalar.buf) {
                            Some(rendered) => {
                                write_attr(context.writer, &attr.name, rendered)?;
                            }
                            None => {
                                write_complex_attr_value(context.writer, &attr.name, val)?;
                            }
                        }
                    }
                }

                if context.collecting_component_attrs && !attr.attr_skip {
                    let name = component_name.ok_or_else(missing_component_attr_name_error)?;
                    if let Some(borrowed) = state_backed_value {
                        set_borrowed_component_attr(
                            context,
                            name,
                            BorrowedScopeValue::Present(borrowed),
                        );
                    } else if let Some(val) = value {
                        set_owned_component_attr(context, name, val.to_owned_value());
                    } else {
                        set_borrowed_component_attr(context, name, BorrowedScopeValue::Absent);
                    }
                }
            }
        }

        Ok(())
    }

    fn write_template_attribute(
        &self,
        attr: &webui_protocol::WebUIFragmentAttribute,
        target: Option<usize>,
        context: &mut WebUIProcessContext,
    ) -> Result<()> {
        let mut scratch = std::mem::take(&mut context.json_scratch);
        let previous_capacity = scratch.capacity();
        scratch.clear();
        if scratch.capacity() < TEMPLATE_SIGNAL_CAPACITY_HINT * 2 {
            scratch.reserve(TEMPLATE_SIGNAL_CAPACITY_HINT * 2);
        }
        let buffer = String::from_utf8(scratch).map_err(invalid_template_buffer_error)?;
        let value =
            self.render_template_attr_value(&attr.template, target, context, Some(buffer))?;
        let result = context.writer.write_escaped_attribute(&attr.name, &value);
        context.json_scratch = recycle_template_buffer(value, previous_capacity);
        result
    }

    /// Render a template attribute's fragments into a raw (unescaped) string.
    fn render_template_attr_value(
        &self,
        template_id: &str,
        target: Option<usize>,
        context: &WebUIProcessContext,
        buffer: Option<String>,
    ) -> Result<String> {
        let fragments = template_attr_fragments(template_id, target, &context.render_fragments)?;
        let mut raw_value = buffer
            .unwrap_or_else(|| String::with_capacity(template_attr_capacity(fragments.fragments)));
        raw_value.clear();
        for frag in fragments.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::Raw(raw)) => raw_value.push_str(&raw.value),
                Some(Fragment::Signal(signal)) => {
                    if let Some(value) = resolve_value_from_sources(
                        &signal.value,
                        &context.loop_vars,
                        context.visible_loop_scope,
                        LocalValueSources {
                            owned: &context.local_vars,
                            borrowed: &context.local_borrowed_vars,
                        },
                        context.state,
                    ) {
                        if let Some(s) = value.as_str() {
                            raw_value.push_str(s);
                        } else {
                            let mut scalar = ScalarBuffer::new();
                            match value.format_plain_scalar(&mut scalar.buf) {
                                Some(rendered) => raw_value.push_str(rendered),
                                None => {
                                    let mut buf = Vec::new();
                                    write_state_ref_json(&mut buf, value);
                                    if let Ok(serialized) = std::str::from_utf8(&buf) {
                                        raw_value.push_str(serialized);
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(raw_value)
    }

    /// Render the UI based on the protocol and any zero-copy [`StateSource`].
    ///
    /// Accepts `&serde_json::Value`, `&JsonTape`, `&MyStruct` (`#[derive(WebUIState)]`),
    /// or any other [`StateSource`] without copying or building intermediate `BTreeMap`s.
    #[inline]
    pub fn render<'a, S: StateSource + ?Sized>(
        &self,
        protocol: &'a Protocol,
        state: &'a S,
        options: &RenderOptions<'a>,
        writer: &'a mut dyn ResponseWriter,
    ) -> Result<()> {
        #[cfg(feature = "serde-json")]
        let state_pair = (state.as_state_ref(), state.as_json_value());
        #[cfg(not(feature = "serde-json"))]
        let state_pair = state.as_state_ref();
        self.render_state(protocol, state_pair, options, writer)
    }

    fn render_state<'a>(
        &self,
        protocol: &'a Protocol,
        #[cfg(feature = "serde-json")] state: (StateRef<'a>, Option<&'a Value>),
        #[cfg(not(feature = "serde-json"))] state: StateRef<'a>,
        options: &RenderOptions<'a>,
        writer: &'a mut dyn ResponseWriter,
    ) -> Result<()> {
        #[cfg(feature = "shards")]
        if let Some(snapshot) = protocol.snapshot_for_route(
            options.entry_id,
            options.request_path,
            shards::ShardPlanMode::Buffered,
        )? {
            return self
                .render_state_inner(
                    RenderTarget {
                        protocol,
                        resident: Some(&snapshot),
                    },
                    state,
                    options,
                    writer,
                )
                .map_err(|err| protocol.upgrade_missing_fragment_error(err));
        }
        self.render_state_inner(
            RenderTarget {
                protocol,
                #[cfg(feature = "shards")]
                resident: None,
            },
            state,
            options,
            writer,
        )
    }

    #[cfg(feature = "shards")]
    pub(crate) fn render_with_snapshot<'a, S: StateSource + ?Sized>(
        &self,
        target: (&'a Protocol, &'a shards::store::ResidentSnapshot),
        state: &'a S,
        options: &RenderOptions<'a>,
        writer: &'a mut dyn ResponseWriter,
    ) -> Result<()> {
        let (protocol, snapshot) = target;
        #[cfg(feature = "serde-json")]
        let state_pair = (state.as_state_ref(), state.as_json_value());
        #[cfg(not(feature = "serde-json"))]
        let state_pair = state.as_state_ref();
        self.render_state_inner(
            RenderTarget {
                protocol,
                resident: Some(snapshot),
            },
            state_pair,
            options,
            writer,
        )
        .map_err(|err| protocol.upgrade_missing_fragment_error(err))
    }

    fn render_state_inner<'a>(
        &self,
        target: RenderTarget<'a>,
        #[cfg(feature = "serde-json")] state: (StateRef<'a>, Option<&'a Value>),
        #[cfg(not(feature = "serde-json"))] state: StateRef<'a>,
        options: &RenderOptions<'a>,
        writer: &'a mut dyn ResponseWriter,
    ) -> Result<()> {
        let protocol = target.protocol;
        #[cfg(feature = "serde-json")]
        let (state, root_json_value) = state;
        protocol.ensure_style_metadata()?;
        let document = protocol.protocol();
        #[cfg(feature = "shards")]
        let render_fragments = protocol
            .render_fragments()
            .resolve_with_resident(protocol, target.resident);
        #[cfg(not(feature = "shards"))]
        let render_fragments = protocol.render_fragments().resolve(protocol);
        let Some(entry_index) = render_fragments.index(options.entry_id) else {
            return Err(HandlerError::MissingFragment(options.entry_id.to_string()));
        };
        let entry = render_fragments
            .list(entry_index)
            .ok_or_else(|| HandlerError::MissingFragment(options.entry_id.to_string()))?;
        let entry_owns_css_tree = Self::component_owns_css_tree(options.entry_id, document);
        let has_document_head_boundary = !entry_owns_css_tree
            && !document.style_closures.is_empty()
            && entry.fragments.iter().any(|fragment| {
                matches!(
                    fragment.fragment.as_ref(),
                    Some(Fragment::Signal(signal))
                        if structural_signal_value(signal) == Some("head_end")
                )
            });
        let doctype_split = (!entry_owns_css_tree
            && !has_document_head_boundary
            && !document.style_closures.is_empty())
        .then(|| {
            let Some(Fragment::Raw(raw)) = entry
                .fragments
                .first()
                .and_then(|fragment| fragment.fragment.as_ref())
            else {
                return None;
            };
            doctype_prefix_end(&raw.value).map(|end| (raw.value.as_str(), end))
        })
        .flatten();
        let component_asset_style_manifest = protocol.component_asset_style_manifest()?;
        // Reject an invalid `$webui.assetBase` or raw-hex inventory before writing any byte.
        let state_inject = StateInject::resolve(state)?;
        let _ = route_handler::resolve_client_inventory(&document.build_id, options.inventory)?;
        let _ =
            route_handler::resolve_client_inventory(&document.build_id, options.style_inventory)?;
        let plugin = self.plugin_factory.map(|f| f());
        let plugin_hooks = plugin.as_ref().map_or(0, |p| p.active_hooks());
        let mut context = WebUIProcessContext {
            protocol: document,
            render_fragments,
            component_asset_style_manifest,
            component_asset_style_links: protocol.component_asset_style_links(),
            component_asset_style_hrefs: protocol.component_asset_style_hrefs(),
            state,
            #[cfg(feature = "serde-json")]
            root_json_value,
            #[cfg(feature = "serde-json")]
            materialized_route_state: OnceCell::new(),
            writer,
            local_vars: ScopeMap::default(),
            local_borrowed_vars: BorrowedScope::default(),
            loop_vars: Vec::new(),
            visible_loop_scope: VisibleLoopScope::EMPTY,
            component_attrs: ScopeMap::default(),
            component_borrowed_attrs: BorrowedScope::default(),
            collecting_component_attrs: false,
            request_path: options.request_path,
            route_base: Cow::Borrowed("/"),
            rendered_components: HashSet::new(),
            rendered_component_bits: [0u64; 2],
            plugin,
            plugin_hooks,
            route_children: Cow::Borrowed(&[]),
            entry_id: options.entry_id,
            // Same defensive normalisation as `handle()`. See the
            // doc-comment there for the CSP-outage rationale.
            nonce: options.nonce.filter(|s| !s.is_empty()),
            head_inject: options.head_inject.filter(|s| !s.is_empty()),
            body_inject: options.body_inject.filter(|s| !s.is_empty()),
            mpa_navigation: options.mpa_navigation,
            mpa_route_patterns: if options.mpa_navigation.is_some() {
                protocol.mpa_route_patterns(options.entry_id)
            } else {
                None
            },
            client_style_inventory: options.style_inventory.filter(|s| !s.is_empty()),
            has_style_only_inlined: protocol.has_style_only_inlined(),
            state_inject,
            head_end_emitted: false,
            body_start_emitted: false,
            component_asset_styles_emitted: false,
            component_index: protocol.component_index(),
            style_resource_index: protocol.style_resource_index(),
            style_resources_requiring_escape: protocol.style_resources_requiring_escape(),
            inline_style_source_ineligible: protocol.inline_style_source_ineligible(),
            prepared_shadow_styles: protocol.prepared_shadow_styles(),
            style_chunk_index: protocol.protocol().style_chunk_index(),
            css_strategy_mask: protocol.css_strategy_mask(),
            body_end_emitted: false,
            route_index: protocol.route_index(),
            route_chain_index: 0,
            route_chain: None,
            route_document_style_targets: Vec::new(),
            reachable_components: None,
            streaming: None,
            json_scratch: Vec::new(),
            scope_pool: Vec::new(),
            document_style_resources: HashSet::new(),
            buffered_style_source_scope: self.plugin_factory.is_some(),
            buffered_inline_style_sources: Vec::new(),
            shadow_style_roots: Vec::new(),
            borrowed_scope_pool: Vec::new(),
            virtual_ssr: virtual_ssr::VirtualSsrState::default(),
        };

        if entry_owns_css_tree {
            Self::push_shadow_style_root(options.entry_id, &mut context)?;
        }

        let render_result = if let Some((first_raw, split)) = doctype_split {
            context.writer.write(&first_raw[..split])?;
            self.emit_component_style_closure(
                options.entry_id,
                StyleClosureInstall::Static,
                &mut context,
            )?;
            self.emit_active_route_styles(&mut Vec::new(), &mut context)?;
            context.writer.write(&first_raw[split..])?;
            self.process_fragment_from(entry, 1, &mut context)
        } else {
            if !entry_owns_css_tree
                && !has_document_head_boundary
                && !document.style_closures.is_empty()
            {
                self.emit_component_style_closure(
                    options.entry_id,
                    StyleClosureInstall::Static,
                    &mut context,
                )?;
                self.emit_active_route_styles(&mut Vec::new(), &mut context)?;
            }
            self.process_fragment(entry, &mut context)
        };

        if entry_owns_css_tree {
            Self::pop_shadow_style_root(options.entry_id, &mut context)?;
        }
        render_result?;
        writer.end()?;

        Ok(())
    }
}

impl Default for WebUIHandler {
    fn default() -> Self {
        Self::new()
    }
}

/// Bytes reserved for each signal when pre-sizing a template attribute value.
/// Signals in attribute templates are typically ids, numbers, or path segments.
const TEMPLATE_SIGNAL_CAPACITY_HINT: usize = 32;
const MAX_REUSED_TEMPLATE_CAPACITY: usize = 4 * 1024;

#[cold]
#[inline(never)]
fn invalid_template_buffer_error(error: std::string::FromUtf8Error) -> HandlerError {
    HandlerError::Invariant(format!(
        "cleared template output buffer is not valid UTF-8: {}",
        error.utf8_error()
    ))
}

fn recycle_template_buffer(value: String, previous_capacity: usize) -> Vec<u8> {
    if value.capacity() <= MAX_REUSED_TEMPLATE_CAPACITY || value.capacity() <= previous_capacity {
        value.into_bytes()
    } else {
        Vec::new()
    }
}

fn template_attr_fragments<'protocol>(
    template_id: &str,
    target: Option<usize>,
    index: &ResolvedRenderFragmentIndex<'protocol>,
) -> Result<RenderFragmentList<'protocol>> {
    target
        .or_else(|| index.index(template_id))
        .and_then(|slot| index.list(slot))
        .ok_or_else(|| missing_attribute_template_error(template_id))
}

#[cold]
#[inline(never)]
fn missing_attribute_template_error(template_id: &str) -> HandlerError {
    HandlerError::MissingFragment(template_id.to_owned())
}

// Owned component props retain the raw attribute value. Size its buffer from
// the static text and a per-signal estimate to avoid repeated growth.
fn template_attr_capacity(fragments: &[WebUIFragment]) -> usize {
    fragments
        .iter()
        .map(|frag| match frag.fragment.as_ref() {
            Some(Fragment::Raw(raw)) => raw.value.len(),
            Some(Fragment::Signal(_)) => TEMPLATE_SIGNAL_CAPACITY_HINT,
            _ => 0,
        })
        .sum()
}

/// Write ` name="value"` to the writer without allocating a format string.
fn write_attr(writer: &mut dyn ResponseWriter, name: &str, value: &str) -> Result<()> {
    writer.write_attribute(name, value)
}

#[cold]
#[inline(never)]
fn write_complex_signal_value(
    value: StateRef<'_>,
    raw: bool,
    writer: &mut dyn ResponseWriter,
) -> Result<()> {
    let mut buf = Vec::new();
    write_state_ref_json(&mut buf, value);
    let s = std::str::from_utf8(&buf).unwrap_or_default();
    if raw {
        writer.write(s)
    } else {
        writer.write_escaped(s)
    }
}

#[cold]
#[inline(never)]
fn write_complex_attr_value(
    writer: &mut dyn ResponseWriter,
    name: &str,
    value: StateRef<'_>,
) -> Result<()> {
    let mut buf = Vec::new();
    write_state_ref_json(&mut buf, value);
    let s = std::str::from_utf8(&buf).unwrap_or_default();
    writer.write_escaped_attribute(name, s)
}

#[cfg(test)]
fn handle(
    protocol: &WebUIProtocol,
    state: &Value,
    options: &RenderOptions<'_>,
    writer: &mut dyn ResponseWriter,
) -> Result<()> {
    let handler = WebUIHandler::new();
    handler.handle(protocol, state, options, writer)
}

#[cfg(test)]
mod scalar_buffer_tests {
    use super::*;

    /// Every scalar the stack formatter claims must serialize byte-identically
    /// to the `Value::to_string` path it replaced.
    #[test]
    fn plain_scalars_match_value_to_string() {
        let cases = [
            Value::Null,
            Value::Bool(true),
            Value::Bool(false),
            serde_json::json!(0),
            serde_json::json!(-1),
            serde_json::json!(42),
            serde_json::json!(i64::MIN),
            serde_json::json!(i64::MAX),
            serde_json::json!(u64::MAX),
            serde_json::json!(0.5),
            serde_json::json!(-0.0_f64),
            serde_json::json!(1.7976931348623157e308_f64),
            serde_json::json!(-1.7976931348623157e308_f64),
            serde_json::json!(f64::MIN_POSITIVE),
        ];
        for value in cases {
            let mut buffer = ScalarBuffer::new();
            let rendered = format_plain_json_scalar(&mut buffer, value.as_state_ref());
            assert_eq!(
                rendered,
                Some(value.to_string().as_str()),
                "scalar rendering diverged for {value:?}"
            );
        }
    }

    /// Strings, arrays, and objects must fall through to the caller's escaping
    /// fallback rather than being emitted unescaped.
    #[test]
    fn non_plain_values_are_declined() {
        let cases = [
            serde_json::json!("<script>"),
            serde_json::json!([1, 2]),
            serde_json::json!({ "a": 1 }),
        ];
        for value in cases {
            let mut buffer = ScalarBuffer::new();
            assert_eq!(
                format_plain_json_scalar(&mut buffer, value.as_state_ref()),
                None,
                "expected fallback for {value:?}"
            );
        }
    }

    /// Overflow must be reported, never silently truncated into bad output.
    #[test]
    fn overflow_is_reported_instead_of_truncating() {
        let mut buffer = ScalarBuffer::new();
        assert!(write!(&mut buffer, "{}", "x".repeat(49)).is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::streaming::STREAMING_MARKER;
    use std::cell::RefCell;
    use webui_parser::{ComponentRegistration, DomStrategy, HtmlParser};
    use webui_protocol::{
        web_ui_fragment, ComparisonOperator, ConditionExpr, FragmentList, LogicalOperator,
        WebUIFragmentAttribute, WebUiFragmentRoute,
    };
    use webui_test_utils::test_json;

    fn structural_fragment(value: impl AsRef<str>) -> WebUIFragment {
        WebUIFragment::signal(
            format!("{STRUCTURAL_SIGNAL_PREFIX}{}", value.as_ref()),
            true,
        )
    }

    #[test]
    fn route_descent_borrows_protocol_children() {
        let routes = vec![WebUiFragmentRoute {
            children: vec![WebUiFragmentRoute {
                fragment_id: "child".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        }];
        let mut level = RouteChildren::Borrowed(&routes);

        let descended = descend_into(&mut level, 0);

        let Cow::Borrowed(children) = descended else {
            panic!("protocol-owned route children should remain borrowed");
        };
        assert!(std::ptr::eq(children, routes[0].children.as_slice()));
    }

    #[test]
    fn route_descent_moves_parked_children() {
        let mut level = RouteChildren::Owned(vec![WebUiFragmentRoute {
            children: vec![WebUiFragmentRoute {
                fragment_id: "child".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        }]);

        let descended = descend_into(&mut level, 0);

        let Cow::Owned(children) = descended else {
            panic!("parked route children must not borrow session-owned storage");
        };
        assert_eq!(children[0].fragment_id, "child");
        let Cow::Owned(source) = level else {
            panic!("the parked source level must stay owned");
        };
        assert!(
            source[0].children.is_empty(),
            "owned route children must move out instead of being cloned"
        );
    }

    #[test]
    fn borrowed_collection_reuses_state_array() {
        let state = test_json!({
            "items": [
                {"name": "first"},
                {"name": "second"}
            ]
        });
        let local_vars = ScopeMap::default();
        let local_borrowed_vars = BorrowedScope::default();
        let loop_vars = Vec::new();
        let items = resolve_borrowed_collection(
            "items",
            &loop_vars,
            VisibleLoopScope::EMPTY,
            LocalValueSources {
                owned: &local_vars,
                borrowed: &local_borrowed_vars,
            },
            state.as_state_ref(),
        )
        .unwrap_or_else(|| panic!("state array should be borrowed"));
        let state_items = state["items"]
            .as_array()
            .unwrap_or_else(|| panic!("fixture items should be an array"));
        let borrowed_slice = items
            .as_json_slice()
            .unwrap_or_else(|| panic!("expected json slice"));
        assert!(std::ptr::eq(borrowed_slice.as_ptr(), state_items.as_ptr()));
    }

    #[test]
    fn owned_local_collection_keeps_precedence() {
        let state = test_json!({"items": [{"name": "global"}]});
        let local_vars = ScopeMap::from_iter([(
            "items".to_string(),
            ScopeEntry::Present(OwnedValue::from_serde_value(
                &test_json!([{"name": "local"}]),
            )),
        )]);
        let local_borrowed_vars = BorrowedScope::default();
        assert!(resolve_borrowed_collection(
            "items",
            &[],
            VisibleLoopScope::EMPTY,
            LocalValueSources {
                owned: &local_vars,
                borrowed: &local_borrowed_vars,
            },
            state.as_state_ref(),
        )
        .is_none());
    }

    #[test]
    fn borrowed_component_collection_reuses_state_array() {
        let state = test_json!({"teams": [{"contacts": [{"name": "Avery"}]}]});
        let contacts = &state["teams"][0]["contacts"];
        let mut local_borrowed_vars = BorrowedScope::default();
        local_borrowed_vars.insert(
            "contacts",
            BorrowedScopeValue::Present(contacts.as_state_ref()),
        );
        let local_vars = ScopeMap::default();
        let items = resolve_borrowed_collection(
            "contacts",
            &[],
            VisibleLoopScope::EMPTY,
            LocalValueSources {
                owned: &local_vars,
                borrowed: &local_borrowed_vars,
            },
            state.as_state_ref(),
        )
        .unwrap_or_else(|| panic!("component collection should stay borrowed"));
        let state_items = contacts
            .as_array()
            .unwrap_or_else(|| panic!("fixture contacts should be an array"));
        let borrowed_slice = items
            .as_json_slice()
            .unwrap_or_else(|| panic!("expected json slice"));
        assert!(std::ptr::eq(borrowed_slice.as_ptr(), state_items.as_ptr()));
    }

    #[test]
    fn nested_borrowed_collection_reuses_child_array() {
        let state = test_json!({
            "items": [{
                "children": [
                    {"name": "first"},
                    {"name": "second"}
                ]
            }]
        });
        let item = &state["items"][0];
        let loop_vars = vec![LoopBinding {
            name: "item",
            value: item.as_state_ref(),
        }];
        let local_vars = ScopeMap::default();
        let local_borrowed_vars = BorrowedScope::default();
        let children = resolve_borrowed_collection(
            "item.children",
            &loop_vars,
            VisibleLoopScope { start: 0, end: 1 },
            LocalValueSources {
                owned: &local_vars,
                borrowed: &local_borrowed_vars,
            },
            state.as_state_ref(),
        )
        .unwrap_or_else(|| panic!("nested state array should be borrowed"));
        let state_children = item["children"]
            .as_array()
            .unwrap_or_else(|| panic!("fixture children should be an array"));
        let borrowed_slice = children
            .as_json_slice()
            .unwrap_or_else(|| panic!("expected json slice"));
        assert!(std::ptr::eq(
            borrowed_slice.as_ptr(),
            state_children.as_ptr()
        ));
    }

    #[test]
    fn borrowed_resolver_preserves_loop_precedence_and_component_isolation() {
        let state = test_json!({
            "item": {"name": "global", "fallback": "global fallback"},
            "outer": {"name": "outer"},
            "inner": {"name": "inner"}
        });
        let loop_vars = vec![
            LoopBinding {
                name: "item",
                value: state["outer"].as_state_ref(),
            },
            LoopBinding {
                name: "item",
                value: state["inner"].as_state_ref(),
            },
        ];
        let local_vars = ScopeMap::default();
        let local_borrowed_vars = BorrowedScope::default();
        let sources = LocalValueSources {
            owned: &local_vars,
            borrowed: &local_borrowed_vars,
        };

        assert_eq!(
            resolve_value_from_sources(
                "item.name",
                &loop_vars,
                VisibleLoopScope { start: 0, end: 2 },
                sources,
                state.as_state_ref(),
            )
            .and_then(StateRef::as_str),
            Some("inner")
        );
        assert_eq!(
            resolve_value_from_sources(
                "item.fallback",
                &loop_vars,
                VisibleLoopScope { start: 0, end: 2 },
                sources,
                state.as_state_ref(),
            )
            .and_then(StateRef::as_str),
            Some("global fallback")
        );
        assert_eq!(
            resolve_value_from_sources(
                "item.name",
                &loop_vars,
                VisibleLoopScope { start: 2, end: 2 },
                sources,
                state.as_state_ref(),
            )
            .and_then(StateRef::as_str),
            Some("global")
        );
    }

    #[test]
    fn state_backed_resolver_matches_general_borrowed_resolution() {
        let state = test_json!({
            "global": {"name": "global"},
            "inner": {"fallback": "global fallback"},
            "borrowed": {"name": "borrowed"},
            "items": [1, 2, 3]
        });
        let loop_values = test_json!({
            "outer": {"name": "outer"},
            "inner": {"name": "inner"}
        });
        let loop_vars = vec![
            LoopBinding {
                name: "outer",
                value: loop_values["outer"].as_state_ref(),
            },
            LoopBinding {
                name: "inner",
                value: loop_values["inner"].as_state_ref(),
            },
        ];
        let mut local_borrowed_vars = BorrowedScope::default();
        local_borrowed_vars.insert(
            "borrowed",
            BorrowedScopeValue::Present(state["borrowed"].as_state_ref()),
        );
        let local_vars = ScopeMap::from_iter([(
            "owned".to_string(),
            ScopeEntry::Present(OwnedValue::from_serde_value(&test_json!({"name": "owned"}))),
        )]);
        let sources = LocalValueSources {
            owned: &local_vars,
            borrowed: &local_borrowed_vars,
        };
        let scope = VisibleLoopScope { start: 0, end: 2 };

        for path in [
            "global.name",
            "inner.name",
            "inner.fallback",
            "outer.name",
            "borrowed.name",
        ] {
            let state_backed =
                resolve_state_backed_value(path, &loop_vars, scope, sources, state.as_state_ref())
                    .unwrap_or_else(|| panic!("{path} should resolve from immutable state"));
            let resolved =
                resolve_value_from_sources(path, &loop_vars, scope, sources, state.as_state_ref())
                    .unwrap_or_else(|| panic!("{path} should resolve generally"));
            assert_eq!(state_backed.as_str(), resolved.as_str());
            assert!(
                std::ptr::eq(
                    state_backed.as_str().unwrap_or("").as_ptr(),
                    resolved.as_str().unwrap_or("").as_ptr()
                ),
                "{path} resolved from different sources"
            );
        }

        assert!(
            resolve_state_backed_value(
                "owned.name",
                &loop_vars,
                scope,
                sources,
                state.as_state_ref()
            )
            .is_none(),
            "owned local values must use the general resolver"
        );
        assert_eq!(
            resolve_state_backed_value(
                "items.length",
                &loop_vars,
                scope,
                sources,
                state.as_state_ref()
            )
            .and_then(StateRef::as_u64),
            Some(3),
            "synthetic length resolves as a zero-allocation Copy StateRef::Uint"
        );
    }

    #[test]
    fn borrowed_scope_pool_only_retains_spill_storage() {
        let mut pool = Vec::new();
        let mut scope = BorrowedScope::default();
        scope.insert("name", BorrowedScopeValue::Absent);
        recycle_borrowed_scope(&mut pool, scope);
        assert_eq!(pool.capacity(), 0);

        let mut wide = take_borrowed_scope(&mut pool);
        for name in ["a", "b", "c", "d", "e"] {
            wide.insert(name, BorrowedScopeValue::Absent);
        }
        let capacity = wide.overflow.capacity();
        assert!(capacity > 0);
        recycle_borrowed_scope(&mut pool, wide);
        let reused = take_borrowed_scope(&mut pool);
        assert_eq!(reused.overflow.capacity(), capacity);
        assert!(reused.get("a").is_none());
        assert!(reused.get("e").is_none());
    }

    #[test]
    fn borrowed_scope_preserves_inline_overflow_and_replacement_semantics() {
        let values = [
            Value::String("a".to_string()),
            Value::String("b".to_string()),
            Value::String("c".to_string()),
            Value::String("d".to_string()),
            Value::String("e".to_string()),
            Value::String("f".to_string()),
            Value::String("replacement".to_string()),
        ];
        fn as_str<'a>(entry: Option<BorrowedScopeValue<'a>>) -> Option<&'a str> {
            match entry {
                Some(BorrowedScopeValue::Present(v)) => v.as_str(),
                _ => None,
            }
        }
        let mut scope = BorrowedScope::default();
        for (index, name) in ["a", "b", "c", "d", "e", "f"].iter().enumerate() {
            assert!(scope
                .insert(
                    name,
                    BorrowedScopeValue::Present(values[index].as_state_ref())
                )
                .is_none());
        }
        assert_eq!(scope.inline_len, INLINE_SCOPE_SLOTS);
        assert_eq!(scope.overflow.len(), 2);
        assert_eq!(as_str(scope.get("a")), Some("a"));
        assert_eq!(as_str(scope.get("f")), Some("f"));
        assert_eq!(
            as_str(scope.insert("a", BorrowedScopeValue::Present(values[6].as_state_ref()))),
            Some("a")
        );
        assert_eq!(as_str(scope.get("a")), Some("replacement"));
        assert_eq!(as_str(scope.remove("b")), Some("b"));
        assert!(scope.get("b").is_none());
        assert_eq!(as_str(scope.get("f")), Some("f"));
        scope.clear();
        assert!(scope.get("a").is_none());
        assert!(scope.overflow.is_empty());
    }

    // A simple test writer implementation
    struct TestWriter {
        content: RefCell<String>,
        ended: RefCell<bool>,
    }

    impl TestWriter {
        fn new() -> Self {
            Self {
                content: RefCell::new(String::new()),
                ended: RefCell::new(false),
            }
        }

        fn get_content(&self) -> String {
            self.content.borrow().clone()
        }

        fn is_ended(&self) -> bool {
            *self.ended.borrow()
        }
    }

    impl ResponseWriter for TestWriter {
        fn write(&mut self, content: &str) -> Result<()> {
            self.content.borrow_mut().push_str(content);
            Ok(())
        }

        fn end(&mut self) -> Result<()> {
            *self.ended.borrow_mut() = true;
            Ok(())
        }
    }

    #[test]
    fn generated_string_writer_methods_preserve_exact_attribute_output() {
        struct AttributeWriter {
            output: String,
        }

        impl ResponseWriter for AttributeWriter {
            fn write(&mut self, content: &str) -> Result<()> {
                self.output.push_str(content);
                Ok(())
            }

            crate::string_response_writer_methods!(output);

            fn end(&mut self) -> Result<()> {
                Ok(())
            }
        }

        let mut writer = AttributeWriter {
            output: String::new(),
        };
        write_attr(&mut writer, "data-id", "42")
            .unwrap_or_else(|error| panic!("attribute write failed: {error}"));
        writer
            .write_boolean_attribute("disabled")
            .unwrap_or_else(|error| panic!("boolean attribute write failed: {error}"));
        assert_eq!(writer.output, " data-id=\"42\" disabled");
    }

    #[test]
    fn template_attributes_preserve_escaping_and_raw_component_values() -> Result<()> {
        crate::define_string_response_writer!(StringWriter, output);
        crate::define_bytes_response_writer!(BytesWriter, output);

        let values = [
            None,
            Some(Value::Null),
            Some(test_json!(false)),
            Some(test_json!(u64::MAX)),
            Some(test_json!(-0.0)),
            Some(test_json!("é水🙂<&\"'/&amp;")),
            Some(Value::String("é<&\"'/".repeat(1024))),
            Some(test_json!(["<item>", 7])),
            Some(test_json!({ "key": "quoted \"value\"" })),
        ];
        for component_prop in [false, true] {
            let mut attribute = WebUIFragment::attribute_template("data-value", "value-template");
            if let Some(Fragment::Attribute(attribute)) = &mut attribute.fragment {
                attribute.attr_start = component_prop;
            }
            let body = if component_prop {
                WebUIFragment::component("value-host")
            } else {
                WebUIFragment::signal("label", false)
            };
            let protocol = Protocol::new(WebUIProtocol::new(HashMap::from([
                (
                    "index.html".to_owned(),
                    FragmentList {
                        fragments: vec![
                            WebUIFragment::raw("<value-host"),
                            attribute,
                            WebUIFragment::raw(">"),
                            body,
                            WebUIFragment::raw("</value-host>"),
                        ],
                        contains_boundary: false,
                    },
                ),
                (
                    "value-template".to_owned(),
                    FragmentList {
                        fragments: vec![
                            WebUIFragment::raw("prefix/"),
                            WebUIFragment::signal("value", true),
                            WebUIFragment::raw("/suffix&"),
                        ],
                        contains_boundary: false,
                    },
                ),
                (
                    "value-host".to_owned(),
                    FragmentList {
                        fragments: vec![WebUIFragment::signal("dataValue", false)],
                        contains_boundary: false,
                    },
                ),
            ])));
            assert_eq!(std::mem::size_of::<RenderFragmentMetadata>(), 12);
            for value in &values {
                let mut state = test_json!({ "label": "outside<&" });
                if let Some(value) = value {
                    state["value"] = value.clone();
                }
                let rendered = match value {
                    None => Cow::Borrowed(""),
                    Some(Value::String(value)) => Cow::Borrowed(value.as_str()),
                    Some(value) => Cow::Owned(value.to_string()),
                };
                let raw_value = format!("prefix/{rendered}/suffix&");
                let escaped = encode_safe(&raw_value);
                let content = if component_prop {
                    escaped.as_ref()
                } else {
                    "outside&lt;&amp;"
                };
                let expected =
                    format!("<value-host data-value=\"{escaped}\">{content}</value-host>");
                let mut default = TestWriter::new();
                let mut text = StringWriter::with_capacity(expected.len());
                let mut bytes = BytesWriter::with_capacity(expected.len());
                for writer in [
                    &mut default as &mut dyn ResponseWriter,
                    &mut text,
                    &mut bytes,
                ] {
                    WebUIHandler::new().render(
                        &protocol,
                        &state,
                        &RenderOptions::new("index.html", "/"),
                        writer,
                    )?;
                }
                assert_eq!(default.get_content(), expected);
                assert_eq!(text.output, expected);
                assert_eq!(bytes.output, expected.as_bytes());
            }
        }
        Ok(())
    }

    #[test]
    fn template_buffer_reuse_does_not_add_a_large_high_water_mark() {
        let small = String::with_capacity(64);
        assert_eq!(recycle_template_buffer(small, 0).capacity(), 64);

        let large = String::with_capacity(MAX_REUSED_TEMPLATE_CAPACITY * 2);
        assert_eq!(recycle_template_buffer(large, 0).capacity(), 0);

        let existing = String::with_capacity(MAX_REUSED_TEMPLATE_CAPACITY * 2);
        let capacity = existing.capacity();
        assert_eq!(
            recycle_template_buffer(existing, capacity).capacity(),
            capacity
        );
    }

    #[test]
    fn shared_attribute_template_preserves_raw_and_component_rendering() -> Result<()> {
        crate::define_string_response_writer!(BufferedWriter, output);
        let mut component_attribute =
            WebUIFragment::attribute_template("data-value", "shared-template");
        if let Some(Fragment::Attribute(attribute)) = &mut component_attribute.fragment {
            attribute.attr_start = true;
        }
        let protocol = Protocol::new(WebUIProtocol::new(HashMap::from([
            (
                "index.html".to_owned(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<a"),
                        WebUIFragment::attribute_template("title", "shared-template"),
                        WebUIFragment::raw("></a><value-host"),
                        component_attribute,
                        WebUIFragment::raw(">"),
                        WebUIFragment::component("value-host"),
                        WebUIFragment::raw("</value-host><section>"),
                        WebUIFragment::component("shared-template"),
                        WebUIFragment::raw("</section>"),
                    ],
                    contains_boundary: false,
                },
            ),
            (
                "shared-template".to_owned(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("prefix/&"),
                        WebUIFragment::signal("value", false),
                        WebUIFragment::raw("<em>suffix</em>"),
                    ],
                    contains_boundary: false,
                },
            ),
            (
                "value-host".to_owned(),
                FragmentList {
                    fragments: vec![WebUIFragment::signal("dataValue", false)],
                    contains_boundary: false,
                },
            ),
        ])));
        let value = "é<&\"'/";
        let state = test_json!({ "value": value });
        let raw_value = format!("prefix/&{value}<em>suffix</em>");
        let escaped = encode_safe(&raw_value);
        let expected = format!(
            "<a title=\"{escaped}\"></a><value-host data-value=\"{escaped}\">\
             {escaped}</value-host><section>prefix/&{}<em>suffix</em></section>",
            encode_safe(value)
        );
        let mut writer = BufferedWriter::with_capacity(expected.len());
        WebUIHandler::new().render(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )?;
        assert_eq!(writer.output, expected);
        Ok(())
    }

    #[test]
    fn split_template_attribute_stops_at_the_first_writer_error() {
        struct FailAfter {
            writes: usize,
            fail_at: usize,
            ended: bool,
        }

        impl ResponseWriter for FailAfter {
            fn write(&mut self, _content: &str) -> Result<()> {
                self.writes += 1;
                if self.writes == self.fail_at {
                    Err(HandlerError::ClientDisconnected)
                } else {
                    Ok(())
                }
            }

            fn end(&mut self) -> Result<()> {
                self.ended = true;
                Ok(())
            }
        }

        let protocol = Protocol::new(WebUIProtocol::new(HashMap::from([
            (
                "index.html".to_owned(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<a"),
                        WebUIFragment::attribute_template("href", "value-template"),
                        WebUIFragment::raw(">must not be written</a>"),
                    ],
                    contains_boundary: false,
                },
            ),
            (
                "value-template".to_owned(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("prefix/"),
                        WebUIFragment::signal("value", false),
                        WebUIFragment::raw("/suffix"),
                    ],
                    contains_boundary: false,
                },
            ),
        ])));
        let state = test_json!({ "value": "é<&\"'/" });
        let options = RenderOptions::new("index.html", "/");
        let handler = WebUIHandler::new();
        let mut complete = FailAfter {
            writes: 0,
            fail_at: usize::MAX,
            ended: false,
        };
        handler
            .render(&protocol, &state, &options, &mut complete)
            .unwrap();
        assert!(complete.writes > 1);
        assert!(complete.ended);
        for fail_at in 1..complete.writes {
            let mut writer = FailAfter {
                writes: 0,
                fail_at,
                ended: false,
            };
            let result = handler.render(&protocol, &state, &options, &mut writer);
            assert!(matches!(result, Err(HandlerError::ClientDisconnected)));
            assert_eq!(writer.writes, fail_at);
            assert!(!writer.ended);
        }
    }

    #[test]
    fn prepared_graph_resolves_targets_and_canonical_component_prop_names() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment {
                        fragment: Some(Fragment::Attribute(Box::new(WebUIFragmentAttribute {
                            name: ":data-title".to_string(),
                            value: "source".to_string(),
                            complex: true,
                            attr_start: true,
                            ..Default::default()
                        }))),
                    },
                    WebUIFragment::component("prepared-child"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "prepared-child".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::signal("dataTitle", false)],
                contains_boundary: false,
            },
        );
        let protocol = Protocol::new(WebUIProtocol::new(fragments));
        let resolved = protocol.render_fragments().resolve(&protocol);
        let entry = resolved
            .list_by_id("index.html")
            .unwrap_or_else(|| panic!("entry render plan should exist"));
        let child_index = resolved
            .index("prepared-child")
            .unwrap_or_else(|| panic!("component target should be indexed"));
        assert_eq!(entry.component_attr_name(0), Some("dataTitle"));
        assert_eq!(entry.target(1), Some(child_index));
        assert!(!entry.has_routes);
        let source_entry = protocol
            .protocol()
            .fragments
            .get("index.html")
            .unwrap_or_else(|| panic!("source entry should exist"));
        assert!(std::ptr::eq(
            entry.fragments.as_ptr(),
            source_entry.fragments.as_ptr()
        ));

        let state = test_json!({"source": "Prepared"});
        let options = RenderOptions::new("index.html", "/");
        for handler in [
            WebUIHandler::new(),
            WebUIHandler::with_plugin(|| {
                Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
            }),
        ] {
            let mut writer = TestWriter::new();
            assert!(handler
                .render(&protocol, &state, &options, &mut writer)
                .is_ok());
            assert!(writer.get_content().contains("Prepared"));
        }
    }

    #[test]
    fn prepared_graph_records_route_presence_per_fragment_list() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::route("/", "dash-page")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "dash-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("dashboard")],
                contains_boundary: false,
            },
        );
        let protocol = Protocol::new(WebUIProtocol::new(fragments));
        let resolved = protocol.render_fragments().resolve(&protocol);
        let entry = resolved
            .list_by_id("index.html")
            .unwrap_or_else(|| panic!("entry render plan should exist"));
        let page = resolved
            .list_by_id("dash-page")
            .unwrap_or_else(|| panic!("page render plan should exist"));
        // Only lists that actually contain a route pay for the sibling scan.
        assert!(entry.has_routes);
        assert!(!page.has_routes);
    }

    #[test]
    fn prepared_prop_names_match_attribute_to_camel_exactly() {
        // Preparation writes the camelCase conversion straight into the shared
        // arena instead of calling `attribute_to_camel`, which allocates. The two
        // must stay byte-identical, including the irregular lookup-table entries.
        let names = [
            "data-title",
            ":data-title",
            "aria-labelledby",
            "aria-valuemax",
            "readonly",
            "tabindex",
            "class",
            "for",
            "maxlength",
            "novalidate",
            "already-camel",
            "trailing-",
            "-leading",
            "multi-part-attribute-name",
            "single",
            "",
        ];
        for name in names {
            let stripped = name.trim_prefix(':');
            assert_eq!(
                component_attr_name(name),
                webui_protocol::attrs::attribute_to_camel(stripped),
                "prepared name diverged for `{name}`"
            );
        }
    }

    #[test]
    fn prepared_component_prop_names_match_per_branch_stripping() {
        // The render path strips a leading `:` twice on the complex-value branch
        // and once elsewhere. Preparation must reproduce that per branch or a
        // `::`-prefixed binding would change the emitted component prop name.
        let complex = WebUIFragmentAttribute {
            name: "::data-title".to_string(),
            value: "source".to_string(),
            complex: true,
            ..Default::default()
        };
        assert_eq!(component_attr_source(&complex), ":data-title");
        assert_eq!(
            component_attr_name(component_attr_source(&complex)),
            "dataTitle"
        );

        // `raw_value` takes the static branch, which strips only once.
        let raw = WebUIFragmentAttribute {
            raw_value: true,
            ..complex.clone()
        };
        assert_eq!(component_attr_source(&raw), "::data-title");

        // A template attribute returns before the complex branch is reached.
        let templated = WebUIFragmentAttribute {
            template: "tpl".to_string(),
            ..complex.clone()
        };
        assert_eq!(component_attr_source(&templated), "::data-title");

        // An empty value never reaches the complex branch either.
        let empty_value = WebUIFragmentAttribute {
            value: String::new(),
            ..complex.clone()
        };
        assert_eq!(component_attr_source(&empty_value), "::data-title");

        // Ordinary single-colon bindings are unaffected on every branch.
        let ordinary = WebUIFragmentAttribute {
            name: ":data-title".to_string(),
            ..complex
        };
        assert_eq!(component_attr_source(&ordinary), "data-title");
        assert_eq!(
            component_attr_name(component_attr_source(&ordinary)),
            "dataTitle"
        );
    }

    #[test]
    fn render_slots_match_continuation_slots() {
        // The streaming VM reads prepared metadata with the continuation slot
        // directly. That is only sound while both numberings index the same
        // sorted fragment IDs, so pin the invariant here rather than paying for
        // an ID lookup per streamed fragment frame.
        let mut fragments = HashMap::new();
        for id in [
            "index.html",
            "zeta-last",
            "alpha-first",
            "middle-one",
            "middle-two",
        ] {
            fragments.insert(
                id.to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw(id)],
                    contains_boundary: false,
                },
            );
        }
        let protocol = Protocol::new(WebUIProtocol::new(fragments));
        let resolved = protocol.render_fragments().resolve(&protocol);
        for slot in 0..u32::try_from(protocol.protocol().fragments.len())
            .unwrap_or_else(|_| panic!("fragment count fits in u32"))
        {
            let id = protocol
                .fragment_id(slot)
                .unwrap_or_else(|| panic!("slot {slot} should resolve to an ID"));
            assert_eq!(
                resolved.index(id),
                Some(slot as usize),
                "render slot must equal continuation slot for `{id}`"
            );
            assert_eq!(protocol.fragment_slot(id), Some(slot));
        }
    }

    #[test]
    fn prepared_graph_reports_missing_fragments_without_panicking() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("absent-child")],
                contains_boundary: false,
            },
        );
        let protocol = Protocol::new(WebUIProtocol::new(fragments));
        let resolved = protocol.render_fragments().resolve(&protocol);
        let entry = resolved
            .list_by_id("index.html")
            .unwrap_or_else(|| panic!("entry render plan should exist"));
        // An unresolvable reference keeps a `None` target and must not index
        // out of range or silently render an unrelated fragment list.
        assert_eq!(entry.target(0), None);
        assert!(resolved.list_by_id("absent-child").is_none());
        assert!(resolved.list(usize::MAX).is_none());

        let state = test_json!({});
        let options = RenderOptions::new("index.html", "/");
        let mut writer = TestWriter::new();
        match WebUIHandler::new().render(&protocol, &state, &options, &mut writer) {
            Err(HandlerError::MissingFragment(id)) => assert_eq!(id, "absent-child"),
            other => panic!("expected a missing fragment error, got {other:?}"),
        }

        let mut writer = TestWriter::new();
        match WebUIHandler::new().render(
            &protocol,
            &state,
            &RenderOptions::new("absent-entry", "/"),
            &mut writer,
        ) {
            Err(HandlerError::MissingFragment(id)) => assert_eq!(id, "absent-entry"),
            other => panic!("expected a missing entry error, got {other:?}"),
        }
        // Bindings check the entry before sizing an output buffer, so the
        // check must agree with render's own entry lookup.
        assert!(protocol.has_fragment("index.html"));
        assert!(!protocol.has_fragment("absent-entry"));
    }

    #[test]
    fn prepared_graph_lazily_borrows_large_protocol_fragment_lists() {
        let list_count = INLINE_RENDER_FRAGMENT_LISTS * 2 + 1;
        let mut fragments = HashMap::with_capacity(list_count);
        for index in 0..list_count {
            fragments.insert(
                format!("fragment-{index}"),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("content")],
                    contains_boundary: false,
                },
            );
        }
        let protocol = Protocol::new(WebUIProtocol::new(fragments));
        let resolved = protocol.render_fragments().resolve(&protocol);
        // Nothing is materialized until a slot is actually rendered.
        assert!(resolved.cache[0].get().is_none());
        assert!(resolved.spilled.get().is_none());
        assert!(resolved.list(0).is_some());
        assert!(resolved.cache[0].get().is_some());
        // Rendering only inline slots never allocates the spill region.
        assert!(resolved.spilled.get().is_none());
        // Slots past the inline cache spill once, then stay memoized so a deep
        // descent never re-hashes the fragment ID.
        assert!(resolved.list(INLINE_RENDER_FRAGMENT_LISTS).is_some());
        let spilled = resolved
            .spilled
            .get()
            .expect("a slot past the inline cache should allocate the spill region");
        assert_eq!(spilled.len(), list_count - INLINE_RENDER_FRAGMENT_LISTS);
        assert!(spilled[0].get().is_some());
        assert!(resolved.list(list_count - 1).is_some());

        for (id, source) in &protocol.protocol().fragments {
            let prepared = resolved
                .list_by_id(id)
                .unwrap_or_else(|| panic!("render plan should contain {id}"));
            // Borrowed, never duplicated: the prepared list points at protocol storage.
            assert!(std::ptr::eq(
                prepared.fragments.as_ptr(),
                source.fragments.as_ptr()
            ));
        }
    }

    #[test]
    fn lazy_render_index_compiles_only_visited_route_slots_and_supports_concurrent_ssr() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>"),
                    WebUIFragment::signal("}}}webui:head_end", true),
                    WebUIFragment::raw("</head><body>"),
                    WebUIFragment::route("/alpha", "alpha-page"),
                    WebUIFragment::route("/beta", "beta-page"),
                    WebUIFragment::signal("}}}webui:body_end", true),
                    WebUIFragment::raw("</body></html>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "alpha-page".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<section>Alpha:"),
                    WebUIFragment::lazy_if(ConditionExpr::identifier("showAlpha"), "alpha-lazy"),
                    WebUIFragment::raw("</section>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "alpha-lazy".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<span>ALPHA-LAZY</span>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "beta-page".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<section>Beta:"),
                    WebUIFragment::lazy_if(ConditionExpr::identifier("showBeta"), "beta-lazy"),
                    WebUIFragment::raw("</section>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "beta-lazy".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<span>BETA-LAZY</span>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "unused-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<div>UNUSED</div>")],
                contains_boundary: false,
            },
        );

        let raw_proto = WebUIProtocol::new(fragments);
        let bytes = raw_proto.to_protobuf().expect("encode protocol");

        // Verify `from_protobuf_owned` rejects invalid bytes identically to `from_protobuf`.
        assert!(Protocol::from_protobuf_owned(vec![0xff, 0xff, 0xff]).is_err());

        let protocol_owned =
            Protocol::from_protobuf_owned(bytes.clone()).expect("from_protobuf_owned");
        let protocol_borrowed = Protocol::from_protobuf(&bytes).expect("from_protobuf");

        // Construction must not eagerly compile any render fragment slots.
        assert_eq!(
            protocol_owned.render_fragments().initialized_slot_count(),
            0
        );
        assert_eq!(
            protocol_borrowed
                .render_fragments()
                .initialized_slot_count(),
            0
        );

        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let alpha_state = test_json!({"showAlpha": true, "showBeta": false});
        let beta_state = test_json!({"showAlpha": false, "showBeta": true});

        // Rendering `/alpha` only initializes slots reached by `/alpha`, leaving
        // `/beta` and `unused-page` completely uninitialized.
        let mut expected_alpha = TestWriter::new();
        handler
            .render(
                &protocol_owned,
                &alpha_state,
                &RenderOptions::new("index.html", "/alpha"),
                &mut expected_alpha,
            )
            .expect("render /alpha");
        let alpha_html = expected_alpha.get_content().to_string();
        assert!(alpha_html.contains("Alpha:"));
        assert!(alpha_html.contains("ALPHA-LAZY"));
        assert!(!alpha_html.contains("Beta:"));
        assert_eq!(
            protocol_owned.render_fragments().initialized_slot_count(),
            3,
            "only index.html, alpha-page, and alpha-lazy should compile on /alpha"
        );

        // Concurrent multi-threaded renders + partial renders against one shared
        // Protocol must stay lock-free, race-free, and byte-identical.
        let shared = std::sync::Arc::new(protocol_borrowed);
        let expected_beta = {
            let mut w = TestWriter::new();
            handler
                .render(
                    &protocol_owned,
                    &beta_state,
                    &RenderOptions::new("index.html", "/beta"),
                    &mut w,
                )
                .expect("render /beta");
            w.get_content().to_string()
        };
        assert!(expected_beta.contains("BETA-LAZY"));
        let expected_partial_alpha = protocol_owned
            .render_partial(alpha_state.clone(), "index.html", "/alpha", "")
            .expect("partial /alpha");
        let expected_partial_beta = protocol_owned
            .render_partial(beta_state.clone(), "index.html", "/beta", "")
            .expect("partial /beta");

        std::thread::scope(|scope| {
            for worker in 0..8 {
                let proto = std::sync::Arc::clone(&shared);
                let h = WebUIHandler::with_plugin(|| {
                    Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
                });
                let a_state = alpha_state.clone();
                let b_state = beta_state.clone();
                let exp_a = alpha_html.as_str();
                let exp_b = expected_beta.as_str();
                let exp_pa = expected_partial_alpha.as_str();
                let exp_pb = expected_partial_beta.as_str();
                scope.spawn(move || {
                    for iter in 0..8 {
                        let use_alpha = (worker + iter) % 2 == 0;
                        let (path, state, exp_html, exp_partial) = if use_alpha {
                            ("/alpha", &a_state, exp_a, exp_pa)
                        } else {
                            ("/beta", &b_state, exp_b, exp_pb)
                        };
                        let mut writer = TestWriter::new();
                        h.render(
                            &proto,
                            state,
                            &RenderOptions::new("index.html", path),
                            &mut writer,
                        )
                        .expect("concurrent render");
                        assert_eq!(writer.get_content(), exp_html);
                        let partial = proto
                            .render_partial(state.clone(), "index.html", path, "")
                            .expect("concurrent partial");
                        assert_eq!(partial, exp_partial);
                    }
                });
            }
        });
        // `unused-page` was never visited by any thread and remains uncompiled.
        assert_eq!(shared.render_fragments().initialized_slot_count(), 5);
    }

    #[test]
    fn test_handle_signal() {
        // Create a protocol with a signal
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("Hello, "),
                    WebUIFragment::signal("name", false),
                    WebUIFragment::raw("!"),
                ],
                contains_boundary: false,
            },
        );

        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"name": "WebUI"});

        // Create a test writer
        let mut writer = TestWriter::new();

        // Handle the protocol
        assert!(
            handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer
            )
            .is_ok(),
            "Failed to handle signal protocol"
        );

        // Check the output
        assert_eq!(writer.get_content(), "Hello, WebUI!");
        assert!(writer.is_ended());
    }

    #[test]
    fn test_handle_for_loop() {
        // Create a protocol with a for loop
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("People: "),
                    WebUIFragment::for_loop("person", "people", "person-item"),
                ],
                contains_boundary: false,
            },
        );

        fragments.insert(
            "person-item".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::signal("person.name", false),
                    WebUIFragment::raw(", "),
                ],
                contains_boundary: false,
            },
        );

        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({
            "people": [
                {"name": "Alice"},
                {"name": "Bob"},
                {"name": "Charlie"}
            ]
        });

        // Create a test writer
        let mut writer = TestWriter::new();

        // Handle the protocol
        assert!(
            handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer
            )
            .is_ok(),
            "Failed to handle for loop protocol"
        );

        // Check the output
        assert_eq!(writer.get_content(), "People: Alice, Bob, Charlie, ");
        assert!(writer.is_ended());
    }

    #[test]
    fn test_handle_if_condition() {
        // Create a protocol with an if condition
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("Status: "),
                    WebUIFragment::if_cond(
                        webui_protocol::ConditionExpr::identifier("isActive"),
                        "active-content",
                    ),
                    WebUIFragment::raw("End"),
                ],
                contains_boundary: false,
            },
        );

        fragments.insert(
            "active-content".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("Active")],
                contains_boundary: false,
            },
        );

        let protocol = WebUIProtocol::new(fragments);

        // Test with isActive = true
        let state_true = test_json!({"isActive": true});
        let mut writer_true = TestWriter::new();
        assert!(
            handle(
                &protocol,
                &state_true,
                &RenderOptions::new("index.html", "/"),
                &mut writer_true
            )
            .is_ok(),
            "Failed to handle if condition (true case)"
        );
        assert_eq!(writer_true.get_content(), "Status: ActiveEnd");
        assert!(writer_true.is_ended());

        // Test with isActive = false
        let state_false = test_json!({"isActive": false});
        let mut writer_false = TestWriter::new();
        assert!(
            handle(
                &protocol,
                &state_false,
                &RenderOptions::new("index.html", "/"),
                &mut writer_false
            )
            .is_ok(),
            "Failed to handle if condition (false case)"
        );
        assert_eq!(writer_false.get_content(), "Status: End");
        assert!(writer_false.is_ended());
    }

    #[test]
    fn missing_identifier_is_falsy_before_negation_in_global_and_loop_scopes() {
        let source = r#"<if condition="missingTopLevel">top-positive</if><if condition="!missingTopLevel">top-negated</if><for each="item in items"><if condition="item.searchPresentation"><mark>{{item.label}}</mark></if><if condition="!item.searchPresentation"><span>{{item.label}}</span></if></for>"#;
        let mut parser = HtmlParser::new();
        parser
            .parse("index.html", source)
            .expect("parse missing-path condition fixture");
        let protocol = WebUIProtocol::new(parser.into_fragment_records());
        let state = test_json!({
            "items": [
                {"label": "Normal"},
                {"label": "Search", "searchPresentation": true}
            ]
        });
        let mut writer = TestWriter::new();

        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .expect("render missing-path condition fixture");

        assert_eq!(
            writer.get_content(),
            "top-negated<span>Normal</span><mark>Search</mark>"
        );
    }

    #[test]
    fn native_dynamic_attribute_does_not_leak_into_next_component() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "title".into(),
                                value: "nativeTitle".into(),
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw("></div><my-comp>"),
                    WebUIFragment::component("my-comp"),
                    WebUIFragment::raw("</my-comp>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-comp".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::signal("title", false)],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({
            "nativeTitle": "native",
            "title": "global"
        });
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap_or_else(|error| panic!("render failed: {error}"));
        assert_eq!(
            writer.get_content(),
            "<div title=\"native\"></div><my-comp>global</my-comp>"
        );
    }

    #[test]
    fn test_handle_component() {
        // Create a protocol with a component
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("Component: "),
                    WebUIFragment::component("my-component"),
                ],
                contains_boundary: false,
            },
        );

        fragments.insert(
            "my-component".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<div>Component Content</div>")],
                contains_boundary: false,
            },
        );

        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({});

        // Create a test writer
        let mut writer = TestWriter::new();

        // Handle the protocol
        assert!(
            handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer
            )
            .is_ok(),
            "Failed to handle component protocol"
        );

        // Check the output
        assert_eq!(
            writer.get_content(),
            "Component: <div>Component Content</div>"
        );
        assert!(writer.is_ended());
    }

    #[test]
    fn test_missing_fragment() {
        // Create a protocol with a missing fragment reference
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("missing-component")],
                contains_boundary: false,
            },
        );

        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({});

        // Create a test writer
        let mut writer = TestWriter::new();

        // Handle the protocol
        let result = handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        );

        // Expect an error
        assert!(result.is_err());
        if let Err(HandlerError::MissingFragment(fragment_id)) = result {
            assert_eq!(fragment_id, "missing-component");
        } else {
            panic!("Expected MissingFragment error");
        }
    }

    #[test]
    fn test_missing_signal_renders_empty() {
        // A signal referencing a field absent from state should render as empty
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("Hello, "),
                    WebUIFragment::signal("missing_field", false),
                    WebUIFragment::raw("!"),
                ],
                contains_boundary: false,
            },
        );

        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({});

        let mut writer = TestWriter::new();

        assert!(
            handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer
            )
            .is_ok(),
            "Missing signal should not produce an error"
        );

        assert_eq!(writer.get_content(), "Hello, !");
        assert!(writer.is_ended());
    }

    // ── Boolean attribute rendering tests ─────────────────────────────

    #[test]
    fn test_boolean_attr_multiple() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<input type=\"checkbox\""),
                    WebUIFragment::attribute_boolean(
                        "checked",
                        ConditionExpr::identifier("checked"),
                    ),
                    WebUIFragment::attribute_boolean(
                        "disabled",
                        ConditionExpr::identifier("disabled"),
                    ),
                    WebUIFragment::raw(">"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"checked": true, "disabled": false});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(writer.get_content(), "<input type=\"checkbox\" checked>");
    }

    // ── Simple attribute rendering tests ──────────────────────────────

    #[test]
    fn whole_value_attribute_preserves_carriage_returns_through_handle() -> Result<()> {
        let mut parser = HtmlParser::new();
        parser
            .parse(
                "index.html",
                concat!(
                    r#"<input value="{{text}}" data-value="{{text}}">"#,
                    r#"<div value="{{text}}" data-value="{{text}}"></div>"#,
                ),
            )
            .expect("parse carriage-return attribute fixture");
        let protocol = WebUIProtocol::new(parser.into_fragment_records());
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &test_json!({ "text": "a\r\nb" }),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )?;
        assert_eq!(
            writer.get_content(),
            concat!(
                "<input value=\"a&#13;\nb\" data-value=\"a\r\nb\">",
                "<div value=\"a&#13;\nb\" data-value=\"a\r\nb\"></div>",
            )
        );
        Ok(())
    }

    #[test]
    fn native_property_bindings_emit_ssr_defaults() -> Result<()> {
        let mut parser = HtmlParser::new();
        parser
            .parse(
                "index.html",
                concat!(
                    r#"<input type="text" :value="{{text}}" :read-only="{{locked}}">"#,
                    r#"<input type="checkbox" :checked="{{done}}" :indeterminate="{{mixed}}">"#,
                    r#"<textarea :value="{{note}}"></textarea>"#,
                    r#"<textarea :value="{{emptyNote}}"></textarea>"#,
                    r#"<select :multiple="{{multi}}">"#,
                    r#"<option value="a" :selected="{{choice == 'a'}}">A</option>"#,
                    r#"<option value="b" :selected="{{choice == 'b'}}">B</option>"#,
                    r#"</select>"#,
                ),
            )
            .expect("parse native property fixture");
        let protocol = WebUIProtocol::new(parser.into_fragment_records());
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &test_json!({
                "text": "a\r\nb",
                "locked": true,
                "done": true,
                "mixed": true,
                "note": "\n<note & \"quote\">",
                "emptyNote": "",
                "multi": false,
                "choice": "b",
            }),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )?;
        assert_eq!(
            writer.get_content(),
            concat!(
                "<input type=\"text\" value=\"a&#13;\nb\" readonly>",
                "<input type=\"checkbox\" checked>",
                "<textarea>\n\n&lt;note &amp; &quot;quote&quot;&gt;</textarea>",
                "<textarea>\n</textarea>",
                "<select>",
                "<option value=\"a\">A</option>",
                "<option value=\"b\" selected>B</option>",
                "</select>",
            )
        );
        Ok(())
    }

    #[test]
    fn test_dynamic_attribute_preserves_nullish_and_falsy_values() -> Result<()> {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<input"),
                    WebUIFragment::attribute("pattern", "pattern"),
                    WebUIFragment::raw(">"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);

        for (state, expected) in [
            (test_json!({}), "<input>"),
            (test_json!({"pattern": null}), "<input>"),
            (test_json!({"pattern": ""}), "<input pattern=\"\">"),
            (test_json!({"pattern": 0}), "<input pattern=\"0\">"),
            (test_json!({"pattern": false}), "<input pattern=\"false\">"),
            (
                test_json!({"pattern": "[a-z]+"}),
                "<input pattern=\"[a-z]+\">",
            ),
        ] {
            let mut writer = TestWriter::new();
            handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )?;
            assert_eq!(writer.get_content(), expected, "state: {state}");
        }
        Ok(())
    }

    #[test]
    fn test_dynamic_attribute_omission_preserves_component_props() -> Result<()> {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<my-input"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "pattern".into(),
                                value: "constraint".into(),
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("my-input"),
                    WebUIFragment::raw("</my-input>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-input".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<input"),
                    WebUIFragment::attribute("pattern", "pattern"),
                    WebUIFragment::raw(">"),
                    WebUIFragment::signal("pattern", false),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);

        for (state, expected) in [
            (test_json!({}), "<my-input><input></my-input>"),
            (
                test_json!({"constraint": null}),
                "<my-input><input>null</my-input>",
            ),
            (
                test_json!({"pattern": "global"}),
                "<my-input><input></my-input>",
            ),
            (
                test_json!({"constraint": ""}),
                "<my-input pattern=\"\"><input pattern=\"\"></my-input>",
            ),
            (
                test_json!({"constraint": 0}),
                "<my-input pattern=\"0\"><input pattern=\"0\">0</my-input>",
            ),
            (
                test_json!({"constraint": false}),
                "<my-input pattern=\"false\"><input pattern=\"false\">false</my-input>",
            ),
            (
                test_json!({"constraint": "[a-z]+"}),
                "<my-input pattern=\"[a-z]+\"><input pattern=\"[a-z]+\">[a-z]+</my-input>",
            ),
        ] {
            let mut writer = TestWriter::new();
            handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )?;
            assert_eq!(writer.get_content(), expected, "state: {state}");
        }
        Ok(())
    }

    #[test]
    fn scope_entries_preserve_niche_layout() {
        assert_eq!(
            std::mem::size_of::<ScopeEntry>(),
            std::mem::size_of::<OwnedValue>(),
            "ScopeEntry should use OwnedValue's discriminant niche with zero size growth"
        );
        assert_eq!(
            std::mem::size_of::<BorrowedScopeValue<'_>>(),
            std::mem::size_of::<StateRef<'_>>(),
            "BorrowedScopeValue should use StateRef's discriminant niche with zero size growth"
        );
        assert_eq!(
            std::mem::size_of::<Option<BorrowedScopeValue<'_>>>(),
            std::mem::size_of::<StateRef<'_>>(),
            "Option<BorrowedScopeValue> should fit inside StateRef's discriminant niche"
        );
    }

    #[test]
    fn test_missing_host_binding_forwards_as_shadowed_absent() -> Result<()> {
        // Parent passes missing bindings `<mai-link href="{{missingUrl}}" download="{{missingDownload}}">`.
        // Inside `<mai-link>`, `<a href="{{href}}" download="{{download}}">` must omit both attributes,
        // `{{href}}` must render empty (never "null"), conditions must see missing (not `""`),
        // dotted sub-paths and `<for>` collections must not leak outer global state, and explicit
        // `""` / `0` / `false` / `null` must retain their exact semantics.
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<mai-link"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "href".into(),
                                value: "missingUrl".into(),
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "download".into(),
                                value: "missingDownload".into(),
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "tags".into(),
                                value: "missingTags".into(),
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("mai-link"),
                    WebUIFragment::raw("</mai-link>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mai-link".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<a"),
                    WebUIFragment::attribute("href", "href"),
                    WebUIFragment::attribute("download", "download"),
                    WebUIFragment::attribute_template("data-href", "mixed-href"),
                    WebUIFragment::raw(">"),
                    WebUIFragment::signal("href", false),
                    WebUIFragment::signal("href.nested", false),
                    WebUIFragment::raw("</a>"),
                    WebUIFragment::if_cond(ConditionExpr::identifier("href"), "if-truthy"),
                    WebUIFragment::if_cond(
                        ConditionExpr::negated(ConditionExpr::identifier("href")),
                        "if-falsy",
                    ),
                    WebUIFragment::if_cond(
                        ConditionExpr::predicate("href", ComparisonOperator::Equal, "''"),
                        "if-eq-empty",
                    ),
                    WebUIFragment::for_loop("entry", "tags", "tags-loop"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mixed-href".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("pre-"),
                    WebUIFragment::signal("href", false),
                    WebUIFragment::raw("-post"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "if-truthy".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("[T]")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "if-falsy".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("[F]")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "if-eq-empty".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("[EMPTY]")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "tags-loop".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<i>"),
                    WebUIFragment::signal("entry", false),
                    WebUIFragment::raw("</i>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = Protocol::new(WebUIProtocol::new(fragments));
        let handler = WebUIHandler::new();

        for (state, expected) in [
            (
                test_json!({}),
                "<mai-link><a data-href=\"pre--post\"></a>[F]</mai-link>",
            ),
            (
                test_json!({
                    "href": "https://global.example",
                    "download": "global.txt",
                    "tags": ["leaked-a", "leaked-b"]
                }),
                "<mai-link><a data-href=\"pre--post\"></a>[F]</mai-link>",
            ),
            (
                test_json!({
                    "href": {"nested": "leaked-nested"}
                }),
                "<mai-link><a data-href=\"pre--post\"></a>[F]</mai-link>",
            ),
            (
                test_json!({"missingUrl": "", "missingDownload": ""}),
                "<mai-link href=\"\" download=\"\"><a href=\"\" download=\"\" data-href=\"pre--post\"></a>[F][EMPTY]</mai-link>",
            ),
            (
                test_json!({"missingUrl": 0, "missingDownload": false}),
                "<mai-link href=\"0\" download=\"false\"><a href=\"0\" download=\"false\" data-href=\"pre-0-post\">0</a>[F]</mai-link>",
            ),
            (
                test_json!({"missingUrl": null, "missingDownload": null}),
                "<mai-link><a data-href=\"pre-null-post\">null</a>[F]</mai-link>",
            ),
            (
                test_json!({"missingUrl": "docs", "missingDownload": "guide.pdf"}),
                "<mai-link href=\"docs\" download=\"guide.pdf\"><a href=\"docs\" download=\"guide.pdf\" data-href=\"pre-docs-post\">docs</a>[T]</mai-link>",
            ),
        ] {
            let mut writer = TestWriter::new();
            handler.render(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )?;
            assert_eq!(writer.get_content(), expected, "state: {state}");
        }
        Ok(())
    }

    #[test]
    fn test_missing_host_binding_multi_level_forwarding_and_loop_restore() -> Result<()> {
        // Multi-level forwarding: `<outer-link href="{{missing}}">` -> `<inner-link href="{{href}}">`
        // plus an inner `<for each="href in items">` that temporarily shadows and restores `href`,
        // plus a complex binding `:items="{{missingItems}}"` shadowing global `items`.
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<outer-link"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "href".into(),
                                value: "missing".into(),
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: ":items".into(),
                                value: "missingItems".into(),
                                complex: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("outer-link"),
                    WebUIFragment::raw("</outer-link>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "outer-link".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<inner-link"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "href".into(),
                                value: "href".into(),
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("inner-link"),
                    WebUIFragment::raw("</inner-link>"),
                    WebUIFragment::for_loop("x", "items", "outer-items"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "outer-items".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<li>"),
                    WebUIFragment::signal("x", false),
                    WebUIFragment::raw("</li>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "inner-link".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::for_loop("href", "loopLinks", "inner-loop"),
                    WebUIFragment::raw("<a"),
                    WebUIFragment::attribute("href", "href"),
                    WebUIFragment::raw(">"),
                    WebUIFragment::signal("href", false),
                    WebUIFragment::raw("</a>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "inner-loop".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<em>"),
                    WebUIFragment::signal("href", false),
                    WebUIFragment::raw("</em>"),
                ],
                contains_boundary: false,
            },
        );

        let protocol = Protocol::new(WebUIProtocol::new(fragments));
        let handler = WebUIHandler::new();

        // Global `href` and `items` must stay shadowed across both levels and after the inner loop.
        let mut writer = TestWriter::new();
        handler.render(
            &protocol,
            &test_json!({
                "href": "https://global.example",
                "items": ["global-item"],
                "loopLinks": ["one", "two"]
            }),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )?;
        assert_eq!(
            writer.get_content(),
            "<outer-link><inner-link><em>one</em><em>two</em><a></a></inner-link></outer-link>"
        );

        // Explicit `""` forwards through both levels and remains rendered after the inner loop.
        let mut writer = TestWriter::new();
        handler.render(
            &protocol,
            &test_json!({
                "missing": "",
                "missingItems": ["ok"],
                "loopLinks": ["one"]
            }),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )?;
        assert_eq!(
            writer.get_content(),
            "<outer-link href=\"\"><inner-link href=\"\"><em>one</em><a href=\"\"></a></inner-link><li>ok</li></outer-link>"
        );
        Ok(())
    }

    #[test]
    fn test_lazy_selection_respects_shadowed_absent_host_binding() -> Result<()> {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<lazy-link"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "href".into(),
                                value: "missingUrl".into(),
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("lazy-link"),
                    WebUIFragment::raw("</lazy-link>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "lazy-link".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment {
                        fragment: Some(Fragment::IfCond(Box::new(
                            webui_protocol::WebUIFragmentIf {
                                condition: Some(ConditionExpr::identifier("href")),
                                fragment_id: "lazy-truthy".into(),
                                lazy: true,
                            },
                        ))),
                    },
                    WebUIFragment {
                        fragment: Some(Fragment::IfCond(Box::new(
                            webui_protocol::WebUIFragmentIf {
                                condition: Some(ConditionExpr::negated(ConditionExpr::identifier(
                                    "href",
                                ))),
                                fragment_id: "lazy-falsy".into(),
                                lazy: true,
                            },
                        ))),
                    },
                    WebUIFragment {
                        fragment: Some(Fragment::IfCond(Box::new(
                            webui_protocol::WebUIFragmentIf {
                                condition: Some(ConditionExpr::predicate(
                                    "href",
                                    ComparisonOperator::Equal,
                                    "''",
                                )),
                                fragment_id: "lazy-eq-empty".into(),
                                lazy: true,
                            },
                        ))),
                    },
                ],
                contains_boundary: false,
            },
        );
        for id in ["lazy-truthy", "lazy-falsy", "lazy-eq-empty"] {
            fragments.insert(
                id.to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw(id)],
                    contains_boundary: false,
                },
            );
        }

        let protocol = Protocol::new(WebUIProtocol::new(fragments));
        let lazy_index = protocol
            .lazy_index()
            .unwrap_or_else(|| panic!("protocol with lazy <if> should build LazyIndex"));
        let render = protocol.render_fragments().resolve(&protocol);

        // Missing binding shadows global `href` and does NOT equal `""`.
        let state = test_json!({"href": "https://global.example"});
        let active = lazy::select(lazy::SelectionInput {
            protocol: protocol.protocol(),
            render: &render,
            index: lazy_index,
            state: state.as_state_ref(),
            entry: "index.html",
            request_path: "/",
            routes: protocol.route_index(),
        })?;
        assert!(active.contains("lazy-falsy"));
        assert!(!active.contains("lazy-truthy"));
        assert!(!active.contains("lazy-eq-empty"));

        // Explicit `""` still satisfies `href == ''`.
        let empty_state = test_json!({"missingUrl": ""});
        let active_empty = lazy::select(lazy::SelectionInput {
            protocol: protocol.protocol(),
            render: &render,
            index: lazy_index,
            state: empty_state.as_state_ref(),
            entry: "index.html",
            request_path: "/",
            routes: protocol.route_index(),
        })?;
        assert!(active_empty.contains("lazy-falsy"));
        assert!(active_empty.contains("lazy-eq-empty"));
        assert!(!active_empty.contains("lazy-truthy"));
        Ok(())
    }

    // ── Dynamic attribute escaping for non-string JSON types ─────────

    #[test]
    fn test_attribute_array_value_is_escaped() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<a"),
                    WebUIFragment::attribute("href", "value"),
                    WebUIFragment::raw(">demo</a>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"value": ["\" autofocus onfocus=alert(1) x=\""]});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        let content = writer.get_content();
        // All inner double quotes must be entity-escaped so that the
        // browser never sees a second attribute boundary.
        assert!(
            content.contains("&quot;"),
            "Double quotes inside attribute value must be escaped: {content}"
        );
        // The href attribute value must be a single contiguous quoted
        // string — no extra attributes should appear.
        assert_eq!(
            content.matches("=\"").count(),
            1,
            "Only one attribute assignment expected: {content}"
        );
    }

    #[test]
    fn test_attribute_object_value_is_escaped() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div"),
                    WebUIFragment::attribute("data-cfg", "cfg"),
                    WebUIFragment::raw("></div>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"cfg": {"key": "\" onfocus=alert(1) x=\""}});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        let content = writer.get_content();
        assert!(
            content.contains("&quot;"),
            "Double quotes inside attribute value must be escaped: {content}"
        );
        assert_eq!(
            content.matches("=\"").count(),
            1,
            "Only one attribute assignment expected: {content}"
        );
    }

    // ── Template attribute rendering tests ────────────────────────────

    #[test]
    fn test_mixed_attribute_template() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<input"),
                    WebUIFragment::attribute_template("value", "attr-1"),
                    WebUIFragment::raw(">"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "attr-1".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("hello "),
                    WebUIFragment::signal("item", false),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"item": "world"});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(writer.get_content(), "<input value=\"hello world\">");
    }

    // ── Raw signal rendering test ─────────────────────────────────────

    #[test]
    fn test_raw_signal_not_escaped() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::signal("html", false),
                    WebUIFragment::signal("html", true),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"html": "<strong>hi</strong>"});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "&lt;strong&gt;hi&lt;&#x2F;strong&gt;<strong>hi</strong>"
        );
    }

    // ── Nested for loop tests ─────────────────────────────────────────

    fn render_named_for(template: &str, state: &Value) -> String {
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        parser.parse("index.html", template).unwrap();
        let protocol = Protocol::new(WebUIProtocol::new(parser.into_fragment_records()));
        let mut writer = TestWriter::new();
        WebUIHandler::new()
            .render(
                &protocol,
                state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
        writer.get_content()
    }

    #[test]
    fn named_for_renders_the_issue_tree_and_restores_shadowed_items() {
        let source = r#"<ul><for each="child in items" id="tree-item"><li>{{child.name}}</li><if condition="{{child.children}}"><ul><for id="tree-item" each="child in child.children" /></ul></if><i>{{child.name}}</i></for></ul><b>{{child.name}}</b>"#;
        let state = test_json!({
            "child": { "name": "global" },
            "items": [
                { "name": "Colors", "children": [{ "name": "Ali" }, { "name": "Alice" }, { "name": "Bob" }] },
                { "name": "Name", "children": [] },
                { "name": "Hobbies", "children": [{ "name": "Sports", "children": [{ "name": "Futbol" }, { "name": "Cricket" }] }] }
            ]
        });
        assert_eq!(render_named_for(source, &state), "<ul><li>Colors</li><ul><li>Ali</li><i>Ali</i><li>Alice</li><i>Alice</i><li>Bob</li><i>Bob</i></ul><i>Colors</i><li>Name</li><i>Name</i><li>Hobbies</li><ul><li>Sports</li><ul><li>Futbol</li><i>Futbol</i><li>Cricket</li><i>Cricket</i></ul><i>Sports</i></ul><i>Hobbies</i></ul><b>global</b>");
    }

    #[test]
    fn named_for_missing_and_empty_children_stop_recursion_without_an_if() {
        let source = r#"<for id="tree" each="item in items">{{item.name}}<for id="tree" each="item in item.children" />{{item.name}}</for>"#;
        let state = test_json!({
            "items": [{ "name": "a", "children": [{ "name": "b" }, { "name": "c", "children": [] }] }]
        });
        assert_eq!(render_named_for(source, &state), "abbcca");
        assert_eq!(render_named_for(source, &test_json!({"items": []})), "");
    }

    #[test]
    fn named_for_forward_and_mutual_references_follow_finite_data() {
        let source = r#"<for id="a" each="item in items" /><for id="a" each="item in empty"><b>{{item.name}}</b><for id="b" each="item in item.children" /></for><for id="b" each="item in empty"><i>{{item.name}}</i><for id="a" each="item in item.children" /></for>"#;
        let state = test_json!({
            "items": [{ "name": "a", "children": [{ "name": "b", "children": [{ "name": "c" }] }] }],
            "empty": []
        });
        assert_eq!(render_named_for(source, &state), "<b>a</b><i>b</i><b>c</b>");
    }

    #[test]
    fn named_for_preserves_enclosing_scope_and_escapes_nested_values() {
        let source = r#"<for each="group in groups"><for id="tree" each="item in group.items">{{group.name}}:{{item.name}};<for id="tree" each="item in item.children" /></for></for>"#;
        let state = test_json!({
            "groups": [
                { "name": "one", "items": [{ "name": "<root>", "children": [{ "name": "&leaf" }] }] },
                { "name": "two", "items": [{ "name": "last" }] }
            ]
        });
        assert_eq!(
            render_named_for(source, &state),
            "one:&lt;root&gt;;one:&amp;leaf;two:last;"
        );
    }

    #[test]
    fn named_for_non_array_collection_returns_the_existing_type_error() {
        let mut parser = HtmlParser::new();
        parser.parse("index.html", r#"<for id="tree" each="item in items"><for id="tree" each="item in item.children" /></for>"#).unwrap();
        let protocol = Protocol::new(WebUIProtocol::new(parser.into_fragment_records()));
        let mut writer = TestWriter::new();
        let error = WebUIHandler::new()
            .render(
                &protocol,
                &test_json!({"items": [{"children": 1}]}),
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap_err();
        assert!(matches!(error, HandlerError::TypeError(_)));
    }

    #[test]
    fn test_nested_for_with_global_state() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::for_loop("outerItem", "outerItems", "outerTemplate"),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "outerTemplate".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::signal("globalOuter", false),
                    WebUIFragment::for_loop("innerItem", "outerItem.innerItems", "innerTemplate"),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "innerTemplate".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<span>"),
                    WebUIFragment::signal("innerItem.name", false),
                    WebUIFragment::signal("globalInner", false),
                    WebUIFragment::raw("</span>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({
            "globalOuter": "GO",
            "globalInner": "GI",
            "outerItems": [
                {"innerItems": [{"name": "Item1"}, {"name": "Item2"}]},
                {"innerItems": [{"name": "Item3"}, {"name": "Item4"}]}
            ]
        });
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<div><div>GO<span>Item1GI</span><span>Item2GI</span></div><div>GO<span>Item3GI</span><span>Item4GI</span></div></div>"
        );
    }

    // ── For + If state scoping tests ──────────────────────────────────

    #[test]
    fn test_if_in_for_uses_local_state() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::for_loop("item", "items", "item-tpl")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "item-tpl".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::if_cond(
                    ConditionExpr::identifier("item.visible"),
                    "visible-tpl",
                )],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "visible-tpl".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::signal("item.name", false)],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"items": [{"name": "Show", "visible": true}, {"name": "Hide", "visible": false}]});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(writer.get_content(), "Show");
    }

    #[test]
    fn test_for_if_local_overrides_global() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::for_loop("item", "items", "item-tpl")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "item-tpl".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::if_cond(
                    ConditionExpr::identifier("item.flag"),
                    "show-tpl",
                )],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "show-tpl".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("yes")],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        // Global flag is true, but local item.flag is false for second item
        let state = test_json!({"flag": true, "items": [{"flag": true}, {"flag": false}]});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(writer.get_content(), "yes");
    }

    // ── Component attribute state tests ───────────────────────────────

    #[test]
    fn html_component_inputs_forward_flags_and_aria_without_javascript_metadata() {
        let cases = [
            (
                r#"<my-drawer open aria-label="Canvas information"></my-drawer>"#,
                test_json!({}),
                r#"<dialog open aria-label="Canvas information"></dialog>"#,
            ),
            (
                r#"<my-drawer ?open="{{open}}" aria-label="Canvas information"></my-drawer>"#,
                test_json!({"open": true}),
                r#"<dialog open aria-label="Canvas information"></dialog>"#,
            ),
            (
                r#"<my-drawer ?open="{{open}}" aria-label="Canvas information"></my-drawer>"#,
                test_json!({"open": false}),
                r#"<dialog aria-label="Canvas information"></dialog>"#,
            ),
            (
                r#"<my-drawer aria-label=""></my-drawer>"#,
                test_json!({"ariaLabel": "Fallback"}),
                r#"<dialog aria-label=""></dialog>"#,
            ),
            (
                r#"<my-drawer open aria-label="Canvas &amp; information"></my-drawer>"#,
                test_json!({}),
                r#"<dialog open aria-label="Canvas &amp; information"></dialog>"#,
            ),
        ];
        for (input, state, expected) in cases {
            let mut parser = HtmlParser::with_options(DomStrategy::Light);
            parser
                .component_registry_mut()
                .register_component(ComponentRegistration::new(
                    "my-drawer",
                    r#"<dialog ?open="{{open}}" aria-label="{{ariaLabel}}"></dialog>"#,
                    None,
                    true,
                ))
                .unwrap();
            parser.parse("index.html", input).unwrap();
            let protocol = WebUIProtocol::new(parser.into_fragment_records());
            let mut writer = TestWriter::new();
            handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
            assert!(
                writer.get_content().contains(expected),
                "{input}: {}",
                writer.get_content()
            );
        }
    }

    #[test]
    fn test_component_attr_state_simple() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<my-comp"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "title".into(),
                                value: "Attribute Title".into(),
                                attr_start: true,
                                raw_value: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("my-comp"),
                    WebUIFragment::raw("</my-comp>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-comp".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<span>"),
                    WebUIFragment::signal("title", false),
                    WebUIFragment::raw("</span>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"title": "Global Title"});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<my-comp title=\"Attribute Title\"><span>Attribute Title</span></my-comp>"
        );
    }

    #[test]
    fn test_component_attr_state_template() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<my-comp"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "title".into(),
                                template: "title-attr".into(),
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("my-comp"),
                    WebUIFragment::raw("</my-comp>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "title-attr".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("hello "),
                    WebUIFragment::signal("item", false),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-comp".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<span>"),
                    WebUIFragment::signal("title", false),
                    WebUIFragment::raw("</span>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"item": "<world>"});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<my-comp title=\"hello &lt;world&gt;\"><span>hello &lt;world&gt;</span></my-comp>"
        );
    }

    #[test]
    fn test_component_attr_camel_case() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<my-comp"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "data-title".into(),
                                template: "dt-attr".into(),
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("my-comp"),
                    WebUIFragment::raw("</my-comp>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "dt-attr".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("prefix "),
                    WebUIFragment::signal("item", false),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-comp".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<span>"),
                    WebUIFragment::signal("dataTitle", false),
                    WebUIFragment::raw("</span>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"item": "a&b"});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<my-comp data-title=\"prefix a&amp;b\"><span>prefix a&amp;b</span></my-comp>"
        );
    }

    #[test]
    fn test_component_no_parent_pollution() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<parent"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "var".into(),
                                value: "var".into(),
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("parent"),
                    WebUIFragment::raw("</parent>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "parent".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("Before: "),
                    WebUIFragment::signal("var", false),
                    WebUIFragment::raw("<child foo"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "var".into(),
                                value: "replaced".into(),
                                raw_value: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("child"),
                    WebUIFragment::raw("Label</child>After: "),
                    WebUIFragment::signal("var", false),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "child".to_string(),
            FragmentList {
                fragments: vec![],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"var": "original<&"});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<parent var=\"original&lt;&amp;\">Before: original&lt;&amp;<child foo var=\"replaced\">Label</child>After: original&lt;&amp;</parent>"
        );
    }

    // ===== HTML Escape Tests (ported from utils.test.js escapeHtml) =====

    /// Helper: render a signal value through the handler and return the escaped output.
    fn render_signal(value: &str) -> String {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::signal("v", false)],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"v": value});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        writer.get_content()
    }

    #[test]
    fn test_escape_ampersand() {
        assert_eq!(render_signal("&"), "&amp;");
    }

    #[test]
    fn test_escape_less_than() {
        assert_eq!(render_signal("<"), "&lt;");
    }

    #[test]
    fn test_escape_greater_than() {
        assert_eq!(render_signal(">"), "&gt;");
    }

    #[test]
    fn test_escape_double_quote() {
        assert_eq!(render_signal("\""), "&quot;");
    }

    #[test]
    fn test_escape_single_quote() {
        // encode_safe escapes ' as &#x27;
        let result = render_signal("'");
        assert_eq!(
            result, "&#x27;",
            "Expected &#x27; for single quote, got: {result}"
        );
    }

    #[test]
    fn test_escape_multiple_special_chars() {
        let result = render_signal("<script>alert('xss');</script>");
        assert!(
            result.contains("&lt;") && result.contains("&gt;"),
            "Expected escaped HTML, got: {}",
            result
        );
        assert!(
            !result.contains("<script>"),
            "Should not contain raw <script> tag"
        );
    }

    #[test]
    fn test_escape_empty_string() {
        assert_eq!(render_signal(""), "");
    }

    #[test]
    fn test_escape_special_at_beginning() {
        let result = render_signal("<Hello");
        assert!(
            result.starts_with("&lt;"),
            "Expected &lt; at start, got: {}",
            result
        );
    }

    #[test]
    fn test_escape_special_at_end() {
        let result = render_signal("Hello>");
        assert!(
            result.ends_with("&gt;"),
            "Expected &gt; at end, got: {}",
            result
        );
    }

    #[test]
    fn test_escape_special_in_middle() {
        let result = render_signal("Hel&lo");
        assert!(
            result.contains("&amp;"),
            "Expected &amp; in middle, got: {}",
            result
        );
    }

    // ── GROUP 5: Boolean Attribute Edge Cases ─────────────────────────

    #[test]
    fn test_boolean_attr_truthy_values() {
        // checked: 1
        {
            let mut fragments = HashMap::new();
            fragments.insert(
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<input"),
                        WebUIFragment::attribute_boolean(
                            "checked",
                            ConditionExpr::identifier("checked"),
                        ),
                        WebUIFragment::raw(">"),
                    ],
                    contains_boundary: false,
                },
            );
            let protocol = WebUIProtocol::new(fragments);
            let state = test_json!({"checked": 1});
            let mut writer = TestWriter::new();
            handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
            assert_eq!(writer.get_content(), "<input checked>");
        }
        // checked: "yes"
        {
            let mut fragments = HashMap::new();
            fragments.insert(
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<input"),
                        WebUIFragment::attribute_boolean(
                            "checked",
                            ConditionExpr::identifier("checked"),
                        ),
                        WebUIFragment::raw(">"),
                    ],
                    contains_boundary: false,
                },
            );
            let protocol = WebUIProtocol::new(fragments);
            let state = test_json!({"checked": "yes"});
            let mut writer = TestWriter::new();
            handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
            assert_eq!(writer.get_content(), "<input checked>");
        }
        // checked: {} (empty object is truthy)
        {
            let mut fragments = HashMap::new();
            fragments.insert(
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<input"),
                        WebUIFragment::attribute_boolean(
                            "checked",
                            ConditionExpr::identifier("checked"),
                        ),
                        WebUIFragment::raw(">"),
                    ],
                    contains_boundary: false,
                },
            );
            let protocol = WebUIProtocol::new(fragments);
            let state = test_json!({"checked": {}});
            let mut writer = TestWriter::new();
            handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
            // Empty object is falsy in this expression evaluator
            assert_eq!(writer.get_content(), "<input>");
        }
        // checked: "false" (string "false" is truthy)
        {
            let mut fragments = HashMap::new();
            fragments.insert(
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<input"),
                        WebUIFragment::attribute_boolean(
                            "checked",
                            ConditionExpr::identifier("checked"),
                        ),
                        WebUIFragment::raw(">"),
                    ],
                    contains_boundary: false,
                },
            );
            let protocol = WebUIProtocol::new(fragments);
            let state = test_json!({"checked": "false"});
            let mut writer = TestWriter::new();
            handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
            assert_eq!(writer.get_content(), "<input checked>");
        }
    }

    #[test]
    fn test_boolean_attr_falsy_values() {
        // checked: 0
        {
            let mut fragments = HashMap::new();
            fragments.insert(
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<input"),
                        WebUIFragment::attribute_boolean(
                            "checked",
                            ConditionExpr::identifier("checked"),
                        ),
                        WebUIFragment::raw(">"),
                    ],
                    contains_boundary: false,
                },
            );
            let protocol = WebUIProtocol::new(fragments);
            let state = test_json!({"checked": 0});
            let mut writer = TestWriter::new();
            handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
            assert_eq!(writer.get_content(), "<input>");
        }
        // checked: ""
        {
            let mut fragments = HashMap::new();
            fragments.insert(
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<input"),
                        WebUIFragment::attribute_boolean(
                            "checked",
                            ConditionExpr::identifier("checked"),
                        ),
                        WebUIFragment::raw(">"),
                    ],
                    contains_boundary: false,
                },
            );
            let protocol = WebUIProtocol::new(fragments);
            let state = test_json!({"checked": ""});
            let mut writer = TestWriter::new();
            handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
            assert_eq!(writer.get_content(), "<input>");
        }
        // checked: false
        {
            let mut fragments = HashMap::new();
            fragments.insert(
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<input"),
                        WebUIFragment::attribute_boolean(
                            "checked",
                            ConditionExpr::identifier("checked"),
                        ),
                        WebUIFragment::raw(">"),
                    ],
                    contains_boundary: false,
                },
            );
            let protocol = WebUIProtocol::new(fragments);
            let state = test_json!({"checked": false});
            let mut writer = TestWriter::new();
            handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
            assert_eq!(writer.get_content(), "<input>");
        }
        // no checked key at all
        {
            let mut fragments = HashMap::new();
            fragments.insert(
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<input"),
                        WebUIFragment::attribute_boolean(
                            "checked",
                            ConditionExpr::identifier("checked"),
                        ),
                        WebUIFragment::raw(">"),
                    ],
                    contains_boundary: false,
                },
            );
            let protocol = WebUIProtocol::new(fragments);
            let state = test_json!({});
            let mut writer = TestWriter::new();
            handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
            assert_eq!(writer.get_content(), "<input>");
        }
    }

    #[test]
    fn test_boolean_attr_expression_true() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<button"),
                    WebUIFragment::attribute_boolean(
                        "disabled",
                        ConditionExpr::predicate("itemCount", ComparisonOperator::Equal, "5"),
                    ),
                    WebUIFragment::raw(">Click</button>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"itemCount": 5});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(writer.get_content(), "<button disabled>Click</button>");
    }

    #[test]
    fn test_boolean_attr_expression_false() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<button"),
                    WebUIFragment::attribute_boolean(
                        "disabled",
                        ConditionExpr::predicate("itemCount", ComparisonOperator::Equal, "5"),
                    ),
                    WebUIFragment::raw(">Click</button>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"itemCount": 3});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(writer.get_content(), "<button>Click</button>");
    }

    // ── GROUP 6: Mixed Attributes ─────────────────────────────────────

    #[test]
    fn test_nested_component_attr_capture() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<parent-component"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "title".into(),
                                template: "parent-title".into(),
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("parent-component"),
                    WebUIFragment::raw("</parent-component>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "parent-title".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("Hello "),
                    WebUIFragment::signal("who", false),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "parent-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<child-component"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "title".into(),
                                template: "child-title".into(),
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("child-component"),
                    WebUIFragment::raw("</child-component>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "child-title".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("Child of "),
                    WebUIFragment::signal("title", false),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "child-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<span>"),
                    WebUIFragment::signal("title", false),
                    WebUIFragment::raw("</span>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"who": "<world>"});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<parent-component title=\"Hello &lt;world&gt;\"><child-component title=\"Child of Hello &lt;world&gt;\"><span>Child of Hello &lt;world&gt;</span></child-component></parent-component>"
        );
    }

    #[test]
    fn test_grandchild_attr_propagation() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<parent-component"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "title".into(),
                                template: "p-title".into(),
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("parent-component"),
                    WebUIFragment::raw("</parent-component>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "p-title".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("P:"), WebUIFragment::signal("p", false)],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "parent-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<child-component"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "title".into(),
                                template: "c-title".into(),
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("child-component"),
                    WebUIFragment::raw("</child-component>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "c-title".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("C("),
                    WebUIFragment::signal("title", false),
                    WebUIFragment::raw(")-"),
                    WebUIFragment::signal("cExtra", false),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "child-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<grandchild-component"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "title".into(),
                                value: "title".into(),
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("grandchild-component"),
                    WebUIFragment::raw("</grandchild-component>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "grandchild-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<span>"),
                    WebUIFragment::signal("title", false),
                    WebUIFragment::raw("</span>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"p": "<p>", "cExtra": "x&y"});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<parent-component title=\"P:&lt;p&gt;\"><child-component title=\"C(P:&lt;p&gt;)-x&amp;y\"><grandchild-component title=\"C(P:&lt;p&gt;)-x&amp;y\"><span>C(P:&lt;p&gt;)-x&amp;y</span></grandchild-component></child-component></parent-component>"
        );
    }

    #[test]
    fn test_for_loop_component_attr() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<parent-component"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "title".into(),
                                template: "parent-title-loop".into(),
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("parent-component"),
                    WebUIFragment::raw("</parent-component>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "parent-title-loop".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("Parent:"),
                    WebUIFragment::signal("who", false),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "parent-component".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::for_loop("item", "items", "child-loop")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "child-loop".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<child-component"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "title".into(),
                                template: "child-title-loop".into(),
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("child-component"),
                    WebUIFragment::raw("</child-component>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "child-title-loop".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("Hi "),
                    WebUIFragment::signal("item.name", false),
                    WebUIFragment::raw(" / "),
                    WebUIFragment::signal("title", false),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "child-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<span>"),
                    WebUIFragment::signal("title", false),
                    WebUIFragment::raw("</span>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"who": "Bob", "items": [{"name": "A<1>"}, {"name": "B&2"}]});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<parent-component title=\"Parent:Bob\"><child-component title=\"Hi A&lt;1&gt; &#x2F; Parent:Bob\"><span>Hi A&lt;1&gt; &#x2F; Parent:Bob</span></child-component><child-component title=\"Hi B&amp;2 &#x2F; Parent:Bob\"><span>Hi B&amp;2 &#x2F; Parent:Bob</span></child-component></parent-component>"
        );
    }

    #[test]
    fn test_multiple_template_attrs() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<my-component"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "title".into(),
                                template: "attr-title".into(),
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "data-title".into(),
                                template: "attr-data-title".into(),
                                attr_start: false,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "aria-label".into(),
                                template: "attr-aria-label".into(),
                                attr_start: false,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("my-component"),
                    WebUIFragment::raw("</my-component>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "attr-title".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("T:"), WebUIFragment::signal("t", false)],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "attr-data-title".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("D:"), WebUIFragment::signal("d", false)],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "attr-aria-label".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("A:"), WebUIFragment::signal("a", false)],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<span>"),
                    WebUIFragment::signal("title", false),
                    WebUIFragment::raw("|"),
                    WebUIFragment::signal("dataTitle", false),
                    WebUIFragment::raw("|"),
                    WebUIFragment::signal("ariaLabel", false),
                    WebUIFragment::raw("</span>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"t": "<t&1>", "d": "d<2>", "a": "a&3"});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<my-component title=\"T:&lt;t&amp;1&gt;\" data-title=\"D:d&lt;2&gt;\" aria-label=\"A:a&amp;3\"><span>T:&lt;t&amp;1&gt;|D:d&lt;2&gt;|A:a&amp;3</span></my-component>"
        );
    }

    #[test]
    fn test_attr_priority_over_global() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<my-component"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "title".into(),
                                value: "Attribute Title".into(),
                                raw_value: true,
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("my-component"),
                    WebUIFragment::raw("</my-component>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<span>"),
                    WebUIFragment::signal("title", false),
                    WebUIFragment::raw("</span>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"title": "Global Title"});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<my-component title=\"Attribute Title\"><span>Attribute Title</span></my-component>"
        );
    }

    #[test]
    fn test_attr_priority_over_local_and_global() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::for_loop("item", "items", "loop")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "loop".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<my-component"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "title".into(),
                                value: "Attribute Title".into(),
                                raw_value: true,
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("my-component"),
                    WebUIFragment::raw("</my-component>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<span>"),
                    WebUIFragment::signal("title", false),
                    WebUIFragment::raw("</span>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"title": "Global Title", "items": [{"title": "Local Title"}]});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<my-component title=\"Attribute Title\"><span>Attribute Title</span></my-component>"
        );
    }

    #[test]
    fn test_boolean_attr_first_component_attr() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<my-component"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "disabled".into(),
                                attr_start: true,
                                condition_tree: Some(ConditionExpr::identifier("isDisabled")),
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "label".into(),
                                value: "Component Label".into(),
                                raw_value: true,
                                attr_start: false,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("my-component"),
                    WebUIFragment::raw("</my-component>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::if_cond(
                        ConditionExpr::identifier("disabled"),
                        "disabledTemplate",
                    ),
                    WebUIFragment::raw("<span>"),
                    WebUIFragment::signal("label", false),
                    WebUIFragment::raw("</span>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "disabledTemplate".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<div>Disabled</div>")],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"isDisabled": true});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<my-component disabled label=\"Component Label\"><div>Disabled</div><span>Component Label</span></my-component>"
        );
    }

    #[test]
    fn test_hyphenated_attr_camelcase() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<my-component"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "key-hyphen".into(),
                                value: "Local Value".into(),
                                raw_value: true,
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("my-component"),
                    WebUIFragment::raw("</my-component>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<span>"),
                    WebUIFragment::signal("keyHyphen", false),
                    WebUIFragment::raw("</span>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"keyHyphen": "Global Value"});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<my-component key-hyphen=\"Local Value\"><span>Local Value</span></my-component>"
        );
    }

    #[test]
    fn test_skipped_component_attrs() {
        // Skipped attributes: class, style, role, data-*, aria-*
        // Plus framework-specific prefixes/names that the parser marks with attr_skip.
        // These render on the HTML element but are NOT passed into component attribute state.
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<test-component"),
                    // Skipped: class
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "class".into(),
                                value: "skippedClass".into(),
                                attr_start: true,
                                attr_skip: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    // Skipped: style
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "style".into(),
                                value: "skippedStyle".into(),
                                attr_skip: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    // Skipped: role
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "role".into(),
                                value: "skippedRole".into(),
                                attr_skip: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    // Skipped: data-testid (data-* prefix)
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "data-testid".into(),
                                value: "skippedDataTestid".into(),
                                attr_skip: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    // Skipped: aria-label (aria-* prefix)
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "aria-label".into(),
                                value: "skippedAriaLabel".into(),
                                attr_skip: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    // NOT skipped: title
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "title".into(),
                                value: "title".into(),
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("test-component"),
                    WebUIFragment::raw("</test-component>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "test-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<span>"),
                    WebUIFragment::signal("title", false),
                    WebUIFragment::raw("-"),
                    WebUIFragment::signal("class", false),
                    WebUIFragment::raw("-"),
                    WebUIFragment::signal("style", false),
                    WebUIFragment::raw("-"),
                    WebUIFragment::signal("role", false),
                    WebUIFragment::raw("-"),
                    WebUIFragment::signal("dataTestid", false),
                    WebUIFragment::raw("-"),
                    WebUIFragment::signal("ariaLabel", false),
                    WebUIFragment::raw("</span>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({
            "title": "Hello",
            "skippedClass": "my-class",
            "skippedStyle": "color:red",
            "skippedRole": "button",
            "skippedDataTestid": "test-id",
            "skippedAriaLabel": "label-text"
        });
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        // Skipped attrs render on the element but their values are NOT accessible inside the component.
        // The component's signals for skipped attrs resolve to empty strings.
        // Only "title" (non-skipped) is accessible.
        assert_eq!(
            writer.get_content(),
            "<test-component class=\"my-class\" style=\"color:red\" role=\"button\" data-testid=\"test-id\" aria-label=\"label-text\" title=\"Hello\"><span>Hello-----</span></test-component>"
        );
    }

    // ── GROUP 7: Attribute Inheritance ─────────────────────────────────

    #[test]
    fn test_attr_inherit_parent_to_child() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<parent-component"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "title".into(),
                                value: "Parent Title".into(),
                                raw_value: true,
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("parent-component"),
                    WebUIFragment::raw("</parent-component>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "parent-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<h1>"),
                    WebUIFragment::signal("title", false),
                    WebUIFragment::raw("</h1><child-component"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "title".into(),
                                value: "title".into(),
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("child-component"),
                    WebUIFragment::raw("</child-component>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "child-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<h2>"),
                    WebUIFragment::signal("title", false),
                    WebUIFragment::raw("</h2>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<parent-component title=\"Parent Title\"><h1>Parent Title</h1><child-component title=\"Parent Title\"><h2>Parent Title</h2></child-component></parent-component>"
        );
    }

    #[test]
    fn test_attr_inherit_deep() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<parent-component"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "title".into(),
                                value: "Parent Title".into(),
                                raw_value: true,
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("parent-component"),
                    WebUIFragment::raw("</parent-component>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "parent-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<child-component"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "title".into(),
                                value: "Child Title".into(),
                                raw_value: true,
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("child-component"),
                    WebUIFragment::raw("</child-component>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "child-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<grandchild-component"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "title".into(),
                                value: "title".into(),
                                attr_start: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("grandchild-component"),
                    WebUIFragment::raw("</grandchild-component>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "grandchild-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<h3>"),
                    WebUIFragment::signal("title", false),
                    WebUIFragment::raw("</h3>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<parent-component title=\"Parent Title\"><child-component title=\"Child Title\"><grandchild-component title=\"Child Title\"><h3>Child Title</h3></grandchild-component></child-component></parent-component>"
        );
    }

    #[test]
    fn test_complex_attr_access() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<my-component"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: ":item".into(),
                                value: "complexItem".into(),
                                attr_start: true,
                                complex: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("my-component"),
                    WebUIFragment::raw("</my-component>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<span>"),
                    WebUIFragment::signal("item.foo", false),
                    WebUIFragment::raw("</span><p>"),
                    WebUIFragment::signal("item.bar", false),
                    WebUIFragment::raw("</p>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"complexItem": {"foo": 1, "bar": "true"}});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<my-component><span>1</span><p>true</p></my-component>"
        );
    }

    #[test]
    fn test_complex_attr_nested_for() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::for_loop(
                    "outer",
                    "data.outer",
                    "outerTemplate",
                )],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "outerTemplate".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::for_loop(
                    "middle",
                    "outer.middle",
                    "middleTemplate",
                )],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "middleTemplate".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::for_loop(
                    "inner",
                    "middle.inner",
                    "innerTemplate",
                )],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "innerTemplate".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<card"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: ":outer".into(),
                                value: "outer".into(),
                                attr_start: true,
                                complex: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: ":middle".into(),
                                value: "middle".into(),
                                attr_start: false,
                                complex: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: ":inner".into(),
                                value: "inner".into(),
                                attr_start: false,
                                complex: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("card_component"),
                    WebUIFragment::raw("</card>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "card_component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<p>"),
                    WebUIFragment::signal("outer.label", false),
                    WebUIFragment::raw(" / "),
                    WebUIFragment::signal("middle.label", false),
                    WebUIFragment::raw(" / "),
                    WebUIFragment::signal("inner.label", false),
                    WebUIFragment::raw("</p>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"data": {"outer": [
            {"label": "Outer1", "middle": [{"label": "Middle1", "inner": [{"label": "Inner1A"}, {"label": "Inner1B"}]}]},
            {"label": "Outer2", "middle": [{"label": "Middle2", "inner": [{"label": "Inner2A"}]}]}
        ]}});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<card><p>Outer1 / Middle1 / Inner1A</p></card><card><p>Outer1 / Middle1 / Inner1B</p></card><card><p>Outer2 / Middle2 / Inner2A</p></card>"
        );
    }

    // ── GROUP 8: Boolean Component State ──────────────────────────────

    #[test]
    fn test_bool_component_state_true() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<my-component"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "disabled".into(),
                                attr_start: true,
                                condition_tree: Some(ConditionExpr::identifier("isDisabled")),
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("my-component"),
                    WebUIFragment::raw("</my-component>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::if_cond(
                        ConditionExpr::identifier("disabled"),
                        "disabledTemplate",
                    ),
                    WebUIFragment::if_cond(
                        ConditionExpr::negated(ConditionExpr::identifier("disabled")),
                        "enabledTemplate",
                    ),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "disabledTemplate".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<span>Disabled</span>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "enabledTemplate".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<span>Enabled</span>")],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"isDisabled": true});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<my-component disabled><span>Disabled</span></my-component>"
        );
    }

    #[test]
    fn test_bool_component_state_false() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<my-component"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "disabled".into(),
                                attr_start: true,
                                condition_tree: Some(ConditionExpr::identifier("isDisabled")),
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("my-component"),
                    WebUIFragment::raw("</my-component>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::if_cond(
                        ConditionExpr::identifier("disabled"),
                        "disabledTemplate",
                    ),
                    WebUIFragment::if_cond(
                        ConditionExpr::negated(ConditionExpr::identifier("disabled")),
                        "enabledTemplate",
                    ),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "disabledTemplate".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<span>Disabled</span>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "enabledTemplate".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<span>Enabled</span>")],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"isDisabled": false});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<my-component><span>Enabled</span></my-component>"
        );
    }

    #[test]
    fn test_bool_component_state_forward() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<parent-component"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "disabled".into(),
                                attr_start: true,
                                condition_tree: Some(ConditionExpr::identifier("isDisabled")),
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("parent-component"),
                    WebUIFragment::raw("</parent-component>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "parent-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::if_cond(
                        ConditionExpr::identifier("disabled"),
                        "parentDisabledTemplate",
                    ),
                    WebUIFragment::raw("<child-component"),
                    WebUIFragment {
                        fragment: Some(web_ui_fragment::Fragment::Attribute(Box::new(
                            WebUIFragmentAttribute {
                                name: "disabled".into(),
                                attr_start: true,
                                condition_tree: Some(ConditionExpr::identifier("disabled")),
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("child-component"),
                    WebUIFragment::raw("</child-component>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "parentDisabledTemplate".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<div>Parent Disabled</div>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "child-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::if_cond(
                        ConditionExpr::identifier("disabled"),
                        "childDisabledTemplate",
                    ),
                    WebUIFragment::if_cond(
                        ConditionExpr::negated(ConditionExpr::identifier("disabled")),
                        "childEnabledTemplate",
                    ),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "childDisabledTemplate".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<div>Child Disabled</div>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "childEnabledTemplate".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<div>Child Enabled</div>")],
                contains_boundary: false,
            },
        );

        // Test case 1: isDisabled = true
        {
            let protocol = WebUIProtocol::new(fragments.clone());
            let state = test_json!({"isDisabled": true});
            let mut writer = TestWriter::new();
            handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
            assert_eq!(
                writer.get_content(),
                "<parent-component disabled><div>Parent Disabled</div><child-component disabled><div>Child Disabled</div></child-component></parent-component>"
            );
        }

        // Test case 2: isDisabled = false
        {
            let protocol = WebUIProtocol::new(fragments.clone());
            let state = test_json!({"isDisabled": false});
            let mut writer = TestWriter::new();
            handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
            assert_eq!(
                writer.get_content(),
                "<parent-component><child-component><div>Child Enabled</div></child-component></parent-component>"
            );
        }
    }

    // ── GROUP 9: Hydration (SKIP) ─────────────────────────────────────

    // TODO: test_hydration - requires FAST handler plugin integration; see plugin/fast.rs

    // ── Component tests ──────────────────────────────────────────────

    #[test]
    fn test_component_with_slots() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<custom-element appearance=\"subtle\">"),
                    WebUIFragment::component("custom-element"),
                    WebUIFragment::raw("Hello World</custom-element>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "custom-element".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<slot></slot>")],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<custom-element appearance=\"subtle\"><slot></slot>Hello World</custom-element>"
        );
        assert!(writer.is_ended());
    }

    #[test]
    fn test_multiple_nested_components() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::for_loop("item", "items", "templateRepeat"),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "custom-button".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<slot></slot>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "custom-element".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<custom-child>"),
                    WebUIFragment::component("custom-child"),
                    WebUIFragment::raw("</custom-child><slot></slot>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "custom-child".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<h1>Hello World!</h1>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "templateRepeat".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<custom-element>"),
                    WebUIFragment::component("custom-element"),
                    WebUIFragment::raw("<custom-button>"),
                    WebUIFragment::component("custom-button"),
                    WebUIFragment::raw("Ok</custom-button></custom-element>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"items": [{"name": "Item1"}]});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<div><custom-element><custom-child><h1>Hello World!</h1></custom-child><slot></slot><custom-button><slot></slot>Ok</custom-button></custom-element></div>"
        );
        assert!(writer.is_ended());
    }

    // ── Conditional tests ────────────────────────────────────────────

    #[test]
    fn test_if_with_binary_expression() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::if_cond(
                        ConditionExpr::predicate("x", ComparisonOperator::GreaterThan, "5"),
                        "if-1",
                    ),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "if-1".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<span>If 1</span>")],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);

        // True case: x = 10 > 5
        let state_true = test_json!({"x": 10});
        let mut writer_true = TestWriter::new();
        handle(
            &protocol,
            &state_true,
            &RenderOptions::new("index.html", "/"),
            &mut writer_true,
        )
        .unwrap();
        assert_eq!(writer_true.get_content(), "<div><span>If 1</span></div>");

        // False case: x = 1 <= 5
        let state_false = test_json!({"x": 1});
        let mut writer_false = TestWriter::new();
        handle(
            &protocol,
            &state_false,
            &RenderOptions::new("index.html", "/"),
            &mut writer_false,
        )
        .unwrap();
        assert_eq!(writer_false.get_content(), "<div></div>");
    }

    #[test]
    fn test_for_if_global_flag_no_effect() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::for_loop("item", "items", "template1"),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "template1".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::if_cond(ConditionExpr::identifier("item.flag"), "ifBlock"),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "ifBlock".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<span>"),
                    WebUIFragment::signal("item.label", false),
                    WebUIFragment::raw("</span>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({
            "item": {"flag": true},
            "items": [
                {"label": "A", "flag": false},
                {"label": "B", "flag": true},
                {"label": "C", "flag": false}
            ]
        });
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<div><div></div><div><span>B</span></div><div></div></div>"
        );
    }

    // ── Recursive template test ──────────────────────────────────────

    #[test]
    fn test_recursive_template_refs() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::for_loop("item", "items", "static")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "static".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div expanded=\""),
                    WebUIFragment::signal("item.expanded", false),
                    WebUIFragment::raw("\" class=\""),
                    WebUIFragment::signal("testScenario", false),
                    WebUIFragment::raw("\"><span>"),
                    WebUIFragment::signal("item.name", false),
                    WebUIFragment::raw("</span>"),
                    WebUIFragment::for_loop("item", "item.children", "static"),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({
            "testScenario": "RecursiveTemplatesWithGlobalState",
            "items": [
                {"name": "A", "expanded": "false", "children": []},
                {"name": "B", "expanded": "true", "children": [
                    {"name": "C", "expanded": "false"},
                    {"name": "D", "expanded": "false"}
                ]},
                {"name": "E", "expanded": "false"}
            ]
        });
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<div expanded=\"false\" class=\"RecursiveTemplatesWithGlobalState\"><span>A</span></div><div expanded=\"true\" class=\"RecursiveTemplatesWithGlobalState\"><span>B</span><div expanded=\"false\" class=\"RecursiveTemplatesWithGlobalState\"><span>C</span></div><div expanded=\"false\" class=\"RecursiveTemplatesWithGlobalState\"><span>D</span></div></div><div expanded=\"false\" class=\"RecursiveTemplatesWithGlobalState\"><span>E</span></div>"
        );
    }

    // ── Advanced state management tests ──────────────────────────────

    #[test]
    fn test_nested_for_hierarchical_state() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::for_loop("outerItem", "outerItems", "outerTemplate"),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "outerTemplate".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<section>"),
                    WebUIFragment::signal("globalPrefix", false),
                    WebUIFragment::signal("outerItem.outerLabel", false),
                    WebUIFragment::for_loop("innerItem", "outerItem.innerItems", "innerTemplate"),
                    WebUIFragment::raw("</section>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "innerTemplate".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<p>"),
                    WebUIFragment::signal("globalPrefix", false),
                    WebUIFragment::signal("outerItem.outerLabel", false),
                    WebUIFragment::raw(": "),
                    WebUIFragment::signal("innerItem.innerLabel", false),
                    WebUIFragment::raw("</p>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({
            "globalPrefix": "Prefix: ",
            "outerItems": [
                {"outerLabel": "O1", "innerItems": [{"innerLabel": "I1"}, {"innerLabel": "I2"}]},
                {"outerLabel": "O2", "innerItems": [{"innerLabel": "I3"}]}
            ]
        });
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<div><section>Prefix: O1<p>Prefix: O1: I1</p><p>Prefix: O1: I2</p></section><section>Prefix: O2<p>Prefix: O2: I3</p></section></div>"
        );
    }

    #[test]
    fn test_component_in_for_global_only() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::for_loop("item", "items", "templateComponent"),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "templateComponent".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<component-tag>"),
                    WebUIFragment::component("my-component"),
                    WebUIFragment::raw("</component-tag>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<span>"),
                    WebUIFragment::signal("name", false),
                    WebUIFragment::raw("-"),
                    WebUIFragment::signal("globalSuffix", false),
                    WebUIFragment::raw("</span>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state =
            test_json!({"globalSuffix": "Global", "items": [{"name": "Item1"}, {"name": "Item2"}]});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<div><component-tag><span>-Global</span></component-tag><component-tag><span>-Global</span></component-tag></div>"
        );
    }

    #[test]
    fn test_component_no_item_moniker() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::for_loop("item", "items", "templateComponent"),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "templateComponent".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<component-tag>"),
                    WebUIFragment::component("my-component"),
                    WebUIFragment::raw("</component-tag>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<span>"),
                    WebUIFragment::signal("item.name", false),
                    WebUIFragment::raw("-"),
                    WebUIFragment::signal("globalSuffix", false),
                    WebUIFragment::raw("</span>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state =
            test_json!({"globalSuffix": "Global", "items": [{"name": "Item1"}, {"name": "Item2"}]});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<div><component-tag><span>-Global</span></component-tag><component-tag><span>-Global</span></component-tag></div>"
        );
    }

    #[test]
    fn test_for_nonqualified_uses_global() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::for_loop("item", "items", "template1"),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "template1".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<span>"),
                    WebUIFragment::signal("name", false),
                    WebUIFragment::raw("</span>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({"name": "GlobalName", "items": [{"name": "LocalName1"}, {"name": "LocalName2"}]});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<div><span>GlobalName</span><span>GlobalName</span></div>"
        );
    }

    #[test]
    fn test_nested_for_if_interleaved() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::for_loop("outerItem", "outerItems", "outerTemplate"),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "outerTemplate".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<section>"),
                    WebUIFragment::signal("globalPrefix", false),
                    WebUIFragment::signal("outerItem.outerLabel", false),
                    WebUIFragment::if_cond(
                        ConditionExpr::identifier("outerItem.include"),
                        "ifTemplate",
                    ),
                    WebUIFragment::raw("</section>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "ifTemplate".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::for_loop("innerItem", "outerItem.innerItems", "innerTemplate"),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "innerTemplate".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<p>"),
                    WebUIFragment::signal("globalSuffix", false),
                    WebUIFragment::raw(": "),
                    WebUIFragment::signal("innerItem.innerLabel", false),
                    WebUIFragment::raw("</p>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({
            "globalPrefix": "Prefix: ",
            "globalSuffix": "Suffix",
            "outerItems": [
                {"outerLabel": "O1", "include": true, "innerItems": [{"innerLabel": "I1"}, {"innerLabel": "I2"}]},
                {"outerLabel": "O2", "include": false, "innerItems": [{"innerLabel": "Iignored"}]},
                {"outerLabel": "O3", "include": true, "innerItems": [{"innerLabel": "I3"}]}
            ]
        });
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<div><section>Prefix: O1<div><p>Suffix: I1</p><p>Suffix: I2</p></div></section><section>Prefix: O2</section><section>Prefix: O3<div><p>Suffix: I3</p></div></section></div>"
        );
    }

    #[test]
    fn test_nested_for_if_outer_state() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::for_loop("outerItem", "outerItems", "outerTemplate"),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "outerTemplate".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<section>"),
                    WebUIFragment::signal("globalPrefix", false),
                    WebUIFragment::signal("outerItem.label", false),
                    WebUIFragment::for_loop(
                        "middleItem",
                        "outerItem.middleItems",
                        "middleTemplate",
                    ),
                    WebUIFragment::raw("</section>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "middleTemplate".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::if_cond(
                        ConditionExpr::identifier("outerItem.active"),
                        "ifTemplate",
                    ),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "ifTemplate".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<p>"),
                    WebUIFragment::signal("middleItem.value", false),
                    WebUIFragment::raw("</p>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({
            "globalPrefix": "GP-",
            "outerItems": [
                {"label": "O1", "active": true, "middleItems": [{"value": "M1"}, {"value": "M2"}]},
                {"label": "O2", "active": false, "middleItems": [{"value": "M3"}]},
                {"label": "O3", "active": true, "middleItems": [{"value": "M4"}]}
            ]
        });
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<div><section>GP-O1<div><p>M1</p></div><div><p>M2</p></div></section><section>GP-O2<div></div></section><section>GP-O3<div><p>M4</p></div></section></div>"
        );
    }

    #[test]
    fn test_nested_for_if_inner_state() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::for_loop("outerItem", "outerItems", "outerTemplate"),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "outerTemplate".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<section>"),
                    WebUIFragment::signal("outerItem.label", false),
                    WebUIFragment::for_loop("innerItem", "outerItem.innerItems", "innerTemplate"),
                    WebUIFragment::raw("</section>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "innerTemplate".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<article>"),
                    WebUIFragment::if_cond(
                        ConditionExpr::identifier("innerItem.show"),
                        "ifTemplate",
                    ),
                    WebUIFragment::raw("</article>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "ifTemplate".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<p>"),
                    WebUIFragment::signal("innerItem.detail", false),
                    WebUIFragment::raw("</p>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({
            "outerItems": [
                {"label": "Outer1", "innerItems": [{"detail": "Detail1", "show": true}, {"detail": "Detail2", "show": false}]},
                {"label": "Outer2", "innerItems": [{"detail": "Detail3", "show": true}]}
            ]
        });
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<div><section>Outer1<article><p>Detail1</p></article><article></article></section><section>Outer2<article><p>Detail3</p></article></section></div>"
        );
    }

    #[test]
    fn test_for_merge_local_global_monikers() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::for_loop("item", "items", "template1"),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "template1".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<span>"),
                    WebUIFragment::signal("item.name", false),
                    WebUIFragment::raw("-"),
                    WebUIFragment::signal("item.globalValue", false),
                    WebUIFragment::raw("-"),
                    WebUIFragment::signal("item.localOnly", false),
                    WebUIFragment::raw("-"),
                    WebUIFragment::signal("item.otherVal", false),
                    WebUIFragment::raw("</span>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({
            "item": {"globalValue": "GLOBAL", "otherVal": "other"},
            "items": [
                {"name": "Local1", "globalValue": "LOCAL", "localOnly": "Only1"},
                {"name": "Local2", "localOnly": "Only2"}
            ]
        });
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<div><span>Local1-LOCAL-Only1-other</span><span>Local2-GLOBAL-Only2-other</span></div>"
        );
    }

    #[test]
    fn test_component_in_for_global_moniker_shadow() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::for_loop("item", "items", "templateComponent"),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "templateComponent".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<component-tag>"),
                    WebUIFragment::component("my-component"),
                    WebUIFragment::raw("</component-tag>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-component".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<span>"),
                    WebUIFragment::signal("name", false),
                    WebUIFragment::raw("-"),
                    WebUIFragment::signal("item.globalValue", false),
                    WebUIFragment::raw("-"),
                    WebUIFragment::signal("localOnly", false),
                    WebUIFragment::raw("-"),
                    WebUIFragment::signal("item.otherVal", false),
                    WebUIFragment::raw("</span>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({
            "item": {"globalValue": "GLOBAL", "otherVal": "other"},
            "items": [
                {"name": "Local1", "globalValue": "LOCAL", "localOnly": "Only1"},
                {"name": "Local2", "localOnly": "Only2"}
            ]
        });
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<div><component-tag><span>-GLOBAL--other</span></component-tag><component-tag><span>-GLOBAL--other</span></component-tag></div>"
        );
    }

    #[test]
    fn test_if_in_nested_for_local_flag() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::for_loop("outer", "list.outer_items", "outerTemplate"),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "outerTemplate".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<section>"),
                    WebUIFragment::for_loop("inner_item", "outer.inner_items", "innerTemplate"),
                    WebUIFragment::raw("</section>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "innerTemplate".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::if_cond(
                    ConditionExpr::identifier("inner_item.flag"),
                    "ifInner",
                )],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "ifInner".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<p>"),
                    WebUIFragment::signal("inner_item.value", false),
                    WebUIFragment::raw("</p>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({
            "list": {"outer_items": [{"inner_items": [{"flag": true, "value": "X"}, {"flag": false, "value": "Y"}]}]},
            "inner_item": {"flag": false}
        });
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<div><section><p>X</p></section></div>"
        );
    }

    #[test]
    fn test_if_in_nested_for_global_fallback() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::for_loop("outer", "list.outer_items", "outerTemplate"),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "outerTemplate".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<section>"),
                    WebUIFragment::for_loop("inner_item", "outer.inner_items", "innerTemplate"),
                    WebUIFragment::raw("</section>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "innerTemplate".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::if_cond(
                    ConditionExpr::identifier("inner_item.flag"),
                    "ifInner",
                )],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "ifInner".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<p>"),
                    WebUIFragment::signal("inner_item.value", false),
                    WebUIFragment::raw("</p>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({
            "list": {"outer_items": [{"inner_items": [{"value": "X"}, {"value": "Y"}]}]},
            "inner_item": {"flag": true}
        });
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<div><section><p>X</p><p>Y</p></section></div>"
        );
    }

    #[test]
    fn test_if_mixed_for_monikers() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::for_loop("outer", "list.outerItems", "outerTemplate"),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "outerTemplate".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<section>"),
                    WebUIFragment::signal("outer.outerLabel", false),
                    WebUIFragment::for_loop("inner", "outer.innerItems", "innerTemplate"),
                    WebUIFragment::raw("</section>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "innerTemplate".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::if_cond(
                    ConditionExpr::compound(
                        ConditionExpr::identifier("outer.active"),
                        LogicalOperator::And,
                        ConditionExpr::predicate(
                            "inner.value",
                            ComparisonOperator::GreaterThan,
                            "globalLimit",
                        ),
                    ),
                    "ifInner",
                )],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "ifInner".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<p>"),
                    WebUIFragment::signal("inner.value", false),
                    WebUIFragment::raw("</p>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({
            "globalLimit": 10,
            "list": {"outerItems": [
                {"outerLabel": "O1", "active": true, "innerItems": [{"value": 15}, {"value": 8}]},
                {"outerLabel": "O2", "active": false, "innerItems": [{"value": 20}]},
                {"outerLabel": "O3", "active": true, "innerItems": [{"value": 5}]}
            ]}
        });
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        assert_eq!(
            writer.get_content(),
            "<div><section>O1<p>15</p></section><section>O2</section><section>O3</section></div>"
        );
    }

    // ── Route-aware rendering tests ─────────────────────────────────────

    fn make_route_protocol() -> WebUIProtocol {
        use webui_protocol::WebUiFragmentRoute;

        let mut fragments = HashMap::new();

        // Entry page with two routes
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<h1>Shell</h1>"),
                    WebUIFragment::route_from(WebUiFragmentRoute {
                        path: "/".into(),
                        fragment_id: "dash-page".into(),
                        exact: true,
                        keep_alive: false,
                        ..Default::default()
                    }),
                    WebUIFragment::route_from(WebUiFragmentRoute {
                        path: "/contacts/:id".into(),
                        fragment_id: "detail-page".into(),
                        exact: true,
                        keep_alive: true,
                        ..Default::default()
                    }),
                ],

                contains_boundary: false,
            },
        );

        // Dashboard page component
        fragments.insert(
            "dash-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>Dashboard</p>")],
                contains_boundary: false,
            },
        );

        // Detail page component
        fragments.insert(
            "detail-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>Detail</p>")],
                contains_boundary: false,
            },
        );

        WebUIProtocol::new(fragments)
    }

    fn make_nested_route_protocol() -> WebUIProtocol {
        use webui_protocol::WebUiFragmentRoute;

        let mut fragments = HashMap::new();

        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::route_from(WebUiFragmentRoute {
                    path: "/".into(),
                    fragment_id: "app-shell".into(),
                    exact: false,
                    children: vec![WebUiFragmentRoute {
                        path: "sections/:id".into(),
                        fragment_id: "section-comp".into(),
                        exact: false,
                        children: vec![WebUiFragmentRoute {
                            path: "topics/:topicId".into(),
                            fragment_id: "topic-comp".into(),
                            exact: true,
                            children: vec![],
                            keep_alive: false,
                            ..Default::default()
                        }],
                        keep_alive: false,
                        ..Default::default()
                    }],
                    keep_alive: false,
                    ..Default::default()
                })],

                contains_boundary: false,
            },
        );

        fragments.insert(
            "app-shell".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<h1>Shell</h1>"),
                    WebUIFragment::outlet(),
                ],
                contains_boundary: false,
            },
        );

        fragments.insert(
            "section-comp".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<h2>Section</h2>"),
                    WebUIFragment::outlet(),
                ],
                contains_boundary: false,
            },
        );

        fragments.insert(
            "topic-comp".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>Topic content</p>")],
                contains_boundary: false,
            },
        );

        WebUIProtocol::new(fragments)
    }

    #[test]
    fn test_route_matched_renders_visible() {
        let protocol = make_route_protocol();
        let state = test_json!({});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        let html = writer.get_content();

        // Dashboard route should be visible (active, no display:none)
        assert!(
            html.contains("<webui-route path=\"/\""),
            "dashboard route should exist"
        );
        assert!(
            html.contains("active>") && html.contains("<dash-page"),
            "matched route should be active with component tag: {html}"
        );
        assert!(
            html.contains("<p>Dashboard</p>"),
            "matched route should have content"
        );
    }

    #[test]
    fn test_route_non_matched_renders_hidden_empty() {
        let protocol = make_route_protocol();
        let state = test_json!({});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        let html = writer.get_content();

        // Detail route should be hidden and empty (no content rendered)
        assert!(
            html.contains("<webui-route path=\"/contacts/:id\""),
            "detail route element should exist"
        );
        // The non-matched route should have display:none and no inner content
        let detail_start = html.find("path=\"/contacts/:id\"").expect("detail route");
        let after_detail = &html[detail_start..];
        assert!(
            after_detail.contains("style=\"display:none\">")
                && !after_detail.starts_with(&format!("path=\"/contacts/:id\"{}detail-page>", "")),
            "non-matched route should be hidden: {after_detail}"
        );
        // Should NOT contain the component's rendered content
        let detail_end = after_detail.find("</webui-route>").expect("closing tag");
        let detail_body = &after_detail[..detail_end];
        assert!(
            !detail_body.contains("<detail-page"),
            "non-matched route should not render component content: {detail_body}"
        );
    }

    #[test]
    fn test_route_parameterized_match() {
        let protocol = make_route_protocol();
        let state = test_json!({});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/contacts/42"),
            &mut writer,
        )
        .unwrap();
        let html = writer.get_content();

        // Detail route matches /contacts/42
        assert!(
            html.contains("active>") && html.contains("<detail-page"),
            "detail route should be active: {html}"
        );
        assert!(html.contains("<p>Detail</p>"), "detail should have content");
        // Dashboard should be hidden + empty
        let dash_start = html
            .find("component=\"dash-page\"")
            .expect("dashboard route");
        let after_dash = &html[dash_start..];
        assert!(
            after_dash.contains("style=\"display:none\">"),
            "dashboard should be hidden when detail matches: {after_dash}"
        );
        let dash_end = after_dash.find("</webui-route>").expect("closing tag");
        let dash_body = &after_dash[..dash_end];
        assert!(
            !dash_body.contains("<dash-page"),
            "dashboard should not render component content: {dash_body}"
        );
    }

    #[test]
    fn test_route_no_match_all_hidden_empty() {
        let protocol = make_route_protocol();
        let state = test_json!({});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/nonexistent"),
            &mut writer,
        )
        .unwrap();
        let html = writer.get_content();

        // Shell content should still render
        assert!(html.contains("<h1>Shell</h1>"));
        // All routes should be hidden + empty (nothing matched)
        assert!(
            !html.contains("<p>Dashboard</p>"),
            "no route content when nothing matches"
        );
        assert!(
            !html.contains("<p>Detail</p>"),
            "no route content when nothing matches"
        );
    }

    #[test]
    fn test_route_component_attr_emitted() {
        let protocol = make_route_protocol();
        let state = test_json!({});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        let html = writer.get_content();
        // component attribute should be emitted on webui-route
        assert!(
            html.contains("component=\"dash-page\""),
            "component attr should be on webui-route: {html}"
        );
        assert!(
            html.contains("component=\"detail-page\""),
            "component attr should be on webui-route: {html}"
        );
        assert!(
            html.contains(r#"component="detail-page" exact keep-alive style="display:none">"#),
            "keep-alive should be emitted on an unmatched destination placeholder: {html}"
        );
    }

    #[test]
    fn test_no_plugin_no_state_attributes() {
        let protocol = make_route_protocol();
        let state = test_json!({
            "title": "Fish & Chips",
            "cartOpen": true,
            "items": [{"name": "A&B"}]
        });
        let mut writer = TestWriter::new();

        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();

        let html = writer.get_content();
        // Without a plugin, no state attributes at all
        assert!(
            !html.contains("data-state"),
            "no data-state without plugin: {html}"
        );
        assert!(
            !html.contains(r#"title="Fish"#),
            "no scalar attrs without plugin: {html}"
        );
    }

    #[test]
    fn test_nested_routes_render_webui_route_as_light_dom() {
        let protocol = make_nested_route_protocol();
        let state = test_json!({"title": "Test"});
        let handler = WebUIHandler::new();
        let mut writer = TestWriter::new();

        handler
            .handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/sections/frontend"),
                &mut writer,
            )
            .expect("render failed");

        let html = writer.get_content();

        assert!(
            html.contains("component=\"app-shell\"") && html.contains("active>"),
            "root route should be active: {html}"
        );
        // webui-route should NOT have shadow DOM — it's a light DOM structural element
        assert!(
            !html.contains("<template shadowrootmode"),
            "webui-route should be light DOM (no shadow template): {html}"
        );
    }

    #[test]
    fn test_nested_routes_render_outlet_as_light_dom() {
        let protocol = make_nested_route_protocol();
        let state = test_json!({"title": "Test"});
        let handler = WebUIHandler::new();
        let mut writer = TestWriter::new();

        handler
            .handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/sections/frontend"),
                &mut writer,
            )
            .expect("render failed");

        let html = writer.get_content();

        // No <webui-outlet> wrapper — routes render directly at outlet position
        assert!(
            !html.contains("<webui-outlet>"),
            "should not contain webui-outlet wrapper: {html}"
        );
        // Route elements should be in the output directly
        assert!(
            html.contains("<webui-route"),
            "should contain webui-route elements: {html}"
        );
    }

    #[test]
    fn test_nested_routes_match_child_at_outlet() {
        let protocol = make_nested_route_protocol();
        let state = test_json!({"title": "Test"});
        let handler = WebUIHandler::new();
        let mut writer = TestWriter::new();

        handler
            .handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/sections/frontend"),
                &mut writer,
            )
            .expect("render failed");

        let html = writer.get_content();

        assert!(
            html.contains("component=\"section-comp\"") && html.contains("active>"),
            "section route should be active: {html}"
        );
        assert!(
            html.contains("<h2>Section</h2>"),
            "section content should be present: {html}"
        );
    }

    #[test]
    fn test_nested_routes_three_levels_deep() {
        let protocol = make_nested_route_protocol();
        let state = test_json!({"title": "Test"});
        let handler = WebUIHandler::new();
        let mut writer = TestWriter::new();

        handler
            .handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/sections/frontend/topics/react"),
                &mut writer,
            )
            .expect("render failed");

        let html = writer.get_content();

        assert!(
            html.contains("component=\"app-shell\"") && html.contains("active>"),
            "root active: {html}"
        );
        assert!(
            html.contains("component=\"section-comp\"") && html.contains("active>"),
            "section active: {html}"
        );
        assert!(
            html.contains("component=\"topic-comp\"")
                && html.contains("exact")
                && html.contains("active>"),
            "topic active: {html}"
        );
        assert!(
            html.contains("<p>Topic content</p>"),
            "leaf content present: {html}"
        );
    }

    #[test]
    fn test_nested_routes_nonmatched_siblings_hidden() {
        let protocol = make_nested_route_protocol();
        let state = test_json!({"title": "Test"});
        let handler = WebUIHandler::new();
        let mut writer = TestWriter::new();

        handler
            .handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/sections/frontend"),
                &mut writer,
            )
            .expect("render failed");

        let html = writer.get_content();

        assert!(
            html.contains(r#"component="topic-comp" exact style="display:none">"#),
            "topic should be hidden: {html}"
        );
    }

    #[test]
    fn test_nested_routes_preserve_sibling_declaration_order() {
        let mut protocol = make_nested_route_protocol();
        let Some(Fragment::Route(root)) = protocol
            .fragments
            .get_mut("index.html")
            .and_then(|entry| entry.fragments.first_mut())
            .and_then(|fragment| fragment.fragment.as_mut())
        else {
            panic!("nested route fixture must have a root route");
        };
        root.children.insert(
            0,
            webui_protocol::WebUiFragmentRoute {
                path: String::new(),
                fragment_id: "topic-comp".into(),
                exact: true,
                ..Default::default()
            },
        );
        root.children.push(webui_protocol::WebUiFragmentRoute {
            path: "*rest".into(),
            fragment_id: "topic-comp".into(),
            exact: true,
            ..Default::default()
        });

        for path in ["/", "/sections/frontend", "/missing"] {
            let mut writer = TestWriter::new();
            WebUIHandler::new()
                .handle(
                    &protocol,
                    &test_json!({}),
                    &RenderOptions::new("index.html", path),
                    &mut writer,
                )
                .expect("render failed");
            let html = writer.get_content();
            let first = html.find(r#"<webui-route path="""#).expect("empty route");
            let middle = html
                .find(r#"<webui-route path="sections/:id""#)
                .expect("section route");
            let last = html
                .find(r#"<webui-route path="*rest""#)
                .expect("catch-all route");
            assert!(first < middle && middle < last, "{path}: {html}");
        }
    }

    #[test]
    fn test_nested_routes_root_only() {
        let protocol = make_nested_route_protocol();
        let state = test_json!({"title": "Test"});
        let handler = WebUIHandler::new();
        let mut writer = TestWriter::new();

        handler
            .handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .expect("render failed");

        let html = writer.get_content();

        assert!(
            html.contains("component=\"app-shell\"") && html.contains("active>"),
            "root active at /: {html}"
        );
        assert!(
            html.contains("<h1>Shell</h1>"),
            "shell renders at /: {html}"
        );
        assert!(
            html.contains(r#"component="section-comp" style="display:none">"#),
            "section hidden at /: {html}"
        );
    }

    // ── CSS Module dedup tests ───────────────────────────────────────

    #[test]
    fn test_css_module_emitted_once_inline_in_component() {
        // CSS module definition emitted once in the component's light DOM
        // on first render, not in <head> and not on second instance.
        let template = r#"<p><slot></slot></p>"#;

        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>".to_string()),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body><div>".to_string()),
                    WebUIFragment::component("my-card"),
                    WebUIFragment::raw("A".to_string()),
                    WebUIFragment::component("my-card"),
                    WebUIFragment::raw("B</div>".to_string()),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>".to_string()),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-card".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw(template.to_string())],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(webui_protocol::CssStrategy::Module);
        protocol
            .components
            .entry("my-card".to_string())
            .or_default()
            .css = "p{color:red}".to_string();
        protocol.populate_style_closures(&["index.html"]);
        let state = test_json!({});
        let mut writer = TestWriter::new();

        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();

        let html = writer.get_content();

        // CSS module importmap should appear exactly once
        let count = html.matches(r#"<script type="importmap""#).count();
        assert_eq!(
            count, 1,
            "CSS module importmap should be emitted once, got {count} in: {html}"
        );
        assert!(
            html.contains(r#""my-card":"data:text/css,"#),
            "Importmap must register my-card under a data: URI: {html}"
        );

        // Template content should appear twice (once per component instance)
        let tmpl_count = html.matches(r#"<p><slot></slot></p>"#).count();
        assert_eq!(
            tmpl_count, 2,
            "Template should render twice, got {tmpl_count} in: {html}"
        );

        // CSS module should be in <body> (inline), not in <head>
        let css_pos = html
            .find(r#"<script type="importmap""#)
            .expect("CSS module importmap missing");
        let body_pos = html.find("<body>").expect("<body> missing");
        assert!(
            css_pos > body_pos,
            "CSS module should be inline in component, not in <head>: {html}"
        );
    }

    #[test]
    fn test_component_without_css_renders_normally() {
        // Components without CSS module prefix pass through unchanged
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("my-card")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-card".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw(r#"<p>hello</p>"#.to_string())],
                contains_boundary: false,
            },
        );

        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({});
        let mut writer = TestWriter::new();

        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();

        let html = writer.get_content();
        assert!(
            html.contains("<p>hello</p>"),
            "Non-module component should render normally: {html}"
        );
    }

    #[test]
    fn test_non_module_strategy_no_css_in_head() {
        // When component_css is empty (Link/Style strategies), no
        // CSS module importmap tags should appear in <head>.
        let template = r#"<p>hello</p>"#;

        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>".to_string()),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body>".to_string()),
                    WebUIFragment::component("my-card"),
                    WebUIFragment::raw("</body></html>".to_string()),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-card".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw(template.to_string())],
                contains_boundary: false,
            },
        );

        // No component css populated — simulates Link/Style strategy
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({});
        let mut writer = TestWriter::new();

        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();

        let html = writer.get_content();

        assert!(
            !html.contains(r#"<style type="module""#),
            "Non-module strategy should not emit CSS module tags in <head>: {html}"
        );
        assert!(
            !html.contains(r#"<script type="importmap""#),
            "Non-module strategy should not emit CSS module importmaps in <head>: {html}"
        );
        assert!(
            html.contains("<p>hello</p>"),
            "Component should still render: {html}"
        );
    }

    #[test]
    fn test_style_strategy_embeds_inline_style_in_shadow_template() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>".to_string()),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body><my-card>".to_string()),
                    WebUIFragment::component("my-card"),
                    WebUIFragment::raw("</my-card></body></html>".to_string()),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-card".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw(
                    "<template shadowrootmode=\"open\"><style>.card{color:red}</style><div>card</div></template>"
                        .to_string(),
                )],
                        contains_boundary: false,
},
        );

        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({});
        let mut writer = TestWriter::new();

        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();

        let html = writer.get_content();

        assert!(
            html.contains("<style>.card{color:red}</style>"),
            "Style strategy should embed inline CSS in shadow template: {html}"
        );
        assert!(
            !html.contains(r#"<style type="module""#),
            "Style strategy should not emit legacy module CSS in <head>: {html}"
        );
        assert!(
            !html.contains(r#"<script type="importmap""#),
            "Style strategy should not emit CSS module importmaps in <head>: {html}"
        );
    }

    #[test]
    fn test_link_strategy_light_dom_emits_stylesheet_in_head() {
        // Light DOM + Link strategy: handler emits <link rel="stylesheet">
        // in <head>. No preload tag — the stylesheet itself fetches.
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>".to_string()),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body><my-card>".to_string()),
                    WebUIFragment::component("my-card"),
                    WebUIFragment::raw("</my-card>".to_string()),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>".to_string()),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-card".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<div>card</div>".to_string())],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(webui_protocol::CssStrategy::Link);

        let comp = protocol
            .components
            .entry("my-card".to_string())
            .or_default();
        comp.css_href = "my-card.css".to_string();
        comp.has_client_template = true;
        protocol.populate_style_closures(&["index.html"]);

        let state = test_json!({});
        let mut writer = TestWriter::new();

        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();

        let html = writer.get_content();

        let head_end = html.find("</head>").expect("</head> missing");
        let link_pos = html.find(r#"<link rel="stylesheet" href="my-card.css""#);
        assert!(
            link_pos.is_some_and(|p| p < head_end),
            "Light DOM Link strategy should emit <link rel=stylesheet> in <head>: {html}"
        );
        assert!(
            !html.contains(r#"<link rel="preload""#),
            "Light DOM Link strategy should NOT emit preload (stylesheet already fetches): {html}"
        );
        assert!(
            !html.contains(r#"<style type="module""#),
            "Link strategy should not emit legacy module CSS: {html}"
        );
        assert!(
            !html.contains(r#"<script type="importmap""#),
            "Link strategy should not emit CSS module importmaps: {html}"
        );
    }

    #[test]
    fn link_strategy_emits_stylesheets_in_deterministic_document_order() {
        // Regression: `css_hrefs`/`style_specs` must follow the traversal-ordered
        // `reachable` list (a `Vec<String>`), never a `HashSet<String>` — whose
        // iteration order depends on the process's randomized hash seed and can
        // silently reorder `<link>` tags between renders/process restarts, which
        // in turn can flip cascade-order-sensitive CSS (e.g. same-specificity
        // `order`/`position` rules) and move on-page elements around.
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>".to_string()),
                    structural_fragment("head_end"),
                    WebUIFragment::raw(
                        "</head><body><comp-a></comp-a><comp-b></comp-b><comp-c></comp-c>"
                            .to_string(),
                    ),
                    WebUIFragment::component("comp-a"),
                    WebUIFragment::component("comp-b"),
                    WebUIFragment::component("comp-c"),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>".to_string()),
                ],
                contains_boundary: false,
            },
        );
        for tag in ["comp-a", "comp-b", "comp-c"] {
            fragments.insert(
                tag.to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw(format!("<div>{tag}</div>"))],
                    contains_boundary: false,
                },
            );
        }

        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(webui_protocol::CssStrategy::Link);
        for tag in ["comp-a", "comp-b", "comp-c"] {
            let comp = protocol.components.entry(tag.to_string()).or_default();
            comp.css_href = format!("{tag}.css");
            comp.has_client_template = true;
        }
        protocol.populate_style_closures(&["index.html"]);

        let state = test_json!({});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        let html = writer.get_content();

        let pos_a = html
            .find(r#"href="comp-a.css""#)
            .expect("comp-a.css link missing");
        let pos_b = html
            .find(r#"href="comp-b.css""#)
            .expect("comp-b.css link missing");
        let pos_c = html
            .find(r#"href="comp-c.css""#)
            .expect("comp-c.css link missing");
        assert!(
            pos_a < pos_b && pos_b < pos_c,
            "stylesheet <link> tags must follow document/traversal order \
             (comp-a, comp-b, comp-c), got positions {pos_a}, {pos_b}, {pos_c}: {html}"
        );
    }

    #[test]
    fn link_strategy_preloads_static_shadow_css_in_head() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>".to_string()),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body><my-card>".to_string()),
                    WebUIFragment::component("my-card"),
                    WebUIFragment::raw("</my-card></body></html>".to_string()),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "o-loading-state".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<div>loading</div>".to_string())],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-card".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<template shadowrootmode=\"open\">".to_string()),
                    structural_fragment("shadow_styles:my-card"),
                    WebUIFragment::raw("<div>card</div></template>".to_string()),
                ],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(webui_protocol::CssStrategy::Link);
        let component = protocol
            .components
            .entry("my-card".to_string())
            .or_default();
        component.css_href = "my-card.css".to_string();
        component.has_client_template = true;
        component.uses_shadow_dom = true;
        protocol.populate_style_closures(&["index.html"]);

        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();

        let html = writer.get_content();
        let head_end = html.find("</head>").expect("</head> missing");
        let preload = html
            .find(r#"<link rel="preload" as="style" href="my-card.css">"#)
            .expect("Shadow preload missing");
        let stylesheet = html
            .find(r#"<link rel="stylesheet" href="my-card.css""#)
            .expect("Shadow stylesheet missing");
        assert!(preload < head_end);
        assert!(stylesheet > head_end);
        assert_eq!(html.matches(r#"rel="preload" as="style""#).count(), 1);
    }

    #[test]
    fn tree_local_styles_deduplicate_per_root_and_resume_caller_frame() {
        let fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<html><head>".to_string()),
                        structural_fragment("head_end"),
                        WebUIFragment::raw("</head><body><outer-box>".to_string()),
                        WebUIFragment::component("outer-box"),
                        WebUIFragment::raw("</outer-box></body></html>".to_string()),
                    ],
                    contains_boundary: false,
                },
            ),
            (
                "outer-box".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<template shadowrootmode=\"open\">".to_string()),
                        structural_fragment("shadow_styles:outer-box"),
                        WebUIFragment::raw("<light-card>".to_string()),
                        WebUIFragment::component("light-card"),
                        WebUIFragment::raw("</light-card><light-card>".to_string()),
                        WebUIFragment::component("light-card"),
                        WebUIFragment::raw("</light-card><inner-box>".to_string()),
                        WebUIFragment::component("inner-box"),
                        WebUIFragment::raw("</inner-box><light-card>".to_string()),
                        WebUIFragment::component("light-card"),
                        WebUIFragment::raw("</light-card></template>".to_string()),
                    ],
                    contains_boundary: false,
                },
            ),
            (
                "inner-box".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<template shadowrootmode=\"open\">".to_string()),
                        structural_fragment("shadow_styles:inner-box"),
                        WebUIFragment::raw("<light-card>".to_string()),
                        WebUIFragment::component("light-card"),
                        WebUIFragment::raw("</light-card></template>".to_string()),
                    ],
                    contains_boundary: false,
                },
            ),
            (
                "light-card".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<p>card</p>".to_string())],
                    contains_boundary: false,
                },
            ),
        ]);
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(webui_protocol::CssStrategy::Style);
        for (tag, css, uses_shadow_dom) in [
            ("outer-box", ".outer{}", true),
            ("inner-box", ".inner{}", true),
            ("light-card", ".card{}", false),
        ] {
            let component = protocol.components.entry(tag.to_string()).or_default();
            component.css = css.to_string();
            component.uses_shadow_dom = uses_shadow_dom;
        }
        protocol.populate_style_closures(&["index.html"]);

        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("index.html", "/").with_nonce("css-nonce"),
            &mut writer,
        )
        .unwrap();
        let html = writer.get_content();

        assert_eq!(html.matches("data-webui-resource=\"outer-box\"").count(), 1);
        assert_eq!(html.matches("data-webui-resource=\"inner-box\"").count(), 1);
        assert_eq!(
            html.matches("data-webui-resource=\"light-card\"").count(),
            2,
            "the Light resource installs once in each Shadow tree: {html}"
        );
        assert_eq!(
            html.matches("data-webui-resource=").count(),
            4,
            "outer-box + light-card and inner-box + light-card are the four tree-local installs"
        );
        assert_eq!(
            html.matches("nonce=\"css-nonce\"").count(),
            4,
            "each inline style resource carries the nonce"
        );
        assert!(html.contains(r#"<meta name="webui-nonce" content="css-nonce">"#));
        let inner_end = html.find("</inner-box>").expect("inner host close");
        let caller_continuation = &html[inner_end..];
        let trailing_card = caller_continuation
            .find("<p>card</p>")
            .expect("caller continues after nested Shadow root");
        assert!(trailing_card > 0);
        assert!(
            !caller_continuation.contains("data-webui-resource=\"light-card\""),
            "returning from the nested Shadow root must restore the outer frame's delivered set"
        );
    }

    #[test]
    fn routed_document_styles_are_hoisted_for_the_active_chain() {
        let route = WebUiFragmentRoute {
            path: "/".to_string(),
            fragment_id: "app-shell".to_string(),
            children: vec![
                WebUiFragmentRoute {
                    path: String::new(),
                    fragment_id: "dashboard-page".to_string(),
                    exact: true,
                    ..Default::default()
                },
                WebUiFragmentRoute {
                    path: "details".to_string(),
                    fragment_id: "detail-page".to_string(),
                    exact: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<html><head>"),
                        structural_fragment("head_start"),
                        structural_fragment("head_end"),
                        WebUIFragment::raw("</head><body>"),
                        structural_fragment("body_start"),
                        WebUIFragment::boundary(0, "index.html", "boundary-0", None),
                        WebUIFragment::route_from(route),
                        WebUIFragment::boundary_end(0),
                        structural_fragment("body_end"),
                        WebUIFragment::raw("</body></html>"),
                    ],
                    contains_boundary: true,
                },
            ),
            (
                "app-shell".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<header>App</header>"),
                        WebUIFragment::outlet(),
                    ],
                    contains_boundary: false,
                },
            ),
            (
                "dashboard-page".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<main>Dashboard</main>")],
                    contains_boundary: false,
                },
            ),
            (
                "detail-page".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<main>Detail</main>")],
                    contains_boundary: false,
                },
            ),
        ]);
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(webui_protocol::CssStrategy::Link);
        for tag in ["app-shell", "dashboard-page", "detail-page"] {
            let component = protocol.components.entry(tag.to_string()).or_default();
            component.css_href = format!("/{tag}.css");
            component.has_client_template = true;
        }
        protocol.populate_style_closures(&["index.html"]);

        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        let html = writer.get_content();

        assert_eq!(
            html.matches(r#"data-webui-resource="app-shell""#).count(),
            1,
            "the matched route shell must install once: {html}"
        );
        assert_eq!(
            html.matches(r#"data-webui-resource="dashboard-page""#)
                .count(),
            1,
            "the matched child route must install once: {html}"
        );
        assert!(
            !html.contains(r#"data-webui-resource="detail-page""#),
            "inactive route CSS must not be delivered: {html}"
        );
        let head_end = html.find("</head>").expect("head close");
        let head = &html[..head_end];
        for (resource, href) in [
            ("app-shell", "/app-shell.css"),
            ("dashboard-page", "/dashboard-page.css"),
        ] {
            let encoded_href = crate::html_encode::encode_safe(href);
            assert!(
                head.contains(&format!(
                    r#"<link rel="stylesheet" href="{encoded_href}" data-webui-resource="{resource}" data-webui-strategy="link">"#
                )),
                "Document-targeted route CSS must be render-blocking in head: {html}"
            );
            assert!(
                !head.contains(&format!(
                    r#"<link rel="preload" as="style" href="{encoded_href}">"#
                )),
                "a hoisted stylesheet must not also be preloaded: {html}"
            );
        }
        assert!(
            !head.contains("detail-page.css"),
            "inactive route CSS must not be preloaded: {html}"
        );
        let app_style = html
            .find(r#"data-webui-resource="app-shell""#)
            .expect("app style");
        let dashboard_style = html
            .find(r#"data-webui-resource="dashboard-page""#)
            .expect("dashboard style");
        let app_host = html.find("<app-shell").expect("app route host");
        let dashboard_host = html.find("<dashboard-page").expect("dashboard route host");
        assert!(
            app_style < dashboard_style
                && dashboard_style < head_end
                && head_end < app_host
                && app_host < dashboard_host,
            "matched Document route closures must be hoisted in chain order: {html}"
        );

        let protocol = Protocol::new(protocol);
        let mut streamed = FlushTestWriter::default();
        WebUIHandler::new()
            .render_streaming(
                &protocol,
                &test_json!({}),
                &RenderOptions::new("index.html", "/"),
                &mut streamed,
            )
            .unwrap();
        let streamed_head_end = streamed
            .output
            .find("</head>")
            .expect("streamed head close");
        for resource in ["app-shell", "dashboard-page"] {
            let marker = format!(r#"data-webui-resource="{resource}""#);
            let position = streamed.output.find(&marker).expect("streamed route style");
            assert!(
                position < streamed_head_end,
                "streaming must hoist {resource} into head: {}",
                streamed.output
            );
            assert_eq!(
                streamed.output.matches(&marker).count(),
                1,
                "streaming must not emit {resource} twice: {}",
                streamed.output
            );
        }
    }

    #[test]
    fn routed_styles_take_the_asset_base_in_both_render_modes() {
        let route = WebUiFragmentRoute {
            path: "/app".to_string(),
            fragment_id: "app-shell".to_string(),
            children: vec![WebUiFragmentRoute {
                path: String::new(),
                fragment_id: "dashboard-page".to_string(),
                exact: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<html><head>"),
                        structural_fragment("head_start"),
                        structural_fragment("head_end"),
                        WebUIFragment::raw("</head><body>"),
                        structural_fragment("body_start"),
                        WebUIFragment::boundary(0, "index.html", "boundary-0", None),
                        WebUIFragment::route_from(route),
                        WebUIFragment::boundary_end(0),
                        structural_fragment("body_end"),
                        WebUIFragment::raw("</body></html>"),
                    ],
                    contains_boundary: true,
                },
            ),
            (
                "app-shell".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<header>App</header>"),
                        WebUIFragment::outlet(),
                    ],
                    contains_boundary: false,
                },
            ),
            (
                "dashboard-page".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<main>Dashboard</main>")],
                    contains_boundary: false,
                },
            ),
        ]);
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(webui_protocol::CssStrategy::Link);
        for tag in ["app-shell", "dashboard-page"] {
            let component = protocol.components.entry(tag.to_string()).or_default();
            component.css_href = format!("{tag}.css");
            component.has_client_template = true;
        }
        protocol.asset_base = "/static/b7/".to_string();
        protocol.populate_style_closures(&["index.html"]);
        let protocol = Protocol::new(protocol);
        let options = RenderOptions::new("index.html", "/app");

        let mut ordinary = TestWriter::new();
        let handler =
            WebUIHandler::with_plugin(|| Box::new(plugin::webui::WebUIHydrationPlugin::new()));
        handler
            .render(&protocol, &test_json!({}), &options, &mut ordinary)
            .unwrap();
        let mut streamed = FlushTestWriter::default();
        handler
            .render_streaming(&protocol, &test_json!({}), &options, &mut streamed)
            .unwrap();

        let mut landing = TestWriter::new();
        handler
            .render(
                &protocol,
                &test_json!({}),
                &RenderOptions::new("index.html", "/landing"),
                &mut landing,
            )
            .unwrap();
        let landing = landing.get_content();
        assert!(!landing.contains(r#""chain":"#));
        assert!(landing.contains(r#""documentLinkRoot":"index.html""#));

        let escaped_base = encode_safe("/static/b7/");
        for html in [ordinary.get_content(), streamed.output] {
            assert!(html.contains(r#""documentLinkRoot":"index.html""#));
            let head = &html[..html.find("</head>").expect("head close")];
            for resource in ["app-shell", "dashboard-page"] {
                assert!(
                    head.contains(&format!(
                        r#"<link rel="stylesheet" href="{escaped_base}{resource}.css" data-webui-resource="{resource}" data-webui-strategy="link">"#
                    )),
                    "route CSS must take the asset base: {html}"
                );
            }
        }
    }

    #[test]
    fn bundled_routed_document_stylesheet_is_hoisted_once() {
        let route = WebUiFragmentRoute {
            path: "/".to_string(),
            fragment_id: "dashboard-page".to_string(),
            exact: true,
            ..Default::default()
        };
        let mut protocol = WebUIProtocol::new(HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<html><head>"),
                        structural_fragment("head_start"),
                        structural_fragment("head_end"),
                        WebUIFragment::raw("</head><body>"),
                        WebUIFragment::route_from(route),
                        structural_fragment("body_end"),
                        WebUIFragment::raw("</body></html>"),
                    ],
                    contains_boundary: false,
                },
            ),
            (
                "dashboard-page".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<main>Dashboard</main>")],
                    contains_boundary: false,
                },
            ),
        ]));
        protocol.set_css_strategy(webui_protocol::CssStrategy::Link);
        for tag in ["dashboard-page", "summary-card", "activity-list"] {
            protocol
                .components
                .entry(tag.to_string())
                .or_default()
                .css_href = format!("/{tag}.css");
        }
        protocol.style_closures.insert(
            "index.html".to_string(),
            webui_protocol::ComponentStyleClosure::default(),
        );
        protocol.style_closures.insert(
            "dashboard-page".to_string(),
            webui_protocol::ComponentStyleClosure {
                component_tags: vec![
                    "dashboard-page".to_string(),
                    "summary-card".to_string(),
                    "activity-list".to_string(),
                ],
                style_chunks: vec![0],
            },
        );
        protocol.style_chunks.push(webui_protocol::StyleChunk {
            name: "_chunk-dashboard-page-3".to_string(),
            css: String::new(),
            css_href: "/_chunk-dashboard-page-3.css".to_string(),
            component_tags: vec![
                "dashboard-page".to_string(),
                "summary-card".to_string(),
                "activity-list".to_string(),
            ],
            css_strategy: None,
        });

        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        let html = writer.get_content();
        let head_end = html.find("</head>").expect("head close");
        let marker = r#"data-webui-resource="_chunk-dashboard-page-3""#;
        let style = html.find(marker).expect("bundled route stylesheet");

        assert!(
            style < head_end,
            "bundled route CSS must be in head: {html}"
        );
        assert_eq!(
            html.matches(marker).count(),
            1,
            "the route host must not emit the hoisted chunk again: {html}"
        );
        let bundled_href = crate::html_encode::encode_safe("/_chunk-dashboard-page-3.css");
        assert!(
            !html.contains(&format!(
                r#"<link rel="preload" as="style" href="{bundled_href}">"#
            )),
            "the applied bundled stylesheet must not also be preloaded: {html}"
        );
    }

    #[test]
    fn routed_document_inline_styles_are_hoisted() {
        for strategy in [
            webui_protocol::CssStrategy::Style,
            webui_protocol::CssStrategy::Module,
        ] {
            let route = WebUiFragmentRoute {
                path: "/".to_string(),
                fragment_id: "dashboard-page".to_string(),
                exact: true,
                ..Default::default()
            };
            let mut protocol = WebUIProtocol::new(HashMap::from([
                (
                    "index.html".to_string(),
                    FragmentList {
                        fragments: vec![
                            WebUIFragment::raw("<html><head>"),
                            structural_fragment("head_start"),
                            structural_fragment("head_end"),
                            WebUIFragment::raw("</head><body>"),
                            WebUIFragment::route_from(route),
                            structural_fragment("body_end"),
                            WebUIFragment::raw("</body></html>"),
                        ],
                        contains_boundary: false,
                    },
                ),
                (
                    "dashboard-page".to_string(),
                    FragmentList {
                        fragments: vec![WebUIFragment::raw("<main>Dashboard</main>")],
                        contains_boundary: false,
                    },
                ),
            ]));
            protocol.set_css_strategy(strategy);
            protocol
                .components
                .entry("dashboard-page".to_string())
                .or_default()
                .css = ".dashboard{display:grid}".to_string();
            protocol.populate_style_closures(&["index.html"]);

            let mut writer = TestWriter::new();
            WebUIHandler::with_plugin(|| Box::new(plugin::webui::WebUIHydrationPlugin::new()))
                .render(
                    &Protocol::new(protocol),
                    &test_json!({}),
                    &RenderOptions::new("index.html", "/"),
                    &mut writer,
                )
                .unwrap();
            let html = writer.get_content();
            let head_end = html.find("</head>").expect("head close");
            let marker = r#"data-webui-resource="dashboard-page""#;
            let style = html.find(marker).expect("route style fallback");
            let host = html.find("<dashboard-page").expect("dashboard route host");
            let strategy_name = if strategy == webui_protocol::CssStrategy::Module {
                "module"
            } else {
                "style"
            };
            let style_marker = format!(
                r#"data-webui-resource="dashboard-page" data-webui-strategy="{strategy_name}""#
            );
            assert!(html.contains(r#""componentStyles""#));
            assert!(!html.contains(r#""documentLinkRoot""#));

            assert!(
                style < head_end && head_end < host,
                "{strategy:?} route CSS must be applied in head before its host: {html}"
            );
            assert_eq!(
                html.matches(&style_marker).count(),
                1,
                "{strategy:?} route CSS must not be emitted twice: {html}"
            );
        }
    }

    #[test]
    fn light_route_inside_static_shadow_root_is_only_preloaded_in_head() {
        let route = WebUiFragmentRoute {
            path: "/".to_string(),
            fragment_id: "dashboard-page".to_string(),
            exact: true,
            ..Default::default()
        };
        let mut protocol = WebUIProtocol::new(HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<html><head>"),
                        structural_fragment("head_start"),
                        structural_fragment("head_end"),
                        WebUIFragment::raw("</head><body><outer-box>"),
                        WebUIFragment::component("outer-box"),
                        WebUIFragment::raw("</outer-box></body></html>"),
                    ],
                    contains_boundary: false,
                },
            ),
            (
                "outer-box".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<template shadowrootmode=\"open\">"),
                        structural_fragment("shadow_styles:outer-box"),
                        WebUIFragment::route_from(route),
                        WebUIFragment::raw("</template>"),
                    ],
                    contains_boundary: false,
                },
            ),
            (
                "dashboard-page".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<main>Dashboard</main>")],
                    contains_boundary: false,
                },
            ),
        ]));
        protocol.set_css_strategy(webui_protocol::CssStrategy::Link);
        for tag in ["outer-box", "dashboard-page"] {
            protocol
                .components
                .entry(tag.to_string())
                .or_default()
                .css_href = format!("/{tag}.css");
        }
        protocol
            .components
            .get_mut("outer-box")
            .expect("outer-box component")
            .uses_shadow_dom = true;
        protocol.populate_style_closures(&["index.html"]);

        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        let html = writer.get_content();
        let head_end = html.find("</head>").expect("head close");
        let head = &html[..head_end];
        let dashboard_style = html
            .find(r#"data-webui-resource="dashboard-page""#)
            .expect("tree-local dashboard stylesheet");
        let shadow_start = html
            .find("<template shadowrootmode=\"open\">")
            .expect("Shadow template");
        let dashboard_host = html.find("<dashboard-page").expect("dashboard route host");
        let dashboard_href = crate::html_encode::encode_safe("/dashboard-page.css");

        assert!(
            head.contains(&format!(
                r#"<link rel="preload" as="style" href="{dashboard_href}">"#
            )),
            "Shadow-targeted route CSS must start loading from head: {html}"
        );
        assert!(
            !head.contains(r#"data-webui-resource="dashboard-page""#),
            "Shadow-targeted route CSS must not be applied to Document: {html}"
        );
        assert!(
            shadow_start < dashboard_style && dashboard_style < dashboard_host,
            "the applying stylesheet must remain inside the owning ShadowRoot: {html}"
        );
    }

    #[test]
    fn isolated_shadow_entry_does_not_emit_document_preloads() {
        let route = WebUiFragmentRoute {
            path: "/".to_string(),
            fragment_id: "dashboard-page".to_string(),
            exact: true,
            ..Default::default()
        };
        let mut protocol = WebUIProtocol::new(HashMap::from([
            (
                "outer-box".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<template shadowrootmode=\"open\">"),
                        structural_fragment("shadow_styles:outer-box"),
                        WebUIFragment::route_from(route),
                        WebUIFragment::raw("</template>"),
                    ],
                    contains_boundary: false,
                },
            ),
            (
                "dashboard-page".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<main>Dashboard</main>")],
                    contains_boundary: false,
                },
            ),
        ]));
        protocol.set_css_strategy(webui_protocol::CssStrategy::Link);
        for tag in ["outer-box", "dashboard-page"] {
            protocol
                .components
                .entry(tag.to_string())
                .or_default()
                .css_href = format!("/{tag}.css");
        }
        protocol
            .components
            .get_mut("outer-box")
            .expect("outer-box component")
            .uses_shadow_dom = true;
        protocol.populate_style_closures(&["outer-box"]);

        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("outer-box", "/"),
            &mut writer,
        )
        .unwrap();
        let html = writer.get_content();

        assert!(
            html.starts_with("<template shadowrootmode=\"open\">"),
            "isolated component output must not be prefixed with document metadata: {html}"
        );
        assert!(
            !html.contains(r#"<link rel="preload""#),
            "an isolated Shadow entry has no Document head for preloads: {html}"
        );
        assert!(
            html.contains(r#"data-webui-resource="dashboard-page""#),
            "the route stylesheet must still install inside the ShadowRoot: {html}"
        );
    }

    #[test]
    fn routed_shadow_styles_stay_tree_local_and_deduplicate_static_resources() {
        let route = WebUiFragmentRoute {
            path: "/".to_string(),
            fragment_id: "app-shell".to_string(),
            children: vec![
                WebUiFragmentRoute {
                    path: String::new(),
                    fragment_id: "dashboard-page".to_string(),
                    exact: true,
                    ..Default::default()
                },
                WebUiFragmentRoute {
                    path: "details".to_string(),
                    fragment_id: "detail-page".to_string(),
                    exact: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<html><head>"),
                        structural_fragment("head_start"),
                        structural_fragment("head_end"),
                        WebUIFragment::raw("</head><body>"),
                        structural_fragment("body_start"),
                        WebUIFragment::boundary(0, "index.html", "boundary-0", None),
                        WebUIFragment::route_from(route),
                        WebUIFragment::boundary_end(0),
                        structural_fragment("body_end"),
                        WebUIFragment::raw("</body></html>"),
                    ],
                    contains_boundary: true,
                },
            ),
            (
                "app-shell".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<template shadowrootmode=\"open\">"),
                        structural_fragment("shadow_styles:app-shell"),
                        WebUIFragment::raw("<shared-card"),
                        structural_fragment("streaming_root:shared-card"),
                        WebUIFragment::raw(">"),
                        WebUIFragment::component("shared-card"),
                        WebUIFragment::raw("</shared-card>"),
                        WebUIFragment::outlet(),
                        WebUIFragment::raw("</template>"),
                    ],
                    contains_boundary: false,
                },
            ),
            (
                "dashboard-page".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<shared-card"),
                        structural_fragment("streaming_root:shared-card"),
                        WebUIFragment::raw(">"),
                        WebUIFragment::component("shared-card"),
                        WebUIFragment::raw("</shared-card><main>Dashboard</main>"),
                    ],
                    contains_boundary: false,
                },
            ),
            (
                "detail-page".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<main>Detail</main>")],
                    contains_boundary: false,
                },
            ),
            (
                "shared-card".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<p>Shared</p>")],
                    contains_boundary: false,
                },
            ),
        ]);
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(webui_protocol::CssStrategy::Style);
        for tag in ["app-shell", "dashboard-page", "detail-page", "shared-card"] {
            let component = protocol.components.entry(tag.to_string()).or_default();
            component.css = format!(".{tag}{{display:block}}");
            component.has_client_template = true;
        }
        protocol
            .components
            .get_mut("app-shell")
            .expect("app shell component")
            .uses_shadow_dom = true;
        protocol.populate_style_closures(&["index.html"]);

        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        let html = writer.get_content();

        for resource in ["app-shell", "shared-card", "dashboard-page"] {
            assert_eq!(
                html.matches(&format!(r#"data-webui-resource="{resource}""#))
                    .count(),
                1,
                "{resource} must install once in the active ShadowRoot: {html}"
            );
        }
        assert!(
            !html.contains(r#"data-webui-resource="detail-page""#),
            "inactive route CSS must not enter the ShadowRoot: {html}"
        );
        let shadow_start = html
            .find("<template shadowrootmode=\"open\">")
            .expect("Shadow template");
        let dashboard_style = html
            .find(r#"data-webui-resource="dashboard-page""#)
            .expect("dashboard style");
        let dashboard_host = html.find("<dashboard-page").expect("dashboard route host");
        let shadow_end = html.find("</template>").expect("Shadow template close");
        assert!(
            shadow_start < dashboard_style
                && dashboard_style < dashboard_host
                && dashboard_host < shadow_end,
            "active route CSS must precede its generated host inside the owning ShadowRoot: {html}"
        );

        let protocol = Protocol::new(protocol);
        let mut streamed = FlushTestWriter::default();
        WebUIHandler::new()
            .render_streaming(
                &protocol,
                &test_json!({}),
                &RenderOptions::new("index.html", "/"),
                &mut streamed,
            )
            .unwrap();
        for resource in ["app-shell", "shared-card"] {
            assert_eq!(
                streamed
                    .output
                    .matches(&format!(r#"data-webui-resource="{resource}""#))
                    .count(),
                1,
                "streaming must preserve tree-local delivery for {resource}: {}",
                streamed.output
            );
        }
        assert!(
            !streamed
                .output
                .contains(r#"data-webui-resource="dashboard-page""#),
            "route CSS is carried by the streamed checkpoint rather than installed before the route host: {}",
            streamed.output
        );
        assert!(
            streamed
                .output
                .contains(r#""dashboard-page":{"css":".dashboard-page{display:block}""#)
                && streamed
                    .output
                    .contains(r#""dashboard-page":["dashboard-page","shared-card"]"#),
            "streamed route CSS metadata must preserve tree ownership and cascade order: {}",
            streamed.output
        );
        assert!(
            !streamed
                .output
                .contains(r#"data-webui-resource="detail-page""#),
            "streaming must omit inactive route CSS: {}",
            streamed.output
        );
    }

    #[test]
    fn document_styles_follow_doctype_before_headless_document_content() {
        for entry_fragments in [
            vec![
                WebUIFragment::raw("<!DOCTYPE html><html><body>"),
                structural_fragment("body_start"),
                WebUIFragment::raw("<my-card>"),
                WebUIFragment::component("my-card"),
                WebUIFragment::raw("</my-card></body></html>"),
            ],
            vec![
                WebUIFragment::raw("<!doctype html><html><my-card>"),
                WebUIFragment::component("my-card"),
                WebUIFragment::raw("</my-card></html>"),
            ],
        ] {
            let mut protocol = WebUIProtocol::new(HashMap::from([
                (
                    "index.html".to_string(),
                    FragmentList {
                        fragments: entry_fragments,
                        contains_boundary: false,
                    },
                ),
                (
                    "my-card".to_string(),
                    FragmentList {
                        fragments: vec![WebUIFragment::raw("<p>card</p>")],
                        contains_boundary: false,
                    },
                ),
            ]));
            protocol.set_css_strategy(webui_protocol::CssStrategy::Style);
            let component = protocol
                .components
                .entry("my-card".to_string())
                .or_default();
            component.css = ".card{color:red}".to_string();
            component.uses_shadow_dom = false;
            protocol.populate_style_closures(&["index.html"]);

            let mut writer = TestWriter::new();
            handle(
                &protocol,
                &test_json!({}),
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .expect("render");
            let html = writer.get_content();

            assert!(
                html.to_ascii_lowercase().starts_with("<!doctype html>"),
                "the doctype must remain the first document token: {html}"
            );
            let style = html.find("data-webui-resource=\"my-card\"").expect("style");
            let document = html.find("<html").expect("document root");
            let component = html.find("<my-card>").expect("component host");
            assert!(
                style < document && style < component,
                "headless document styles must precede document content: {html}"
            );
        }
    }

    #[test]
    fn authored_shadow_component_can_render_as_entry_fragment() {
        let mut protocol = WebUIProtocol::new(HashMap::from([(
            "my-card".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<template shadowrootmode=\"open\">"),
                    structural_fragment("shadow_styles:my-card"),
                    WebUIFragment::raw("<p>card</p></template>"),
                ],
                contains_boundary: false,
            },
        )]));
        protocol.set_css_strategy(webui_protocol::CssStrategy::Style);
        let component = protocol
            .components
            .entry("my-card".to_string())
            .or_default();
        component.css = ".card{color:red}".to_string();
        component.uses_shadow_dom = true;
        protocol.populate_style_closures(&["my-card"]);

        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("my-card", "/"),
            &mut writer,
        )
        .expect("render");
        let html = writer.get_content();

        assert!(html.starts_with("<template shadowrootmode=\"open\"><style "));
        assert_eq!(html.matches("data-webui-resource=\"my-card\"").count(), 1);
        assert!(html.ends_with("<p>card</p></template>"));
    }

    #[test]
    fn component_style_closures_escape_mixed_case_style_end_tags() {
        for strategy in [
            webui_protocol::CssStrategy::Style,
            webui_protocol::CssStrategy::Module,
        ] {
            let mut protocol = WebUIProtocol::new(HashMap::from([
                (
                    "index.html".to_string(),
                    FragmentList {
                        fragments: vec![
                            WebUIFragment::raw("<html><head>"),
                            structural_fragment("head_end"),
                            WebUIFragment::raw("</head><body><safe-card>"),
                            WebUIFragment::component("safe-card"),
                            WebUIFragment::raw("</safe-card></body></html>"),
                        ],
                        contains_boundary: false,
                    },
                ),
                (
                    "safe-card".to_string(),
                    FragmentList {
                        fragments: vec![WebUIFragment::raw("<p>Safe</p>")],
                        contains_boundary: false,
                    },
                ),
            ]));
            protocol.set_css_strategy(strategy);
            protocol.components.insert(
                "safe-card".to_string(),
                webui_protocol::ComponentData {
                    css: ".safe{content:'</StYlE>'}".to_string(),
                    ..Default::default()
                },
            );
            protocol.populate_style_closures(&["index.html"]);
            let mut writer = TestWriter::new();

            handle(
                &protocol,
                &test_json!({}),
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();

            let html = writer.get_content();
            assert!(html.contains(".safe{content:'<\\/StYlE>'}"), "{html}");
            assert!(!html.contains(".safe{content:'</StYlE>'}"), "{html}");
        }
    }

    #[test]
    fn shadow_closure_supports_link_and_module_ssr_paths() {
        for strategy in [
            webui_protocol::CssStrategy::Link,
            webui_protocol::CssStrategy::Module,
        ] {
            let mut protocol = WebUIProtocol::new(HashMap::from([
                (
                    "index.html".to_string(),
                    FragmentList {
                        fragments: vec![
                            WebUIFragment::raw("<html><head>".to_string()),
                            structural_fragment("head_end"),
                            WebUIFragment::raw("</head><body><my-card>".to_string()),
                            WebUIFragment::component("my-card"),
                            WebUIFragment::raw("</my-card></body></html>".to_string()),
                        ],
                        contains_boundary: false,
                    },
                ),
                (
                    "my-card".to_string(),
                    FragmentList {
                        fragments: vec![
                            WebUIFragment::raw("<template shadowrootmode=\"open\">".to_string()),
                            structural_fragment("shadow_styles:my-card"),
                            WebUIFragment::raw("<p>card</p></template>".to_string()),
                        ],
                        contains_boundary: false,
                    },
                ),
            ]));
            protocol.set_css_strategy(strategy);
            let component = protocol
                .components
                .entry("my-card".to_string())
                .or_default();
            component.css = ".card{color:red}".to_string();
            component.css_href = "/my-card.css".to_string();
            component.uses_shadow_dom = true;
            protocol.populate_style_closures(&["index.html"]);

            let mut writer = TestWriter::new();
            handle(
                &protocol,
                &test_json!({}),
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
            let html = writer.get_content();
            match strategy {
                webui_protocol::CssStrategy::Link => {
                    let escaped_href = crate::html_encode::encode_safe("/my-card.css");
                    assert!(html.contains(&format!(
                        "<template shadowrootmode=\"open\"><link rel=\"stylesheet\" href=\"{escaped_href}\" data-webui-resource=\"my-card\" data-webui-strategy=\"link\">"
                    )));
                }
                webui_protocol::CssStrategy::Module => {
                    assert!(html.contains(
                        "<template shadowrootmode=\"open\"><style data-webui-resource=\"my-card\" data-webui-strategy=\"module\">.card{color:red}</style>"
                    ));
                    assert_eq!(html.matches("<script type=\"importmap\"").count(), 1);
                }
                webui_protocol::CssStrategy::Style => unreachable!(),
            }
        }
    }

    #[test]
    fn test_module_preloads_emit_in_head_in_compiler_order() {
        // The whole value of these hints is ordering: preloads are issued in
        // document order over one connection, so the largest chunk must go
        // first. The compiler sorts; the handler must not reorder or dedupe.
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw(
                        r#"<html><head><script type="module" async src="/index.js"></script>"#
                            .to_string(),
                    ),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body>".to_string()),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>".to_string()),
                ],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::new(fragments);
        protocol.module_preloads = vec!["/chunk-big.js".to_string(), "/chunk-small.js".to_string()];

        let state = test_json!({});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();

        let html = writer.get_content();
        let head_end = html.find("</head>").expect("</head> missing");
        let head = &html[..head_end];
        assert!(
            head.contains(
                r#"<link rel="modulepreload" href="/chunk-big.js"><link rel="modulepreload" href="/chunk-small.js">"#
            ),
            "hints must appear in <head> in the compiler's order: {html}"
        );
    }

    #[test]
    fn module_preloads_carry_the_escaped_request_nonce() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>".to_string()),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body></body></html>".to_string()),
                ],
                contains_boundary: false,
            },
        );
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.module_preloads = vec!["/shared.js".to_string(), "/another.js".to_string()];
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("index.html", "/").with_nonce("request\"nonce"),
            &mut writer,
        )
        .unwrap();
        let escaped = crate::html_encode::encode_safe("request\"nonce");
        for href in &protocol.module_preloads {
            assert!(writer.get_content().contains(&format!(
                "<link rel=\"modulepreload\" href=\"{href}\" nonce=\"{escaped}\">"
            )));
        }
    }

    #[test]
    fn test_link_strategy_head_links_follow_document_order() {
        // Regression for #381: Link-strategy <head> CSS <link> tags must be
        // emitted in document/traversal order, not alphabetical tag order.
        // Document order here is <z-widget> then <a-widget>; an alphabetical
        // sort would (incorrectly) place a-widget first.
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>".to_string()),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body><z-widget>".to_string()),
                    WebUIFragment::component("z-widget"),
                    WebUIFragment::raw("</z-widget><a-widget>".to_string()),
                    WebUIFragment::component("a-widget"),
                    WebUIFragment::raw("</a-widget>".to_string()),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>".to_string()),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "z-widget".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<div>z</div>".to_string())],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "a-widget".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<div>a</div>".to_string())],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(webui_protocol::CssStrategy::Link);

        let z = protocol
            .components
            .entry("z-widget".to_string())
            .or_default();
        z.css_href = "z-widget.css".to_string();
        z.has_client_template = true;

        let a = protocol
            .components
            .entry("a-widget".to_string())
            .or_default();
        a.css_href = "a-widget.css".to_string();
        a.has_client_template = true;
        protocol.populate_style_closures(&["index.html"]);

        let state = test_json!({});
        let mut writer = TestWriter::new();

        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();

        let html = writer.get_content();
        let head_end = html.find("</head>").expect("</head> missing");
        let head_section = &html[..head_end];

        let z_pos = head_section
            .find(r#"<link rel="stylesheet" href="z-widget.css""#)
            .expect("z-widget stylesheet link missing from <head>");
        let a_pos = head_section
            .find(r#"<link rel="stylesheet" href="a-widget.css""#)
            .expect("a-widget stylesheet link missing from <head>");

        assert!(
            z_pos < a_pos,
            "CSS <link> tags must follow document order (z-widget before \
             a-widget), not alphabetical order: {html}"
        );
    }

    #[test]
    fn test_css_module_emitted_in_component_light_dom() {
        // CSS module <style> tags are emitted inline in the component's light DOM,
        // not in <head>. This keeps SSR output lean — only rendered components
        // get their style definitions.
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>".to_string()),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body><my-card>".to_string()),
                    WebUIFragment::component("my-card"),
                    WebUIFragment::raw("</my-card>".to_string()),
                    WebUIFragment::raw("</body></html>".to_string()),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-card".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw(r#"<p>hi</p>"#.to_string())],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(webui_protocol::CssStrategy::Module);
        protocol
            .components
            .entry("my-card".to_string())
            .or_default()
            .css = "p{color:red}".to_string();
        protocol.populate_style_closures(&["index.html"]);
        let state = test_json!({});
        let mut writer = TestWriter::new();

        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();

        let html = writer.get_content();

        // CSS module importmap must be INSIDE the component tag (light DOM)
        let tag_open = html.find("<my-card>").expect("<my-card> missing");
        let css_pos = html
            .find(r#"<script type="importmap""#)
            .expect("CSS module importmap missing");
        let tag_close = html.rfind("</my-card>").expect("</my-card> missing");
        assert!(
            css_pos > tag_open && css_pos < tag_close,
            "CSS module should be inside component light DOM: {html}"
        );

        // <head> should NOT contain module styles
        let head_end = html.find("</head>").expect("</head> missing");
        assert!(
            css_pos > head_end,
            "CSS module should not be in <head>: {html}"
        );
    }

    #[test]
    fn styled_protocol_without_closures_is_rejected_for_full_ssr() {
        let mut protocol = WebUIProtocol::default();
        protocol.fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<legacy-card>"),
                        WebUIFragment::component("legacy-card"),
                        WebUIFragment::raw("</legacy-card>"),
                    ],
                    contains_boundary: false,
                },
            ),
            (
                "legacy-card".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<p>Legacy</p>")],
                    contains_boundary: false,
                },
            ),
        ]);
        protocol.components.insert(
            "legacy-card".to_string(),
            webui_protocol::ComponentData {
                css: ".legacy{color:red}".to_string(),
                ..Default::default()
            },
        );
        protocol.set_css_strategy(webui_protocol::CssStrategy::Module);
        let mut writer = TestWriter::new();

        let error = handle(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .expect_err("styled protocols require closure metadata");
        assert!(error
            .to_string()
            .contains("component style closure metadata is required"));
    }

    #[test]
    fn test_css_module_emitted_for_route_components() {
        // Route components get CSS modules emitted inline in their light DOM.
        let template = r#"<h1>Dashboard</h1>"#;

        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>".to_string()),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body>".to_string()),
                    WebUIFragment::route("/", "dash-page"),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>".to_string()),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "dash-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw(template.to_string())],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(webui_protocol::CssStrategy::Module);
        let comp = protocol
            .components
            .entry("dash-page".to_string())
            .or_default();
        comp.css = "h1{font-size:2rem}".to_string();
        comp.has_client_template = true;
        protocol.populate_style_closures(&["index.html"]);
        let state = test_json!({});
        let mut writer = TestWriter::new();

        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();

        let html = writer.get_content();

        assert!(
            html.contains(r#""dash-page":"data:text/css,h1{font-size:2rem}""#),
            "Route component should have CSS module importmap with data: URI: {html}"
        );
        assert!(
            html.contains("<h1>Dashboard</h1>"),
            "Route component should render content: {html}"
        );
        let fallback = html
            .find(r#"data-webui-resource="dash-page" data-webui-strategy="module""#)
            .expect("route Module fallback");
        let host_open = html.find("<dash-page>").expect("route host");
        let content = html.find("<h1>Dashboard</h1>").expect("route content");
        assert!(
            fallback < host_open && host_open < content,
            "the Module fallback must precede the generated Light route host: {html}"
        );
        // The importmap belongs to the component's own Light DOM, never to the
        // route element. The router only treats `<link>`/`<style>` markers as
        // route-owned styles, so an importmap emitted as a direct route child
        // would be cleared on navigation and mistaken for the mounted
        // component. Keep it inside the host so that can never happen.
        let importmap = html
            .find(r#"<script type="importmap""#)
            .expect("route CSS module importmap");
        assert!(
            host_open < importmap,
            "the CSS module importmap must live inside the route host, not as a route child: {html}"
        );
    }

    #[test]
    fn test_head_css_link_skipped_for_components_without_css() {
        // Regression: components without CSS files must not get <link> tags
        // in <head>, otherwise the browser requests a 404.
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>".to_string()),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body>".to_string()),
                    WebUIFragment::component("has-css"),
                    WebUIFragment::component("no-css"),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>".to_string()),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "has-css".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>styled</p>".to_string())],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "no-css".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>plain</p>".to_string())],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(webui_protocol::CssStrategy::Link);

        // Only has-css has an external stylesheet (Link strategy)
        protocol
            .components
            .entry("has-css".to_string())
            .or_default()
            .css_href = "has-css.css".to_string();
        protocol
            .components
            .entry("no-css".to_string())
            .or_default()
            .has_client_template = true;
        protocol.populate_style_closures(&["index.html"]);

        let state = test_json!({});
        let mut writer = TestWriter::new();

        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        handler
            .handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();

        let html = writer.get_content();
        assert!(
            html.contains(r#"<link rel="stylesheet" href="has-css.css""#),
            "Component with CSS should get a <link rel=stylesheet> in <head>: {html}"
        );
        assert!(
            !html.contains("no-css.css"),
            "Component without CSS must NOT get a <link> in <head>: {html}"
        );
    }

    #[test]
    fn test_reachable_unrendered_components_get_templates_and_css_but_not_inventory() {
        // Simulates a page where app-shell renders cart-panel, but cart-panel
        // contains an <if> block with product-card inside. When the condition
        // is false (empty cart), product-card is NOT rendered — but it IS
        // reachable from the fragment graph. Its template metadata and CSS module
        // definition must be in the output so the client can mount it when
        // the <if> flips true. However, its bit must NOT be set in the
        // inventory — the inventory tracks what was actually rendered.
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>".to_string()),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body><app-shell>".to_string()),
                    WebUIFragment::component("app-shell"),
                    WebUIFragment::raw("</app-shell>".to_string()),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>".to_string()),
                ],
                contains_boundary: false,
            },
        );
        // app-shell contains a cart panel
        fragments.insert(
            "app-shell".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>Shell</div>".to_string()),
                    WebUIFragment::component("cart-panel"),
                ],
                contains_boundary: false,
            },
        );
        // cart-panel has an <if> block containing product-card
        fragments.insert(
            "cart-panel".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<aside>".to_string()),
                    WebUIFragment::if_cond(ConditionExpr::identifier("hasItems"), "cart-items"),
                    WebUIFragment::raw("</aside>".to_string()),
                ],
                contains_boundary: false,
            },
        );
        // cart-items (if block body) contains product-card
        fragments.insert(
            "cart-items".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("product-card")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "product-card".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<div>Card</div>".to_string())],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(webui_protocol::CssStrategy::Module);
        protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
        for name in ["app-shell", "cart-panel", "product-card"] {
            let comp = protocol.components.entry(name.to_string()).or_default();
            comp.has_client_template = true;
            comp.css = format!(".{name}{{display:block}}");
            if name == "cart-panel" {
                comp.hydration_mode = StateProjectionMode::Keys as i32;
                comp.hydration_keys = vec!["hasItems".to_string()];
            }
        }
        protocol.populate_style_closures(&["index.html"]);

        // Render with hasItems=false — product-card should NOT be rendered
        let state = test_json!({ "hasItems": false });
        let mut writer = TestWriter::new();

        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        handler
            .handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();

        let html = writer.get_content();

        assert!(
            html.contains(r#"<script type="application/json" id="webui-data">"#),
            "non-executable SSR metadata should be emitted in the webui-data block: {html}"
        );
        assert!(
            html.contains(r#""state":{"hasItems":false}"#),
            "SSR state should live in the JSON data block: {html}"
        );
        assert!(
            !html.contains(r#""inventory":"#),
            "AOT-only SSR must not emit legacy template inventory: {html}"
        );
        assert!(
            !html.contains(r#""templates":"#),
            "AOT-only SSR must not emit interpreted template JSON: {html}"
        );
        assert!(
            !html.contains("window.__webui={\""),
            "executable bootstrap must not embed the window.__webui JSON literal: {html}"
        );
        assert!(
            !html.contains(r#"document.getElementById("webui-data")"#),
            "SSR must not parse webui-data; client packages own that lazy load: {html}"
        );
        assert!(
            !html.contains("window.__webui=w;"),
            "executable bootstrap must not replace existing window.__webui registrations: {html}"
        );
        assert!(
            !html.contains("templateFns"),
            "compiled conditions must not use a script side channel: {html}"
        );

        // product-card CSS module IS in the output — reachable components need
        // their stylesheet definitions for client-side <if> activation.
        assert!(
            html.contains(r#""product-card":"data:text/css,"#),
            "reachable product-card CSS module importmap should be emitted: {html}"
        );
        assert!(
            html.contains(r#""styles":["app-shell","cart-panel","product-card"]"#),
            "reachable style specifiers should be emitted: {html}"
        );
    }

    #[test]
    fn component_asset_manifest_falls_back_to_body_start() {
        let fragments = HashMap::from([(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<body>".to_string()),
                    structural_fragment("body_start"),
                    WebUIFragment::raw("<main>Body-only host</main></body>".to_string()),
                ],
                contains_boundary: false,
            },
        )]);
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.component_asset_style_preloads = vec![ComponentAssetStylePreload {
            root: "lazy-panel".to_string(),
            style_hrefs: vec!["/assets/lazy-panel.css".to_string()],
        }];
        let mut writer = TestWriter::new();

        handle(
            &protocol,
            &Value::Null,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();

        assert_eq!(
            writer.get_content(),
            r#"<body><script type="application/json" id="webui-component-assets">{"lazy-panel":["/assets/lazy-panel.css"]}</script><main>Body-only host</main></body>"#
        );
    }

    #[test]
    fn component_asset_styles_emit_once_when_body_precedes_head() {
        let fragments = HashMap::from([(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<body>".to_string()),
                    structural_fragment("body_start"),
                    WebUIFragment::raw("</body><head>".to_string()),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head>".to_string()),
                ],
                contains_boundary: false,
            },
        )]);
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.component_asset_style_preloads = vec![ComponentAssetStylePreload {
            root: "lazy-panel".to_string(),
            style_hrefs: vec!["/assets/lazy-panel.css".to_string()],
        }];
        let mut writer = TestWriter::new();

        handle(
            &protocol,
            &Value::Null,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();

        assert_eq!(
            writer
                .get_content()
                .matches(r#"id="webui-component-assets""#)
                .count(),
            1
        );
    }

    #[test]
    fn light_component_asset_styles_apply_at_head_end() {
        let fragments = HashMap::from([(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>".to_string()),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body></body></html>".to_string()),
                ],
                contains_boundary: false,
            },
        )]);
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(webui_protocol::CssStrategy::Link);
        for root in ["lazy-panel", "secondary-panel"] {
            protocol.components.insert(
                root.to_string(),
                webui_protocol::ComponentData {
                    uses_shadow_dom: false,
                    ..Default::default()
                },
            );
        }
        protocol.component_asset_style_preloads = vec![
            ComponentAssetStylePreload {
                root: "lazy-panel".to_string(),
                style_hrefs: vec![
                    "/assets/lazy-panel.css".to_string(),
                    "/assets/shared.css".to_string(),
                ],
            },
            ComponentAssetStylePreload {
                root: "secondary-panel".to_string(),
                style_hrefs: vec![
                    "/assets/secondary-panel.css".to_string(),
                    "/assets/shared.css".to_string(),
                ],
            },
        ];
        let mut writer = TestWriter::new();

        handle(
            &protocol,
            &Value::Null,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();

        let html = writer.get_content();
        assert_eq!(html.matches(r#"rel="stylesheet""#).count(), 3);
        assert_eq!(html.matches("/assets/shared.css").count(), 1);
        assert!(!html.contains(COMPONENT_ASSET_MANIFEST_ID));
        let links_end = html
            .find(r#"<link rel="stylesheet" href="/assets/secondary-panel.css">"#)
            .expect("asset stylesheet must be emitted");
        let head_end = html.find("</head>").expect("head must close");
        assert!(links_end < head_end);
    }

    // ── CSP nonce on CSS module importmap ───────────────────────────
    //
    // When `RenderOptions::with_nonce(...)` is set, every inline
    // `<script type="importmap">` definition emitted during SSR for a
    // component CSS module must include `nonce="VALUE"` so strict CSP
    // `script-src 'nonce-...'` policies allow it. The without-nonce case
    // is already covered by other CSS module tests (e.g.
    // `test_css_module_emitted_for_route_components`).

    #[test]
    fn test_css_module_emits_nonce_attribute_when_nonce_set() {
        // Per-component first-render path (`emit_css_module`).
        let template = r#"<h1>Dashboard</h1>"#;

        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>".to_string()),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body>".to_string()),
                    WebUIFragment::route("/", "dash-page"),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>".to_string()),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "dash-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw(template.to_string())],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(webui_protocol::CssStrategy::Module);
        let comp = protocol
            .components
            .entry("dash-page".to_string())
            .or_default();
        comp.css = "h1{font-size:2rem}".to_string();
        comp.has_client_template = true;
        protocol.populate_style_closures(&["index.html"]);
        let state = test_json!({});
        let mut writer = TestWriter::new();

        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/").with_nonce("test-nonce-123"),
            &mut writer,
        )
        .unwrap();

        let html = writer.get_content();

        assert!(
            html.contains(
                r#"<script type="importmap" nonce="test-nonce-123" data-webui-resource="dash-page">{"imports":{"dash-page":"data:text/css,h1{font-size:2rem}"}}</script>"#
            ),
            "CSS module importmap tag should include nonce attribute in canonical order: {html}"
        );
    }

    #[test]
    fn test_unrendered_css_module_emits_nonce_attribute_when_nonce_set() {
        // Body-end emission path for reachable-but-unrendered components
        // (the second site touched by the patch). Triggered via a false
        // `<if>` block under hydration; requires the WebUI plugin so the
        // body_end hook executes.
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>".to_string()),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body><app-shell>".to_string()),
                    WebUIFragment::component("app-shell"),
                    WebUIFragment::raw("</app-shell>".to_string()),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>".to_string()),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "app-shell".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::if_cond(
                    ConditionExpr::identifier("hasItems"),
                    "cart-items",
                )],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "cart-items".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("product-card")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "product-card".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<div>Card</div>".to_string())],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(webui_protocol::CssStrategy::Module);
        for name in ["app-shell", "product-card"] {
            let comp = protocol.components.entry(name.to_string()).or_default();
            comp.has_client_template = true;
            comp.css = format!(".{name}{{display:block}}");
        }
        protocol.populate_style_closures(&["index.html"]);

        // Render with hasItems=false so product-card is reachable but not
        // rendered, forcing its CSS module emission through the body_end path.
        let state = test_json!({ "hasItems": false });
        let mut writer = TestWriter::new();

        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        handler
            .handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/").with_nonce("test-nonce-123"),
                &mut writer,
            )
            .unwrap();

        let html = writer.get_content();

        assert!(
            html.contains(
                r#"<script type="importmap" nonce="test-nonce-123" data-webui-resource="product-card">{"imports":{"product-card":"data:text/css,.product-card{display:block}"}}</script>"#
            ),
            "Unrendered (body_end) CSS module importmap tag should include nonce attribute in canonical order: {html}"
        );
    }

    #[test]
    fn projected_state_excludes_non_hydration_keys() -> Result<()> {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><body><style>".to_string()),
                    WebUIFragment::signal("tokens.light", true),
                    WebUIFragment::raw("</style>".to_string()),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>".to_string()),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "app-shell".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<span>shell</span>".to_string())],
                contains_boundary: false,
            },
        );
        let index_fragments = fragments
            .get_mut("index.html")
            .expect("index fixture should exist");
        index_fragments
            .fragments
            .insert(1, WebUIFragment::component("app-shell"));
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
        // Only `name` is a hydration key. `tokens` is a server-only field
        // (used above to resolve SSR CSS variables) and is NOT in the component
        // hydration keys,
        // so projection MUST keep it out of the client state block.
        protocol.components.insert(
            "app-shell".to_string(),
            webui_protocol::ComponentData {
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec!["name".to_string()],
                ..Default::default()
            },
        );
        let state = test_json!({
            "name": "Alice",
            "tokens": {
                "light": "--color-brand: red;"
            }
        });
        let mut writer = TestWriter::new();
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        handler.handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )?;
        let output = writer.get_content();

        // SSR still reads `tokens` to resolve the inline <style>...
        assert!(output.contains("--color-brand: red;"));
        // ...but only the hydration key reaches the client state.
        assert!(output.contains(r#""name":"Alice""#));
        assert!(!output.contains(r#""tokens""#));
        Ok(())
    }

    #[test]
    fn full_initial_strategy_preserves_complete_state() -> Result<()> {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><body>"),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({
            "client": "visible",
            "serverOnly": "also preserved",
        });
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let mut writer = TestWriter::new();
        handler.handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )?;
        let output = writer.get_content();
        assert!(output.contains(r#""client":"visible""#));
        assert!(output.contains(r#""serverOnly":"also preserved""#));
        Ok(())
    }

    #[test]
    fn uncertain_hydration_surface_preserves_complete_state() -> Result<()> {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><body>"),
                    WebUIFragment::component("app-shell"),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "app-shell".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>Shell</p>")],
                contains_boundary: false,
            },
        );
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
        protocol.components.insert(
            "app-shell".to_string(),
            webui_protocol::ComponentData {
                hydration_mode: StateProjectionMode::All as i32,
                ..Default::default()
            },
        );
        let state = test_json!({
            "known": "value",
            "possiblyInherited": "must not be dropped",
        });
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let mut writer = TestWriter::new();
        handler.handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )?;
        let output = writer.get_content();
        assert!(output.contains(r#""known":"value""#));
        assert!(output.contains(r#""possiblyInherited":"must not be dropped""#));
        Ok(())
    }

    #[test]
    fn missing_component_projection_metadata_preserves_complete_state() -> Result<()> {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><body>"),
                    WebUIFragment::component("app-shell"),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "app-shell".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>Shell</p>")],
                contains_boundary: false,
            },
        );
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
        let state = test_json!({
            "known": "value",
            "serverOnly": "must not be dropped",
        });
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let mut writer = TestWriter::new();
        handler.handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )?;
        let output = writer.get_content();
        assert!(output.contains(r#""known":"value""#));
        assert!(output.contains(r#""serverOnly":"must not be dropped""#));
        Ok(())
    }

    #[test]
    fn unknown_projection_mode_preserves_complete_state() -> Result<()> {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><body>"),
                    WebUIFragment::component("app-shell"),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "app-shell".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>Shell</p>")],
                contains_boundary: false,
            },
        );
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
        protocol.components.insert(
            "app-shell".to_string(),
            webui_protocol::ComponentData {
                hydration_mode: i32::MAX,
                ..Default::default()
            },
        );
        let state = test_json!({
            "known": "value",
            "serverOnly": "must not be dropped",
        });
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let mut writer = TestWriter::new();
        handler.handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )?;
        let output = writer.get_content();
        assert!(output.contains(r#""known":"value""#));
        assert!(output.contains(r#""serverOnly":"must not be dropped""#));
        Ok(())
    }

    #[test]
    fn legacy_navigation_keys_with_default_mode_remain_keyed() {
        let mut protocol = WebUIProtocol::new(HashMap::new());
        protocol.components.insert(
            "app-shell".to_string(),
            webui_protocol::ComponentData {
                navigation_keys: vec!["selected".to_string()],
                ..Default::default()
            },
        );

        match collect_navigation_state(&protocol, ["app-shell"]) {
            StateSelection::Keys(keys) => assert_eq!(keys, vec!["selected"]),
            StateSelection::Full
            | StateSelection::BorrowedKeys(_)
            | StateSelection::KeyBoxed(_)
            | StateSelection::KeyIds(_)
            | StateSelection::FullExceptKeyIds(_) => {
                panic!("legacy navigation keys should remain owned and projected")
            }
        }
    }

    #[test]
    fn legacy_navigation_without_projection_metadata_preserves_full_state() {
        let mut protocol = WebUIProtocol::new(HashMap::new());
        protocol.components.insert(
            "app-shell".to_string(),
            webui_protocol::ComponentData::default(),
        );

        assert!(matches!(
            collect_navigation_state(&protocol, ["app-shell"]),
            StateSelection::Full
        ));
    }

    #[test]
    fn empty_reachable_hydration_keys_exclude_all_state() -> Result<()> {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><body>".to_string()),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>".to_string()),
                ],
                contains_boundary: false,
            },
        );
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
        let state = test_json!({
            "title": "Legacy state",
            "serverOnly": "preserved",
        });
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });

        let mut writer = TestWriter::new();
        handler.handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )?;
        assert!(writer.get_content().contains(r#""state":{}"#));
        assert!(!writer.get_content().contains("Legacy state"));
        assert!(!writer.get_content().contains("preserved"));
        Ok(())
    }

    #[test]
    fn scriptless_component_state_is_navigation_only() -> Result<()> {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><body>"),
                    WebUIFragment::component("items-page"),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "items-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>Items</p>")],
                contains_boundary: false,
            },
        );
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
        protocol.components.insert(
            "items-page".to_string(),
            webui_protocol::ComponentData {
                is_template_host: true,
                has_client_template: true,
                navigation_mode: Some(StateProjectionMode::Keys as i32),
                navigation_keys: vec!["items".into()],
                ..Default::default()
            },
        );
        let state = test_json!({
            "items": ["STATE_SENTINEL"],
            "serverOnly": "SECRET_SENTINEL",
        });
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let mut writer = TestWriter::new();

        handler.handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )?;

        let output = writer.get_content();
        assert!(output.contains(r#""state":{}"#));
        assert!(!output.contains("STATE_SENTINEL"));
        assert!(!output.contains("SECRET_SENTINEL"));
        Ok(())
    }

    #[test]
    fn write_selected_state_projects_and_escapes() {
        // `keep` is in the sorted key set and its value contains a `</` that
        // must be escaped; `drop` is absent and must be projected out.
        let state = test_json!({
            "drop": "secret",
            "keep": "</script><b>"
        });
        let keys = ["keep"];
        let selection = StateSelection::Keys(keys.to_vec());
        let mut sink = TestWriter::new();
        let mut scratch = Vec::new();
        write_selected_state(&mut sink, &mut scratch, state.as_state_ref(), &selection).unwrap();
        assert_eq!(sink.get_content(), r#"{"keep":"<\/script><b>"}"#);
    }

    #[test]
    fn write_selected_state_non_object_projection_emits_empty_object() {
        let state = test_json!("scalar state has nothing hydratable");
        let keys: [&str; 0] = [];
        let selection = StateSelection::Keys(keys.to_vec());
        let mut sink = TestWriter::new();
        let mut scratch = Vec::new();
        write_selected_state(&mut sink, &mut scratch, state.as_state_ref(), &selection).unwrap();
        assert_eq!(sink.get_content(), "{}");
    }

    #[test]
    fn write_selected_state_schema_first_skips_missing_and_duplicate_keys() {
        let state = test_json!({
            "keptA": 1,
            "keptB": 2,
            "serverOnlyA": 3,
            "serverOnlyB": 4,
        });
        let keys = ["keptA", "keptA", "keptB", "missing"];
        let selection = StateSelection::Keys(keys.to_vec());
        let mut sink = TestWriter::new();
        let mut scratch = Vec::new();
        write_selected_state(&mut sink, &mut scratch, state.as_state_ref(), &selection).unwrap();
        assert_eq!(sink.get_content(), r#"{"keptA":1,"keptB":2}"#);
    }

    #[test]
    fn write_selected_state_map_first_matches_schema_first_output() {
        let state = test_json!({
            "keptA": 1,
            "keptB": 2,
        });
        let keys = ["keptA", "keptB", "missingA", "missingB"];
        let selection = StateSelection::Keys(keys.to_vec());
        let mut sink = TestWriter::new();
        let mut scratch = Vec::new();
        write_selected_state(&mut sink, &mut scratch, state.as_state_ref(), &selection).unwrap();
        assert_eq!(sink.get_content(), r#"{"keptA":1,"keptB":2}"#);
    }

    #[test]
    fn write_selected_state_full_preserves_and_escapes_state() {
        let state = test_json!({
            "serverOnly": "</script><b>",
            "value": 42,
        });
        let mut sink = TestWriter::new();
        let mut scratch = Vec::new();
        write_selected_state(
            &mut sink,
            &mut scratch,
            state.as_state_ref(),
            &StateSelection::Full,
        )
        .unwrap();
        assert_eq!(
            sink.get_content(),
            r#"{"serverOnly":"<\/script><b>","value":42}"#
        );
    }

    #[test]
    fn script_safe_json_str_escapes_only_end_tag_openers() -> Result<()> {
        let cases = [
            ("", ""),
            ("</", "<\\/"),
            ("</a</b", "<\\/a<\\/b"),
            ("<<//", "<<\\//"),
            ("a<b>c<", "a<b>c<"),
            ("x</", "x<\\/"),
            ("a<b>c</d>e</f", "a<b>c<\\/d>e<\\/f"),
            ("<img src=\"/a.png\"><br/>", "<img src=\"/a.png\"><br/>"),
        ];
        for (json, expected) in cases {
            let mut sink = TestWriter::new();
            write_script_safe_json_str(&mut sink, json)?;
            assert_eq!(sink.get_content(), expected, "input {json:?}");
        }
        Ok(())
    }

    #[test]
    fn script_safe_json_str_finds_end_tag_openers_at_every_offset() -> Result<()> {
        // The `</` search switches between short-haystack and vectorized
        // paths, so move openers and `<`/`/` decoys across several blocks.
        let mut json = String::with_capacity(512);
        for gap in 0..130 {
            json.clear();
            json.push_str("{\"h\":\"<img src=\\\"/a.png\\\">");
            json.push_str(&"x".repeat(gap));
            json.push_str("</p><br/>");
            json.push_str(&"y".repeat(gap % 37));
            json.push_str("</");
            let mut sink = TestWriter::new();
            write_script_safe_json_str(&mut sink, &json)?;
            assert_eq!(sink.get_content(), json.replace("</", "<\\/"), "gap {gap}");
        }
        Ok(())
    }

    #[test]
    fn component_asset_style_manifest_is_serialized_once_and_script_safe() {
        let preloads = vec![ComponentAssetStylePreload {
            root: "lazy-panel".to_string(),
            style_hrefs: vec!["/assets/</script><script>alert(1)</script>.css".to_string()],
        }];

        let manifest = serialize_component_asset_style_manifest(&preloads);

        assert_eq!(
            manifest,
            r#"{"lazy-panel":["/assets/<\/script><script>alert(1)<\/script>.css"]}"#
        );
    }

    #[test]
    fn json_scratch_capacity_reused_across_checkpoint_payloads() {
        // Simulates several checkpoint bootstraps serialized in one render: a
        // single request-local buffer must grow once for the largest payload and
        // then be reused for subsequent payloads without reallocating. This is
        // the deterministic seam behind the streaming path's allocation gate —
        // `write_script_safe_json` is `pub(crate)`, so no public API is exposed.
        let mut sink = TestWriter::new();
        let mut scratch: Vec<u8> = Vec::new();
        // No allocation until serialization actually needs it.
        assert_eq!(scratch.capacity(), 0);

        // The largest payload first establishes the high-water capacity.
        let mut large = serde_json::Map::new();
        for index in 0..64 {
            large.insert(
                format!("component_{index:04}"),
                Value::String("x".repeat(48)),
            );
        }
        let large = Value::Object(large);
        write_script_safe_json(&mut sink, &mut scratch, &large).unwrap();
        let high_water = scratch.capacity();
        assert!(high_water > 0);

        // Subsequent smaller checkpoint payloads reuse the same buffer: capacity
        // never grows (no per-checkpoint allocation) and never shrinks.
        for seq in 0..8 {
            let small = test_json!({ "inventory": "", "state": {}, "seq": seq });
            write_script_safe_json(&mut sink, &mut scratch, &small).unwrap();
            assert_eq!(
                scratch.capacity(),
                high_water,
                "scratch reallocated on checkpoint {seq}"
            );
        }
    }

    #[test]
    fn bootstrap_state_excludes_inactive_route_hydration_keys() -> Result<()> {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><body>"),
                    WebUIFragment::route_from(webui_protocol::WebUiFragmentRoute {
                        path: "/".to_string(),
                        fragment_id: "home-page".to_string(),
                        exact: true,
                        ..Default::default()
                    }),
                    WebUIFragment::route_from(webui_protocol::WebUiFragmentRoute {
                        path: "/admin".to_string(),
                        fragment_id: "admin-page".to_string(),
                        exact: true,
                        ..Default::default()
                    }),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>"),
                ],

                contains_boundary: false,
            },
        );
        fragments.insert(
            "home-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>Home</p>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "admin-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>Admin</p>")],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::new(fragments);
        protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
        protocol.components.insert(
            "home-page".to_string(),
            webui_protocol::ComponentData {
                has_client_template: true,
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec!["homeTitle".to_string()],
                ..Default::default()
            },
        );
        protocol.components.insert(
            "admin-page".to_string(),
            webui_protocol::ComponentData {
                has_client_template: true,
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec!["adminToken".to_string()],
                ..Default::default()
            },
        );
        let state = test_json!({
            "homeTitle": "Welcome",
            "adminToken": "TOP_SECRET_SENTINEL",
        });
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let mut writer = TestWriter::new();
        handler.handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )?;
        let output = writer.get_content();
        assert!(output.contains(r#""homeTitle":"Welcome""#));
        assert!(!output.contains("TOP_SECRET_SENTINEL"));
        assert!(!output.contains(r#""adminToken""#));
        Ok(())
    }

    #[test]
    fn test_component_attr_name_aria() {
        // component_attr_name correctly maps ARIA attributes via the shared table
        assert_eq!(component_attr_name("aria-describedby"), "ariaDescribedBy");
        assert_eq!(component_attr_name("aria-labelledby"), "ariaLabelledBy");
        assert_eq!(
            component_attr_name("aria-activedescendant"),
            "ariaActiveDescendant"
        );
        assert_eq!(component_attr_name("aria-label"), "ariaLabel");
        assert_eq!(component_attr_name("aria-hidden"), "ariaHidden");
    }

    #[test]
    fn test_component_attr_name_html_global() {
        assert_eq!(component_attr_name("readonly"), "readOnly");
        assert_eq!(component_attr_name("tabindex"), "tabIndex");
        assert_eq!(component_attr_name("accesskey"), "accessKey");
        assert_eq!(component_attr_name("contenteditable"), "contentEditable");
        assert_eq!(component_attr_name("crossorigin"), "crossOrigin");
        assert_eq!(component_attr_name("inputmode"), "inputMode");
        assert_eq!(component_attr_name("maxlength"), "maxLength");
        assert_eq!(component_attr_name("minlength"), "minLength");
        assert_eq!(component_attr_name("novalidate"), "noValidate");
        assert_eq!(component_attr_name("formaction"), "formAction");
        assert_eq!(component_attr_name("ismap"), "isMap");
        assert_eq!(component_attr_name("usemap"), "useMap");
    }

    #[test]
    fn test_component_attr_name_strips_colon() {
        assert_eq!(component_attr_name(":readonly"), "readOnly");
        assert_eq!(component_attr_name(":aria-describedby"), "ariaDescribedBy");
        assert_eq!(component_attr_name(":data-title"), "dataTitle");
    }

    // ── allowed_query SSR emission tests ─────────────────────────────

    fn make_query_route_protocol() -> WebUIProtocol {
        use webui_protocol::WebUiFragmentRoute;

        let mut fragments = HashMap::new();

        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::route_from(WebUiFragmentRoute {
                    path: "/".into(),
                    fragment_id: "app-shell".into(),
                    exact: false,
                    children: vec![
                        WebUiFragmentRoute {
                            path: "compose".into(),
                            fragment_id: "compose-page".into(),
                            exact: true,
                            allowed_query: "action,to,subject".into(),
                            keep_alive: false,
                            ..Default::default()
                        },
                        WebUiFragmentRoute {
                            path: "settings".into(),
                            fragment_id: "settings-page".into(),
                            exact: true,
                            keep_alive: false,
                            ..Default::default()
                        },
                    ],
                    keep_alive: false,
                    ..Default::default()
                })],

                contains_boundary: false,
            },
        );

        fragments.insert(
            "app-shell".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<h1>App</h1>"), WebUIFragment::outlet()],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "compose-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>Compose</p>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "settings-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>Settings</p>")],
                contains_boundary: false,
            },
        );

        WebUIProtocol::new(fragments)
    }

    #[test]
    fn test_matched_route_omits_query_attr_from_dom() {
        let protocol = make_query_route_protocol();
        let state = test_json!({});
        let handler = WebUIHandler::new();
        let mut writer = TestWriter::new();

        handler
            .handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/compose"),
                &mut writer,
            )
            .expect("render failed");

        let html = writer.get_content();
        // query attr is no longer in DOM — it's in the SSR chain JSON instead
        assert!(
            !html.contains(r#"query="action,to,subject""#),
            "query attr should not be in DOM output (moved to SSR chain JSON): {html}"
        );
    }

    #[test]
    fn test_nonmatched_route_omits_query_attr_from_dom() {
        let protocol = make_query_route_protocol();
        let state = test_json!({});
        let handler = WebUIHandler::new();
        let mut writer = TestWriter::new();

        handler
            .handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/settings"),
                &mut writer,
            )
            .expect("render failed");

        let html = writer.get_content();
        // query attr should not be on hidden siblings either
        assert!(
            !html.contains(r#"query="#),
            "hidden route should not have query attr: {html}"
        );
    }

    #[test]
    fn test_route_without_query_has_no_query_attr() {
        let protocol = make_query_route_protocol();
        let state = test_json!({});
        let handler = WebUIHandler::new();
        let mut writer = TestWriter::new();

        handler
            .handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/settings"),
                &mut writer,
            )
            .expect("render failed");

        let html = writer.get_content();
        // Find the settings route element and verify it has no query attr
        let settings_idx = html
            .find(r#"component="settings-page""#)
            .expect("settings route should exist");
        let settings_tag = &html[settings_idx.saturating_sub(60)..settings_idx + 40];
        assert!(
            !settings_tag.contains("query="),
            "route without allowed_query should not emit query attr: {settings_tag}"
        );
    }

    // ── Per-render head_inject / body_inject (replaces the byte-scanner
    //    InjectingStreamingWriter approach with structural signal-based
    //    injection) ───────────────────────────────────────────────────

    fn build_head_body_protocol() -> WebUIProtocol {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head><title>x</title>".to_string()),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body>hello".to_string()),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>".to_string()),
                ],
                contains_boundary: false,
            },
        );
        WebUIProtocol::new(fragments)
    }

    #[test]
    fn head_inject_emits_at_head_end_boundary() {
        let protocol = build_head_body_protocol();
        let state = test_json!({});
        let mut writer = TestWriter::new();
        let opts = RenderOptions::new("index.html", "/").with_head_inject("<link rel=preload>");
        handle(&protocol, &state, &opts, &mut writer).unwrap();
        let html = writer.get_content();
        // The inject must appear immediately before `</head>`.
        let inject_idx = html
            .find("<link rel=preload>")
            .expect("inject HTML missing");
        let head_close_idx = html.find("</head>").expect("</head> missing");
        assert!(
            inject_idx < head_close_idx,
            "head_inject must appear before </head>: {html}"
        );
        // No duplicate.
        assert_eq!(html.matches("<link rel=preload>").count(), 1);
    }

    #[test]
    fn component_render_policy_css_emits_once_in_head_with_nonce() {
        let mut protocol = build_head_body_protocol();
        protocol.component_render_css = concat!(
            r#"lazy-card:not([w-render="eager"]){content-visibility:auto;"#,
            "contain-intrinsic-block-size:auto 18rem;}"
        )
        .to_string();
        let state = test_json!({});
        let mut writer = TestWriter::new();
        let opts = RenderOptions::new("index.html", "/").with_nonce("test-nonce");
        handle(&protocol, &state, &opts, &mut writer).unwrap();
        let html = writer.get_content();

        let style = concat!(
            r#"<style data-webui-render-policy nonce="test-nonce">"#,
            r#"lazy-card:not([w-render="eager"]){content-visibility:auto;"#,
            "contain-intrinsic-block-size:auto 18rem;}</style>"
        );
        let style_index = html.find(style).expect("render policy style missing");
        let head_close = html.find("</head>").expect("</head> missing");
        assert!(style_index < head_close);
        assert_eq!(html.matches("data-webui-render-policy").count(), 1);
    }

    #[test]
    fn body_inject_emits_at_body_end_boundary() {
        let protocol = build_head_body_protocol();
        let state = test_json!({});
        let mut writer = TestWriter::new();
        let opts = RenderOptions::new("index.html", "/").with_body_inject("<script>lr</script>");
        handle(&protocol, &state, &opts, &mut writer).unwrap();
        let html = writer.get_content();
        let inject_idx = html
            .find("<script>lr</script>")
            .expect("inject HTML missing");
        let body_close_idx = html.find("</body>").expect("</body> missing");
        assert!(
            inject_idx < body_close_idx,
            "body_inject must appear before </body>: {html}"
        );
        assert_eq!(html.matches("<script>lr</script>").count(), 1);
    }

    // ── Reserved `$webui` state inject namespace ──────────────────────

    /// Protocol carrying all three structural boundaries, so `body_start`
    /// placement can be asserted alongside `head_end` / `body_end`.
    fn build_all_boundaries_protocol() -> WebUIProtocol {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head><title>x</title>".to_string()),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body>".to_string()),
                    structural_fragment("body_start"),
                    WebUIFragment::raw("hello".to_string()),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>".to_string()),
                ],
                contains_boundary: false,
            },
        );
        WebUIProtocol::new(fragments)
    }

    fn state_inject_options<'a>() -> RenderOptions<'a> {
        RenderOptions::new("index.html", "/")
    }

    fn render_with(protocol: &WebUIProtocol, state: &Value, options: &RenderOptions<'_>) -> String {
        let mut writer = TestWriter::new();
        handle(protocol, state, options, &mut writer).unwrap();
        writer.get_content().to_string()
    }

    #[test]
    fn state_inject_emits_at_every_structural_boundary() {
        let protocol = build_all_boundaries_protocol();
        let state = test_json!({
            "$webui": {
                "headEnd": "<meta name=he>",
                "bodyStart": "<span id=bs></span>",
                "bodyEnd": "<script>be</script>",
            }
        });
        let html = render_with(&protocol, &state, &state_inject_options());

        let head_end = html.find("<meta name=he>").expect("headEnd missing");
        let head_close = html.find("</head>").expect("</head> missing");
        let body_open = html.find("<body>").expect("<body> missing");
        let body_start = html.find("<span id=bs></span>").expect("bodyStart missing");
        let hello = html.find("hello").expect("body content missing");
        let body_end = html.find("<script>be</script>").expect("bodyEnd missing");
        let body_close = html.find("</body>").expect("</body> missing");

        assert!(
            head_end < head_close,
            "headEnd must precede </head>: {html}"
        );
        assert!(
            body_open < body_start && body_start < hello,
            "bodyStart must sit immediately after <body>: {html}"
        );
        assert!(
            hello < body_end && body_end < body_close,
            "bodyEnd must precede </body>: {html}"
        );

        for needle in [
            "<meta name=he>",
            "<span id=bs></span>",
            "<script>be</script>",
        ] {
            assert_eq!(html.matches(needle).count(), 1, "duplicated {needle}");
        }
    }

    #[test]
    fn state_inject_follows_render_options_inject() {
        let protocol = build_all_boundaries_protocol();
        let state = test_json!({
            "$webui": { "headEnd": "<!--state-he-->", "bodyEnd": "<!--state-be-->" }
        });
        let options = RenderOptions::new("index.html", "/")
            .with_head_inject("<!--opt-he-->")
            .with_body_inject("<!--opt-be-->");
        let html = render_with(&protocol, &state, &options);

        let opt_he = html.find("<!--opt-he-->").expect("option headEnd missing");
        let state_he = html.find("<!--state-he-->").expect("state headEnd missing");
        let opt_be = html.find("<!--opt-be-->").expect("option bodyEnd missing");
        let state_be = html.find("<!--state-be-->").expect("state bodyEnd missing");

        assert!(
            opt_he < state_he,
            "RenderOptions head_inject must precede the state-supplied value: {html}"
        );
        assert!(
            opt_be < state_be,
            "RenderOptions body_inject must precede the state-supplied value: {html}"
        );
    }

    #[test]
    fn malformed_state_inject_values_are_inert() {
        let protocol = build_all_boundaries_protocol();
        // Absent key, wrong container type, and per-member null / empty /
        // non-string values must all render without output and without error.
        for state in [
            test_json!({}),
            test_json!({ "$webui": "not-an-object" }),
            test_json!({ "$webui": [] }),
            test_json!({ "$webui": null }),
            test_json!({ "$webui": { "headEnd": null, "bodyStart": "", "bodyEnd": 42 } }),
            test_json!({ "$webui": { "unknownMember": "<b>x</b>" } }),
        ] {
            let html = render_with(&protocol, &state, &state_inject_options());
            assert!(
                html.contains("<html><head><title>x</title></head><body>hello</body></html>"),
                "malformed reserved state must render the document unchanged: {html}"
            );
            assert!(!html.contains("<b>x</b>"), "unknown member leaked: {html}");
            assert!(!html.contains("42"), "non-string member leaked: {html}");
        }
    }

    #[test]
    fn state_inject_never_reaches_the_hydration_payload() {
        let protocol = build_all_boundaries_protocol();
        let state = test_json!({
            "visible": "keep",
            "$webui": { "bodyEnd": "<script>secret</script>" }
        });
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let runtime = Protocol::new(protocol.clone());
        let mut writer = TestWriter::new();
        handler
            .render(&runtime, &state, &state_inject_options(), &mut writer)
            .unwrap();
        let html = writer.get_content();

        let data_start = html
            .find(r#"<script type="application/json" id="webui-data""#)
            .expect("hydration block missing");
        let data_end = html[data_start..]
            .find("</script>")
            .map(|offset| data_start + offset)
            .expect("hydration block never closes");
        let payload = &html[data_start..data_end];
        assert!(
            !payload.contains("$webui"),
            "reserved key must be stripped from the hydration payload: {payload}"
        );
        assert!(
            payload.contains("visible"),
            "ordinary state must survive the filter: {payload}"
        );
        // Per the documented precedence the injected HTML is emitted after
        // the built-in hydration block, and still before `</body>`.
        let inject = html
            .find("<script>secret</script>")
            .expect("inject missing");
        let body_close = html.find("</body>").expect("</body> missing");
        assert!(
            data_end < inject && inject < body_close,
            "state bodyEnd must follow the hydration block and precede </body>: {html}"
        );
    }

    #[test]
    fn projected_hydration_strips_reserved_state_inject_key() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><body>"),
                    WebUIFragment::component("app-shell"),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "app-shell".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>Shell</p>")],
                contains_boundary: false,
            },
        );
        let mut document = WebUIProtocol::new(fragments);
        document.initial_state_strategy = InitialStateStrategy::Components as i32;
        document.components.insert(
            "app-shell".to_string(),
            webui_protocol::ComponentData {
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec![STATE_INJECT_KEY.to_string(), "visible".to_string()],
                ..Default::default()
            },
        );
        let state = test_json!({
            "$webui": { "bodyEnd": "<script>secret</script>" },
            "serverOnly": "drop",
            "visible": "keep",
        });
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let mut writer = TestWriter::new();

        handler
            .render(
                &Protocol::new(document),
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
        let html = writer.get_content();
        let data_start = html
            .find(r#"<script type="application/json" id="webui-data""#)
            .expect("hydration block missing");
        let data_end = html[data_start..]
            .find("</script>")
            .map(|offset| data_start + offset)
            .expect("hydration block never closes");
        let payload = &html[data_start..data_end];

        assert!(
            !payload.contains(STATE_INJECT_KEY),
            "reserved key leaked: {payload}"
        );
        assert!(payload.contains(r#""visible":"keep""#), "{payload}");
        assert!(!payload.contains("serverOnly"), "{payload}");
        assert!(html.contains("<script>secret</script>"), "{html}");
    }

    #[test]
    fn write_selected_state_strips_reserved_key_from_full_state() {
        let state = test_json!({ "a": 1, "$webui": { "bodyEnd": "<b>x</b>" }, "z": 2 });
        let mut sink = TestWriter::new();
        let mut scratch = Vec::new();
        write_selected_state(
            &mut sink,
            &mut scratch,
            state.as_state_ref(),
            &StateSelection::Full,
        )
        .unwrap();
        let json = sink.get_content();
        assert!(!json.contains("$webui"), "reserved key leaked: {json}");
        assert!(
            json.contains("\"a\":1") && json.contains("\"z\":2"),
            "{json}"
        );
    }

    #[test]
    fn write_selected_state_strips_reserved_key_from_key_id_projection() {
        // The streaming record projects through interned key IDs, so the
        // reserved inject key must be filtered on that path too.
        let mut protocol = WebUIProtocol::new(HashMap::new());
        protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
        protocol.fragments.insert(
            "keep-card".to_string(),
            webui_protocol::FragmentList::default(),
        );
        protocol.components.insert(
            "keep-card".to_string(),
            webui_protocol::ComponentData {
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec![STATE_INJECT_KEY.to_string(), "keep".to_string()],
                ..Default::default()
            },
        );
        let protocol = Protocol::new(protocol);
        let index = protocol.component_reachability();
        let component = protocol.component_index()["keep-card"];
        let mut ids = Vec::new();
        assert!(!collect_hydration_key_ids_into(
            protocol.protocol(),
            index,
            [component],
            &mut ids
        ));

        let state = test_json!({
            "$webui": { "bodyEnd": "<b>x</b>" },
            "keep": 1,
        });
        let mut sink = TestWriter::new();
        let mut scratch = Vec::new();

        write_selected_state(
            &mut sink,
            &mut scratch,
            state.as_state_ref(),
            &StateSelection::KeyIds(HydrationKeySelection { ids: &ids, index }),
        )
        .unwrap();

        assert_eq!(sink.get_content(), r#"{"keep":1}"#);
    }

    #[test]
    fn write_selected_state_full_is_unchanged_without_reserved_key() {
        let state = test_json!({ "a": 1, "z": 2 });
        let mut sink = TestWriter::new();
        let mut scratch = Vec::new();
        write_selected_state(
            &mut sink,
            &mut scratch,
            state.as_state_ref(),
            &StateSelection::Full,
        )
        .unwrap();
        assert_eq!(sink.get_content(), r#"{"a":1,"z":2}"#);
    }

    #[cfg(feature = "derive")]
    #[test]
    fn tape_and_derived_struct_match_value_projection_and_reserved_key_stripping() {
        #[derive(WebUIState)]
        struct SampleState {
            a: i64,
            #[webui(rename = "$webui")]
            webui: Option<WebuiMeta>,
            keep: &'static str,
            drop: &'static str,
        }

        #[derive(WebUIState)]
        #[webui(rename_all = "camelCase")]
        struct WebuiMeta {
            body_end: &'static str,
        }

        let json =
            r#"{"a":1,"$webui":{"bodyEnd":"<b>x</b>"},"keep":"</script><b>","drop":"secret"}"#;
        let value: Value = serde_json::from_str(json).expect("valid json");
        let mut tape_buf = JsonTapeBuf::new();
        let tape = tape_buf.parse(json).expect("valid tape");
        let derived = SampleState {
            a: 1,
            webui: Some(WebuiMeta {
                body_end: "<b>x</b>",
            }),
            keep: "</script><b>",
            drop: "secret",
        };

        let render_sel = |state: StateRef<'_>, sel: &StateSelection<'_>| {
            let mut sink = TestWriter::new();
            let mut scratch = Vec::new();
            write_selected_state(&mut sink, &mut scratch, state, sel).expect("write");
            sink.get_content()
        };

        let keys = StateSelection::Keys(vec!["$webui", "a", "keep"]);
        let expected_proj = render_sel(value.as_state_ref(), &keys);
        assert_eq!(expected_proj, r#"{"a":1,"keep":"<\/script><b>"}"#);
        assert_eq!(render_sel(tape.as_state_ref(), &keys), expected_proj);
        assert_eq!(render_sel(derived.as_state_ref(), &keys), expected_proj);

        let full_tape = render_sel(tape.as_state_ref(), &StateSelection::Full);
        assert!(!full_tape.contains("$webui"));
        assert!(full_tape.contains(r#"<\/script><b>"#));
        let full_derived = render_sel(derived.as_state_ref(), &StateSelection::Full);
        assert!(!full_derived.contains("$webui"));
        assert_eq!(
            serde_json::from_str::<Value>(&full_tape).expect("valid tape json"),
            serde_json::from_str::<Value>(&render_sel(value.as_state_ref(), &StateSelection::Full))
                .expect("valid value json")
        );
        assert_eq!(
            serde_json::from_str::<Value>(&full_derived).expect("valid derived json"),
            serde_json::from_str::<Value>(&full_tape).expect("valid tape json")
        );
    }

    // ── Asset base ───────────────────────────────────────────────────

    /// Link-mode document with a Light stylesheet in the head, a Shadow
    /// component whose stylesheet is preloaded in the head and applied in its
    /// declarative root, and relative, root-relative, and absolute module
    /// preload hints.
    fn asset_base_protocol(asset_base: &str) -> WebUIProtocol {
        let fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<html><head>"),
                        structural_fragment("head_end"),
                        WebUIFragment::raw("</head><body><light-nav>"),
                        WebUIFragment::component("light-nav"),
                        WebUIFragment::raw("</light-nav><shadow-card>"),
                        WebUIFragment::component("shadow-card"),
                        WebUIFragment::raw("</shadow-card>"),
                        structural_fragment("body_end"),
                        WebUIFragment::raw("</body></html>"),
                    ],
                    contains_boundary: false,
                },
            ),
            (
                "light-nav".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<nav>nav</nav>")],
                    contains_boundary: false,
                },
            ),
            (
                "shadow-card".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<template shadowrootmode=\"open\">"),
                        structural_fragment("shadow_styles:shadow-card"),
                        WebUIFragment::raw("<p>card</p></template>"),
                    ],
                    contains_boundary: false,
                },
            ),
        ]);
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(webui_protocol::CssStrategy::Link);
        for (tag, href, uses_shadow_dom) in [
            ("light-nav", "light-nav.css", false),
            ("shadow-card", "shadow-card-1a2b3c4d.css", true),
        ] {
            let component = protocol.components.entry(tag.to_string()).or_default();
            component.css_href = href.to_string();
            component.uses_shadow_dom = uses_shadow_dom;
        }
        protocol.module_preloads = vec![
            "./chunk-big.js".to_string(),
            "/root-chunk.js".to_string(),
            "https://other.example/x.js".to_string(),
        ];
        protocol.asset_base = asset_base.to_string();
        protocol.populate_style_closures(&["index.html"]);
        protocol
    }

    fn render_with_webui_plugin(protocol: &WebUIProtocol, state: &Value) -> Result<String> {
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let mut writer = TestWriter::new();
        handler.render(
            &Protocol::new(protocol.clone()),
            state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )?;
        Ok(writer.get_content())
    }

    /// The raw text of the inert `#webui-data` bootstrap object.
    fn webui_data_text(html: &str) -> &str {
        let open = r#"<script type="application/json" id="webui-data">"#;
        let start = html.find(open).expect("bootstrap block") + open.len();
        let end = start + html[start..].find("</script>").expect("bootstrap end");
        &html[start..end]
    }

    #[test]
    fn asset_base_prefixes_compiler_links_and_reaches_the_bootstrap() {
        let base = "https://cdn.example.com/b123/";
        let html = render_with_webui_plugin(&asset_base_protocol(base), &test_json!({})).unwrap();
        let escaped = encode_safe(base);
        let head = &html[..html.find("</head>").expect("head")];

        for link in [
            format!(
                r#"<link rel="stylesheet" href="{escaped}light-nav.css" data-webui-resource="light-nav" data-webui-strategy="link">"#
            ),
            format!(r#"<link rel="preload" as="style" href="{escaped}shadow-card-1a2b3c4d.css">"#),
        ] {
            assert!(head.contains(&link), "missing {link}: {html}");
        }
        assert!(
            html.contains(&format!(
                r#"<template shadowrootmode="open"><link rel="stylesheet" href="{escaped}shadow-card-1a2b3c4d.css" data-webui-resource="shadow-card" data-webui-strategy="link">"#
            )),
            "declarative Shadow root link must take the base: {html}"
        );

        let data = webui_data_text(&html);
        let bootstrap: Value = serde_json::from_str(data).unwrap();
        assert_eq!(bootstrap["assetBase"], base);
        // Payload paths stay base-relative: the base appears exactly once.
        assert_eq!(data.matches("cdn.example.com").count(), 1, "{data}");
        assert!(data.contains(r#""light-nav.css""#), "{data}");
    }

    #[test]
    fn static_shadow_leaf_keeps_its_style_separate_for_direct_entry() -> Result<()> {
        let protocol = Protocol::new(asset_base_protocol("/assets/"));
        let [style] = protocol.prepared_shadow_styles() else {
            panic!("expected a single prepared leaf");
        };
        let body = style.static_link_body().expect("static link leaf");
        assert!(body.contains(style.style_html()));
        let mut writer = TestWriter::new();
        WebUIHandler::new().render(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("shadow-card", "/"),
            &mut writer,
        )?;
        assert_eq!(writer.get_content(), body);
        Ok(())
    }

    #[test]
    fn shadow_root_keeps_virtual_css_from_a_light_descendant() -> Result<()> {
        let mut document = asset_base_protocol("");
        let card = document
            .fragments
            .get_mut("shadow-card")
            .expect("shadow root");
        card.fragments.truncate(2);
        card.fragments.extend([
            WebUIFragment::raw("<light-list>"),
            WebUIFragment::component("light-list"),
            WebUIFragment::raw("</light-list>"),
            structural_fragment("shadow_virtual_styles"),
            WebUIFragment::raw("</template>"),
        ]);
        document.components.entry("light-list".into()).or_default();
        document.fragments.insert(
            "light-list".into(),
            FragmentList {
                fragments: vec![WebUIFragment::for_loop_with_virtual(
                    "item",
                    "items",
                    "row",
                    Some(webui_protocol::VirtualRepeatConfig {
                        mode: webui_protocol::VirtualMode::Fixed as i32,
                        row_size: 44.0,
                        ..Default::default()
                    }),
                )],
                ..Default::default()
            },
        );
        document.fragments.insert(
            "row".into(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<div>row</div>")],
                ..Default::default()
            },
        );
        document.populate_style_closures(&["index.html"]);
        let html = render_with_webui_plugin(&document, &test_json!({"items": vec![1; 50]}))?;
        let body = html
            .split_once("</template>")
            .expect("closed Shadow root")
            .0;
        assert!(body.contains("data-webui-resource=\"webui-virtual-ssr\""));
        assert!(body.contains("block-size:440px"));
        Ok(())
    }

    #[test]
    fn prepared_shadow_link_matches_uncached_output_and_keeps_request_bases_isolated() -> Result<()>
    {
        let default_base = "https://cdn.example.com/a&b/";
        let protocol = Protocol::new(asset_base_protocol(default_base));
        assert_eq!(protocol.prepared_shadow_styles().len(), 1);
        let handler =
            WebUIHandler::with_plugin(|| Box::new(plugin::webui::WebUIHydrationPlugin::new()));
        let render = |state: &Value| -> Result<String> {
            let mut writer = TestWriter::new();
            handler.render(
                &protocol,
                state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )?;
            Ok(writer.get_content())
        };
        let prepared = render(&test_json!({}))?;
        let uncached = render(&test_json!({ "$webui": { "assetBase": default_base } }))?;
        assert_eq!(prepared, uncached);

        let override_base = "/other/";
        let overridden = render(&test_json!({ "$webui": { "assetBase": override_base } }))?;
        assert!(overridden.contains(&format!(
            r#"<template shadowrootmode="open"><link rel="stylesheet" href="{}shadow-card-1a2b3c4d.css" data-webui-resource="shadow-card""#,
            encode_safe(override_base)
        )));
        assert!(!overridden.contains("cdn.example.com"), "{overridden}");
        assert_eq!(prepared, render(&test_json!({}))?);
        Ok(())
    }

    #[test]
    fn prepared_shadow_link_preserves_invalid_style_chunk_failure() {
        let mut document = asset_base_protocol("");
        document
            .style_closures
            .get_mut("shadow-card")
            .expect("shadow-card closure")
            .style_chunks
            .push(0);
        let protocol = Protocol::new(document);
        let mut writer = TestWriter::new();
        let result = WebUIHandler::new().render(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("shadow-card", "/"),
            &mut writer,
        );
        assert!(matches!(result, Err(HandlerError::Invariant(_))));
        assert!(!writer.get_content().contains("data-webui-resource"));
    }

    #[test]
    fn prepared_shadow_link_preserves_active_root_validation() -> Result<()> {
        let mut document = asset_base_protocol("");
        let index = document
            .fragments
            .get_mut("index.html")
            .ok_or_else(|| HandlerError::MissingFragment("index.html".to_string()))?;
        // A conditional enters the fragment without opening its component
        // CSS tree. The fragment's own style hook is otherwise valid.
        index.fragments = vec![WebUIFragment::if_cond(
            webui_protocol::ConditionExpr::identifier("show"),
            "shadow-card",
        )];
        let protocol = Protocol::new(document);
        assert_eq!(protocol.prepared_shadow_styles().len(), 1);
        let mut writer = TestWriter::new();
        let result = WebUIHandler::new().render(
            &protocol,
            &test_json!({"show": true}),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        );
        assert!(matches!(result, Err(HandlerError::Invariant(reason))
            if reason.contains("does not match the active component root")));
        assert!(!writer.get_content().contains(concat!(
            "<template shadowrootmode=\"open\">",
            "<link rel=\"stylesheet\"",
        )));
        Ok(())
    }

    #[test]
    fn prepared_shadow_style_preserves_per_response_nonce() -> Result<()> {
        let mut document = asset_base_protocol("");
        document.set_css_strategy(webui_protocol::CssStrategy::Style);
        document
            .components
            .get_mut("shadow-card")
            .expect("shadow-card component")
            .css = "p{color:red}".to_string();
        document.populate_style_closures(&["index.html"]);
        let protocol = Protocol::new(document);
        let handler = WebUIHandler::new();
        let render = |nonce| -> Result<String> {
            let mut options = RenderOptions::new("index.html", "/");
            if let Some(nonce) = nonce {
                options = options.with_nonce(nonce);
            }
            let mut writer = TestWriter::new();
            handler.render(&protocol, &test_json!({}), &options, &mut writer)?;
            Ok(writer.get_content())
        };
        let markup = concat!(
            r#" data-webui-resource="shadow-card" data-webui-strategy="style">"#,
            "p{color:red}</style>",
        );
        let first = render(None)?;
        assert!(first.contains(&format!("<style{markup}")));
        assert!(render(Some("a&b"))?.contains(&format!("<style nonce=\"a&amp;b\"{markup}")));
        assert_eq!(first, render(None)?);
        Ok(())
    }

    /// Module preload hints name the static imports of the application's own
    /// entry scripts, which WebUI never relocates. Prefixing them would fetch
    /// every shared chunk twice: once from the hint and once from the entry.
    #[test]
    fn module_preload_hints_never_take_the_asset_base() {
        let expected = concat!(
            r#"<link rel="modulepreload" href="./chunk-big.js">"#,
            r#"<link rel="modulepreload" href="/root-chunk.js">"#,
            r#"<link rel="modulepreload" href="https://other.example/x.js">"#,
        );
        let protocol = asset_base_protocol("https://cdn.example.com/default/");
        for state in [
            test_json!({}),
            test_json!({ "$webui": { "assetBase": "/static/b42/" } }),
        ] {
            let html = render_with_webui_plugin(&protocol, &state).unwrap();
            assert!(html.contains(expected), "{html}");
            assert_eq!(html.matches("modulepreload").count(), 3, "{html}");
        }
        let unbased = render_with_webui_plugin(&asset_base_protocol(""), &test_json!({})).unwrap();
        assert!(unbased.contains(expected), "{unbased}");
    }

    /// Bundlers set their runtime public path in the entry's first statements,
    /// before the runtime reads `#webui-data`, so the head carries the base too.
    #[test]
    fn asset_base_meta_is_written_in_the_head_when_a_base_applies() {
        let meta = |base: &str| {
            format!(
                r#"<meta name="webui-asset-base" content="{}">"#,
                encode_safe(base)
            )
        };
        let protocol = asset_base_protocol("https://cdn.example.com/b123/");
        let plain = render_with(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("index.html", "/"),
        );
        let hydrated = render_with_webui_plugin(&protocol, &test_json!({})).unwrap();
        for html in [&plain, &hydrated] {
            let head = &html[..html.find("</head>").expect("head")];
            assert!(
                head.contains(&meta("https://cdn.example.com/b123/")),
                "{html}"
            );
            assert_eq!(html.matches("webui-asset-base").count(), 1, "{html}");
        }

        // Written next to the nonce meta, at the same structural point.
        let with_nonce = render_with(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("index.html", "/").with_nonce("n0nce"),
        );
        assert!(
            with_nonce.contains(&format!(
                r#"<meta name="webui-nonce" content="n0nce">{}"#,
                meta("https://cdn.example.com/b123/")
            )),
            "{with_nonce}"
        );

        let overridden = render_with_webui_plugin(
            &protocol,
            &test_json!({ "$webui": { "assetBase": "/static/b42/" } }),
        )
        .unwrap();
        assert!(overridden.contains(&meta("/static/b42/")), "{overridden}");
        assert!(!overridden.contains("cdn.example.com"), "{overridden}");

        let ampersand = render_with_webui_plugin(
            &protocol,
            &test_json!({ "$webui": { "assetBase": "https://cdn.example.com/a&b/" } }),
        )
        .unwrap();
        assert!(
            ampersand.contains(
                r#"<meta name="webui-asset-base" content="https:&#x2F;&#x2F;cdn.example.com&#x2F;a&amp;b&#x2F;">"#
            ),
            "{ampersand}"
        );

        for html in [
            render_with_webui_plugin(&asset_base_protocol(""), &test_json!({})).unwrap(),
            render_with(
                &asset_base_protocol(""),
                &test_json!({}),
                &RenderOptions::new("index.html", "/").with_nonce("n0nce"),
            ),
        ] {
            assert!(!html.contains("webui-asset-base"), "{html}");
        }
    }

    #[test]
    fn without_an_asset_base_links_and_bootstrap_are_unchanged() {
        let html = render_with_webui_plugin(&asset_base_protocol(""), &test_json!({})).unwrap();
        for link in [
            r#"<link rel="stylesheet" href="light-nav.css" data-webui-resource="light-nav" data-webui-strategy="link">"#,
            r#"<link rel="preload" as="style" href="shadow-card-1a2b3c4d.css">"#,
            r#"<template shadowrootmode="open"><link rel="stylesheet" href="shadow-card-1a2b3c4d.css" "#,
            r#"<link rel="modulepreload" href="./chunk-big.js">"#,
        ] {
            assert!(html.contains(link), "missing {link}: {html}");
        }
        assert!(!html.contains("assetBase"), "{html}");
    }

    #[test]
    fn request_asset_base_overrides_the_build_default_and_stays_out_of_state() {
        let protocol = asset_base_protocol("https://cdn.example.com/default/");
        let state = test_json!({ "title": "Home", "$webui": { "assetBase": "/static/b42/" } });
        let html = render_with_webui_plugin(&protocol, &state).unwrap();
        let escaped = encode_safe("/static/b42/");
        assert!(
            html.contains(&format!(
                r#"<link rel="stylesheet" href="{escaped}light-nav.css""#
            )),
            "{html}"
        );
        assert!(!html.contains("default"), "{html}");

        let bootstrap: Value = serde_json::from_str(webui_data_text(&html)).unwrap();
        assert_eq!(bootstrap["assetBase"], "/static/b42/");
        assert_eq!(bootstrap["state"], test_json!({ "title": "Home" }));
        assert!(!html.contains(STATE_INJECT_KEY), "{html}");

        // `null` selects the build default.
        let html =
            render_with_webui_plugin(&protocol, &test_json!({ "$webui": { "assetBase": null } }))
                .unwrap();
        let bootstrap: Value = serde_json::from_str(webui_data_text(&html)).unwrap();
        assert_eq!(bootstrap["assetBase"], "https://cdn.example.com/default/");
    }

    #[test]
    fn invalid_request_asset_base_fails_before_writing() {
        let protocol = Protocol::new(asset_base_protocol(""));
        for (asset_base, rule) in [
            (
                test_json!("https://cdn.example.com/app"),
                "must end with '/'",
            ),
            (test_json!("/static/\"><script>/"), "must not contain"),
            (
                test_json!("javascript:alert(1)/"),
                "only http:// and https://",
            ),
            (test_json!(""), "it is empty"),
            (test_json!(42), "must be a string"),
        ] {
            let state = test_json!({ "$webui": { "assetBase": asset_base } });
            let mut writer = TestWriter::new();
            let error = WebUIHandler::new()
                .render(
                    &protocol,
                    &state,
                    &RenderOptions::new("index.html", "/"),
                    &mut writer,
                )
                .expect_err("an invalid asset base must fail the render");
            assert!(matches!(error, HandlerError::InvalidState(_)), "{error}");
            let message = error.to_string();
            assert!(message.contains("$webui.assetBase"), "{message}");
            assert!(message.contains(rule), "{message}");
            assert!(
                writer.get_content().is_empty(),
                "nothing may be written before validation"
            );
        }
    }

    #[test]
    fn asset_base_prefixes_light_component_asset_styles() {
        let fragments = HashMap::from([(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>"),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body></body></html>"),
                ],
                contains_boundary: false,
            },
        )]);
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.set_css_strategy(webui_protocol::CssStrategy::Link);
        protocol.components.insert(
            "lazy-panel".to_string(),
            webui_protocol::ComponentData::default(),
        );
        protocol.component_asset_style_preloads = vec![ComponentAssetStylePreload {
            root: "lazy-panel".to_string(),
            style_hrefs: vec!["lazy-panel.css".to_string(), "shared.css".to_string()],
        }];
        let state = test_json!({ "$webui": { "assetBase": "/static/" } });

        let html = render_with(&protocol, &state, &RenderOptions::new("index.html", "/"));

        let escaped = encode_safe("/static/");
        for href in ["lazy-panel.css", "shared.css"] {
            assert!(
                html.contains(&format!(
                    r#"<link rel="stylesheet" href="{escaped}{href}">"#
                )),
                "{html}"
            );
        }
        let unprefixed = render_with(&protocol, &test_json!({}), &state_inject_options());
        assert!(
            unprefixed.contains(r#"<link rel="stylesheet" href="lazy-panel.css">"#),
            "{unprefixed}"
        );
    }

    #[test]
    fn asset_base_applies_only_to_base_relative_hrefs() {
        for href in [
            "my-card.css",
            "./chunk.js",
            "../x/y.js",
            "_webui/packs/a.json",
            "a/b:c",
        ] {
            assert!(is_base_relative(href), "{href}");
        }
        for href in [
            "/chunk.js",
            "//cdn.example.com/x.js",
            "https://cdn/x.js",
            "data:,",
        ] {
            assert!(!is_base_relative(href), "{href}");
        }
    }

    #[test]
    fn body_start_hook_dedupes_on_malformed_protocol() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head></head><body>".to_string()),
                    structural_fragment("body_start"),
                    structural_fragment("body_start"),
                    WebUIFragment::raw("</body></html>".to_string()),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({ "$webui": { "bodyStart": "<i>once</i>" } });
        let html = render_with(&protocol, &state, &state_inject_options());
        assert_eq!(
            html.matches("<i>once</i>").count(),
            1,
            "duplicate body_start signals must not duplicate the inject: {html}"
        );
    }

    #[test]
    fn injects_are_no_op_when_unset() {
        let protocol = build_head_body_protocol();
        let state = test_json!({});
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        let html = writer.get_content();
        assert!(!html.contains("<link rel=preload>"));
        assert!(!html.contains("<script>lr</script>"));
    }

    #[test]
    fn empty_inject_string_treated_as_unset() {
        let protocol = build_head_body_protocol();
        let state = test_json!({});
        let mut writer = TestWriter::new();
        let opts = RenderOptions::new("index.html", "/")
            .with_head_inject("")
            .with_body_inject("");
        handle(&protocol, &state, &opts, &mut writer).unwrap();
        // No injection happens — empty strings are normalised to None
        // by the builder, so the output is identical to the no-options case.
        let html = writer.get_content();
        assert!(html.contains("</head>"));
        assert!(html.contains("</body>"));
    }

    #[test]
    fn inject_html_is_passed_through_verbatim() {
        // The handler does NOT escape the inject string — hosts pass
        // raw HTML they trust. This test pins that contract: a `<` in
        // the inject is emitted as-is, not encoded as `&lt;`.
        let protocol = build_head_body_protocol();
        let state = test_json!({});
        let mut writer = TestWriter::new();
        let opts =
            RenderOptions::new("index.html", "/").with_body_inject("<script>var x=1;</script>");
        handle(&protocol, &state, &opts, &mut writer).unwrap();
        assert!(writer.get_content().contains("<script>var x=1;</script>"));
    }

    /// Both injects fire and appear at the correct structural
    /// positions. Critically, this is robust against `</head>` /
    /// `</body>` literals appearing elsewhere in the document — the
    /// signal-based emitter cannot mis-fire on byte patterns inside
    /// HTML comments, `<iframe srcdoc>`, or inline scripts (which the
    /// previous byte-scanner could).
    #[test]
    fn injects_robust_against_marker_literals_in_content() {
        let mut fragments = HashMap::new();
        // The body intentionally contains `</body>` and `</head>`
        // literals before the actual structural close — these came
        // from a (hypothetical) iframe srcdoc or comment.
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head><title>x</title>".to_string()),
                    structural_fragment("head_end"),
                    WebUIFragment::raw(
                        "</head><body><!-- </body> </head> --><p>hi</p>".to_string(),
                    ),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>".to_string()),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({});
        let mut writer = TestWriter::new();
        let opts = RenderOptions::new("index.html", "/")
            .with_head_inject("<HEAD-INJ>")
            .with_body_inject("<BODY-INJ>");
        handle(&protocol, &state, &opts, &mut writer).unwrap();
        let html = writer.get_content();
        // The head inject sits between `<title>x</title>` and the
        // first `</head>` — the structural one, not the comment one.
        let head_inj_idx = html.find("<HEAD-INJ>").expect("head inject missing");
        let head_close_idx = html.find("</head>").expect("</head> missing");
        assert!(head_inj_idx < head_close_idx);
        // The body inject sits before the structural `</body>` — NOT
        // before the `</body>` literal in the comment (which would
        // require the inject to appear inside `<p>hi</p>` somewhere).
        let body_inj_idx = html.find("<BODY-INJ>").expect("body inject missing");
        // Find the LAST `</body>` (the structural one).
        let body_close_idx = html.rfind("</body>").expect("</body> missing");
        assert!(
            body_inj_idx < body_close_idx,
            "body_inject must precede the structural </body>: {html}"
        );
        // And the comment is preserved verbatim.
        assert!(html.contains("<!-- </body> </head> -->"));
    }

    /// Coverage-14: both `head_inject` AND `body_inject` set in the
    /// same render. Each fires at the correct structural boundary and
    /// neither leaks into the other's region.
    #[test]
    fn both_injects_fire_at_correct_boundaries() {
        let protocol = build_head_body_protocol();
        let state = test_json!({});
        let mut writer = TestWriter::new();
        let opts = RenderOptions::new("index.html", "/")
            .with_head_inject("<META-HEAD>")
            .with_body_inject("<SCRIPT-BODY>");
        handle(&protocol, &state, &opts, &mut writer).unwrap();
        let html = writer.get_content();
        let head_idx = html.find("<META-HEAD>").expect("head inject missing");
        let head_close = html.find("</head>").expect("</head> missing");
        let body_idx = html.find("<SCRIPT-BODY>").expect("body inject missing");
        let body_close = html.find("</body>").expect("</body> missing");
        assert!(head_idx < head_close, "head_inject before </head>");
        assert!(head_close < body_idx, "body_inject after </head>");
        assert!(body_idx < body_close, "body_inject before </body>");
        assert_eq!(html.matches("<META-HEAD>").count(), 1);
        assert_eq!(html.matches("<SCRIPT-BODY>").count(), 1);
    }

    /// Coverage-15 / Bug-3 (security defense): a malformed protocol
    /// emitting `head_end` and `body_end` more than once must NOT
    /// duplicate the host inject HTML. Without the dedup guard,
    /// double-emission would amplify Security-2 (a 1 MiB inject ×
    /// 1000 duplicate signals = 1 GiB output).
    #[test]
    fn injects_dedupe_against_duplicate_signals() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>".to_string()),
                    structural_fragment("head_end"),
                    structural_fragment("head_end"), // duplicate
                    structural_fragment("head_end"), // triplicate
                    WebUIFragment::raw("</head><body>".to_string()),
                    structural_fragment("body_end"),
                    structural_fragment("body_end"), // duplicate
                    WebUIFragment::raw("</body></html>".to_string()),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({});
        let mut writer = TestWriter::new();
        let opts = RenderOptions::new("index.html", "/")
            .with_head_inject("<HINJ>")
            .with_body_inject("<BINJ>");
        handle(&protocol, &state, &opts, &mut writer).unwrap();
        let html = writer.get_content();
        assert_eq!(
            html.matches("<HINJ>").count(),
            1,
            "head_inject must emit exactly once even with duplicate head_end signals"
        );
        assert_eq!(
            html.matches("<BINJ>").count(),
            1,
            "body_inject must emit exactly once even with duplicate body_end signals"
        );
    }

    /// Coverage-15: a Shadow-DOM / component-only protocol that has NO
    /// `<head>` / `<body>` tags must NOT emit the inject (the signals
    /// never fire). Verifies the injects are no-ops, not panics.
    #[test]
    fn injects_no_op_when_no_head_or_body_signals() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw(
                    "<my-component>hi</my-component>".to_string(),
                )],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({});
        let mut writer = TestWriter::new();
        let opts = RenderOptions::new("index.html", "/")
            .with_head_inject("<HINJ>")
            .with_body_inject("<BINJ>");
        handle(&protocol, &state, &opts, &mut writer).unwrap();
        let html = writer.get_content();
        assert!(!html.contains("<HINJ>"), "head_inject must not appear");
        assert!(!html.contains("<BINJ>"), "body_inject must not appear");
        assert!(html.contains("<my-component>"));
    }

    /// Coverage-19: the handler's `&self` is shared across threads.
    /// Two concurrent renders with different inject values must NOT
    /// cross-contaminate (each thread sees only its own inject).
    /// Per-render mutable state lives on the `WebUIProcessContext`,
    /// which is stack-allocated per call.
    #[test]
    fn concurrent_renders_with_different_injects_do_not_cross_contaminate() {
        let protocol = std::sync::Arc::new(build_head_body_protocol());
        let state = std::sync::Arc::new(test_json!({}));
        let handler = std::sync::Arc::new(WebUIHandler::new());

        const N_THREADS: usize = 16;
        let mut handles = Vec::with_capacity(N_THREADS);
        for tid in 0..N_THREADS {
            let h = std::sync::Arc::clone(&handler);
            let p = std::sync::Arc::clone(&protocol);
            let s = std::sync::Arc::clone(&state);
            handles.push(std::thread::spawn(move || {
                let head = format!("<HEAD-T{tid}>");
                let body = format!("<BODY-T{tid}>");
                let mut writer = TestWriter::new();
                let opts = RenderOptions::new("index.html", "/")
                    .with_head_inject(&head)
                    .with_body_inject(&body);
                h.handle(&p, &s, &opts, &mut writer).unwrap();
                let html = writer.get_content();
                // Must contain my own injects exactly once.
                assert_eq!(html.matches(&head).count(), 1);
                assert_eq!(html.matches(&body).count(), 1);
                // Must NOT contain any other thread's inject.
                for other in 0..N_THREADS {
                    if other == tid {
                        continue;
                    }
                    let other_head = format!("<HEAD-T{other}>");
                    let other_body = format!("<BODY-T{other}>");
                    assert!(
                        !html.contains(&other_head),
                        "tid {tid} saw {other}'s head_inject"
                    );
                    assert!(
                        !html.contains(&other_body),
                        "tid {tid} saw {other}'s body_inject"
                    );
                }
            }));
        }
        for h in handles {
            h.join().expect("worker panicked");
        }
    }

    /// Coverage-17: a large (1 MiB) head_inject must round-trip
    /// correctly without panic, truncation, or excessive overhead.
    /// (No size cap is enforced by the handler — the host owns the
    /// safety contract; see `with_head_inject` doc comment.)
    #[test]
    fn large_inject_roundtrips_without_truncation() {
        let protocol = build_head_body_protocol();
        let state = test_json!({});
        let mut writer = TestWriter::new();
        let big = "x".repeat(1024 * 1024);
        let opts = RenderOptions::new("index.html", "/").with_head_inject(&big);
        handle(&protocol, &state, &opts, &mut writer).unwrap();
        let html = writer.get_content();
        assert!(
            html.contains(&big),
            "large head_inject must be present verbatim ({} bytes)",
            big.len()
        );
        // Sanity: only one copy.
        assert_eq!(html.matches(&big).count(), 1);
    }

    /// `with_nonce("")` must normalize to `None` (no `<meta>` emitted),
    /// matching the empty-string semantics of `with_head_inject` /
    /// `with_body_inject`. An empty content attribute is browser-
    /// ignored noise.
    #[test]
    fn empty_nonce_treated_as_unset() {
        let protocol = build_head_body_protocol();
        let state = test_json!({});
        let mut writer = TestWriter::new();
        let opts = RenderOptions::new("index.html", "/").with_nonce("");
        handle(&protocol, &state, &opts, &mut writer).unwrap();
        assert!(
            !writer.get_content().contains("webui-nonce"),
            "empty nonce must not emit <meta name=\"webui-nonce\">"
        );
    }

    /// Regression for the bug Akrosh caught: the `pub` fields on
    /// `RenderOptions` let a caller bypass the `with_*` builder
    /// normalisation, e.g.:
    ///
    /// ```ignore
    /// RenderOptions { nonce: Some(""), ..RenderOptions::new(e, p) }
    /// ```
    ///
    /// Without defensive normalisation at handler init, this would
    /// emit `<script nonce="">` on every inline script. Under a
    /// strict `Content-Security-Policy: script-src 'nonce-...'` an
    /// empty nonce is a HARD CSP failure that blocks every inline
    /// script — a complete inline-script-execution outage.
    ///
    /// The handler now treats `Some("")` identically to `None` for
    /// all three injection points (nonce / head_inject / body_inject)
    /// regardless of how the option was populated.
    #[test]
    fn empty_field_bypass_is_normalised_at_handler_init() {
        let protocol = build_head_body_protocol();
        let state = test_json!({});

        // Bypass the `with_nonce` builder by writing the field directly.
        let opts_with_empty_nonce = RenderOptions {
            nonce: Some(""),
            ..RenderOptions::new("index.html", "/")
        };
        let mut writer = TestWriter::new();
        handle(&protocol, &state, &opts_with_empty_nonce, &mut writer).unwrap();
        let html = writer.get_content();
        assert!(
            !html.contains("webui-nonce"),
            "field-bypass empty nonce must not emit `<meta name=\"webui-nonce\">`"
        );
        assert!(
            !html.contains("nonce=\"\""),
            "field-bypass empty nonce must not emit `nonce=\"\"` (would be a hard CSP failure)"
        );

        // Same defence for inject fields.
        let opts_with_empty_injects = RenderOptions {
            head_inject: Some(""),
            body_inject: Some(""),
            ..RenderOptions::new("index.html", "/")
        };
        let mut writer = TestWriter::new();
        handle(&protocol, &state, &opts_with_empty_injects, &mut writer).unwrap();
        // No assertion needed beyond "doesn't panic and doesn't emit
        // empty inject markers" — the head_end / body_end paths must
        // treat the empty inject as no-op the same way the builder does.
    }

    /// Regression for the deep-audit's Bug-6 claim. The for-loop hot-
    /// path optimisation (insert key once + `get_mut`-swap value
    /// in-place) was suspected of corrupting the outer scope when a
    /// nested `<for>` loop reuses the same variable name. This test
    /// proves the optimisation is correct under that condition by
    /// requiring the outer `item` to be visible before, between, and
    /// after the inner loop, with its value preserved across inner
    /// iterations.
    ///
    /// Trace through the optimisation on `outer = [A, B]`,
    /// `inner = [X, Y]` with both loops using `item` as the variable:
    ///
    ///   outer pre-insert "item": Null
    ///   iter 1: get_mut → write A
    ///     emit "outer:A"
    ///     enter inner: saved = remove("item") = Some(A)
    ///                  pre-insert "item": Null
    ///                  iter 1: write X → emit "inner:X"
    ///                  iter 2: write Y → emit "inner:Y"
    ///                  restore: insert("item", A)   ← outer's A back
    ///     emit "outer:A again"               ← reads A correctly
    ///   iter 2: get_mut → write B (overwrites the restored A,
    ///                              but that's correct — we're now
    ///                              in iter 2 of the outer loop)
    ///     emit "outer:B"
    ///     enter inner: saved = remove("item") = Some(B), …, restore B
    ///     emit "outer:B again"
    ///
    /// If the audit's claim were correct — that the outer's `get_mut`
    /// somehow held a reference past the inner loop and clobbered the
    /// restoration — we'd see corrupted values in the "outer:X again"
    /// emissions. The assertion below pins the correct sequence.
    #[test]
    fn nested_for_loops_reusing_same_variable_name_dont_corrupt_scope() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("["),
                    WebUIFragment::for_loop("item", "outer", "outer_body"),
                    WebUIFragment::raw("]"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "outer_body".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("(O="),
                    WebUIFragment::signal("item.tag", false),
                    WebUIFragment::for_loop("item", "inner", "inner_body"),
                    WebUIFragment::raw(",O="),
                    WebUIFragment::signal("item.tag", false),
                    WebUIFragment::raw(")"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "inner_body".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("[I="),
                    WebUIFragment::signal("item.tag", false),
                    WebUIFragment::raw("]"),
                ],
                contains_boundary: false,
            },
        );
        let protocol = WebUIProtocol::new(fragments);
        let state = test_json!({
            "outer": [{"tag": "A"}, {"tag": "B"}],
            "inner": [{"tag": "X"}, {"tag": "Y"}],
        });
        let mut writer = TestWriter::new();
        handle(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap();
        // Expected sequence:
        //   outer iter 1 (item=A):
        //     emit "(O=A"               ← outer A before inner
        //     inner iter 1 (item=X) emit "[I=X]"
        //     inner iter 2 (item=Y) emit "[I=Y]"
        //     emit ",O=A)"              ← outer A AFTER inner restore
        //   outer iter 2 (item=B):
        //     emit "(O=B"
        //     inner iter 1 (item=X) emit "[I=X]"
        //     inner iter 2 (item=Y) emit "[I=Y]"
        //     emit ",O=B)"
        assert_eq!(
            writer.get_content(),
            "[(O=A[I=X][I=Y],O=A)(O=B[I=X][I=Y],O=B)]",
            "outer `item` must stay bound to its iteration value across the inner loop's save/restore"
        );
    }
    #[derive(Default)]
    struct FlushTestWriter {
        output: String,
        flushes: Vec<usize>,
        fail_flush: bool,
        fail_flush_at: Option<usize>,
        flush_attempts: usize,
        ended: bool,
    }

    impl ResponseWriter for FlushTestWriter {
        fn write(&mut self, content: &str) -> Result<()> {
            self.output.push_str(content);
            Ok(())
        }

        fn end(&mut self) -> Result<()> {
            self.ended = true;
            Ok(())
        }
    }

    impl FlushWriter for FlushTestWriter {
        fn flush(&mut self) -> Result<()> {
            let attempt = self.flush_attempts;
            self.flush_attempts += 1;
            if self.fail_flush || self.fail_flush_at == Some(attempt) {
                return Err(HandlerError::ClientDisconnected);
            }
            self.flushes.push(self.output.len());
            Ok(())
        }
    }

    fn streaming_protocol(with_boundaries: bool) -> Protocol {
        streaming_protocol_with_state_strategy(with_boundaries, InitialStateStrategy::Components)
    }

    fn streaming_protocol_with_state_strategy(
        with_boundaries: bool,
        state_strategy: InitialStateStrategy,
    ) -> Protocol {
        Protocol::new(streaming_document(with_boundaries, state_strategy))
    }

    fn streaming_document(
        with_boundaries: bool,
        state_strategy: InitialStateStrategy,
    ) -> WebUIProtocol {
        let mut fragments = HashMap::new();
        let mut entry = vec![
            WebUIFragment::raw("<!DOCTYPE html><html><HEAD data-shell=\"main\">"),
            structural_fragment("head_start"),
            WebUIFragment::raw("<script type=\"module\" async src=\"/index.js\"></script>"),
            structural_fragment("head_end"),
            WebUIFragment::raw("</HEAD><body>"),
            structural_fragment("body_start"),
        ];
        if with_boundaries {
            entry.push(WebUIFragment::boundary(0, "index.html", "boundary-0", None));
        }
        entry.extend([
            WebUIFragment::raw("<my-counter"),
            structural_fragment("streaming_root:my-counter"),
            WebUIFragment::raw(">"),
            WebUIFragment::component("my-counter"),
            WebUIFragment::raw("</my-counter>"),
        ]);
        if with_boundaries {
            entry.push(WebUIFragment::boundary_end(0));
        }
        entry.extend([
            WebUIFragment::raw("<app-footer>slow tail</app-footer>"),
            structural_fragment("body_end"),
            WebUIFragment::raw("</body></html>"),
        ]);
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: entry,
                contains_boundary: with_boundaries,
            },
        );
        fragments.insert(
            "my-counter".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<button>Count</button>")],
                contains_boundary: false,
            },
        );

        let mut document = WebUIProtocol::new(fragments);
        document.initial_state_strategy = state_strategy as i32;
        document.components.insert(
            "my-counter".to_string(),
            webui_protocol::ComponentData {
                is_template_host: true,
                has_client_template: true,
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec!["count".to_string()],
                ..Default::default()
            },
        );
        document
    }

    #[test]
    fn streaming_prefixes_compiler_links_and_sends_the_base_in_the_first_record() {
        let mut document = streaming_document(true, InitialStateStrategy::Components);
        document.set_css_strategy(webui_protocol::CssStrategy::Link);
        document
            .components
            .get_mut("my-counter")
            .expect("counter component")
            .css_href = "my-counter.css".to_string();
        document.module_preloads = vec!["chunk.js".to_string()];
        document.asset_base = "https://cdn.example.com/default/".to_string();
        document.populate_style_closures(&["index.html"]);
        let protocol = Protocol::new(document);
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let state = test_json!({ "count": 1, "$webui": { "assetBase": "/static/" } });
        let mut writer = FlushTestWriter::default();

        handler
            .render_streaming(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();

        let escaped = encode_safe("/static/");
        let html = &writer.output;
        let head_end = html.find("</HEAD>").expect("document head");
        let meta = format!(r#"<meta name="webui-asset-base" content="{escaped}">"#);
        assert_eq!(html.matches(&meta).count(), 1, "{html}");
        assert!(
            html.find(&meta).is_some_and(|position| position < head_end),
            "the streamed head carries the request's base: {html}"
        );
        assert!(
            html.contains(&format!(
                r#"<link rel="stylesheet" href="{escaped}my-counter.css""#
            )),
            "{html}"
        );
        assert!(
            html.contains(r#"<link rel="modulepreload" href="chunk.js">"#),
            "module preload hints keep the application's own paths: {html}"
        );
        assert_eq!(
            html.matches(r#""assetBase":"/static/""#).count(),
            1,
            "only the first record carries the response-wide base: {html}"
        );
        assert!(
            html.contains(r#"[0,0,0,{"assetBase":"/static/","declarationId":0,"#),
            "{html}"
        );
        assert!(!html.contains("default"), "{html}");
        assert!(!html.contains(STATE_INJECT_KEY), "{html}");
        assert!(html.contains(r#""my-counter.css""#), "{html}");
    }

    #[test]
    fn handler_error_stays_small() {
        // Boxing the cold `StreamingBoundary` payload keeps `HandlerError` — and
        // therefore `Result<(), HandlerError>` threaded through the hot legacy
        // render path — down to a single `String`-sized payload plus a
        // discriminant word. If the boundary payload is un-boxed back to
        // `{ signal, reason }` it grows to two `String`s (48-byte payload) and
        // this fails.
        assert!(
            std::mem::size_of::<HandlerError>()
                <= std::mem::size_of::<String>() + std::mem::size_of::<usize>(),
            "HandlerError grew to {} bytes",
            std::mem::size_of::<HandlerError>()
        );
    }

    #[test]
    fn streaming_render_flushes_bootstrap_before_slow_tail_and_emits_terminal() {
        let protocol = streaming_protocol(true);
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let state = test_json!({ "count": 1, "serverOnly": "secret" });
        let mut writer = FlushTestWriter::default();

        handler
            .render_streaming(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();

        assert!(writer.ended);
        assert_eq!(
            writer.flushes.len(),
            2,
            "coalesced head+boundary commit and one terminal-tail flush"
        );
        let boundary_flush = &writer.output[..writer.flushes[0]];
        assert!(boundary_flush.contains("<!--wb:0-->"));
        assert!(boundary_flush.contains("<!--/wb:0-->"));
        assert!(
            boundary_flush.contains(r#"[0,0,0,{"declarationId":0,"componentStyles":"#),
            "boundary flush: {boundary_flush}"
        );
        assert!(boundary_flush.contains(r#""state":{"count":1}"#));
        assert!(boundary_flush.contains(r#""staticHosts":["my-counter"]"#));
        assert!(!boundary_flush.contains(r#""templates":"#));
        assert!(!boundary_flush.contains(r#""inventory":"#));
        assert!(!boundary_flush.contains("slow tail"));
        assert!(!writer.output.contains("id=\"webui-data\""));
        // The terminal flush commits the scriptless tail without manufacturing
        // another state/template projection.
        let terminal_flush = &writer.output[writer.flushes[0]..writer.flushes[1]];
        assert!(terminal_flush.contains("slow tail"));
        assert!(writer.output.contains("[1,4,0,{}]"));
        assert!(!writer.output.contains("[1,0,1,"));
        assert!(!writer.output.contains("[2,4,0,{}]"));

        let marker = writer
            .output
            .find(STREAMING_MARKER)
            .expect("streaming marker");
        let attributed_head = writer
            .output
            .find("<HEAD data-shell=\"main\">")
            .expect("attributed mixed-case head");
        let authored_script = writer
            .output
            .find("src=\"/index.js\"")
            .expect("entry script");
        assert!(attributed_head < marker && marker < authored_script);
    }

    #[test]
    fn streaming_terminal_tail_never_resends_full_state() {
        let protocol = streaming_protocol_with_state_strategy(true, InitialStateStrategy::Full);
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let mut writer = FlushTestWriter::default();

        handler
            .render_streaming(
                &protocol,
                &test_json!({ "count": 1, "serverOnly": "secret" }),
                &RenderOptions::new("index.html", "/").with_body_inject(" \n"),
                &mut writer,
            )
            .unwrap();

        assert_eq!(
            writer.output.matches("serverOnly").count(),
            1,
            "full state belongs only to the interactive boundary"
        );
        assert!(writer.output.contains("[1,4,0,{}]"));
    }

    #[test]
    fn streaming_terminal_record_emits_before_body_close() {
        let fragments = HashMap::from([(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>"),
                    structural_fragment("head_start"),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body>"),
                    structural_fragment("body_start"),
                    WebUIFragment::raw("<main>static</main>"),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>"),
                ],
                contains_boundary: false,
            },
        )]);
        let protocol = Protocol::new(WebUIProtocol::new(fragments));
        let mut writer = FlushTestWriter::default();

        WebUIHandler::new()
            .render_streaming(
                &protocol,
                &test_json!({}),
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();

        let terminal = writer.output.find("[0,4,0,{}]").expect("terminal");
        let body_close = writer.output.find("</body>").expect("body close");
        assert!(
            terminal < body_close,
            "terminal boundary record must stay inside <body>: {}",
            writer.output
        );
    }

    /// Streaming must place the reserved-state injects exactly where the
    /// ordinary render does, so a host can switch modes without its
    /// boundary HTML moving.
    #[test]
    fn state_inject_placement_matches_between_render_modes() {
        let entry = vec![
            WebUIFragment::raw("<html><head>"),
            structural_fragment("head_start"),
            structural_fragment("head_end"),
            WebUIFragment::raw("</head><body>"),
            structural_fragment("body_start"),
            WebUIFragment::raw("<main>static</main>"),
            structural_fragment("body_end"),
            WebUIFragment::raw("</body></html>"),
        ];
        let fragments = HashMap::from([(
            "index.html".to_string(),
            FragmentList {
                fragments: entry,
                contains_boundary: false,
            },
        )]);
        let protocol = Protocol::new(WebUIProtocol::new(fragments));
        let state = test_json!({
            "$webui": {
                "headEnd": "<meta name=he>",
                "bodyStart": "<span id=bs></span>",
                "bodyEnd": "<script>be</script>",
            }
        });
        let options = RenderOptions::new("index.html", "/");

        let mut ordinary = TestWriter::new();
        WebUIHandler::new()
            .render(&protocol, &state, &options, &mut ordinary)
            .unwrap();
        let ordinary_html = ordinary.get_content().to_string();

        let mut streamed = FlushTestWriter::default();
        WebUIHandler::new()
            .render_streaming(&protocol, &state, &options, &mut streamed)
            .unwrap();
        let streamed_html = &streamed.output;

        for html in [ordinary_html.as_str(), streamed_html.as_str()] {
            let head_end = html.find("<meta name=he>").expect("headEnd missing");
            let head_close = html.find("</head>").expect("</head> missing");
            let body_start = html.find("<span id=bs></span>").expect("bodyStart missing");
            let main = html.find("<main>static</main>").expect("content missing");
            let body_end = html.find("<script>be</script>").expect("bodyEnd missing");
            let body_close = html.find("</body>").expect("</body> missing");
            assert!(head_end < head_close, "headEnd misplaced: {html}");
            assert!(body_start < main, "bodyStart misplaced: {html}");
            assert!(
                main < body_end && body_end < body_close,
                "bodyEnd misplaced: {html}"
            );
        }

        // The streaming response still terminates with its single empty
        // terminal record: an inject must not perturb the record stream.
        assert!(
            streamed_html.contains(",4,0,{}]"),
            "streaming must still end in one empty terminal record: {streamed_html}"
        );
    }

    #[test]
    fn streaming_state_inject_emits_and_strips_reserved_key() {
        let entry = vec![
            WebUIFragment::raw("<html><head>"),
            structural_fragment("head_start"),
            structural_fragment("head_end"),
            WebUIFragment::raw("</head><body>"),
            structural_fragment("body_start"),
            structural_fragment("body_end"),
            WebUIFragment::raw("</body></html>"),
        ];
        let fragments = HashMap::from([(
            "index.html".to_string(),
            FragmentList {
                fragments: entry,
                contains_boundary: false,
            },
        )]);
        let protocol = Protocol::new(WebUIProtocol::new(fragments));
        let state = test_json!({ "$webui": { "bodyEnd": "<script>be</script>" } });

        let mut writer = FlushTestWriter::default();
        WebUIHandler::new()
            .render_streaming(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
        assert!(writer.output.contains("<script>be</script>"));
        assert!(!writer.output.contains("$webui"));
    }

    #[test]
    fn static_streaming_document_uses_one_empty_terminal_record() {
        let fragments = HashMap::from([(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>"),
                    structural_fragment("head_start"),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body>"),
                    structural_fragment("body_start"),
                    WebUIFragment::raw("<main>static</main>"),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>"),
                ],
                contains_boundary: false,
            },
        )]);
        let protocol = Protocol::new(WebUIProtocol::new(fragments));
        let mut writer = FlushTestWriter::default();

        WebUIHandler::new()
            .render_streaming(
                &protocol,
                &test_json!({ "serverOnly": "secret" }),
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();

        assert_eq!(writer.flushes.len(), 1);
        assert!(writer.output.contains(STREAMING_MARKER));
        assert!(writer.output.contains("[0,4,0,{}]"));
        assert!(!writer.output.contains("serverOnly"));
        assert!(!writer.output.contains("id=\"webui-data\""));
        assert!(!writer.output.contains("<!--wb:"));
    }

    #[test]
    fn streaming_render_emits_nonce_bearing_data_before_sentinel_without_executable_conditions() {
        let protocol = streaming_protocol(true);
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let mut writer = FlushTestWriter::default();
        handler
            .render_streaming(
                &protocol,
                &test_json!({ "count": 1 }),
                &RenderOptions::new("index.html", "/").with_nonce("test-nonce-123"),
                &mut writer,
            )
            .unwrap();

        let boundary_end = writer.output.find("<!--/wb:0-->").expect("end marker");
        let envelope = writer.output[boundary_end..]
            .find("data-webui-boundary nonce=\"test-nonce-123\"")
            .map(|index| index + boundary_end)
            .expect("nonce-bearing envelope");
        let sentinel = writer
            .output
            .find("<webui-hydrate>")
            .expect("hydration sentinel");
        assert!(boundary_end < envelope && envelope < sentinel);
        assert!(!writer.output.contains("templateFns"));
    }

    #[test]
    fn streaming_render_rejects_out_of_order_and_nested_boundaries() {
        fn protocol(boundaries: Vec<WebUIFragment>) -> Protocol {
            let mut fragments = vec![structural_fragment("head_start")];
            fragments.extend(boundaries);
            let fragments = HashMap::from([(
                "index.html".to_string(),
                FragmentList {
                    fragments,
                    contains_boundary: true,
                },
            )]);
            Protocol::new(WebUIProtocol::new(fragments))
        }

        let handler = WebUIHandler::new();
        let mut writer = FlushTestWriter::default();
        let result = handler.render_streaming(
            &protocol(vec![WebUIFragment::boundary_end(0)]),
            &test_json!({}),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        );
        match result {
            Err(HandlerError::StreamingBoundary(err)) => {
                assert_eq!(err.signal, "boundary");
                assert!(err.reason.contains("no active occurrence"));
            }
            other => panic!("expected ordered-boundary error, got {other:?}"),
        }

        let mut writer = FlushTestWriter::default();
        let result = handler.render_streaming(
            &protocol(vec![
                WebUIFragment::boundary(0, "index.html", "boundary-0", None),
                WebUIFragment::boundary(1, "index.html", "boundary-1", None),
            ]),
            &test_json!({}),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        );
        assert!(matches!(result, Err(HandlerError::StreamingBoundary(_))));
    }

    #[test]
    fn streaming_render_propagates_boundary_flush_disconnect() {
        let protocol = streaming_protocol(true);
        let handler = WebUIHandler::new();
        let mut writer = FlushTestWriter {
            fail_flush: true,
            ..FlushTestWriter::default()
        };
        let result = handler.render_streaming(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        );
        assert!(matches!(result, Err(HandlerError::ClientDisconnected)));
        assert!(!writer.ended);
    }

    #[test]
    fn streaming_render_requires_structural_head_start_before_writing() {
        let fragments = HashMap::from([(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw(
                        "<html><HEAD data-shell=\"main\"><script src=\"/early.js\"></script>",
                    ),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</HEAD><body>"),
                    structural_fragment("body_start"),
                    structural_fragment("body_end"),
                ],
                contains_boundary: false,
            },
        )]);
        let protocol = Protocol::new(WebUIProtocol::new(fragments));
        let mut writer = FlushTestWriter::default();

        let result = WebUIHandler::new().render_streaming(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        );

        assert!(matches!(
            result,
            Err(HandlerError::MissingStreamingHeadStart { before: "head_end" })
        ));
        assert_eq!(
            writer.output,
            "<html><HEAD data-shell=\"main\"><script src=\"/early.js\"></script>"
        );
        assert!(writer.flushes.is_empty());
        assert!(!writer.ended);
    }

    #[test]
    fn streaming_render_rejects_duplicate_head_start() {
        let fragments = HashMap::from([(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>"),
                    structural_fragment("head_start"),
                    structural_fragment("head_start"),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body>"),
                    structural_fragment("body_start"),
                    structural_fragment("body_end"),
                ],
                contains_boundary: false,
            },
        )]);
        let protocol = Protocol::new(WebUIProtocol::new(fragments));
        let mut writer = FlushTestWriter::default();

        let result = WebUIHandler::new().render_streaming(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        );

        assert!(matches!(
            result,
            Err(HandlerError::DuplicateStreamingHeadStart)
        ));
        assert_eq!(writer.output.matches(STREAMING_MARKER).count(), 1);
        assert!(writer.flushes.is_empty());
    }

    #[test]
    fn legacy_render_is_byte_identical_when_boundary_signals_are_present() {
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let state = test_json!({
            "count": 1,
            "head_start": "must not render",
            "boundary_start:0": "must not render",
            "boundary_end:0": "must not render",
        });
        let mut with_boundaries = TestWriter::new();
        let mut without_boundaries = TestWriter::new();
        handler
            .render(
                &streaming_protocol(true),
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut with_boundaries,
            )
            .unwrap();
        handler
            .render(
                &streaming_protocol(false),
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut without_boundaries,
            )
            .unwrap();
        assert_eq!(
            with_boundaries.get_content(),
            without_boundaries.get_content()
        );
    }

    #[test]
    fn parser_head_attributes_preserve_legacy_ordinary_render_bytes() {
        for source in [
            r#"<html><head data-theme="dark"><title>T</title></head><body>x</body></html>"#,
            r#"<html><head data-theme="{{theme}}"><title>T</title></head><body>x</body></html>"#,
        ] {
            let mut parser = HtmlParser::new();
            parser
                .parse("index.html", source)
                .expect("parse head fixture");
            let protocol = Protocol::new(WebUIProtocol::new(parser.into_fragment_records()));
            let mut writer = TestWriter::new();
            WebUIHandler::new()
                .render(
                    &protocol,
                    &test_json!({ "theme": "light" }),
                    &RenderOptions::new("index.html", "/"),
                    &mut writer,
                )
                .unwrap();

            assert_eq!(
                writer.get_content(),
                "<html><head><title>T</title></head><body>x</body></html>"
            );
        }
    }

    #[test]
    fn mixed_case_native_tags_preserve_ordinary_bytes_and_stream_structurally() {
        let source =
            r#"<html><HEAD data-theme="dark"><title>T</title></HEAD><BODY>x</BODY></html>"#;
        let mut parser = HtmlParser::new();
        parser.parse("index.html", source).expect("parse fixture");
        let protocol = Protocol::new(WebUIProtocol::new(parser.into_fragment_records()));

        let mut ordinary = TestWriter::new();
        WebUIHandler::new()
            .render(
                &protocol,
                &test_json!({}),
                &RenderOptions::new("index.html", "/"),
                &mut ordinary,
            )
            .unwrap();
        assert_eq!(ordinary.get_content(), source);

        let mut streaming = FlushTestWriter::default();
        WebUIHandler::new()
            .render_streaming(
                &protocol,
                &test_json!({}),
                &RenderOptions::new("index.html", "/"),
                &mut streaming,
            )
            .unwrap();
        assert!(streaming.output.contains(r#"<HEAD data-theme="dark">"#));
        assert!(streaming.output.contains("</HEAD><BODY>x"));
        let opening = streaming.output.find("<HEAD").expect("mixed-case head");
        let marker = streaming.output.find(STREAMING_MARKER).expect("marker");
        let title = streaming.output.find("<title>").expect("title");
        assert!(opening < marker && marker < title);
        assert_eq!(streaming.output.matches("data-webui-boundary").count(), 1);
    }

    /// Only `}}}webui:`-namespaced signals are compiler-owned, so an
    /// unprefixed `body_end` is ordinary authored content.
    #[test]
    fn unnamespaced_signal_is_ordinary_content() {
        let fragments = HashMap::from([(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>"),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body>"),
                    WebUIFragment::signal("body_end".to_string(), false),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>"),
                ],
                contains_boundary: false,
            },
        )]);
        let protocol = Protocol::new(WebUIProtocol::new(fragments));
        let mut writer = TestWriter::new();
        WebUIHandler::new()
            .render(
                &protocol,
                &test_json!({ "body_end": "content" }),
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .expect("current protocol must render");
        assert!(writer.get_content().contains("content"));
    }

    #[test]
    fn authored_raw_signal_keys_remain_content_in_both_render_modes() {
        let source = concat!(
            "<html><head></head><body>",
            "{{{head_start}}}|{{{head_end}}}|{{{body_start}}}|{{{body_end}}}",
            "</body></html>",
        );
        let state = test_json!({
            "head_start": "hs",
            "head_end": "he",
            "body_start": "bs",
            "body_end": "be",
            "boundary_start:0": "b0s",
            "boundary_end:0": "b0e",
            "streaming_root:forged": "root",
        });
        let mut parser = HtmlParser::new();
        parser.parse("index.html", source).expect("parse fixture");
        let mut records = parser.into_fragment_records();
        // Inject colon-delimited signal names directly into the compiled IR
        // (rejected by the parser, still verified non-structural by the handler).
        let list = records.get_mut("index.html").expect("index fragments");
        let body_end_idx = list
            .fragments
            .iter()
            .position(|f| matches!(f.fragment.as_ref(), Some(Fragment::Signal(s)) if s.value == "}}}webui:body_end"))
            .expect("body_end marker");
        list.fragments.splice(
            body_end_idx..body_end_idx,
            [
                WebUIFragment::raw("|"),
                WebUIFragment::signal("boundary_start:0", true),
                WebUIFragment::raw("|"),
                WebUIFragment::signal("boundary_end:0", true),
                WebUIFragment::raw("|"),
                WebUIFragment::signal("streaming_root:forged", true),
            ],
        );
        let protocol = Protocol::new(WebUIProtocol::new(records));
        let expected = "<html><head></head><body>hs|he|bs|be|b0s|b0e|root</body></html>";

        let mut ordinary = TestWriter::new();
        WebUIHandler::new()
            .render(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut ordinary,
            )
            .unwrap();
        assert_eq!(ordinary.get_content(), expected);

        let mut streaming = FlushTestWriter::default();
        WebUIHandler::new()
            .render_streaming(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut streaming,
            )
            .unwrap();
        assert!(streaming.output.contains("<body>hs|he|bs|be|b0s|b0e|root"));
        assert!(!streaming.output.contains("<!--wb:"));
        assert_eq!(streaming.output.matches(STREAMING_MARKER).count(), 1);
        assert_eq!(streaming.output.matches("data-webui-boundary").count(), 1);
    }

    #[test]
    fn streaming_rejects_structural_signals_after_terminal() {
        let fragments = HashMap::from([(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>"),
                    structural_fragment("head_start"),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body>"),
                    structural_fragment("body_start"),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body>"),
                    structural_fragment("boundary_start:0"),
                    WebUIFragment::raw("</html>"),
                ],
                contains_boundary: false,
            },
        )]);
        let protocol = Protocol::new(WebUIProtocol::new(fragments));
        let mut streaming = FlushTestWriter::default();
        let result = WebUIHandler::new().render_streaming(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("index.html", "/"),
            &mut streaming,
        );

        match result {
            Err(HandlerError::StreamingBoundary(error)) => {
                assert_eq!(error.signal, "boundary_start:0");
                assert!(
                    error
                        .reason
                        .contains("structural signal arrived after body_end"),
                    "reason: {}",
                    error.reason
                );
            }
            other => panic!("expected post-terminal rejection, got {other:?}"),
        }
        assert_eq!(
            streaming.output,
            concat!(
                "<html><head><meta name=\"webui-streaming\" content=\"1\"></head><body>",
                "<script type=\"application/json\" data-webui-boundary>[0,4,0,{}]</script>",
                "<webui-hydrate></webui-hydrate></body>"
            )
        );
        assert!(!streaming.output.contains("<!--wb:0-->"));

        let mut ordinary = TestWriter::new();
        WebUIHandler::new()
            .render(
                &protocol,
                &test_json!({}),
                &RenderOptions::new("index.html", "/"),
                &mut ordinary,
            )
            .unwrap();
        assert_eq!(
            ordinary.get_content(),
            "<html><head></head><body></body></html>"
        );
    }

    fn disjoint_streaming_protocol_ext(
        hosts: &[&str],
        emit_root_signal: bool,
        include_styles: bool,
    ) -> Protocol {
        let mut fragments = HashMap::new();
        let mut entry = vec![
            WebUIFragment::raw("<!DOCTYPE html><html><head>"),
            structural_fragment("head_start"),
            structural_fragment("head_end"),
            WebUIFragment::raw("</head><body>"),
            structural_fragment("body_start"),
        ];
        for (sequence, host) in hosts.iter().enumerate() {
            entry.push(WebUIFragment::boundary(
                sequence as u32,
                "index.html",
                format!("boundary-{sequence}"),
                None,
            ));
            entry.push(WebUIFragment::raw(format!("<{host}")));
            if emit_root_signal {
                entry.push(structural_fragment(format!("streaming_root:{host}")));
            }
            entry.push(WebUIFragment::raw(">"));
            entry.push(WebUIFragment::component(*host));
            entry.push(WebUIFragment::raw(format!("</{host}>")));
            entry.push(WebUIFragment::boundary_end(sequence as u32));
        }
        entry.push(structural_fragment("body_end"));
        entry.push(WebUIFragment::raw("</body></html>"));
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: entry,
                contains_boundary: true,
            },
        );
        fragments.insert(
            "comp-a".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<b>A</b>")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "comp-b".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<b>B</b>")],
                contains_boundary: false,
            },
        );

        let mut document = WebUIProtocol::new(fragments);
        document.initial_state_strategy = InitialStateStrategy::Components as i32;
        document.components.insert(
            "comp-a".to_string(),
            webui_protocol::ComponentData {
                is_template_host: true,
                has_client_template: true,
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec!["a_count".to_string()],
                ..Default::default()
            },
        );
        document.components.insert(
            "comp-b".to_string(),
            webui_protocol::ComponentData {
                is_template_host: true,
                has_client_template: true,
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec!["b_count".to_string()],
                ..Default::default()
            },
        );
        if include_styles {
            document.set_css_strategy(webui_protocol::CssStrategy::Style);
            document
                .components
                .get_mut("comp-a")
                .expect("comp-a component")
                .css = ".comp-a{color:red}".to_string();
            document
                .components
                .get_mut("comp-b")
                .expect("comp-b component")
                .css = ".comp-b{color:blue}".to_string();
            document.populate_style_closures(&["index.html"]);
        }
        Protocol::new(document)
    }

    fn disjoint_streaming_protocol(hosts: &[&str]) -> Protocol {
        disjoint_streaming_protocol_ext(hosts, true, false)
    }

    fn styled_disjoint_streaming_protocol(hosts: &[&str]) -> Protocol {
        disjoint_streaming_protocol_ext(hosts, true, true)
    }

    fn streaming_root_validation_protocol(
        mut host_fragments: Vec<WebUIFragment>,
        tail: Vec<WebUIFragment>,
    ) -> Protocol {
        let mut entry = vec![
            WebUIFragment::raw("<html><head>"),
            structural_fragment("head_start"),
            structural_fragment("head_end"),
            WebUIFragment::raw("</head><body>"),
            structural_fragment("body_start"),
            WebUIFragment::boundary(0, "index.html", "boundary-0", None),
        ];
        entry.append(&mut host_fragments);
        entry.extend(tail);
        let fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: entry,
                    contains_boundary: true,
                },
            ),
            (
                "comp-a".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<b>A</b>")],
                    contains_boundary: false,
                },
            ),
            (
                "comp-b".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<b>B</b>")],
                    contains_boundary: false,
                },
            ),
        ]);
        Protocol::new(WebUIProtocol::new(fragments))
    }

    fn completed_streaming_tail() -> Vec<WebUIFragment> {
        vec![
            WebUIFragment::raw("</comp-a>"),
            WebUIFragment::boundary_end(0),
            structural_fragment("body_end"),
            WebUIFragment::raw("</body></html>"),
        ]
    }

    fn assert_streaming_root_error(
        protocol: &Protocol,
        expected_signal: &str,
        expected_reason: &str,
    ) {
        let mut writer = FlushTestWriter::default();
        let result = WebUIHandler::new().render_streaming(
            protocol,
            &test_json!({}),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        );
        match result {
            Err(HandlerError::StreamingBoundary(error)) => {
                assert_eq!(error.signal, expected_signal);
                assert!(
                    error.reason.contains(expected_reason),
                    "reason: {}",
                    error.reason
                );
            }
            other => panic!("expected streaming-root rejection, got {other:?}"),
        }
    }

    #[test]
    fn streaming_root_signal_injects_data_ws_inside_boundary() {
        let protocol = disjoint_streaming_protocol(&["comp-a"]);
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let mut writer = FlushTestWriter::default();
        handler
            .render_streaming(
                &protocol,
                &test_json!({ "a_count": 1 }),
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();
        // The parser-owned signal is consumed to inject exactly ` data-ws`
        // inside the host's opening tag, before the custom element upgrades.
        assert!(
            writer.output.contains("<comp-a data-ws>"),
            "streamed host must carry data-ws: {}",
            writer.output
        );
    }

    #[test]
    fn streaming_root_signal_preserves_ordinary_output_bytes() {
        // Ordinary rendering ignores `streaming_root` byte-for-byte: identical
        // output with and without the signal, and never a `data-ws` attribute.
        let with_signal = disjoint_streaming_protocol_ext(&["comp-a", "comp-b"], true, false);
        let without_signal = disjoint_streaming_protocol_ext(&["comp-a", "comp-b"], false, false);
        let state = test_json!({ "a_count": 1, "b_count": 2 });
        let plugin = || {
            WebUIHandler::with_plugin(
                || Box::new(crate::plugin::webui::WebUIHydrationPlugin::new()),
            )
        };
        let mut with_writer = TestWriter::new();
        let mut without_writer = TestWriter::new();
        plugin()
            .render(
                &with_signal,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut with_writer,
            )
            .unwrap();
        plugin()
            .render(
                &without_signal,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut without_writer,
            )
            .unwrap();
        // The rendered DOM (everything up to the inert data block) is
        // deterministic and is where a leaked `data-ws` would appear. The
        // ordinary template map is HashSet-ordered, so compare the DOM prefix
        // for byte identity rather than the whole document.
        let dom_prefix = |content: &str| -> String {
            content
                .split_once(r#"<script type="application/json" id="webui-data""#)
                .map_or_else(|| content.to_string(), |(head, _)| head.to_string())
        };
        assert_eq!(
            dom_prefix(&with_writer.get_content()),
            dom_prefix(&without_writer.get_content())
        );
        assert!(!with_writer.get_content().contains("data-ws"));
        assert!(with_writer.get_content().contains("<comp-a>"));
    }

    #[test]
    fn streaming_component_without_root_signal_is_rejected() {
        let protocol = streaming_root_validation_protocol(
            vec![
                WebUIFragment::raw("<comp-a>"),
                WebUIFragment::component("comp-a"),
            ],
            completed_streaming_tail(),
        );

        assert_streaming_root_error(
            &protocol,
            "comp-a",
            "has no compiler-owned streaming_root signal",
        );
    }

    #[test]
    fn duplicate_and_misplaced_streaming_root_signals_are_rejected() {
        let duplicate = streaming_root_validation_protocol(
            vec![
                WebUIFragment::raw("<comp-a"),
                structural_fragment("streaming_root:comp-a"),
                structural_fragment("streaming_root:comp-a"),
                WebUIFragment::raw(">"),
                WebUIFragment::component("comp-a"),
            ],
            completed_streaming_tail(),
        );
        assert_streaming_root_error(&duplicate, "comp-a", "is misplaced");

        let after_tag_close = streaming_root_validation_protocol(
            vec![
                WebUIFragment::raw("<comp-a>"),
                structural_fragment("streaming_root:comp-a"),
                WebUIFragment::component("comp-a"),
            ],
            completed_streaming_tail(),
        );
        assert_streaming_root_error(&after_tag_close, "comp-a", "is misplaced");

        let detached_from_opening = streaming_root_validation_protocol(
            vec![
                WebUIFragment::raw("not an opening tag"),
                structural_fragment("streaming_root:comp-a"),
                WebUIFragment::raw(">"),
                WebUIFragment::component("comp-a"),
            ],
            completed_streaming_tail(),
        );
        assert_streaming_root_error(
            &detached_from_opening,
            "comp-a",
            "unclosed component opening-tag close",
        );
    }

    #[test]
    fn misplaced_root_opening_is_rejected_inside_a_boundary_free_component() {
        let protocol = streaming_root_validation_protocol(
            vec![
                WebUIFragment::raw("<comp-a"),
                structural_fragment("streaming_root:comp-a"),
                WebUIFragment::raw(">"),
                WebUIFragment::component("comp-a"),
            ],
            completed_streaming_tail(),
        );
        let mut document = protocol.protocol().clone();
        document.fragments.get_mut("comp-a").unwrap().fragments = vec![
            WebUIFragment::raw("not a host opening"),
            structural_fragment("streaming_root:comp-b"),
            WebUIFragment::raw(">"),
            WebUIFragment::component("comp-b"),
        ];
        assert_streaming_root_error(
            &Protocol::new(document),
            "comp-b",
            "unclosed component opening-tag close",
        );
    }

    #[test]
    fn mismatched_streaming_root_signal_is_rejected() {
        let protocol = streaming_root_validation_protocol(
            vec![
                WebUIFragment::raw("<comp-a"),
                structural_fragment("streaming_root:comp-b"),
                WebUIFragment::raw(">"),
                WebUIFragment::component("comp-a"),
            ],
            completed_streaming_tail(),
        );

        assert_streaming_root_error(&protocol, "comp-b", "root signal names <comp-b>");
    }

    #[test]
    fn pending_streaming_root_is_rejected_at_structural_ends() {
        let protocol = streaming_root_validation_protocol(
            vec![
                WebUIFragment::raw("<comp-a"),
                structural_fragment("streaming_root:comp-a"),
                WebUIFragment::raw(">"),
            ],
            vec![structural_fragment("boundary_end:0")],
        );
        assert_streaming_root_error(&protocol, "comp-a", "is misplaced");
    }

    #[test]
    fn streaming_root_outside_boundary_is_rejected() {
        let fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<html><head>"),
                        structural_fragment("head_start"),
                        structural_fragment("head_end"),
                        WebUIFragment::raw("</head><body>"),
                        structural_fragment("body_start"),
                        WebUIFragment::raw("<comp-a"),
                        structural_fragment("streaming_root:comp-a"),
                        WebUIFragment::raw(">"),
                        WebUIFragment::component("comp-a"),
                        WebUIFragment::raw("</comp-a>"),
                        structural_fragment("body_end"),
                        WebUIFragment::raw("</body></html>"),
                    ],
                    contains_boundary: false,
                },
            ),
            (
                "comp-a".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<b>A</b>")],
                    contains_boundary: false,
                },
            ),
        ]);
        let protocol = Protocol::new(WebUIProtocol::new(fragments));
        let mut writer = FlushTestWriter::default();
        let result = WebUIHandler::new().render_streaming(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        );
        match result {
            Err(HandlerError::StreamingBoundary(err)) => {
                assert_eq!(err.signal, "comp-a");
                assert!(
                    err.reason
                        .contains("no boundary or generated component span"),
                    "reason: {}",
                    err.reason
                );
            }
            other => panic!("expected outside-boundary rejection, got {other:?}"),
        }
    }

    fn parser_route_protocol(with_boundary: bool) -> Protocol {
        let mut parser = HtmlParser::with_options(DomStrategy::Light);
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "route-page",
                "<p>route content</p>",
                None,
                true,
            ))
            .expect("register route component");
        let route = r#"<route path="/" component="route-page" exact />"#;
        let html = if with_boundary {
            format!(
                "<html><head></head><body>\
                 <boundary name=\"route\">{route}</boundary>\
                 </body></html>"
            )
        } else {
            format!("<html><head></head><body>{route}</body></html>")
        };
        parser
            .parse("index.html", &html)
            .expect("parse route streaming fixture");
        let mut document = WebUIProtocol::new(parser.into_fragment_records());
        document.components.insert(
            "route-page".to_string(),
            webui_protocol::ComponentData::default(),
        );
        Protocol::new(document)
    }

    #[test]
    fn streaming_parser_route_host_is_marked_inside_explicit_boundary() {
        let protocol = parser_route_protocol(true);
        let mut writer = FlushTestWriter::default();
        WebUIHandler::new()
            .render_streaming(
                &protocol,
                &test_json!({}),
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();

        assert!(
            writer
                .output
                .contains("<route-page data-ws><p>route content</p></route-page>"),
            "matched route host must be deferred before upgrade: {}",
            writer.output
        );
    }

    #[test]
    fn streaming_parser_route_host_outside_boundary_is_rejected() {
        let protocol = parser_route_protocol(false);
        let mut writer = FlushTestWriter::default();
        let result = WebUIHandler::new().render_streaming(
            &protocol,
            &test_json!({}),
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        );

        match result {
            Err(HandlerError::StreamingBoundary(error)) => {
                assert_eq!(error.signal, "route-page");
                assert!(
                    error
                        .reason
                        .contains("no boundary or generated component span"),
                    "reason: {}",
                    error.reason
                );
            }
            other => panic!("expected route boundary rejection, got {other:?}"),
        }
        assert!(
            !writer.output.contains("<route-page>"),
            "an unmarked custom-element opening must never be completed"
        );
    }

    #[test]
    fn streaming_checkpoint_preserves_relative_route_base_for_metadata() {
        let entry = vec![
            WebUIFragment::raw("<html><head>"),
            structural_fragment("head_start"),
            structural_fragment("head_end"),
            WebUIFragment::raw("</head><body>"),
            structural_fragment("body_start"),
            WebUIFragment::boundary(0, "index.html", "boundary-0", None),
            WebUIFragment::route_from(webui_protocol::WebUiFragmentRoute {
                path: "/account".into(),
                fragment_id: "account-shell".into(),
                exact: false,
                ..Default::default()
            }),
            WebUIFragment::boundary_end(0),
            structural_fragment("body_end"),
            WebUIFragment::raw("</body></html>"),
        ];
        let fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: entry,
                    contains_boundary: true,
                },
            ),
            (
                "account-shell".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::route_from(
                        webui_protocol::WebUiFragmentRoute {
                            path: "./details".into(),
                            fragment_id: "details-page".into(),
                            exact: true,
                            pending_component: "details-loading".into(),
                            error_component: "details-error".into(),
                            ..Default::default()
                        },
                    )],
                    contains_boundary: false,
                },
            ),
            (
                "details-page".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<p>details</p>")],
                    contains_boundary: false,
                },
            ),
            (
                "details-loading".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<p>loading</p>")],
                    contains_boundary: false,
                },
            ),
            (
                "details-error".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<p>error</p>")],
                    contains_boundary: false,
                },
            ),
        ]);
        let mut document = WebUIProtocol::new(fragments);
        document.initial_state_strategy = InitialStateStrategy::Components as i32;
        for name in [
            "account-shell",
            "details-page",
            "details-loading",
            "details-error",
        ] {
            document.components.insert(
                name.to_string(),
                webui_protocol::ComponentData {
                    is_template_host: true,
                    has_client_template: true,
                    ..Default::default()
                },
            );
        }
        let protocol = Protocol::new(document);
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let mut writer = FlushTestWriter::default();

        handler
            .render_streaming(
                &protocol,
                &test_json!({}),
                &RenderOptions::new("index.html", "/account/details"),
                &mut writer,
            )
            .unwrap();

        let first = &writer.output[..writer.flushes[0]];
        assert!(
            first.contains(r#""details-loading""#),
            "relative-route pending staticHost missing: {first}"
        );
        assert!(
            first.contains(r#""details-error""#),
            "relative-route error staticHost missing: {first}"
        );
        assert!(!first.contains(r#""templates":"#));
    }

    #[test]
    fn streaming_checkpoint_keeps_independent_siblings_beside_route_roots() {
        let entry = vec![
            WebUIFragment::raw("<html><head>"),
            structural_fragment("head_start"),
            structural_fragment("head_end"),
            WebUIFragment::raw("</head><body>"),
            structural_fragment("body_start"),
            WebUIFragment::boundary(0, "index.html", "boundary-0", None),
            WebUIFragment::raw("<static-shell"),
            structural_fragment("streaming_root:static-shell"),
            WebUIFragment::raw(">"),
            WebUIFragment::component("static-shell"),
            WebUIFragment::raw("</static-shell>"),
            WebUIFragment::raw("<route-shell"),
            structural_fragment("streaming_root:route-shell"),
            WebUIFragment::raw(">"),
            WebUIFragment::component("route-shell"),
            WebUIFragment::raw("</route-shell>"),
            WebUIFragment::boundary_end(0),
            structural_fragment("body_end"),
            WebUIFragment::raw("</body></html>"),
        ];
        let fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: entry,
                    contains_boundary: true,
                },
            ),
            (
                "static-shell".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::if_cond(
                        ConditionExpr::identifier("show_hidden"),
                        "static-hidden-if",
                    )],
                    contains_boundary: false,
                },
            ),
            (
                "static-hidden-if".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::component("static-hidden")],
                    contains_boundary: false,
                },
            ),
            (
                "static-hidden".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<p>hidden</p>")],
                    contains_boundary: false,
                },
            ),
            (
                "route-shell".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::route_from(
                        webui_protocol::WebUiFragmentRoute {
                            path: "/account".into(),
                            fragment_id: "route-page".into(),
                            exact: true,
                            ..Default::default()
                        },
                    )],
                    contains_boundary: false,
                },
            ),
            (
                "route-page".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<p>route</p>")],
                    contains_boundary: false,
                },
            ),
        ]);
        let mut document = WebUIProtocol::new(fragments);
        document.set_css_strategy(webui_protocol::CssStrategy::Link);
        document.initial_state_strategy = InitialStateStrategy::Components as i32;
        for (name, keys) in [
            ("static-shell", vec!["show_hidden", "static_count"]),
            ("static-hidden", vec!["hidden_count"]),
            ("route-shell", vec!["route_shell_count"]),
            ("route-page", vec!["route_count"]),
        ] {
            document.components.insert(
                name.to_string(),
                webui_protocol::ComponentData {
                    is_template_host: true,
                    has_client_template: true,
                    hydration_mode: StateProjectionMode::Keys as i32,
                    hydration_keys: keys.into_iter().map(str::to_string).collect(),
                    css_href: format!("/{name}.css"),
                    ..Default::default()
                },
            );
        }
        document.populate_style_closures(&["index.html"]);
        let protocol = Protocol::new(document);
        assert_eq!(
            protocol
                .component_reachability()
                .is_route_dependent(protocol.component_index()["route-shell"]),
            Some(true),
            "fixture must exercise request-aware checkpoint reachability"
        );
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let mut writer = FlushTestWriter::default();

        handler
            .render_streaming(
                &protocol,
                &test_json!({
                    "show_hidden": false,
                    "static_count": 1,
                    "hidden_count": 2,
                    "route_shell_count": 3,
                    "route_count": 4,
                    "unrelated": "private",
                }),
                &RenderOptions::new("index.html", "/account"),
                &mut writer,
            )
            .unwrap();

        let checkpoint = &writer.output[..writer.flushes[0]];
        for template in ["static-shell", "static-hidden", "route-shell", "route-page"] {
            assert!(
                checkpoint.contains(&format!(r#""{template}":"#)),
                "{template} metadata missing: {checkpoint}"
            );
        }
        for state in [
            r#""show_hidden":false"#,
            r#""static_count":1"#,
            r#""hidden_count":2"#,
            r#""route_shell_count":3"#,
            r#""route_count":4"#,
        ] {
            assert!(
                checkpoint.contains(state),
                "{state} state missing: {checkpoint}"
            );
        }
        assert!(
            !checkpoint.contains("unrelated"),
            "checkpoint leaked unrelated state: {checkpoint}"
        );
        assert!(
            checkpoint.contains(
                r#""css":["/static-shell.css","/static-hidden.css","/route-shell.css","/route-page.css"]"#
            ),
            "checkpoint metadata lost source order: {checkpoint}"
        );
        assert!(
            checkpoint.contains(r#""componentStyles":"#)
                && checkpoint.contains(r#""strategy":"link""#)
                && checkpoint.contains(r#""static-shell":["static-shell","static-hidden"]"#),
            "checkpoint is missing tree-local style metadata: {checkpoint}"
        );
        for resource in ["static-shell", "static-hidden", "route-shell", "route-page"] {
            assert_eq!(
                writer
                    .output
                    .matches(&format!(r#"data-webui-resource="{resource}""#))
                    .count(),
                1,
                "Document delivery state must persist across streamed checkpoints"
            );
        }
    }

    #[test]
    fn streaming_checkpoints_carry_boundary_local_templates_and_state() {
        // Three boundaries: comp-a, comp-b, then comp-a reused. Each checkpoint
        // envelope must be locally scoped — templates/state for exactly the
        // components rendered since the previous checkpoint, with reused tags
        // carrying hydration state but never a duplicate template.
        let protocol = disjoint_streaming_protocol(&["comp-a", "comp-b", "comp-a"]);
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let state = test_json!({ "a_count": 1, "b_count": 2, "serverOnly": "secret" });
        let mut writer = FlushTestWriter::default();
        handler
            .render_streaming(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();

        assert_eq!(
            writer.flushes.len(),
            4,
            "three boundary commits and one terminal flush"
        );
        let segment = |index: usize| -> &str {
            let start = if index == 0 {
                0
            } else {
                writer.flushes[index - 1]
            };
            &writer.output[start..writer.flushes[index]]
        };
        let b0 = segment(0);
        let b1 = segment(1);
        let b2 = segment(2);

        // Boundary 0: only comp-a's staticHost/state; no comp-b artifacts and no legacy templates JSON.
        assert!(b0.contains(r#""staticHosts":["comp-a"]"#), "b0: {b0}");
        assert!(b0.contains(r#""a_count":1"#), "b0: {b0}");
        assert!(
            b0.contains(r#"[0,0,0,{"declarationId":0,"componentStyles":"#),
            "b0: {b0}"
        );
        assert!(!b0.contains(r#""templates""#), "b0 emitted templates: {b0}");
        assert!(!b0.contains(r#""inventory""#), "b0 emitted inventory: {b0}");
        assert!(!b0.contains("comp-b"), "b0 leaked comp-b: {b0}");
        assert!(!b0.contains("b_count"), "b0 leaked b_count: {b0}");

        // Boundary 1: only comp-b's staticHost/state; no duplicate comp-a.
        assert!(b1.contains(r#""staticHosts":["comp-b"]"#), "b1: {b1}");
        assert!(b1.contains(r#""b_count":2"#), "b1: {b1}");
        assert!(
            b1.contains(r#"[1,0,1,{"declarationId":1,"componentStyles":"#),
            "b1: {b1}"
        );
        assert!(!b1.contains(r#""templates""#), "b1 emitted templates: {b1}");
        assert!(!b1.contains("comp-a"), "b1 re-sent comp-a: {b1}");
        assert!(!b1.contains("a_count"), "b1 leaked a_count: {b1}");

        // Boundary 2: comp-a reused — state present, staticHosts absent (empty delta).
        assert!(b2.contains(r#""a_count":1"#), "b2: {b2}");
        assert!(
            b2.contains(r#"[2,0,2,{"declarationId":2,"componentStyles":"#),
            "b2: {b2}"
        );
        assert!(
            !b2.contains(r#""staticHosts""#),
            "b2 re-sent staticHosts: {b2}"
        );
        assert!(
            !b2.contains(r#""templates""#),
            "b2 re-sent a template: {b2}"
        );

        // Server-only state never leaks into any envelope.
        assert!(!writer.output.contains("serverOnly"));
    }

    #[test]
    fn streaming_checkpoints_emit_style_resources_and_closures_once() {
        let protocol = styled_disjoint_streaming_protocol(&["comp-a", "comp-b", "comp-a"]);
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let mut writer = FlushTestWriter::default();
        handler
            .render_streaming(
                &protocol,
                &test_json!({ "a_count": 1, "b_count": 2 }),
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap();

        let segment = |index: usize| -> &str {
            let start = if index == 0 {
                0
            } else {
                writer.flushes[index - 1]
            };
            &writer.output[start..writer.flushes[index]]
        };
        let checkpoint_styles = |checkpoint: &str| -> Value {
            let script = checkpoint
                .rfind(r#"<script type="application/json" data-webui-boundary"#)
                .unwrap();
            let payload_start = script + checkpoint[script..].find('>').unwrap() + 1;
            let payload_end =
                payload_start + checkpoint[payload_start..].find("</script>").unwrap();
            let record: Value =
                serde_json::from_str(&checkpoint[payload_start..payload_end]).unwrap();
            record[3]["componentStyles"].clone()
        };

        let first = checkpoint_styles(segment(0));
        assert!(first["resources"]["comp-a"].is_object());
        assert!(first["resources"]["comp-b"].is_object());
        assert!(first["closures"]["index.html"].is_array());
        assert!(first["closures"]["comp-a"].is_array());

        let second = checkpoint_styles(segment(1));
        assert_eq!(second["resources"], test_json!({}));
        assert_eq!(second["closures"], test_json!({ "comp-b": ["comp-b"] }));

        let repeated = checkpoint_styles(segment(2));
        assert_eq!(repeated["resources"], test_json!({}));
        assert_eq!(repeated["closures"], test_json!({}));
        for resource in ["comp-a", "comp-b"] {
            assert_eq!(
                [&first, &second, &repeated]
                    .iter()
                    .filter(|styles| {
                        styles["resources"]
                            .as_object()
                            .is_some_and(|resources| resources.contains_key(resource))
                    })
                    .count(),
                1,
                "{resource} style metadata was serialized more than once"
            );
        }
    }

    fn render_checkpoints_with_deferred_style(
        strategy: webui_protocol::CssStrategy,
    ) -> FlushTestWriter {
        let entry = vec![
            WebUIFragment::raw("<html><head>"),
            structural_fragment("head_start"),
            structural_fragment("head_end"),
            WebUIFragment::raw("</head><body>"),
            structural_fragment("body_start"),
            WebUIFragment::boundary(0, "index.html", "boundary-0", None),
            WebUIFragment::raw("<comp-a"),
            structural_fragment("streaming_root:comp-a"),
            WebUIFragment::raw(">"),
            WebUIFragment::component("comp-a"),
            WebUIFragment::raw("</comp-a>"),
            WebUIFragment::boundary_end(0),
            WebUIFragment::boundary(1, "index.html", "boundary-1", None),
            WebUIFragment::raw("<comp-hidden"),
            structural_fragment("streaming_root:comp-hidden"),
            WebUIFragment::raw(">"),
            WebUIFragment::component("comp-hidden"),
            WebUIFragment::raw("</comp-hidden>"),
            WebUIFragment::boundary_end(1),
            structural_fragment("body_end"),
            WebUIFragment::raw("</body></html>"),
        ];
        let fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: entry,
                    contains_boundary: true,
                },
            ),
            (
                "comp-a".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::if_cond(
                        ConditionExpr::identifier("show_hidden"),
                        "hidden-if",
                    )],
                    contains_boundary: false,
                },
            ),
            (
                "hidden-if".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::component("comp-hidden")],
                    contains_boundary: false,
                },
            ),
            (
                "comp-hidden".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<p>hidden</p>")],
                    contains_boundary: false,
                },
            ),
        ]);
        let mut document = WebUIProtocol::new(fragments);
        document.set_css_strategy(strategy);
        document.initial_state_strategy = InitialStateStrategy::Components as i32;
        document.components.insert(
            "comp-a".to_string(),
            webui_protocol::ComponentData {
                is_template_host: true,
                has_client_template: true,
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec!["show_hidden".to_string()],
                ..Default::default()
            },
        );
        document.components.insert(
            "comp-hidden".to_string(),
            webui_protocol::ComponentData {
                is_template_host: true,
                has_client_template: true,
                css: ".hidden{display:block}".to_string(),
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec!["hidden_count".to_string()],
                ..Default::default()
            },
        );
        document.populate_style_closures(&["index.html"]);
        let protocol = Protocol::new(document);
        let handler = WebUIHandler::with_plugin(|| {
            Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
        });
        let mut writer = FlushTestWriter::default();

        handler
            .render_streaming(
                &protocol,
                &test_json!({
                    "show_hidden": false,
                    "hidden_count": 7,
                    "unrelated": "private",
                }),
                &RenderOptions::new("index.html", "/").with_nonce("css-nonce"),
                &mut writer,
            )
            .unwrap();
        writer
    }

    #[test]
    fn streaming_checkpoint_carries_reachable_unrendered_metadata_without_inventory() {
        let writer = render_checkpoints_with_deferred_style(webui_protocol::CssStrategy::Module);

        let boundary = |index: usize| -> &str {
            let start = if index == 0 {
                0
            } else {
                writer.flushes[index - 1]
            };
            &writer.output[start..writer.flushes[index]]
        };
        let first = boundary(0);
        let second = boundary(1);

        assert!(
            first.contains(r#""staticHosts":["comp-a","comp-hidden"]"#),
            "first: {first}"
        );
        assert!(first.contains(r#""show_hidden":false"#), "first: {first}");
        assert!(first.contains(r#""hidden_count":7"#), "first: {first}");
        assert!(!first.contains(r#""inventory""#), "first: {first}");
        assert!(!first.contains(r#""templates""#), "first: {first}");
        let (_, record) = first
            .split_once(
                r#"<!--/wb:0--><script type="application/json" data-webui-boundary nonce="css-nonce">"#,
            )
            .unwrap_or_else(|| panic!("boundary end marker must be next to its JSON: {first}"));
        let (_, after_record) = record.split_once("</script>").unwrap();
        assert!(
            after_record.starts_with(concat!(
                r#"<script type="importmap" nonce="css-nonce">"#,
                r#"{"imports":{"comp-hidden":"data:text/css,.hidden{display:block}"}}</script>"#,
            )),
            "deferred module import must follow the record: {after_record}"
        );
        assert!(
            !first.contains("unrelated"),
            "first leaked unrelated state: {first}"
        );

        assert!(
            !second.contains(r#""templates""#),
            "second re-sent metadata: {second}"
        );
        assert!(
            !second.contains(r#"<script type="importmap""#),
            "second re-sent CSS: {second}"
        );
        assert!(second.contains(r#""hidden_count":7"#), "second: {second}");
        assert!(!second.contains(r#""inventory""#), "second: {second}");
        assert!(!second.contains(r#""staticHosts""#), "second: {second}");
        assert_eq!(
            writer.output.matches(r#"<script type="importmap""#).count(),
            1,
            "import-map output: {}",
            writer.output
        );
    }

    #[test]
    fn streaming_checkpoint_style_catalog_keeps_deferred_css_without_an_import_map() {
        let writer = render_checkpoints_with_deferred_style(webui_protocol::CssStrategy::Style);
        let first = &writer.output[..writer.flushes[0]];
        let (_, payload) = first
            .split_once(r#"<script type="application/json" data-webui-boundary nonce="css-nonce">"#)
            .unwrap();
        let (payload, _) = payload.split_once("</script>").unwrap();
        let record: Value = serde_json::from_str(payload).unwrap();
        assert_eq!(
            record[3]["componentStyles"]["resources"]["comp-hidden"],
            test_json!({ "kind": "style", "css": ".hidden{display:block}" })
        );
        assert!(!writer.output.contains(r#"<script type="importmap""#));
    }

    #[test]
    fn streaming_flush_count_is_boundaries_plus_one() {
        for &count in &[1usize, 3, 10, 100] {
            let hosts: Vec<&str> = (0..count)
                .map(|index| if index % 2 == 0 { "comp-a" } else { "comp-b" })
                .collect();
            let protocol = disjoint_streaming_protocol(&hosts);
            let handler = WebUIHandler::with_plugin(|| {
                Box::new(crate::plugin::webui::WebUIHydrationPlugin::new())
            });
            let mut writer = FlushTestWriter::default();
            handler
                .render_streaming(
                    &protocol,
                    &test_json!({ "a_count": 1, "b_count": 2 }),
                    &RenderOptions::new("index.html", "/"),
                    &mut writer,
                )
                .unwrap();
            assert_eq!(
                writer.flushes.len(),
                count + 1,
                "expected boundaries + terminal flushes for {count} boundaries"
            );
        }
    }

    #[test]
    fn escape_script_close_in_place_handles_edge_cases() {
        for (input, expected) in [
            ("", ""),
            (r#"{"a":1,"b":"plain"}"#, r#"{"a":1,"b":"plain"}"#),
            (r#"{"a":"1 < 2 > 0"}"#, r#"{"a":"1 < 2 > 0"}"#),
            (r#"{"a":"</script>"}"#, r#"{"a":"<\/script>"}"#),
            (
                r#"{"a":"</script></style><//"}"#,
                r#"{"a":"<\/script><\/style><\//"}"#,
            ),
            (r#"{"a":"trailing <"}"#, r#"{"a":"trailing <"}"#),
        ] {
            let mut buf = b"prefix:".to_vec();
            let start = buf.len();
            buf.extend_from_slice(input.as_bytes());
            escape_script_close_in_place(&mut buf, start);
            assert_eq!(std::str::from_utf8(&buf[start..]).unwrap(), expected);
            assert_eq!(&buf[..start], b"prefix:");
        }
    }

    #[test]
    fn checkpoint_state_key_scratch_reuses_allocation_and_stays_local() {
        let mut fragments = HashMap::new();
        fragments.insert("comp-a".to_string(), FragmentList::default());
        fragments.insert("comp-b".to_string(), FragmentList::default());
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
        protocol.components.insert(
            "comp-a".to_string(),
            webui_protocol::ComponentData {
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec!["a".to_string(), "shared".to_string()],
                ..Default::default()
            },
        );
        protocol.components.insert(
            "comp-b".to_string(),
            webui_protocol::ComponentData {
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec!["b".to_string(), "shared".to_string()],
                ..Default::default()
            },
        );

        let protocol = Protocol::new(protocol);
        let component_index = protocol.component_index();
        let reachability = protocol.component_reachability();
        let mut scratch = Vec::with_capacity(INITIAL_KEY_CAPACITY);
        assert!(!collect_hydration_key_ids_into(
            protocol.protocol(),
            reachability,
            [component_index["comp-a"]],
            &mut scratch,
        ));
        let keys = scratch
            .iter()
            .filter_map(|id| reachability.hydration_key(*id))
            .collect::<Vec<_>>();
        assert_eq!(keys, ["a", "shared"]);
        let pointer = scratch.as_ptr();
        let capacity = scratch.capacity();

        assert!(!collect_hydration_key_ids_into(
            protocol.protocol(),
            reachability,
            [component_index["comp-b"]],
            &mut scratch,
        ));
        let keys = scratch
            .iter()
            .filter_map(|id| reachability.hydration_key(*id))
            .collect::<Vec<_>>();
        assert_eq!(keys, ["b", "shared"]);
        assert_eq!(scratch.as_ptr(), pointer);
        assert_eq!(scratch.capacity(), capacity);
    }

    #[test]
    fn render_options_with_mpa_navigation_emits_csp_nonced_speculation_rules_and_view_transition() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![
                    WebUIFragment::raw("<html><head>"),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body>"),
                    WebUIFragment {
                        fragment: Some(webui_protocol::web_ui_fragment::Fragment::Route(Box::new(
                            webui_protocol::WebUIFragmentRoute {
                                path: "/".into(),
                                fragment_id: "shell".into(),
                                exact: false,
                                children: vec![
                                    webui_protocol::WebUIFragmentRoute {
                                        path: "docs/:slug".into(),
                                        fragment_id: "doc-page".into(),
                                        exact: true,
                                        ..Default::default()
                                    },
                                    webui_protocol::WebUIFragmentRoute {
                                        path: "settings/save".into(),
                                        fragment_id: "save-page".into(),
                                        exact: true,
                                        invalidates: vec!["settings".into()],
                                        ..Default::default()
                                    },
                                ],
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw("</body></html>"),
                ],
            },
        );
        fragments.insert("shell".to_string(), FragmentList::default());
        fragments.insert("doc-page".to_string(), FragmentList::default());
        fragments.insert("save-page".to_string(), FragmentList::default());
        let protocol = WebUIProtocol::new(fragments);
        let mpa = MpaNavigationConfig::default();
        let nonce = std::process::id().to_string();
        let options = RenderOptions::new("index.html", "/docs/intro")
            .with_nonce(&nonce)
            .with_mpa_navigation(&mpa);
        let mut writer = TestWriter::new();
        handle(&protocol, &test_json!({}), &options, &mut writer).unwrap();
        let html = writer.get_content();
        let head_close = html.find("</head>").unwrap();
        let head = &html[..head_close];
        assert!(
            head.contains(&format!(
                r#"<script type="speculationrules" nonce="{nonce}">"#
            )),
            "head missing nonced speculationrules: {head}"
        );
        assert!(
            head.contains(r#""href_matches":["/docs/*"]"#),
            "head: {head}"
        );
        assert!(
            head.contains(r#""not":{"href_matches":["/settings/save"]}"#),
            "mutating route must be emitted as explicit negative href_matches: {head}"
        );
        assert!(
            head.contains(&format!(
                r#"<style nonce="{nonce}">@view-transition{{navigation:auto}}</style>"#
            )),
            "head missing nonced view-transition: {head}"
        );

        // Cached Protocol::render path emits the exact same nonced tags without re-walking.
        let indexed = Protocol::new(protocol);
        let handler = WebUIHandler::new();
        let mut cached_writer = TestWriter::new();
        handler
            .render(&indexed, &test_json!({}), &options, &mut cached_writer)
            .unwrap();
        assert_eq!(cached_writer.get_content(), html);

        // A protocol declaring only mutating routes must NOT fall back to allow-all "/*".
        let mut mutating_only = HashMap::new();
        mutating_only.insert(
            "index.html".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![
                    WebUIFragment::raw("<html><head>"),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body>"),
                    WebUIFragment {
                        fragment: Some(webui_protocol::web_ui_fragment::Fragment::Route(Box::new(
                            webui_protocol::WebUIFragmentRoute {
                                path: "/logout".into(),
                                fragment_id: "logout-page".into(),
                                exact: true,
                                ..Default::default()
                            },
                        ))),
                    },
                    WebUIFragment::raw("</body></html>"),
                ],
            },
        );
        mutating_only.insert("logout-page".to_string(), FragmentList::default());
        let mutating_proto = Protocol::new(WebUIProtocol::new(mutating_only));
        let mut mutating_writer = TestWriter::new();
        handler
            .render(
                &mutating_proto,
                &test_json!({}),
                &options,
                &mut mutating_writer,
            )
            .unwrap();
        let mutating_html = mutating_writer.get_content();
        assert!(
            !mutating_html.contains("speculationrules"),
            "empty safe-route set must not emit allow-all speculationrules: {mutating_html}"
        );
        assert!(
            mutating_html.contains("@view-transition{navigation:auto}"),
            "view-transition style still emits when enabled: {mutating_html}"
        );
    }
}
