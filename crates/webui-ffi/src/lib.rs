// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

// FFI crate requires unsafe for C-compatible ABI boundary.
#![allow(unsafe_code)]

//! WebUI FFI (Foreign Function Interface) for interoperability with other languages.
//!
//! This crate provides C-compatible APIs for the WebUI handler to be used from languages
//! like Go, C#, Python, etc.
//!
//! Load a compiled protocol once with [`webui_protocol_create`], then reuse the
//! handle with [`webui_handler_render`] and the other protocol operations.
//!
//! ## Error Handling
//!
//! All functions that can fail return `NULL` on error. Call [`webui_last_error`] to
//! retrieve a human-readable error message. The error string is valid until the next
//! FFI call on the same thread (follows the POSIX `dlerror()` pattern).

use std::cell::RefCell;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_void};
use std::sync::Arc;
use webui_handler::plugin::fast_v2::FastV2HydrationPlugin;
use webui_handler::plugin::fast_v3::FastV3HydrationPlugin;
use webui_handler::plugin::webui::WebUIHydrationPlugin;
use webui_handler::{
    with_thread_local_tape, BoundaryDescriptor, BoundaryInstanceId, BoundaryKey, BoundaryMode,
    Protocol, RenderOptions, SessionOptions, StreamStatus, StreamingSession, WebUIHandler,
};

mod locale;
mod render_capacity;
pub use locale::{webui_locale_pack_create, webui_locale_pack_destroy, webui_locale_pack_t};
use render_capacity::RenderCapacityHint;

/// Opaque C handle for a loaded WebUI protocol.
#[allow(non_camel_case_types)]
pub type webui_protocol_t = c_void;

/// Opaque owned document returned by the full-document render functions.
#[allow(non_camel_case_types)]
pub type webui_render_t = c_void;

/// Borrowed options for one full-document render.
///
/// Strings are read only during [`webui_handler_render_with_options`].
#[repr(C)]
pub struct webui_render_options_t {
    /// Compiled entry identifier, as a non-null UTF-8 C string.
    pub entry_id: *const c_char,
    /// Encoded request path, as a non-null UTF-8 C string.
    pub request_path: *const c_char,
    /// Request-local CSP nonce. `NULL` inherits the handler's configured nonce;
    /// an empty UTF-8 C string disables it for this render.
    pub nonce: *const c_char,
}

// ---------------------------------------------------------------------------
// Thread-local error storage (POSIX dlerror() pattern)
// ---------------------------------------------------------------------------

thread_local! {
    /// Stores the last error message for the current thread.
    static LAST_ERROR: RefCell<Option<CString>> = const { RefCell::new(None) };
}

/// Record an error message so that `webui_last_error()` can return it.
fn set_last_error(msg: impl Into<String>) {
    let mut bytes = msg.into().into_bytes();
    if let Some(nul_pos) = bytes.iter().position(|byte| *byte == 0) {
        bytes.truncate(nul_pos);
    }

    // SAFETY: Any interior NUL byte was removed by truncating at its first position.
    let c_string = unsafe { CString::from_vec_unchecked(bytes) };
    LAST_ERROR.with(|cell| {
        cell.replace(Some(c_string));
    });
}

/// Clear any previously stored error.
fn clear_last_error() {
    LAST_ERROR.with(|cell| {
        cell.replace(None);
    });
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Opaque context wrapping a `WebUIHandler`.
struct HandlerContext {
    handler: Arc<WebUIHandler>,
    /// CSP nonce for inline `<script>` tags (set via `webui_handler_set_nonce`).
    nonce: Option<String>,
}

/// Opaque decoded protocol context shared across repeated host calls.
struct ProtocolContext {
    protocol: Arc<Protocol>,
    /// Output reservation for full renders of this protocol.
    render_capacity: RenderCapacityHint,
}

impl ProtocolContext {
    fn new(protocol: Protocol) -> Self {
        Self {
            protocol: Arc::new(protocol),
            render_capacity: RenderCapacityHint::default(),
        }
    }
}

/// Owns one rendered document and the bytes borrowed from it.
struct RenderResultContext {
    html: String,
}

webui_handler::define_string_response_writer!(StringResponseWriter, content);

// ---------------------------------------------------------------------------
// FFI: error reporting
// ---------------------------------------------------------------------------

/// Return the last error message, or `NULL` if no error has occurred.
///
/// The returned pointer is valid until the next FFI call **on the same thread**.
/// Callers **must not** free the returned pointer.
///
/// # Thread Safety
///
/// Each thread has its own independent error state.
#[no_mangle]
pub extern "C" fn webui_last_error() -> *const c_char {
    LAST_ERROR.with(|cell| {
        let borrow = cell.borrow();
        match borrow.as_ref() {
            Some(c_str) => c_str.as_ptr(),
            None => std::ptr::null(),
        }
    })
}

// ---------------------------------------------------------------------------
// FFI: handler lifecycle
// ---------------------------------------------------------------------------

/// Create a new WebUI handler instance.
///
/// Returns an opaque pointer that must be passed to other `webui_handler_*`
/// functions and eventually freed with [`webui_handler_destroy`].
#[no_mangle]
pub extern "C" fn webui_handler_create() -> *mut c_void {
    let handler = WebUIHandler::new();
    let context = Box::new(HandlerContext {
        handler: Arc::new(handler),
        nonce: None,
    });
    Box::into_raw(context) as *mut c_void
}

/// Create a new WebUI handler instance with a named plugin.
///
/// # Arguments
///
/// * `plugin_id` - Null-terminated UTF-8 string identifying the plugin.
///   Refer to the CLI/crate documentation for the current list of supported
///   identifiers.
///
/// # Returns
///
/// An opaque pointer that must be freed with [`webui_handler_destroy`],
/// or `NULL` on error (call [`webui_last_error`] for details).
///
/// # Safety
///
/// `plugin_id` must be a valid null-terminated UTF-8 string, or `NULL`.
#[no_mangle]
pub unsafe extern "C" fn webui_handler_create_with_plugin(plugin_id: *const c_char) -> *mut c_void {
    clear_last_error();

    let handler = if plugin_id.is_null() {
        WebUIHandler::new()
    } else {
        match CStr::from_ptr(plugin_id).to_str() {
            Ok("fast" | "fast-v2") => {
                WebUIHandler::with_plugin(|| Box::new(FastV2HydrationPlugin::new()))
            }
            Ok("fast-v3") => WebUIHandler::with_plugin(|| Box::new(FastV3HydrationPlugin::new())),
            Ok("webui") => WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new())),
            Ok(unknown) => {
                set_last_error(format!(
                    "unknown plugin: {unknown}. Use \"webui\", \"fast-v3\", \"fast-v2\", or \"fast\"."
                ));
                return std::ptr::null_mut();
            }
            Err(e) => {
                set_last_error(format!("invalid UTF-8 in plugin_id: {e}"));
                return std::ptr::null_mut();
            }
        }
    };

    let context = Box::new(HandlerContext {
        handler: Arc::new(handler),
        nonce: None,
    });
    Box::into_raw(context) as *mut c_void
}

/// Destroy a WebUI handler instance.
///
/// # Safety
///
/// `handler_ptr` must be a valid pointer returned by [`webui_handler_create`],
/// or `NULL` (in which case this function is a no-op).
#[no_mangle]
pub unsafe extern "C" fn webui_handler_destroy(handler_ptr: *mut c_void) {
    if !handler_ptr.is_null() {
        let _ = Box::from_raw(handler_ptr as *mut HandlerContext);
    }
}

