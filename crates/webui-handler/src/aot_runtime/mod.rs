// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Runtime support helpers used by `microsoft-webui-codegen-rust` generated SSR modules.
//!
//! This module is hidden from public API docs and is consumed only by code
//! generated via `webui_codegen_rust::Codegen` (and by the code generator itself
//! at build time via [`codegen`]).

#[cfg(feature = "compiler-ir")]
pub mod codegen;
pub mod routes;
pub mod typed;

use serde::Serialize;

pub use serde_json::Value as JsonValue;

pub use crate::i18n::{reject_state_pack, require_locale, PreparedLocalePack};
pub use crate::{
    append_attribute_to_bytes, append_attribute_to_string, append_boolean_attribute_to_bytes,
    append_boolean_attribute_to_string, append_component_style_link_to_string,
    append_escaped_to_bytes, append_escaped_to_string, encode_safe,
    plugin::webui::WebUIHydrationPlugin, serde_json_preserves_order, BoundaryDescriptor,
    BoundaryInstanceId, BoundaryKey, BoundaryMode, FlushWriter, HandlerError, JsonTape,
    MpaNavigationConfig, OwnedJsonTape, Protocol, RenderOptions, ResponseWriter, Result,
    SessionOptions, StateArrayRef, StateKind, StateObject, StateObjectRef, StateRef, StateSeq,
    StateSource, StreamStatus, StreamStep, StreamingResponse, StreamingState, WebUIHandler,
    STATE_INJECT_KEY,
};
pub use webui_state::{format_i64_bytes, format_u64_bytes};

/// Pointer-sized (`8`-byte on 64-bit) result alias used across internal
/// generated AOT functions (`render_entry_*`, `render_comp_*`, `render_sub_*`)
/// so non-inlined `?` boundaries pass a single register instead of 32 bytes.
pub type AotResult<T> = std::result::Result<T, Box<HandlerError>>;

const _: () = assert!(std::mem::size_of::<AotResult<()>>() == std::mem::size_of::<usize>());

/// Monomorphic byte-buffer sink used by AOT `render_to_bytes` / `render_into_bytes`.
pub struct BytesSink<'a>(pub &'a mut Vec<u8>);

impl ResponseWriter for BytesSink<'_> {
    #[inline]
    fn reserve(&mut self, additional: usize) {
        self.0.reserve(additional);
    }

    #[inline]
    fn write(&mut self, content: &str) -> Result<()> {
        self.0.extend_from_slice(content.as_bytes());
        Ok(())
    }

    #[inline]
    fn write_u64(&mut self, value: u64) -> Result<()> {
        let mut buf = [0u8; 20];
        self.0.extend_from_slice(format_u64_bytes(value, &mut buf));
        Ok(())
    }

    #[inline]
    fn write_i64(&mut self, value: i64) -> Result<()> {
        let mut buf = [0u8; 21];
        self.0.extend_from_slice(format_i64_bytes(value, &mut buf));
        Ok(())
    }

    #[inline]
    fn write_escaped(&mut self, content: &str) -> Result<()> {
        append_escaped_to_bytes(self.0, content);
        Ok(())
    }

    #[inline]
    fn write_escaped_attribute(&mut self, name: &str, value: &str) -> Result<()> {
        self.0.reserve(name.len() + value.len() + 4);
        self.0.push(b' ');
        self.0.extend_from_slice(name.as_bytes());
        self.0.extend_from_slice(b"=\"");
        append_escaped_to_bytes(self.0, value);
        self.0.push(b'"');
        Ok(())
    }

    #[inline]
    fn write_attribute(&mut self, name: &str, value: &str) -> Result<()> {
        self.0.reserve(name.len() + value.len() + 4);
        append_attribute_to_bytes(self.0, name, value);
        Ok(())
    }

    #[inline]
    fn write_prefixed_escaped_attribute(&mut self, prefix: &str, value: &str) -> Result<()> {
        self.0.reserve(prefix.len() + value.len() + 1);
        self.0.extend_from_slice(prefix.as_bytes());
        append_escaped_to_bytes(self.0, value);
        self.0.push(b'"');
        Ok(())
    }

    #[inline]
    fn write_prefixed_attribute(&mut self, prefix: &str, value: &str) -> Result<()> {
        self.0.reserve(prefix.len() + value.len() + 1);
        self.0.extend_from_slice(prefix.as_bytes());
        self.0.extend_from_slice(value.as_bytes());
        self.0.push(b'"');
        Ok(())
    }

    #[inline]
    fn write_boolean_attribute(&mut self, name: &str) -> Result<()> {
        append_boolean_attribute_to_bytes(self.0, name);
        Ok(())
    }

    #[inline]
    fn write_component_style_link(
        &mut self,
        base: Option<&str>,
        href: &str,
        resource: &str,
    ) -> Result<()> {
        self.0
            .extend_from_slice(b"<link rel=\"stylesheet\" href=\"");
        if let Some(base) = base {
            append_escaped_to_bytes(self.0, base);
        }
        append_escaped_to_bytes(self.0, href);
        self.0.extend_from_slice(b"\" data-webui-resource=\"");
        append_escaped_to_bytes(self.0, resource);
        self.0
            .extend_from_slice(b"\" data-webui-strategy=\"link\">");
        Ok(())
    }

    #[inline]
    fn write_raw_utf8_bytes(&mut self, bytes: &[u8]) -> Option<Result<()>> {
        self.0.extend_from_slice(bytes);
        Some(Ok(()))
    }

    #[inline]
    fn as_byte_buf_mut(&mut self) -> Option<&mut Vec<u8>> {
        Some(self.0)
    }

    #[inline]
    fn end(&mut self) -> Result<()> {
        Ok(())
    }
}

/// Monomorphic string-buffer sink used by AOT `render_to_string` / `render_into_string`.
pub struct StringSink<'a>(pub &'a mut String);

