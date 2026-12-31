// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::ffi::c_void;
use std::ptr;

use webui_handler::PreparedLocalePack;

use super::{clear_last_error, set_last_error, webui_protocol_t, ProtocolContext};

/// Opaque immutable server translations, independent of any request or protocol pointer.
#[allow(non_camel_case_types)]
pub type webui_locale_pack_t = c_void;

/// Prepare a compiled UTF-8 `server.json` once for a loaded protocol or shell.
/// The input bytes are not retained. Returns `NULL` on error; see `webui_last_error`.
/// Share this handle across concurrent renders of the same build. The host selects
/// the release, locale and wording variant and owns cache eviction.
///
/// # Safety
///
/// `protocol_ptr` must be a live protocol handle and `pack_data` must point to
/// `pack_length` readable bytes in one allocation for the duration of this call.
#[no_mangle]
pub unsafe extern "C" fn webui_locale_pack_create(
    protocol_ptr: *const webui_protocol_t,
    pack_data: *const u8,
    pack_length: usize,
) -> *mut webui_locale_pack_t {
    clear_last_error();
    std::panic::catch_unwind(|| {
        if protocol_ptr.is_null() || pack_data.is_null() {
            set_last_error("protocol_ptr and pack_data must be non-null");
            return ptr::null_mut();
        }
        if pack_length == 0 || pack_length > isize::MAX as usize {
            set_last_error("pack_length must describe a nonempty UTF-8 server pack");
            return ptr::null_mut();
        }
        // SAFETY: The caller guarantees a live protocol and a readable range of checked length.
        let protocol = unsafe { &*protocol_ptr.cast::<ProtocolContext>() };
        // SAFETY: The non-null input remains readable only during this call.
        let bytes = unsafe { std::slice::from_raw_parts(pack_data, pack_length) };
        let Ok(json) = std::str::from_utf8(bytes) else {
            set_last_error("pack_data must be UTF-8 server.json");
            return ptr::null_mut();
        };
        match protocol.protocol.prepare_locale_pack(json) {
            Ok(pack) => Box::into_raw(Box::new(pack)).cast(),
            Err(error) => {
                set_last_error(error.to_string());
                ptr::null_mut()
            }
        }
    })
    .unwrap_or_else(|_| {
        set_last_error("panic in webui_locale_pack_create");
        ptr::null_mut()
    })
}

/// Release a prepared server locale. An open streaming session holds its own reference.
///
/// # Safety
///
/// `locale_ptr` must be `NULL` or a live handle from [`webui_locale_pack_create`].
/// Wait for all calls borrowing this handle to return. Never reuse a destroyed pointer.
#[no_mangle]
pub unsafe extern "C" fn webui_locale_pack_destroy(locale_ptr: *mut webui_locale_pack_t) {
    clear_last_error();
    if !locale_ptr.is_null()
        && std::panic::catch_unwind(|| {
            // SAFETY: The caller transfers exclusive ownership of the original box.
            drop(unsafe { Box::from_raw(locale_ptr.cast::<PreparedLocalePack>()) });
        })
        .is_err()
    {
        set_last_error("panic in webui_locale_pack_destroy");
    }
}

// None selects the legacy state input. An explicit NULL must never silently
// fall back to state after a failed pack creation.
pub(super) unsafe fn borrow<'a>(
    ptr: Option<*const webui_locale_pack_t>,
) -> Result<Option<&'a PreparedLocalePack>, ()> {
    let Some(ptr) = ptr else { return Ok(None) };
    // SAFETY: The calling entry point requires a live, shared handle for this borrow.
    let Some(pack) = (unsafe { ptr.cast::<PreparedLocalePack>().as_ref() }) else {
        set_last_error("locale_ptr must be a non-null prepared locale pack");
        return Err(());
    };
    Ok(Some(pack))
}