/// Decode and index a WebUI protocol for repeated rendering.
///
/// The returned handle is thread-safe and must be released with
/// [`webui_protocol_destroy`].
///
/// # Safety
///
/// `protocol_data` must point to `protocol_len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn webui_protocol_create(
    protocol_data: *const u8,
    protocol_len: usize,
) -> *mut webui_protocol_t {
    clear_last_error();
    if protocol_data.is_null() {
        set_last_error("protocol_data is null");
        return std::ptr::null_mut();
    }

    match std::panic::catch_unwind(|| {
        // SAFETY: The caller guarantees that the input range is readable.
        let bytes = unsafe { std::slice::from_raw_parts(protocol_data, protocol_len) };
        match Protocol::from_bytes(bytes) {
            Ok(protocol) => {
                Box::into_raw(Box::new(ProtocolContext::new(protocol))) as *mut webui_protocol_t
            }
            Err(error) => {
                set_last_error(format!("failed to decode WUP2 protocol: {error}"));
                std::ptr::null_mut()
            }
        }
    }) {
        Ok(ptr) => ptr,
        Err(_) => {
            set_last_error("panic in webui_protocol_create");
            std::ptr::null_mut()
        }
    }
}

/// Destroy a loaded WebUI protocol handle.
///
/// # Safety
///
/// `protocol_ptr` must be a pointer returned by [`webui_protocol_create`] or
/// [`webui_protocol_create_from_shell`], or `NULL` for a no-op.
#[no_mangle]
pub unsafe extern "C" fn webui_protocol_destroy(protocol_ptr: *mut webui_protocol_t) {
    if !protocol_ptr.is_null() {
        // SAFETY: The caller guarantees this pointer came from
        // `webui_protocol_create` or `webui_protocol_create_from_shell` and has
        // not already been destroyed.
        let _ = unsafe { Box::from_raw(protocol_ptr as *mut ProtocolContext) };
    }
}

/// Create a sharded WebUI protocol handle from a `shell.<32-hex>.bin` envelope.
///
/// Destroy the returned handle with [`webui_protocol_destroy`]. Returns `NULL`
/// on error; call [`webui_last_error`] for details.
///
/// # Safety
///
/// `shell_data` must point to `shell_len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn webui_protocol_create_from_shell(
    shell_data: *const u8,
    shell_len: usize,
) -> *mut webui_protocol_t {
    clear_last_error();
    if shell_data.is_null() {
        set_last_error("shell_data is null");
        return std::ptr::null_mut();
    }

    match std::panic::catch_unwind(|| {
        // SAFETY: The caller guarantees that `shell_data..shell_data+shell_len` is readable.
        let bytes = unsafe { std::slice::from_raw_parts(shell_data, shell_len) };
        match Protocol::from_shell_bytes(bytes) {
            Ok(protocol) => {
                Box::into_raw(Box::new(ProtocolContext::new(protocol))) as *mut webui_protocol_t
            }
            Err(error) => {
                set_last_error(format!("failed to parse protocol shell: {error}"));
                std::ptr::null_mut()
            }
        }
    }) {
        Ok(ptr) => ptr,
        Err(_) => {
            set_last_error("panic in webui_protocol_create_from_shell");
            std::ptr::null_mut()
        }
    }
}

/// Verify 128-bit integrity digest (`mmh3-128`) + directory integrity and load
/// one shard binary into a sharded protocol handle (idempotent).
///
/// Returns `0` on success, or `-1` on error (inspect [`webui_last_error`]).
///
/// # Safety
///
/// * `protocol_ptr` must be a valid pointer returned by [`webui_protocol_create_from_shell`].
/// * `shard_data` must point to `shard_len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn webui_protocol_load_shard(
    protocol_ptr: *const webui_protocol_t,
    shard_id: u32,
    shard_data: *const u8,
    shard_len: usize,
) -> i32 {
    clear_last_error();
    if protocol_ptr.is_null() {
        set_last_error("protocol_ptr is null");
        return -1;
    }
    if shard_data.is_null() {
        set_last_error("shard_data is null");
        return -1;
    }

    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: Caller guarantees `protocol_ptr` is valid and `shard_data` is readable.
        let ctx = unsafe { &*(protocol_ptr as *const ProtocolContext) };
        let bytes = unsafe { std::slice::from_raw_parts(shard_data, shard_len) };
        match ctx.protocol.load_shard(shard_id, bytes) {
            Ok(()) => 0,
            Err(error) => {
                set_last_error(error.to_string());
                -1
            }
        }
    })) {
        Ok(code) => code,
        Err(_) => {
            set_last_error("panic in webui_protocol_load_shard");
            -1
        }
    }
}

/// Evict a resident non-shell shard from a sharded protocol handle.
///
/// Returns `1` if the shard was evicted, `0` if not loaded (or shell 0), or
/// `-1` if `protocol_ptr` is null.
///
/// # Safety
///
/// `protocol_ptr` must be a valid pointer returned by [`webui_protocol_create_from_shell`].
#[no_mangle]
pub unsafe extern "C" fn webui_protocol_evict_shard(
    protocol_ptr: *const webui_protocol_t,
    shard_id: u32,
) -> i32 {
    clear_last_error();
    if protocol_ptr.is_null() {
        set_last_error("protocol_ptr is null");
        return -1;
    }

    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: Caller guarantees `protocol_ptr` is valid.
        let ctx = unsafe { &*(protocol_ptr as *const ProtocolContext) };
        i32::from(ctx.protocol.evict_shard(shard_id))
    })) {
        Ok(code) => code,
        Err(_) => {
            set_last_error("panic in webui_protocol_evict_shard");
            -1
        }
    }
}