impl ResponseWriter for StringSink<'_> {
    #[inline]
    fn as_string_mut(&mut self) -> Option<&mut String> {
        Some(self.0)
    }

    #[inline]
    fn reserve(&mut self, additional: usize) {
        self.0.reserve(additional);
    }

    #[inline]
    fn write(&mut self, content: &str) -> Result<()> {
        self.0.push_str(content);
        Ok(())
    }

    #[inline]
    fn write_escaped(&mut self, content: &str) -> Result<()> {
        append_escaped_to_string(self.0, content);
        Ok(())
    }

    #[inline]
    fn write_escaped_attribute(&mut self, name: &str, value: &str) -> Result<()> {
        self.0.reserve(name.len() + value.len() + 4);
        self.0.push(' ');
        self.0.push_str(name);
        self.0.push_str("=\"");
        append_escaped_to_string(self.0, value);
        self.0.push('"');
        Ok(())
    }

    #[inline]
    fn write_attribute(&mut self, name: &str, value: &str) -> Result<()> {
        self.0.reserve(name.len() + value.len() + 4);
        append_attribute_to_string(self.0, name, value);
        Ok(())
    }

    #[inline]
    fn write_prefixed_escaped_attribute(&mut self, prefix: &str, value: &str) -> Result<()> {
        self.0.reserve(prefix.len() + value.len() + 1);
        self.0.push_str(prefix);
        append_escaped_to_string(self.0, value);
        self.0.push('"');
        Ok(())
    }

    #[inline]
    fn write_prefixed_attribute(&mut self, prefix: &str, value: &str) -> Result<()> {
        self.0.reserve(prefix.len() + value.len() + 1);
        self.0.push_str(prefix);
        self.0.push_str(value);
        self.0.push('"');
        Ok(())
    }

    #[inline]
    fn write_boolean_attribute(&mut self, name: &str) -> Result<()> {
        append_boolean_attribute_to_string(self.0, name);
        Ok(())
    }

    #[inline]
    fn write_component_style_link(
        &mut self,
        base: Option<&str>,
        href: &str,
        resource: &str,
    ) -> Result<()> {
        append_component_style_link_to_string(self.0, base, href, resource);
        Ok(())
    }

    #[inline]
    fn end(&mut self) -> Result<()> {
        Ok(())
    }
}

/// Bridges a generic `W: ResponseWriter + ?Sized` to `&mut dyn ResponseWriter`
/// for cold, once-per-request helpers such as `#webui-data` state serialization.
pub(crate) struct DynWriterBridge<'a, W: ResponseWriter + ?Sized>(pub(crate) &'a mut W);

impl<W: ResponseWriter + ?Sized> ResponseWriter for DynWriterBridge<'_, W> {
    #[inline]
    fn reserve(&mut self, additional: usize) {
        self.0.reserve(additional);
    }

    #[inline]
    fn write(&mut self, content: &str) -> Result<()> {
        self.0.write(content)
    }

    #[inline]
    fn write_u64(&mut self, value: u64) -> Result<()> {
        self.0.write_u64(value)
    }

    #[inline]
    fn write_i64(&mut self, value: i64) -> Result<()> {
        self.0.write_i64(value)
    }

    #[inline]
    fn write_escaped(&mut self, content: &str) -> Result<()> {
        self.0.write_escaped(content)
    }

    #[inline]
    fn write_escaped_attribute(&mut self, name: &str, value: &str) -> Result<()> {
        self.0.write_escaped_attribute(name, value)
    }

    #[inline]
    fn write_attribute(&mut self, name: &str, value: &str) -> Result<()> {
        self.0.write_attribute(name, value)
    }

    #[inline]
    fn write_prefixed_escaped_attribute(&mut self, prefix: &str, value: &str) -> Result<()> {
        self.0.write_prefixed_escaped_attribute(prefix, value)
    }

    #[inline]
    fn write_prefixed_attribute(&mut self, prefix: &str, value: &str) -> Result<()> {
        self.0.write_prefixed_attribute(prefix, value)
    }

    #[inline]
    fn write_boolean_attribute(&mut self, name: &str) -> Result<()> {
        self.0.write_boolean_attribute(name)
    }

    #[inline]
    fn write_component_style_link(
        &mut self,
        base: Option<&str>,
        href: &str,
        resource: &str,
    ) -> Result<()> {
        self.0.write_component_style_link(base, href, resource)
    }

    #[inline]
    fn write_raw_utf8_bytes(&mut self, bytes: &[u8]) -> Option<Result<()>> {
        self.0.write_raw_utf8_bytes(bytes)
    }

    #[inline]
    fn as_byte_buf_mut(&mut self) -> Option<&mut Vec<u8>> {
        self.0.as_byte_buf_mut()
    }

    #[inline]
    fn as_string_mut(&mut self) -> Option<&mut String> {
        self.0.as_string_mut()
    }

    #[inline]
    fn end(&mut self) -> Result<()> {
        self.0.end()
    }
}

/// Read-only view over the current streaming component's forwarded attributes,
/// bridging `WebUIProcessContext`'s borrowed + owned scope maps into typed AOT
/// `PropValue`s with zero heap allocations.
#[doc(hidden)]
pub struct AotStreamingProps<'a, 'protocol, 'state> {
    pub(crate) owned: &'a crate::ScopeMap,
    pub(crate) borrowed: &'a crate::BorrowedScope<'protocol, 'state>,
}

impl<'a, 'protocol, 'state: 'a> AotStreamingProps<'a, 'protocol, 'state> {
    /// Resolve a component prop by its canonical camelCase name.
    #[inline]
    #[must_use]
    pub fn get(&self, name: &str) -> PropValue<'a> {
        if let Some(entry) = self.borrowed.get(name) {
            return match entry {
                crate::BorrowedScopeValue::Present(v) => PropValue::Value(v),
                crate::BorrowedScopeValue::Absent => PropValue::Absent,
            };
        }
        if let Some(entry) = self.owned.get(name) {
            return match entry {
                crate::ScopeEntry::Present(v) => PropValue::Value(v.as_state_ref()),
                crate::ScopeEntry::Absent => PropValue::Absent,
            };
        }
        PropValue::Unset
    }
}

/// Number of 64-bit bitset words used by the stack-allocated streaming AOT
/// component/style inventory bridge. Protocols exceeding
/// [`AOT_STREAMING_INVENTORY_CAPACITY`] intentionally fall back to the runtime
/// streaming renderer so inventory tracking is never truncated.
pub const AOT_STREAMING_INVENTORY_WORDS: usize = 4;

