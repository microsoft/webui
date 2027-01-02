// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { types } from "node:util";
import { scanAotSourceImports } from "./aot-capability-scan.js";
import { addonInstallHelp, loadBinding } from "./binding.js";
import { RUNTIME_FEATURE_HYDRATE, type ChunkGroup } from "./chunks.js";

export {
  createAdvancedChunks,
  createEsbuildOptions,
  createManualChunks,
  createRolldownOptions,
  createRuntimeDefines,
  createViteConfig,
  RUNTIME_FEATURE_ALL,
  RUNTIME_FEATURE_CLIENT_MOUNT,
  RUNTIME_FEATURE_CONDITIONS,
  RUNTIME_FEATURE_FOR,
  RUNTIME_FEATURE_FORMS,
  RUNTIME_FEATURE_HYDRATE,
  RUNTIME_FEATURE_LAZY,
  RUNTIME_FEATURE_RAW_HTML,
  RUNTIME_FEATURE_STREAMING,
  RUNTIME_FEATURE_WORK_POLICY,
  type AdvancedChunkGroup,
  type AdvancedChunksConfig,
  type AdvancedChunksOptions,
  type ChunkGroup,
  type ChunkGroupComponent,
  type ChunkGroupKind,
  type ChunkGroupingOptions,
  type ChunkGroupsInput,
  type EsbuildOptionsConfig,
  type ManualChunkMeta,
  type ManualChunksFunction,
  type RolldownOptionsConfig,
  type RuntimeDefinesOptions,
  type RuntimeFeaturesInput,
  type ViteConfigOptions,
  type WebUIBundlerInput,
  type WebUIEsbuildOptions,
  type WebUIRolldownOptions,
  type WebUIViteConfig,
  type WebUIVitePlugin,
} from "./chunks.js";

/** Exact source/output proof produced by the projection compiler. */
export interface ProjectionManifest {
  schema: string;
  producer: { name: string; version: string };
  adapter: { name: string; bundler: string };
  root: string;
  analysisHash: string;
  buildId: string;
  inputs: Record<string, string>;
  outputs: Record<string, string>;
  components: Record<string, {
    module: string;
    outputs: string[];
    hydrationKeys: string[];
    navigationKeys: string[];
    attrProperties?: Record<string, string>;
  }>;
  entryClosures?: Record<string, string[]>;
}

/** An authored specifier and the exact edge reported by the caller's bundler. */
export interface ProjectionInputImport {
  specifier: string;
  resolved?: string;
  external?: boolean;
  dynamic?: boolean;
  packageName?: string;
}

/** One original source input (including virtual or opaque assets). */
export interface ProjectionInputModule {
  /** Canonical project-relative file key or a virtual ID beginning with NUL. */
  id: string;
  /** SHA-256 of the original physical input bytes captured by the bundler. */
  hash?: string;
  /** Original text for virtual modules only. */
  source?: string;
  opaque?: boolean;
  syntax?: "js" | "ts" | "jsx" | "tsx";
  packageName?: string;
  imports?: readonly ProjectionInputImport[];
}

/** The versioned graph and final artifacts captured by an external bundler. */
export interface ProjectionInput {
  schema: "webui.projection-input/v1";
  project: string;
  /** Canonical project-relative location; the parent must already exist. */
  manifestPath: string;
  adapter: { name: string; bundler: string };
  entries: readonly string[];
  modules: readonly ProjectionInputModule[];
  outputs: readonly {
    /** Project-relative path to the exact emitted bytes on disk. */
    path: string;
    hash: string;
    /** Contributing module IDs actually retained in this output. */
    modules: readonly string[];
  }[];
  /** Optional ordered static dependencies keyed by emitted entry path. */
  entryClosures?: Readonly<Record<string, readonly string[]>>;
}

/** Validated manifest and its absolute logical path; nothing is written. */
export interface CompiledProjection {
  manifestPath: string;
  manifest: ProjectionManifest;
}

interface ProjectionBinding {
  compileProjection(json: string): Promise<{ manifestPath: string; manifestJson: string }>;
}

/** Generate v1 proof without bundling or changing any files. */
export async function compileProjection(input: ProjectionInput): Promise<CompiledProjection> {
  const native = loadBinding<Partial<ProjectionBinding>>("build-addon");
  if (typeof native.compileProjection !== "function") {
    throw new Error(`[webui] The loaded build addon does not support compileProjection(). ${addonInstallHelp("build-addon")}`);
  }
  const { manifestPath, manifestJson } = await native.compileProjection(JSON.stringify(input));
  return { manifestPath, manifest: JSON.parse(manifestJson) as ProjectionManifest };
}

/** Cascade order for Light-DOM component style closures. */
export type CssOrder = "pre-order" | "post-order";

/** One declarative CSS bundle tier evaluated in declaration order. */
export interface CssBundleTier {
  /** Stable tier name used to name the emitted chunk (`_tier-<name>`). */
  name: string;
  /** Closure roots whose stylesheets belong to this tier (e.g., `"index.html"`, route component tags, or lazy region IDs). */
  roots?: string[];
  /** Optional explicit component tags to include in this tier. */
  components?: string[];
  /**
   * Optional consuming-root allowlist: when non-empty, only components whose
   * consuming roots are a subset of `exclusiveTo` are absorbed into this tier.
   */
  exclusiveTo?: string[];
}

/** Declarative multi-tier CSS bundling options. */
export interface CssBundleOptions {
  /** Declarative named tiers evaluated in declaration order. */
  tiers?: CssBundleTier[];
  /**
   * Prune standalone per-component CSS files completely absorbed into bundled
   * chunks (default: `true`). Set to `false` to retain standalone fallbacks.
   */
  pruneStandalone?: boolean;
}

/** One bundled CSS chunk entry recorded in {@link CssManifest}. */
export interface CssManifestChunk {
  /** Emitted Link-mode filename, or empty string for inline `Style` chunks. */
  href: string;
  /** Ordered component tags merged into this chunk (in cascade order). */
  members: string[];
  /** Declarative tier name if produced by a tier, omitted for auto-grouped chunks. */
  tier?: string;
}

/** Structured manifest mapping logical CSS resources, bundled chunks, and per-root closures to emitted assets. */
export interface CssManifest {
  /** Logical resource name (component tag or chunk name) mapped to its emitted filename. */
  logicalToHashed: Record<string, string>;
  /** Bundled style chunks keyed by chunk name (`_tier-<name>`, `_chunk-...`, or single-member tag). */
  chunks: Record<string, CssManifestChunk>;
  /** Ordered emitted stylesheet filenames (Link mode) or logical resource names (Style/Module mode) per CSS tree root. */
  routeClosures: Record<string, string[]>;
}

