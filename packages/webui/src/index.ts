// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { types } from "node:util";
import { addonInstallHelp, loadBinding } from "./binding.js";
import type { I18nLocalePack } from "./build.js";

// ── Types ────────────────────────────────────────────────────────────

/** Options for rendering a protocol. */
export interface RenderOptions {
  /** Immutable server translations, supplied instead of `state.$webui.i18n`. */
  localePack?: PreparedLocalePack;
  /** Fragment ID to start rendering from (default: "index.html"). */
  entry?: string;
  /** URL path to match routes against (default: "/"). */
  requestPath?: string;
  /** CSP nonce applied to generated scripts, styles, and preload hints. */
  nonce?: string;
  /** Trusted HTML emitted immediately before `</head>`. */
  headInject?: string;
  /** Trusted HTML emitted immediately before `</body>`. */
  bodyInject?: string;
  /** Client template inventory (`"<buildId>:<hex>"` or raw `"<hex>"`) omitted from `#webui-data`. */
  inventory?: string;
  /** Client style-resource inventory (`"<buildId>:<hex>"` or raw `"<hex>"`). */
  styleInventory?: string;
}

/** Options fixed for the lifetime of a loaded protocol. */
export interface ProtocolOptions {
  /** Handler plugin name. */
  plugin?: string;
}

/**
 * Whether a committed boundary may receive later state updates.
 *
 * `final` releases every boundary-local reference once the island hydrates.
 * `updatable` retains the roots and projection so `update()` can patch them,
 * so use it only for boundaries you actually intend to patch.
 */
export type BoundaryMode = "final" | "updatable";

export type ComponentStyleResource = (
  | { kind: "link"; href: string }
  | { kind: "style"; css: string }
  | { kind: "module"; specifier: string; css: string }
) & {
  /** Component resource IDs whose rules this bundled resource covers. */
  members?: string[];
};

export interface ComponentStyles {
  version: 1;
  strategy: "link" | "style" | "module";
  resources: Record<string, ComponentStyleResource>;
  closures: Record<string, string[]>;
}

/** A runtime-discovered boundary occurrence waiting to be resumed or deferred. */
export interface BoundaryDescriptor {
  /** Gapless response-local occurrence ID passed to `resume()`, `resumeCurrent()`, and `update()`. */
  instanceId: number;
  /** Stable build-local ID for the authored boundary declaration. */
  declarationId: number;
  /** Entry or component template that owns the declaration. */
  owner: string;
  /** Free-form authored boundary name. */
  name: string;
  /** Evaluated boundary key, preserving its authored JSON type. */
  key?: string | number;
  /** True when this occurrence sits in Document Light DOM and can be deferred out of order via `advance()`. */
  deferrable: boolean;
}

/** Bytes and continuation state produced by a streaming session step. */
export interface StreamStep {
  /** Complete bytes produced by this semantic step. */
  bytes: Buffer;
  /** Whether the document tail and terminal record have been emitted. */
  done: boolean;
  /** Runtime occurrence waiting for `resume()`, present only at a boundary. */
  boundary?: BoundaryDescriptor;
}

/** Per-response settings for a host-driven streaming session. */
export interface StreamOptions {
  /** Immutable server translations pinned through the final boundary. */
  localePack?: PreparedLocalePack;
  /** Fragment ID to start rendering from (default: "index.html"). */
  entry?: string;
  /** URL path to match routes against (default: "/"). */
  requestPath?: string;
  /** CSP nonce applied to generated inline `<script>` tags. */
  nonce?: string;
  /** HTML injected at the structural `head_end` boundary. */
  headInject?: string;
  /** HTML injected at the structural `body_end` boundary. */
  bodyInject?: string;
  /** Client template inventory (`"<buildId>:<hex>"` or raw `"<hex>"`) omitted from checkpoints. */
  inventory?: string;
  /** Client style-resource inventory (`"<buildId>:<hex>"` or raw `"<hex>"`). */
  styleInventory?: string;
}