/// Maximum number of components or style resources supported by the stack-allocated
/// streaming AOT component hook before falling back to the runtime renderer.
pub const AOT_STREAMING_INVENTORY_CAPACITY: usize = AOT_STREAMING_INVENTORY_WORDS * 64;

/// Request context passed from `WebUIHandler::render_component_body` into an
/// AOT-generated streaming component fast-path dispatcher.
#[doc(hidden)]
pub struct AotStreamingCall<'a, 'protocol, 'state> {
    pub root: StateRef<'state>,
    /// The response's checked, immutable locale, independent of the current state.
    pub locale_pack: Option<&'protocol PreparedLocalePack>,
    pub request_path: &'a str,
    pub nonce: Option<&'a str>,
    pub state_inject: AotStateInject<'state>,
    pub buffered_style_source_scope: bool,
    pub streaming_root_attr: Option<&'a str>,
    pub props: AotStreamingProps<'a, 'protocol, 'state>,
    pub rendered_bits: &'a mut [u64],
    pub inline_style_bits: &'a mut [u64],
}

/// Function pointer invoked by `WebUIHandler` during `render_streaming` /
/// `stream_response` to accelerate boundary-free components with compiled AOT code.
#[doc(hidden)]
pub type AotStreamingComponentHook = fn(
    fragment_id: &str,
    call: &mut AotStreamingCall<'_, '_, '_>,
    writer: &mut dyn ResponseWriter,
) -> Option<Result<()>>;

/// Three-state value for a statically-typed AOT component prop slot.
///
/// - [`PropValue::Unset`]: attribute was not passed by the callsite (falls back to global state).
/// - [`PropValue::Absent`]: whole-binding attribute/property was passed but unresolved at the
///   parent (shadows colliding global state and evaluates to missing).
/// - [`PropValue::Value`]: resolved borrowed state value.
#[derive(Clone, Copy, Default)]
pub enum PropValue<'a> {
    #[default]
    Unset,
    Absent,
    Value(StateRef<'a>),
}

/// Resolved `$webui` reserved state-channel overrides for a single render.
#[derive(Clone, Copy, Default)]
pub struct AotStateInject<'state> {
    pub head_end: Option<&'state str>,
    pub body_start: Option<&'state str>,
    pub body_end: Option<&'state str>,
    pub asset_base: Option<&'state str>,
}

impl<'state> AotStateInject<'state> {
    /// Resolve and validate the reserved `$webui` namespace from `state`.
    #[inline]
    pub fn resolve(state: StateRef<'state>) -> Result<Self> {
        let inject = crate::StateInject::resolve(state)?;
        Ok(Self {
            head_end: inject.head_end,
            body_start: inject.body_start,
            body_end: inject.body_end,
            asset_base: inject.asset_base,
        })
    }

    /// Return the effective asset base: request override, else build default, else none.
    #[inline]
    #[must_use]
    pub fn effective_asset_base<'r>(self, build_default: &'r str) -> Option<&'r str>
    where
        'state: 'r,
    {
        self.asset_base
            .or_else(|| (!build_default.is_empty()).then_some(build_default))
    }
}

// ── Static Path Lookup Helpers ──────────────────────────────────────────

/// Look up a single non-`"length"` field on a [`StateRef`] without scanning for dots.
#[inline]
#[must_use]
pub fn field<'a>(value: StateRef<'a>, key: &str) -> Option<StateRef<'a>> {
    value.get(key)
}

/// Look up a single non-`"length"` field on an already-unpacked [`StateObjectRef`].
#[inline]
#[must_use]
pub fn obj_field<'a>(obj: Option<StateObjectRef<'a>>, key: &str) -> Option<StateRef<'a>> {
    obj?.get(key)
}

/// Look up a field on `primary`, falling back to a pre-hoisted `fallback` root object
/// only when `primary` does not contain `key`.
#[inline]
#[must_use]
pub fn obj_field_with_fallback<'a>(
    primary: Option<StateObjectRef<'a>>,
    fallback: Option<StateObjectRef<'a>>,
    key: &str,
) -> Option<StateRef<'a>> {
    if let Some(obj) = primary {
        if let Some(val) = obj.get(key) {
            return Some(val);
        }
    }
    fallback?.get(key)
}

/// Look up a field on `primary` with a per-loop member-index `hint` (O(1) slot
/// check on homogeneous `JsonTape` arrays), falling back to `fallback` on miss.
#[inline]
#[must_use]
pub fn obj_field_hinted_with_fallback<'a>(
    primary: Option<StateObjectRef<'a>>,
    fallback: Option<StateObjectRef<'a>>,
    key: &str,
    hint: &mut u32,
) -> Option<StateRef<'a>> {
    if let Some(obj) = primary {
        if let Some(val) = obj.get_hinted(key, hint) {
            return Some(val);
        }
    }
    fallback?.get(key)
}

/// Look up `"length"` on a [`StateRef`]: object member `"length"` takes precedence
/// over synthetic array/string byte length, matching `webui_state::find_in_state_ref`.
#[inline]
#[must_use]
pub fn field_or_length<'a>(value: StateRef<'a>) -> Option<StateRef<'a>> {
    match value.kind() {
        StateKind::Object(obj) => obj.get("length"),
        StateKind::Array(arr) => Some(StateRef::uint(arr.len() as u64)),
        StateKind::Str(s) => Some(StateRef::uint(s.len() as u64)),
        _ => None,
    }
}

/// Look up `"length"` starting from an unpacked root object or arbitrary root [`StateRef`].
#[inline]
#[must_use]
pub fn root_field_or_length<'a>(root: StateRef<'a>) -> Option<StateRef<'a>> {
    field_or_length(root)
}

// ── Signal & Attribute Emission Helpers ─────────────────────────────────