/** Explicit route-group assignment for opt-in protocol sharding. */
export interface ProtocolShardGroup {
  /** Unique lowercase ASCII slug (`shell`, `common`, `overlays` reserved). */
  name: string;
  /** Route path prefixes assigned to this group (longest segment match). */
  prefixes: readonly string[];
  /** Optional explicit `<if lazy>` fragment IDs routed into this shard. */
  lazyRegions?: readonly string[];
}

/** Opt-in configuration for emitting route-split protocol shards alongside `protocol.bin`. */
export interface ProtocolShardOptions {
  /** Explicit route groups. When omitted, auto-partitions top-level literal route segments. */
  routeGroups?: readonly ProtocolShardGroup[];
  /** Multi-group shared component strategy: `"common"` (default) or `"shell"`. */
  sharedStrategy?: "common" | "shell";
  /** Split non-route shell `<if lazy>` overlays into an `overlays` shard (default: `true`). */
  splitLazyOverlays?: boolean;
  /** Exact paths precompiled into `shards.json`'s `offlineRoutes` precache recipes. */
  offlineRoutes?: readonly string[];
  /** Output-relative POSIX directory (default: `"protocol-shards"`). */
  outDir?: string;
}

/** One emitted binary protocol artifact (shell). */
export interface ProtocolArtifact {
  /** Output-root-relative POSIX path. */
  href: string;
  /** Full `"mmh3-128:<32-hex>"` integrity digest of `bytes`. */
  contentHash: string;
  /** Exact byte length of `bytes`. */
  byteLength: number;
  /** Complete binary payload including magic prefix. */
  bytes: Buffer;
}

/** One independently loadable route-split protocol shard binary. */
export interface ProtocolShardArtifact extends ProtocolArtifact {
  /** Dense 1-based shard ID (`0` is reserved for shell). */
  id: number;
  /** Stable shard slug (e.g. `"common"`, `"mail"`, `"overlays"`). */
  name: string;
  /** Prerequisite shard IDs in topological order (excluding shell `0`). */
  dependsOn: readonly number[];
  /** Number of fragment records owned by this shard. */
  recordCount: number;
}

/** Byte-level shell and shard breakdown report for budget verification. */
export interface ProtocolShardsReport {
  readonly monolithicBytes: number;
  readonly shellBytes: number;
  readonly shellCatalogBytes: number;
  readonly shellDirectoryBytes: number;
  readonly shellBodiesBytes: number;
  readonly totalShardBytes: number;
  readonly shardSizes: Record<string, number>;
}

/** Route-split protocol shell, shard binaries, and `shards.json` bootstrap manifest. */
export interface ProtocolShardsOutput {
  /** Validated output-relative POSIX subdirectory. */
  outDir: string;
  /** Global shell envelope artifact. */
  shell: ProtocolArtifact;
  /** Independently loadable shard binaries ordered by `id`. */
  shards: readonly ProtocolShardArtifact[];
  /** Deterministic JSON content for `<outDir>/shards.json`. */
  manifestJson: string;
  /** Byte-level shell/shard size breakdown report. */
  report: ProtocolShardsReport;
}

/** Options for compiling a WebUI application. */
export interface BuildOptions {
  /** Application folder containing templates. */
  appDir: string;
  /** Entry HTML file name (default: "index.html"). */
  entry?: string;
  /** CSS delivery strategy (default: "link"). */
  css?: "link" | "style" | "module";
  /** Default DOM strategy for unwrapped components (default: "shadow"). */
  dom?: "shadow" | "light";
  /**
   * Merge shared CSS trees, or configure declarative multi-tier bundling and
   * standalone CSS pruning; not supported with css: "module".
   */
  cssBundle?: boolean | CssBundleOptions;
  /**
   * Light-DOM style closure cascade order: `"pre-order"` (default, parents
   * before descendants) or `"post-order"` (dependencies/atoms before dependents).
   */
  cssOrder?: CssOrder;
  /**
   * Opt-in build-time CSS `@layer` lowering order (lowest to highest priority).
   * Sorts layered rules by declared layer order and specificity and lowers
   * selectors via `:where(...)` so zero `@layer` blocks ship to the browser.
   */
  lowerCascadeLayers?: string[];
  /** Parser plugin name. */
  plugin?: string;
  /** Additional component sources, as npm packages or local paths. */
  components?: string[];
  /** Root component tags emitted as static .webui.js ESM assets. */
  componentAssetRoots?: string[];
  /** Return component/lazy-pack cost metadata and measure Brotli sizes. */
  metafile?: boolean;
  /** Link-mode CSS filename template using [name], [hash] and [ext]. */
  cssFileNameTemplate?: string;
  /**
   * Public URL or path ending in "/" for emitted stylesheets and packs.
   * Module preload hints retain their original paths. A request may override
   * this default with the reserved { $webui: { assetBase } } state member.
   */
  assetBase?: string;
  /**
   * Custom-element module specifiers overriding discovered sibling scripts.
   * Generated lazy.webui.js imports these specifiers verbatim.
   */
  componentModules?: Record<string, string>;
  /**
   * Directory for generated modules; defaults to appDir. Relative generated
   * imports start here. Write modules before bundling the browser entry.
   */
  modulesOut?: string;
  /** Minify component `.css` files and inline `<style>` tags during build. */
  minify?: boolean;
  /** Design token theme: a JSON path or npm package name. */
  theme?: string;
  /** Optional v1 proof files from a completed browser build. */
  projectionManifests?: string[];
  /** Inline manifests with logical paths anchoring root/stale validation. */
  projectionManifestObjects?: Array<{ path: string; manifest: unknown }>;
  /**
   * Preserve root `TemplateMeta.h` static HTML in initial `#webui-data` and
   * streaming checkpoints even for components proven SSR-only.
   */
  keepClientTemplates?: boolean;
  /**
   * Emit a self-contained AOT JavaScript ESM SSR module (`jsSsr`) and its
   * TypeScript declaration (`jsSsrDeclaration`) directly from the compiled
   * protocol in memory without re-decoding `WUP2` binary bytes.
   */
  emitJsSsr?: boolean;
  /**
   * Optional runtime import specifier override for emitted split AOT client
   * ES modules (default: `"@microsoft/webui-framework/aot-runtime.js"`).
   */
  jsClientRuntimeSpecifier?: string;
  /**
   * Opt-in route-split protocol sharding (`shell.<hash>.bin`,
   * `shard.<name>.<hash>.bin`, `shards.json`) emitted alongside monolithic
   * `protocol.bin` from the exact same finalized protocol.
   */
  protocolShards?: boolean | ProtocolShardOptions;
}

