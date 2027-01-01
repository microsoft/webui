// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Handler-only WASM exports.

use crate::error::WasmError;
use std::sync::Arc;
use wasm_bindgen::prelude::*;
use webui_handler::plugin::webui::WebUIHydrationPlugin;
use webui_handler::{
    with_thread_local_tape, HandlerError, PreparedLocalePack, Protocol as HandlerProtocol,
    RenderCapacityHints, RenderOptions, ResponseWriter, StateSource, WebUIHandler,
};
#[cfg(feature = "handler-streaming")]
use webui_handler::{
    BoundaryDescriptor, BoundaryInstanceId, BoundaryKey, BoundaryMode, OwnedJsonTape,
    SessionOptions, StreamStep as HandlerStreamStep, StreamingSession as HandlerStreamingSession,
};
#[cfg(feature = "handler-shards")]
use webui_handler::{PreparedShardRoute as HandlerPreparedShardRoute, ShardPlanMode};
#[cfg(test)]
use webui_protocol::WebUIProtocol;

/// Minimal direct JS interop bindings avoiding the `js-sys` dependency tree
/// (`js-sys`, `futures-util`, `futures-core`, `futures-task`, `pin-project-lite`,
/// `slab`, `once_cell`) in handler-only WASM builds.
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_name = Object, typescript_type = "object")]
    pub type JsObject;

    #[wasm_bindgen(js_name = Function, typescript_type = "Function")]
    pub type JsFunction;

    #[wasm_bindgen(method, catch, js_name = call)]
    fn call1(this: &JsFunction, this_arg: &JsValue, arg1: &JsValue) -> Result<JsValue, JsValue>;

    #[wasm_bindgen(js_namespace = Reflect, catch, js_name = get)]
    fn reflect_get(target: &JsValue, key: &JsValue) -> Result<JsValue, JsValue>;
}

#[cfg(any(feature = "handler-streaming", feature = "handler-shards"))]
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = Reflect, catch, js_name = set)]
    fn reflect_set(target: &JsValue, key: &JsValue, value: &JsValue) -> Result<bool, JsValue>;
}

#[cfg(feature = "handler-streaming")]
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(constructor, js_class = "Object")]
    fn new_js_object() -> JsObject;

    #[wasm_bindgen(js_name = Uint8Array, typescript_type = "Uint8Array")]
    type JsUint8Array;

    #[wasm_bindgen(constructor, js_class = "Uint8Array")]
    fn new_uint8_array_from_slice(data: &[u8]) -> JsUint8Array;
}

#[cfg(feature = "handler-shards")]
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_name = Error, typescript_type = "Error")]
    type JsError;

    #[wasm_bindgen(constructor, js_class = "Error")]
    fn new_js_error(message: &str) -> JsError;
}

const STREAM_CHUNK_SIZE: usize = 16 * 1024;

webui_handler::define_string_response_writer!(StringWriter, content);

/// A writer that batches rendered fragments before crossing into JavaScript.
struct CallbackWriter<'a> {
    on_chunk: &'a JsFunction,
    buffer: String,
}

impl<'a> CallbackWriter<'a> {
    fn new(on_chunk: &'a JsFunction) -> Self {
        Self {
            on_chunk,
            buffer: String::with_capacity(STREAM_CHUNK_SIZE),
        }
    }

    fn flush(&mut self) -> webui_handler::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }

        let chunk = std::mem::replace(&mut self.buffer, String::with_capacity(STREAM_CHUNK_SIZE));
        self.on_chunk
            .call1(&JsValue::UNDEFINED, &JsValue::from_str(&chunk))
            .map(|_| ())
            .map_err(|error| HandlerError::Writer(format!("{error:?}")))
    }
}

impl ResponseWriter for CallbackWriter<'_> {
    fn write(&mut self, content: &str) -> webui_handler::Result<()> {
        self.buffer.push_str(content);
        if self.buffer.len() >= STREAM_CHUNK_SIZE {
            self.flush()?;
        }
        Ok(())
    }

    fn write_attribute(&mut self, name: &str, value: &str) -> webui_handler::Result<()> {
        webui_handler::append_attribute_to_string(&mut self.buffer, name, value);
        if self.buffer.len() >= STREAM_CHUNK_SIZE {
            self.flush()?;
        }
        Ok(())
    }

    fn write_boolean_attribute(&mut self, name: &str) -> webui_handler::Result<()> {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HandlerPluginKind {
    WebUI,
}

impl HandlerPluginKind {
    fn parse(name: &str) -> Result<Self, WasmError> {
        match name {
            "webui" => Ok(Self::WebUI),
            "fast" | "fast-v2" | "fast-v3" => {
                Err(WasmError::UnsupportedFastPlugin(name.to_string()))
            }
            other => Err(WasmError::UnknownPlugin(other.to_string())),
        }
    }
}

struct WasmRenderOptions {
    entry: String,
    request_path: String,
}

impl Default for WasmRenderOptions {
    fn default() -> Self {
        Self {
            entry: "index.html".to_string(),
            request_path: "/".to_string(),
        }
    }
}

// A prepared route can outlive its originating JS view. Keep the handler and
// language together, borrowing the pack for synchronous calls only.
#[derive(Clone)]
struct Renderer {
    handler: Arc<WebUIHandler>,
    locale_pack: Option<PreparedLocalePack>,
}

impl Renderer {
    fn options<'a>(&'a self, entry: &'a str, request_path: &'a str) -> RenderOptions<'a> {
        let options = RenderOptions::new(entry, request_path);
        match &self.locale_pack {
            Some(pack) => options.with_locale_pack(pack),
            None => options,
        }
    }

    #[cfg(feature = "handler-streaming")]
    fn session_options(
        &self,
        entry: String,
        request_path: String,
        options: Option<JsObject>,
    ) -> Result<SessionOptions, JsValue> {
        let mut session = SessionOptions::new(entry, request_path);
        if let Some(options) = options {
            session.nonce = optional_string_property(&options, "nonce")?;
            session.head_inject = optional_string_property(&options, "headInject")?;
            session.body_inject = optional_string_property(&options, "bodyInject")?;
        }
        if let Some(pack) = &self.locale_pack {
            session = session.with_locale_pack(pack);
        }
        Ok(session)
    }
}

/// A decoded protocol with reusable indices for repeated WASM renders.
#[wasm_bindgen]
pub struct Protocol {
    inner: Arc<HandlerProtocol>,
    renderer: Renderer,
    output_capacity_hints: Arc<RenderCapacityHints>,
}