/// Write a resolved HTML-escaped signal value directly to a monomorphic writer.
#[inline]
pub fn write_signal_escaped<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    value: StateRef<'_>,
) -> Result<()> {
    match value.kind() {
        StateKind::Str(s) => writer.write_escaped(s),
        StateKind::Uint(u) => writer.write_u64(u),
        StateKind::Int(i) => writer.write_i64(i),
        StateKind::Bool(b) => writer.write(if b { "true" } else { "false" }),
        StateKind::Null => writer.write("null"),
        StateKind::Float(_) => {
            let mut buf = [0u8; 48];
            if let Some(rendered) = value.format_plain_scalar(&mut buf) {
                return writer.write(rendered);
            }
            write_complex_signal(writer, value, false)
        }
        StateKind::Array(_) | StateKind::Object(_) => write_complex_signal(writer, value, false),
    }
}

/// Write a resolved raw (unescaped) signal value directly to a monomorphic writer.
#[inline]
pub fn write_signal_raw<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    value: StateRef<'_>,
) -> Result<()> {
    match value.kind() {
        StateKind::Str(s) => writer.write(s),
        StateKind::Uint(u) => writer.write_u64(u),
        StateKind::Int(i) => writer.write_i64(i),
        StateKind::Bool(b) => writer.write(if b { "true" } else { "false" }),
        StateKind::Null => writer.write("null"),
        StateKind::Float(_) => {
            let mut buf = [0u8; 48];
            if let Some(rendered) = value.format_plain_scalar(&mut buf) {
                return writer.write(rendered);
            }
            write_complex_signal(writer, value, true)
        }
        StateKind::Array(_) | StateKind::Object(_) => write_complex_signal(writer, value, true),
    }
}

#[cold]
#[inline(never)]
fn write_complex_signal<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    value: StateRef<'_>,
    raw: bool,
) -> Result<()> {
    let serialized = serde_json::to_string(&value).unwrap_or_default();
    if raw {
        writer.write(&serialized)
    } else {
        writer.write_escaped(&serialized)
    }
}

/// Write a resolved dynamic HTML attribute (non-`value` attribute name).
#[inline]
pub fn write_dynamic_attr<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    name: &str,
    value: StateRef<'_>,
) -> Result<()> {
    if let Some(s) = value.as_str() {
        return writer.write_escaped_attribute(name, s);
    }
    if value.is_null() {
        return Ok(());
    }
    let mut buf = [0u8; 48];
    if let Some(rendered) = value.format_plain_scalar(&mut buf) {
        return writer.write_attribute(name, rendered);
    }
    write_complex_attr(writer, name, value)
}

/// Write a resolved dynamic HTML attribute using a compile-time pre-baked prefix (`" name=\""`).
#[inline]
pub fn write_prefixed_dynamic_attr<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    prefix: &str,
    value: StateRef<'_>,
) -> Result<()> {
    match value.kind() {
        StateKind::Str(s) => writer.write_prefixed_escaped_attribute(prefix, s),
        StateKind::Null => Ok(()),
        StateKind::Uint(u) => {
            writer.reserve(prefix.len() + 21);
            writer.write(prefix)?;
            writer.write_u64(u)?;
            writer.write("\"")
        }
        StateKind::Int(i) => {
            writer.reserve(prefix.len() + 22);
            writer.write(prefix)?;
            writer.write_i64(i)?;
            writer.write("\"")
        }
        StateKind::Bool(b) => {
            writer.write_prefixed_attribute(prefix, if b { "true" } else { "false" })
        }
        StateKind::Float(_) => {
            let mut buf = [0u8; 48];
            if let Some(rendered) = value.format_plain_scalar(&mut buf) {
                return writer.write_prefixed_attribute(prefix, rendered);
            }
            write_complex_prefixed_attr(writer, prefix, value)
        }
        StateKind::Array(_) | StateKind::Object(_) => {
            write_complex_prefixed_attr(writer, prefix, value)
        }
    }
}

#[cold]
#[inline(never)]
fn write_complex_prefixed_attr<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    prefix: &str,
    value: StateRef<'_>,
) -> Result<()> {
    let serialized = serde_json::to_string(&value).unwrap_or_default();
    writer.write_prefixed_escaped_attribute(prefix, &serialized)
}

/// Write a resolved dynamic `value` attribute, preserving `\r` as `&#13;`.
#[inline]
pub fn write_dynamic_value_attr<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    value: StateRef<'_>,
) -> Result<()> {
    match value.kind() {
        StateKind::Str(s) => {
            if webui_protocol::byte_scan::find_byte(b'\r', s.as_bytes()).is_none() {
                return writer.write_prefixed_escaped_attribute(" value=\"", s);
            }
            write_value_attr_with_cr(writer, s)
        }
        StateKind::Null => Ok(()),
        StateKind::Uint(u) => {
            writer.reserve(8 + 21);
            writer.write(" value=\"")?;
            writer.write_u64(u)?;
            writer.write("\"")
        }
        StateKind::Int(i) => {
            writer.reserve(8 + 22);
            writer.write(" value=\"")?;
            writer.write_i64(i)?;
            writer.write("\"")
        }
        StateKind::Bool(b) => {
            writer.write_prefixed_attribute(" value=\"", if b { "true" } else { "false" })
        }
        StateKind::Float(_) => {
            let mut buf = [0u8; 48];
            if let Some(rendered) = value.format_plain_scalar(&mut buf) {
                return writer.write_prefixed_attribute(" value=\"", rendered);
            }
            write_complex_prefixed_attr(writer, " value=\"", value)
        }
        StateKind::Array(_) | StateKind::Object(_) => {
            write_complex_prefixed_attr(writer, " value=\"", value)
        }
    }
}

#[cold]
#[inline(never)]
fn write_value_attr_with_cr<W: ResponseWriter + ?Sized>(writer: &mut W, value: &str) -> Result<()> {
    let mut bridge = DynWriterBridge(writer);
    crate::html_encode::write_value_attribute(&mut bridge, value)
}

#[cold]
#[inline(never)]
fn write_complex_attr<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    name: &str,
    value: StateRef<'_>,
) -> Result<()> {
    let serialized = serde_json::to_string(&value).unwrap_or_default();
    writer.write_escaped_attribute(name, &serialized)
}

/// Append a resolved signal value to a raw attribute template buffer.
#[inline]
pub fn append_signal_to_string(out: &mut String, value: StateRef<'_>) {
    if let Some(s) = value.as_str() {
        out.push_str(s);
        return;
    }
    let mut buf = [0u8; 48];
    if let Some(rendered) = value.format_plain_scalar(&mut buf) {
        out.push_str(rendered);
        return;
    }
    if let Ok(serialized) = serde_json::to_string(&value) {
        out.push_str(&serialized);
    }
}