/// Return a JSON array of missing shard descriptors for `(entry_id, request_path)`
/// (`streaming != 0` uses conservative streaming preflight; `0` uses buffered mode).
///
/// Free the returned C string with [`webui_free`]. Returns `NULL` on error.
///
/// # Safety
///
/// * `protocol_ptr` must be a valid pointer returned by [`webui_protocol_create_from_shell`].
/// * `entry_id` and `request_path` must be valid null-terminated UTF-8 strings.
#[no_mangle]
pub unsafe extern "C" fn webui_protocol_missing_shards_for_route(
    protocol_ptr: *const webui_protocol_t,
    entry_id: *const c_char,
    request_path: *const c_char,
    streaming: i32,
) -> *mut c_char {
    clear_last_error();
    if protocol_ptr.is_null() || entry_id.is_null() || request_path.is_null() {
        set_last_error("protocol_ptr, entry_id, and request_path must be non-null");
        return std::ptr::null_mut();
    }

    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: Caller guarantees non-null valid pointers and null-terminated UTF-8 strings.
        let ctx = unsafe { &*(protocol_ptr as *const ProtocolContext) };
        let Ok(entry) = unsafe { CStr::from_ptr(entry_id) }.to_str() else {
            set_last_error("entry_id is not valid UTF-8");
            return std::ptr::null_mut();
        };
        let Ok(path) = unsafe { CStr::from_ptr(request_path) }.to_str() else {
            set_last_error("request_path is not valid UTF-8");
            return std::ptr::null_mut();
        };
        let mode = if streaming != 0 {
            webui_handler::ShardPlanMode::Streaming
        } else {
            webui_handler::ShardPlanMode::Buffered
        };
        let missing = match ctx.protocol.missing_shards_for_route(entry, path, mode) {
            Ok(list) => list,
            Err(error) => {
                set_last_error(error.to_string());
                return std::ptr::null_mut();
            }
        };
        let mut json = Vec::with_capacity(missing.len() * 128 + 2);
        json.push(b'[');
        for (idx, s) in missing.iter().enumerate() {
            if idx > 0 {
                json.push(b',');
            }
            json.extend_from_slice(br#"{"id":"#);
            webui_handler::write_json_u64(&mut json, u64::from(s.id));
            json.extend_from_slice(br#","name":"#);
            webui_handler::write_json_str(&mut json, s.name);
            json.extend_from_slice(br#","href":"#);
            webui_handler::write_json_str(&mut json, s.href);
            json.extend_from_slice(br#","contentHash":"#);
            webui_handler::write_json_str(&mut json, s.content_hash);
            json.extend_from_slice(br#","byteLength":"#);
            webui_handler::write_json_u64(&mut json, u64::from(s.byte_length));
            json.extend_from_slice(br#","dependsOn":["#);
            for (dep_idx, &dep) in s.depends_on.iter().enumerate() {
                if dep_idx > 0 {
                    json.push(b',');
                }
                webui_handler::write_json_u64(&mut json, u64::from(dep));
            }
            json.extend_from_slice(br#"],"recordCount":"#);
            webui_handler::write_json_u64(&mut json, u64::from(s.record_count));
            json.push(b'}');
        }
        json.push(b']');
        match CString::new(json) {
            Ok(cstr) => cstr.into_raw(),
            Err(_) => {
                set_last_error("missing shards JSON contained interior NUL byte");
                std::ptr::null_mut()
            }
        }
    })) {
        Ok(ptr) => ptr,
        Err(_) => {
            set_last_error("panic in webui_protocol_missing_shards_for_route");
            std::ptr::null_mut()
        }
    }
}

/// Set the CSP nonce for inline `<script>` tags on a handler instance.
///
/// When set, all subsequent renders via [`webui_handler_render`] will include
/// `nonce="VALUE"` on inline script tags and emit a
/// `<meta name="webui-nonce" content="VALUE">` tag in the `<head>`.
///
/// Pass `NULL` to clear a previously set nonce.
///
/// # Thread Safety
///
/// Concurrent render calls are supported after configuration. Callers must not
/// call `set_nonce` or destroy the handler concurrently with any operation on
/// the same `handler_ptr`.
///
/// # Safety
///
/// * `handler_ptr` must be a valid pointer returned by [`webui_handler_create`].
/// * `nonce` must be a valid null-terminated UTF-8 string, or `NULL`.
/// * Caller must ensure exclusive access to `handler_ptr` (no concurrent calls).
#[no_mangle]
pub unsafe extern "C" fn webui_handler_set_nonce(handler_ptr: *mut c_void, nonce: *const c_char) {
    clear_last_error();

    if handler_ptr.is_null() {
        set_last_error("handler_ptr is null");
        return;
    }

    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: caller guarantees handler_ptr is valid and exclusively owned.
        let context = &mut *(handler_ptr as *mut HandlerContext);

        if nonce.is_null() {
            context.nonce = None;
        } else {
            // SAFETY: caller guarantees nonce is a valid null-terminated string.
            match CStr::from_ptr(nonce).to_str() {
                Ok(s) => context.nonce = Some(s.to_string()),
                Err(e) => {
                    set_last_error(format!("invalid UTF-8 in nonce: {e}"));
                }
            }
        }
    })) {
        Ok(()) => {}
        Err(_) => {
            set_last_error("panic in webui_handler_set_nonce");
        }
    }
}

// ---------------------------------------------------------------------------
// FFI: protocol rendering
// ---------------------------------------------------------------------------

/// Render using a protocol previously returned by [`webui_protocol_create`].
///
/// Read the document with [`webui_render_bytes`] and release it with
/// [`webui_render_free`]. The rendered buffer is handed over as is,
/// without a terminator scan or copy. The handle owns the document, preserves
/// interior NUL bytes, and stays valid after the handler or protocol it was
/// rendered with is destroyed.
///
/// Returns `NULL` on error; call [`webui_last_error`] for details.
///
/// # Safety
///
/// * `handler_ptr` must be a valid handler pointer.
/// * `protocol_ptr` must be a valid loaded protocol pointer.
/// * String arguments must be valid null-terminated UTF-8.
#[no_mangle]
pub unsafe extern "C" fn webui_handler_render(
    handler_ptr: *mut c_void,
    protocol_ptr: *const webui_protocol_t,
    data_json: *const c_char,
    entry_id: *const c_char,
    request_path: *const c_char,
) -> *mut webui_render_t {
    let options = webui_render_options_t {
        entry_id,
        request_path,
        nonce: std::ptr::null(),
    };
    // SAFETY: The caller guarantees valid handles and strings, and options
    // remains alive until the synchronous render returns.
    unsafe { webui_handler_render_with_options(handler_ptr, protocol_ptr, data_json, &options) }
}

/// Render a document with request-scoped options, without changing the handler.
///
/// Concurrent calls may use different nonces on the same configured handler
/// and loaded protocol. The handler and protocol must not be changed or destroyed
/// while a render is active. Read and release the returned document with
/// [`webui_render_bytes`] and [`webui_render_free`].
///
/// Returns `NULL` on error; call [`webui_last_error`] for details.
///
/// # Safety
///
/// * Handles must be live pointers returned by their respective create functions.
/// * `data_json` must be a non-null, null-terminated UTF-8 string.
/// * `options` must be non-null and point to a readable [`webui_render_options_t`].
/// * All option strings must satisfy their documented contracts and remain valid
///   until this call returns.
#[no_mangle]
pub unsafe extern "C" fn webui_handler_render_with_options(
    handler_ptr: *mut c_void,
    protocol_ptr: *const webui_protocol_t,
    data_json: *const c_char,
    options: *const webui_render_options_t,
) -> *mut webui_render_t {
    // SAFETY: The caller upholds the render arguments' pointer contract.
    unsafe { render_document(handler_ptr, protocol_ptr, None, data_json, options) }
}

/// Render a localized document with a prepared server locale, separate from state.
/// Other request metadata and nonce options are unchanged. Use `webui_render_bytes`
/// and `webui_render_free` on success, or `webui_last_error` on `NULL`.
///
/// # Safety
///
/// Arguments must satisfy [`webui_handler_render_with_options`]. `locale_ptr`
/// must be a live handle from [`webui_locale_pack_create`] throughout this call.
#[no_mangle]
pub unsafe extern "C" fn webui_handler_render_with_locale(
    handler_ptr: *mut c_void,
    protocol_ptr: *const webui_protocol_t,
    locale_ptr: *const webui_locale_pack_t,
    data_json: *const c_char,
    options: *const webui_render_options_t,
) -> *mut webui_render_t {
    // SAFETY: All inputs, including the immutable locale handle, stay live until return.
    unsafe {
        render_document(
            handler_ptr,
            protocol_ptr,
            Some(locale_ptr),
            data_json,
            options,
        )
    }
}

unsafe fn render_document(
    handler_ptr: *mut c_void,
    protocol_ptr: *const webui_protocol_t,
    locale_ptr: Option<*const webui_locale_pack_t>,
    data_json: *const c_char,
    options: *const webui_render_options_t,
) -> *mut webui_render_t {
    clear_last_error();

    match std::panic::catch_unwind(|| {
        // SAFETY: Any supplied locale handle is shared only for this call.
        let Ok(pack) = (unsafe { locale::borrow(locale_ptr) }) else {
            return std::ptr::null_mut();
        };
        // SAFETY: The caller upholds this function's pointer contract.
        let Some(mut html) =
            (unsafe { render_full_document(handler_ptr, protocol_ptr, data_json, options, pack) })
        else {
            return std::ptr::null_mut();
        };
        // A capacity reserved for a much larger earlier render must not stay
        // allocated for as long as the host holds this smaller document.
        if html.capacity() / 2 > html.len() {
            html.shrink_to_fit();
        }
        Box::into_raw(Box::new(RenderResultContext { html })) as *mut webui_render_t
    }) {
        Ok(ptr) => ptr,
        Err(_) => {
            set_last_error("panic in webui_handler_render_with_options");
            std::ptr::null_mut()
        }
    }
}

/// Borrow a rendered document and write its length in bytes to `out_len`.
///
/// The returned UTF-8 bytes are borrowed from `result_ptr`, are not
/// NUL-terminated, and remain valid only until [`webui_render_free`].
/// They may be read for exactly `out_len` bytes. Returns `NULL` on error.
///
/// # Safety
///
/// * `result_ptr` must be a live result handle with no concurrent destroy.
/// * `out_len` must be non-null and writable.
#[no_mangle]
pub unsafe extern "C" fn webui_render_bytes(
    result_ptr: *const webui_render_t,
    out_len: *mut usize,
) -> *const u8 {
    clear_last_error();
    match std::panic::catch_unwind(|| {
        if result_ptr.is_null() || out_len.is_null() {
            set_last_error("result_ptr and out_len must not be null");
            return std::ptr::null();
        }
        // SAFETY: The caller guarantees a live result handle.
        let context = unsafe { &*(result_ptr as *const RenderResultContext) };
        // SAFETY: The caller guarantees `out_len` is writable.
        unsafe { *out_len = context.html.len() };
        context.html.as_ptr()
    }) {
        Ok(bytes) => bytes,
        Err(_) => {
            set_last_error("panic in webui_render_bytes");
            std::ptr::null()
        }
    }
}

/// Release a document returned by [`webui_handler_render`] or
/// [`webui_handler_render_with_options`].
///
/// Invalidates the pointer previously returned by [`webui_render_bytes`].
///
/// # Safety
///
/// `result_ptr` must be a pointer returned by either full-document render
/// function, or `NULL` for a no-op. A non-null pointer must not be used after
/// this call.
#[no_mangle]
pub unsafe extern "C" fn webui_render_free(result_ptr: *mut webui_render_t) {
    clear_last_error();
    if result_ptr.is_null() {
        return;
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: The caller guarantees this is one live owned result.
        drop(unsafe { Box::from_raw(result_ptr as *mut RenderResultContext) });
    }));
    if result.is_err() {
        set_last_error("panic in webui_render_free");
    }
}

