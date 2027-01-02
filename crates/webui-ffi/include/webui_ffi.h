#include <stdarg.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>

/**
 * Opaque C handle for a loaded WebUI protocol.
 */
typedef void webui_protocol_t;

/**
 * Opaque owned document returned by the full-document render functions.
 */
typedef void webui_render_t;

/**
 * Borrowed options for one full-document render.
 *
 * Strings are read only during [`webui_handler_render_with_options`].
 */
typedef struct webui_render_options_t {
  /**
   * Compiled entry identifier, as a non-null UTF-8 C string.
   */
  const char *entry_id;
  /**
   * Encoded request path, as a non-null UTF-8 C string.
   */
  const char *request_path;
  /**
   * Request-local CSP nonce. `NULL` inherits the handler's configured nonce;
   * an empty UTF-8 C string disables it for this render.
   */
  const char *nonce;
} webui_render_options_t;

/**
 * Opaque immutable server translations, independent of any request or protocol pointer.
 */
typedef void webui_locale_pack_t;

/**
 * Opaque C handle for a host-driven progressive response.
 */
typedef void webui_streaming_session_t;

/**
 * C-safe boundary key discriminator returned in [`webui_streaming_step_view_t`].
 */
typedef uint32_t webui_boundary_key_type_t;

/**
 * Flat C-compatible view of one streaming session step.
 *
 * All borrowed pointers (`bytes`, `boundary_owner`, `boundary_name`,
 * `boundary_key_string`) are NOT NUL-terminated and point directly into the
 * owning session's reusable buffers; they remain valid until the next call on
 * the same [`webui_streaming_session_t`] or [`webui_streaming_session_destroy`].
 */
typedef struct webui_streaming_step_view_t {
  /**
   * Borrowed HTML chunk bytes written by this step, or `NULL` when empty.
   */
  const uint8_t *bytes;
  /**
   * Exact byte length of `bytes`.
   */
  uintptr_t bytes_len;
  /**
   * Borrowed UTF-8 owner template ID when `has_boundary` is true, else `NULL`.
   */
  const char *boundary_owner;
  /**
   * Exact byte length of `boundary_owner`.
   */
  uintptr_t boundary_owner_len;
  /**
   * Borrowed UTF-8 authored boundary name when `has_boundary` is true, else `NULL`.
   */
  const char *boundary_name;
  /**
   * Exact byte length of `boundary_name`.
   */
  uintptr_t boundary_name_len;
  /**
   * Borrowed UTF-8 string key when `boundary_key_type == WEBUI_BOUNDARY_KEY_STRING`, else `NULL`.
   */
  const char *boundary_key_string;
  /**
   * Exact byte length of `boundary_key_string`.
   */
  uintptr_t boundary_key_string_len;
  /**
   * Finite numeric key when `boundary_key_type == WEBUI_BOUNDARY_KEY_NUMBER`, else `0.0`.
   */
  double boundary_key_number;
  /**
   * Response-local occurrence ID passed to `resume`, `resume_current`, and `update`.
   */
  uint32_t boundary_instance_id;
  /**
   * Build-local declaration ID.
   */
  uint32_t boundary_declaration_id;
  /**
   * Key discriminator (`WEBUI_BOUNDARY_KEY_*`).
   */
  webui_boundary_key_type_t boundary_key_type;
  /**
   * True once the document tail and terminal record have been emitted.
   */
  bool done;
  /**
   * True when this step stopped at a pending `<boundary>` occurrence.
   */
  bool has_boundary;
  /**
   * True when the pending boundary may be deferred out of order via `advance`.
   */
  bool boundary_deferrable;
} webui_streaming_step_view_t;

/**
 * C-safe boundary mode value accepted by [`webui_streaming_session_resume`].
 */
typedef uint32_t webui_boundary_mode_t;

/**
 * Commit the boundary once and release its boundary-local roots.
 */
#define WEBUI_BOUNDARY_MODE_FINAL 0

