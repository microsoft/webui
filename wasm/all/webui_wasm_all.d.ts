/* tslint:disable */
/* eslint-disable */

/**
 * Prepared route handle pinning required shards with a numeric hot-path API.
 */
export class PreparedShardRoute {
    private constructor();
    free(): void;
    [Symbol.dispose](): void;
    /**
     * Whether every required shard is resident and ready to render.
     */
    isReady(): boolean;
    /**
     * Non-shell shard IDs not yet resident when this route was prepared/refreshed.
     */
    missingShardIds(): Uint32Array;
    /**
     * Re-check residency after calling `protocol.loadShard(...)`, without rematching.
     */
    refresh(): boolean;
    /**
     * Render a full document or fragment using the pinned resident view.
     *
     * Optionally accepts `{ nonce?, headInject?, bodyInject?, inventory?, styleInventory? }`.
     */
    render(state_json: string, options?: object | null): string;
    /**
     * Render a partial-navigation JSON response using the pinned resident view.
     */
    renderPartial(state_json: string, style_inventory: string): string;
    /**
     * Required non-shell shard IDs in topological dependency order.
     */
    requiredShardIds(): Uint32Array;
    /**
     * Open a progressive `StreamingSession` pinned to this route's immutable view.
     */
    streamResponse(options?: object | null): StreamingSession;
}

/**
 * A decoded protocol with reusable indices for repeated WASM renders.
 */
export class Protocol {
    free(): void;
    [Symbol.dispose](): void;
    /**
     * Opaque content build identity (`"sha256:..."`).
     */
    buildId(): string;
    /**
     * Evict a resident non-shell shard, returning `true` if previously loaded.
     */
    evictShard(shard_id: number): boolean;
    /**
     * Decode a route-split shell envelope (`shell.<64-hex>.bin`).
     *
     * Takes an owned `Vec<u8>` so the JS->WASM copy buffer is dropped
     * immediately after `WUP2` decode and before index construction.
     */
    static fromShell(shell_bytes: Uint8Array, plugin?: string | null): Protocol;
    /**
     * Whether this protocol was loaded from a route-split shell envelope.
     */
    isSharded(): boolean;
    /**
     * Verify SHA-256 + directory integrity and load one shard binary (`idempotent`).
     *
     * Takes an owned `Vec<u8>` so the copy buffer is freed immediately on return.
     */
    loadShard(shard_id: number, shard_bytes: Uint8Array): void;
    /**
     * Return currently resident non-shell shard IDs as a compact `Uint32Array`.
     */
    loadedShards(): Uint32Array;
    /**
     * Decode `WUP2` binary protocol bytes once for repeated rendering.
     *
     * Takes ownership of the copied wire buffer so it is freed back to the
     * WASM allocator immediately after `WUP2` decoding, before runtime
     * indices are allocated.
     */
    constructor(protocol_bytes: Uint8Array, plugin?: string | null);
    /**
     * Prepare a route in one call: matches the route, atomically reserves its
     * required shard set, and returns a reusable `PreparedShardRoute` handle.
     */
    prepareShardRoute(entry: string, request_path: string, mode?: string | null): PreparedShardRoute;
    /**
     * Render from an existing JSON string.
     */
    render(state_json: string, options?: object | null): string;
    /**
     * Produce a complete partial-navigation response.
     */
    renderPartial(state_json: string, entry_id: string, request_path: string, inventory_hex: string): string;
    /**
     * Stream from an existing JSON string in bounded chunks.
     */
    renderStream(state_json: string, on_chunk: Function, options?: object | null): void;
    /**
     * Configure an optional automatic LRU cap on resident non-shell shards.
     */
    setMaxLoadedShards(cap?: number | null): void;
    /**
     * Open a host-driven progressive response for a streaming entry.
     *
     * Unlike `renderStream`, which pushes every chunk through one callback
     * during a single synchronous call, the returned session hands each chunk
     * back so the host owns the socket, the write order, and backpressure.
     */
    streamResponse(entry: string, request_path: string, options?: object | null): StreamingSession;
    /**
     * Return CSS token names in build order.
     */
    tokens(): string[];
    /**
     * Prepare the contents of `server.json` once and return a new `Protocol`
     * view. The original view is unchanged. Both share the decoded protocol,
     * handler and shard residency. Free each view independently with `free()`.
     */
    withLocalePack(server_json: string): Protocol;
}

