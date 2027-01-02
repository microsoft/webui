// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Runtime-only Node.js native addon for the WebUI framework via napi-rs.
//!
//! Provides high-performance server-side rendering by compiling the Rust
//! WebUI handler directly into a `.node` native addon — no C ABI intermediary.
//!
//! The `Protocol` class decodes pre-compiled `WUP2` binary protocol data from
//! `webui build` once and provides buffered and streaming render methods.
//!
//! ## Usage (from Node.js)
//!
//! ```js
//! import fs from 'node:fs';
//!
//! // Load the native addon
//! const mod = { exports: {} };
//! process.dlopen(mod, './target/release/libwebui_node.dylib');
//! const { Protocol } = mod.exports;
//!
//! // Read pre-compiled protocol (from `webui build`)
//! const protocol = new Protocol(fs.readFileSync('./dist/protocol.bin'), 'webui');
//! const state = '{"name": "WebUI"}';
//!
//! // Stream rendered fragments
//! protocol.renderStream(state, 'index.html', '/', (chunk) => process.stdout.write(chunk));
//! ```

use std::cell::RefCell;
use std::ffi::c_char;
use std::ptr;
use std::sync::Arc;

use napi::bindgen_prelude::{
    AsyncTask, Buffer, Either, FromNapiValue, Function, ObjectFinalize, Reference, TypeName,
    ValidateNapiValue,
};
use napi::Error as NapiError;
use napi_derive::napi;
use serde_json::Value;
use webui_handler::plugin::fast_v2::FastV2HydrationPlugin;
use webui_handler::plugin::fast_v3::FastV3HydrationPlugin;
use webui_handler::plugin::webui::WebUIHydrationPlugin;
use webui_handler::{
    with_thread_local_tape, BoundaryDescriptor, BoundaryInstanceId, BoundaryKey, BoundaryMode,
    FlushWriter, HandlerError, OwnedJsonTape, PatchedStateObject,
    PreparedLocalePack as HandlerLocalePack, PreparedShardRoute as HandlerPreparedShardRoute,
    Protocol as HandlerProtocol, RenderCapacityHints, RenderOptions, ResponseWriter,
    SessionOptions, ShardPlanMode, StateSource, StreamStep as HandlerStreamStep,
    StreamingSession as HandlerStreamingSession, WebUIHandler, MAX_RETAINED_TAPE_BYTES,
};
use webui_protocol::WebUIProtocol;

mod locale;
pub use locale::{PrepareLocalePackTask, PreparedLocalePack};

const STREAM_CHUNK_SIZE: usize = 16 * 1024;
/// Distinct step tags in [`RenderCapacityHints`] isolating per-step streaming
/// buffer capacities (`start`, `resume0..63`, `advance0..63`) from full `render` (`0`).
const STREAM_STEP_TAG_START: u16 = 1;
const STREAM_STEP_TAG_RESUME_BASE: u16 = 0x100;
const STREAM_STEP_TAG_ADVANCE_BASE: u16 = 0x200;
const STREAM_STEP_ORDINAL_CAP: u16 = 63;
/// Initial capacity for the thread-local N-API UTF-8 string scratch buffer.
/// Sized for single-pass copying of small/medium JSON payloads without a length pre-scan.
const INITIAL_JSON_SCRATCH_CAP: usize = 4096;
/// Stack capacity for short UTF-8 arguments (`entry`, `requestPath`) crossing N-API.
const SMALL_UTF8_STACK_CAP: usize = 128;

/// Stack-backed short UTF-8 string extractor avoiding heap allocation on the
/// common `entry` and `requestPath` arguments of hot N-API render calls.
pub enum SmallUtf8Input {
    Stack {
        buf: [u8; SMALL_UTF8_STACK_CAP],
        len: usize,
    },
    Heap(String),
}

impl SmallUtf8Input {
    #[inline]
    fn as_str(&self) -> &str {
        match self {
            Self::Stack { buf, len } => {
                // SAFETY: `SmallUtf8Input::Stack` is only constructed from
                // `napi_get_value_string_utf8`, which initializes `buf[..*len]` with valid UTF-8.
                #[expect(
                    unsafe_code,
                    reason = "Stack buffer bytes were validated as UTF-8 by napi_get_value_string_utf8 at construction"
                )]
                unsafe {
                    std::str::from_utf8_unchecked(&buf[..*len])
                }
            }
            Self::Heap(text) => text.as_str(),
        }
    }

    #[cold]
    #[inline(never)]
    #[expect(
        unsafe_code,
        reason = "Fallback heap UTF-8 extraction requires String::from_napi_value"
    )]
    unsafe fn from_napi_heap(
        env: napi::sys::napi_env,
        napi_val: napi::sys::napi_value,
    ) -> napi::Result<Self> {
        // SAFETY: Fallback to standard heap String extraction for strings >= 124 UTF-8 bytes.
        let owned = unsafe { String::from_napi_value(env, napi_val) }?;
        Ok(Self::Heap(owned))
    }

    #[cfg(test)]
    fn from_test_str(text: &str) -> Self {
        if text.len().saturating_add(4) < SMALL_UTF8_STACK_CAP {
            let mut buf = [0u8; SMALL_UTF8_STACK_CAP];
            buf[..text.len()].copy_from_slice(text.as_bytes());
            Self::Stack {
                buf,
                len: text.len(),
            }
        } else {
            Self::Heap(text.to_owned())
        }
    }
}

impl TypeName for SmallUtf8Input {
    fn type_name() -> &'static str {
        "string"
    }

    fn value_type() -> napi::ValueType {
        napi::ValueType::String
    }
}

#[expect(
    unsafe_code,
    reason = "N-API string type validation requires napi_typeof"
)]
impl ValidateNapiValue for SmallUtf8Input {
    unsafe fn validate(
        env: napi::sys::napi_env,
        napi_val: napi::sys::napi_value,
    ) -> napi::Result<napi::sys::napi_value> {
        let mut value_type = 0;
        // SAFETY: `env` and `napi_val` are valid N-API handles supplied by the runtime.
        let status = unsafe { napi::sys::napi_typeof(env, napi_val, &mut value_type) };
        if status != napi::sys::Status::napi_ok {
            return Err(NapiError::new(
                napi::Status::from(status),
                "Failed to inspect string argument type",
            ));
        }
        if value_type != napi::sys::ValueType::napi_string {
            return Err(NapiError::new(
                napi::Status::StringExpected,
                "Expected a string",
            ));
        }
        Ok(ptr::null_mut())
    }
}

#[expect(
    unsafe_code,
    reason = "Single-pass stack UTF-8 extraction requires napi_get_value_string_utf8"
)]
impl FromNapiValue for SmallUtf8Input {
    unsafe fn from_napi_value(
        env: napi::sys::napi_env,
        napi_val: napi::sys::napi_value,
    ) -> napi::Result<Self> {
        let mut buf = [0u8; SMALL_UTF8_STACK_CAP];
        let mut written = 0usize;
        // SAFETY: `buf` has length `SMALL_UTF8_STACK_CAP` (> 5) and `napi_val` is validated as a JS string.
        let status = unsafe {
            napi::sys::napi_get_value_string_utf8(
                env,
                napi_val,
                buf.as_mut_ptr().cast::<c_char>(),
                SMALL_UTF8_STACK_CAP,
                &mut written,
            )
        };
        if status != napi::sys::Status::napi_ok {
            return Err(NapiError::new(
                napi::Status::from(status),
                "Failed to read string argument",
            ));
        }
        if written.saturating_add(4) < SMALL_UTF8_STACK_CAP {
            return Ok(Self::Stack { buf, len: written });
        }
        // SAFETY: `env` and `napi_val` are valid N-API string handles.
        unsafe { Self::from_napi_heap(env, napi_val) }
    }
}

thread_local! {
    static THREAD_JSON_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Re-entrancy-safe guard owning a reusable UTF-8 scratch buffer for JS strings
/// crossing N-API. Shrinks back to empty on drop if an outlier payload exceeded
/// [`MAX_RETAINED_TAPE_BYTES`].
pub struct ThreadJsonGuard {
    buf: String,
}

impl ThreadJsonGuard {
    fn take_buffer() -> Vec<u8> {
        THREAD_JSON_SCRATCH.with(|cell| {
            cell.try_borrow_mut()
                .map(|mut slot| std::mem::take(&mut *slot))
                .unwrap_or_default()
        })
    }

    fn as_bytes(&self) -> &[u8] {
        self.buf.as_bytes()
    }

    fn as_str(&self) -> &str {
        self.buf.as_str()
    }
}

impl Drop for ThreadJsonGuard {
    fn drop(&mut self) {
        let mut buf = std::mem::take(&mut self.buf).into_bytes();
        if buf.capacity() > MAX_RETAINED_TAPE_BYTES {
            return;
        }
        buf.clear();
        if buf.capacity() == 0 {
            return;
        }
        THREAD_JSON_SCRATCH.with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                if buf.capacity() > slot.capacity() {
                    *slot = buf;
                }
            }
        });
    }
}

/// Borrowed or scratch-backed UTF-8 JSON input across N-API.
///
/// Unlike `napi::bindgen_prelude::BufferSlice`, this extractor verifies that a
/// byte view is backed by an unshared `ArrayBuffer` (rejecting
/// `SharedArrayBuffer`) *before* constructing any Rust `&[u8]` slice.
/// JavaScript strings copy in a single N-API pass into a reusable thread-local
/// buffer once warmed, eliminating per-request length pre-scans and heap churn.
pub enum StateJsonInput<'env> {
    Owned(String),
    Scratch(ThreadJsonGuard),
    Borrowed(&'env [u8]),
}

/// Rust-owned UTF-8 JSON buffer safe to hold across re-entrant JS callbacks
/// without cloning an already-owned [`ThreadJsonGuard`] scratch buffer.
enum OwnedStateJson {
    Owned(String),
    Scratch(ThreadJsonGuard),
}

impl OwnedStateJson {
    fn as_str(&self) -> &str {
        match self {
            Self::Owned(text) => text.as_str(),
            Self::Scratch(guard) => guard.as_str(),
        }
    }
}

impl StateJsonInput<'_> {
    fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Owned(text) => text.as_bytes(),
            Self::Scratch(guard) => guard.as_bytes(),
            Self::Borrowed(bytes) => bytes,
        }
    }

    fn as_utf8_str(&self) -> napi::Result<&str> {
        match self {
            Self::Owned(text) => Ok(text.as_str()),
            Self::Scratch(guard) => Ok(guard.as_str()),
            Self::Borrowed(bytes) => std::str::from_utf8(bytes).map_err(invalid_utf8_error),
        }
    }

    fn into_owned_state_json(self) -> napi::Result<OwnedStateJson> {
        match self {
            Self::Owned(text) => Ok(OwnedStateJson::Owned(text)),
            Self::Scratch(guard) => Ok(OwnedStateJson::Scratch(guard)),
            Self::Borrowed(bytes) => std::str::from_utf8(bytes)
                .map(|text| OwnedStateJson::Owned(text.to_owned()))
                .map_err(invalid_utf8_error),
        }
    }
}

impl TypeName for StateJsonInput<'_> {
    fn type_name() -> &'static str {
        "string | Uint8Array"
    }

    fn value_type() -> napi::ValueType {
        napi::ValueType::Unknown
    }
}

#[expect(
    unsafe_code,
    reason = "N-API value inspection requires raw sys calls to reject SharedArrayBuffer before forming &[u8]"
)]
impl ValidateNapiValue for StateJsonInput<'_> {
    unsafe fn validate(
        env: napi::sys::napi_env,
        napi_val: napi::sys::napi_value,
    ) -> napi::Result<napi::sys::napi_value> {
        let mut value_type = 0;
        // SAFETY: `env` and `napi_val` are valid N-API handles supplied by the runtime.
        let status = unsafe { napi::sys::napi_typeof(env, napi_val, &mut value_type) };
        if status != napi::sys::Status::napi_ok {
            return Err(NapiError::new(
                napi::Status::from(status),
                "Failed to inspect state JSON argument type",
            ));
        }
        if value_type == napi::sys::ValueType::napi_string {
            return Ok(ptr::null_mut());
        }
        let mut is_typedarray = false;
        // SAFETY: `env` and `napi_val` are valid N-API handles.
        let status = unsafe { napi::sys::napi_is_typedarray(env, napi_val, &mut is_typedarray) };
        if status != napi::sys::Status::napi_ok {
            return Err(NapiError::new(
                napi::Status::from(status),
                "Failed to inspect state JSON typed array argument",
            ));
        }
        if !is_typedarray {
            return Err(NapiError::new(
                napi::Status::InvalidArg,
                "Expected a JSON string, Buffer, or Uint8Array",
            ));
        }
        Ok(ptr::null_mut())
    }
}