/** Complete JSON partial response from the server for client-side navigation. */
export interface PartialResponse {
  buildId?: string;
  styleInventory?: string;
  /** Application state for the matched route. */
  state: Record<string, unknown>;
  /** Scriptless `th: 1` static host component tags present in the matched route. */
  staticHosts?: string[];
  /** Versioned component style definitions and ordered closures. */
  componentStyles: ComponentStyles;
  /** The request path. */
  path: string;
  /** Matched route chain — one entry per nesting level. */
  chain: Array<{
    component: string;
    path: string;
    params?: Record<string, string>;
    exact?: boolean;
  }>;
}

// ── Internal: native addon loading ───────────────────────────────────

interface NativeAddon {
  Protocol?: (new (protocol: Buffer, plugin?: string) => NativeProtocol) & {
    fromShell?(shellData: Buffer, plugin?: string): NativeProtocol;
  };
  PreparedState?: abstract new (...args: never[]) => PreparedState;
  inspect(protocolData: Buffer): string;
}

type NativeStateJson = string | Uint8Array;

interface NativeRenderExtraOptions {
  localePack?: PreparedLocalePack;
  requestPath?: string;
  nonce?: string;
  headInject?: string;
  bodyInject?: string;
  inventory?: string;
  styleInventory?: string;
}

interface NativeProtocol {
  render(
    stateJson: NativeStateJson,
    entry: string,
    requestPath: string,
    options?: NativeRenderExtraOptions,
  ): Buffer;
  prepareState(stateJson: NativeStateJson): PreparedState;
  prepareLocalePack(serverJson: NativeStateJson): PreparedLocalePack;
  prepareLocalePackAsync(serverJson: NativeStateJson): Promise<PreparedLocalePack>;
  renderPrepared(
    state: PreparedState,
    entry: string,
    requestPath: string,
    options?: NativeRenderExtraOptions,
  ): Buffer;
  renderPreparedWithPatch(
    state: PreparedState,
    patchJson: NativeStateJson,
    entry: string,
    requestPath: string,
  ): Buffer;
  renderPreparedWithPatchExt(
    state: PreparedState,
    patchJson: NativeStateJson,
    entry: string,
    options: NativeRenderExtraOptions,
  ): Buffer;
  renderStream(
    stateJson: NativeStateJson,
    entry: string,
    requestPath: string,
    onChunk: (html: string) => void,
  ): void;
  renderStreamExt(
    stateJson: NativeStateJson,
    entry: string,
    onChunk: (html: string) => void,
    options: NativeRenderExtraOptions,
  ): void;
  renderStreaming(
    stateJson: NativeStateJson,
    entry: string,
    onChunk: (chunk: Buffer) => void,
    options?: NativeRenderExtraOptions,
  ): void;
  streamResponse(
    entry: string,
    requestPath: string,
    options?: NativeRenderExtraOptions,
  ): NativeStreamingSession;
  renderPartial(
    stateJson: NativeStateJson,
    entryId: string,
    requestPath: string,
    inventoryHex: string,
  ): string;
  renderPartialWithLocale(
    stateJson: NativeStateJson,
    entryId: string,
    requestPath: string,
    options: NativeRenderExtraOptions,
  ): string;
  tokens(): string[];
  isSharded?(): boolean;
  buildId?(): string;
  loadShard?(shardId: number, shardData: Buffer): void;
  evictShard?(shardId: number): boolean;
  loadedShards?(): number[];
  setMaxLoadedShards?(cap?: number | null): void;
  prepareShardRoute?(
    entry: string,
    requestPath: string,
    mode?: "buffered" | "streaming",
  ): NativePreparedShardRoute;
}