/// Write a raw-binding hydration marker (`<!--wN-->` or `<!--/wN-->`) with zero heap allocation.
#[inline]
pub fn write_raw_marker<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    mut index: usize,
    closing: bool,
) -> Result<()> {
    let mut buf = [0u8; 32];
    let prefix: &[u8] = if closing { b"<!--/w" } else { b"<!--w" };
    let mut digits = [0u8; 20];
    let mut digit_count = 0usize;
    loop {
        digits[digit_count] = b"0123456789"[index % 10];
        digit_count += 1;
        index /= 10;
        if index == 0 {
            break;
        }
    }
    let mut pos = 0usize;
    buf[pos..pos + prefix.len()].copy_from_slice(prefix);
    pos += prefix.len();
    for i in (0..digit_count).rev() {
        buf[pos] = digits[i];
        pos += 1;
    }
    buf[pos..pos + 3].copy_from_slice(b"-->");
    pos += 3;
    match std::str::from_utf8(&buf[..pos]) {
        Ok(s) => writer.write(s),
        Err(_) => Ok(()),
    }
}

/// Write a `usize` as ASCII decimal digits directly to `writer`.
#[inline]
pub fn write_usize<W: ResponseWriter + ?Sized>(writer: &mut W, n: usize) -> Result<()> {
    writer.write_u64(n as u64)
}

/// Encode a bitset stored as little-endian `u64` words directly to `writer` as lowercase hex,
/// matching `route_handler::encode_inventory` byte-for-byte with zero heap allocation.
#[inline]
pub fn write_inventory_hex<W: ResponseWriter + ?Sized>(writer: &mut W, bits: &[u64]) -> Result<()> {
    let mut max_byte: Option<usize> = None;
    for (word_idx, &word) in bits.iter().enumerate().rev() {
        if word != 0 {
            let highest_bit = 63 - word.leading_zeros() as usize;
            max_byte = Some(word_idx * 8 + highest_bit / 8);
            break;
        }
    }
    let Some(last_byte) = max_byte else {
        return Ok(());
    };
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut buf = [0u8; 64];
    let mut buf_len = 0usize;
    for byte_idx in 0..=last_byte {
        let word = bits.get(byte_idx / 8).copied().unwrap_or(0);
        let byte = ((word >> ((byte_idx % 8) * 8)) & 0xff) as u8;
        buf[buf_len] = HEX[usize::from(byte >> 4)];
        buf[buf_len + 1] = HEX[usize::from(byte & 0x0f)];
        buf_len += 2;
        if buf_len == buf.len() {
            if let Ok(chunk) = std::str::from_utf8(&buf[..buf_len]) {
                writer.write(chunk)?;
            }
            buf_len = 0;
        }
    }
    if buf_len > 0 {
        if let Ok(chunk) = std::str::from_utf8(&buf[..buf_len]) {
            writer.write(chunk)?;
        }
    }
    Ok(())
}

/// Write a style-tag body escaping case-insensitive `</style`.
#[inline]
pub fn write_style_text<W: ResponseWriter + ?Sized>(writer: &mut W, css: &str) -> Result<()> {
    let mut bridge = DynWriterBridge(writer);
    crate::html_encode::write_style_text(&mut bridge, css)
}

/// Write an HTML-escaped asset href prefixed by `base` when `path` is base-relative.
#[inline]
pub fn write_asset_href<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    base: Option<&str>,
    path: &str,
) -> Result<()> {
    if let Some(base) = base.filter(|_| crate::is_base_relative(path)) {
        writer.write_escaped(base)?;
    }
    writer.write_escaped(path)
}

/// Write a component stylesheet `<link>` tag with optional base prefixing.
#[inline]
pub fn write_component_style_link<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    base: Option<&str>,
    href: &str,
    resource: &str,
    lazy: bool,
) -> Result<()> {
    let effective_base = base.filter(|_| crate::is_base_relative(href));
    if lazy {
        writer.write("<link rel=\"stylesheet\" href=\"")?;
        if let Some(b) = effective_base {
            writer.write_escaped(b)?;
        }
        writer.write_escaped(href)?;
        writer.write("\" data-webui-resource=\"")?;
        writer.write_escaped(resource)?;
        writer.write("\" data-webui-strategy=\"link\" data-webui-lazy-style>")
    } else {
        writer.write_component_style_link(effective_base, href, resource)
    }
}

/// Write a CSS module `<script type="importmap">` tag with optional CSP nonce.
#[inline]
pub fn write_css_module_importmap<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    specifier: &str,
    css: &str,
    nonce: Option<&str>,
) -> Result<()> {
    let tag = crate::css_module::build_importmap_tag(specifier, css, nonce);
    writer.write(&tag)
}

/// Write MPA Speculation Rules + optional view-transition tags using pre-collected patterns.
#[cold]
#[inline(never)]
pub fn write_mpa_head_tags<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    allow: &[&str],
    exclude: &[&str],
    config: &MpaNavigationConfig,
    nonce: Option<&str>,
) -> Result<()> {
    let allow_vec: Vec<String> = allow.iter().map(|s| (*s).to_owned()).collect();
    let exclude_vec: Vec<String> = exclude.iter().map(|s| (*s).to_owned()).collect();
    let mut bridge = DynWriterBridge(writer);
    crate::mpa::write_mpa_head_tags_with_excludes(
        &mut bridge,
        &allow_vec,
        &exclude_vec,
        config,
        nonce,
    )
}

// ── State & Script-Safe JSON Helpers ────────────────────────────────────

/// Write complete render state (stripping `$webui`) directly into `<script id="webui-data">`.
pub fn write_full_state<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    scratch: &mut Vec<u8>,
    state: StateRef<'_>,
) -> Result<()> {
    let mut bridge = DynWriterBridge(writer);
    crate::write_full_state(&mut bridge, scratch, state)
}