#[expect(
    unsafe_code,
    reason = "N-API value extraction checks napi_is_arraybuffer before constructing a borrowed byte slice"
)]
impl<'env> FromNapiValue for StateJsonInput<'env> {
    unsafe fn from_napi_value(
        env: napi::sys::napi_env,
        napi_val: napi::sys::napi_value,
    ) -> napi::Result<Self> {
        let mut value_type = 0;
        // SAFETY: `env` and `napi_val` are valid N-API handles supplied by the runtime.
        let status = unsafe { napi::sys::napi_typeof(env, napi_val, &mut value_type) };
        if status != napi::sys::Status::napi_ok {
            return Err(NapiError::new(
                napi::Status::from(status),
                "Failed to inspect state JSON argument type",
            ));
        }
        if value_type == napi::sys::ValueType::napi_string {
            // SAFETY: `napi_val` was just verified to be a JavaScript string.
            let guard = unsafe { read_napi_string_into_scratch(env, napi_val) }?;
            return Ok(Self::Scratch(guard));
        }

        let mut is_typedarray = false;
        // SAFETY: `env` and `napi_val` are valid N-API handles.
        let status = unsafe { napi::sys::napi_is_typedarray(env, napi_val, &mut is_typedarray) };
        if status != napi::sys::Status::napi_ok {
            return Err(NapiError::new(
                napi::Status::from(status),
                "Failed to inspect state JSON typed array argument",
            ));
        }
        if !is_typedarray {
            return Err(NapiError::new(
                napi::Status::InvalidArg,
                "Expected a JSON string, Buffer, or Uint8Array",
            ));
        }

        let mut typedarray_type = 0;
        let mut length = 0usize;
        let mut data = ptr::null_mut();
        let mut arraybuffer = ptr::null_mut();
        let mut byte_offset = 0usize;
        // SAFETY: `napi_val` was just confirmed to be a JS TypedArray (including Node Buffer).
        let status = unsafe {
            napi::sys::napi_get_typedarray_info(
                env,
                napi_val,
                &mut typedarray_type,
                &mut length,
                &mut data,
                &mut arraybuffer,
                &mut byte_offset,
            )
        };
        if status != napi::sys::Status::napi_ok {
            return Err(NapiError::new(
                napi::Status::from(status),
                "Failed to read TypedArray metadata",
            ));
        }
        if typedarray_type != napi::bindgen_prelude::TypedArrayType::Uint8 as i32 {
            return Err(NapiError::new(
                napi::Status::InvalidArg,
                "Expected a JSON string, Buffer, or Uint8Array",
            ));
        }

        let mut is_arraybuffer = false;
        // SAFETY: `arraybuffer` is the backing buffer returned by `napi_get_typedarray_info`.
        let status =
            unsafe { napi::sys::napi_is_arraybuffer(env, arraybuffer, &mut is_arraybuffer) };
        if status != napi::sys::Status::napi_ok {
            return Err(NapiError::new(
                napi::Status::from(status),
                "Failed to verify backing ArrayBuffer",
            ));
        }
        if !is_arraybuffer {
            return Err(NapiError::new(
                napi::Status::InvalidArg,
                "State JSON error: SharedArrayBuffer-backed buffers cannot be borrowed safely; copy into a non-shared Uint8Array or Buffer first",
            ));
        }

        if length == 0 {
            return Ok(Self::Borrowed(&[]));
        }
        if data.is_null() {
            return Err(NapiError::new(
                napi::Status::InvalidArg,
                "State JSON error: detached or null TypedArray buffer",
            ));
        }

        // SAFETY:
        // - `data` is non-null, byte-aligned, and adjusted by `byte_offset` per the N-API contract.
        // - `arraybuffer` was confirmed via `napi_is_arraybuffer` to be an unshared `ArrayBuffer`,
        //   so no other thread can mutate it while this synchronous JS-thread call executes.
        // - The slice lives only for `'env` (this synchronous N-API invocation), and `render_stream`
        //   copies into Rust-owned storage before invoking any JS callback.
        let bytes = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), length) };
        Ok(Self::Borrowed(bytes))
    }
}

fn with_parsed_tape<R>(
    state_json: &str,
    f: impl FnOnce(&webui_handler::JsonTape<'_>) -> napi::Result<R>,
) -> napi::Result<R> {
    with_thread_local_tape(state_json, f)
        .map_err(|error| NapiError::from_reason(format!("State JSON error: {error}")))?
}

/// Copy a JS string into the reusable thread-local scratch buffer in a single
/// N-API call when the warmed buffer has sufficient capacity (leaving >= 5 bytes
/// of headroom so multi-byte UTF-8 codepoints cannot truncate silently).
#[expect(
    unsafe_code,
    reason = "Single-pass napi_get_value_string_utf8 copy requires raw N-API sys call"
)]
unsafe fn read_napi_string_into_scratch(
    env: napi::sys::napi_env,
    napi_val: napi::sys::napi_value,
) -> napi::Result<ThreadJsonGuard> {
    let mut buf = ThreadJsonGuard::take_buffer();
    buf.clear();
    if buf.capacity() < INITIAL_JSON_SCRATCH_CAP {
        buf.reserve(INITIAL_JSON_SCRATCH_CAP);
    }
    let cap = buf.capacity();
    let mut written = 0usize;
    // SAFETY: `buf` has capacity `cap >= INITIAL_JSON_SCRATCH_CAP` (> 5) and
    // `napi_val` was verified to be a JS string. `napi_get_value_string_utf8`
    // writes at most `cap - 1` UTF-8 bytes plus a NUL byte.
    let status = unsafe {
        napi::sys::napi_get_value_string_utf8(
            env,
            napi_val,
            buf.as_mut_ptr().cast::<c_char>(),
            cap,
            &mut written,
        )
    };
    if status != napi::sys::Status::napi_ok {
        return Err(NapiError::new(
            napi::Status::from(status),
            "Failed to read state JSON string",
        ));
    }
    // A single UTF-8 scalar value is at most 4 bytes; requiring `written + 4 < cap`
    // (at least 5 bytes remaining including NUL) proves the entire JS string fit
    // without truncation on a codepoint boundary.
    if written.saturating_add(4) < cap {
        // SAFETY: `napi_get_value_string_utf8` initialized `buf[..written]` with valid UTF-8
        // per the N-API specification (replacing unpaired surrogates with U+FFFD).
        unsafe { buf.set_len(written) };
        let text = unsafe { String::from_utf8_unchecked(buf) };
        return Ok(ThreadJsonGuard { buf: text });
    }

    // Slow path: string exceeded current scratch capacity; query exact length and grow.
    let mut exact_len = 0usize;
    // SAFETY: Null buffer queries exact UTF-8 byte length per N-API spec.
    let status = unsafe {
        napi::sys::napi_get_value_string_utf8(env, napi_val, ptr::null_mut(), 0, &mut exact_len)
    };
    if status != napi::sys::Status::napi_ok {
        return Err(NapiError::new(
            napi::Status::from(status),
            "Failed to measure state JSON string length",
        ));
    }
    // Reserve `exact_len + 5` so the next request of the same size hits the single-pass fast path.
    let needed = exact_len.saturating_add(5);
    if buf.capacity() < needed {
        buf.reserve(needed - buf.len());
    }
    let mut actual = 0usize;
    // SAFETY: `buf` has capacity >= `exact_len + 5` (room for all bytes + NUL).
    let status = unsafe {
        napi::sys::napi_get_value_string_utf8(
            env,
            napi_val,
            buf.as_mut_ptr().cast::<c_char>(),
            buf.capacity(),
            &mut actual,
        )
    };
    if status != napi::sys::Status::napi_ok {
        return Err(NapiError::new(
            napi::Status::from(status),
            "Failed to copy state JSON string",
        ));
    }
    // SAFETY: `napi_get_value_string_utf8` initialized `buf[..actual]` with valid UTF-8
    // per the N-API specification.
    unsafe { buf.set_len(actual) };
    let text = unsafe { String::from_utf8_unchecked(buf) };
    Ok(ThreadJsonGuard { buf: text })
}

/// Inspect protocol bytes and return a JSON representation.
#[napi]
pub fn inspect(protocol_data: Buffer) -> napi::Result<String> {
    let protocol = WebUIProtocol::from_bytes(&protocol_data)
        .map_err(|_| NapiError::from_reason("Inspect error: protocol error"))?;
    protocol
        .to_json_pretty()
        .map_err(|e| NapiError::from_reason(format!("Inspect error: Serialization error: {e}")))
}

/// An immutable, process-local parsed JSON tape snapshot.
///
/// Created via `Protocol.prepareState()` and passed to `renderPrepared()`,
/// `StreamingSession.start()`, or `StreamingSession.resume()`. Exposed as a
/// nominal N-API class so N-API enforces type-tagged identity checks before
/// any Rust code accesses the underlying tape.
#[napi(custom_finalize)]
pub struct PreparedState {
    tape: Arc<OwnedJsonTape>,
    size_hint: i64,
}

impl PreparedState {
    fn from_json_input(state_json: StateJsonInput<'_>) -> napi::Result<Self> {
        let tape = parse_state_tape(state_json)?;
        webui_handler::aot_runtime::reject_state_pack(tape.root()).map_err(state_tape_error)?;
        let size_hint = i64::try_from(tape.heap_bytes()).unwrap_or(i64::MAX);
        Ok(Self { tape, size_hint })
    }
}

impl ObjectFinalize for PreparedState {
    fn finalize(self, env: napi::Env) -> napi::Result<()> {
        if self.size_hint > 0 {
            let _ = env.adjust_external_memory(-self.size_hint);
        }
        Ok(())
    }
}

/// A decoded protocol and its reusable deterministic indices.
///
/// Create this once when a Node server loads `protocol.bin`, then reuse it for
/// full renders, partial navigation, component loading, and token queries. The
/// selected hydration plugin is bound once at construction.
#[napi]
pub struct Protocol {
    inner: Arc<HandlerProtocol>,
    handler: Arc<WebUIHandler>,
    output_capacity_hints: Arc<RenderCapacityHints>,
}

#[napi]
impl Protocol {
    /// Decode a protocol and bind its render plugin for repeated rendering.
    #[napi(constructor)]
    pub fn new(protocol_data: Buffer, plugin: Option<String>) -> napi::Result<Self> {
        let inner = Arc::new(decode_protocol(&protocol_data)?);
        let handler = Arc::new(create_handler(plugin)?);
        Ok(Self {
            inner,
            handler,
            output_capacity_hints: Arc::new(RenderCapacityHints::new()),
        })
    }

    /// Decode a route-split protocol shell envelope (`shell.<32-hex>.bin`).
    #[napi(factory)]
    pub fn from_shell(shell_data: Buffer, plugin: Option<String>) -> napi::Result<Self> {
        let inner = Arc::new(
            HandlerProtocol::from_shell_bytes(&shell_data)
                .map_err(|e| NapiError::from_reason(format!("Protocol shell error: {e}")))?,
        );
        let handler = Arc::new(create_handler(plugin)?);
        Ok(Self {
            inner,
            handler,
            output_capacity_hints: Arc::new(RenderCapacityHints::new()),
        })
    }

    /// Whether this protocol was loaded from a route-split shell envelope.
    #[napi]
    pub fn is_sharded(&self) -> bool {
        self.inner.is_sharded()
    }

    /// Opaque content build identity (`"sha256:..."`).
    #[napi]
    pub fn build_id(&self) -> String {
        self.inner.build_id().to_string()
    }

    /// Verify 128-bit integrity digest (`mmh3-128`) + directory integrity and load
    /// one shard binary (`idempotent`). Detects accidental corruption and version
    /// skew within a shared trust boundary; authenticate untrusted transports externally.
    #[napi]
    pub fn load_shard(&self, shard_id: u32, shard_data: Buffer) -> napi::Result<()> {
        self.inner
            .load_shard(shard_id, &shard_data)
            .map_err(|e| NapiError::from_reason(e.to_string()))
    }

    /// Evict a resident non-shell shard, returning `true` if previously loaded.
    #[napi]
    pub fn evict_shard(&self, shard_id: u32) -> bool {
        self.inner.evict_shard(shard_id)
    }

    /// Currently resident non-shell shard IDs.
    #[napi]
    pub fn loaded_shards(&self) -> Vec<u32> {
        self.inner.loaded_shards()
    }

    /// Configure an optional automatic LRU cap on resident non-shell shards.
    #[napi]
    pub fn set_max_loaded_shards(&self, cap: Option<u32>) {
        self.inner.set_max_loaded_shards(cap.map(|c| c as usize));
    }

    /// Prepare a route in one call: matches the route, atomically reserves its
    /// required shard set, and returns a reusable `PreparedShardRoute` handle.
    #[napi]
    pub fn prepare_shard_route(
        &self,
        entry: String,
        request_path: String,
        mode: Option<String>,
    ) -> napi::Result<PreparedShardRoute> {
        let plan_mode = match mode.as_deref() {
            None | Some("buffered") => ShardPlanMode::Buffered,
            Some("streaming") => ShardPlanMode::Streaming,
            Some(other) => {
                return Err(NapiError::from_reason(format!(
                    "Unknown shard plan mode '{other}'; expected 'buffered' or 'streaming'"
                )));
            }
        };
        let route = self
            .inner
            .prepare_shard_route(&entry, &request_path, plan_mode)
            .map_err(|e| NapiError::from_reason(e.to_string()))?;
        Ok(PreparedShardRoute {
            inner: Some(route),
            handler: Arc::clone(&self.handler),
            entry,
            request_path,
        })
    }