/// Validate the shared full-render arguments and render one document.
///
/// Returns `None` after recording the failure for [`webui_last_error`].
///
/// # Safety
///
/// Non-null arguments must satisfy [`webui_handler_render_with_options`]'s contract.
unsafe fn render_full_document(
    handler_ptr: *mut c_void,
    protocol_ptr: *const webui_protocol_t,
    data_json: *const c_char,
    options: *const webui_render_options_t,
    locale: Option<&webui_handler::PreparedLocalePack>,
) -> Option<String> {
    if handler_ptr.is_null() || protocol_ptr.is_null() || data_json.is_null() || options.is_null() {
        set_last_error("one or more required arguments are null");
        return None;
    }

    // SAFETY: The caller guarantees the options pointer is readable.
    let options = unsafe { &*options };
    if options.entry_id.is_null() || options.request_path.is_null() {
        set_last_error("entry_id and request_path must not be null");
        return None;
    }
    // SAFETY: The caller guarantees both opaque pointers are valid.
    let context = unsafe { &*(handler_ptr as *const HandlerContext) };
    let protocol_context = unsafe { &*(protocol_ptr as *const ProtocolContext) };
    // SAFETY: The caller guarantees all string pointers are valid.
    unsafe { render_decoded_protocol(context, protocol_context, data_json, options, locale) }
}

unsafe fn render_decoded_protocol(
    context: &HandlerContext,
    protocol_context: &ProtocolContext,
    data_json: *const c_char,
    raw_options: &webui_render_options_t,
    locale: Option<&webui_handler::PreparedLocalePack>,
) -> Option<String> {
    // SAFETY: The caller validates all pointers before invoking this helper.
    let data_str = match unsafe { CStr::from_ptr(data_json) }.to_str() {
        Ok(s) => s,
        Err(e) => {
            set_last_error(format!("invalid UTF-8 in data_json: {e}"));
            return None;
        }
    };
    // SAFETY: The caller validates all pointers before invoking this helper.
    let entry_str = match unsafe { CStr::from_ptr(raw_options.entry_id) }.to_str() {
        Ok(s) => s,
        Err(e) => {
            set_last_error(format!("invalid UTF-8 in entry_id: {e}"));
            return None;
        }
    };
    // SAFETY: The caller validates all pointers before invoking this helper.
    let path_str = match unsafe { CStr::from_ptr(raw_options.request_path) }.to_str() {
        Ok(s) => s,
        Err(e) => {
            set_last_error(format!("invalid UTF-8 in request_path: {e}"));
            return None;
        }
    };

    // Render
    let mut options = RenderOptions::new(entry_str, path_str);
    options.locale_pack = locale;
    let nonce = if raw_options.nonce.is_null() {
        context.nonce.as_deref()
    } else {
        // SAFETY: The caller guarantees a valid C string for a non-null nonce.
        match unsafe { CStr::from_ptr(raw_options.nonce) }.to_str() {
            Ok(nonce) => Some(nonce),
            Err(error) => {
                set_last_error(format!("invalid UTF-8 in nonce: {error}"));
                return None;
            }
        }
    };
    if let Some(nonce) = nonce {
        options = options.with_nonce(nonce);
    }

    // An unknown entry fails before anything is written, so it must not
    // reserve a buffer sized from earlier successful renders.
    let capacity = if protocol_context.protocol.has_fragment(entry_str) {
        protocol_context.render_capacity.get()
    } else {
        0
    };
    match with_thread_local_tape(data_str, |tape| {
        let mut writer = StringResponseWriter::with_capacity(capacity);
        match context
            .handler
            .render(&protocol_context.protocol, tape, &options, &mut writer)
        {
            Ok(_) => {
                protocol_context
                    .render_capacity
                    .record(writer.content.len());
                Some(writer.content)
            }
            Err(e) => {
                set_last_error(format!("render failed: {e}"));
                None
            }
        }
    }) {
        Ok(outcome) => outcome,
        Err(e) => {
            set_last_error(format!("failed to parse data JSON: {e}"));
            None
        }
    }
}

// ---------------------------------------------------------------------------
// FFI: unified partial response
// ---------------------------------------------------------------------------

/// Produce a complete partial response using a loaded protocol handle.
///
/// # Safety
///
/// * `protocol_ptr` must be a valid pointer returned by [`webui_protocol_create`].
/// * All string pointers must be valid, non-null, null-terminated UTF-8.
#[no_mangle]
pub unsafe extern "C" fn webui_protocol_render_partial(
    protocol_ptr: *const webui_protocol_t,
    state_json: *const c_char,
    entry_id: *const c_char,
    request_path: *const c_char,
    inventory_hex: *const c_char,
) -> *mut c_char {
    let options = webui_render_options_t {
        entry_id,
        request_path,
        nonce: std::ptr::null(),
    };
    // SAFETY: The caller supplies live handles and strings; options is local to this call.
    unsafe { render_partial(protocol_ptr, None, state_json, &options, inventory_hex) }
}