/** Handler plugin semantics compiled into an AOT JavaScript ESM SSR module. */
export type JsSsrPlugin = "webui" | "none";

/** Options controlling standalone AOT JavaScript ESM SSR code generation. */
export interface JsSsrOptions {
  /** Default entry fragment ID when `render()` / `streamResponse()` omits `entry` (default: "index.html"). */
  defaultEntry?: string;
  /** Handler plugin semantics compiled into the generated module (default: "webui"; pass "none" or null for plain SSR). */
  plugin?: JsSsrPlugin | null;
}

/** Self-contained AOT JavaScript ESM SSR module and its TypeScript declaration. */
export interface JsSsrOutput {
  /** Generated ESM SSR module source (`*.ssr.mjs`). */
  code: string;
  /** TypeScript declaration source matching this module's exports (`*.ssr.d.mts`). */
  declaration: string;
}

/** Native compilation statistics. */
export interface BuildStats {
  /** Build duration in milliseconds. */
  durationMs: number;
  /** Total protocol fragments. */
  fragmentCount: number;
  /** Registered components. */
  componentCount: number;
  /** Emitted CSS files. */
  cssFileCount: number;
  /** Serialized protocol length. */
  protocolSizeBytes: number;
  /** Unique CSS tokens. */
  tokenCount: number;
}

/** One lazy-region template pack and its cost report. */
export interface LazyPackFile {
  /** Content-addressed file name inside _webui/packs/. */
  fileName: string;
  /** JSON pack content. */
  content: string;
  /** Asset-base-relative _webui/packs/<fileName> path. */
  path: string;
  /** Region identity (`<owner>::lazy:@<n>`), or the `_webui/packs/shared.<hash>.json` path for shared chunks (`owner === "_shared"`). */
  region: string;
  /** Owning component tag, or `"_shared"` for deduplicated shared component chunks (filter `pack.owner !== "_shared"` when indexing regions). */
  owner: string;
  /** Prefetch trigger. */
  trigger: "intent" | "idle" | "eager" | "demand";
  /** Content hash from the filename. */
  hash: string;
  /** Content length in bytes. */
  bytes: number;
  /** Brotli quality-11 size, when metafile was requested. */
  brotliBytes?: number;
  /** Modules of scripted components introduced by this region. */
  scripts: string[];
  /** Asset-base-relative Link stylesheets; empty for Style and Module CSS. */
  stylesheets: string[];
  /** Shared component-only pack paths referenced via `"shared"`. */
  sharedPacks: string[];
  /** Bundled JS module chunk URLs for `assets-only` / `compile` lazy prefetch. */
  moduleChunks: string[];
}

/** Co-imported per-owner lazy script registration sidecar (`lazy.<owner>.webui.js`). */
export interface GeneratedSidecar {
  /** File name in modulesOut. */
  fileName: string;
  /** JavaScript source. */
  content: string;
}

/** Declarations accompanying a generated browser module. */
export interface GeneratedDeclaration {
  /** File name, such as lazy.webui.d.ts. */
  fileName: string;
  /** TypeScript declaration source. */
  content: string;
}

/** Generated ES module for the application bundler. */
export interface GeneratedModule {
  /** File name in modulesOut. */
  fileName: string;
  /** JavaScript source. */
  content: string;
  /** TypeScript declarations written beside the module. */
  declaration: GeneratedDeclaration;
  /** Co-imported per-owner sidecar modules (`lazy.<owner>.webui.js`) that must also be written to `modulesOut` when publishing manually. */
  sidecars: GeneratedSidecar[];
}

/** Component stylesheet runtime strategy required by a compiled protocol. */
export type RequiredStyleCapability = "link" | "light-link" | "style" | "module";

/** Exact opt-in browser runtime capabilities required by a compiled protocol. */
export interface RequiredCapabilities {
  styles: RequiredStyleCapability | null;
  styleStrategies?: RequiredStyleCapability[];
  staticHosts: boolean;
  streaming: boolean;
  streamingSpans: boolean;
  streamingStyles: boolean;
  streamingStaticHosts: boolean;
}

/** Client bundle inspection input for {@link verifyRuntimeCapabilities} and {@link assertClientCapabilities}. */
export interface ClientCapabilityInput {
  modules?: Iterable<string>;
  metafile?: {
    inputs?: Record<string, unknown>;
    outputs?: Record<string, { inputs?: Record<string, unknown> }>;
  };
  sources?: string | Iterable<string>;
  checkRuntime?: boolean;
  /**
   * Verify that `FEATURE_HYDRATE` (`element/markers.js`) was retained when the
   * protocol's `runtimeFeatures` includes `RUNTIME_FEATURE_HYDRATE`
   * (default: `true` when `checkRuntime` is enabled). Pass `false` when
   * intentionally opting out via `createRuntimeDefines(built, { hydrate: false })`.
   */
  checkHydrate?: boolean;
  checkStreaming?: boolean;
}

/** One missing browser runtime capability detected during bundle verification. */
export interface MissingCapability {
  capability:
    | "styles"
    | "staticHosts"
    | "hydrate"
    | "streaming"
    | "streamingSpans"
    | "streamingStyles"
    | "streamingStaticHosts";
  importName: string;
  importSpecifier: string;
  message: string;
}

/** Result returned by {@link verifyRuntimeCapabilities}. */
export interface CapabilityCheckResult {
  ok: boolean;
  missing: MissingCapability[];
}

/** Typed value operand inside an immutable `{{@key}}` message use. */
export type I18nMessageValue =
  | { Path: string }
  | { Text: string }
  | { Number: string };

/** One argument in a compiled `{{@key}}` message contract. */
export interface I18nMessageArg {
  /** Placeholder name, or `""` for a single positional argument. */
  name: string;
  /** Typed argument value (path values are erased to `""` in manifests). */
  value: I18nMessageValue;
}

/** One deduplicated `{{@key}}` message slot in a scope contract. */
export interface I18nMessageUse {
  /** Literal message key without the leading `@`. */
  key: string;
  /** Arguments in canonical name order, or a single positional argument. */
  args: I18nMessageArg[];
  /** Dense 0-based slot index within its owning scope. */
  slot: number;
}