interface NativePreparedShardRoute {
  requiredShardIds(): number[];
  missingShardIds(): number[];
  isReady(): boolean;
  refresh(): boolean;
  render(stateJson: NativeStateJson, options?: NativeRenderExtraOptions): Buffer;
  renderPartial(stateJson: NativeStateJson, styleInventory: string, localePack?: PreparedLocalePack): string;
  release?(): void;
  free?(): void;
}

declare const preparedStateBrand: unique symbol;

/**
 * An immutable, process-local native state snapshot.
 *
 * The snapshot retains its parsed native state until this handle is garbage
 * collected. Create snapshots only for state that will be rendered repeatedly.
 */
export interface PreparedState {
  readonly [preparedStateBrand]: never;
}

declare const preparedLocalePackBrand: unique symbol;

/** Immutable native server translations returned by {@link Protocol.prepareLocalePack}. */
export interface PreparedLocalePack {
  readonly [preparedLocalePackBrand]: never;
}

type NativeStreamingState = PreparedState | NativeStateJson;

interface NativeStreamingSession {
  start(stateJson: NativeStreamingState): NativeStreamStep;
  resume(
    instanceId: number,
    stateJson: NativeStreamingState,
    mode?: BoundaryMode,
  ): NativeStreamStep;
  resumeCurrent(instanceId: number, mode?: BoundaryMode): NativeStreamStep;
  advance(): NativeStreamStep;
  deferredCount(): number;
  update(instanceId: number, patchJson: NativeStateJson): Buffer;
}

interface NativeBoundaryDescriptor {
  instanceId: number;
  declarationId: number;
  owner: string;
  name: string;
  key?: string | number | null;
  deferrable: boolean;
}

interface NativeStreamStep {
  bytes: Buffer;
  done: boolean;
  boundary?: NativeBoundaryDescriptor | null;
}

function loadAddon(): NativeAddon {
  return loadBinding<NativeAddon>();
}

// ── Runtime protocol API ─────────────────────────────────────────────

function encodeStateInput(state: object | string | Uint8Array): NativeStateJson {
  if (typeof state === "string") {
    return state;
  }
  if (types.isUint8Array(state)) {
    // Snapshot SharedArrayBuffer-backed views into unshared storage so the
    // native addon never forms a Rust byte slice over shared memory.
    if (types.isSharedArrayBuffer(state.buffer)) {
      return Uint8Array.prototype.slice.call(state);
    }
    return state;
  }
  return JSON.stringify(state);
}

const preparedStates = new WeakSet<object>();

function isPreparedState(state: unknown): state is PreparedState {
  if (typeof state !== "object" || state === null) {
    return false;
  }
  if (preparedStates.has(state)) {
    return true;
  }
  const NativePreparedState = loadAddon().PreparedState;
  return (
    typeof NativePreparedState === "function" &&
    state instanceof NativePreparedState
  );
}

function encodeStreamingStateInput(
  state: PreparedState | object | string | Uint8Array,
): NativeStreamingState {
  if (isPreparedState(state)) {
    return state;
  }
  if (types.isExternal(state)) {
    throw new TypeError(
      "Expected a PreparedState, JSON string, Uint8Array, or plain object; received a foreign external value",
    );
  }
  return encodeStateInput(state);
}

function extractExtraRenderOptions(
  options?: RenderOptions,
): NativeRenderExtraOptions | undefined {
  if (!options) return undefined;
  const { nonce, headInject, bodyInject, inventory, styleInventory, localePack } = options;
  if (
    nonce === undefined &&
    headInject === undefined &&
    bodyInject === undefined &&
    inventory === undefined &&
    styleInventory === undefined &&
    localePack === undefined
  ) {
    return undefined;
  }
  return { nonce, headInject, bodyInject, inventory, styleInventory, localePack };
}

const NATIVE_WRAP = Symbol("webui.nativeProtocol");

/**
 * A decoded protocol with reusable indices for all runtime operations.
 *
 * Create one instance when the server loads `protocol.bin` and share it
 * across requests. Construction decodes and indexes the protocol once.
 */
