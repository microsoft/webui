# microsoft-webui-ffi

C-compatible FFI boundary for the [WebUI](https://github.com/microsoft/webui) framework. Exposes the WebUI renderer to any host language via a stable C ABI.

## Overview

`microsoft-webui-ffi` compiles to a `cdylib` (`libwebui_ffi.so` / `webui_ffi.dll` / `libwebui_ffi.dylib`) that host language bindings (e.g. .NET, Node.js) load at runtime. The generated C header (`webui_ffi.h`) describes the full public API.

Production hosts should call `webui_protocol_create` once when loading
`protocol.bin`, then pass that handle to the render, partial,
component-template, and token functions. This avoids protobuf decoding and
deterministic index construction on every request. Release the shared handle with
`webui_protocol_destroy`.

A full render returns an owned document from `webui_handler_render`. Borrow
its UTF-8 bytes and explicit length with `webui_render_bytes`, then
release the document with `webui_render_free`. The bytes are not
NUL-terminated and may contain interior NUL bytes. Do not pass this handle to
`webui_free`.

## Progressive streaming

Create one `webui_streaming_session_t` per response. Drive it with
`webui_streaming_session_start`, `webui_streaming_session_resume`,
`webui_streaming_session_resume_current`, and
`webui_streaming_session_advance`, plus
`webui_streaming_session_update` and `webui_streaming_session_deferred_count`.
Start, resume, resume-current, and advance populate a caller-provided flat
`webui_streaming_step_view_t` struct in a single C ABI crossing, borrowing the
HTML bytes (`bytes`, `bytes_len`), `done`, and optional runtime boundary
descriptor directly from the session's reusable buffers:

```text
{ boundary_instance_id, boundary_declaration_id, boundary_owner, boundary_name, boundary_key_*, boundary_deferrable }
```

If `has_boundary` is true, call `webui_streaming_session_resume` (or
`webui_streaming_session_resume_current` to reuse the current state) to stream
it inline in order, or call `webui_streaming_session_advance` when
`boundary_deferrable` is true to emit a slot placeholder (`<?marker>` or
`<?start>...<?end>`), park the boundary, and continue streaming the document
shell. Once the shell reaches `</body>`, resolve every parked boundary in any
completion order with `webui_streaming_session_resume` or
`webui_streaming_session_resume_current` (each emits
`<template for="wb{id}">...</template>\n`), then call
`webui_streaming_session_advance` when `webui_streaming_session_deferred_count`
is `0` to finish (`done == true`).

Update targets any previously committed updatable instance (in-order or
out-of-order) before completion and borrows its state-only patch bytes directly
from the session (`out_bytes`, `out_len`) without heap allocation or
`webui_free`. All borrowed pointers from step views and updates remain valid
until the next call on the same session or `webui_streaming_session_destroy`.

## Documentation

See the [WebUI repository](https://github.com/microsoft/webui) for full usage guides and integration examples.

## License

MIT - Copyright (c) Microsoft Corporation.