#[wasm_bindgen]
impl Protocol {
    /// Decode `WUP2` binary protocol bytes once for repeated rendering.
    ///
    /// Takes ownership of the copied wire buffer so it is freed back to the
    /// WASM allocator immediately after `WUP2` decoding, before runtime
    /// indices are allocated.
    #[wasm_bindgen(constructor)]
    pub fn new(protocol_bytes: Vec<u8>, plugin: Option<String>) -> Result<Protocol, JsValue> {
        let plugin = parse_optional_plugin(plugin.as_deref())
            .map_err(|error| JsValue::from_str(&error.to_string()))?;
        let inner = HandlerProtocol::from_owned_bytes(protocol_bytes)
            .map_err(|error| JsValue::from_str(&format!("Protocol error: {error}")))?;
        Ok(Self::from_inner(inner, plugin))
    }

    /// Prepare the contents of `server.json` once and return a new `Protocol`
    /// view. The original view is unchanged. Both share the decoded protocol,
    /// handler and shard residency. Free each view independently with `free()`.
    #[must_use = "the locale is bound only to the returned view"]
    #[wasm_bindgen(js_name = withLocalePack)]
    pub fn with_locale_pack(&self, server_json: &str) -> Result<Protocol, JsValue> {
        let pack = self
            .inner
            .prepare_locale_pack(server_json)
            .map_err(handler_error)?;
        Ok(Self {
            inner: Arc::clone(&self.inner),
            renderer: Renderer {
                handler: Arc::clone(&self.renderer.handler),
                locale_pack: Some(pack),
            },
            output_capacity_hints: Arc::clone(&self.output_capacity_hints),
        })
    }

    /// Decode a route-split shell envelope (`shell.<64-hex>.bin`).
    ///
    /// Takes an owned `Vec<u8>` so the JS->WASM copy buffer is dropped
    /// immediately after `WUP2` decode and before index construction.
    #[cfg(feature = "handler-shards")]
    #[wasm_bindgen(js_name = fromShell)]
    pub fn from_shell(shell_bytes: Vec<u8>, plugin: Option<String>) -> Result<Protocol, JsValue> {
        let plugin = parse_optional_plugin(plugin.as_deref())
            .map_err(|error| JsValue::from_str(&error.to_string()))?;
        let shell = webui_protocol::shards::decode_protocol_shell(&shell_bytes)
            .map_err(|error| JsValue::from_str(&format!("Protocol shell error: {error}")))?;
        drop(shell_bytes);
        let inner = HandlerProtocol::from_decoded_shell(shell)
            .map_err(|error| JsValue::from_str(&format!("Protocol shell error: {error}")))?;
        Ok(Self::from_inner(inner, plugin))
    }

    /// Whether this protocol was loaded from a route-split shell envelope.
    #[cfg(feature = "handler-shards")]
    #[wasm_bindgen(js_name = isSharded)]
    pub fn is_sharded(&self) -> bool {
        self.inner.is_sharded()
    }

    /// Opaque content build identity (`"sha256:..."`).
    #[cfg(feature = "handler-shards")]
    #[wasm_bindgen(js_name = buildId)]
    pub fn build_id(&self) -> String {
        self.inner.build_id().to_string()
    }

    /// Verify SHA-256 + directory integrity and load one shard binary (`idempotent`).
    ///
    /// Takes an owned `Vec<u8>` so the copy buffer is freed immediately on return.
    #[cfg(feature = "handler-shards")]
    #[wasm_bindgen(js_name = loadShard)]
    pub fn load_shard(&self, shard_id: u32, shard_bytes: Vec<u8>) -> Result<(), JsValue> {
        let result = self
            .inner
            .load_shard(shard_id, &shard_bytes)
            .map_err(shard_handler_error);
        drop(shard_bytes);
        result
    }

    /// Evict a resident non-shell shard, returning `true` if previously loaded.
    #[cfg(feature = "handler-shards")]
    #[wasm_bindgen(js_name = evictShard)]
    pub fn evict_shard(&self, shard_id: u32) -> bool {
        self.inner.evict_shard(shard_id)
    }

    /// Return currently resident non-shell shard IDs as a compact `Uint32Array`.
    #[cfg(feature = "handler-shards")]
    #[wasm_bindgen(js_name = loadedShards)]
    pub fn loaded_shards(&self) -> Vec<u32> {
        self.inner.loaded_shards()
    }

    /// Configure an optional automatic LRU cap on resident non-shell shards.
    #[cfg(feature = "handler-shards")]
    #[wasm_bindgen(js_name = setMaxLoadedShards)]
    pub fn set_max_loaded_shards(&self, cap: Option<u32>) {
        self.inner.set_max_loaded_shards(cap.map(|c| c as usize));
    }

    /// Prepare a route in one call: matches the route, atomically reserves its
    /// required shard set, and returns a reusable `PreparedShardRoute` handle.
    #[cfg(feature = "handler-shards")]
    #[wasm_bindgen(js_name = prepareShardRoute)]
    pub fn prepare_shard_route(
        &self,
        entry: &str,
        request_path: &str,
        mode: Option<String>,
    ) -> Result<PreparedShardRoute, JsValue> {
        let plan_mode = parse_shard_plan_mode(mode.as_deref())?;
        let route = self
            .inner
            .prepare_shard_route(entry, request_path, plan_mode)
            .map_err(shard_handler_error)?;
        Ok(PreparedShardRoute {
            inner: route,
            renderer: self.renderer.clone(),
            entry: entry.to_string(),
            request_path: request_path.to_string(),
        })
    }

    /// Render from an existing JSON string.
    #[wasm_bindgen(js_name = render)]
    pub fn render(&self, state_json: &str, options: Option<JsObject>) -> Result<String, JsValue> {
        let options =
            parse_render_options(options).map_err(|error| JsValue::from_str(&error.to_string()))?;
        self.render_json(state_json, &options)
            .map_err(|error| JsValue::from_str(&error.to_string()))
    }

    /// Stream from an existing JSON string in bounded chunks.
    #[wasm_bindgen(js_name = renderStream)]
    pub fn render_stream(
        &self,
        state_json: &str,
        on_chunk: &JsFunction,
        options: Option<JsObject>,
    ) -> Result<(), JsValue> {
        let options =
            parse_render_options(options).map_err(|error| JsValue::from_str(&error.to_string()))?;
        let options = self.renderer.options(&options.entry, &options.request_path);
        let result = with_thread_local_tape(state_json, |tape| {
            let mut writer = CallbackWriter::new(on_chunk);
            self.renderer
                .handler
                .render(&self.inner, tape, &options, &mut writer)?;
            writer.flush().map_err(WasmError::Render)
        })
        .unwrap_or_else(|error| Err(WasmError::State(error.to_string())));
        result.map_err(|error| JsValue::from_str(&error.to_string()))
    }