export class Protocol {
  readonly #native: NativeProtocol;

  constructor(protocolData: Buffer, options?: ProtocolOptions) {
    if (
      typeof protocolData === "object" &&
      protocolData !== null &&
      NATIVE_WRAP in (protocolData as unknown as Record<symbol, unknown>)
    ) {
      this.#native = (protocolData as unknown as Record<symbol, NativeProtocol>)[NATIVE_WRAP];
      return;
    }
    const NativeProtocol = loadAddon().Protocol;
    if (!NativeProtocol) {
      throw new Error(
        `[webui] Native addon is incompatible: Protocol is required. ${addonInstallHelp()}`,
      );
    }
    this.#native = new NativeProtocol(protocolData, options?.plugin);
  }

  /** Render a complete HTML response as a UTF-8 Node.js buffer. */
  render(state: object | string | Uint8Array, options?: RenderOptions): Buffer {
    const extra = extractExtraRenderOptions(options);
    return extra
      ? this.#native.render(
          encodeStateInput(state),
          options?.entry ?? "index.html",
          options?.requestPath ?? "/",
          extra,
        )
      : this.#native.render(
          encodeStateInput(state),
          options?.entry ?? "index.html",
          options?.requestPath ?? "/",
        );
  }

  /**
   * Parse state once for repeated rendering.
   *
   * The returned snapshot is immutable and does not observe later mutations to
   * the source object. Prepare a new snapshot when request state changes.
   */
  prepareState(state: object | string | Uint8Array): PreparedState {
    const prepared = this.#native.prepareState(encodeStateInput(state));
    preparedStates.add(prepared);
    return prepared;
  }

  /**
   * Prepare compiled `server.json` once per build, release, locale and wording
   * variant. The native handle does not retain or observe the JS input.
   */
  prepareLocalePack(server: I18nLocalePack | string | Uint8Array): PreparedLocalePack {
    if (typeof this.#native.prepareLocalePack !== "function") {
      throw new Error(`[webui] Native addon does not support prepareLocalePack(). ${addonInstallHelp()}`);
    }
    return this.#native.prepareLocalePack(encodeStateInput(server));
  }

  /** Snapshot compiled JSON and prepare it off the event loop on a cache miss. */
  async prepareLocalePackAsync(serverJson: string | Uint8Array): Promise<PreparedLocalePack> {
    if (typeof this.#native.prepareLocalePackAsync !== "function") {
      throw new Error(`[webui] Native addon does not support prepareLocalePackAsync(). ${addonInstallHelp()}`);
    }
    return this.#native.prepareLocalePackAsync(encodeStateInput(serverJson));
  }

  /** Render a prepared state snapshot without serializing or parsing it again. */
  renderPrepared(state: PreparedState, options?: RenderOptions): Buffer {
    const extra = extractExtraRenderOptions(options);
    return extra
      ? this.#native.renderPrepared(
          state,
          options?.entry ?? "index.html",
          options?.requestPath ?? "/",
          extra,
        )
      : this.#native.renderPrepared(
          state,
          options?.entry ?? "index.html",
          options?.requestPath ?? "/",
        );
  }

  /**
   * Render a prepared state snapshot overlaid with a small per-request top-level
   * patch object without re-serializing or re-parsing the base snapshot.
   *
   * Keys in `patch` override matching top-level keys in `state` and new keys
   * are merged deterministically; the base `PreparedState` remains immutable.
   */
  renderPreparedWithPatch(
    state: PreparedState,
    patch: object | string | Uint8Array,
    options?: RenderOptions,
  ): Buffer {
    const extra = extractExtraRenderOptions(options);
    return extra
      ? this.#native.renderPreparedWithPatchExt(
          state,
          encodeStateInput(patch),
          options?.entry ?? "index.html",
          options?.requestPath !== undefined ? { ...extra, requestPath: options.requestPath } : extra,
        )
      : this.#native.renderPreparedWithPatch(
          state,
          encodeStateInput(patch),
          options?.entry ?? "index.html",
          options?.requestPath ?? "/",
        );
  }

  /** Stream a complete HTML response in chunks around 16 KiB. */
  renderStream(
    state: object | string | Uint8Array,
    onChunk: (html: string) => void,
    options?: RenderOptions,
  ): void {
    const extra = extractExtraRenderOptions(options);
    if (extra) {
      this.#native.renderStreamExt(
        encodeStateInput(state),
        options?.entry ?? "index.html",
        onChunk,
        options?.requestPath !== undefined ? { ...extra, requestPath: options.requestPath } : extra,
      );
    } else {
      this.#native.renderStream(
        encodeStateInput(state),
        options?.entry ?? "index.html",
        options?.requestPath ?? "/",
        onChunk,
      );
    }
  }

  /** Produce a complete JSON partial-navigation response. */
  renderPartial(
    state: object | string | Uint8Array,
    entryId: string,
    requestPath: string,
    inventoryHex: string,
    localePack?: PreparedLocalePack,
  ): string {
    if (localePack !== undefined) {
      return this.#native.renderPartialWithLocale(
        encodeStateInput(state),
        entryId,
        requestPath,
        { localePack, styleInventory: inventoryHex },
      );
    }
    return this.#native.renderPartial(
      encodeStateInput(state),
      entryId,
      requestPath,
      inventoryHex,
    );
  }

  /** Return CSS token names in build order. */
  tokens(): string[] {
    return this.#native.tokens();
  }

  /** Load a route-split protocol shell envelope (`shell.<64-hex>.bin`). */
  static fromShell(shellData: Buffer, options?: ProtocolOptions): Protocol {
    const addon = loadAddon();
    const Ctor = addon.Protocol;
    if (!Ctor || typeof Ctor.fromShell !== "function") {
      throw new Error(
        `[webui] Native addon is incompatible: Protocol.fromShell() is required. ${addonInstallHelp()}`,
      );
    }
    const native = Ctor.fromShell(shellData, options?.plugin);
    return new Protocol({ [NATIVE_WRAP]: native } as unknown as Buffer);
  }

  /** Whether this protocol was loaded from a route-split shell envelope. */
  isSharded(): boolean {
    return this.#native.isSharded?.() ?? false;
  }

  /** Opaque build identity (`"sha256:..."`). */
  buildId(): string {
    return this.#native.buildId?.() ?? "";
  }

  /** Verify SHA-256 + directory integrity and load one shard binary (idempotent). */
  loadShard(shardId: number, shardData: Buffer): void {
    if (typeof this.#native.loadShard !== "function") {
      throw new Error(`[webui] Native addon does not support loadShard(). ${addonInstallHelp()}`);
    }
    this.#native.loadShard(shardId, shardData);
  }

  /** Evict a resident non-shell shard, returning `true` if previously loaded. */
  evictShard(shardId: number): boolean {
    return this.#native.evictShard?.(shardId) ?? false;
  }

  /** Currently resident non-shell shard IDs. */
  loadedShards(): number[] {
    return this.#native.loadedShards?.() ?? [];
  }

  /** Configure an optional automatic LRU residency cap on non-shell shards. */
  setMaxLoadedShards(cap?: number | null): void {
    this.#native.setMaxLoadedShards?.(cap ?? null);
  }

  /** Prepare a route in one call, reserving its required shard set atomically. */
  prepareShardRoute(
    entry: string,
    requestPath: string,
    mode: "buffered" | "streaming" = "buffered",
  ): PreparedShardRoute {
    if (typeof this.#native.prepareShardRoute !== "function") {
      throw new Error(
        `[webui] Native addon does not support prepareShardRoute(). ${addonInstallHelp()}`,
      );
    }
    return new PreparedShardRoute(this.#native.prepareShardRoute(entry, requestPath, mode));
  }

  /**
   * Render a progressive streaming HTML response in one synchronous call,
   * committing every `<boundary>` inline as `"final"` without cloning state and
   * invoking `onChunk` with UTF-8 `Buffer` chunks at boundary flushes.
   */
  renderStreaming(
    state: object | string | Uint8Array,
    onChunk: (chunk: Buffer) => void,
    options?: StreamOptions,
  ): void {
    const extra = extractExtraRenderOptions(options);
    const nativeOptions =
      extra !== undefined || options?.requestPath !== undefined
        ? { ...extra, requestPath: options?.requestPath }
        : undefined;
    this.#native.renderStreaming(
      encodeStateInput(state),
      options?.entry ?? "index.html",
      onChunk,
      nativeOptions,
    );
  }

  /**
   * Open a host-driven progressive response.
   *
   * Unlike {@link renderStream}, which pushes every chunk during one
   * synchronous call, the returned session hands each chunk back so this
   * server owns the socket, the write order, and backpressure.
   */
  streamResponse(options?: StreamOptions): StreamingSession {
    return new StreamingSession(
      this.#native.streamResponse(
        options?.entry ?? "index.html",
        options?.requestPath ?? "/",
        {
          nonce: options?.nonce,
          headInject: options?.headInject,
          bodyInject: options?.bodyInject,
          inventory: options?.inventory,
          styleInventory: options?.styleInventory,
          localePack: options?.localePack,
        },
      ),
    );
  }
}