/** Language-neutral message contract for one server or client consumer. */
export interface I18nMessageScope {
  /** Content digest (`sha256:<64-hex>`) or build ID; empty when unused. */
  id: string;
  /** Ordered message uses, indexed by `slot`. */
  messages: I18nMessageUse[];
}

/** Build-time i18n manifest emitted when templates use `{{@key}}` markers. */
export interface I18nManifest {
  /** Server-side SSR message contract (`id` equals `protocol.buildId`). */
  server: I18nMessageScope;
  /** Client-side component message contracts keyed by `scope.id`. */
  client: Record<string, I18nMessageScope>;
}

/** One entry in a flat JSON locale catalog: plain template or plural categories. */
export type I18nCatalogEntry = string | Readonly<Record<string, string>>;

/** Flat JSON locale catalog mapping message keys to templates or plural objects. */
export type I18nCatalog = Readonly<Record<string, I18nCatalogEntry>>;

/** Alternating literal strings and 0-based argument slot indices. */
export type I18nMessageParts = Array<string | number>;

/** Compiled plural program selecting by nonnegative safe integer argument `n`. */
export interface I18nPluralProgram {
  /** 0-based index of the numeric selector argument. */
  n: number;
  /** Mandatory fallback category. */
  other: string | I18nMessageParts;
  /** Optional exact (`=0`, `=1`, ...) and CLDR (`zero`, `one`, `two`, `few`, `many`) branches. */
  [categoryOrExact: string]: number | string | I18nMessageParts;
}

/** Compiled immutable message program inside an {@link I18nLocalePack}. */
export type I18nMessageProgram = string | I18nMessageParts | I18nPluralProgram;

/** Compiled immutable locale pack for one server or client scope. */
export interface I18nLocalePack {
  /** Scope content ID (client) or protocol build ID (server). */
  id: string;
  /** BCP 47 locale tag this pack was compiled for. */
  locale: string;
  /** Ordered compiled message programs indexed by slot. */
  messages: I18nMessageProgram[];
}

/** Compiled release packs returned by {@link compileLocale}. */
export interface CompiledLocale {
  /** Input to `protocol.prepareLocalePack()`, not request state or client data. */
  server: I18nLocalePack;
  /** Client packs keyed by `scope.id`. */
  client: Record<string, I18nLocalePack>;
}

/** Compiler output to publish with the browser bundle. */
export interface BuildResult {
  /** Serialized `WUP2` binary protocol. */
  protocol: Buffer;
  /** CSS files as alternating filename/content pairs. */
  cssFiles: string[];
  /** Structured manifest mapping logical CSS resources, bundled chunks, and per-root closures to emitted filenames. */
  cssManifest: CssManifest;
  /** Static component modules as alternating filename/content pairs. */
  componentAssetFiles: string[];
  /** Publish each pack under its path. */
  lazyPackFiles: LazyPackFile[];
  /** Write this module and its declaration into modulesOut before bundling. */
  lazyScriptsModule?: GeneratedModule;
  /** Bundler-agnostic route and lazy-pack component groups. */
  chunkGroups: ChunkGroup[];
  /** Derived browser runtime feature bitmask (`__WEBUI_FEATURES__`). */
  runtimeFeatures: number;
  /** Exact opt-in browser runtime capabilities required by this protocol. */
  requiredCapabilities: RequiredCapabilities;
  /** Component asset and lazy-pack metafile JSON, when requested. */
  metafile?: string;
  /** Self-contained AOT JS ESM SSR module source (`*.ssr.mjs`), when `emitJsSsr` was enabled. */
  jsSsr?: string;
  /** TypeScript declaration source (`*.ssr.d.mts`), when `emitJsSsr` was enabled. */
  jsSsrDeclaration?: string;
  /** Startup entry path (`"aot/entry.client.mjs"`) for split AOT client modules. */
  jsClientEntry?: string;
  /** Dynamic route-loader path (`"aot/routes.client.mjs"`) for routed split AOT client modules. */
  jsClientRoutesEntry?: string;
  /** Map from normalized route pattern (e.g. `"/"`, `"/mail/:folderId"`) to the ordered, deduplicated `aot/routes/<slug>.client.mjs` paths loaded for that route (for bundler modulepreload wiring). */
  jsClientRouteModules?: Record<string, string[]>;
  /** Split AOT JS client ES modules and `.d.mts` declarations keyed by relative path. */
  jsClientFiles?: Record<string, string>;
  /** Nonfatal plain-text compiler advisories. */
  warnings: string[];
  /** Route-split protocol shell, shards, and `shards.json` when `protocolShards` was enabled. */
  protocolShards?: ProtocolShardsOutput;
  /** Immutable `{{@key}}` message manifest when the build contains localized messages. */
  i18nManifest?: I18nManifest;
  /** Native build statistics. */
  stats: BuildStats;
}

/** Optional v1 projection proof, AOT JS SSR, and shard settings used to finalize retained templates. */
export type FinishBuildOptions = Pick<
  BuildOptions,
  | "projectionManifests"
  | "projectionManifestObjects"
  | "emitJsSsr"
  | "protocolShards"
>;

/** Single-use compilation retained while its generated modules are bundled. */
export interface PreparedBuild {
  /** Projection-independent generated behavior imports. */
  readonly lazyScriptsModule?: GeneratedModule;
  /** Generated component modules, as filename/content pairs. */
  readonly componentAssetFiles: string[];
  /** Pre-projection pack metadata for inspection; publish final pack payloads from `finish().lazyPackFiles`. */
  readonly lazyPackFiles: LazyPackFile[];
  /** Projection-independent route and lazy-pack component groups for external bundlers. */
  readonly chunkGroups: ChunkGroup[];
  /** Derived browser runtime feature bitmask (`__WEBUI_FEATURES__`). */
  readonly runtimeFeatures: number;
  /** Startup entry path (`"aot/entry.client.mjs"`) for split AOT client modules (`plugin: "webui"`). */
  readonly jsClientEntry?: string;
  /** Dynamic route-loader path (`"aot/routes.client.mjs"`) for routed split AOT client modules. */
  readonly jsClientRoutesEntry?: string;
  /** Map from normalized route pattern to the ordered, deduplicated `aot/routes/<slug>.client.mjs` paths loaded for that route (for bundler modulepreload wiring). */
  readonly jsClientRouteModules?: Record<string, string[]>;
  /** Split AOT JS client ES modules and `.d.mts` declarations keyed by relative path (`plugin: "webui"`). */
  readonly jsClientFiles?: Record<string, string>;
  /** Structured manifest mapping logical CSS resources, bundled chunks, and per-root closures to emitted filenames. */
  readonly cssManifest: CssManifest;
  /** Return exact opt-in browser runtime capabilities required by this protocol. */
  requiredCapabilities(): RequiredCapabilities;
  /** Atomically publish compiler-generated inputs into modulesOut. */
  writeModules(): void;
  /** Consume this snapshot, validate completed proofs and serialize it. */
  finish(options?: FinishBuildOptions): BuildResult;
}