/// Select lazy partial resources using the prepared locale, without sending
/// translations in state. Only `entry_id` and `request_path` are read from
/// `options`. Free the result with `webui_free`; on `NULL`, see `webui_last_error`.
///
/// # Safety
///
/// Both handles and the options structure must be live and readable for this
/// call. All required string arguments must be non-null, null-terminated UTF-8.
#[no_mangle]
pub unsafe extern "C" fn webui_protocol_render_partial_with_locale(
    protocol_ptr: *const webui_protocol_t,
    locale_ptr: *const webui_locale_pack_t,
    state_json: *const c_char,
    options: *const webui_render_options_t,
    inventory_hex: *const c_char,
) -> *mut c_char {
    // SAFETY: Both handles, options and strings are borrowed only during this call.
    unsafe {
        render_partial(
            protocol_ptr,
            Some(locale_ptr),
            state_json,
            options,
            inventory_hex,
        )
    }
}

unsafe fn render_partial(
    protocol_ptr: *const webui_protocol_t,
    locale_ptr: Option<*const webui_locale_pack_t>,
    state_json: *const c_char,
    options: *const webui_render_options_t,
    inventory_hex: *const c_char,
) -> *mut c_char {
    clear_last_error();

    match std::panic::catch_unwind(|| {
        // SAFETY: The caller guarantees non-null options are readable.
        let Some(options) = (unsafe { options.as_ref() }) else {
            set_last_error("options must not be null");
            return std::ptr::null_mut();
        };
        let (entry_id, request_path) = (options.entry_id, options.request_path);
        if protocol_ptr.is_null()
            || state_json.is_null()
            || entry_id.is_null()
            || request_path.is_null()
            || inventory_hex.is_null()
        {
            set_last_error("one or more required arguments are null");
            return std::ptr::null_mut();
        }

        // SAFETY: The caller guarantees that all opaque/string pointers are valid.
        let protocol_context = unsafe { &*(protocol_ptr as *const ProtocolContext) };
        let state_str = match unsafe { CStr::from_ptr(state_json) }.to_str() {
            Ok(value) => value,
            Err(error) => {
                set_last_error(format!("invalid UTF-8 in state_json: {error}"));
                return std::ptr::null_mut();
            }
        };
        let entry_str = match unsafe { CStr::from_ptr(entry_id) }.to_str() {
            Ok(value) => value,
            Err(error) => {
                set_last_error(format!("invalid UTF-8 in entry_id: {error}"));
                return std::ptr::null_mut();
            }
        };
        let request_path_str = match unsafe { CStr::from_ptr(request_path) }.to_str() {
            Ok(value) => value,
            Err(error) => {
                set_last_error(format!("invalid UTF-8 in request_path: {error}"));
                return std::ptr::null_mut();
            }
        };
        let inventory_str = match unsafe { CStr::from_ptr(inventory_hex) }.to_str() {
            Ok(value) => value,
            Err(error) => {
                set_last_error(format!("invalid UTF-8 in inventory_hex: {error}"));
                return std::ptr::null_mut();
            }
        };

        // SAFETY: Any supplied locale handle is shared only during this call.
        let Ok(pack) = (unsafe { locale::borrow(locale_ptr) }) else {
            return std::ptr::null_mut();
        };
        let mut render_options =
            RenderOptions::new(entry_str, request_path_str).with_style_inventory(inventory_str);
        render_options.locale_pack = pack;
        let output = match protocol_context
            .protocol
            .render_partial_json_with_options(state_str, &render_options)
        {
            Ok(value) => value,
            Err(error) => {
                set_last_error(format!("render_partial failed: {error}"));
                return std::ptr::null_mut();
            }
        };

        match CString::new(output) {
            Ok(value) => value.into_raw(),
            Err(error) => {
                set_last_error(format!("JSON output contains interior NUL byte: {error}"));
                std::ptr::null_mut()
            }
        }
    }) {
        Ok(ptr) => ptr,
        Err(_) => {
            set_last_error("panic in webui_protocol_render_partial");
            std::ptr::null_mut()
        }
    }
}

/// Free a string returned by a WebUI FFI function.
///
/// Only strings belong here. Opaque handles have their own release
/// functions: a document from [`webui_handler_render`] is released
/// with [`webui_render_free`], and a streaming session with
/// [`webui_streaming_session_destroy`]. Borrowed pointers in
/// [`webui_streaming_step_view_t`] and from [`webui_streaming_session_update`]
/// are owned by the session and must not be freed.
///
/// # Safety
///
/// `string_ptr` must be a pointer returned by a WebUI FFI function such as
/// [`webui_protocol_render_partial`], or `NULL`
/// (in which case this function is a no-op).
#[no_mangle]
pub unsafe extern "C" fn webui_free(string_ptr: *mut c_char) {
    if !string_ptr.is_null() {
        let _ = CString::from_raw(string_ptr);
    }
}

/// Extract CSS token names from a loaded protocol handle.
///
/// Returns a newline-delimited representation.
///
/// # Safety
///
/// * `protocol_ptr` must be a valid pointer returned by [`webui_protocol_create`].
/// * The returned pointer must be freed with [`webui_free`].
#[no_mangle]
pub unsafe extern "C" fn webui_protocol_tokens(
    protocol_ptr: *const webui_protocol_t,
) -> *mut c_char {
    clear_last_error();

    match std::panic::catch_unwind(|| {
        if protocol_ptr.is_null() {
            set_last_error("protocol_ptr is null");
            return std::ptr::null_mut();
        }

        // SAFETY: The caller guarantees protocol_ptr is a live loaded handle.
        let protocol_context = unsafe { &*(protocol_ptr as *const ProtocolContext) };
        let joined = protocol_context.protocol.tokens().join("\n");

        match CString::new(joined) {
            Ok(value) => value.into_raw(),
            Err(error) => {
                set_last_error(format!("token string contains null byte: {error}"));
                std::ptr::null_mut()
            }
        }
    }) {
        Ok(ptr) => ptr,
        Err(_) => {
            set_last_error("panic in webui_protocol_tokens");
            std::ptr::null_mut()
        }
    }
}

// ---------------------------------------------------------------------------
// FFI: host-driven streaming sessions
// ---------------------------------------------------------------------------

/// Opaque C handle for a host-driven progressive response.
#[allow(non_camel_case_types)]
pub type webui_streaming_session_t = c_void;

/// C-safe boundary mode value accepted by [`webui_streaming_session_resume`].
#[allow(non_camel_case_types)]
pub type webui_boundary_mode_t = u32;

/// Commit the boundary once and release its boundary-local roots.
pub const WEBUI_BOUNDARY_MODE_FINAL: webui_boundary_mode_t = 0;

/// Retain live roots until terminal so updates may target the boundary.
pub const WEBUI_BOUNDARY_MODE_UPDATABLE: webui_boundary_mode_t = 1;

/// C-safe boundary key discriminator returned in [`webui_streaming_step_view_t`].
#[allow(non_camel_case_types)]
pub type webui_boundary_key_type_t = u32;

/// The boundary declaration has no runtime key.
pub const WEBUI_BOUNDARY_KEY_NONE: webui_boundary_key_type_t = 0;