/// Pre-decoded canonical `hydration_reads` subset used by AOT bootstrap and partial
/// state serialization when a protocol contains narrow event/property read plans.
pub struct AotHydrationReads {
    pub(crate) protocol: webui_protocol::CompactProtocol,
}

impl AotHydrationReads {
    /// Decode a compact WUP2 binary carrying only `hydration_reads` and `client_fragments`.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let protocol = webui_protocol::CompactProtocol::from_bytes(bytes)?;
        Ok(Self { protocol })
    }
}

/// Write compiler-projected render state combining whole `keys` with canonical
/// narrow `hydration_reads` for `tags`.
pub fn write_projected_state_with_reads<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    scratch: &mut Vec<u8>,
    state: StateRef<'_>,
    keys: &[&str],
    reads: (&AotHydrationReads, &[&str]),
) -> Result<()> {
    let (reads_holder, tags) = reads;
    let whole = crate::KeyView::Borrowed(keys);
    if let Some(selection) =
        crate::hydration_reads::select(&reads_holder.protocol, tags.iter().copied(), whole, false)?
    {
        let mut bridge = DynWriterBridge(writer);
        return selection.write(&mut bridge, scratch, state, whole);
    }
    write_projected_state(writer, scratch, state, keys)
}

/// Write compiler-projected render state for a sorted, deduplicated key slice.
pub fn write_projected_state<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    scratch: &mut Vec<u8>,
    state: StateRef<'_>,
    keys: &[&str],
) -> Result<()> {
    let mut bridge = DynWriterBridge(writer);
    let selection = crate::StateSelection::BorrowedKeys(keys);
    crate::write_selected_state(&mut bridge, scratch, state, &selection)
}

/// Serialize `value` as script-safe JSON (`</` escaped to `<\/`).
pub fn write_script_safe_json<W: ResponseWriter + ?Sized, T: Serialize + ?Sized>(
    writer: &mut W,
    scratch: &mut Vec<u8>,
    value: &T,
) -> Result<()> {
    let mut bridge = DynWriterBridge(writer);
    crate::write_script_safe_json(&mut bridge, scratch, value)
}

/// Write an already-serialized JSON string escaping `</` to `<\/`.
#[inline]
pub fn write_script_safe_json_str<W: ResponseWriter + ?Sized>(
    writer: &mut W,
    json: &str,
) -> Result<()> {
    let mut bridge = DynWriterBridge(writer);
    crate::write_script_safe_json_str(&mut bridge, json)
}

// ── Compiled Expression Comparison Helpers ──────────────────────────────

/// Ordered comparison operator for compiled predicates.
#[derive(Clone, Copy)]
pub enum OrderedOp {
    Gt,
    Lt,
    Ge,
    Le,
}

/// Compare two `StateRef` values with exact JSON equality (`==`).
#[inline]
#[must_use]
pub fn eq_values(left: StateRef<'_>, right: StateRef<'_>) -> bool {
    left.json_equals(right)
}

/// Fast equality check against a compile-time string literal.
#[inline]
#[must_use]
pub fn eq_str(left: StateRef<'_>, right: &str) -> bool {
    left.as_str() == Some(right)
}

/// Fast equality check against a compile-time boolean literal.
#[inline]
#[must_use]
pub fn eq_bool(left: StateRef<'_>, right: bool) -> bool {
    left.as_bool() == Some(right)
}

/// Fast equality check against a compile-time `i64` literal.
#[inline]
#[must_use]
pub fn eq_i64(left: StateRef<'_>, right: i64) -> bool {
    left.json_equals(StateRef::int(right))
}

/// Fast equality check against a compile-time `u64` literal.
#[inline]
#[must_use]
pub fn eq_u64(left: StateRef<'_>, right: u64) -> bool {
    left.json_equals(StateRef::uint(right))
}

/// Fast equality check against a compile-time finite `f64` literal.
#[inline]
#[must_use]
pub fn eq_f64(left: StateRef<'_>, right: f64) -> bool {
    left.json_equals(StateRef::float(right))
}

#[inline]
fn extract_number(val: StateRef<'_>) -> Result<f64> {
    if let Some(f) = val.as_f64() {
        return Ok(f);
    }
    if let Some(s) = val.as_str() {
        return parse_string_number(s);
    }
    if let Some(b) = val.as_bool() {
        return Ok(if b { 1.0 } else { 0.0 });
    }
    Err(non_numeric_error(val))
}

#[cold]
#[inline(never)]
fn parse_string_number(s: &str) -> Result<f64> {
    s.parse::<f64>().map_err(|_| {
        HandlerError::Evaluation(format!("Type error: Cannot convert string to number: {s}"))
    })
}

#[cold]
#[inline(never)]
fn non_numeric_error(val: StateRef<'_>) -> HandlerError {
    HandlerError::Evaluation(format!(
        "Type error: Cannot convert to number: {}",
        val.kind_name()
    ))
}

/// Maximum integer magnitude represented exactly in IEEE 754 `f64` (`2^53`).
///
/// Within `[-MAX_EXACT_F64_INT, MAX_EXACT_F64_INT]`, integer comparisons produce
/// identical results to IEEE 754 `f64` comparisons (matching `webui-expressions`,
/// `webui-codegen-js`, and browser hydration), avoiding float conversion on the
/// fast path while preserving cross-layer parity for integers above `2^53`.
const MAX_EXACT_F64_INT: i64 = 1i64 << 53;
const MAX_EXACT_F64_UINT: u64 = 1u64 << 53;

/// Ordered numeric comparison between two `StateRef` operands using IEEE 754
/// `f64` semantics (matching `webui-expressions` and browser/JS hydration).
#[inline]
pub fn cmp_ordered(left: StateRef<'_>, right: StateRef<'_>, op: OrderedOp) -> Result<bool> {
    let l = extract_number(left)?;
    let r = extract_number(right)?;
    Ok(apply_ordered_op(l, r, op))
}