type NativeBuildOptions = Omit<BuildOptions, "projectionManifestObjects"> & {
  projectionManifestObjects?: Array<{ path: string; json: string }>;
};

interface NativeRequiredCapabilities {
  styles?: string | null;
  styleStrategies?: string[];
  staticHosts: boolean;
  streaming: boolean;
  streamingSpans: boolean;
  streamingStyles: boolean;
  streamingStaticHosts: boolean;
}

type NativeBuildResult = Omit<
  BuildResult,
  | "requiredCapabilities"
  | "jsClientFiles"
  | "jsClientRoutesEntry"
  | "jsClientRouteModules"
  | "i18nManifest"
> & {
  requiredCapabilities: NativeRequiredCapabilities;
  jsClientRoutesEntry?: string | null;
  jsClientRouteModules?: string[][] | null;
  jsClientFiles?: string[] | null;
  i18nManifestJson?: string | null;
};

interface NativePreparedBuild {
  readonly lazyScriptsModule: GeneratedModule | null;
  readonly componentAssetFiles: string[];
  readonly lazyPackFiles: LazyPackFile[];
  readonly chunkGroups: ChunkGroup[];
  readonly runtimeFeatures: number;
  readonly jsClientEntry: string | null;
  readonly jsClientRoutesEntry: string | null;
  readonly jsClientRouteModules: string[][] | null;
  readonly jsClientFiles: string[] | null;
  readonly cssManifest: CssManifest;
  requiredCapabilities(): NativeRequiredCapabilities;
  writeModules(): void;
  finish(options: Pick<
    NativeBuildOptions,
    | "projectionManifests"
    | "projectionManifestObjects"
    | "emitJsSsr"
    | "protocolShards"
  >): NativeBuildResult;
}

interface NativeBuildAddon {
  build(options: NativeBuildOptions): NativeBuildResult;
  prepareBuild(options: NativeBuildOptions): NativePreparedBuild;
  emitJsSsr(
    protocol: Buffer,
    options?: { defaultEntry?: string; plugin?: string },
  ): JsSsrOutput;
  compileLocale(
    manifestJson: string,
    locale: string,
    catalogJson: string,
  ): string;
}

function normalizeRequiredCapabilities(raw: NativeRequiredCapabilities): RequiredCapabilities {
  const styles = (raw.styles ?? null) as RequiredStyleCapability | null;
  const styleStrategies = Array.isArray(raw.styleStrategies)
    ? (raw.styleStrategies as RequiredStyleCapability[])
    : styles
      ? [styles]
      : [];
  return {
    styles,
    styleStrategies,
    staticHosts: Boolean(raw.staticHosts),
    streaming: Boolean(raw.streaming),
    streamingSpans: Boolean(raw.streamingSpans),
    streamingStyles: Boolean(raw.streamingStyles),
    streamingStaticHosts: Boolean(raw.streamingStaticHosts),
  };
}

function pairsToRecord(pairs: readonly string[]): Record<string, string> {
  const out: Record<string, string> = {};
  for (let i = 0; i + 1 < pairs.length; i += 2) {
    out[pairs[i]] = pairs[i + 1];
  }
  return out;
}

function normalizeCssManifest(raw?: CssManifest | null): CssManifest {
  if (!raw) {
    return { logicalToHashed: {}, chunks: {}, routeClosures: {} };
  }
  const chunks: Record<string, CssManifestChunk> = {};
  for (const [name, chunk] of Object.entries(raw.chunks ?? {})) {
    chunks[name] = {
      href: chunk.href,
      members: chunk.members,
      ...(chunk.tier ? { tier: chunk.tier } : {}),
    };
  }
  return {
    logicalToHashed: raw.logicalToHashed ?? {},
    chunks,
    routeClosures: raw.routeClosures ?? {},
  };
}

function routeModuleListsToRecord(entries: readonly (readonly string[])[]): Record<string, string[]> {
  const out: Record<string, string[]> = {};
  for (let i = 0; i < entries.length; i++) {
    const row = entries[i];
    if (row.length > 1) out[row[0]] = row.slice(1);
  }
  return out;
}

function normalizeBuildResult(raw: NativeBuildResult): BuildResult {
  const {
    jsClientFiles,
    jsClientRoutesEntry,
    jsClientRouteModules,
    cssManifest,
    protocolShards,
    i18nManifestJson,
    ...rest
  } = raw;
  return {
    ...rest,
    cssManifest: normalizeCssManifest(cssManifest),
    ...(jsClientRoutesEntry ? { jsClientRoutesEntry } : {}),
    ...(jsClientRouteModules ? { jsClientRouteModules: routeModuleListsToRecord(jsClientRouteModules) } : {}),
    ...(jsClientFiles ? { jsClientFiles: pairsToRecord(jsClientFiles) } : {}),
    ...(protocolShards ? { protocolShards } : {}),
    ...(i18nManifestJson ? { i18nManifest: JSON.parse(i18nManifestJson) as I18nManifest } : {}),
    requiredCapabilities: normalizeRequiredCapabilities(raw.requiredCapabilities),
  };
}

export type CapabilityTarget =
  | RequiredCapabilities
  | {
      requiredCapabilities: RequiredCapabilities | (() => RequiredCapabilities);
      runtimeFeatures?: number;
    };

function unwrapRequiredCapabilities(target: CapabilityTarget): RequiredCapabilities {
  if (!target || typeof target !== "object") {
    throw new TypeError("Expected RequiredCapabilities, BuildResult, or PreparedBuild.");
  }
  const resolved =
    "requiredCapabilities" in target
      ? typeof target.requiredCapabilities === "function"
        ? target.requiredCapabilities()
        : target.requiredCapabilities
      : target;
  if (!resolved || typeof resolved !== "object" || Array.isArray(resolved)) {
    throw new TypeError("Expected RequiredCapabilities object.");
  }
  return resolved;
}

function isMarkerBoundary(ch: string | undefined): boolean {
  return ch === undefined || ch === "/" || ch === "'" || ch === '"' || ch === "`";
}