    /// Produce a complete partial-navigation response.
    #[cfg(feature = "handler-partial")]
    #[wasm_bindgen(js_name = renderPartial)]
    pub fn render_partial(
        &self,
        state_json: &str,
        entry_id: &str,
        request_path: &str,
        inventory_hex: &str,
    ) -> Result<String, JsValue> {
        let options = self
            .renderer
            .options(entry_id, request_path)
            .with_style_inventory(inventory_hex);
        self.inner
            .render_partial_json_with_options(state_json, &options)
            .map_err(|error| {
                #[cfg(feature = "handler-shards")]
                {
                    shard_handler_error_prefixed(error, "render_partial failed")
                }
                #[cfg(not(feature = "handler-shards"))]
                {
                    JsValue::from_str(&format!("render_partial failed: {error}"))
                }
            })
    }

    /// Return CSS token names in build order.
    #[wasm_bindgen(js_name = tokens)]
    pub fn tokens(&self) -> Vec<String> {
        self.inner.tokens().to_vec()
    }

    /// Open a host-driven progressive response for a streaming entry.
    ///
    /// Unlike `renderStream`, which pushes every chunk through one callback
    /// during a single synchronous call, the returned session hands each chunk
    /// back so the host owns the socket, the write order, and backpressure.
    #[cfg(feature = "handler-streaming")]
    #[wasm_bindgen(js_name = streamResponse)]
    pub fn stream_response(
        &self,
        entry: String,
        request_path: String,
        options: Option<JsObject>,
    ) -> Result<StreamingSession, JsValue> {
        let session_options = self
            .renderer
            .session_options(entry, request_path, options)?;
        HandlerStreamingSession::new(
            Arc::clone(&self.renderer.handler),
            Arc::clone(&self.inner),
            session_options,
        )
        .map(|inner| StreamingSession { inner })
        .map_err(handler_error)
    }
}

/// A progressive HTML response driven one semantic step at a time from JavaScript.
///
/// `start()`, `resume()`, and `advance()` return
/// `{ bytes, done, boundary? }`, where `bytes` is a `Uint8Array` and a boundary is
/// `{ instanceId, declarationId, owner, name, key }`. Boundary keys retain
/// their authored JSON type: strings are JavaScript strings and finite numbers
/// are JavaScript numbers.
///
/// ```js
/// const session = protocol.streamResponse('index.html', '/');
/// let step = session.start(JSON.stringify(shellState));
/// controller.enqueue(step.bytes);
/// while (!step.done) {
///   const { instanceId, name, key } = step.boundary;
///   const state = await loadBoundary(name, key);
///   step = session.resume(instanceId, JSON.stringify(state), 'updatable');
///   controller.enqueue(step.bytes);
///   step = session.advance();
///   controller.enqueue(step.bytes);
/// }
/// ```
#[cfg(feature = "handler-streaming")]
#[wasm_bindgen]
pub struct StreamingSession {
    inner: HandlerStreamingSession,
}

#[cfg(feature = "handler-streaming")]
#[wasm_bindgen]
impl StreamingSession {
    /// Render until the first runtime boundary occurrence or terminal.
    #[wasm_bindgen(js_name = start)]
    pub fn start(&mut self, state_json: &str) -> Result<JsObject, JsValue> {
        let state = session_tape(state_json)?;
        let step = self.inner.start_tape(state).map_err(handler_error)?;
        stream_step_object(step)
    }

    /// Commit the pending occurrence through its checkpoint, then stop.
    ///
    /// `mode` is `"final"` (default) or `"updatable"`. Only updatable
    /// boundaries accept later `update()` calls.
    #[wasm_bindgen(js_name = resume)]
    pub fn resume(
        &mut self,
        instance_id: u32,
        state_json: &str,
        mode: Option<String>,
    ) -> Result<JsObject, JsValue> {
        let mode = parse_boundary_mode(mode.as_deref())?;
        let step = with_thread_local_tape(state_json, |tape| {
            self.inner
                .resume_borrowed_tape(BoundaryInstanceId::from_raw(instance_id), *tape, mode)
                .map_err(handler_error)
        })
        .unwrap_or_else(|error| {
            Err(JsValue::from_str(
                &WasmError::State(error.to_string()).to_string(),
            ))
        })?;
        stream_step_object(step)
    }

    /// Commit the pending or deferred occurrence against the retained state snapshot.
    #[wasm_bindgen(js_name = resumeCurrent)]
    pub fn resume_current(
        &mut self,
        instance_id: u32,
        mode: Option<String>,
    ) -> Result<JsObject, JsValue> {
        let mode = parse_boundary_mode(mode.as_deref())?;
        let step = self
            .inner
            .resume_current(BoundaryInstanceId::from_raw(instance_id), mode)
            .map_err(handler_error)?;
        stream_step_object(step)
    }

    /// Advance past a committed boundary, defer a pending boundary out of order,
    /// or emit the terminal record once all deferred boundaries have resumed.
    #[wasm_bindgen(js_name = advance)]
    pub fn advance(&mut self) -> Result<JsObject, JsValue> {
        let step = self.inner.advance().map_err(handler_error)?;
        stream_step_object(step)
    }

    /// Number of deferred boundary occurrences still awaiting `resume()` / `resumeCurrent()`.
    #[wasm_bindgen(js_name = deferredCount)]
    pub fn deferred_count(&self) -> u32 {
        u32::try_from(self.inner.deferred_count()).unwrap_or(u32::MAX)
    }

    /// Push a projected state patch to a committed updatable boundary.
    #[wasm_bindgen(js_name = update)]
    pub fn update(&mut self, instance_id: u32, patch_json: &str) -> Result<Vec<u8>, JsValue> {
        with_thread_local_tape(patch_json, |tape| {
            self.inner
                .update_borrowed_tape(BoundaryInstanceId::from_raw(instance_id), *tape)
                .map_err(handler_error)
        })
        .unwrap_or_else(|error| {
            Err(JsValue::from_str(
                &WasmError::State(error.to_string()).to_string(),
            ))
        })
    }
}

#[cfg(feature = "handler-streaming")]
fn stream_step_object(step: HandlerStreamStep) -> Result<JsObject, JsValue> {
    let result = JsObject::new_js_object();
    let bytes = JsUint8Array::new_uint8_array_from_slice(step.bytes.as_slice());
    set_object_property(&result, "bytes", bytes.as_ref())?;
    set_object_property(&result, "done", &JsValue::from_bool(step.done))?;
    if let Some(boundary) = step.boundary {
        let boundary = boundary_object(boundary)?;
        set_object_property(&result, "boundary", boundary.as_ref())?;
    }
    Ok(result)
}