/** Prepared, reservation-holding shard route handle returned by {@link Protocol.prepareShardRoute}. */
export class PreparedShardRoute {
  readonly #native: NativePreparedShardRoute;

  /** @internal Created by {@link Protocol.prepareShardRoute}. */
  constructor(native: NativePreparedShardRoute) {
    this.#native = native;
  }

  /** Required non-shell shard IDs in topological dependency order. */
  requiredShardIds(): number[] {
    return this.#native.requiredShardIds();
  }

  /** Non-shell shard IDs not yet resident when prepared/refreshed. */
  missingShardIds(): number[] {
    return this.#native.missingShardIds();
  }

  /** Whether every required shard is resident and ready to render. */
  isReady(): boolean {
    return this.#native.isReady();
  }

  /** Re-check residency after calling {@link Protocol.loadShard}, without rematching. */
  refresh(): boolean {
    return this.#native.refresh();
  }

  /** Render full HTML as a UTF-8 Node.js Buffer using the pinned view. */
  render(state: object | string | Uint8Array, options?: RenderOptions): Buffer {
    return this.#native.render(encodeStateInput(state), extractExtraRenderOptions(options));
  }

  /** Produce a partial-navigation JSON response using the pinned view. */
  renderPartial(state: object | string | Uint8Array, styleInventory = "", localePack?: PreparedLocalePack): string {
    return this.#native.renderPartial(encodeStateInput(state), styleInventory, localePack);
  }