/**
 * Retain live roots until terminal so updates may target the boundary.
 */
#define WEBUI_BOUNDARY_MODE_UPDATABLE 1

/**
 * The boundary declaration has no runtime key.
 */
#define WEBUI_BOUNDARY_KEY_NONE 0

/**
 * The boundary key is a UTF-8 string.
 */
#define WEBUI_BOUNDARY_KEY_STRING 1

/**
 * The boundary key is a finite JSON number.
 */
#define WEBUI_BOUNDARY_KEY_NUMBER 2

#ifdef __cplusplus
extern "C" {
#endif // __cplusplus

/**
 * Return the last error message, or `NULL` if no error has occurred.
 *
 * The returned pointer is valid until the next FFI call **on the same thread**.
 * Callers **must not** free the returned pointer.
 *
 * # Thread Safety
 *
 * Each thread has its own independent error state.
 */
const char *webui_last_error(void);

/**
 * Create a new WebUI handler instance.
 *
 * Returns an opaque pointer that must be passed to other `webui_handler_*`
 * functions and eventually freed with [`webui_handler_destroy`].
 */
void *webui_handler_create(void);

/**
 * Create a new WebUI handler instance with a named plugin.
 *
 * # Arguments
 *
 * * `plugin_id` - Null-terminated UTF-8 string identifying the plugin.
 *   Refer to the CLI/crate documentation for the current list of supported
 *   identifiers.
 *
 * # Returns
 *
 * An opaque pointer that must be freed with [`webui_handler_destroy`],
 * or `NULL` on error (call [`webui_last_error`] for details).
 *
 * # Safety
 *
 * `plugin_id` must be a valid null-terminated UTF-8 string, or `NULL`.
 */
void *webui_handler_create_with_plugin(const char *plugin_id);

/**
 * Destroy a WebUI handler instance.
 *
 * # Safety
 *
 * `handler_ptr` must be a valid pointer returned by [`webui_handler_create`],
 * or `NULL` (in which case this function is a no-op).
 */
void webui_handler_destroy(void *handler_ptr);

/**
 * Decode and index a WebUI protocol for repeated rendering.
 *
 * The returned handle is thread-safe and must be released with
 * [`webui_protocol_destroy`].
 *
 * # Safety
 *
 * `protocol_data` must point to `protocol_len` readable bytes.
 */
webui_protocol_t *webui_protocol_create(const uint8_t *protocol_data, uintptr_t protocol_len);

/**
 * Destroy a loaded WebUI protocol handle.
 *
 * # Safety
 *
 * `protocol_ptr` must be a pointer returned by [`webui_protocol_create`] or
 * [`webui_protocol_create_from_shell`], or `NULL` for a no-op.
 */
void webui_protocol_destroy(webui_protocol_t *protocol_ptr);

/**
 * Create a sharded WebUI protocol handle from a `shell.<32-hex>.bin` envelope.
 *
 * Destroy the returned handle with [`webui_protocol_destroy`]. Returns `NULL`
 * on error; call [`webui_last_error`] for details.
 *
 * # Safety
 *
 * `shell_data` must point to `shell_len` readable bytes.
 */
webui_protocol_t *webui_protocol_create_from_shell(const uint8_t *shell_data, uintptr_t shell_len);

/**
 * Verify 128-bit integrity digest (`mmh3-128`) + directory integrity and load
 * one shard binary into a sharded protocol handle (idempotent).
 *
 * Returns `0` on success, or `-1` on error (inspect [`webui_last_error`]).
 *
 * # Safety
 *
 * * `protocol_ptr` must be a valid pointer returned by [`webui_protocol_create_from_shell`].
 * * `shard_data` must point to `shard_len` readable bytes.
 */
int32_t webui_protocol_load_shard(const webui_protocol_t *protocol_ptr,
                                  uint32_t shard_id,
                                  const uint8_t *shard_data,
                                  uintptr_t shard_len);

/**
 * Evict a resident non-shell shard from a sharded protocol handle.
 *
 * Returns `1` if the shard was evicted, `0` if not loaded (or shell 0), or
 * `-1` if `protocol_ptr` is null.
 *
 * # Safety
 *
 * `protocol_ptr` must be a valid pointer returned by [`webui_protocol_create_from_shell`].
 */
int32_t webui_protocol_evict_shard(const webui_protocol_t *protocol_ptr, uint32_t shard_id);

/**
 * Return a JSON array of missing shard descriptors for `(entry_id, request_path)`
 * (`streaming != 0` uses conservative streaming preflight; `0` uses buffered mode).
 *
 * Free the returned C string with [`webui_free`]. Returns `NULL` on error.
 *
 * # Safety
 *
 * * `protocol_ptr` must be a valid pointer returned by [`webui_protocol_create_from_shell`].
 * * `entry_id` and `request_path` must be valid null-terminated UTF-8 strings.
 */
char *webui_protocol_missing_shards_for_route(const webui_protocol_t *protocol_ptr,
                                              const char *entry_id,
                                              const char *request_path,
                                              int32_t streaming);

/**
 * Set the CSP nonce for inline `<script>` tags on a handler instance.
 *
 * When set, all subsequent renders via [`webui_handler_render`] will include
 * `nonce="VALUE"` on inline script tags and emit a
 * `<meta name="webui-nonce" content="VALUE">` tag in the `<head>`.
 *
 * Pass `NULL` to clear a previously set nonce.
 *
 * # Thread Safety
 *
 * Concurrent render calls are supported after configuration. Callers must not
 * call `set_nonce` or destroy the handler concurrently with any operation on
 * the same `handler_ptr`.
 *
 * # Safety
 *
 * * `handler_ptr` must be a valid pointer returned by [`webui_handler_create`].
 * * `nonce` must be a valid null-terminated UTF-8 string, or `NULL`.
 * * Caller must ensure exclusive access to `handler_ptr` (no concurrent calls).
 */
void webui_handler_set_nonce(void *handler_ptr, const char *nonce);

/**
 * Render using a protocol previously returned by [`webui_protocol_create`].
 *
 * Read the document with [`webui_render_bytes`] and release it with
 * [`webui_render_free`]. The rendered buffer is handed over as is,
 * without a terminator scan or copy. The handle owns the document, preserves
 * interior NUL bytes, and stays valid after the handler or protocol it was
 * rendered with is destroyed.
 *
 * Returns `NULL` on error; call [`webui_last_error`] for details.
 *
 * # Safety
 *
 * * `handler_ptr` must be a valid handler pointer.
 * * `protocol_ptr` must be a valid loaded protocol pointer.
 * * String arguments must be valid null-terminated UTF-8.
 */
webui_render_t *webui_handler_render(void *handler_ptr,
                                     const webui_protocol_t *protocol_ptr,
                                     const char *data_json,
                                     const char *entry_id,
                                     const char *request_path);

/**
 * Render a document with request-scoped options, without changing the handler.
 *
 * Concurrent calls may use different nonces on the same configured handler
 * and loaded protocol. The handler and protocol must not be changed or destroyed
 * while a render is active. Read and release the returned document with
 * [`webui_render_bytes`] and [`webui_render_free`].
 *
 * Returns `NULL` on error; call [`webui_last_error`] for details.
 *
 * # Safety
 *
 * * Handles must be live pointers returned by their respective create functions.
 * * `data_json` must be a non-null, null-terminated UTF-8 string.
 * * `options` must be non-null and point to a readable [`webui_render_options_t`].
 * * All option strings must satisfy their documented contracts and remain valid
 *   until this call returns.
 */
webui_render_t *webui_handler_render_with_options(void *handler_ptr,
                                                  const webui_protocol_t *protocol_ptr,
                                                  const char *data_json,
                                                  const struct webui_render_options_t *options);

/**
 * Render a localized document with a prepared server locale, separate from state.
 * Other request metadata and nonce options are unchanged. Use `webui_render_bytes`
 * and `webui_render_free` on success, or `webui_last_error` on `NULL`.
 *
 * # Safety
 *
 * Arguments must satisfy [`webui_handler_render_with_options`]. `locale_ptr`
 * must be a live handle from [`webui_locale_pack_create`] throughout this call.
 */
webui_render_t *webui_handler_render_with_locale(void *handler_ptr,
                                                 const webui_protocol_t *protocol_ptr,
                                                 const webui_locale_pack_t *locale_ptr,
                                                 const char *data_json,
                                                 const struct webui_render_options_t *options);

/**
 * Borrow a rendered document and write its length in bytes to `out_len`.
 *
 * The returned UTF-8 bytes are borrowed from `result_ptr`, are not
 * NUL-terminated, and remain valid only until [`webui_render_free`].
 * They may be read for exactly `out_len` bytes. Returns `NULL` on error.
 *
 * # Safety
 *
 * * `result_ptr` must be a live result handle with no concurrent destroy.
 * * `out_len` must be non-null and writable.
 */
const uint8_t *webui_render_bytes(const webui_render_t *result_ptr, uintptr_t *out_len);

/**
 * Release a document returned by [`webui_handler_render`] or
 * [`webui_handler_render_with_options`].
 *
 * Invalidates the pointer previously returned by [`webui_render_bytes`].
 *
 * # Safety
 *
 * `result_ptr` must be a pointer returned by either full-document render
 * function, or `NULL` for a no-op. A non-null pointer must not be used after
 * this call.
 */
void webui_render_free(webui_render_t *result_ptr);

/**
 * Produce a complete partial response using a loaded protocol handle.
 *
 * # Safety
 *
 * * `protocol_ptr` must be a valid pointer returned by [`webui_protocol_create`].
 * * All string pointers must be valid, non-null, null-terminated UTF-8.
 */
char *webui_protocol_render_partial(const webui_protocol_t *protocol_ptr,
                                    const char *state_json,
                                    const char *entry_id,
                                    const char *request_path,
                                    const char *inventory_hex);

/**
 * Select lazy partial resources using the prepared locale, without sending
 * translations in state. Only `entry_id` and `request_path` are read from
 * `options`. Free the result with `webui_free`; on `NULL`, see `webui_last_error`.
 *
 * # Safety
 *
 * Both handles and the options structure must be live and readable for this
 * call. All required string arguments must be non-null, null-terminated UTF-8.
 */
char *webui_protocol_render_partial_with_locale(const webui_protocol_t *protocol_ptr,
                                                const webui_locale_pack_t *locale_ptr,
                                                const char *state_json,
                                                const struct webui_render_options_t *options,
                                                const char *inventory_hex);

/**
 * Free a string returned by a WebUI FFI function.
 *
 * Only strings belong here. Opaque handles have their own release
 * functions: a document from [`webui_handler_render`] is released
 * with [`webui_render_free`], and a streaming session with
 * [`webui_streaming_session_destroy`]. Borrowed pointers in
 * [`webui_streaming_step_view_t`] and from [`webui_streaming_session_update`]
 * are owned by the session and must not be freed.
 *
 * # Safety
 *
 * `string_ptr` must be a pointer returned by a WebUI FFI function such as
 * [`webui_protocol_render_partial`], or `NULL`
 * (in which case this function is a no-op).
 */
void webui_free(char *string_ptr);

/**
 * Extract CSS token names from a loaded protocol handle.
 *
 * Returns a newline-delimited representation.
 *
 * # Safety
 *
 * * `protocol_ptr` must be a valid pointer returned by [`webui_protocol_create`].
 * * The returned pointer must be freed with [`webui_free`].
 */
char *webui_protocol_tokens(const webui_protocol_t *protocol_ptr);

/**
 * Open a host-driven progressive response for a streaming entry.
 *
 * Unlike [`webui_handler_render`], which produces the whole document in one
 * call, the returned session advances through [`webui_streaming_session_start`],
 * [`webui_streaming_session_resume`], and [`webui_streaming_session_advance`]
 * so the host owns the socket, write order, and backpressure. Any nonce
 * previously set with
 * [`webui_handler_set_nonce`] is captured for the life of the session.
 *
 * Returns `NULL` on error; call [`webui_last_error`] for details. The handle
 * must be released with [`webui_streaming_session_destroy`].
 *
 * # Thread Safety
 *
 * A session is **not** thread-safe. Drive one session from one thread at a
 * time. Independent sessions may run concurrently on the same handler and
 * protocol.
 *
 * # Safety
 *
 * * `handler_ptr` must be a valid pointer from [`webui_handler_create`].
 * * `protocol_ptr` must be a valid pointer from [`webui_protocol_create`].
 * * `entry_id` and `request_path` must be non-null, null-terminated UTF-8.
 */
webui_streaming_session_t *webui_streaming_session_create(void *handler_ptr,
                                                          const webui_protocol_t *protocol_ptr,
                                                          const char *entry_id,
                                                          const char *request_path);

/**
 * Open a progressive response with a prepared server locale. The session
 * retains the pack until destroyed; later state cannot switch languages.
 * Returns `NULL` on error; see `webui_last_error`.
 *
 * # Safety
 *
 * Arguments must satisfy [`webui_streaming_session_create`]. `locale_ptr`
 * must be a live handle from [`webui_locale_pack_create`] until this call returns.
 */
webui_streaming_session_t *webui_streaming_session_create_with_locale(void *handler_ptr,
                                                                      const webui_protocol_t *protocol_ptr,
                                                                      const webui_locale_pack_t *locale_ptr,
                                                                      const char *entry_id,
                                                                      const char *request_path);

/**
 * Release a streaming session handle.
 *
 * Safe to call on an unfinished session; any buffered bytes are dropped.
 *
 * # Safety
 *
 * `session_ptr` must be a pointer returned by
 * [`webui_streaming_session_create`], or `NULL` for a no-op. It must not be
 * used again afterwards.
 */
void webui_streaming_session_destroy(webui_streaming_session_t *session_ptr);

/**
 * Render until the first runtime boundary occurrence or terminal completion.
 *
 * On success, populates `out_step` with borrowed pointers valid until the next
 * call on `session_ptr` or [`webui_streaming_session_destroy`] and returns
 * `true`. Returns `false` on error with details in [`webui_last_error`].
 *
 * # Safety
 *
 * * `session_ptr` must be a live session handle with no concurrent operation.
 * * `state_json` must be non-null, null-terminated UTF-8 and remain readable
 *   for this call.
 * * `out_step` must be non-null and writable.
 */
bool webui_streaming_session_start(webui_streaming_session_t *session_ptr,
                                   const char *state_json,
                                   struct webui_streaming_step_view_t *out_step);

/**
 * Commit the pending or deferred occurrence through its checkpoint and stop.
 *
 * `mode` must be [`WEBUI_BOUNDARY_MODE_FINAL`] or
 * [`WEBUI_BOUNDARY_MODE_UPDATABLE`]. On success, populates `out_step` with
 * borrowed pointers valid until the next call on `session_ptr` or
 * [`webui_streaming_session_destroy`] and returns `true`.
 *
 * # Safety
 *
 * * `session_ptr` must be a live session handle with no concurrent operation.
 * * `state_json` must be non-null, null-terminated UTF-8 and remain readable
 *   for this call.
 * * `out_step` must be non-null and writable.
 */
bool webui_streaming_session_resume(webui_streaming_session_t *session_ptr,
                                    uint32_t instance_id,
                                    const char *state_json,
                                    webui_boundary_mode_t mode,
                                    struct webui_streaming_step_view_t *out_step);

/**
 * Commit the pending or deferred occurrence against the session's retained state.
 *
 * `mode` must be [`WEBUI_BOUNDARY_MODE_FINAL`] or
 * [`WEBUI_BOUNDARY_MODE_UPDATABLE`]. On success, populates `out_step` with
 * borrowed pointers valid until the next call on `session_ptr` or
 * [`webui_streaming_session_destroy`] and returns `true`.
 *
 * # Safety
 *
 * * `session_ptr` must be a live session handle with no concurrent operation.
 * * `out_step` must be non-null and writable.
 */
bool webui_streaming_session_resume_current(webui_streaming_session_t *session_ptr,
                                            uint32_t instance_id,
                                            webui_boundary_mode_t mode,
                                            struct webui_streaming_step_view_t *out_step);

/**
 * Return the number of deferred boundary occurrences still awaiting resume.
 *
 * Returns `0` and sets [`webui_last_error`] when `session_ptr` is `NULL`.
 *
 * # Safety
 *
 * `session_ptr` must be a live session handle with no concurrent mutation.
 */
uintptr_t webui_streaming_session_deferred_count(const webui_streaming_session_t *session_ptr);

/**
 * Advance past a committed boundary, defer a pending boundary out of order,
 * or emit the terminal record once all deferred boundaries have resumed.
 *
 * On success, populates `out_step` with borrowed pointers valid until the next
 * call on `session_ptr` or [`webui_streaming_session_destroy`] and returns
 * `true`.
 *
 * # Safety
 *
 * * `session_ptr` must be a live session handle with no concurrent operation.
 * * `out_step` must be non-null and writable.
 */
bool webui_streaming_session_advance(webui_streaming_session_t *session_ptr,
                                     struct webui_streaming_step_view_t *out_step);

/**
 * Emit a projected state patch for a committed updatable occurrence.
 *
 * On success, writes borrowed patch bytes and their exact length into
 * `out_bytes` and `out_len` (valid until the next call on `session_ptr` or
 * [`webui_streaming_session_destroy`]) and returns `true`. The caller must
 * NOT pass `*out_bytes` to [`webui_free`]. On failure, returns `false` and
 * leaves `out_bytes`/`out_len` untouched; call [`webui_last_error`] for details.
 *
 * # Safety
 *
 * * `session_ptr` must be a live session handle with no concurrent operation.
 * * `patch_json` must be non-null, null-terminated UTF-8 and remain readable
 *   for this call.
 * * `out_bytes` and `out_len` must be non-null and writable.
 */
bool webui_streaming_session_update(webui_streaming_session_t *session_ptr,
                                    uint32_t instance_id,
                                    const char *patch_json,
                                    const uint8_t **out_bytes,
                                    uintptr_t *out_len);

/**
 * Prepare a compiled UTF-8 `server.json` once for a loaded protocol or shell.
 * The input bytes are not retained. Returns `NULL` on error; see `webui_last_error`.
 * Share this handle across concurrent renders of the same build. The host selects
 * the release, locale and wording variant and owns cache eviction.
 *
 * # Safety
 *
 * `protocol_ptr` must be a live protocol handle and `pack_data` must point to
 * `pack_length` readable bytes in one allocation for the duration of this call.
 */
webui_locale_pack_t *webui_locale_pack_create(const webui_protocol_t *protocol_ptr,
                                              const uint8_t *pack_data,
                                              uintptr_t pack_length);

/**
 * Release a prepared server locale. An open streaming session holds its own reference.
 *
 * # Safety
 *
 * `locale_ptr` must be `NULL` or a live handle from [`webui_locale_pack_create`].
 * Wait for all calls borrowing this handle to return. Never reuse a destroyed pointer.
 */
void webui_locale_pack_destroy(webui_locale_pack_t *locale_ptr);

#ifdef __cplusplus
}  // extern "C"
#endif  // __cplusplus