    /// Render from an existing JSON string or zero-copy UTF-8 Buffer/Uint8Array into a UTF-8 Node.js buffer.
    #[napi]
    pub fn render(
        &self,
        state_json: StateJsonInput<'_>,
        entry: SmallUtf8Input,
        request_path: SmallUtf8Input,
        options: Option<JsRenderExtraOptions>,
    ) -> napi::Result<Buffer> {
        let state_str = state_json.as_utf8_str()?;
        let render_opts =
            build_render_options(entry.as_str(), request_path.as_str(), options.as_ref());
        with_parsed_tape(state_str, |tape| self.render_buffer(tape, &render_opts))
    }

    /// Parse and retain an immutable, process-local flat JSON tape snapshot.
    ///
    /// The returned handle owns the compact tape until garbage-collected and
    /// reports its external memory footprint to V8.
    #[napi]
    pub fn prepare_state(
        &self,
        env: napi::Env,
        state_json: StateJsonInput<'_>,
    ) -> napi::Result<PreparedState> {
        let prepared = PreparedState::from_json_input(state_json)?;
        if prepared.size_hint > 0 {
            let _ = env.adjust_external_memory(prepared.size_hint);
        }
        Ok(prepared)
    }

    /// Prepare the compiled server pack once, independent of mutable request state.
    #[napi]
    pub fn prepare_locale_pack(
        &self,
        env: napi::Env,
        server_json: StateJsonInput<'_>,
    ) -> napi::Result<PreparedLocalePack> {
        let pack = self
            .inner
            .prepare_locale_pack(server_json.as_utf8_str()?)
            .map_err(|error| NapiError::from_reason(error.to_string()))?;
        PreparedLocalePack::new(env, pack)
    }

    /// Snapshot UTF-8 input now and prepare a large locale on a Node worker.
    #[napi]
    pub fn prepare_locale_pack_async(
        &self,
        server_json: StateJsonInput<'_>,
    ) -> AsyncTask<PrepareLocalePackTask> {
        AsyncTask::new(PrepareLocalePackTask {
            protocol: Arc::clone(&self.inner),
            bytes: server_json.as_bytes().to_vec(),
        })
    }

    /// Render an immutable state snapshot prepared by this process.
    #[napi]
    pub fn render_prepared(
        &self,
        state: &PreparedState,
        entry: SmallUtf8Input,
        request_path: SmallUtf8Input,
        options: Option<JsRenderExtraOptions>,
    ) -> napi::Result<Buffer> {
        let render_opts =
            build_render_options(entry.as_str(), request_path.as_str(), options.as_ref());
        let tape = state.tape.as_tape();
        self.render_buffer(&tape, &render_opts)
    }

    /// Render a prepared state snapshot overlaid with a small per-request JSON patch.
    #[napi]
    pub fn render_prepared_with_patch(
        &self,
        state: &PreparedState,
        patch_json: StateJsonInput<'_>,
        entry: SmallUtf8Input,
        request_path: SmallUtf8Input,
    ) -> napi::Result<Buffer> {
        let render_opts = build_render_options(entry.as_str(), request_path.as_str(), None);
        self.render_patched_impl(state, patch_json, &render_opts)
    }

    /// Render a prepared state snapshot with patch and extra render options.
    #[napi]
    pub fn render_prepared_with_patch_ext(
        &self,
        state: &PreparedState,
        patch_json: StateJsonInput<'_>,
        entry: SmallUtf8Input,
        options: JsRenderExtraOptions,
    ) -> napi::Result<Buffer> {
        let req_path = options.request_path.as_deref().unwrap_or("/");
        let render_opts = build_render_options(entry.as_str(), req_path, Some(&options));
        self.render_patched_impl(state, patch_json, &render_opts)
    }

    fn render_patched_impl(
        &self,
        state: &PreparedState,
        patch_json: StateJsonInput<'_>,
        render_opts: &RenderOptions<'_>,
    ) -> napi::Result<Buffer> {
        let patch_str = patch_json.as_utf8_str()?;
        let base_tape = state.tape.as_tape();
        let base_obj = base_tape.root().as_object().ok_or_else(|| {
            NapiError::new(
                napi::Status::InvalidArg,
                "State JSON error: PreparedState root must be a JSON object to apply a patch",
            )
        })?;
        with_parsed_tape(patch_str, |patch_tape| {
            let patch_obj = patch_tape.root().as_object().ok_or_else(|| {
                NapiError::new(
                    napi::Status::InvalidArg,
                    "State JSON error: patch must be a JSON object",
                )
            })?;
            if patch_obj.is_empty() {
                return self.render_buffer(&base_tape, render_opts);
            }
            let patched = PatchedStateObject::new(base_obj, patch_obj);
            self.render_buffer(&patched, render_opts)
        })
    }

    /// Stream an existing JSON string or UTF-8 Buffer/Uint8Array in bounded chunks.
    #[napi]
    pub fn render_stream(
        &self,
        state_json: StateJsonInput<'_>,
        entry: SmallUtf8Input,
        request_path: SmallUtf8Input,
        on_chunk: Function<String>,
    ) -> napi::Result<()> {
        let owned_json = state_json.into_owned_state_json()?;
        let render_opts = build_render_options(entry.as_str(), request_path.as_str(), None);
        with_parsed_tape(owned_json.as_str(), |tape| {
            render_to_callback(&self.handler, &self.inner, tape, &render_opts, &on_chunk)
        })
    }

    /// Stream an existing JSON string or UTF-8 Buffer/Uint8Array with extra render options.
    #[napi]
    pub fn render_stream_ext(
        &self,
        state_json: StateJsonInput<'_>,
        entry: SmallUtf8Input,
        on_chunk: Function<String>,
        options: JsRenderExtraOptions,
    ) -> napi::Result<()> {
        let owned_json = state_json.into_owned_state_json()?;
        let req_path = options.request_path.as_deref().unwrap_or("/");
        let render_opts = build_render_options(entry.as_str(), req_path, Some(&options));
        with_parsed_tape(owned_json.as_str(), |tape| {
            render_to_callback(&self.handler, &self.inner, tape, &render_opts, &on_chunk)
        })
    }

    /// Render a progressive boundary-streaming HTML response in one synchronous
    /// call without cloning state, invoking `on_chunk` with UTF-8 `Buffer` chunks
    /// at every semantic boundary flush.
    #[napi]
    pub fn render_streaming(
        &self,
        state_json: StateJsonInput<'_>,
        entry: SmallUtf8Input,
        on_chunk: Function<Buffer>,
        options: Option<JsRenderExtraOptions>,
    ) -> napi::Result<()> {
        let owned_json = state_json.into_owned_state_json()?;
        let req_path = options
            .as_ref()
            .and_then(|o| o.request_path.as_deref())
            .unwrap_or("/");
        let render_opts = build_render_options(entry.as_str(), req_path, options.as_ref());
        with_parsed_tape(owned_json.as_str(), |tape| {
            render_streaming_to_callback(&self.handler, &self.inner, tape, &render_opts, &on_chunk)
        })
    }

    /// Produce a complete partial-navigation response.
    #[napi]
    pub fn render_partial(
        &self,
        state_json: StateJsonInput<'_>,
        entry_id: SmallUtf8Input,
        request_path: SmallUtf8Input,
        inventory_hex: SmallUtf8Input,
    ) -> napi::Result<String> {
        let state_str = state_json.as_utf8_str()?;
        self.inner
            .render_partial_json(
                state_str,
                entry_id.as_str(),
                request_path.as_str(),
                inventory_hex.as_str(),
            )
            .map_err(|e| NapiError::from_reason(format!("render_partial failed: {e}")))
    }

    /// Select localized lazy resources without adding the locale to projected state.
    #[napi]
    pub fn render_partial_with_locale(
        &self,
        state_json: StateJsonInput<'_>,
        entry_id: SmallUtf8Input,
        request_path: SmallUtf8Input,
        options: JsRenderExtraOptions,
    ) -> napi::Result<String> {
        let opts = build_render_options(entry_id.as_str(), request_path.as_str(), Some(&options));
        self.inner
            .render_partial_json_with_options(state_json.as_utf8_str()?, &opts)
            .map_err(|e| NapiError::from_reason(format!("render_partial failed: {e}")))
    }

    /// Return CSS token names in build order.
    #[napi]
    pub fn tokens(&self) -> Vec<String> {
        self.inner.tokens().to_vec()
    }

    /// Open a host-driven progressive response for a streaming entry.
    ///
    /// Unlike `renderStream`, which pushes every chunk during one synchronous
    /// call, the returned session hands each chunk back so the Node server
    /// owns the socket, the write order, and backpressure.
    #[napi]
    pub fn stream_response(
        &self,
        entry: String,
        request_path: String,
        options: Option<JsStreamOptions>,
    ) -> napi::Result<StreamingSession> {
        let options = options.unwrap_or_default();
        let mut session_options = SessionOptions::new(entry, request_path);
        session_options.nonce = options.nonce;
        session_options.head_inject = options.head_inject;
        session_options.body_inject = options.body_inject;
        session_options.inventory = options.inventory;
        session_options.style_inventory = options.style_inventory;
        session_options.locale_pack = options
            .locale_pack
            .as_ref()
            .map(|locale| locale.pack.clone());
        let inner = HandlerStreamingSession::new(
            Arc::clone(&self.handler),
            Arc::clone(&self.inner),
            session_options,
        )
        .map_err(streaming_error)?;
        Ok(StreamingSession {
            inner,
            _locale: options.locale_pack,
            capacity_hints: Arc::clone(&self.output_capacity_hints),
            resume_ordinal: 0,
            advance_ordinal: 0,
        })
    }
}

/// Prepared, reservation-holding shard route handle for Node.js hosts.
///
/// Call `free()` / `release()` (or `using` via `Symbol.dispose`) in a `finally`
/// block to release shard reservations deterministically instead of waiting for V8 GC.
#[napi]
pub struct PreparedShardRoute {
    inner: Option<HandlerPreparedShardRoute>,
    handler: Arc<WebUIHandler>,
    entry: String,
    request_path: String,
}

impl PreparedShardRoute {
    fn inner(&self) -> napi::Result<&HandlerPreparedShardRoute> {
        self.inner
            .as_ref()
            .ok_or_else(|| NapiError::from_reason("PreparedShardRoute has already been released"))
    }

    fn inner_mut(&mut self) -> napi::Result<&mut HandlerPreparedShardRoute> {
        self.inner
            .as_mut()
            .ok_or_else(|| NapiError::from_reason("PreparedShardRoute has already been released"))
    }
}

#[napi]
impl PreparedShardRoute {
    /// Required non-shell shard IDs in topological dependency order.
    #[napi]
    pub fn required_shard_ids(&self) -> napi::Result<Vec<u32>> {
        Ok(self.inner()?.required_shard_ids().to_vec())
    }

    /// Non-shell shard IDs not yet resident when prepared/refreshed.
    #[napi]
    pub fn missing_shard_ids(&self) -> napi::Result<Vec<u32>> {
        Ok(self.inner()?.missing_shard_ids().to_vec())
    }

    /// Whether every required shard is resident and ready to render.
    #[napi]
    pub fn is_ready(&self) -> napi::Result<bool> {
        Ok(self.inner()?.is_ready())
    }

    /// Re-check residency after `protocol.loadShard(...)`, without rematching.
    #[napi]
    pub fn refresh(&mut self) -> napi::Result<bool> {
        self.inner_mut()?
            .refresh()
            .map_err(|e| NapiError::from_reason(e.to_string()))
    }

    /// Render full HTML into a UTF-8 Node.js `Buffer` using the pinned view.
    #[napi]
    pub fn render(
        &self,
        state_json: StateJsonInput<'_>,
        options: Option<JsRenderExtraOptions>,
    ) -> napi::Result<Buffer> {
        let inner = self.inner()?;
        let state_str = state_json.as_utf8_str()?;
        let render_opts = build_render_options(&self.entry, &self.request_path, options.as_ref());
        with_parsed_tape(state_str, |tape| {
            let mut writer = BufferedWriter::with_capacity(4096);
            inner
                .render_with(&self.handler, tape, &render_opts, &mut writer)
                .map_err(|e| NapiError::from_reason(format!("Render error: {e}")))?;
            Ok(Buffer::from(writer.output))
        })
    }

    /// Produce a partial-navigation JSON response using the pinned view.
    #[napi]
    pub fn render_partial(
        &self,
        state_json: StateJsonInput<'_>,
        style_inventory: SmallUtf8Input,
        locale_pack: Option<&PreparedLocalePack>,
    ) -> napi::Result<String> {
        let inner = self.inner()?;
        let state_str = state_json.as_utf8_str()?;
        let mut options = RenderOptions::new(&self.entry, &self.request_path)
            .with_style_inventory(style_inventory.as_str());
        options.locale_pack = locale_pack.map(|locale| &locale.pack);
        inner
            .render_partial_json_with_options(state_str, &options)
            .map_err(|e| NapiError::from_reason(format!("render_partial failed: {e}")))
    }