#[cfg(feature = "handler-streaming")]
fn boundary_object(boundary: BoundaryDescriptor) -> Result<JsObject, JsValue> {
    let result = JsObject::new_js_object();
    set_object_property(
        &result,
        "instanceId",
        &JsValue::from_f64(f64::from(boundary.instance_id.raw())),
    )?;
    set_object_property(
        &result,
        "declarationId",
        &JsValue::from_f64(f64::from(boundary.declaration_id)),
    )?;
    set_object_property(&result, "owner", &JsValue::from_str(&boundary.owner))?;
    set_object_property(&result, "name", &JsValue::from_str(&boundary.name))?;
    set_object_property(
        &result,
        "deferrable",
        &JsValue::from_bool(boundary.deferrable),
    )?;
    if let Some(key) = boundary.key {
        set_object_property(&result, "key", &boundary_key_value(key)?)?;
    }
    Ok(result)
}

#[cfg(feature = "handler-streaming")]
fn boundary_key_value(key: BoundaryKey) -> Result<JsValue, JsValue> {
    match key {
        BoundaryKey::String(value) => Ok(JsValue::from_str(&value)),
        BoundaryKey::Number(value) => value.as_f64().map(JsValue::from_f64).ok_or_else(|| {
            JsValue::from_str("boundary key cannot be represented as a JavaScript number")
        }),
    }
}

#[cfg(feature = "handler-streaming")]
fn set_object_property(object: &JsObject, key: &str, value: &JsValue) -> Result<(), JsValue> {
    let written = reflect_set(object.as_ref(), &JsValue::from_str(key), value)
        .map_err(|_| JsValue::from_str(&format!("failed to set StreamStep '{key}' property")))?;
    if written {
        Ok(())
    } else {
        Err(JsValue::from_str(&format!(
            "failed to set StreamStep '{key}' property"
        )))
    }
}

#[cfg(feature = "handler-streaming")]
fn session_tape(state_json: &str) -> Result<Arc<OwnedJsonTape>, JsValue> {
    OwnedJsonTape::parse_str(state_json)
        .map(Arc::new)
        .map_err(|error| JsValue::from_str(&WasmError::State(error.to_string()).to_string()))
}

#[cfg(feature = "handler-streaming")]
fn parse_boundary_mode(mode: Option<&str>) -> Result<BoundaryMode, JsValue> {
    match mode {
        None | Some("final") => Ok(BoundaryMode::Final),
        Some("updatable") => Ok(BoundaryMode::Updatable),
        Some(other) => Err(JsValue::from_str(&format!(
            "unknown boundary mode '{other}'; expected 'final' or 'updatable'"
        ))),
    }
}

#[cold]
#[inline(never)]
fn handler_error(error: HandlerError) -> JsValue {
    JsValue::from_str(&error.to_string())
}

#[cfg(feature = "handler-streaming")]
fn optional_string_property(options: &JsObject, key: &str) -> Result<Option<String>, JsValue> {
    let value = reflect_get(options.as_ref(), &JsValue::from_str(key))
        .map_err(|_| JsValue::from_str(&format!("failed to read '{key}' option")))?;
    if value.is_undefined() || value.is_null() {
        return Ok(None);
    }
    value
        .as_string()
        .map(Some)
        .ok_or_else(|| JsValue::from_str(&format!("'{key}' must be a string")))
}

/// Prepared route handle pinning required shards with a numeric hot-path API.
#[cfg(feature = "handler-shards")]
#[wasm_bindgen]
pub struct PreparedShardRoute {
    inner: HandlerPreparedShardRoute,
    renderer: Renderer,
    entry: String,
    request_path: String,
}

#[cfg(feature = "handler-shards")]
#[wasm_bindgen]
impl PreparedShardRoute {
    /// Required non-shell shard IDs in topological dependency order.
    #[wasm_bindgen(js_name = requiredShardIds)]
    pub fn required_shard_ids(&self) -> Vec<u32> {
        self.inner.required_shard_ids().to_vec()
    }

    /// Non-shell shard IDs not yet resident when this route was prepared/refreshed.
    #[wasm_bindgen(js_name = missingShardIds)]
    pub fn missing_shard_ids(&self) -> Vec<u32> {
        self.inner.missing_shard_ids().to_vec()
    }

    /// Whether every required shard is resident and ready to render.
    #[wasm_bindgen(js_name = isReady)]
    pub fn is_ready(&self) -> bool {
        self.inner.is_ready()
    }

    /// Re-check residency after calling `protocol.loadShard(...)`, without rematching.
    #[wasm_bindgen(js_name = refresh)]
    pub fn refresh(&mut self) -> Result<bool, JsValue> {
        self.inner.refresh().map_err(shard_handler_error)
    }

    /// Render a full document or fragment using the pinned resident view.
    ///
    /// Optionally accepts `{ nonce?, headInject?, bodyInject?, inventory?, styleInventory? }`.
    #[wasm_bindgen(js_name = render)]
    pub fn render(&self, state_json: &str, options: Option<JsObject>) -> Result<String, JsValue> {
        let mut nonce = None;
        let mut head_inject = None;
        let mut body_inject = None;
        let mut inventory = None;
        let mut style_inventory = None;
        if let Some(opts) = options {
            nonce = shard_optional_string_prop(&opts, "nonce")?;
            head_inject = shard_optional_string_prop(&opts, "headInject")?;
            body_inject = shard_optional_string_prop(&opts, "bodyInject")?;
            inventory = shard_optional_string_prop(&opts, "inventory")?;
            style_inventory = shard_optional_string_prop(&opts, "styleInventory")?;
        }
        let mut render_options = self.renderer.options(&self.entry, &self.request_path);
        render_options.nonce = nonce.as_deref();
        render_options.head_inject = head_inject.as_deref();
        render_options.body_inject = body_inject.as_deref();
        render_options.inventory = inventory.as_deref();
        render_options.style_inventory = style_inventory.as_deref();

        let mut writer = StringWriter {
            content: String::with_capacity(4096),
        };
        let result = with_thread_local_tape(state_json, |tape| {
            self.inner
                .render_with(&self.renderer.handler, tape, &render_options, &mut writer)
                .map_err(shard_handler_error)
        })
        .unwrap_or_else(|error| {
            Err(JsValue::from_str(
                &WasmError::State(error.to_string()).to_string(),
            ))
        });
        result?;
        Ok(writer.content)
    }

    /// Render a partial-navigation JSON response using the pinned resident view.
    #[cfg(feature = "handler-partial")]
    #[wasm_bindgen(js_name = renderPartial)]
    pub fn render_partial(
        &self,
        state_json: &str,
        style_inventory: &str,
    ) -> Result<String, JsValue> {
        let options = self
            .renderer
            .options(&self.entry, &self.request_path)
            .with_style_inventory(style_inventory);
        self.inner
            .render_partial_json_with_options(state_json, &options)
            .map_err(shard_handler_error)
    }