/// The boundary key is a UTF-8 string.
pub const WEBUI_BOUNDARY_KEY_STRING: webui_boundary_key_type_t = 1;

/// The boundary key is a finite JSON number.
pub const WEBUI_BOUNDARY_KEY_NUMBER: webui_boundary_key_type_t = 2;

/// Flat C-compatible view of one streaming session step.
///
/// All borrowed pointers (`bytes`, `boundary_owner`, `boundary_name`,
/// `boundary_key_string`) are NOT NUL-terminated and point directly into the
/// owning session's reusable buffers; they remain valid until the next call on
/// the same [`webui_streaming_session_t`] or [`webui_streaming_session_destroy`].
#[repr(C)]
#[allow(non_camel_case_types)]
pub struct webui_streaming_step_view_t {
    /// Borrowed HTML chunk bytes written by this step, or `NULL` when empty.
    pub bytes: *const u8,
    /// Exact byte length of `bytes`.
    pub bytes_len: usize,
    /// Borrowed UTF-8 owner template ID when `has_boundary` is true, else `NULL`.
    pub boundary_owner: *const c_char,
    /// Exact byte length of `boundary_owner`.
    pub boundary_owner_len: usize,
    /// Borrowed UTF-8 authored boundary name when `has_boundary` is true, else `NULL`.
    pub boundary_name: *const c_char,
    /// Exact byte length of `boundary_name`.
    pub boundary_name_len: usize,
    /// Borrowed UTF-8 string key when `boundary_key_type == WEBUI_BOUNDARY_KEY_STRING`, else `NULL`.
    pub boundary_key_string: *const c_char,
    /// Exact byte length of `boundary_key_string`.
    pub boundary_key_string_len: usize,
    /// Finite numeric key when `boundary_key_type == WEBUI_BOUNDARY_KEY_NUMBER`, else `0.0`.
    pub boundary_key_number: f64,
    /// Response-local occurrence ID passed to `resume`, `resume_current`, and `update`.
    pub boundary_instance_id: u32,
    /// Build-local declaration ID.
    pub boundary_declaration_id: u32,
    /// Key discriminator (`WEBUI_BOUNDARY_KEY_*`).
    pub boundary_key_type: webui_boundary_key_type_t,
    /// True once the document tail and terminal record have been emitted.
    pub done: bool,
    /// True when this step stopped at a pending `<boundary>` occurrence.
    pub has_boundary: bool,
    /// True when the pending boundary may be deferred out of order via `advance`.
    pub boundary_deferrable: bool,
}

/// Owns one progressive response and its most recent boundary descriptor between host calls.
struct StreamingSessionContext {
    session: StreamingSession,
    last_boundary: Option<BoundaryDescriptor>,
}

/// Open a host-driven progressive response for a streaming entry.
///
/// Unlike [`webui_handler_render`], which produces the whole document in one
/// call, the returned session advances through [`webui_streaming_session_start`],
/// [`webui_streaming_session_resume`], and [`webui_streaming_session_advance`]
/// so the host owns the socket, write order, and backpressure. Any nonce
/// previously set with
/// [`webui_handler_set_nonce`] is captured for the life of the session.
///
/// Returns `NULL` on error; call [`webui_last_error`] for details. The handle
/// must be released with [`webui_streaming_session_destroy`].
///
/// # Thread Safety
///
/// A session is **not** thread-safe. Drive one session from one thread at a
/// time. Independent sessions may run concurrently on the same handler and
/// protocol.
///
/// # Safety
///
/// * `handler_ptr` must be a valid pointer from [`webui_handler_create`].
/// * `protocol_ptr` must be a valid pointer from [`webui_protocol_create`].
/// * `entry_id` and `request_path` must be non-null, null-terminated UTF-8.
#[no_mangle]
pub unsafe extern "C" fn webui_streaming_session_create(
    handler_ptr: *mut c_void,
    protocol_ptr: *const webui_protocol_t,
    entry_id: *const c_char,
    request_path: *const c_char,
) -> *mut webui_streaming_session_t {
    // SAFETY: The caller supplies live handles and strings.
    unsafe { create_streaming_session(handler_ptr, protocol_ptr, None, entry_id, request_path) }
}

/// Open a progressive response with a prepared server locale. The session
/// retains the pack until destroyed; later state cannot switch languages.
/// Returns `NULL` on error; see `webui_last_error`.
///
/// # Safety
///
/// Arguments must satisfy [`webui_streaming_session_create`]. `locale_ptr`
/// must be a live handle from [`webui_locale_pack_create`] until this call returns.
#[no_mangle]
pub unsafe extern "C" fn webui_streaming_session_create_with_locale(
    handler_ptr: *mut c_void,
    protocol_ptr: *const webui_protocol_t,
    locale_ptr: *const webui_locale_pack_t,
    entry_id: *const c_char,
    request_path: *const c_char,
) -> *mut webui_streaming_session_t {
    // SAFETY: All handles and strings remain live until the session takes its own references.
    unsafe {
        create_streaming_session(
            handler_ptr,
            protocol_ptr,
            Some(locale_ptr),
            entry_id,
            request_path,
        )
    }
}

unsafe fn create_streaming_session(
    handler_ptr: *mut c_void,
    protocol_ptr: *const webui_protocol_t,
    locale_ptr: Option<*const webui_locale_pack_t>,
    entry_id: *const c_char,
    request_path: *const c_char,
) -> *mut webui_streaming_session_t {
    clear_last_error();

    match std::panic::catch_unwind(|| {
        if handler_ptr.is_null()
            || protocol_ptr.is_null()
            || entry_id.is_null()
            || request_path.is_null()
        {
            set_last_error("one or more required arguments are null");
            return std::ptr::null_mut();
        }

        // SAFETY: The caller guarantees both opaque pointers are live.
        let handler_context = unsafe { &*(handler_ptr as *const HandlerContext) };
        let protocol_context = unsafe { &*(protocol_ptr as *const ProtocolContext) };

        // SAFETY: The caller guarantees both strings are valid and terminated.
        let Some(entry) = (unsafe { utf8_arg(entry_id, "entry_id") }) else {
            return std::ptr::null_mut();
        };
        // SAFETY: The caller guarantees both strings are valid and terminated.
        let Some(path) = (unsafe { utf8_arg(request_path, "request_path") }) else {
            return std::ptr::null_mut();
        };

        let mut options = SessionOptions::new(entry, path);
        options.nonce = handler_context.nonce.clone();
        // SAFETY: The caller keeps the pack alive until we have cloned its shared storage.
        let Ok(pack) = (unsafe { locale::borrow(locale_ptr) }) else {
            return std::ptr::null_mut();
        };
        options.locale_pack = pack.cloned();

        match StreamingSession::new(
            Arc::clone(&handler_context.handler),
            Arc::clone(&protocol_context.protocol),
            options,
        ) {
            Ok(session) => Box::into_raw(Box::new(StreamingSessionContext {
                session,
                last_boundary: None,
            })) as *mut webui_streaming_session_t,
            Err(error) => {
                set_last_error(error.to_string());
                std::ptr::null_mut()
            }
        }
    }) {
        Ok(ptr) => ptr,
        Err(_) => {
            set_last_error("panic in webui_streaming_session_create");
            std::ptr::null_mut()
        }
    }
}