  /** Deterministically release this route's shard reservations. */
  release(): void {
    this.#native.release?.();
  }

  /** Alias for {@link release} matching the WASM `PreparedShardRoute.free()` API. */
  free(): void {
    this.#native.free?.();
  }

  /** Release shard reservations automatically when used with `using`. */
  [Symbol.dispose](): void {
    this.release();
  }
}

/**
 * A progressive HTML response written one chunk at a time.
 *
 * Every method returns the bytes it produced instead of writing them, so the
 * caller decides when they reach the socket and can await `drain` between
 * chunks. The session holds no transport and never blocks on one.
 *
 * `start()` discovers the first runtime occurrence. Each `resume()` commits
 * only the pending occurrence. An optional `update()` may follow for an
 * `updatable` occurrence, then `advance()` discovers the next occurrence or
 * returns the document tail and terminal record.
 *
 * ```js
 * const session = protocol.streamResponse({ requestPath: req.url });
 * let step = session.start(shellState);
 * res.write(step.bytes);
 *
 * while (!step.done) {
 *   const boundary = step.boundary;
 *   const state = await loadBoundary(boundary.owner, boundary.name, boundary.key);
 *   step = session.resume(boundary.instanceId, state);
 *   res.write(step.bytes);
 *   step = session.advance();
 *   res.write(step.bytes);
 * }
 * res.end();
 * ```
 */
