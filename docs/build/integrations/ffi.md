---
title: "C API and FFI"
description: "Build the native shared library, render through opaque handles, and manage ownership, errors, and streaming from C or other hosts."
---

# C API

Build WebUI as a native shared library to call the Rust renderer through C
interop. Load a protocol handle once, reuse it for rendering, and release each
result with its designated function. Your host must support the target's
native library and ABI; this does not require a JavaScript SSR engine.

Prefer the official [Go module](./go), managed
[Microsoft.WebUI package](./dotnet), or [Dart package](./dart)
for those languages. Direct FFI and Python `ctypes` examples below illustrate
the lower-level ownership contract.

## Standalone native SDK

[`webui init`](/reference/cli/#webui-init) scaffolds C and C++ HTTP servers
using a checksum-pinned CivetWeb transport, or a Go `net/http` server importing
the [official Go module](./go). Use `--server c`, `--server cpp`, or
`--server go`. C/C++ require CMake 3.24+ and a compatible native toolchain.
Go requires Go 1.25+ and a cgo C compiler.

All use native frontend tooling. Install the matching
[native toolchain](/start/installation#native-toolchain) separately from the
C ABI SDK. Native C/C++ roots contain `CMakeLists.txt`, `main.c` or `main.cpp`,
`host.h`, `web/`, and `webui.toml`, with no `package.json` or JavaScript build
scripts.

Download the release-matched `webui-sdk-<version>-<platform>.tar.gz` and its
adjacent `.sha256` file from the
[release assets](https://github.com/microsoft/webui/releases).
Verify the archive before extraction. Its root contains
`include/webui_ffi.h`, the shared library in `lib/`, `sdk.json` with target
identity and file hashes, and license notices. Windows also includes the
DLL import library.
Checksums detect corruption and mismatched files; they are not independent
proof of authenticity. Obtain artifacts through an approved release source.

SDKs are standalone, language-neutral artifacts, not npm package payloads.
They target Windows, macOS, and GNU/Linux on x64 and ARM64; musl is not
supported. Use the same WebUI version for the compiler, protocol, and native
library. Configure include, link, and runtime loader paths with your native
toolchain; the [Go setup guide](./go#installation) shows platform examples.
Deployed renderers do not require npm or the template compiler.

Generated apps resolve only `WEBUI_SDK_DIR` (when explicitly set) or their
project-local `.webui/sdk` directory. Extract the archive's SDK root there,
without an extra wrapper directory. The native CLI validates
the release version, target, operating system, architecture, libc, complete
inventory, and file hashes. An invalid override fails without fallback.
It never downloads or builds an SDK or discovers one through npm.

```bash
webui sdk check
webui sdk exec -- cmake -S . -B build
webui sdk exec -- cmake --build build
```

`sdk exec` runs directly without a shell and changes only the child's
include/link/loader environment, preserving existing flags and search paths.
It does not build frontend assets. For the generated application, use
`webui app check`, `webui app dev`, `webui app build`, and `webui app start`;
or run `webui app build --frontend-only` before direct CMake commands.
C/C++ app checks perform native builds and cannot run while another app
build/dev/start owns the project. Start validates the recorded executable
and protocol without compiling or restoring. See [SDK commands](/reference/cli/#webui-sdk)
and [app commands](/reference/cli/#webui-app).

The C/C++ starters support persistent HTTP/1.1 for requests without bodies.
Body-bearing requests receive the normal response and close the connection;
the read-only starter does not accept uploads. The transport caps on-demand
workers and queued connections at 16 each, expires persistent idle clients
after 100 ms, and limits request I/O waits to 2 seconds. Tune these limits in
the generated `host.h` for your deployment, particularly slow clients or large
assets.

## Building the Shared Library

```bash
cargo build -p microsoft-webui-ffi            # debug
cargo build -p microsoft-webui-ffi --release  # release
```

This produces a shared library:

| Platform | Library file |
|---|---|
| macOS | `target/release/libwebui_ffi.dylib` |
| Linux | `target/release/libwebui_ffi.so` |
| Windows | `target/release/webui_ffi.dll` |

The generated C header is at `crates/webui-ffi/include/webui_ffi.h`.

## Protocol Rendering

Decode and index `protocol.bin` once with `webui_protocol_create`, then use the
protocol handle for every operation:

```c
void *handler = webui_handler_create_with_plugin("webui");
webui_handler_set_nonce(handler, "Ep7tTOr+HyRkByAPXxZ9ag==");

uint8_t *data = load_file("dist/protocol.bin", &len);
webui_protocol_t *protocol = webui_protocol_create(data, len);
if (protocol == NULL) {
    fprintf(stderr, "Protocol error: %s\n", webui_last_error());
    webui_handler_destroy(handler);
    return;
}

webui_render_t *result = webui_handler_render(
    handler, protocol, state_json, "index.html", request_path
);
if (result != NULL) {
    uintptr_t html_len = 0;
    const uint8_t *html = webui_render_bytes(result, &html_len);
    if (html != NULL) {
        fwrite(html, 1, html_len, stdout);
    }
    webui_render_free(result);
}

webui_protocol_destroy(protocol);
webui_handler_destroy(handler);
```

Loaded protocol handles are thread-safe. Handler instances are safe for
concurrent renders as long as configuration such as the nonce is not mutated
concurrently.

For per-response CSP nonces, use `webui_handler_render_with_options` with a
`webui_render_options_t` containing the entry, encoded request path, and nonce.
The options and strings are borrowed only during the call. A null nonce inherits
the handler's configured nonce; an empty string disables it for that response.
This does not mutate the handler, so concurrent requests can use different
nonces. Authorize the same nonce in the response's CSP header and release the
result with `webui_render_free`.

## Lazy regions

[Lazy bodies](/learn/lazy) need no C API. `webui build` compiles lazy regions
into code-split ES modules served by your application's static or CDN asset
pipeline; render pages with the same protocol handle.

## C API Reference

The generated C header is at `crates/webui-ffi/include/webui_ffi.h`.

### webui_free

```c
void webui_free(char *string_ptr);
```

Free a string returned by a WebUI protocol operation such as
`webui_protocol_render_partial`. Passing `NULL` is a safe no-op.

Never pass an opaque handle or borrowed buffer to `webui_free`: release a
document from `webui_handler_render` with `webui_render_free`, and a streaming
session with `webui_streaming_session_destroy` (borrowed pointers in
`webui_streaming_step_view_t` and from `webui_streaming_session_update` are
owned by the session and must not be freed). C converts these `void *` handles
to `char *` silently, so the compiler will not catch the mistake.

### webui_last_error

```c
const char *webui_last_error();
```

Return the last error message for the current thread, or `NULL` if no error has occurred. Call this after any function returns `NULL` to get a human-readable diagnostic.

- The returned pointer is **owned by the library**. Do **not** free it.
- The pointer is valid until the next FFI call on the same thread.
- Each thread has its own independent error state.

### webui_handler_create

```c
void *webui_handler_create();
```

Create a reusable handler instance. Returns an opaque pointer that must eventually be freed with `webui_handler_destroy`. Use this with `webui_handler_render` when rendering pre-compiled `WUP2` binary protocols (`protocol.bin`; rebuild stale v1 artifacts with `webui build`).

### webui_handler_create_with_plugin

```c
void *webui_handler_create_with_plugin(const char *plugin_id);
```

Create a reusable handler instance with a named plugin. Pass `NULL` for no plugin (equivalent to `webui_handler_create`). See [Plugins](/reference/plugins/) for the available identifiers.

- `plugin_id`, null-terminated UTF-8 string identifying the plugin, or `NULL`.
- **Returns** an opaque pointer on success, or `NULL` on error (call `webui_last_error()` for details).
- The caller **must** free the returned pointer with `webui_handler_destroy()`.

### webui_handler_destroy

```c
void webui_handler_destroy(void *handler_ptr);
```

Destroy a handler instance created by `webui_handler_create`. Passing `NULL` is a safe no-op.

### webui_handler_set_nonce

```c
void webui_handler_set_nonce(void *handler_ptr, const char *nonce);
```

Set the CSP nonce for inline tags on a handler instance. When set, all subsequent renders include `nonce="VALUE"` on every inline `<script>` tag emitted during SSR (including the `<script type="importmap">` tags that register Module-strategy CSS), and emit a `<meta name="webui-nonce" content="VALUE">` tag in the `<head>`.

- `handler_ptr`, pointer returned by `webui_handler_create`.
- `nonce`, null-terminated UTF-8 string (typically a base64-encoded random value), or `NULL` to clear a previously set nonce.

The nonce is written verbatim — pass the raw base64 string without any encoding. The same value should appear in your `Content-Security-Policy` header.

**Thread safety.** Concurrent render calls are supported after configuration. Do not call
`webui_handler_set_nonce` or `webui_handler_destroy` while another operation is
using the same handler.

### Reserved `$webui` state channel

A top-level `$webui` object in the render state JSON passed to
`webui_handler_render` or a streaming session
may carry `headEnd`, `bodyStart`, and `bodyEnd` strings, each emitted **raw**
at the matching structural boundary (before `</head>`, after `<body>`, before
`</body>`):

```json
{"$webui": {"headEnd": "<meta name=\"x\">", "bodyEnd": "<script src=\"/a.js\"></script>"}}
```

HTML members that are missing, `null`, empty, or not strings are ignored.
An `assetBase` string overrides the protocol's build-time asset base for that
response (see the [CLI reference](/reference/cli/)); an invalid value fails the
render, and `webui_last_error()` explains why.
The `$webui` object is excluded from client state, but its HTML is emitted
into the document. No extra API call is needed.

**Safety.** HTML injection values are written verbatim with no escaping, exactly like the
Rust `head_inject` / `body_inject` options. Never let untrusted request input
reach the `$webui` key.

### Prepared locale packs

For [localized renders](/learn/directives/signals#localized-messages), prepare
once from the UTF-8 bytes of `server.json` from
[`webui i18n`](/reference/cli/#webui-i18n), not a state wrapper, catalog or
client pack. A native host can generate a table mapping the manifest's server
slots to native resource IDs, resolve the strings in that order and supply
the same compiled pack. For example, a two-label pack is
`{"id":"<buildId>","locale":"en","messages":["Open","Close"]}`.
Use the release compiler for patterns and plurals; the renderer does not
interpret native format strings. The source bytes can be released after
creation.

```c
// Once per build, translation release, locale and wording variant.
webui_locale_pack_t *pack = webui_locale_pack_create(protocol, bytes, len);
if (!pack) {
    report_error(webui_last_error());
    return;
}

// Each request contains only dynamic data and optional host metadata.
webui_render_options_t options = { "index.html", "/", nonce };
webui_render_t *doc = webui_handler_render_with_locale(
    handler, protocol, pack, state_json, &options);
if (!doc) {
    report_error(webui_last_error());
} else {
    uintptr_t size;
    const uint8_t *html = webui_render_bytes(doc, &size);
    if (html) write_response(html, size);
    else report_error(webui_last_error());
    webui_render_free(doc);
}

// On eviction, after all calls borrowing this handle have returned.
webui_locale_pack_destroy(pack);
```

Different requests can use different immutable handles with the same protocol
and handler. Builds with server messages require the `*_with_locale` calls.
A mismatched build, a missing handle or `$webui.i18n` in request state or
patches is an error. Other settings such as `$webui.bodyEnd` still work.
Keep user-specific choices in arguments or conditions, not a shared pack.

- `webui_protocol_render_partial_with_locale(protocol, pack, state_json, &options, inventory_hex)`
  uses the entry and path to select resources for localized lazy gates. Release
  the returned string with `webui_free`.
- `webui_streaming_session_create_with_locale(handler, protocol, pack, entry_id, request_path)`
  retains its own reference. The host may release the original handle after
  creation, even before `start`. Later `resume` calls cannot replace the locale.
  Use `webui_streaming_session_destroy` when finished.

### webui_protocol_create / webui_protocol_destroy

```c
typedef void webui_protocol_t;

webui_protocol_t *webui_protocol_create(const uint8_t *protocol_data,
                                        uintptr_t protocol_len);
void webui_protocol_destroy(webui_protocol_t *protocol_ptr);
```

Decode `WUP2` binary protocol bytes (`protocol.bin`) and build reusable component and route indices. The
returned handle is thread-safe and can be shared across requests. Destroy it
after every render using it has completed. Passing `NULL` to
`webui_protocol_destroy` is a safe no-op. Stale v1 artifacts fail fast with a rebuild message.

### Sharded protocol lifecycle (`webui_protocol_create_from_shell`)

```c
webui_protocol_t *webui_protocol_create_from_shell(const uint8_t *shell_data,
                                                   uintptr_t shell_len);
int32_t webui_protocol_load_shard(const webui_protocol_t *protocol_ptr,
                                  uint32_t shard_id,
                                  const uint8_t *shard_data,
                                  uintptr_t shard_len);
int32_t webui_protocol_evict_shard(const webui_protocol_t *protocol_ptr,
                                   uint32_t shard_id);
char *webui_protocol_missing_shards_for_route(const webui_protocol_t *protocol_ptr,
                                              const char *entry_id,
                                              const char *request_path,
                                              int32_t streaming);
```

Load a route-split `shell.<hash>.bin` envelope and dynamically load or evict
route shards. `webui_protocol_load_shard` returns `0` on success or `-1` on
error (inspect `webui_last_error`). `webui_protocol_evict_shard` returns `1`
if evicted, `0` if not loaded, or `-1` on error.
`webui_protocol_missing_shards_for_route` returns a JSON array of missing shard
descriptors (`streaming != 0` for streaming preflight, `0` for buffered); free
the returned string with `webui_free`. Destroy the protocol handle with
`webui_protocol_destroy`.

### webui_handler_render

```c
webui_render_t *webui_handler_render(void *handler_ptr,
                                            const webui_protocol_t *protocol_ptr,
                                            const char *data_json,
                                            const char *entry_id,
                                            const char *request_path);
```

Render a protocol handle created by `webui_protocol_create` with JSON state data.

- `handler_ptr`, pointer returned by `webui_handler_create`.
- `protocol_ptr`, pointer returned by `webui_protocol_create`.
- `data_json`, null-terminated UTF-8 JSON string with the render state.
- `entry_id`, null-terminated UTF-8 string identifying the entry fragment (e.g., `"index.html"`).
- `request_path`, null-terminated UTF-8 string with the request path for route matching (e.g., `"/users/42"`).
- **Returns** an owned document handle on success, or `NULL` on error.
- The caller **must** release the handle with `webui_render_free()`.

### webui_render_bytes / webui_render_free

```c
const uint8_t *webui_render_bytes(const webui_render_t *result_ptr,
                                         uintptr_t *out_len);
void webui_render_free(webui_render_t *result_ptr);
```

`webui_render_bytes` borrows the UTF-8 document returned by
`webui_handler_render` and writes its byte length to a non-null `out_len`.
The bytes are not NUL-terminated, may contain interior NUL bytes, and stay valid
until `webui_render_free`. The accessor returns `NULL` on error.
Passing
`NULL` to `webui_render_free` is a safe no-op.

Use the explicit byte length, not `strlen` or a string-pointer conversion.
A host can keep the handle alive as the backing store of its response and
destroy it once the response has been sent. The handle owns its document, so
it stays valid after the handler or protocol is destroyed.

```c
webui_render_t *result = webui_handler_render(
    handler, protocol, json, "index.html", request_path);
if (result != NULL) {
    uintptr_t html_len = 0;
    const uint8_t *html = webui_render_bytes(result, &html_len);
    if (html != NULL) {
        send_all(socket, html, html_len);
    } else {
        fprintf(stderr, "Result error: %s\n", webui_last_error());
    }
    webui_render_free(result);
}
```

### Partial navigation and token helpers

| Function | Result |
|----------|--------|
| `webui_protocol_render_partial(...)` | Complete JSON partial response for client router partial navigation (active-route projected state, route metadata, and styles) |
| `webui_protocol_tokens(...)` | Newline-delimited CSS token names |

These functions all accept a protocol handle from `webui_protocol_create`.
The partial function validates `state_json`, skips unselected values without
materializing them, and copies only raw values required by authored components on
the active route.

Keep the loaded handle alive while renders use it. Do not substitute a raw
protocol-byte pointer for a handle.

### Progressive streaming sessions

A streaming session lets a C host render one response in chunks it writes
itself. Start, resume, resume-current, and advance populate a caller-provided
flat `webui_streaming_step_view_t` struct in a single C ABI crossing, borrowing
both HTML bytes and optional boundary descriptor strings directly from the
session's reusable buffers; update borrows its state-only patch bytes directly
as well (zero per-step heap allocations and no `webui_free` required). WebUI
never touches your socket, so backpressure and cancellation stay yours.

```c
webui_streaming_session_t *session = webui_streaming_session_create(
    handler, protocol, "index.html", "/");

webui_streaming_step_view_t step = {0};
bool ok = webui_streaming_session_start(session, initial_state_json, &step);
if (!ok) {
    fprintf(stderr, "%s\n", webui_last_error());
}

while (ok) {
    if (step.bytes_len > 0) {
        send_all(socket, step.bytes, step.bytes_len);
    }
    if (step.done) {
        break;
    }

    if (step.has_boundary) {
        /* Copy any borrowed fields needed across the next session call. */
        struct app_boundary target = copy_boundary_descriptor(&step);
        const char *state_json = load_state(&target);
        ok = webui_streaming_session_resume(
            session,
            target.instance_id,
            state_json,
            WEBUI_BOUNDARY_MODE_FINAL,
            &step);
        free_boundary_descriptor(&target);
    } else {
        ok = webui_streaming_session_advance(session, &step);
    }
    if (!ok) {
        fprintf(stderr, "%s\n", webui_last_error());
        break;
    }
}

webui_streaming_session_destroy(session);
```

| Function | Result |
|----------|--------|
| `webui_streaming_session_create(handler, protocol, entry_id, request_path)` | Session handle, or `NULL`. Inherits the handler's nonce (set with `webui_handler_set_nonce`); head/body injection travels through the reserved `$webui` state key on `state_json`, not through this call. |
| `webui_streaming_session_destroy(session)` | Releases the session. `NULL` is a safe no-op. |
| `webui_streaming_session_start(session, state_json, out_step)` | Populates `out_step` through the first runtime occurrence or terminal; returns `true` on success |
| `webui_streaming_session_resume(session, instance_id, state_json, mode, out_step)` | Populates `out_step` with only the targeted occurrence (inline in-order or out-of-order `<template for>` patch) |
| `webui_streaming_session_resume_current(session, instance_id, mode, out_step)` | Commit a pending or deferred occurrence against retained state into `out_step` |
| `webui_streaming_session_advance(session, out_step)` | Following parent bytes after a commit, defer a pending `deferrable` occurrence with its placeholder, or emit terminal once all deferred occurrences have resumed |
| `webui_streaming_session_deferred_count(session)` | Number of deferred occurrences still awaiting resume |
| `webui_streaming_session_update(session, instance_id, patch_json, out_bytes, out_len)` | Borrows projected state bytes for a committed updatable occurrence directly from the session |

`webui_streaming_step_view_t` is a flat C struct containing borrowed slices
(`bytes`, `boundary_owner`, `boundary_name`, `boundary_key_string`) with
explicit byte lengths (not NUL-terminated), `done`, `has_boundary`,
`boundary_deferrable`, `boundary_instance_id`, `boundary_declaration_id`,
`boundary_key_type`, and `boundary_key_number`. All borrowed pointers from step
views and `webui_streaming_session_update` remain valid until the next call on
the same session or `webui_streaming_session_destroy` — never pass them to
`webui_free`. Copy any descriptor values needed across the next call.

If a step has a descriptor, call `resume`. If it has neither a descriptor nor
`done`, call `advance`. If `done` is true, the response is complete. `resume`
is boundary-only so the host can send that checkpoint immediately; `advance`
renders the following parent or document-tail bytes. An update may be emitted
between `resume` and `advance`.

The session clones its own references to the handler and protocol, so you may
destroy them in any order. Drive a session from one thread at a time. See
[Streaming Boundaries](/learn/directives/boundary) for the authoring
and occurrence rules.

## Error Handling

The FFI uses thread-local error storage following the POSIX `dlerror()` pattern:

1. Any function that can fail returns `NULL` on error.
2. Call `webui_last_error()` immediately after to get a human-readable message.
3. The error pointer is valid until the next FFI call on the same thread.
4. Each thread has independent error state, safe for concurrent use.

```c
webui_render_t *result = webui_handler_render(
    handler, protocol, json, "index.html", request_path
);
if (result == NULL) {
    const char *err = webui_last_error();  // valid until next FFI call
    fprintf(stderr, "Render failed: %s\n", err);
    // do NOT free err
}
```

## Memory Management

Two rules to remember:

1. **Free what you receive.** Every non-`NULL` string returned by a render or
   protocol operation is heap-allocated. You must free it with `webui_free()`.
   Opaque handles are released with their own destroy function from the table
   below, never with `webui_free()`.
2. **Don't free error strings.** The pointer from `webui_last_error()` is owned by the library. It remains valid until your next FFI call on the same thread.

| Pointer source | Who frees it? | How? |
|---|---|---|
| `webui_handler_render` handle and borrowed bytes | Caller | `webui_render_free(result)` |
| Partial, component-template, and token strings | Caller | `webui_free(ptr)` |
| Streaming step view & update borrowed pointers | Session (do **not** free) | Valid until next session call or `webui_streaming_session_destroy(ptr)` |
| `webui_last_error` | Library (do **not** free) | Replaced on next call |
| `webui_handler_create` | Caller | `webui_handler_destroy(ptr)` |
| `webui_handler_create_with_plugin` | Caller | `webui_handler_destroy(ptr)` |
| `webui_protocol_create` | Caller | `webui_protocol_destroy(ptr)` |
| `webui_streaming_session_create` | Caller | `webui_streaming_session_destroy(ptr)` |

## Using Plugins

Pass a plugin identifier string to `webui_handler_create_with_plugin`:

```c
// Create handler with a hydration plugin
void *handler = webui_handler_create_with_plugin("webui");
if (handler == NULL) {
    printf("Error: %s\n", webui_last_error());
    return 1;
}

// Render, output includes hydration markers
void *protocol = webui_protocol_create(protocol_data, protocol_len);
webui_render_t *result = webui_handler_render(
    handler, protocol, state_json, "index.html", "/"
);

webui_render_free(result);
webui_protocol_destroy(protocol);
webui_handler_destroy(handler);
```

Pass `NULL` for no plugin (equivalent to `webui_handler_create`). See [Plugins](/reference/plugins/) for the available identifiers.

## Python (`ctypes`)

Python hosts can call the prebuilt `webui-sdk` shared library directly with the
standard library's `ctypes` module - no pip package or Rust toolchain is
required. Download the release-matched `webui-sdk-<version>-<platform>.tar.gz`
archive from [GitHub Releases](https://github.com/microsoft/webui/releases) (or
build `cargo build -p microsoft-webui-ffi --release`) and point `ctypes.CDLL`
at `lib/libwebui_ffi.so`, `lib/libwebui_ffi.dylib`, or `lib/webui_ffi.dll`.

`ctypes.CDLL` releases the GIL on every native call, so worker threads can
share one `WebUIRenderer` concurrently. Calls remain synchronous on the calling
thread; ASGI hosts (FastAPI, Starlette) should offload `render()` and streaming
steps with `asyncio.to_thread()` or `anyio.to_thread.run_sync()`.

```python
from __future__ import annotations

import ctypes
import json
from ctypes import POINTER, Structure, c_char_p, c_size_t, c_ubyte, c_void_p
from pathlib import Path
from typing import Any


class _RenderOptions(Structure):
    _fields_ = [
        ("entry_id", c_char_p),
        ("request_path", c_char_p),
        ("nonce", c_char_p),
    ]


class WebUIRenderer:
    """Minimal reusable Python wrapper over libwebui_ffi."""

    def __init__(
        self,
        library_path: str | Path,
        protocol_path: str | Path,
        plugin: str | None = "webui",
    ) -> None:
        lib = ctypes.CDLL(str(library_path))
        lib.webui_handler_create_with_plugin.argtypes = [c_char_p]
        lib.webui_handler_create_with_plugin.restype = c_void_p
        lib.webui_handler_destroy.argtypes = [c_void_p]
        lib.webui_handler_destroy.restype = None
        lib.webui_protocol_create.argtypes = [POINTER(c_ubyte), c_size_t]
        lib.webui_protocol_create.restype = c_void_p
        lib.webui_protocol_destroy.argtypes = [c_void_p]
        lib.webui_protocol_destroy.restype = None
        lib.webui_handler_render_with_options.argtypes = [
            c_void_p, c_void_p, c_char_p, POINTER(_RenderOptions),
        ]
        lib.webui_handler_render_with_options.restype = c_void_p
        lib.webui_render_bytes.argtypes = [c_void_p, POINTER(c_size_t)]
        lib.webui_render_bytes.restype = POINTER(c_ubyte)
        lib.webui_render_free.argtypes = [c_void_p]
        lib.webui_render_free.restype = None
        lib.webui_protocol_render_partial.argtypes = [
            c_void_p, c_char_p, c_char_p, c_char_p, c_char_p,
        ]
        lib.webui_protocol_render_partial.restype = c_void_p
        lib.webui_protocol_tokens.argtypes = [c_void_p]
        lib.webui_protocol_tokens.restype = c_void_p
        lib.webui_free.argtypes = [c_void_p]
        lib.webui_free.restype = None
        lib.webui_last_error.argtypes = []
        lib.webui_last_error.restype = c_char_p
        self._lib = lib

        plugin_arg = plugin.encode("utf-8") if plugin else None
        self._handler = lib.webui_handler_create_with_plugin(plugin_arg)
        protocol_bytes = Path(protocol_path).read_bytes()
        buf = (c_ubyte * len(protocol_bytes)).from_buffer_copy(protocol_bytes)
        self._protocol = lib.webui_protocol_create(buf, len(protocol_bytes))
        if not self._handler or not self._protocol:
            self.close()
            raise RuntimeError(self._last_error() or "failed to initialize WebUI")

    def _last_error(self) -> str | None:
        err = self._lib.webui_last_error()
        return err.decode("utf-8") if err else None

    def render(
        self,
        state: dict[str, Any] | bytes | str,
        *,
        entry: str = "index.html",
        request_path: str = "/",
        nonce: str | None = None,
    ) -> bytes:
        state_bytes = (
            state
            if isinstance(state, bytes)
            else state.encode("utf-8")
            if isinstance(state, str)
            else json.dumps(state, separators=(",", ":")).encode("utf-8")
        )
        opts = _RenderOptions(
            entry.encode("utf-8"),
            request_path.encode("utf-8"),
            nonce.encode("utf-8") if nonce is not None else None,
        )
        handle = self._lib.webui_handler_render_with_options(
            self._handler, self._protocol, state_bytes, ctypes.byref(opts)
        )
        if not handle:
            raise RuntimeError(self._last_error() or "render failed")
        try:
            length = c_size_t()
            data = self._lib.webui_render_bytes(handle, ctypes.byref(length))
            if not data:
                raise RuntimeError(self._last_error() or "failed to read render bytes")
            return ctypes.string_at(data, length.value)
        finally:
            self._lib.webui_render_free(handle)

    def render_partial(
        self,
        state: dict[str, Any] | bytes | str,
        *,
        entry: str = "index.html",
        request_path: str = "/",
        inventory: str = "",
    ) -> bytes:
        state_bytes = (
            state
            if isinstance(state, bytes)
            else state.encode("utf-8")
            if isinstance(state, str)
            else json.dumps(state, separators=(",", ":")).encode("utf-8")
        )
        ptr = self._lib.webui_protocol_render_partial(
            self._protocol,
            state_bytes,
            entry.encode("utf-8"),
            request_path.encode("utf-8"),
            inventory.encode("utf-8"),
        )
        if not ptr:
            raise RuntimeError(self._last_error() or "render_partial failed")
        try:
            return ctypes.string_at(ptr)
        finally:
            self._lib.webui_free(ptr)

    def close(self) -> None:
        if getattr(self, "_protocol", None):
            self._lib.webui_protocol_destroy(self._protocol)
            self._protocol = None
        if getattr(self, "_handler", None):
            self._lib.webui_handler_destroy(self._handler)
            self._handler = None

    def __enter__(self) -> WebUIRenderer:
        return self

    def __exit__(self, *_: object) -> None:
        self.close()


with WebUIRenderer("./sdk/lib/libwebui_ffi.so", "dist/protocol.bin") as renderer:
    html_bytes = renderer.render({"title": "Groceries"}, request_path="/")
```

> **Ownership rules for `ctypes`:** Always set `restype = c_void_p` on handle
> and heap-string functions (defaulting to `c_int` truncates 64-bit pointers).
> Release full-document handles with `webui_render_free`, strings from
> `webui_protocol_*` with `webui_free`, and never free borrowed pointers from
> `webui_last_error` or `webui_streaming_step_view_t`. For progressive
> streaming, bind the `webui_streaming_session_*` functions and the flat
> `webui_streaming_step_view_t` struct documented above (copying any borrowed
> slices with `ctypes.string_at(ptr, length)` before the next session call).

If you prefer a compiled native Python extension over `ctypes`, you can build a
custom PyO3 module with `maturin` directly against the published
[`microsoft-webui-handler`](https://crates.io/crates/microsoft-webui-handler)
crate on crates.io.

## Go

Go's `cgo` lets you call C functions directly. Link against `libwebui_ffi` and use C strings with standard lifecycle management.

```go
package main

// #cgo LDFLAGS: -L./target/debug -lwebui_ffi
// #include <stdlib.h>
// #include "webui_ffi.h"
import "C"
import (
	"fmt"
	"os"
	"runtime"
	"unsafe"
)

func render(protocol *C.webui_protocol_t, handler unsafe.Pointer, dataJSON string) (string, error) {
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()

	cJSON := C.CString(dataJSON)
	defer C.free(unsafe.Pointer(cJSON))
	cEntry := C.CString("index.html")
	defer C.free(unsafe.Pointer(cEntry))
	cPath := C.CString("/")
	defer C.free(unsafe.Pointer(cPath))

	ptr := C.webui_handler_render(handler, protocol, cJSON, cEntry, cPath)
	if ptr == nil {
		return "", fmt.Errorf("render failed: %s", C.GoString(C.webui_last_error()))
	}
	defer C.webui_render_free(ptr)

	var length C.uintptr_t
	bytes := C.webui_render_bytes(ptr, &length)
	if bytes == nil {
		return "", fmt.Errorf("read result failed: %s", C.GoString(C.webui_last_error()))
	}
	if uint64(length) > uint64(^uint(0)>>1) {
		return "", fmt.Errorf("render result exceeds the Go string size limit")
	}
	return string(unsafe.Slice((*byte)(unsafe.Pointer(bytes)), int(length))), nil
}

func main() {
	bytes, err := os.ReadFile("dist/protocol.bin")
	if err != nil || len(bytes) == 0 {
		panic("protocol.bin is missing or empty")
	}
	protocol := C.webui_protocol_create(
		(*C.uint8_t)(unsafe.Pointer(&bytes[0])),
		C.uintptr_t(len(bytes)),
	)
	defer C.webui_protocol_destroy(protocol)
	handler := C.webui_handler_create()
	defer C.webui_handler_destroy(handler)

	result, err := render(protocol, handler, `{"title":"Groceries"}`)
	if err != nil {
		fmt.Println(err)
		return
	}
	fmt.Println(result)
}
```

> **Memory note:** Converting the explicit-length slice to a Go string copies
> the bytes before the result is destroyed, including interior NUL bytes.
> Keep the FFI call and error retrieval on the same OS thread with
> `runtime.LockOSThread`.

## C\#

For .NET applications, prefer the managed `Microsoft.WebUI` NuGet package. It
wraps the same opaque native handles in `SafeHandle` types:

```csharp
using var protocol = new Protocol(File.ReadAllBytes("dist/protocol.bin"));
using var handler = new WebUIHandler("webui");
string html = handler.Render(
    protocol,
    """{"title":"Groceries"}""",
    "index.html",
    "/");
```

`Render` reads the full document through `webui_handler_render`: it copies
the borrowed bytes with `Marshal.PtrToStringUTF8(ptr, length)` and then calls
`webui_render_free`. This skips a terminator scan of large documents
and returns output that contains a `\0` character intact. Custom P/Invoke
bindings should mirror this lifecycle, receive returned pointers as `IntPtr`,
and copy other returned strings with `Marshal.PtrToStringUTF8` before releasing
them with `webui_free`.

The package also wraps the streaming session, so an ASP.NET endpoint can pace a
progressive response without touching the native ABI:

```csharp
using var session = handler.StreamResponse(protocol, "index.html", "/");
Response.ContentType = "text/html; charset=utf-8";
StreamingStep step = session.Start(initialState);
while (true)
{
    await Response.Body.WriteAsync(step.Bytes);
    await Response.Body.FlushAsync();
    if (step.Done) break;

    if (step.Boundary is BoundaryDescriptor boundary)
    {
        string state = await LoadStateAsync(
            boundary.Owner,
            boundary.Name,
            boundary.Key);
        step = session.Resume(boundary.InstanceId, state, BoundaryMode.Final);
    }
    else
    {
        step = session.Advance();
    }
}
```

Each call returns a `byte[]`, so `HttpResponse.Body` keeps its own write and
flush semantics. Failures throw `WebUIException` carrying the same diagnostic
`webui_last_error()` would report. See the [.NET integration](./dotnet).

## Other Languages

For a host with compatible C interop and a native WebUI build:

1. Load the shared library (`libwebui_ffi.dylib` / `.so` / `.dll`).
2. Declare the functions you need. For a server, use
   `webui_protocol_create`, `webui_handler_render`,
   `webui_render_bytes`, `webui_render_free`,
   `webui_protocol_destroy`, and `webui_last_error`.
3. Pass UTF-8 null-terminated strings for state, entry, and request path.
4. Check the return value, `NULL` means an error occurred.
5. Read the document bytes with their explicit length, copy or send them, then
   call `webui_render_free`.

## Next Steps

- [Plugins](/reference/plugins/), Plugin system and built-in plugin reference
- [CLI Reference](/reference/cli/), Building protocols with `webui build`