/// Release a streaming session handle.
///
/// Safe to call on an unfinished session; any buffered bytes are dropped.
///
/// # Safety
///
/// `session_ptr` must be a pointer returned by
/// [`webui_streaming_session_create`], or `NULL` for a no-op. It must not be
/// used again afterwards.
#[no_mangle]
pub unsafe extern "C" fn webui_streaming_session_destroy(
    session_ptr: *mut webui_streaming_session_t,
) {
    clear_last_error();
    if session_ptr.is_null() {
        return;
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: The caller guarantees this pointer came from
        // `webui_streaming_session_create` and has not already been destroyed.
        drop(unsafe { Box::from_raw(session_ptr as *mut StreamingSessionContext) });
    }));
    if result.is_err() {
        set_last_error("panic in webui_streaming_session_destroy");
    }
}

/// Render until the first runtime boundary occurrence or terminal completion.
///
/// On success, populates `out_step` with borrowed pointers valid until the next
/// call on `session_ptr` or [`webui_streaming_session_destroy`] and returns
/// `true`. Returns `false` on error with details in [`webui_last_error`].
///
/// # Safety
///
/// * `session_ptr` must be a live session handle with no concurrent operation.
/// * `state_json` must be non-null, null-terminated UTF-8 and remain readable
///   for this call.
/// * `out_step` must be non-null and writable.
#[no_mangle]
pub unsafe extern "C" fn webui_streaming_session_start(
    session_ptr: *mut webui_streaming_session_t,
    state_json: *const c_char,
    out_step: *mut webui_streaming_step_view_t,
) -> bool {
    clear_last_error();
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if session_ptr.is_null() || state_json.is_null() || out_step.is_null() {
            set_last_error("session_ptr, state_json, and out_step must not be null");
            return false;
        }
        // SAFETY: The caller guarantees exclusive access to a live session.
        let context = unsafe { &mut *(session_ptr as *mut StreamingSessionContext) };
        // SAFETY: The caller guarantees the string is readable and terminated.
        let Some(text) = (unsafe { utf8_arg(state_json, "state_json") }) else {
            return false;
        };
        let state = match webui_handler::OwnedJsonTape::parse_str(text) {
            Ok(tape) => Arc::new(tape),
            Err(error) => {
                set_last_error(format!("failed to parse state_json: {error}"));
                return false;
            }
        };
        match context.session.start_tape_in_place(state) {
            Ok(status) => {
                // SAFETY: The caller guarantees `out_step` is writable.
                unsafe { populate_step_view(context, status, out_step) }
            }
            Err(error) => {
                set_last_error(error.to_string());
                false
            }
        }
    })) {
        Ok(ok) => ok,
        Err(_) => {
            set_last_error("panic in webui_streaming_session_start");
            false
        }
    }
}

/// Commit the pending or deferred occurrence through its checkpoint and stop.
///
/// `mode` must be [`WEBUI_BOUNDARY_MODE_FINAL`] or
/// [`WEBUI_BOUNDARY_MODE_UPDATABLE`]. On success, populates `out_step` with
/// borrowed pointers valid until the next call on `session_ptr` or
/// [`webui_streaming_session_destroy`] and returns `true`.
///
/// # Safety
///
/// * `session_ptr` must be a live session handle with no concurrent operation.
/// * `state_json` must be non-null, null-terminated UTF-8 and remain readable
///   for this call.
/// * `out_step` must be non-null and writable.
#[no_mangle]
pub unsafe extern "C" fn webui_streaming_session_resume(
    session_ptr: *mut webui_streaming_session_t,
    instance_id: u32,
    state_json: *const c_char,
    mode: webui_boundary_mode_t,
    out_step: *mut webui_streaming_step_view_t,
) -> bool {
    clear_last_error();
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if session_ptr.is_null() || state_json.is_null() || out_step.is_null() {
            set_last_error("session_ptr, state_json, and out_step must not be null");
            return false;
        }
        let Some(mode) = streaming_boundary_mode(mode) else {
            return false;
        };
        // SAFETY: The caller guarantees exclusive access to a live session.
        let context = unsafe { &mut *(session_ptr as *mut StreamingSessionContext) };
        // SAFETY: The caller guarantees the string is readable and terminated.
        let Some(text) = (unsafe { utf8_arg(state_json, "state_json") }) else {
            return false;
        };
        let step_result = with_thread_local_tape(text, |tape| {
            context.session.resume_borrowed_tape_in_place(
                BoundaryInstanceId::from_raw(instance_id),
                *tape,
                mode,
            )
        });
        let status = match step_result {
            Ok(Ok(status)) => status,
            Ok(Err(error)) => {
                set_last_error(error.to_string());
                return false;
            }
            Err(error) => {
                set_last_error(format!("failed to parse state_json: {error}"));
                return false;
            }
        };
        // SAFETY: The caller guarantees `out_step` is writable.
        unsafe { populate_step_view(context, status, out_step) }
    })) {
        Ok(ok) => ok,
        Err(_) => {
            set_last_error("panic in webui_streaming_session_resume");
            false
        }
    }
}

/// Commit the pending or deferred occurrence against the session's retained state.
///
/// `mode` must be [`WEBUI_BOUNDARY_MODE_FINAL`] or
/// [`WEBUI_BOUNDARY_MODE_UPDATABLE`]. On success, populates `out_step` with
/// borrowed pointers valid until the next call on `session_ptr` or
/// [`webui_streaming_session_destroy`] and returns `true`.
///
/// # Safety
///
/// * `session_ptr` must be a live session handle with no concurrent operation.
/// * `out_step` must be non-null and writable.
#[no_mangle]
pub unsafe extern "C" fn webui_streaming_session_resume_current(
    session_ptr: *mut webui_streaming_session_t,
    instance_id: u32,
    mode: webui_boundary_mode_t,
    out_step: *mut webui_streaming_step_view_t,
) -> bool {
    clear_last_error();
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if session_ptr.is_null() || out_step.is_null() {
            set_last_error("session_ptr and out_step must not be null");
            return false;
        }
        let Some(mode) = streaming_boundary_mode(mode) else {
            return false;
        };
        // SAFETY: The caller guarantees exclusive access to a live session.
        let context = unsafe { &mut *(session_ptr as *mut StreamingSessionContext) };
        match context
            .session
            .resume_current_in_place(BoundaryInstanceId::from_raw(instance_id), mode)
        {
            Ok(status) => {
                // SAFETY: The caller guarantees `out_step` is writable.
                unsafe { populate_step_view(context, status, out_step) }
            }
            Err(error) => {
                set_last_error(error.to_string());
                false
            }
        }
    })) {
        Ok(ok) => ok,
        Err(_) => {
            set_last_error("panic in webui_streaming_session_resume_current");
            false
        }
    }
}

/// Return the number of deferred boundary occurrences still awaiting resume.
///
/// Returns `0` and sets [`webui_last_error`] when `session_ptr` is `NULL`.
///
/// # Safety
///
/// `session_ptr` must be a live session handle with no concurrent mutation.
#[no_mangle]
pub unsafe extern "C" fn webui_streaming_session_deferred_count(
    session_ptr: *const webui_streaming_session_t,
) -> usize {
    clear_last_error();
    match std::panic::catch_unwind(|| {
        if session_ptr.is_null() {
            set_last_error("session_ptr must not be null");
            return 0;
        }
        // SAFETY: The caller guarantees a live session handle.
        let context = unsafe { &*(session_ptr as *const StreamingSessionContext) };
        context.session.deferred_count()
    }) {
        Ok(count) => count,
        Err(_) => {
            set_last_error("panic in webui_streaming_session_deferred_count");
            0
        }
    }
}