    /// Deterministically release this route's shard reservations and pinned `Protocol` handle.
    #[napi]
    pub fn release(&mut self) {
        self.inner.take();
    }

    /// Alias for [`Self::release`] matching the WASM `PreparedShardRoute.free()` API.
    #[napi]
    pub fn free(&mut self) {
        self.inner.take();
    }
}

fn build_render_options<'a>(
    entry: &'a str,
    request_path: &'a str,
    extra: Option<&'a JsRenderExtraOptions>,
) -> RenderOptions<'a> {
    let mut opts = RenderOptions::new(entry, request_path);
    if let Some(extra) = extra {
        opts.locale_pack = extra.locale_pack.as_ref().map(|locale| &locale.pack);
        if let Some(nonce) = extra.nonce.as_deref() {
            opts = opts.with_nonce(nonce);
        }
        if let Some(head) = extra.head_inject.as_deref() {
            opts = opts.with_head_inject(head);
        }
        if let Some(body) = extra.body_inject.as_deref() {
            opts = opts.with_body_inject(body);
        }
        if let Some(inv) = extra.inventory.as_deref() {
            opts = opts.with_inventory(inv);
        }
        if let Some(sinv) = extra.style_inventory.as_deref() {
            opts = opts.with_style_inventory(sinv);
        }
    }
    opts
}

/// Optional per-render settings for buffered HTML rendering.
#[napi(object, object_to_js = false)]
#[derive(Default)]
pub struct JsRenderExtraOptions {
    /// Request URL path when not passed positionally (defaults to `"/"`).
    pub request_path: Option<String>,
    /// CSP nonce applied to generated scripts, styles, and preload hints.
    pub nonce: Option<String>,
    /// Trusted HTML injected at the structural `head_end` boundary.
    pub head_inject: Option<String>,
    /// Trusted HTML injected at the structural `body_end` boundary.
    pub body_inject: Option<String>,
    /// Client template inventory (`"<buildId>:<hex>"` or raw `"<hex>"`).
    pub inventory: Option<String>,
    /// Client style-resource inventory (`"<buildId>:<hex>"` or raw `"<hex>"`).
    pub style_inventory: Option<String>,
    /// Immutable server locale selected for this document.
    pub locale_pack: Option<Reference<PreparedLocalePack>>,
}

impl Protocol {
    fn render_buffer(
        &self,
        state: &dyn StateSource,
        options: &RenderOptions<'_>,
    ) -> napi::Result<Buffer> {
        let capacity = self
            .output_capacity_hints
            .load(options.entry_id, options.request_path);
        let mut html = render_to_bytes(&self.handler, &self.inner, state, options, capacity)?;
        self.output_capacity_hints
            .store(options.entry_id, options.request_path, html.len());
        // Bound a stale same-route hint without reallocating normally sized output.
        if html.capacity() > html.len().saturating_mul(2) {
            html.shrink_to_fit();
        }
        // napi-rs can expose the existing Vec as an external Buffer on Node.
        Ok(Buffer::from(html))
    }
}

/// Optional per-response streaming settings.
#[napi(object, object_to_js = false)]
#[derive(Default)]
pub struct JsStreamOptions {
    /// CSP nonce applied to generated inline `<script>` tags.
    pub nonce: Option<String>,
    /// HTML injected at the structural `head_end` boundary.
    pub head_inject: Option<String>,
    /// HTML injected at the structural `body_end` boundary.
    pub body_inject: Option<String>,
    /// Client template inventory (`"<buildId>:<hex>"` or raw `"<hex>"`).
    pub inventory: Option<String>,
    /// Client style-resource inventory (`"<buildId>:<hex>"` or raw `"<hex>"`).
    pub style_inventory: Option<String>,
    /// Immutable server locale selected for the entire response.
    pub locale_pack: Option<Reference<PreparedLocalePack>>,
}

/// A progressive HTML response driven one semantic step at a time from Node.
///
/// `start()`, `resume()`, and `advance()` return bytes, completion state, and
/// the next runtime boundary occurrence (if any). Boundary keys retain their
/// authored JSON type: strings are JavaScript strings and finite numbers are
/// JavaScript numbers.
///
/// ```js
/// const session = protocol.streamResponse('index.html', '/');
/// let step = session.start(JSON.stringify(shellState));
/// res.write(step.bytes);
/// while (!step.done) {
///   const { instanceId, name, key } = step.boundary;
///   const state = await loadBoundary(name, key);
///   step = session.resume(instanceId, JSON.stringify(state), 'updatable');
///   res.write(step.bytes);
///   step = session.advance();
///   res.write(step.bytes);
/// }
/// ```
#[napi]
pub struct StreamingSession {
    inner: HandlerStreamingSession,
    // Keep the external-memory charge alive after host cache eviction.
    _locale: Option<Reference<PreparedLocalePack>>,
    capacity_hints: Arc<RenderCapacityHints>,
    resume_ordinal: u16,
    advance_ordinal: u16,
}

impl StreamingSession {
    #[inline]
    fn prime_step_hint(&mut self, tag: u16) {
        let (entry, request_path) = self.inner.route_keys();
        let hint = self.capacity_hints.load_step(entry, request_path, tag);
        self.inner.set_next_capacity_hint(hint);
    }

    #[inline]
    fn store_step_hint(&self, tag: u16, len: usize) {
        if len > 0 {
            let (entry, request_path) = self.inner.route_keys();
            self.capacity_hints
                .store_step(entry, request_path, tag, len);
        }
    }
}

/// Runtime boundary occurrence returned by a streaming step.
#[napi(object)]
pub struct JsBoundaryDescriptor {
    /// Gapless response-local occurrence ID passed to `resume()` and `update()`.
    pub instance_id: u32,
    /// Stable compiler declaration ID.
    pub declaration_id: u32,
    /// Entry or component template that owns this declaration.
    pub owner: String,
    /// Free-form authored boundary name.
    pub name: String,
    /// Evaluated boundary key, preserving string-versus-number identity.
    pub key: Option<Either<String, f64>>,
    /// True when this occurrence sits in Document Light DOM and can be deferred
    /// out of order via `advance()` and resolved later via `resume()` / `resumeCurrent()`.
    pub deferrable: bool,
}

/// Bytes and continuation state returned by one streaming session step.
#[napi(object)]
pub struct JsStreamStep {
    /// Complete bytes produced by this semantic step.
    pub bytes: Buffer,
    /// Whether the terminal record was emitted.
    pub done: bool,
    /// Next runtime boundary occurrence waiting for `resume()`.
    pub boundary: Option<JsBoundaryDescriptor>,
}

#[napi]
impl StreamingSession {
    /// Render until the first runtime boundary occurrence or terminal.
    #[napi]
    pub fn start(
        &mut self,
        state: Either<&PreparedState, StateJsonInput<'_>>,
    ) -> napi::Result<JsStreamStep> {
        let tape = match state {
            Either::A(prepared) => Arc::clone(&prepared.tape),
            Either::B(json_input) => parse_state_tape(json_input)?,
        };
        self.prime_step_hint(STREAM_STEP_TAG_START);
        let step = self.inner.start_tape(tape).map_err(streaming_error)?;
        self.store_step_hint(STREAM_STEP_TAG_START, step.bytes.len());
        stream_step(step).map_err(streaming_error)
    }

    /// Commit the pending occurrence through its checkpoint, then stop.
    ///
    /// `mode` is `"final"` (default) or `"updatable"`. Only updatable
    /// boundaries accept later `update()` calls.
    #[napi]
    pub fn resume(
        &mut self,
        instance_id: u32,
        state: Either<&PreparedState, StateJsonInput<'_>>,
        mode: Option<SmallUtf8Input>,
    ) -> napi::Result<JsStreamStep> {
        let mode = parse_boundary_mode(mode.as_ref().map(SmallUtf8Input::as_str))?;
        let id = BoundaryInstanceId::from_raw(instance_id);
        let tag = STREAM_STEP_TAG_RESUME_BASE + self.resume_ordinal.min(STREAM_STEP_ORDINAL_CAP);
        let step = match state {
            Either::A(prepared) => {
                self.prime_step_hint(tag);
                self.inner
                    .resume_tape(id, Arc::clone(&prepared.tape), mode)
                    .map_err(streaming_error)?
            }
            Either::B(json_input) => {
                let raw_bytes = json_input.as_bytes();
                if raw_bytes == b"{}" && self.inner.has_object_state() {
                    self.prime_step_hint(tag);
                    self.inner
                        .resume_current(id, mode)
                        .map_err(streaming_error)?
                } else if let Some(base) = self.inner.retained_base_tape() {
                    if base.raw_json().as_bytes() == raw_bytes {
                        let base = Arc::clone(base);
                        self.prime_step_hint(tag);
                        self.inner
                            .resume_tape(id, base, mode)
                            .map_err(streaming_error)?
                    } else {
                        let text = json_input.as_utf8_str()?;
                        with_thread_local_tape(text, |tape| {
                            self.prime_step_hint(tag);
                            self.inner.resume_borrowed_tape(id, *tape, mode)
                        })
                        .map_err(state_tape_error)?
                        .map_err(streaming_error)?
                    }
                } else {
                    let text = json_input.as_utf8_str()?;
                    with_thread_local_tape(text, |tape| {
                        self.prime_step_hint(tag);
                        self.inner.resume_borrowed_tape(id, *tape, mode)
                    })
                    .map_err(state_tape_error)?
                    .map_err(streaming_error)?
                }
            }
        };
        self.resume_ordinal = self.resume_ordinal.saturating_add(1);
        self.store_step_hint(tag, step.bytes.len());
        stream_step(step).map_err(streaming_error)
    }

    /// Commit the pending or deferred occurrence against the session's retained state.
    ///
    /// Preserves the checkpoint flush while skipping state re-parsing and
    /// overlay diffing when no data changed since the preceding step.
    #[napi]
    pub fn resume_current(
        &mut self,
        instance_id: u32,
        mode: Option<SmallUtf8Input>,
    ) -> napi::Result<JsStreamStep> {
        let mode = parse_boundary_mode(mode.as_ref().map(SmallUtf8Input::as_str))?;
        let tag = STREAM_STEP_TAG_RESUME_BASE + self.resume_ordinal.min(STREAM_STEP_ORDINAL_CAP);
        self.prime_step_hint(tag);
        let step = self
            .inner
            .resume_current(BoundaryInstanceId::from_raw(instance_id), mode)
            .map_err(streaming_error)?;
        self.resume_ordinal = self.resume_ordinal.saturating_add(1);
        self.store_step_hint(tag, step.bytes.len());
        stream_step(step).map_err(streaming_error)
    }

    /// Advance past a committed boundary, defer a pending boundary out of order,
    /// or emit the terminal record once all deferred boundaries have resumed.
    #[napi]
    pub fn advance(&mut self) -> napi::Result<JsStreamStep> {
        let tag = STREAM_STEP_TAG_ADVANCE_BASE + self.advance_ordinal.min(STREAM_STEP_ORDINAL_CAP);
        self.prime_step_hint(tag);
        let step = self.inner.advance().map_err(streaming_error)?;
        self.advance_ordinal = self.advance_ordinal.saturating_add(1);
        self.store_step_hint(tag, step.bytes.len());
        stream_step(step).map_err(streaming_error)
    }

    /// Number of deferred boundary occurrences still awaiting `resume()` / `resumeCurrent()`.
    #[napi]
    pub fn deferred_count(&self) -> u32 {
        u32::try_from(self.inner.deferred_count()).unwrap_or(u32::MAX)
    }

    /// Push a projected state patch to a committed updatable boundary.
    #[napi]
    pub fn update(
        &mut self,
        instance_id: u32,
        patch_json: StateJsonInput<'_>,
    ) -> napi::Result<Buffer> {
        let patch = parse_state_json(patch_json.as_utf8_str()?)?;
        self.inner
            .update(BoundaryInstanceId::from_raw(instance_id), &patch)
            .map(into_bounded_buffer)
            .map_err(streaming_error)
    }
}

fn into_bounded_buffer(mut bytes: Vec<u8>) -> Buffer {
    if bytes.capacity() > bytes.len().saturating_mul(2) && bytes.capacity() > 256 {
        bytes.shrink_to_fit();
    }
    Buffer::from(bytes)
}

fn stream_step(step: HandlerStreamStep) -> webui_handler::Result<JsStreamStep> {
    Ok(JsStreamStep {
        bytes: into_bounded_buffer(step.bytes),
        done: step.done,
        boundary: step.boundary.map(boundary_descriptor).transpose()?,
    })
}