/**
 * A progressive HTML response driven one semantic step at a time from JavaScript.
 *
 * `start()`, `resume()`, and `advance()` return
 * `{ bytes, done, boundary? }`, where `bytes` is a `Uint8Array` and a boundary is
 * `{ instanceId, declarationId, owner, name, key }`. Boundary keys retain
 * their authored JSON type: strings are JavaScript strings and finite numbers
 * are JavaScript numbers.
 *
 * ```js
 * const session = protocol.streamResponse('index.html', '/');
 * let step = session.start(JSON.stringify(shellState));
 * controller.enqueue(step.bytes);
 * while (!step.done) {
 *   const { instanceId, name, key } = step.boundary;
 *   const state = await loadBoundary(name, key);
 *   step = session.resume(instanceId, JSON.stringify(state), 'updatable');
 *   controller.enqueue(step.bytes);
 *   step = session.advance();
 *   controller.enqueue(step.bytes);
 * }
 * ```
 */
export class StreamingSession {
    private constructor();
    free(): void;
    [Symbol.dispose](): void;
    /**
     * Advance past a committed boundary, defer a pending boundary out of order,
     * or emit the terminal record once all deferred boundaries have resumed.
     */
    advance(): object;
    /**
     * Number of deferred boundary occurrences still awaiting `resume()` / `resumeCurrent()`.
     */
    deferredCount(): number;
    /**
     * Commit the pending occurrence through its checkpoint, then stop.
     *
     * `mode` is `"final"` (default) or `"updatable"`. Only updatable
     * boundaries accept later `update()` calls.
     */
    resume(instance_id: number, state_json: string, mode?: string | null): object;
    /**
     * Commit the pending or deferred occurrence against the retained state snapshot.
     */
    resumeCurrent(instance_id: number, mode?: string | null): object;
    /**
     * Render until the first runtime boundary occurrence or terminal.
     */
    start(state_json: string): object;
    /**
     * Push a projected state patch to a committed updatable boundary.
     */
    update(instance_id: number, patch_json: string): Uint8Array;
}

/**
 * Build protocol bytes, lazy-region template packs, and `lazy.webui.js`.
 *
 * `options` is an optional object with `projectionManifests`, `dom`
 * (`"shadow"` or `"light"`), `assetBase` (a public URL or path ending in `/`
 * that maps to the output directory; requests override it with
 * `$webui.assetBase`), `componentModules` (module specifiers keyed by custom
 * element tag), and `modulesOut` (the virtual directory that will receive
 * `lazy.webui.js`; relative specifiers start there, at the file map root by
 * default).
 *
 * Returns `{ protocol, lazyPackFiles, lazyScriptsModule?, i18nManifest?, warnings }`.
 * `i18nManifest` describes server slots only: the WASM compiler does not emit
 * the ahead-of-time browser module graph.
 * `protocol` is a `Uint8Array`. Each `lazyPackFiles` item has `fileName`,
 * `content`, `path`, `region`, `owner`, `trigger`, `hash`, `bytes`,
 * `scripts`, `stylesheets`, `sharedPacks`, and `moduleChunks`; publish its
 * content at `path` in the output directory. WASM builds inline component CSS,
 * so `stylesheets` is always empty, and they do not measure brotli sizes.
 * `lazyScriptsModule` is `{ fileName, content, declaration: { fileName, content }, sidecars: [{ fileName, content }] }`
 * when the build has lazy regions; write `fileName`, `declaration`, and each
 * entry in `sidecars` into `modulesOut` before bundling or serving.
 */
export function buildApp(files: any, entry: string, options?: any | null): any;

/**
 * Build WUP2 protocol bytes from virtual files without rendering.
 *
 * `dom` accepts `"shadow"` (default) or `"light"` for unwrapped components;
 * authored open Shadow roots remain Shadow in either mode.
 *
 * Returns the compiled WebUI protocol as WUP2 bytes. Templates with
 * lazy regions or localized messages require additional artifacts; use
 * `buildApp` from the combined WASM build instead.
 */
export function build_protocol(files: any, entry: string, projection_manifests?: any | null, dom?: string | null, minify?: boolean | null): Uint8Array;

export type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