/// Advance past a committed boundary, defer a pending boundary out of order,
/// or emit the terminal record once all deferred boundaries have resumed.
///
/// On success, populates `out_step` with borrowed pointers valid until the next
/// call on `session_ptr` or [`webui_streaming_session_destroy`] and returns
/// `true`.
///
/// # Safety
///
/// * `session_ptr` must be a live session handle with no concurrent operation.
/// * `out_step` must be non-null and writable.
#[no_mangle]
pub unsafe extern "C" fn webui_streaming_session_advance(
    session_ptr: *mut webui_streaming_session_t,
    out_step: *mut webui_streaming_step_view_t,
) -> bool {
    clear_last_error();
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if session_ptr.is_null() || out_step.is_null() {
            set_last_error("session_ptr and out_step must not be null");
            return false;
        }
        // SAFETY: The caller guarantees exclusive access to a live session.
        let context = unsafe { &mut *(session_ptr as *mut StreamingSessionContext) };
        match context.session.advance_in_place() {
            Ok(status) => {
                // SAFETY: The caller guarantees `out_step` is writable.
                unsafe { populate_step_view(context, status, out_step) }
            }
            Err(error) => {
                set_last_error(error.to_string());
                false
            }
        }
    })) {
        Ok(ok) => ok,
        Err(_) => {
            set_last_error("panic in webui_streaming_session_advance");
            false
        }
    }
}

/// Emit a projected state patch for a committed updatable occurrence.
///
/// On success, writes borrowed patch bytes and their exact length into
/// `out_bytes` and `out_len` (valid until the next call on `session_ptr` or
/// [`webui_streaming_session_destroy`]) and returns `true`. The caller must
/// NOT pass `*out_bytes` to [`webui_free`]. On failure, returns `false` and
/// leaves `out_bytes`/`out_len` untouched; call [`webui_last_error`] for details.
///
/// # Safety
///
/// * `session_ptr` must be a live session handle with no concurrent operation.
/// * `patch_json` must be non-null, null-terminated UTF-8 and remain readable
///   for this call.
/// * `out_bytes` and `out_len` must be non-null and writable.
#[no_mangle]
pub unsafe extern "C" fn webui_streaming_session_update(
    session_ptr: *mut webui_streaming_session_t,
    instance_id: u32,
    patch_json: *const c_char,
    out_bytes: *mut *const u8,
    out_len: *mut usize,
) -> bool {
    clear_last_error();
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if session_ptr.is_null() || patch_json.is_null() || out_bytes.is_null() || out_len.is_null()
        {
            set_last_error("session_ptr, patch_json, out_bytes, and out_len must not be null");
            return false;
        }
        // SAFETY: The caller guarantees exclusive access to the live session.
        let context = unsafe { &mut *(session_ptr as *mut StreamingSessionContext) };
        // SAFETY: The caller guarantees the string is readable and terminated.
        let Some(text) = (unsafe { utf8_arg(patch_json, "patch_json") }) else {
            return false;
        };
        let update_result = with_thread_local_tape(text, |tape| {
            context
                .session
                .update_borrowed_tape_in_place(BoundaryInstanceId::from_raw(instance_id), *tape)
        });
        match update_result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                set_last_error(error.to_string());
                return false;
            }
            Err(error) => {
                set_last_error(format!("failed to parse patch_json: {error}"));
                return false;
            }
        }
        let bytes = context.session.last_bytes();
        // SAFETY: The caller guarantees `out_bytes` and `out_len` are writable.
        unsafe {
            *out_bytes = if bytes.is_empty() {
                std::ptr::null()
            } else {
                bytes.as_ptr()
            };
            *out_len = bytes.len();
        }
        true
    })) {
        Ok(ok) => ok,
        Err(_) => {
            set_last_error("panic in webui_streaming_session_update");
            false
        }
    }
}

/// Populate `out_step` from the session's in-place byte buffer and `status`.
///
/// # Safety
///
/// `out_step` must be non-null and writable.
unsafe fn populate_step_view(
    context: &mut StreamingSessionContext,
    status: StreamStatus,
    out_step: *mut webui_streaming_step_view_t,
) -> bool {
    context.last_boundary = status.boundary;
    let bytes = context.session.last_bytes();
    let mut view = webui_streaming_step_view_t {
        bytes: if bytes.is_empty() {
            std::ptr::null()
        } else {
            bytes.as_ptr()
        },
        bytes_len: bytes.len(),
        boundary_owner: std::ptr::null(),
        boundary_owner_len: 0,
        boundary_name: std::ptr::null(),
        boundary_name_len: 0,
        boundary_key_string: std::ptr::null(),
        boundary_key_string_len: 0,
        boundary_key_number: 0.0,
        boundary_instance_id: 0,
        boundary_declaration_id: 0,
        boundary_key_type: WEBUI_BOUNDARY_KEY_NONE,
        done: status.done,
        has_boundary: false,
        boundary_deferrable: false,
    };
    if let Some(boundary) = context.last_boundary.as_ref() {
        view.has_boundary = true;
        view.boundary_instance_id = boundary.instance_id.raw();
        view.boundary_declaration_id = boundary.declaration_id;
        view.boundary_deferrable = boundary.deferrable;
        view.boundary_owner = boundary.owner.as_ptr().cast();
        view.boundary_owner_len = boundary.owner.len();
        view.boundary_name = boundary.name.as_ptr().cast();
        view.boundary_name_len = boundary.name.len();
        match boundary.key.as_ref() {
            None => {
                view.boundary_key_type = WEBUI_BOUNDARY_KEY_NONE;
            }
            Some(BoundaryKey::String(s)) => {
                view.boundary_key_type = WEBUI_BOUNDARY_KEY_STRING;
                view.boundary_key_string = s.as_ptr().cast();
                view.boundary_key_string_len = s.len();
            }
            Some(BoundaryKey::Number(n)) => {
                let Some(num) = n.as_f64() else {
                    set_last_error("pending boundary key cannot be represented as a finite number");
                    return false;
                };
                view.boundary_key_type = WEBUI_BOUNDARY_KEY_NUMBER;
                view.boundary_key_number = num;
            }
        }
    }
    // SAFETY: The caller guarantees `out_step` is non-null and writable.
    unsafe { *out_step = view };
    true
}

fn streaming_boundary_mode(mode: webui_boundary_mode_t) -> Option<BoundaryMode> {
    match mode {
        WEBUI_BOUNDARY_MODE_FINAL => Some(BoundaryMode::Final),
        WEBUI_BOUNDARY_MODE_UPDATABLE => Some(BoundaryMode::Updatable),
        _ => {
            set_last_error(format!(
                "invalid boundary mode {mode}; expected WEBUI_BOUNDARY_MODE_FINAL (0) \
                 or WEBUI_BOUNDARY_MODE_UPDATABLE (1)"
            ));
            None
        }
    }
}

/// Borrow a C string argument as UTF-8, recording an actionable error on failure.
///
/// # Safety
///
/// `value` must be non-null, null-terminated, and live for the returned borrow.
unsafe fn utf8_arg<'a>(value: *const c_char, name: &str) -> Option<&'a str> {
    // SAFETY: The caller guarantees the pointer is valid and terminated.
    match unsafe { CStr::from_ptr(value) }.to_str() {
        Ok(text) => Some(text),
        Err(error) => {
            set_last_error(format!("invalid UTF-8 in {name}: {error}"));
            None
        }
    }
}
