# Routing specificity, partial navigation wire, and C FFI ABI contract

This reference specifies the server-authoritative route matcher grammar,
specificity/tie-breaking rules, query-parameter allowlisting, and the C ABI
memory/ownership/error contract of `webui-ffi` (`webui_ffi.h`).

## Route path template grammar (`webui-handler/src/route_matcher.rs`)

Request paths are matched segment-by-segment (split on `/`, empty segments
discarded) without regular expressions. `request_path` passed to `webui-handler`
is a path-only string (query strings are parsed by the HTTP/browser host, not
as part of path segment matching).

| Pattern segment | Meaning | Specificity contribution |
|---|---|---|
| `literal` (e.g. `users`) | Exact segment match | `+1` |
| `:name` | Required single-segment parameter (percent-decoded UTF-8; rejects malformed `%XX`, invalid UTF-8, decoded `..` segments, and NUL `\0` bytes via `validate_param`) | `0` |
| `:name?` | Optional single-segment parameter (same `validate_param` checks as `:name`) | `0` |
| `*name` (or `*` -> `rest`) | Catch-all splat consuming all remaining segments joined by `/` (each segment independently validated via `validate_param`, rejecting malformed `%XX`, invalid UTF-8, decoded `..`, and `\0`) | `0` |

### Relative child paths
- Leading `./` is stripped; paths not starting with `/` resolve relative to the
  parent route's `consumed_segments`, inheriting `base_segments` into
  `specificity` and `consumed_segments`.
- Empty path `""` matches at the parent base level.

### Specificity & tie-breaking
1. If `exact` is `true`, all request path segments must be consumed.
2. Among matching sibling `<route>` declarations, the matcher selects the
   candidate with the **strictly highest `specificity`** (count of matched
   literal segments + inherited base segments).
3. **Equal-specificity ties are broken strictly by declaration order** (first
   declared sibling wins). Because `:param`, `:param?`, and `*splat` all add
   `0` to `specificity`, authors declare more constrained dynamic patterns
   (e.g., `/items/:id` with `exact`) before catch-all `/items/*rest`.
4. Unmatched sibling routes render as hidden `<webui-route ... style="display:none">`
   placeholders in original declaration order.

### Query parameter allowlist
- `<route query="a,b">` populates `WebUIFragmentRoute.allowed_query`.
- The allowlist is **deny-by-default**: omitted `query` forwards zero query
  parameters to route component attributes.
- SSR omits `query="..."` from the DOM and delivers `allowedQuery` in the
  authoritative route chain JSON (`#webui-data` / `render_partial`), where
  `@microsoft/webui-delivery` filters URL query params before applying host
  attributes.

## C FFI ABI contract (`webui-ffi` / `webui_ffi.h`)

All exported `extern "C"` symbols must uphold strict C ABI safety (verified
under Miri and cross-language Python/Go/C#/Dart test suites):

### Opaque handles & ownership
| Handle | Constructor | Destructor | Thread safety |
|---|---|---|---|
| `webui_handler_t` (`*mut c_void`) | `webui_handler_create`, `webui_handler_create_with_plugin` | `webui_handler_destroy` (NULL-safe) | Immutable after setup; safe for concurrent renders once `webui_handler_set_nonce` is not mutating concurrently. |
| `webui_protocol_t` | `webui_protocol_create(bytes, len)`, `webui_protocol_create_from_shell(bytes, len)` | `webui_protocol_destroy` (NULL-safe) | Immutable `Arc<Protocol>` (or internally synchronized sharded store with immutable pinned working-set views); safe to share across concurrent OS threads while alive; caller must join active renders before destroy. |
| `webui_locale_pack_t` | `webui_locale_pack_create(protocol, bytes, len)` | `webui_locale_pack_destroy` (NULL-safe) | Immutable [server pack](i18n.md#prepared-server-packs) shared by concurrent calls on the same build. The caller may discard the input bytes after creation. Join active borrowers before destroying the handle. |
| `webui_render_t` | `webui_handler_render`, `webui_handler_render_with_options`, `webui_handler_render_with_locale` | `webui_render_free` (NULL-safe) | Owned by caller; `webui_render_bytes` borrows UTF-8 bytes (preserving interior NULs) valid until `webui_render_free`. |
| Returned `*mut c_char` | `webui_protocol_render_partial`, `webui_protocol_render_partial_with_locale`, `webui_protocol_tokens`, `webui_protocol_missing_shards_for_route` | `webui_free` (NULL-safe) | Owned NUL-terminated UTF-8 C string; caller must free with `webui_free` (never host `free()`). |
| `webui_streaming_session_t` | `webui_streaming_session_create`, `webui_streaming_session_create_with_locale` | `webui_streaming_session_destroy` (NULL-safe) | **Single-driver** per session; owns references to the configured handler, protocol and optional locale storage. Step byte buffers are owned/freed per header contract. |

Builds with server messages require `*_with_locale` and a non-null prepared
handle for buffered, partial and streaming requests. These calls preserve
the `webui_render_options_t` layout. Reject a missing handle, stale build
or `$webui.i18n` in state, including stream patches. Only request arguments
and host metadata travel in state.

### Route-split protocol sharding (`webui_protocol_create_from_shell`)
- [Shell and shard](protocol-wire.md) (`ProtocolShell` and `ProtocolShard`)
  binaries use invalid-Protobuf-tag magic prefixes so monolithic
  `webui_protocol_create` rejects them immediately.
- `webui_protocol_missing_shards_for_route(proto, entry, path, streaming)` returns
  a JSON array of unloaded shard descriptors in topological dependency order
  (`streaming != 0` preflights the full conservative continuation/fallback closure).
- `webui_protocol_load_shard(proto, shard_id, bytes, len)` verifies exact byte
  length, 128-bit `mmh3-128` integrity digest (`MurmurHash3_x86_128`, seed `0`),
  `build_id`, and directory edges before making the shard resident (idempotent;
  returns `0` on success, `-1` on error). This digest detects accidental
  corruption, truncation, and version skew within a shared trust boundary;
  hosts fetching shards over an untrusted channel must authenticate transport
  externally before loading.
- `webui_protocol_evict_shard(proto, shard_id)` removes shard `shard_id` (`> 0`)
  from future requests without disrupting active renders or streaming sessions
  (`1` evicted, `0` absent/shell, `-1` null handle).

### Error reporting & panic-freedom
- **Never unwind or panic across `extern "C"`** (workspace release profile uses
  `panic = "abort"`, which terminates the host process immediately).
- Invalid UTF-8 C strings, NULL required pointers, invalid WUP2 bytes,
  malformed JSON state, and out-of-order streaming steps return `NULL` / error
  status cleanly and record a human-readable diagnostic via `set_last_error`
  (truncating at any interior NUL byte).
- `webui_last_error()` follows POSIX `dlerror()` semantics: thread-local per OS
  thread, returns `NULL` when no error is set, and the returned `*const c_char`
  remains valid until the next FFI call on **the same thread** (caller MUST NOT
  free it).

## Defining sources

- `crates/webui-handler/src/route_matcher.rs` & `crates/webui-handler/src/route_renderer.rs`
- `crates/webui-handler/src/route_handler.rs`
- `crates/webui-ffi/src/lib.rs` & `crates/webui-ffi/tests/ffi_test.rs`
- `packages/webui-delivery/src/router-core.ts`