/// Ordered numeric comparison between a `StateRef` and a compile-time `i64` literal.
///
/// Uses direct integer comparison when both operands are exact in IEEE 754 `f64`
/// (`|n| <= 2^53`), and falls back to `f64` outside that range so server and
/// JavaScript/browser ordering always agree.
#[inline]
pub fn cmp_ordered_i64(left: StateRef<'_>, right: i64, op: OrderedOp) -> Result<bool> {
    match left.kind() {
        StateKind::Uint(u) => Ok(cmp_uint_against_i64(u, right, op)),
        StateKind::Int(i) => Ok(cmp_int_against_i64(i, right, op)),
        _ => cmp_ordered_i64_slow(left, right, op),
    }
}

#[inline]
pub(super) fn cmp_int_against_i64(left: i64, right: i64, op: OrderedOp) -> bool {
    if (-MAX_EXACT_F64_INT..=MAX_EXACT_F64_INT).contains(&left)
        && (-MAX_EXACT_F64_INT..=MAX_EXACT_F64_INT).contains(&right)
    {
        return apply_ordered_i64(left, right, op);
    }
    apply_ordered_op(left as f64, right as f64, op)
}

#[inline]
pub(super) fn cmp_uint_against_i64(left: u64, right: i64, op: OrderedOp) -> bool {
    if left <= MAX_EXACT_F64_UINT && (-MAX_EXACT_F64_INT..=MAX_EXACT_F64_INT).contains(&right) {
        return apply_ordered_i128(i128::from(left), i128::from(right), op);
    }
    apply_ordered_op(left as f64, right as f64, op)
}

#[cold]
#[inline(never)]
fn cmp_ordered_i64_slow(left: StateRef<'_>, right: i64, op: OrderedOp) -> Result<bool> {
    let l = extract_number(left)?;
    Ok(apply_ordered_op(l, right as f64, op))
}

#[inline]
fn apply_ordered_i64(l: i64, r: i64, op: OrderedOp) -> bool {
    match op {
        OrderedOp::Gt => l > r,
        OrderedOp::Lt => l < r,
        OrderedOp::Ge => l >= r,
        OrderedOp::Le => l <= r,
    }
}

#[inline]
fn apply_ordered_i128(l: i128, r: i128, op: OrderedOp) -> bool {
    match op {
        OrderedOp::Gt => l > r,
        OrderedOp::Lt => l < r,
        OrderedOp::Ge => l >= r,
        OrderedOp::Le => l <= r,
    }
}

/// Ordered numeric comparison between a `StateRef` and a compile-time `f64` literal.
#[inline]
pub fn cmp_ordered_f64(left: StateRef<'_>, right: f64, op: OrderedOp) -> Result<bool> {
    let l = extract_number(left)?;
    Ok(apply_ordered_op(l, right, op))
}

#[inline]
pub(super) fn apply_ordered_op(l: f64, r: f64, op: OrderedOp) -> bool {
    match op {
        OrderedOp::Gt => l > r,
        OrderedOp::Lt => l < r,
        OrderedOp::Ge => l >= r,
        OrderedOp::Le => l <= r,
    }
}

// ── Cold Error Builders ─────────────────────────────────────────────────

#[cold]
#[inline(never)]
pub fn missing_fragment(entry_id: &str) -> HandlerError {
    HandlerError::MissingFragment(entry_id.to_owned())
}

#[cold]
#[inline(never)]
pub fn collection_not_array(collection: &str) -> HandlerError {
    HandlerError::TypeError(format!("Collection '{collection}' is not an array"))
}

#[cold]
#[inline(never)]
pub fn eval_error(message: &str) -> HandlerError {
    HandlerError::Evaluation(message.to_owned())
}

/// Maximum traversal work steps permitted during partial lazy discovery.
pub const LAZY_MAX_STEPS: usize = crate::lazy::MAX_PLAN_STEPS;

/// Maximum nesting depth permitted during partial lazy discovery.
pub const LAZY_MAX_DEPTH: usize = crate::lazy::MAX_PLAN_DEPTH;

#[cold]
#[inline(never)]
pub fn lazy_selection_limit() -> HandlerError {
    crate::lazy::selection_limit()
}

/// Construct an invariant [`HandlerError`] from a static or borrowed diagnostic message.
#[cold]
#[inline(never)]
pub fn invariant_error(message: &str) -> HandlerError {
    HandlerError::Invariant(message.to_owned())
}

/// Cold error builder for entries missing compiled style closure metadata.
#[cold]
#[inline(never)]
pub fn missing_style_closure_root(entry_id: &str) -> HandlerError {
    HandlerError::Invariant(format!(
        "component style closure metadata is missing root `{entry_id}`"
    ))
}