    /// Open a progressive `StreamingSession` pinned to this route's immutable view.
    #[cfg(feature = "handler-streaming")]
    #[wasm_bindgen(js_name = streamResponse)]
    pub fn stream_response(&self, options: Option<JsObject>) -> Result<StreamingSession, JsValue> {
        let session_options = self.renderer.session_options(
            self.entry.clone(),
            self.request_path.clone(),
            options,
        )?;
        self.inner
            .stream_response(Arc::clone(&self.renderer.handler), session_options)
            .map(|inner| StreamingSession { inner })
            .map_err(shard_handler_error)
    }
}

#[cfg(feature = "handler-shards")]
fn shard_optional_string_prop(options: &JsObject, key: &str) -> Result<Option<String>, JsValue> {
    let value = reflect_get(options.as_ref(), &JsValue::from_str(key))
        .map_err(|_| JsValue::from_str(&format!("failed to read '{key}' option")))?;
    if value.is_undefined() || value.is_null() {
        return Ok(None);
    }
    value
        .as_string()
        .map(Some)
        .ok_or_else(|| JsValue::from_str(&format!("'{key}' must be a string")))
}

#[cfg(feature = "handler-shards")]
fn parse_shard_plan_mode(mode: Option<&str>) -> Result<ShardPlanMode, JsValue> {
    match mode {
        None | Some("buffered") => Ok(ShardPlanMode::Buffered),
        Some("streaming") => Ok(ShardPlanMode::Streaming),
        Some(other) => Err(JsValue::from_str(&format!(
            "unknown shard plan mode '{other}'; expected 'buffered' or 'streaming'"
        ))),
    }
}

#[cfg(feature = "handler-shards")]
#[cold]
#[inline(never)]
fn shard_handler_error(error: HandlerError) -> JsValue {
    shard_handler_error_inner(error, None)
}

#[cfg(all(feature = "handler-shards", feature = "handler-partial"))]
#[cold]
#[inline(never)]
fn shard_handler_error_prefixed(error: HandlerError, prefix: &str) -> JsValue {
    shard_handler_error_inner(error, Some(prefix))
}

#[cfg(feature = "handler-shards")]
#[cold]
#[inline(never)]
fn shard_handler_error_inner(error: HandlerError, prefix: Option<&str>) -> JsValue {
    if let HandlerError::MissingShard(ref missing) = error {
        let js_err = JsError::new_js_error(&missing.to_string());
        let _ = reflect_set(
            js_err.as_ref(),
            &JsValue::from_str("code"),
            &JsValue::from_str("WEBUI_MISSING_SHARD"),
        );
        let _ = reflect_set(
            js_err.as_ref(),
            &JsValue::from_str("shardId"),
            &JsValue::from_f64(f64::from(missing.shard_id)),
        );
        let _ = reflect_set(
            js_err.as_ref(),
            &JsValue::from_str("shardName"),
            &JsValue::from_str(&missing.shard_name),
        );
        let _ = reflect_set(
            js_err.as_ref(),
            &JsValue::from_str("href"),
            &JsValue::from_str(&missing.href),
        );
        let _ = reflect_set(
            js_err.as_ref(),
            &JsValue::from_str("fragmentId"),
            &JsValue::from_str(&missing.fragment_id),
        );
        return js_err.into();
    }
    match prefix {
        Some(p) => JsValue::from_str(&format!("{p}: {error}")),
        None => JsValue::from_str(&error.to_string()),
    }
}

#[cfg(test)]
pub(crate) fn render_protocol_to_string(
    protocol: &WebUIProtocol,
    state_json: &str,
    entry: &str,
    request_path: &str,
    plugin: Option<HandlerPluginKind>,
) -> Result<String, WasmError> {
    let options = WasmRenderOptions {
        entry: entry.to_string(),
        request_path: request_path.to_string(),
    };
    let protocol = Protocol::from_inner(HandlerProtocol::new(protocol.clone()), plugin);
    protocol.render_json(state_json, &options)
}

impl Protocol {
    fn from_inner(inner: HandlerProtocol, plugin: Option<HandlerPluginKind>) -> Self {
        Self {
            inner: Arc::new(inner),
            renderer: Renderer {
                handler: Arc::new(create_handler(plugin)),
                locale_pack: None,
            },
            output_capacity_hints: Arc::new(RenderCapacityHints::new()),
        }
    }

    fn render_json(
        &self,
        state_json: &str,
        options: &WasmRenderOptions,
    ) -> Result<String, WasmError> {
        with_thread_local_tape(state_json, |tape| self.render_state(tape, options))
            .unwrap_or_else(|error| Err(WasmError::State(error.to_string())))
    }

    fn render_state<S: StateSource + ?Sized>(
        &self,
        state: &S,
        options: &WasmRenderOptions,
    ) -> Result<String, WasmError> {
        let capacity = self
            .output_capacity_hints
            .load(&options.entry, &options.request_path);
        let mut writer = StringWriter::with_capacity(capacity);
        self.renderer.handler.render(
            &self.inner,
            state,
            &self.renderer.options(&options.entry, &options.request_path),
            &mut writer,
        )?;
        self.output_capacity_hints.store(
            &options.entry,
            &options.request_path,
            writer.content.len(),
        );
        Ok(writer.content)
    }
}

pub(crate) fn parse_optional_plugin(
    plugin: Option<&str>,
) -> Result<Option<HandlerPluginKind>, WasmError> {
    plugin.map(HandlerPluginKind::parse).transpose()
}

fn parse_render_options(options: Option<JsObject>) -> Result<WasmRenderOptions, WasmError> {
    let mut parsed = WasmRenderOptions::default();
    let Some(options) = options else {
        return Ok(parsed);
    };

    if let Some(entry) = optional_string_field(options.as_ref(), "entry")? {
        parsed.entry = entry;
    }
    if let Some(request_path) = optional_string_field(options.as_ref(), "requestPath")? {
        parsed.request_path = request_path;
    }
    Ok(parsed)
}

fn optional_string_field(options: &JsValue, field: &str) -> Result<Option<String>, WasmError> {
    let value = reflect_get(options, &JsValue::from_str(field)).map_err(|_| {
        WasmError::InvalidOptions(format!("failed to read `{field}` from options object"))
    })?;
    if value.is_null() || value.is_undefined() {
        return Ok(None);
    }
    value.as_string().map(Some).ok_or_else(|| {
        WasmError::InvalidOptions(format!("`{field}` must be a string when provided"))
    })
}