function hasMarker(text: string, marker: string, excludedPrefix?: string): boolean {
  let offset = 0;
  while (offset <= text.length - marker.length) {
    const index = text.indexOf(marker, offset);
    if (index === -1) return false;
    const prev = index === 0 ? undefined : text[index - 1];
    if (isMarkerBoundary(prev)) {
      if (
        excludedPrefix === undefined ||
        index < excludedPrefix.length ||
        text.slice(index - excludedPrefix.length, index) !== excludedPrefix
      ) {
        return true;
      }
    }
    offset = index + 1;
  }
  return false;
}

function isFrameworkModulePath(path: string): boolean {
  if (
    hasMarker(path, "@microsoft/webui-framework/") ||
    hasMarker(path, "webui-framework/") ||
    hasMarker(path, ".webui/framework/")
  ) {
    return true;
  }
  const tc = path.indexOf(".webui/toolchain/");
  if (tc !== -1 && (tc === 0 || path[tc - 1] === "/")) {
    return path.indexOf("/framework/", tc + ".webui/toolchain/".length) !== -1;
  }
  return false;
}

interface ScannedCapabilities {
  hasLinkStyles: boolean;
  hasLightLinkStyles: boolean;
  hasInlineStyles: boolean;
  hasModuleStyles: boolean;
  hasStaticHosts: boolean;
  hasElement: boolean;
  hasMarkers: boolean;
  hasAotRuntime: boolean;
  hasZeroByteMarkers: boolean;
  hasMetafileOutputs: boolean;
  hasStreamingRuntime: boolean;
  hasStreamingSpans: boolean;
  hasStreamingStyles: boolean;
  hasStreamingStaticHosts: boolean;
}

function scanCapabilityModulePath(raw: string, flags: ScannedCapabilities): void {
  const text = raw.includes("\\") ? raw.replaceAll("\\", "/") : raw;
  if (!isFrameworkModulePath(text)) return;
  if (
    hasMarker(text, "styles/link.") ||
    hasMarker(text, "element/link-only-styles.") ||
    hasMarker(text, "element/link-styles.")
  ) {
    flags.hasLinkStyles = true;
  }
  if (
    hasMarker(text, "styles/light-link.") ||
    hasMarker(text, "element/light-link-styles.")
  ) {
    flags.hasLightLinkStyles = true;
  }
  if (
    hasMarker(text, "styles/style.") ||
    hasMarker(text, "element/inline-styles.")
  ) {
    flags.hasInlineStyles = true;
  }
  if (
    hasMarker(text, "styles/module.") ||
    hasMarker(text, "element/module-styles.")
  ) {
    flags.hasModuleStyles = true;
  }
  if (hasMarker(text, "static-hosts.", "streaming/")) {
    flags.hasStaticHosts = true;
  }
  if (hasMarker(text, "element.")) {
    flags.hasElement = true;
  }
  if (hasMarker(text, "element/markers.")) {
    flags.hasMarkers = true;
  }
  if (hasMarker(text, "aot-runtime.")) {
    flags.hasAotRuntime = true;
  }
  if (
    hasMarker(text, "streaming-runtime.") ||
    hasMarker(text, "streaming-install.")
  ) {
    flags.hasStreamingRuntime = true;
  }
  if (
    hasMarker(text, "streaming/spans.") ||
    hasMarker(text, "streaming-spans.")
  ) {
    flags.hasStreamingSpans = true;
  }
  if (
    hasMarker(text, "streaming/styles.") ||
    hasMarker(text, "streaming-styles-entry.")
  ) {
    flags.hasStreamingStyles = true;
  }
  if (
    hasMarker(text, "streaming/static-hosts.") ||
    hasMarker(text, "streaming-template-hosts.")
  ) {
    flags.hasStreamingStaticHosts = true;
  }
}

const FRAMEWORK_SPECIFIER_PREFIX = "@microsoft/webui-framework/";

function scanCapabilitySource(raw: string, flags: ScannedCapabilities): void {
  scanAotSourceImports(raw, flags);
  if (hasMarker(raw, `${FRAMEWORK_SPECIFIER_PREFIX}styles/link.`)) {
    flags.hasLinkStyles = true;
  }
  if (hasMarker(raw, `${FRAMEWORK_SPECIFIER_PREFIX}styles/light-link.`)) {
    flags.hasLightLinkStyles = true;
  }
  if (hasMarker(raw, `${FRAMEWORK_SPECIFIER_PREFIX}styles/style.`)) {
    flags.hasInlineStyles = true;
  }
  if (hasMarker(raw, `${FRAMEWORK_SPECIFIER_PREFIX}styles/module.`)) {
    flags.hasModuleStyles = true;
  }
  if (hasMarker(raw, `${FRAMEWORK_SPECIFIER_PREFIX}streaming-runtime.`)) {
    flags.hasStreamingRuntime = true;
  }
  if (hasMarker(raw, `${FRAMEWORK_SPECIFIER_PREFIX}streaming/spans.`)) {
    flags.hasStreamingSpans = true;
  }
  if (hasMarker(raw, `${FRAMEWORK_SPECIFIER_PREFIX}streaming/styles.`)) {
    flags.hasStreamingStyles = true;
  }
  if (hasMarker(raw, `${FRAMEWORK_SPECIFIER_PREFIX}streaming/static-hosts.`)) {
    flags.hasStreamingStaticHosts = true;
  }
}

function scanClientCapabilities(input: ClientCapabilityInput): ScannedCapabilities {
  const flags: ScannedCapabilities = {
    hasLinkStyles: false,
    hasLightLinkStyles: false,
    hasInlineStyles: false,
    hasModuleStyles: false,
    hasStaticHosts: false,
    hasElement: false,
    hasMarkers: false,
    hasAotRuntime: false,
    hasZeroByteMarkers: false,
    hasMetafileOutputs: false,
    hasStreamingRuntime: false,
    hasStreamingSpans: false,
    hasStreamingStyles: false,
    hasStreamingStaticHosts: false,
  };
  if (input.modules) {
    for (const mod of input.modules) {
      scanCapabilityModulePath(mod, flags);
    }
  }
  if (input.metafile) {
    const outputs = input.metafile.outputs ? Object.values(input.metafile.outputs) : [];
    const outputInputs = outputs.filter((output) => output?.inputs);
    if (outputInputs.length > 0) {
      flags.hasMetafileOutputs = true;
      for (const output of outputInputs) {
        for (const [key, contribution] of Object.entries(output.inputs!)) {
          if (
            contribution &&
            typeof contribution === "object" &&
            "bytesInOutput" in contribution &&
            (contribution as { bytesInOutput?: unknown }).bytesInOutput === 0
          ) {
            const text = key.includes("\\") ? key.replaceAll("\\", "/") : key;
            if (isFrameworkModulePath(text) && hasMarker(text, "element/markers.")) {
              flags.hasZeroByteMarkers = true;
            }
            continue;
          }
          scanCapabilityModulePath(key, flags);
        }
      }
    } else if (input.metafile.inputs) {
      for (const key of Object.keys(input.metafile.inputs)) {
        scanCapabilityModulePath(key, flags);
      }
    }
  }
  if (typeof input.sources === "string") {
    scanCapabilitySource(input.sources, flags);
  } else if (input.sources) {
    for (const source of input.sources) {
      scanCapabilitySource(source, flags);
    }
  }
  return flags;
}