fn boundary_descriptor(
    boundary: BoundaryDescriptor,
) -> webui_handler::Result<JsBoundaryDescriptor> {
    Ok(JsBoundaryDescriptor {
        instance_id: boundary.instance_id.raw(),
        declaration_id: boundary.declaration_id,
        owner: boundary.owner.to_string(),
        name: boundary.name.to_string(),
        key: boundary.key.map(boundary_key).transpose()?,
        deferrable: boundary.deferrable,
    })
}

fn boundary_key(key: BoundaryKey) -> webui_handler::Result<Either<String, f64>> {
    match key {
        BoundaryKey::String(value) => Ok(Either::A(value)),
        BoundaryKey::Number(value) => value.as_f64().map(Either::B).ok_or_else(|| {
            HandlerError::Invariant(
                "boundary key cannot be represented as a JavaScript number".into(),
            )
        }),
    }
}

fn parse_boundary_mode(mode: Option<&str>) -> napi::Result<BoundaryMode> {
    match mode {
        None | Some("final") => Ok(BoundaryMode::Final),
        Some("updatable") => Ok(BoundaryMode::Updatable),
        Some(other) => Err(NapiError::from_reason(format!(
            "unknown boundary mode '{other}'; expected 'final' or 'updatable'"
        ))),
    }
}

fn streaming_error(error: HandlerError) -> NapiError {
    NapiError::from_reason(error.to_string())
}

fn decode_protocol(protocol_data: &[u8]) -> napi::Result<HandlerProtocol> {
    HandlerProtocol::from_bytes(protocol_data)
        .map_err(|e| NapiError::from_reason(format!("Protocol decode error: {e}")))
}

fn parse_state_json(state_json: &str) -> napi::Result<Value> {
    serde_json::from_str(state_json)
        .map_err(|e| NapiError::from_reason(format!("State JSON error: {e}")))
}

#[cold]
#[inline(never)]
fn invalid_utf8_error(error: std::str::Utf8Error) -> NapiError {
    NapiError::from_reason(format!("State JSON error: invalid UTF-8: {error}"))
}

#[cold]
#[inline(never)]
fn state_tape_error(error: impl std::fmt::Display) -> NapiError {
    NapiError::from_reason(format!("State JSON error: {error}"))
}

fn parse_state_tape(state_json: StateJsonInput<'_>) -> napi::Result<Arc<OwnedJsonTape>> {
    let tape = match state_json {
        StateJsonInput::Owned(text) => OwnedJsonTape::from_string(text),
        StateJsonInput::Scratch(guard) => OwnedJsonTape::parse_str(guard.as_str()),
        StateJsonInput::Borrowed(bytes) => {
            let text = std::str::from_utf8(bytes).map_err(invalid_utf8_error)?;
            OwnedJsonTape::parse_str(text)
        }
    }
    .map_err(state_tape_error)?;
    Ok(Arc::new(tape))
}

fn create_handler(plugin: Option<String>) -> napi::Result<WebUIHandler> {
    // The handler exposes plugin factories, not the compiler's Plugin enum.
    // Keep this compatibility adapter aligned with the compiler via dev-only tests.
    Ok(match plugin.as_deref() {
        Some("fast" | "fast-v2") => {
            WebUIHandler::with_plugin(|| Box::new(FastV2HydrationPlugin::new()))
        }
        Some("fast-v3") => WebUIHandler::with_plugin(|| Box::new(FastV3HydrationPlugin::new())),
        Some("webui") => WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new())),
        None => WebUIHandler::new(),
        Some(other) => return Err(unknown_plugin(other)),
    })
}

#[cold]
#[inline(never)]
fn unknown_plugin(plugin: &str) -> NapiError {
    NapiError::from_reason(format!(
        "Unknown plugin: {plugin}. Use \"webui\", \"fast-v3\", \"fast-v2\", or \"fast\"."
    ))
}

webui_handler::define_bytes_response_writer!(BufferedWriter, output);

fn render_to_bytes(
    handler: &WebUIHandler,
    protocol: &HandlerProtocol,
    state: &dyn StateSource,
    options: &RenderOptions<'_>,
    capacity: usize,
) -> napi::Result<Vec<u8>> {
    let mut writer = BufferedWriter::with_capacity(capacity);
    handler
        .render(protocol, state, options, &mut writer)
        .map_err(|e| NapiError::from_reason(format!("Render error: {e}")))?;
    Ok(writer.output)
}

/// A writer that batches rendered fragments before crossing into JavaScript.
struct CallbackWriter<F> {
    callback: F,
    buffer: String,
    error: Option<NapiError>,
}

impl<F> CallbackWriter<F>
where
    F: FnMut(String) -> napi::Result<()>,
{
    fn new(callback: F) -> Self {
        Self {
            callback,
            buffer: String::with_capacity(STREAM_CHUNK_SIZE),
            error: None,
        }
    }

    fn flush(&mut self) -> webui_handler::Result<()> {
        if self.error.is_some() {
            return Err(callback_writer_error());
        }
        if self.buffer.is_empty() {
            return Ok(());
        }

        let chunk = std::mem::replace(&mut self.buffer, String::with_capacity(STREAM_CHUNK_SIZE));
        if let Err(error) = (self.callback)(chunk) {
            self.error = Some(error);
            return Err(callback_writer_error());
        }
        Ok(())
    }
}

impl<F> ResponseWriter for CallbackWriter<F>
where
    F: FnMut(String) -> napi::Result<()>,
{
    fn write(&mut self, content: &str) -> webui_handler::Result<()> {
        if self.error.is_some() {
            return Err(callback_writer_error());
        }
        self.buffer.push_str(content);
        if self.buffer.len() >= STREAM_CHUNK_SIZE {
            self.flush()?;
        }
        Ok(())
    }

    fn write_attribute(&mut self, name: &str, value: &str) -> webui_handler::Result<()> {
        if self.error.is_some() {
            return Err(callback_writer_error());
        }
        webui_handler::append_attribute_to_string(&mut self.buffer, name, value);
        if self.buffer.len() >= STREAM_CHUNK_SIZE {
            self.flush()?;
        }
        Ok(())
    }

    fn write_boolean_attribute(&mut self, name: &str) -> webui_handler::Result<()> {
        if self.error.is_some() {
            return Err(callback_writer_error());
        }
        webui_handler::append_boolean_attribute_to_string(&mut self.buffer, name);
        if self.buffer.len() >= STREAM_CHUNK_SIZE {
            self.flush()?;
        }
        Ok(())
    }

    fn end(&mut self) -> webui_handler::Result<()> {
        self.flush()
    }
}

#[cold]
#[inline(never)]
fn callback_writer_error() -> HandlerError {
    HandlerError::Writer("Node chunk callback failed".to_owned())
}

fn render_to_callback(
    handler: &WebUIHandler,
    protocol: &HandlerProtocol,
    state: &dyn StateSource,
    options: &RenderOptions<'_>,
    on_chunk: &Function<String>,
) -> napi::Result<()> {
    let mut writer = CallbackWriter::new(|chunk| on_chunk.call(chunk).map(drop));
    let render_result = handler.render(protocol, state, options, &mut writer);
    if let Some(error) = writer.error {
        return Err(error);
    }
    render_result.map_err(|e| NapiError::from_reason(format!("Render error: {e}")))
}

/// A `FlushWriter` that accumulates UTF-8 bytes per semantic boundary step and
/// hands owned `Buffer` chunks to JavaScript only on `FlushWriter::flush()`.
struct FlushBufferWriter<F> {
    callback: F,
    buffer: Vec<u8>,
    error: Option<NapiError>,
}

impl<F> FlushBufferWriter<F>
where
    F: FnMut(Buffer) -> napi::Result<()>,
{
    fn new(callback: F) -> Self {
        Self {
            callback,
            buffer: Vec::with_capacity(STREAM_CHUNK_SIZE),
            error: None,
        }
    }

    fn flush_chunk(&mut self) -> webui_handler::Result<()> {
        if self.error.is_some() {
            return Err(callback_writer_error());
        }
        if self.buffer.is_empty() {
            return Ok(());
        }
        let chunk = std::mem::replace(&mut self.buffer, Vec::with_capacity(STREAM_CHUNK_SIZE));
        if let Err(error) = (self.callback)(into_bounded_buffer(chunk)) {
            self.error = Some(error);
            return Err(callback_writer_error());
        }
        Ok(())
    }
}

impl<F> ResponseWriter for FlushBufferWriter<F>
where
    F: FnMut(Buffer) -> napi::Result<()>,
{
    #[inline]
    fn reserve(&mut self, additional: usize) {
        self.buffer.reserve(additional);
    }

    fn write(&mut self, content: &str) -> webui_handler::Result<()> {
        if self.error.is_some() {
            return Err(callback_writer_error());
        }
        self.buffer.extend_from_slice(content.as_bytes());
        Ok(())
    }

    #[inline]
    fn write_escaped(&mut self, content: &str) -> webui_handler::Result<()> {
        if self.error.is_some() {
            return Err(callback_writer_error());
        }
        webui_handler::append_escaped_to_bytes(&mut self.buffer, content);
        Ok(())
    }

    #[inline]
    fn write_escaped_attribute(&mut self, name: &str, value: &str) -> webui_handler::Result<()> {
        if self.error.is_some() {
            return Err(callback_writer_error());
        }
        self.buffer.reserve(name.len() + value.len() + 4);
        self.buffer.push(b' ');
        self.buffer.extend_from_slice(name.as_bytes());
        self.buffer.extend_from_slice(b"=\"");
        webui_handler::append_escaped_to_bytes(&mut self.buffer, value);
        self.buffer.push(b'"');
        Ok(())
    }

    fn write_attribute(&mut self, name: &str, value: &str) -> webui_handler::Result<()> {
        if self.error.is_some() {
            return Err(callback_writer_error());
        }
        self.buffer.push(b' ');
        self.buffer.extend_from_slice(name.as_bytes());
        self.buffer.extend_from_slice(b"=\"");
        self.buffer.extend_from_slice(value.as_bytes());
        self.buffer.push(b'"');
        Ok(())
    }

    #[inline]
    fn write_prefixed_escaped_attribute(
        &mut self,
        prefix: &str,
        value: &str,
    ) -> webui_handler::Result<()> {
        if self.error.is_some() {
            return Err(callback_writer_error());
        }
        self.buffer.reserve(prefix.len() + value.len() + 1);
        self.buffer.extend_from_slice(prefix.as_bytes());
        webui_handler::append_escaped_to_bytes(&mut self.buffer, value);
        self.buffer.push(b'"');
        Ok(())
    }

    #[inline]
    fn write_prefixed_attribute(&mut self, prefix: &str, value: &str) -> webui_handler::Result<()> {
        if self.error.is_some() {
            return Err(callback_writer_error());
        }
        self.buffer.reserve(prefix.len() + value.len() + 1);
        self.buffer.extend_from_slice(prefix.as_bytes());
        self.buffer.extend_from_slice(value.as_bytes());
        self.buffer.push(b'"');
        Ok(())
    }

    fn write_boolean_attribute(&mut self, name: &str) -> webui_handler::Result<()> {
        if self.error.is_some() {
            return Err(callback_writer_error());
        }
        self.buffer.push(b' ');
        self.buffer.extend_from_slice(name.as_bytes());
        Ok(())
    }

    fn write_raw_utf8_bytes(&mut self, bytes: &[u8]) -> Option<webui_handler::Result<()>> {
        if self.error.is_some() {
            return Some(Err(callback_writer_error()));
        }
        self.buffer.extend_from_slice(bytes);
        Some(Ok(()))
    }

    #[inline]
    fn as_byte_buf_mut(&mut self) -> Option<&mut Vec<u8>> {
        self.error.is_none().then_some(&mut self.buffer)
    }

    fn end(&mut self) -> webui_handler::Result<()> {
        self.flush_chunk()
    }
}

impl<F> FlushWriter for FlushBufferWriter<F>
where
    F: FnMut(Buffer) -> napi::Result<()>,
{
    fn flush(&mut self) -> webui_handler::Result<()> {
        self.flush_chunk()
    }
}