export interface InitOutput {
    readonly memory: WebAssembly.Memory;
    readonly __wbg_preparedshardroute_free: (a: number, b: number) => void;
    readonly __wbg_protocol_free: (a: number, b: number) => void;
    readonly __wbg_streamingsession_free: (a: number, b: number) => void;
    readonly buildApp: (a: number, b: number, c: number, d: number, e: number) => void;
    readonly build_protocol: (a: number, b: number, c: number, d: number, e: number, f: number, g: number, h: number) => void;
    readonly preparedshardroute_isReady: (a: number) => number;
    readonly preparedshardroute_missingShardIds: (a: number, b: number) => void;
    readonly preparedshardroute_refresh: (a: number, b: number) => void;
    readonly preparedshardroute_render: (a: number, b: number, c: number, d: number, e: number) => void;
    readonly preparedshardroute_renderPartial: (a: number, b: number, c: number, d: number, e: number, f: number) => void;
    readonly preparedshardroute_requiredShardIds: (a: number, b: number) => void;
    readonly preparedshardroute_streamResponse: (a: number, b: number, c: number) => void;
    readonly protocol_buildId: (a: number, b: number) => void;
    readonly protocol_evictShard: (a: number, b: number) => number;
    readonly protocol_fromShell: (a: number, b: number, c: number, d: number, e: number) => void;
    readonly protocol_isSharded: (a: number) => number;
    readonly protocol_loadShard: (a: number, b: number, c: number, d: number, e: number) => void;
    readonly protocol_loadedShards: (a: number, b: number) => void;
    readonly protocol_new: (a: number, b: number, c: number, d: number, e: number) => void;
    readonly protocol_prepareShardRoute: (a: number, b: number, c: number, d: number, e: number, f: number, g: number, h: number) => void;
    readonly protocol_render: (a: number, b: number, c: number, d: number, e: number) => void;
    readonly protocol_renderPartial: (a: number, b: number, c: number, d: number, e: number, f: number, g: number, h: number, i: number, j: number) => void;
    readonly protocol_renderStream: (a: number, b: number, c: number, d: number, e: number, f: number) => void;
    readonly protocol_setMaxLoadedShards: (a: number, b: number) => void;
    readonly protocol_streamResponse: (a: number, b: number, c: number, d: number, e: number, f: number, g: number) => void;
    readonly protocol_tokens: (a: number, b: number) => void;
    readonly protocol_withLocalePack: (a: number, b: number, c: number, d: number) => void;
    readonly streamingsession_advance: (a: number, b: number) => void;
    readonly streamingsession_deferredCount: (a: number) => number;
    readonly streamingsession_resume: (a: number, b: number, c: number, d: number, e: number, f: number, g: number) => void;
    readonly streamingsession_resumeCurrent: (a: number, b: number, c: number, d: number, e: number) => void;
    readonly streamingsession_start: (a: number, b: number, c: number, d: number) => void;
    readonly streamingsession_update: (a: number, b: number, c: number, d: number, e: number) => void;
    readonly __wbindgen_export: (a: number, b: number) => number;
    readonly __wbindgen_export2: (a: number, b: number, c: number, d: number) => number;
    readonly __wbindgen_export3: (a: number) => void;
    readonly __wbindgen_add_to_stack_pointer: (a: number) => number;
    readonly __wbindgen_export4: (a: number, b: number, c: number) => void;
}

export type SyncInitInput = BufferSource | WebAssembly.Module;

/**
 * Instantiates the given `module`, which can either be bytes or
 * a precompiled `WebAssembly.Module`.
 *
 * @param {{ module: SyncInitInput }} module - Passing `SyncInitInput` directly is deprecated.
 *
 * @returns {InitOutput}
 */
export function initSync(module: { module: SyncInitInput } | SyncInitInput): InitOutput;

/**
 * If `module_or_path` is {RequestInfo} or {URL}, makes a request and
 * for everything else, calls `WebAssembly.instantiate` directly.
 *
 * @param {{ module_or_path: InitInput | Promise<InitInput> }} module_or_path - Passing `InitInput` directly is deprecated.
 *
 * @returns {Promise<InitOutput>}
 */
export default function __wbg_init (module_or_path?: { module_or_path: InitInput | Promise<InitInput> } | InitInput | Promise<InitInput>): Promise<InitOutput>;