/**
 * Verify that a client bundle (`metafile`, `modules`, or `sources`) wires every
 * opt-in runtime capability required by a compiled WebUI protocol.
 *
 * Verifying that `FEATURE_HYDRATE` was not stripped by `__WEBUI_FEATURES__`
 * requires post-bundling `{ metafile }` or `{ modules }` evidence; `{ sources }`
 * inspects raw source import specifiers only.
 */
export function verifyRuntimeCapabilities(
  target: CapabilityTarget,
  input: ClientCapabilityInput,
): CapabilityCheckResult {
  const required = unwrapRequiredCapabilities(target);
  const flags = scanClientCapabilities(input);
  const checkRuntime = input.checkRuntime ?? true;
  const checkStreaming = input.checkStreaming ?? required.streaming;
  const missing: MissingCapability[] = [];

  if (checkRuntime) {
    const requiredStyles: RequiredStyleCapability[] =
      Array.isArray(required.styleStrategies) && required.styleStrategies.length > 0
        ? required.styleStrategies
        : required.styles
          ? [required.styles]
          : [];
    const mixedHint =
      requiredStyles.length > 1
        ? " (pass an array such as startRuntime({ styles: [linkStyles, inlineStyles] }) when mixing per-component CSS strategy overrides)"
        : "";
    for (const styleCap of requiredStyles) {
      if (styleCap === "link" && !flags.hasLinkStyles) {
        missing.push({
          capability: "styles",
          importName: "linkStyles",
          importSpecifier: "@microsoft/webui-framework/styles/link.js",
          message: `Missing client stylesheet capability: import { linkStyles } from '@microsoft/webui-framework/styles/link.js' and pass startRuntime({ styles: linkStyles })${mixedHint}.`,
        });
      } else if (
        styleCap === "light-link" &&
        !(flags.hasLinkStyles || flags.hasLightLinkStyles)
      ) {
        missing.push({
          capability: "styles",
          importName: "lightLinkStyles",
          importSpecifier: "@microsoft/webui-framework/styles/light-link.js",
          message: `Missing client stylesheet capability: import { lightLinkStyles } from '@microsoft/webui-framework/styles/light-link.js' (or { linkStyles } from '@microsoft/webui-framework/styles/link.js') and pass startRuntime({ styles: lightLinkStyles })${mixedHint}.`,
        });
      } else if (styleCap === "style" && !flags.hasInlineStyles) {
        missing.push({
          capability: "styles",
          importName: "inlineStyles",
          importSpecifier: "@microsoft/webui-framework/styles/style.js",
          message: `Missing client stylesheet capability: import { inlineStyles } from '@microsoft/webui-framework/styles/style.js' and pass startRuntime({ styles: inlineStyles })${mixedHint}.`,
        });
      } else if (styleCap === "module" && !flags.hasModuleStyles) {
        missing.push({
          capability: "styles",
          importName: "moduleStyles",
          importSpecifier: "@microsoft/webui-framework/styles/module.js",
          message: `Missing client stylesheet capability: import { moduleStyles } from '@microsoft/webui-framework/styles/module.js' and pass startRuntime({ styles: moduleStyles })${mixedHint}.`,
        });
      }
    }

    if (required.staticHosts && !flags.hasStaticHosts) {
      missing.push({
        capability: "staticHosts",
        importName: "staticHosts",
        importSpecifier: "@microsoft/webui-framework/static-hosts.js",
        message:
          "Missing dormant static-host capability: import { staticHosts } from '@microsoft/webui-framework/static-hosts.js' and pass startRuntime({ staticHosts }).",
      });
    }

    const checkHydrate = input.checkHydrate ?? true;
    const runtimeFeatures =
      "runtimeFeatures" in target && typeof (target as { runtimeFeatures?: unknown }).runtimeFeatures === "number"
        ? (target as { runtimeFeatures: number }).runtimeFeatures
        : undefined;
    if (
      checkHydrate &&
      runtimeFeatures !== undefined &&
      (runtimeFeatures & RUNTIME_FEATURE_HYDRATE) !== 0 &&
      flags.hasElement &&
      !flags.hasMarkers &&
      (!flags.hasMetafileOutputs || flags.hasZeroByteMarkers || flags.hasAotRuntime)
    ) {
      missing.push({
        capability: "hydrate",
        importName: "RUNTIME_FEATURE_HYDRATE",
        importSpecifier: "@microsoft/webui/build.js",
        message:
          "Missing SSR hydration engine: __WEBUI_FEATURES__ disabled FEATURE_HYDRATE, while the compiled runtimeFeatures mask retains hydration. Pass createRuntimeDefines(prepared) (or { hydrate: true }) to your bundler, or pass { checkHydrate: false } for an intentional pure client-mount opt-out.",
      });
    }
  }

  if (checkStreaming) {
    if (required.streaming && !flags.hasStreamingRuntime) {
      missing.push({
        capability: "streaming",
        importName: "startStreaming",
        importSpecifier: "@microsoft/webui-framework/streaming-runtime.js",
        message:
          "Missing progressive streaming runtime: import { startStreaming } from '@microsoft/webui-framework/streaming-runtime.js' and call startStreaming(...).",
      });
    }
    if (required.streamingSpans && !flags.hasStreamingSpans) {
      missing.push({
        capability: "streamingSpans",
        importName: "streamingSpans",
        importSpecifier: "@microsoft/webui-framework/streaming/spans.js",
        message:
          "Missing streaming span capability: import { streamingSpans } from '@microsoft/webui-framework/streaming/spans.js' and pass startStreaming({ spans: streamingSpans }).",
      });
    }
    if (required.streamingStyles && !flags.hasStreamingStyles) {
      missing.push({
        capability: "streamingStyles",
        importName: "streamingStyles",
        importSpecifier: "@microsoft/webui-framework/streaming/styles.js",
        message:
          "Missing streaming stylesheet capability: import { streamingStyles } from '@microsoft/webui-framework/streaming/styles.js' and pass startStreaming({ styles: streamingStyles }).",
      });
    }
    if (
      required.streamingStaticHosts &&
      !(flags.hasStreamingStaticHosts || flags.hasStaticHosts)
    ) {
      missing.push({
        capability: "streamingStaticHosts",
        importName: "streamingStaticHosts",
        importSpecifier: "@microsoft/webui-framework/streaming/static-hosts.js",
        message:
          "Missing streaming static-host capability: import { streamingStaticHosts } from '@microsoft/webui-framework/streaming/static-hosts.js' and pass startStreaming({ staticHosts: streamingStaticHosts(...) }) (or pass staticHosts to startRuntime({ staticHosts })).",
      });
    }
  }

  return { ok: missing.length === 0, missing };
}