fn render_streaming_to_callback(
    handler: &WebUIHandler,
    protocol: &HandlerProtocol,
    state: &dyn StateSource,
    options: &RenderOptions<'_>,
    on_chunk: &Function<Buffer>,
) -> napi::Result<()> {
    let mut writer = FlushBufferWriter::new(|chunk| on_chunk.call(chunk).map(drop));
    let render_result = handler.render_streaming(protocol, state, options, &mut writer);
    if let Some(error) = writer.error {
        return Err(error);
    }
    render_result.map_err(streaming_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use webui_parser::HtmlParser;

    #[test]
    fn handler_plugin_names_and_errors_match_compiler_contract() -> napi::Result<()> {
        for plugin in ["fast", "fast-v2", "fast-v3", "webui"] {
            assert!(plugin.parse::<webui_parser::Plugin>().is_ok());
            create_handler(Some(plugin.to_string()))?;
        }
        create_handler(None)?;

        for plugin in ["", "none", "FAST", "webui ", "unknown"] {
            let compiler_error = plugin
                .parse::<webui_parser::Plugin>()
                .err()
                .ok_or_else(|| NapiError::from_reason("compiler accepted invalid plugin"))?;
            let runtime_error = create_handler(Some(plugin.to_string()))
                .err()
                .ok_or_else(|| NapiError::from_reason("runtime accepted invalid plugin"))?;
            assert_eq!(runtime_error.status, napi::Status::GenericFailure);
            assert_eq!(runtime_error.reason, compiler_error);
        }
        Ok(())
    }

    #[test]
    fn fast_alias_preserves_fast_v2_rendering() -> napi::Result<()> {
        let bytes = build_protocol("<p>{{name}}</p>");
        let render = |plugin: &str| {
            Protocol::new(Buffer::from(bytes.clone()), Some(plugin.to_string()))?.render(
                StateJsonInput::Owned(r#"{"name":"WebUI"}"#.to_string()),
                SmallUtf8Input::from_test_str("index.html"),
                SmallUtf8Input::from_test_str("/"),
                None,
            )
        };
        assert_eq!(render("fast")?.as_ref(), render("fast-v2")?.as_ref());
        Ok(())
    }

    #[test]
    fn streaming_session_reuses_retained_tape_and_handles_borrowed_patch() -> napi::Result<()> {
        let bytes = build_protocol(concat!(
            "<html><head></head><body>",
            r#"<boundary name="a"><p>{{title}}</p></boundary>"#,
            r#"<boundary name="b"><p>{{weather.temp}}</p></boundary>"#,
            "</body></html>",
        ));
        let protocol = Protocol::new(Buffer::from(bytes), None)?;
        let mut session =
            protocol.stream_response("index.html".to_string(), "/".to_string(), None)?;
        let base_json = r#"{"title":"Hello","weather":{"temp":60}}"#;
        let step0 = session.start(Either::B(StateJsonInput::Borrowed(base_json.as_bytes())))?;
        let retained_ptr = session
            .inner
            .retained_base_tape()
            .map(Arc::as_ptr)
            .expect("start should retain base tape");
        let b0 = step0.boundary.expect("first boundary");
        let _ = session.resume(
            b0.instance_id,
            Either::B(StateJsonInput::Borrowed(base_json.as_bytes())),
            None,
        )?;
        assert_eq!(
            session.inner.retained_base_tape().map(Arc::as_ptr),
            Some(retained_ptr),
            "identical JSON resume should reuse the retained base tape"
        );
        let b1 = session.advance()?.boundary.expect("second boundary");
        let step1 = session.resume(
            b1.instance_id,
            Either::B(StateJsonInput::Borrowed(br#"{"weather":{"temp":72}}"#)),
            None,
        )?;
        assert!(
            std::str::from_utf8(step1.bytes.as_ref())
                .expect("utf8")
                .contains("<p>72</p>"),
            "borrowed tape patch should render updated weather"
        );
        assert!(session.advance()?.done);
        Ok(())
    }

    #[test]
    fn render_prepared_with_patch_matches_full_render_and_rejects_non_object_patch(
    ) -> napi::Result<()> {
        let bytes = build_protocol(
            "<section><h1>{{title}}</h1><p>{{subtitle}}</p><span>{{extra}}</span></section>",
        );
        let protocol = Protocol::new(Buffer::from(bytes), Some("webui".to_string()))?;
        let base_json = r#"{"subtitle":"Keep","title":"Original"}"#;
        let patch_json = r#"{"title":"Updated","extra":"Added"}"#;
        let full_json = r#"{"extra":"Added","subtitle":"Keep","title":"Updated"}"#;

        let prepared =
            PreparedState::from_json_input(StateJsonInput::Borrowed(base_json.as_bytes()))?;
        let patched_html = protocol.render_prepared_with_patch(
            &prepared,
            StateJsonInput::Borrowed(patch_json.as_bytes()),
            SmallUtf8Input::from_test_str("index.html"),
            SmallUtf8Input::from_test_str("/"),
        )?;
        let full_html = protocol.render(
            StateJsonInput::Borrowed(full_json.as_bytes()),
            SmallUtf8Input::from_test_str("index.html"),
            SmallUtf8Input::from_test_str("/"),
            None,
        )?;
        assert_eq!(patched_html.as_ref(), full_html.as_ref());

        // Empty patch matches render_prepared identically.
        let empty_patched = protocol.render_prepared_with_patch(
            &prepared,
            StateJsonInput::Borrowed(b"{}"),
            SmallUtf8Input::from_test_str("index.html"),
            SmallUtf8Input::from_test_str("/"),
        )?;
        let unpatched = protocol.render_prepared(
            &prepared,
            SmallUtf8Input::from_test_str("index.html"),
            SmallUtf8Input::from_test_str("/"),
            None,
        )?;
        assert_eq!(empty_patched.as_ref(), unpatched.as_ref());

        // Non-object patch must return InvalidArg.
        let err = protocol
            .render_prepared_with_patch(
                &prepared,
                StateJsonInput::Borrowed(b"[1,2]"),
                SmallUtf8Input::from_test_str("index.html"),
                SmallUtf8Input::from_test_str("/"),
            )
            .err()
            .expect("array patch should fail");
        assert_eq!(err.status, napi::Status::InvalidArg);
        Ok(())
    }

    /// Helper: parse HTML into WUP2 bytes for testing.
    fn build_protocol(html: &str) -> Vec<u8> {
        let mut parser = HtmlParser::new();
        parser.parse("index.html", html).expect("parse failed");
        let tokens = parser.take_tokens();
        let protocol = WebUIProtocol::with_tokens(parser.into_fragment_records(), tokens);
        protocol.to_bytes().expect("WUP2 encode failed")
    }

    /// Helper: render protocol bytes + state, collecting output into a String.
    fn render_to_string(protocol_bytes: &[u8], state_json: &str) -> Result<String, String> {
        let protocol = HandlerProtocol::from_bytes(protocol_bytes).map_err(|e| e.to_string())?;
        let state: Value = serde_json::from_str(state_json).map_err(|e| e.to_string())?;

        let mut output = String::with_capacity(1024);
        let handler = WebUIHandler::new();

        struct StringWriter<'a> {
            output: &'a mut String,
        }
        impl ResponseWriter for StringWriter<'_> {
            fn write(&mut self, content: &str) -> webui_handler::Result<()> {
                self.output.push_str(content);
                Ok(())
            }
            fn end(&mut self) -> webui_handler::Result<()> {
                Ok(())
            }
        }

        let mut writer = StringWriter {
            output: &mut output,
        };
        handler
            .render(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .map_err(|e| e.to_string())?;
        Ok(output)
    }

    #[test]
    fn learned_render_capacity_avoids_string_growth_without_changing_bytes() {
        struct ReallocationWriter {
            output: String,
            reallocations: usize,
        }

        impl ResponseWriter for ReallocationWriter {
            fn write(&mut self, content: &str) -> webui_handler::Result<()> {
                let previous_capacity = self.output.capacity();
                self.output.push_str(content);
                self.reallocations += usize::from(self.output.capacity() != previous_capacity);
                Ok(())
            }

            fn end(&mut self) -> webui_handler::Result<()> {
                Ok(())
            }
        }

        fn render_with_capacity(protocol: &HandlerProtocol, capacity: usize) -> (String, usize) {
            let mut writer = ReallocationWriter {
                output: String::with_capacity(capacity),
                reallocations: 0,
            };
            WebUIHandler::new()
                .render(
                    protocol,
                    &Value::Null,
                    &RenderOptions::new("index.html", "/"),
                    &mut writer,
                )
                .expect("render should succeed");
            (writer.output, writer.reallocations)
        }

        let source = format!("<main>{}</main>", "<p>capacity</p>".repeat(1024));
        let protocol =
            HandlerProtocol::from_bytes(&build_protocol(&source)).expect("protocol should load");
        let (cold_output, cold_reallocations) = render_with_capacity(
            &protocol,
            RenderCapacityHints::new().load("index.html", "/"),
        );
        let (warm_output, warm_reallocations) = render_with_capacity(&protocol, cold_output.len());

        assert!(cold_reallocations > 0);
        assert_eq!(warm_reallocations, 0);
        assert_eq!(warm_output, cold_output);
    }

    #[test]
    fn test_simple_passthrough() {
        let proto = build_protocol("<p>Hello</p>");
        let result = render_to_string(&proto, "{}");
        assert_eq!(result.as_deref(), Ok("<p>Hello</p>"));
    }

    #[test]
    fn protocol_reuses_decoded_protocol_for_json_state() {
        let proto = build_protocol("Hello, {{name}}!");
        let protocol = Protocol::new(Buffer::from(proto), None).expect("protocol should load");

        let first = protocol
            .render(
                StateJsonInput::Owned(r#"{"name":"First"}"#.to_string()),
                SmallUtf8Input::from_test_str("index.html"),
                SmallUtf8Input::from_test_str("/"),
                None,
            )
            .expect("first render should succeed");
        let long_path = format!("/{}", "segment/".repeat(24));
        let second = protocol
            .render(
                StateJsonInput::Owned(r#"{"name":"世界"}"#.to_string()),
                SmallUtf8Input::from_test_str("index.html"),
                SmallUtf8Input::from_test_str(&long_path),
                None,
            )
            .expect("second render should succeed");

        assert_eq!(first.as_ref(), b"Hello, First!");
        assert_eq!(second.as_ref(), "Hello, 世界!".as_bytes());
    }

    #[test]
    fn streaming_steps_preserve_key_types_and_checkpoint_segments() {
        let proto = build_protocol(concat!(
            "<html><head></head><body>",
            r#"<boundary name="first" key="{{firstId}}"><p>{{firstLabel}}</p></boundary>"#,
            "<span>between</span>",
            r#"<boundary name="second" key="{{secondId}}"><p>{{secondLabel}}</p></boundary>"#,
            "<footer>tail</footer>",
            "</body></html>",
        ));
        let protocol = Protocol::new(Buffer::from(proto), None).expect("protocol should load");
        let mut session = protocol
            .stream_response("index.html".to_string(), "/".to_string(), None)
            .expect("session should open");
        let state = r#"{"firstId":"alpha","firstLabel":"a","secondId":20,"secondLabel":"b"}"#;

        let first = session
            .start(Either::B(StateJsonInput::Borrowed(state.as_bytes())))
            .expect("start should discover first boundary");
        assert!(!first.done);
        assert!(!first.bytes.is_empty());
        let first_boundary = first.boundary.expect("first boundary should be returned");
        assert_eq!(first_boundary.instance_id, 0);
        assert_eq!(first_boundary.declaration_id, 0);
        assert_eq!(first_boundary.owner, "index.html");
        assert_eq!(first_boundary.name, "first");
        assert!(matches!(
            first_boundary.key,
            Some(Either::A(value)) if value == "alpha"
        ));

        let resumed = session
            .resume(
                first_boundary.instance_id,
                Either::B(StateJsonInput::Owned(state.to_string())),
                Some(SmallUtf8Input::from_test_str("final")),
            )
            .expect("resume should commit first boundary");
        assert!(!resumed.done);
        assert!(resumed.boundary.is_none());
        let resumed_text =
            std::str::from_utf8(&resumed.bytes).expect("resume output should be UTF-8");
        assert!(resumed_text.contains(">a<"));
        assert!(!resumed_text.contains("between"));

        let next = session
            .advance()
            .expect("advance should discover second boundary");
        assert!(!next.done);
        let next_text = std::str::from_utf8(&next.bytes).expect("advance output should be UTF-8");
        assert!(next_text.contains("between"));
        assert!(!next_text.contains(">b<"));
        let second_boundary = next.boundary.expect("second boundary should be returned");
        assert_eq!(second_boundary.instance_id, 1);
        assert_eq!(second_boundary.declaration_id, 1);
        assert_eq!(second_boundary.name, "second");
        assert!(matches!(
            second_boundary.key,
            Some(Either::B(value)) if value == 20.0
        ));

        let resumed = session
            .resume(
                second_boundary.instance_id,
                Either::B(StateJsonInput::Owned(state.to_string())),
                None,
            )
            .expect("resume should commit second boundary");
        assert!(!resumed.done);
        assert!(resumed.boundary.is_none());
        let resumed_text =
            std::str::from_utf8(&resumed.bytes).expect("resume output should be UTF-8");
        assert!(resumed_text.contains(">b<"));
        assert!(!resumed_text.contains("tail"));

        let done = session.advance().expect("final advance should complete");
        assert!(done.done);
        assert!(done.boundary.is_none());
        assert!(std::str::from_utf8(&done.bytes)
            .expect("advance output should be UTF-8")
            .contains("tail"));
    }

    #[test]
    fn streaming_update_returns_buffer_for_updatable_occurrence() {
        let proto = build_protocol(concat!(
            "<html><head></head><body>",
            r#"<boundary name="first"><p>{{count}}</p></boundary>"#,
            r#"<boundary name="second"><p>done</p></boundary>"#,
            "</body></html>",
        ));
        let protocol = Protocol::new(Buffer::from(proto), None).expect("protocol should load");
        let mut session = protocol
            .stream_response("index.html".to_string(), "/".to_string(), None)
            .expect("session should open");
        let first = session
            .start(Either::B(StateJsonInput::Owned(
                r#"{"count":1}"#.to_string(),
            )))
            .expect("start should discover first boundary")
            .boundary
            .expect("first boundary should be returned");
        let resumed = session
            .resume(
                first.instance_id,
                Either::B(StateJsonInput::Owned(r#"{"count":1}"#.to_string())),
                Some(SmallUtf8Input::from_test_str("updatable")),
            )
            .expect("resume should commit updatable boundary");
        assert!(!resumed.done);
        assert!(resumed.boundary.is_none());

        let update = session
            .update(
                first.instance_id,
                StateJsonInput::Borrowed(br#"{"count":2}"#),
            )
            .expect("update should render");
        assert!(!update.is_empty());
        let update_text = std::str::from_utf8(&update).expect("update should be UTF-8");
        assert!(update_text.contains(r#""count":2"#));

        let second = session
            .advance()
            .expect("advance should discover second boundary")
            .boundary
            .expect("second boundary should be returned");
        let resumed = session
            .resume(
                second.instance_id,
                Either::B(StateJsonInput::Owned("{}".to_string())),
                None,
            )
            .expect("second resume should commit boundary");
        assert!(!resumed.done);
        assert!(resumed.boundary.is_none());
        let done = session.advance().expect("final advance should complete");
        assert!(done.done);
    }

    #[test]
    fn streaming_advance_defers_and_rejects_invalid_order_without_poisoning() {
        let proto = build_protocol(concat!(
            "<html><head></head><body>",
            r#"<boundary name="first"><fallback>wait</fallback><p>{{firstVal}}</p></boundary>"#,
            r#"<boundary name="second"><p>{{secondVal}}</p></boundary>"#,
            "</body></html>",
        ));
        let protocol = Protocol::new(Buffer::from(proto), None).expect("protocol should load");
        let mut session = protocol
            .stream_response("index.html".to_string(), "/".to_string(), None)
            .expect("session should open");

        let before_start = session
            .advance()
            .err()
            .expect("advance before start should fail");
        assert!(before_start
            .to_string()
            .contains("start must be called before this operation"));

        let start = session
            .start(Either::B(StateJsonInput::Owned(
                r#"{"firstVal":"one","secondVal":"two"}"#.to_string(),
            )))
            .expect("start should succeed");
        let first = start.boundary.expect("first boundary should be returned");
        assert!(first.deferrable);

        // Defer first via advance() -> emits fallback placeholder and discovers second.
        let deferred = session.advance().expect("advance should defer first");
        assert_eq!(session.deferred_count(), 1);
        assert!(std::str::from_utf8(&deferred.bytes)
            .unwrap()
            .contains(r#"<?start name="wb0">wait<?end>"#));
        let second = deferred.boundary.expect("second boundary");

        // Defer second via advance() -> reaches body_end.
        let at_end = session.advance().expect("advance should defer second");
        assert!(!at_end.done);
        assert!(at_end.boundary.is_none());
        assert_eq!(session.deferred_count(), 2);

        // Advancing before resuming deferred boundaries fails cleanly without poisoning.
        assert!(session
            .advance()
            .err()
            .expect("advance with deferred remaining should fail")
            .to_string()
            .contains("deferred boundary"));

        // Resume out of order using resume_current() and resume()!
        let p1 = session
            .resume_current(second.instance_id, None)
            .expect("resume_current should commit second");
        assert!(std::str::from_utf8(&p1.bytes)
            .unwrap()
            .contains(r#"<template for="wb1"><p>two</p></template>"#));

        let p0 = session
            .resume(
                first.instance_id,
                Either::B(StateJsonInput::Owned(
                    r#"{"firstVal":"updated"}"#.to_string(),
                )),
                None,
            )
            .expect("resume should commit first");
        assert!(std::str::from_utf8(&p0.bytes)
            .unwrap()
            .contains(r#"<template for="wb0"><p>updated</p></template>"#));
        assert_eq!(session.deferred_count(), 0);

        assert!(session.advance().expect("advance should complete").done);
    }

    #[test]
    fn streaming_routed_light_dom_shell_matches_rust_handler_byte_for_byte() {
        use webui_handler::{
            BoundaryMode as HandlerBoundaryMode, Protocol as HandlerProtocol, SessionOptions,
            StreamingSession as HandlerStreamingSession, WebUIHandler,
        };
        use webui_parser::{ComponentRegistration, DomStrategy, HtmlParser, ParserOptions};
        use webui_protocol::{ComponentData, InitialStateStrategy, StateProjectionMode};

        let mut parser = HtmlParser::with_options(ParserOptions {
            dom_strategy: DomStrategy::Light,
            ..Default::default()
        });
        for (tag, html) in [
            (
                "app-shell",
                r#"<div class="shell"><header>{{appTitle}}</header><main><outlet /></main></div>"#,
            ),
            (
                "home-page",
                concat!(
                    "<section>",
                    r#"<boundary name="a" defer><fallback><p>Wait A</p></fallback><slot-card></slot-card></boundary>"#,
                    r#"<boundary name="b" defer><fallback><p>Wait B</p></fallback><slot-card></slot-card></boundary>"#,
                    r#"<boundary name="c" defer><fallback><p>Wait C</p></fallback><p>{{note}}</p></boundary>"#,
                    "</section>",
                ),
            ),
            ("slot-card", r#"<article>{{label}}</article>"#),
        ] {
            parser
                .component_registry_mut()
                .register_component(ComponentRegistration::new(tag, html, None, true))
                .unwrap();
        }
        parser
            .parse(
                "index.html",
                concat!(
                    "<!doctype html><html><head></head><body>",
                    r#"<route path="/" component="app-shell">"#,
                    r#"<route path="/" component="home-page" exact></route>"#,
                    "</route></body></html>",
                ),
            )
            .unwrap();
        let mut raw_proto = WebUIProtocol::new(parser.into_fragment_records());
        raw_proto.initial_state_strategy = InitialStateStrategy::Components as i32;
        for (tag, keys) in [
            ("app-shell", vec!["appTitle".into()]),
            ("home-page", vec!["note".into()]),
            ("slot-card", vec!["label".into()]),
        ] {
            raw_proto.components.insert(
                tag.into(),
                ComponentData {
                    has_client_template: true,
                    uses_shadow_dom: false,
                    hydration_mode: StateProjectionMode::Keys as i32,
                    hydration_keys: keys,
                    ..Default::default()
                },
            );
        }
        let bytes = raw_proto.to_bytes().unwrap();

        // Run Node binding session
        let node_proto = Protocol::new(Buffer::from(bytes.clone()), None).unwrap();
        let mut node_sess = node_proto
            .stream_response("index.html".into(), "/".into(), None)
            .unwrap();
        let mut node_out = Vec::new();
        let ns0 = node_sess
            .start(Either::B(StateJsonInput::Owned(
                r#"{"appTitle":"Shell"}"#.into(),
            )))
            .unwrap();
        assert!(ns0.boundary.as_ref().unwrap().deferrable);
        node_out.push(ns0.bytes.to_vec());
        let ns1 = node_sess.advance().unwrap();
        assert!(ns1.boundary.as_ref().unwrap().deferrable);
        node_out.push(ns1.bytes.to_vec());
        let ns2 = node_sess.advance().unwrap();
        assert!(ns2.boundary.as_ref().unwrap().deferrable);
        node_out.push(ns2.bytes.to_vec());
        let ns3 = node_sess.advance().unwrap();
        node_out.push(ns3.bytes.to_vec());
        // Out-of-order: B (1) -> C (2) -> A (0)
        node_out.push(
            node_sess
                .resume(
                    1,
                    Either::B(StateJsonInput::Owned(r#"{"label":"B"}"#.into())),
                    None,
                )
                .unwrap()
                .bytes
                .to_vec(),
        );
        node_out.push(
            node_sess
                .resume(
                    2,
                    Either::B(StateJsonInput::Owned(r#"{"note":"C"}"#.into())),
                    None,
                )
                .unwrap()
                .bytes
                .to_vec(),
        );
        node_out.push(
            node_sess
                .resume(
                    0,
                    Either::B(StateJsonInput::Owned(r#"{"label":"A"}"#.into())),
                    None,
                )
                .unwrap()
                .bytes
                .to_vec(),
        );
        let ndone = node_sess.advance().unwrap();
        assert!(ndone.done);
        node_out.push(ndone.bytes.to_vec());

        // Run direct Rust handler session and assert byte-for-byte parity on every step
        let rust_proto = Arc::new(HandlerProtocol::from_bytes(&bytes).unwrap());
        let handler = Arc::new(WebUIHandler::new());
        let mut rust_sess = HandlerStreamingSession::new(
            handler,
            rust_proto,
            SessionOptions::new("index.html", "/"),
        )
        .unwrap();
        let rs0 = rust_sess
            .start(&serde_json::json!({"appTitle":"Shell"}))
            .unwrap();
        let rs1 = rust_sess.advance().unwrap();
        let rs2 = rust_sess.advance().unwrap();
        let rs3 = rust_sess.advance().unwrap();
        let rsb = rust_sess
            .resume(
                webui_handler::BoundaryInstanceId::from_raw(1),
                &serde_json::json!({"label":"B"}),
                HandlerBoundaryMode::Final,
            )
            .unwrap();
        let rsc = rust_sess
            .resume(
                webui_handler::BoundaryInstanceId::from_raw(2),
                &serde_json::json!({"note":"C"}),
                HandlerBoundaryMode::Final,
            )
            .unwrap();
        let rsa = rust_sess
            .resume(
                webui_handler::BoundaryInstanceId::from_raw(0),
                &serde_json::json!({"label":"A"}),
                HandlerBoundaryMode::Final,
            )
            .unwrap();
        let rdone = rust_sess.advance().unwrap();
        let rust_out = vec![
            rs0.bytes,
            rs1.bytes,
            rs2.bytes,
            rs3.bytes,
            rsb.bytes,
            rsc.bytes,
            rsa.bytes,
            rdone.bytes,
        ];

        assert_eq!(
            node_out, rust_out,
            "Node binding must match Rust handler byte-for-byte"
        );
    }

    #[test]
    fn streaming_start_returns_done_for_boundary_free_document() {
        let proto = build_protocol("<html><head></head><body><p>done</p></body></html>");
        let protocol = Protocol::new(Buffer::from(proto), None).expect("protocol should load");
        let mut session = protocol
            .stream_response("index.html".to_string(), "/".to_string(), None)
            .expect("session should open");

        let step = session
            .start(Either::B(StateJsonInput::Owned("{}".to_string())))
            .expect("boundary-free start should complete");
        assert!(step.done);
        assert!(step.boundary.is_none());
        assert!(std::str::from_utf8(&step.bytes)
            .expect("output should be UTF-8")
            .contains("<p>done</p>"));
    }

    #[test]
    fn streaming_prepared_state_and_resume_current_match_json_resume() {
        let proto = build_protocol(concat!(
            "<html><head></head><body>",
            r#"<boundary name="first"><p>{{firstLabel}}</p></boundary>"#,
            r#"<boundary name="second"><p>{{secondLabel}}</p></boundary>"#,
            "</body></html>",
        ));
        let protocol = Protocol::new(Buffer::from(proto), None).expect("protocol should load");
        let state = r#"{"firstLabel":"alpha","secondLabel":"beta"}"#;

        let mut baseline_out = Vec::new();
        {
            let mut s = protocol
                .stream_response("index.html".to_string(), "/".to_string(), None)
                .expect("baseline session should open");
            let step0 = s
                .start(Either::B(StateJsonInput::Borrowed(state.as_bytes())))
                .expect("start");
            baseline_out.extend_from_slice(&step0.bytes);
            let b0 = step0.boundary.expect("first boundary");
            baseline_out.extend_from_slice(
                &s.resume(
                    b0.instance_id,
                    Either::B(StateJsonInput::Borrowed(state.as_bytes())),
                    Some(SmallUtf8Input::from_test_str("final")),
                )
                .expect("resume 0")
                .bytes,
            );
            let adv = s.advance().expect("advance 1");
            baseline_out.extend_from_slice(&adv.bytes);
            let b1 = adv.boundary.expect("second boundary");
            baseline_out.extend_from_slice(
                &s.resume(
                    b1.instance_id,
                    Either::B(StateJsonInput::Borrowed(state.as_bytes())),
                    Some(SmallUtf8Input::from_test_str("final")),
                )
                .expect("resume 1")
                .bytes,
            );
            baseline_out.extend_from_slice(&s.advance().expect("done").bytes);
        }

        let prepared = PreparedState::from_json_input(StateJsonInput::Borrowed(state.as_bytes()))
            .expect("prepare_state should succeed");
        let mut prepared_out = Vec::new();
        {
            let mut s = protocol
                .stream_response("index.html".to_string(), "/".to_string(), None)
                .expect("prepared session should open");
            let step0 = s.start(Either::A(&prepared)).expect("start prepared");
            prepared_out.extend_from_slice(&step0.bytes);
            let b0 = step0.boundary.expect("first boundary");
            prepared_out.extend_from_slice(
                &s.resume_current(b0.instance_id, Some(SmallUtf8Input::from_test_str("final")))
                    .expect("resume_current 0")
                    .bytes,
            );
            let adv = s.advance().expect("advance 1");
            prepared_out.extend_from_slice(&adv.bytes);
            let b1 = adv.boundary.expect("second boundary");
            prepared_out.extend_from_slice(
                &s.resume(
                    b1.instance_id,
                    Either::A(&prepared),
                    Some(SmallUtf8Input::from_test_str("final")),
                )
                .expect("resume prepared 1")
                .bytes,
            );
            prepared_out.extend_from_slice(&s.advance().expect("done").bytes);
        }

        assert_eq!(prepared_out, baseline_out);

        // Passing `"{}"` to `resume()` must match `resume_current()` byte-for-byte.
        let mut empty_patch_out = Vec::new();
        {
            let mut s = protocol
                .stream_response("index.html".to_string(), "/".to_string(), None)
                .expect("empty patch session should open");
            let step0 = s
                .start(Either::B(StateJsonInput::Borrowed(state.as_bytes())))
                .expect("start");
            empty_patch_out.extend_from_slice(&step0.bytes);
            let b0 = step0.boundary.expect("first boundary");
            empty_patch_out.extend_from_slice(
                &s.resume(
                    b0.instance_id,
                    Either::B(StateJsonInput::Borrowed(b"{}")),
                    Some(SmallUtf8Input::from_test_str("final")),
                )
                .expect("resume empty patch 0")
                .bytes,
            );
            let adv = s.advance().expect("advance 1");
            empty_patch_out.extend_from_slice(&adv.bytes);
            let b1 = adv.boundary.expect("second boundary");
            empty_patch_out.extend_from_slice(
                &s.resume(
                    b1.instance_id,
                    Either::B(StateJsonInput::Borrowed(b"{}")),
                    Some(SmallUtf8Input::from_test_str("final")),
                )
                .expect("resume empty patch 1")
                .bytes,
            );
            empty_patch_out.extend_from_slice(&s.advance().expect("done").bytes);
        }
        assert_eq!(empty_patch_out, baseline_out);

        // Non-object (`null`) base must still normalize `{}` rather than taking the no-op fast path.
        let mut null_sess = protocol
            .stream_response("index.html".to_string(), "/".to_string(), None)
            .expect("null base session should open");
        let b0 = null_sess
            .start(Either::B(StateJsonInput::Borrowed(b"null")))
            .expect("start null")
            .boundary
            .expect("boundary");
        let step = null_sess
            .resume(
                b0.instance_id,
                Either::B(StateJsonInput::Borrowed(b"{}")),
                Some(SmallUtf8Input::from_test_str("final")),
            )
            .expect("resume empty object over null base");
        assert!(!step.done);
        let b1 = null_sess
            .advance()
            .expect("advance")
            .boundary
            .expect("second boundary");
        let _ = null_sess
            .resume_current(b1.instance_id, Some(SmallUtf8Input::from_test_str("final")))
            .expect("resume second");
        assert!(null_sess.advance().expect("finish").done);
    }

    #[test]
    fn streaming_multi_route_exceeding_union_key_cap_works_via_node_binding() {
        const ROUTE_COUNT: usize = 20;
        const KEYS_PER_ROUTE: usize = 60;

        let mut routes_html = String::new();
        let mut parser = webui_parser::HtmlParser::new();
        for route_idx in 0..ROUTE_COUNT {
            routes_html.push_str(&format!(
                r#"<route path="/route-{route_idx}" component="route-page-{route_idx}"></route>"#
            ));
            let mut body = String::from(r#"<boundary name="ready"><section>"#);
            for key_idx in 0..KEYS_PER_ROUTE {
                body.push_str(&format!("<span>{{{{r{route_idx}_k{key_idx}}}}}</span>"));
            }
            body.push_str("</section></boundary>");
            parser
                .component_registry_mut()
                .register_component(webui_parser::ComponentRegistration::new(
                    &format!("route-page-{route_idx}"),
                    &body,
                    None,
                    true,
                ))
                .expect("component registration should succeed");
        }
        let entry = format!("<html><head></head><body>{routes_html}</body></html>");
        parser
            .parse("index.html", &entry)
            .expect("entry parse should succeed");
        let mut doc = webui_protocol::WebUIProtocol::new(parser.into_fragment_records());
        doc.initial_state_strategy = webui_protocol::InitialStateStrategy::Components as i32;
        for route_idx in 0..ROUTE_COUNT {
            doc.components.insert(
                format!("route-page-{route_idx}"),
                webui_protocol::ComponentData {
                    hydration_mode: webui_protocol::StateProjectionMode::Keys as i32,
                    hydration_keys: vec![format!("r{route_idx}_k0")],
                    uses_shadow_dom: true,
                    ..Default::default()
                },
            );
        }
        doc.populate_style_closures(&["index.html"]);
        let bytes = doc.to_bytes().expect("WUP2 encode");
        let protocol = Protocol::new(Buffer::from(bytes), None).expect("node protocol load");

        let mut session = protocol
            .stream_response("index.html".to_string(), "/route-7".to_string(), None)
            .expect("route-scoped node stream_response should open");
        let step0 = session
            .start(Either::B(StateJsonInput::Borrowed(
                br#"{"r7_k0":"node-matched","r0_k0":"node-unmatched"}"#,
            )))
            .expect("start should succeed");
        let b0 = step0.boundary.expect("matched route boundary");
        let step1 = session
            .resume_current(b0.instance_id, Some(SmallUtf8Input::from_test_str("final")))
            .expect("resume should succeed");
        let end = session.advance().expect("advance should finish");
        assert!(end.done);
        let html = String::from_utf8([step1.bytes.to_vec(), end.bytes.to_vec()].concat())
            .expect("valid utf8");
        assert!(html.contains("<span>node-matched</span>"));
        assert!(!html.contains("node-unmatched"));
    }

    #[test]
    fn test_if_condition_false() {
        let proto = build_protocol("<if condition=\"show\"><p>Hidden</p></if>");
        let result = render_to_string(&proto, r#"{"show": false}"#);
        assert_eq!(result.as_deref(), Ok(""));
    }

    #[test]
    fn test_html_escaping() {
        let proto = build_protocol("<div>{{content}}</div>");
        let state = r#"{"content": "<script>alert('xss')</script>"}"#;
        let result = render_to_string(&proto, state).expect("render should succeed");
        assert!(!result.contains("<script>"));
        assert!(result.contains("&lt;script&gt;"));
    }

    #[test]
    fn test_raw_signal() {
        let proto = build_protocol("<div>{{{content}}}</div>");
        let result = render_to_string(&proto, r#"{"content": "<b>bold</b>"}"#);
        assert_eq!(result.as_deref(), Ok("<div><b>bold</b></div>"));
    }

    #[test]
    fn test_invalid_json() {
        let proto = build_protocol("<p>hi</p>");
        let result = render_to_string(&proto, "NOT JSON");
        assert!(result.is_err());
    }

    #[test]
    fn test_nested_object_signal() {
        let proto = build_protocol("{{user.name}}");
        let result = render_to_string(&proto, r#"{"user": {"name": "Alice"}}"#);
        assert_eq!(result.as_deref(), Ok("Alice"));
    }

    #[test]
    fn test_invalid_wup2() {
        let result = render_to_string(&[0xFF, 0xFF, 0xFF], "{}");
        assert!(result.is_err());
    }

    /// Parse `html`, attach a sorted hydration `schema`, and encode to WUP2.
    fn build_projected_protocol(html: &str, schema: &[&str]) -> Vec<u8> {
        let mut parser = HtmlParser::new();
        parser.parse("index.html", html).expect("parse failed");
        let tokens = parser.take_tokens();
        let mut protocol = WebUIProtocol::with_tokens(parser.into_fragment_records(), tokens);
        protocol.fragments.insert(
            "client-card".to_string(),
            webui_protocol::FragmentList {
                fragments: vec![webui_protocol::WebUIFragment::raw("<p>client</p>")],
                contains_boundary: false,
            },
        );
        protocol
            .fragments
            .get_mut("index.html")
            .expect("index fragment should exist")
            .fragments
            .insert(1, webui_protocol::WebUIFragment::component("client-card"));
        protocol.initial_state_strategy = webui_protocol::InitialStateStrategy::Components as i32;
        protocol.components.insert(
            "client-card".to_string(),
            webui_protocol::ComponentData {
                hydration_mode: webui_protocol::StateProjectionMode::Keys as i32,
                hydration_keys: schema.iter().map(|key| (*key).to_string()).collect(),
                ..Default::default()
            },
        );
        protocol.to_bytes().expect("WUP2 encode failed")
    }

    /// Render protocol bytes with the WebUI hydration plugin so the `#webui-data`
    /// bootstrap block (and its projected state) is emitted — this mirrors the
    /// production `render(..., plugin = "webui")` path.
    fn render_with_webui_plugin(protocol_bytes: &[u8], state_json: &str) -> Result<String, String> {
        let protocol = HandlerProtocol::from_bytes(protocol_bytes).map_err(|e| e.to_string())?;
        let state: Value = serde_json::from_str(state_json).map_err(|e| e.to_string())?;

        let mut output = String::with_capacity(1024);
        struct StringWriter<'a> {
            output: &'a mut String,
        }
        impl ResponseWriter for StringWriter<'_> {
            fn write(&mut self, content: &str) -> webui_handler::Result<()> {
                self.output.push_str(content);
                Ok(())
            }
            fn end(&mut self) -> webui_handler::Result<()> {
                Ok(())
            }
        }
        let mut writer = StringWriter {
            output: &mut output,
        };
        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
        handler
            .render(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .map_err(|e| e.to_string())?;
        Ok(output)
    }

    #[test]
    fn render_projects_state_to_component_hydration_keys() {
        // Full document so the parser emits a `body_end` signal, which makes the
        // WebUI plugin emit the #webui-data bootstrap block.
        let bytes =
            build_projected_protocol("<html><body><p>{{kept}}</p></body></html>", &["kept"]);
        let out =
            render_with_webui_plugin(&bytes, r#"{"kept":"KEPT_VALUE","dropped":"DROPPED_VALUE"}"#)
                .expect("render should succeed");

        // Only the hydratable key reaches the bootstrap state block...
        assert!(
            out.contains(r#""kept":"KEPT_VALUE""#),
            "hydratable key missing from bootstrap state: {out}"
        );
        // ...the non-hydratable key is projected out entirely.
        assert!(
            !out.contains("DROPPED_VALUE"),
            "server-only value leaked: {out}"
        );
        assert!(
            !out.contains("dropped"),
            "server-only key name leaked: {out}"
        );
    }

    #[test]
    fn test_inspect_valid_protocol() {
        let proto = build_protocol("<h1>Hello {{name}}</h1>");
        let json = inspect(napi::bindgen_prelude::Buffer::from(proto)).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(parsed.get("fragments").is_some());
    }

    #[test]
    fn test_inspect_invalid_protocol() {
        let result = inspect(napi::bindgen_prelude::Buffer::from(vec![0xFF, 0xFF]));
        assert!(result.is_err());
    }

    #[test]
    fn inspect_preserves_invalid_protocol_error_contract() -> napi::Result<()> {
        let error = inspect(Buffer::from(vec![0xFF, 0xFF]))
            .err()
            .ok_or_else(|| NapiError::from_reason("invalid protocol was accepted"))?;
        assert_eq!(error.status, napi::Status::GenericFailure);
        assert_eq!(error.reason, "Inspect error: protocol error");
        Ok(())
    }

    #[test]
    fn test_protocol_tokens_empty() {
        let proto = build_protocol("<p>Hello</p>");
        let protocol = Protocol::new(Buffer::from(proto), None).unwrap();
        let tokens = protocol.tokens();
        assert!(tokens.is_empty());
    }

    #[test]
    fn test_protocol_tokens_returns_parsed_tokens() {
        // Build from a protocol that has CSS tokens via with_tokens constructor.
        let mut parser = HtmlParser::new();
        parser.parse("index.html", "<p>Hi</p>").expect("parse");
        let protocol = WebUIProtocol::with_tokens(
            parser.into_fragment_records(),
            vec![
                "colorBrandBackground".to_string(),
                "fontSizeBase300".to_string(),
            ],
        );
        let proto = protocol.to_bytes().expect("encode");
        let protocol = Protocol::new(Buffer::from(proto), None).unwrap();
        let tokens = protocol.tokens();
        assert_eq!(tokens, vec!["colorBrandBackground", "fontSizeBase300"]);
    }

    #[test]
    fn test_protocol_tokens_invalid_wup2() {
        let result = Protocol::new(Buffer::from(vec![0xFF, 0xFF]), None);
        assert!(result.is_err());
    }
}