export class StreamingSession {
  readonly #native: NativeStreamingSession;

  /** @internal Created by {@link Protocol.streamResponse}. */
  constructor(native: NativeStreamingSession) {
    this.#native = native;
  }

  /** Render until the first runtime boundary occurrence or terminal. */
  start(state: PreparedState | object | string | Uint8Array): StreamStep {
    return toStreamStep(this.#native.start(encodeStreamingStateInput(state)));
  }

  /** Commit the pending or deferred occurrence through its checkpoint, then stop. */
  resume(
    instanceId: number,
    state: PreparedState | object | string | Uint8Array,
    mode: BoundaryMode = "final",
  ): StreamStep {
    return toStreamStep(
      this.#native.resume(instanceId, encodeStreamingStateInput(state), mode),
    );
  }

  /**
   * Commit the pending or deferred occurrence against the session's retained
   * state without supplying a new state payload.
   */
  resumeCurrent(instanceId: number, mode: BoundaryMode = "final"): StreamStep {
    return toStreamStep(this.#native.resumeCurrent(instanceId, mode));
  }

  /**
   * Advance past a committed boundary, defer a pending boundary out of order,
   * or emit the terminal record once all deferred boundaries have resumed.
   */
  advance(): StreamStep {
    return toStreamStep(this.#native.advance());
  }

  /** Number of deferred boundary occurrences still awaiting `resume()` or `resumeCurrent()`. */
  deferredCount(): number {
    return this.#native.deferredCount();
  }

  /** Push a projected state patch to a committed `updatable` occurrence. */
  update(instanceId: number, patch: object | string | Uint8Array): Buffer {
    return this.#native.update(instanceId, encodeStateInput(patch));
  }
}

function toStreamStep(step: NativeStreamStep): StreamStep {
  const boundary = step.boundary;
  if (!boundary) {
    return { bytes: step.bytes, done: step.done };
  }
  return {
    bytes: step.bytes,
    done: step.done,
    boundary: toBoundaryDescriptor(boundary),
  };
}

function toBoundaryDescriptor(
  boundary: NativeBoundaryDescriptor,
): BoundaryDescriptor {
  const descriptor: BoundaryDescriptor = {
    instanceId: boundary.instanceId,
    declarationId: boundary.declarationId,
    owner: boundary.owner,
    name: boundary.name,
    deferrable: boundary.deferrable,
  };
  if (boundary.key !== undefined && boundary.key !== null) {
    descriptor.key = boundary.key;
  }
  return descriptor;
}

/** Inspect protocol bytes and return JSON representation. */
export function inspect(protocolData: Buffer): string {
  const native = loadAddon();
  if (typeof native.inspect !== "function") {
    throw new Error(
      `[webui] Native addon is incompatible: inspect() is required. ${addonInstallHelp()}`,
    );
  }
  return native.inspect(protocolData);
}

// ── Helpers ──────────────────────────────────────────────────────────

export {
  IMMUTABLE_CACHE_CONTROL,
  PARTIAL_JSON_CONTENT_TYPE,
  PARTIAL_NDJSON_CONTENT_TYPE,
  acceptsPartial,
  createCompressionFilter,
  createImmutableCacheHeaders,
  isCompressibleContentType,
  isImmutableAssetPath,
  partialContentType,
  setImmutableCacheHeaders,
} from "./http.js";
export type {
  HeaderReadableRequest,
  HeaderReadableResponse,
  HeaderWritableResponse,
  ImmutableAssetOptions,
  PartialContentTypeOptions,
} from "./http.js";