fn create_handler(plugin: Option<HandlerPluginKind>) -> WebUIHandler {
    match plugin {
        Some(HandlerPluginKind::WebUI) => {
            WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()))
        }
        None => WebUIHandler::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn structural_fragment(value: &str) -> webui_protocol::WebUIFragment {
        let mut token = String::with_capacity("}}}webui:".len() + value.len());
        token.push_str("}}}webui:");
        token.push_str(value);
        webui_protocol::WebUIFragment::signal(token, true)
    }

    #[test]
    fn parse_plugin_accepts_only_webui() {
        assert_eq!(
            parse_optional_plugin(Some("webui")).unwrap(),
            Some(HandlerPluginKind::WebUI)
        );
        assert_eq!(parse_optional_plugin(None).unwrap(), None);
        for fast_name in ["fast", "fast-v2", "fast-v3"] {
            let err = parse_optional_plugin(Some(fast_name)).unwrap_err();
            assert_eq!(
                err.to_string(),
                format!(
                    "Plugin \"{fast_name}\" is not included in WASM bundles. Use a native Rust, Node, or FFI host for FAST hydration, or use \"webui\" / plain SSR in WASM."
                )
            );
        }
        let err = parse_optional_plugin(Some("unknown")).unwrap_err();
        assert_eq!(
            err.to_string(),
            "Unknown plugin: unknown. Use \"webui\" or omit the plugin for plain SSR."
        );
    }

    #[test]
    fn protocol_render_learns_route_output_capacity() {
        use std::collections::HashMap;
        use webui_protocol::{FragmentList, WebUIFragment};

        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<p>capacity</p>".repeat(1024)),
                    WebUIFragment::signal("name".to_string(), true),
                ],
                contains_boundary: false,
            },
        );
        let bytes = WebUIProtocol::new(fragments)
            .to_bytes()
            .expect("protocol should serialize");
        let protocol = Protocol::new(bytes, None).expect("protocol should load");
        let cold_capacity = protocol.output_capacity_hints.load("index.html", "/");

        let first = protocol
            .render(r#"{"name":"first"}"#, None)
            .expect("first render should succeed");
        let second = protocol
            .render(r#"{"name":"first"}"#, None)
            .expect("second render should succeed");

        assert!(first.len() > cold_capacity);
        assert_eq!(
            protocol.output_capacity_hints.load("index.html", "/"),
            first.len()
        );
        assert_eq!(second, first);
    }

    #[test]
    fn locale_views_share_the_runtime_but_not_the_language() {
        use std::collections::HashMap;
        use webui_protocol::{
            i18n::MessageUse, web_ui_fragment::Fragment, FragmentList, WebUIFragment,
        };

        let mut ir = WebUIProtocol::new(HashMap::from([(
            "index.html".into(),
            FragmentList {
                fragments: vec![WebUIFragment {
                    fragment: Some(Fragment::Message(Box::new(MessageUse {
                        key: "title".into(),
                        args: Vec::new(),
                        slot: 0,
                    }))),
                }],
                ..Default::default()
            },
        )]));
        ir.build_id = "test".into();
        let base = Protocol::from_inner(HandlerProtocol::new(ir), None);
        let en = base
            .with_locale_pack(r#"{"id":"test","locale":"en","messages":["Inbox"]}"#)
            .unwrap();
        let fr = en
            .with_locale_pack(r#"{"id":"test","locale":"fr","messages":["Boîte"]}"#)
            .unwrap();
        assert!(Arc::ptr_eq(&base.inner, &fr.inner));
        assert!(Arc::ptr_eq(&base.renderer.handler, &fr.renderer.handler));
        assert!(matches!(
            base.render_json("{}", &WasmRenderOptions::default()),
            Err(WasmError::Render(HandlerError::InvalidState(_)))
        ));
        assert_eq!(en.render("{}", None).unwrap(), "Inbox");
        drop(en);
        drop(base);
        assert_eq!(fr.render("{}", None).unwrap(), "Boîte");
    }

    #[test]
    fn render_projects_state_to_component_hydration_keys() {
        use std::collections::HashMap;
        use webui_protocol::{
            ComponentData, FragmentList, InitialStateStrategy, StateProjectionMode, WebUIFragment,
        };

        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>"),
                    structural_fragment("head_end"),
                    WebUIFragment::raw("</head><body>"),
                    WebUIFragment::component("client-card"),
                    structural_fragment("body_end"),
                    WebUIFragment::raw("</body></html>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "client-card".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>client</p>")],
                contains_boundary: false,
            },
        );
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.initial_state_strategy = InitialStateStrategy::Components as i32;
        protocol.components.insert(
            "client-card".to_string(),
            ComponentData {
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec!["kept".to_string()],
                ..Default::default()
            },
        );

        let rendered = render_protocol_to_string(
            &protocol,
            r#"{"kept":"KEPT_VALUE_WASM","dropped":"DROPPED_VALUE_WASM"}"#,
            "index.html",
            "/",
            Some(HandlerPluginKind::WebUI),
        )
        .expect("render should succeed");

        // Only the hydratable key reaches the bootstrap state block...
        assert!(
            rendered.contains(r#""kept":"KEPT_VALUE_WASM""#),
            "hydratable key missing from bootstrap state:\n{rendered}"
        );
        // ...the non-hydratable key is projected out entirely.
        assert!(
            !rendered.contains("DROPPED_VALUE_WASM"),
            "server-only value leaked into render:\n{rendered}"
        );
        assert!(
            !rendered.contains("dropped"),
            "server-only key name leaked into render:\n{rendered}"
        );
    }

    #[cfg(all(feature = "parser", feature = "handler-streaming"))]
    mod streaming_tests {
        use std::collections::HashMap;

        use super::*;

        fn session(html: &str) -> HandlerStreamingSession {
            let files = HashMap::from([("index.html".to_string(), html.to_string())]);
            let protocol = crate::parser::parse_to_protocol(&files, "index.html", &[])
                .expect("protocol should parse");
            HandlerStreamingSession::new(
                Arc::new(WebUIHandler::new()),
                Arc::new(HandlerProtocol::new(protocol)),
                SessionOptions::new("index.html", "/"),
            )
            .expect("session should open")
        }

        fn state(json: &str) -> serde_json::Value {
            serde_json::from_str(json).expect("state should parse")
        }

        #[test]
        fn streaming_steps_preserve_key_types_and_checkpoint_segments() {
            let mut session = session(concat!(
                "<html><head></head><body>",
                r#"<boundary name="first" key="{{firstId}}"><p>{{firstLabel}}</p></boundary>"#,
                "<span>between</span>",
                r#"<boundary name="second" key="{{secondId}}"><p>{{secondLabel}}</p></boundary>"#,
                "<footer>tail</footer>",
                "</body></html>",
            ));
            let state =
                state(r#"{"firstId":"alpha","firstLabel":"a","secondId":20,"secondLabel":"b"}"#);

            let first = session
                .start(&state)
                .expect("start should discover first boundary");
            assert!(!first.done);
            assert!(!first.bytes.is_empty());
            let first_boundary = first.boundary.expect("first boundary should be returned");
            assert_eq!(first_boundary.instance_id.raw(), 0);
            assert_eq!(first_boundary.declaration_id, 0);
            assert_eq!(first_boundary.owner.as_ref(), "index.html");
            assert_eq!(first_boundary.name.as_ref(), "first");
            assert_eq!(
                first_boundary.key,
                Some(BoundaryKey::String("alpha".to_string()))
            );

            let resumed = session
                .resume(first_boundary.instance_id, &state, BoundaryMode::Final)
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
            let next_text =
                std::str::from_utf8(&next.bytes).expect("advance output should be UTF-8");
            assert!(next_text.contains("between"));
            assert!(!next_text.contains(">b<"));
            let second_boundary = next.boundary.expect("second boundary should be returned");
            assert_eq!(second_boundary.instance_id.raw(), 1);
            assert_eq!(second_boundary.declaration_id, 1);
            assert_eq!(second_boundary.name.as_ref(), "second");
            assert_eq!(second_boundary.key, Some(BoundaryKey::Number(20.into())));

            let resumed = session
                .resume(second_boundary.instance_id, &state, BoundaryMode::Final)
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
        fn streaming_update_returns_bytes_for_updatable_occurrence() {
            let mut session = session(concat!(
                "<html><head></head><body>",
                r#"<boundary name="first"><p>{{count}}</p></boundary>"#,
                r#"<boundary name="second"><p>done</p></boundary>"#,
                "</body></html>",
            ));
            let initial = state(r#"{"count":1}"#);
            let first = session
                .start(&initial)
                .expect("start should discover first boundary")
                .boundary
                .expect("first boundary should be returned");
            let resumed = session
                .resume(first.instance_id, &initial, BoundaryMode::Updatable)
                .expect("resume should commit updatable boundary");
            assert!(!resumed.done);
            assert!(resumed.boundary.is_none());

            let update = session
                .update(first.instance_id, &state(r#"{"count":2}"#))
                .expect("update should render");
            assert!(!update.is_empty());
            assert!(std::str::from_utf8(&update)
                .expect("update should be UTF-8")
                .contains(r#""count":2"#));

            let second = session
                .advance()
                .expect("advance should discover second boundary")
                .boundary
                .expect("second boundary should be returned");
            let resumed = session
                .resume(second.instance_id, &state("{}"), BoundaryMode::Final)
                .expect("second resume should commit boundary");
            assert!(!resumed.done);
            assert!(resumed.boundary.is_none());
            let done = session.advance().expect("final advance should complete");
            assert!(done.done);
        }

        #[test]
        fn streaming_advance_defers_and_resumes_out_of_order() {
            let mut session = session(concat!(
                "<html><head></head><body>",
                r#"<boundary name="first"><fallback>loading</fallback><p>first</p></boundary>"#,
                r#"<boundary name="second"><p>second</p></boundary>"#,
                "</body></html>",
            ));

            let before_start = session
                .advance()
                .expect_err("advance before start should fail");
            assert!(before_start
                .to_string()
                .contains("start must be called before this operation"));

            let start = session.start(&state("{}")).expect("start should succeed");
            let first = start.boundary.expect("first boundary should be returned");
            assert!(first.deferrable);
            let next = session.advance().expect("advance should defer first");
            assert!(std::str::from_utf8(&next.bytes)
                .unwrap()
                .contains(r#"<?start name="wb0">loading<?end>"#));
            let second = next.boundary.expect("second boundary");
            let at_end = session.advance().expect("advance should defer second");
            assert!(!at_end.done);
            assert!(at_end.boundary.is_none());
            assert_eq!(session.deferred_count(), 2);

            assert!(session
                .advance()
                .expect_err("advance with unresolved deferred boundaries should fail")
                .to_string()
                .contains("deferred boundary"));

            let p1 = session
                .resume_current(second.instance_id, BoundaryMode::Final)
                .expect("resume_current should commit second");
            assert!(std::str::from_utf8(&p1.bytes)
                .unwrap()
                .contains(r#"<template for="wb1"><p>second</p></template>"#));
            let p0 = session
                .resume(first.instance_id, &state("{}"), BoundaryMode::Final)
                .expect("resume should commit first");
            assert!(std::str::from_utf8(&p0.bytes)
                .unwrap()
                .contains(r#"<template for="wb0"><p>first</p></template>"#));
            assert!(session.advance().expect("advance should complete").done);
        }

        // Native smoke test for routed Light-DOM `<boundary defer>` streaming;
        // per-step byte-for-byte WASM-vs-Node parity is covered by `packages/webui/test/wasm-lazy.mjs`.
        #[test]
        fn streaming_routed_light_dom_shell_defers_and_resumes_out_of_order() {
            use webui_handler::{
                BoundaryInstanceId, Protocol as HandlerProtocol, SessionOptions,
                StreamingSession as HandlerStreamingSession, WebUIHandler,
            };
            use webui_parser::{ComponentRegistration, DomStrategy, HtmlParser, ParserOptions};
            use webui_protocol::{
                ComponentData, InitialStateStrategy, StateProjectionMode, WebUIProtocol,
            };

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

            let handler_proto = Arc::new(HandlerProtocol::from_bytes(&bytes).unwrap());
            let handler = Arc::new(WebUIHandler::new());
            let mut session = HandlerStreamingSession::new(
                Arc::clone(&handler),
                Arc::clone(&handler_proto),
                SessionOptions::new("index.html", "/"),
            )
            .unwrap();
            let s0 = session.start(&state(r#"{"appTitle":"Shell"}"#)).unwrap();
            assert!(s0.boundary.as_ref().unwrap().deferrable);
            let s1 = session.advance().unwrap();
            let s2 = session.advance().unwrap();
            let s3 = session.advance().unwrap();
            let sb = session
                .resume(
                    BoundaryInstanceId::from_raw(1),
                    &state(r#"{"label":"B"}"#),
                    BoundaryMode::Final,
                )
                .unwrap();
            let sc = session
                .resume(
                    BoundaryInstanceId::from_raw(2),
                    &state(r#"{"note":"C"}"#),
                    BoundaryMode::Final,
                )
                .unwrap();
            let sa = session
                .resume(
                    BoundaryInstanceId::from_raw(0),
                    &state(r#"{"label":"A"}"#),
                    BoundaryMode::Final,
                )
                .unwrap();
            let done = session.advance().unwrap();
            assert!(done.done);

            let combined = format!(
                "{}{}{}{}{}{}{}{}",
                std::str::from_utf8(&s0.bytes).unwrap(),
                std::str::from_utf8(&s1.bytes).unwrap(),
                std::str::from_utf8(&s2.bytes).unwrap(),
                std::str::from_utf8(&s3.bytes).unwrap(),
                std::str::from_utf8(&sb.bytes).unwrap(),
                std::str::from_utf8(&sc.bytes).unwrap(),
                std::str::from_utf8(&sa.bytes).unwrap(),
                std::str::from_utf8(&done.bytes).unwrap(),
            );
            assert!(combined.contains(r#""pendingDeferred":3"#), "{combined}");
            assert!(combined.contains(r#"<template for="wb1">"#), "{combined}");
            assert!(combined.contains(r#"<template for="wb2">"#), "{combined}");
            assert!(combined.contains(r#"<template for="wb0">"#), "{combined}");
            assert!(
                combined.contains(r#""enclosingSpanInstanceId":1"#),
                "{combined}"
            );
        }

        #[test]
        fn streaming_start_returns_done_for_boundary_free_document() {
            let mut session = session("<html><head></head><body><p>done</p></body></html>");

            let step = session
                .start(&state("{}"))
                .expect("boundary-free start should complete");
            assert!(step.done);
            assert!(step.boundary.is_none());
            assert!(std::str::from_utf8(&step.bytes)
                .expect("output should be UTF-8")
                .contains("<p>done</p>"));
        }
    }

    #[cfg(feature = "handler-shards")]
    #[test]
    fn from_shell_loads_renders_and_evicts_wup2_shards() {
        use std::collections::HashMap;
        use webui_protocol::shards::{
            encode_protocol_shard_deterministic, encode_protocol_shell_deterministic,
            lower_sharded_ir, sha256_hex, sha256_prefixed, PROTOCOL_SHARD_SCHEMA_VERSION,
            SHARD_FLAG_HAS_DIRECT_ROUTE, SHARD_FLAG_REACHES_ROUTE,
        };
        use webui_protocol::{
            FragmentList, ProtocolShard, ProtocolShardDescriptor, ProtocolShell, ShardEdgeKind,
            ShardFragmentInfo, WebUIFragment, WebUIFragmentRoute,
        };

        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><body>"),
                    WebUIFragment::route_from(WebUIFragmentRoute {
                        path: "/mail".to_string(),
                        fragment_id: "mail-page".to_string(),
                        ..Default::default()
                    }),
                    WebUIFragment::raw("</body></html>"),
                ],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "mail-page".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<main>"),
                    WebUIFragment::signal("title", false),
                    WebUIFragment::raw("</main>"),
                ],
                contains_boundary: false,
            },
        );
        let mut ir = WebUIProtocol::new(fragments);
        ir.build_id =
            "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string();

        let sorted_ids = vec!["index.html".to_string(), "mail-page".to_string()];
        let owners = vec![0u32, 1u32];
        let mut lowered = lower_sharded_ir(&ir, &sorted_ids, &owners, 1).expect("lower");
        let (mail_slots, mail_body) = lowered.shard_bodies.remove(0);
        let shard = ProtocolShard {
            build_id: ir.build_id.as_str().into(),
            shard_id: 1,
            name: "mail".into(),
            depends_on: Box::default(),
            global_slots: mail_slots.into_boxed_slice(),
            body: mail_body,
        };
        let shard_bytes = encode_protocol_shard_deterministic(&shard).expect("encode shard");
        let route_idx = lowered.route_idx_by_pos[&(0, 1)];
        let shell = ProtocolShell {
            schema_version: PROTOCOL_SHARD_SCHEMA_VERSION,
            catalog: lowered.catalog,
            entry_id: "index.html".to_string(),
            shell_global_slots: lowered.shell_global_slots,
            directory: vec![
                ShardFragmentInfo {
                    fragment_id: "index.html".to_string(),
                    owner_shard: 0,
                    local_slot: 0,
                    edge_words: vec![1, ShardEdgeKind::Route as u32, route_idx],
                    flags: SHARD_FLAG_REACHES_ROUTE | SHARD_FLAG_HAS_DIRECT_ROUTE,
                    fragment_count: 3,
                },
                ShardFragmentInfo {
                    fragment_id: "mail-page".to_string(),
                    owner_shard: 1,
                    local_slot: 0,
                    edge_words: Vec::new(),
                    flags: 0,
                    fragment_count: 3,
                },
            ],
            shards: vec![ProtocolShardDescriptor {
                shard_id: 1,
                name: "mail".to_string(),
                href: format!(
                    "protocol-shards/shard.mail.{}.bin",
                    sha256_hex(&shard_bytes)
                ),
                content_hash: sha256_prefixed(&shard_bytes),
                byte_length: u32::try_from(shard_bytes.len()).expect("len"),
                depends_on: Vec::new(),
                record_count: 1,
            }],
            boundaries: Vec::new(),
            has_virtual_repeats: false,
            misplaced_streaming_root_openings: false,
            message_masks: lowered.message_masks,
        };
        let shell_bytes = encode_protocol_shell_deterministic(&shell).expect("encode shell");

        let protocol = Protocol::from_shell(shell_bytes, Some("webui".to_string()))
            .expect("from_shell succeeds");
        assert!(protocol.is_sharded());
        assert_eq!(protocol.build_id(), ir.build_id);
        assert!(protocol.loaded_shards().is_empty());

        let mut route = protocol
            .prepare_shard_route("index.html", "/mail", Some("buffered".to_string()))
            .expect("prepare route");
        assert!(!route.is_ready());
        assert_eq!(route.required_shard_ids(), vec![1]);
        assert_eq!(route.missing_shard_ids(), vec![1]);

        protocol
            .load_shard(1, shard_bytes)
            .expect("load_shard succeeds");
        assert_eq!(protocol.loaded_shards(), vec![1]);
        assert!(route.refresh().expect("refresh succeeds"));
        assert!(route.is_ready());

        let rendered = route
            .render(r#"{"title":"Inbox"}"#, None)
            .expect("sharded render succeeds");
        assert!(rendered.contains("<main>Inbox</main>"), "{rendered}");
        drop(route);

        protocol.set_max_loaded_shards(Some(1));
        assert!(protocol.evict_shard(1));
        assert!(!protocol.evict_shard(1));
        assert!(protocol.loaded_shards().is_empty());
    }
}