/**
 * Assert that a client bundle provides every opt-in runtime capability required
 * by a compiled WebUI protocol, throwing an actionable error otherwise.
 */
export function assertClientCapabilities(
  target: CapabilityTarget,
  input: ClientCapabilityInput,
): void {
  const result = verifyRuntimeCapabilities(target, input);
  if (!result.ok) {
    throw new Error(
      `[WebUI] Missing client runtime capabilities:\n${result.missing.map((m) => m.message).join("\n")}`,
    );
  }
}

function toUnsharedBuffer(bytes: Uint8Array, fnName = "emitJsSsr"): Buffer {
  if (!types.isUint8Array(bytes)) {
    throw new TypeError(`[webui] ${fnName}() expects a Uint8Array or Buffer of compiled protocol bytes.`);
  }
  if (types.isSharedArrayBuffer(bytes.buffer)) {
    return Buffer.from(Uint8Array.prototype.slice.call(bytes));
  }
  if (Buffer.isBuffer(bytes)) {
    return bytes;
  }
  return Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength);
}

/**
 * Compile serialized `protocol.bin` bytes into a self-contained, zero-addon
 * AOT JavaScript ESM SSR module (`code`) and its TypeScript declaration (`declaration`).
 */
export function emitJsSsr(protocol: Uint8Array, options?: JsSsrOptions): JsSsrOutput {
  const native = loadBinding<Partial<NativeBuildAddon>>("build-addon");
  if (typeof native.emitJsSsr !== "function") {
    throw new Error(
      `[webui] Native build addon is incompatible: emitJsSsr() is required. ${addonInstallHelp("build-addon")}`,
    );
  }
  const nativeOptions = options
    ? {
        defaultEntry: options.defaultEntry,
        plugin: options.plugin === null ? "none" : options.plugin,
      }
    : undefined;
  return native.emitJsSsr(toUnsharedBuffer(protocol, "emitJsSsr"), nativeOptions);
}

/**
 * Compile a flat JSON message catalog against a build's {@link I18nManifest}
 * for one BCP 47 locale, returning immutable `{ server, client }` packs via
 * the native build addon.
 */
export function compileLocale(
  manifest: I18nManifest,
  locale: string,
  catalog: I18nCatalog,
): CompiledLocale {
  if (!manifest || typeof manifest !== "object" || Array.isArray(manifest)) {
    throw new TypeError("[webui] compileLocale() expects an I18nManifest object.");
  }
  if (typeof locale !== "string" || locale.trim().length === 0) {
    throw new TypeError("[webui] compileLocale() expects a non-empty locale string.");
  }
  if (!catalog || typeof catalog !== "object" || Array.isArray(catalog)) {
    throw new TypeError("[webui] compileLocale() expects a catalog object.");
  }
  const native = loadBinding<Partial<NativeBuildAddon>>("build-addon");
  if (typeof native.compileLocale !== "function") {
    throw new Error(
      `[webui] Native build addon is incompatible: compileLocale() is required. ${addonInstallHelp("build-addon")}`,
    );
  }
  const json = native.compileLocale(
    JSON.stringify(manifest),
    locale,
    JSON.stringify(catalog),
  );
  return JSON.parse(json) as CompiledLocale;
}

function nativeBuildOptions<T extends FinishBuildOptions>(options: T) {
  const { projectionManifestObjects, ...nativeOptions } = options;
  return {
    ...nativeOptions,
    projectionManifestObjects: projectionManifestObjects?.map(({ path, manifest }) => ({
      path,
      json: JSON.stringify(manifest),
    })),
  };
}

/** Compile templates, styles and protocol without loading the handler addon. */
export function build(options: BuildOptions): BuildResult {
  const native = loadBinding<NativeBuildAddon>("build-addon");
  if (typeof native.build !== "function") {
    throw new Error(
      `[webui] Native build addon is incompatible: build() is required. ${addonInstallHelp("build-addon")}`,
    );
  }
  return normalizeBuildResult(native.build(nativeBuildOptions(options)));
}

/** Compile once, publish generated inputs, then finalize after native bundling. */
export function prepareBuild(options: BuildOptions): PreparedBuild {
  const native = loadBinding<NativeBuildAddon>("build-addon");
  if (typeof native.prepareBuild !== "function") {
    throw new Error(
      `[webui] Native build addon is incompatible: prepareBuild() is required. ${addonInstallHelp("build-addon")}`,
    );
  }
  const prepared = native.prepareBuild(nativeBuildOptions(options));
  return {
    get lazyScriptsModule() { return prepared.lazyScriptsModule ?? undefined; },
    get componentAssetFiles() { return prepared.componentAssetFiles; },
    get lazyPackFiles() { return prepared.lazyPackFiles; },
    get chunkGroups() { return prepared.chunkGroups; },
    get runtimeFeatures() { return prepared.runtimeFeatures; },
    get jsClientEntry() { return prepared.jsClientEntry ?? undefined; },
    get jsClientRoutesEntry() { return prepared.jsClientRoutesEntry ?? undefined; },
    get jsClientRouteModules() {
      const mods = prepared.jsClientRouteModules;
      return mods ? routeModuleListsToRecord(mods) : undefined;
    },
    get jsClientFiles() {
      const files = prepared.jsClientFiles;
      return files ? pairsToRecord(files) : undefined;
    },
    get cssManifest() { return normalizeCssManifest(prepared.cssManifest); },
    requiredCapabilities() {
      return normalizeRequiredCapabilities(prepared.requiredCapabilities());
    },
    writeModules() { prepared.writeModules(); },
    finish(options = {}) {
      return normalizeBuildResult(prepared.finish(nativeBuildOptions(options)));
    },
  };
}