/// Look up an enclosing component prop in a dynamically forwarded prop slice
/// (preserving [`PropValue::Absent`] global-shadowing semantics).
#[inline]
#[must_use]
pub fn lookup_dyn_prop<'a>(props: &[(&str, PropValue<'a>)], name: &str) -> PropValue<'a> {
    for &(k, v) in props {
        if k == name {
            return v;
        }
    }
    PropValue::Unset
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::route_handler::{encode_inventory, set_component};

    fn render_hex_via_aot(bits: &[u64]) -> String {
        let mut out = String::new();
        let mut sink = StringSink(&mut out);
        write_inventory_hex(&mut sink, bits).expect("write_inventory_hex failed");
        out
    }

    fn canonical_hex_for_indices(indices: &[u32]) -> (Vec<u64>, String) {
        let max_word = indices
            .iter()
            .copied()
            .max()
            .map_or(0, |b| (b as usize) / 64 + 1);
        let mut words = vec![0u64; max_word];
        let mut bytes = Vec::new();
        for &bit in indices {
            words[(bit as usize) / 64] |= 1u64 << (bit % 64);
            set_component(&mut bytes, bit);
        }
        (words, encode_inventory(&bytes))
    }

    #[test]
    fn write_inventory_hex_matches_canonical_encoding() {
        // Empty slice & all-zero trailing words
        assert_eq!(render_hex_via_aot(&[]), "");
        assert_eq!(render_hex_via_aot(&[0, 0, 0]), "");

        // Single bit, multi-word, trailing zero words
        for case in [
            vec![0u32],
            vec![7],
            vec![8],
            vec![0, 5, 63],
            vec![0, 64, 127, 130],
            // >32 bytes (>256 bits) to exercise the 64-byte stack-buffer flush path
            vec![0, 19, 128, 255, 256, 300, 511, 520],
        ] {
            let (mut words, expected) = canonical_hex_for_indices(&case);
            assert_eq!(render_hex_via_aot(&words), expected, "case={case:?}");
            // Appending trailing zero words must not emit trailing "00" bytes.
            words.push(0);
            words.push(0);
            assert_eq!(
                render_hex_via_aot(&words),
                expected,
                "trailing-zero words case={case:?}"
            );
        }
    }

    #[test]
    fn cmp_ordered_i64_handles_int_uint_and_error_parity() {
        assert_eq!(
            cmp_ordered_i64(StateRef::uint(0), 0, OrderedOp::Gt).ok(),
            Some(false)
        );
        assert_eq!(
            cmp_ordered_i64(StateRef::uint(3), 0, OrderedOp::Gt).ok(),
            Some(true)
        );
        assert_eq!(
            cmp_ordered_i64(StateRef::int(-5), 0, OrderedOp::Lt).ok(),
            Some(true)
        );
        assert_eq!(
            cmp_ordered_i64(StateRef::uint(u64::MAX), i64::MAX, OrderedOp::Gt).ok(),
            Some(true)
        );
        assert_eq!(
            cmp_ordered_i64(StateRef::str("42"), 10, OrderedOp::Gt).ok(),
            Some(true)
        );
        assert!(cmp_ordered_i64(StateRef::str("bad"), 0, OrderedOp::Gt).is_err());
    }

    #[test]
    fn script_safe_io_writer_escapes_split_end_tag_across_chunks() {
        use std::io::Write as _;

        let mut bytes = Vec::new();
        let mut sink = BytesSink(&mut bytes);
        let mut bridge = DynWriterBridge(&mut sink);
        let mut adapter = crate::ScriptSafeIoWriter::new(&mut bridge);
        adapter.write_all(b"{\"a\":\"<").expect("chunk 1");
        adapter.write_all(b"/script><").expect("chunk 2");
        adapter.write_all(b"div></b").expect("chunk 3");
        adapter.write_all(b"><").expect("chunk 4");
        adapter.finish().expect("finish");
        assert_eq!(
            std::str::from_utf8(&bytes).expect("utf8"),
            "{\"a\":\"<\\/script><div><\\/b><"
        );
    }

    #[test]
    fn static_path_segs_handles_inline_and_overflow() {
        let short = routes::StaticPathSegs::split("/contacts/42");
        assert_eq!(short.as_slice(), &["contacts", "42"]);
        let with_query = routes::StaticPathSegs::split("/contacts/42?tab=1");
        assert_eq!(with_query.as_slice(), &["contacts", "42?tab=1"]);

        let deep_path = format!(
            "/{}",
            (0..20)
                .map(|i| format!("s{i}"))
                .collect::<Vec<_>>()
                .join("/")
        );
        let deep = routes::StaticPathSegs::split(&deep_path);
        assert_eq!(deep.as_slice().len(), 20);
        assert_eq!(deep.as_slice()[0], "s0");
        assert_eq!(deep.as_slice()[19], "s19");
    }

    #[test]
    fn script_safe_io_writer_handles_adversarial_chunking_and_preserves_disconnect() {
        use std::io::Write as _;

        // Split `<` + `<` + `/`, `<` + empty + `/`, and trailing `<` flush.
        let mut out = Vec::new();
        {
            let mut sink = BytesSink(&mut out);
            let mut adapter = crate::ScriptSafeIoWriter::new(&mut sink);
            adapter.write_all(b"<").unwrap();
            adapter.write_all(b"<").unwrap();
            adapter.write_all(b"/script>").unwrap();
            adapter.write_all(b"<").unwrap();
            adapter.write_all(b"").unwrap();
            adapter.write_all(b"/b>").unwrap();
            adapter.write_all(b"<").unwrap();
            adapter.finish().unwrap();
        }
        assert_eq!(std::str::from_utf8(&out).unwrap(), "<<\\/script><\\/b><");

        // Writer error (ClientDisconnected) is preserved verbatim.
        struct DisconnectingWriter;
        impl ResponseWriter for DisconnectingWriter {
            fn write(&mut self, _chunk: &str) -> Result<()> {
                Err(HandlerError::ClientDisconnected)
            }
            fn end(&mut self) -> Result<()> {
                Ok(())
            }
            fn write_raw_utf8_bytes(&mut self, _bytes: &[u8]) -> Option<Result<()>> {
                Some(Err(HandlerError::ClientDisconnected))
            }
        }
        let mut w = DisconnectingWriter;
        let err =
            crate::write_script_safe_json(&mut w, &mut Vec::new(), &serde_json::json!({"a": 1}))
                .unwrap_err();
        assert!(matches!(err, HandlerError::ClientDisconnected));
    }

    #[test]
    fn cmp_ordered_and_cmp_ordered_i64_match_js_f64_above_2_pow_53() {
        let a = StateRef::int(9_007_199_254_740_993_i64);
        let b = StateRef::int(9_007_199_254_740_992_i64);
        // Both round to the same f64 (matching JS Number and webui-expressions).
        assert_eq!(
            cmp_ordered(a, b, OrderedOp::Gt).unwrap(),
            cmp_ordered_i64(a, 9_007_199_254_740_992_i64, OrderedOp::Gt).unwrap()
        );
        assert!(!cmp_ordered(a, b, OrderedOp::Gt).unwrap());

        // Distinct f64 values still compare strictly greater.
        let c = StateRef::int(9_007_199_254_740_994_i64);
        assert!(cmp_ordered(c, b, OrderedOp::Gt).unwrap());
        assert!(cmp_ordered_i64(c, 9_007_199_254_740_992_i64, OrderedOp::Gt).unwrap());

        // 2^63 and i64::MAX both round to 2^63 as f64 -> Gt is false across layers.
        let u = StateRef::uint(1u64 << 63);
        let imax = StateRef::int(i64::MAX);
        assert_eq!(
            cmp_ordered(u, imax, OrderedOp::Gt).unwrap(),
            cmp_ordered_i64(u, i64::MAX, OrderedOp::Gt).unwrap()
        );
        assert!(!cmp_ordered_i64(u, i64::MAX, OrderedOp::Gt).unwrap());
    }
}
