// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { types } from "node:util";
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
  RUNTIME_FEATURE_RAW_HTML,
  RUNTIME_FEATURE_STREAMING,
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
  /** Merge shared CSS trees; not supported with css: "module". */
  cssBundle?: boolean;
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
   * protocol in memory without re-decoding protobuf bytes.
   */
  emitJsSsr?: boolean;
  /**
   * Emit split AOT JavaScript ESM client modules (`jsClientEntry`, optional
   * `jsClientRoutesEntry`, and `jsClientFiles`) directly from the compiled
   * protocol in memory. Requires `plugin: "webui"`.
   */
  emitJsClient?: boolean;
  /**
   * Optional runtime import specifier override for `emitJsClient`
   * (default: `"@microsoft/webui-framework/aot-runtime.js"`).
   */
  jsClientRuntimeSpecifier?: string;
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
  /** Static TypeScript declaration source (`*.ssr.d.mts`). */
  declaration: string;
}

/** Options controlling standalone split AOT JavaScript ESM client code generation. */
export interface JsClientOptions {
  /** Entry HTML fragment name used to partition startup vs. per-route modules (default: `"index.html"`). */
  entry?: string;
  /** ESM import specifier for the thin AOT client runtime (default: `"@microsoft/webui-framework/aot-runtime.js"`). */
  runtimeSpecifier?: string;
}

/** Split AOT JavaScript ESM client module graph emitted from `protocol.bin`. */
export interface JsClientOutput {
  /** Relative path of the startup entry module (`"aot/entry.client.mjs"`). */
  entry: string;
  /** Relative path of the dynamic route-loader module (`"aot/routes.client.mjs"`) for routed protocols. */
  routesEntry?: string;
  /** All emitted `.client.mjs` and `.client.d.mts` files keyed by portable relative path. */
  files: Record<string, string>;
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
   * Verify that `FEATURE_HYDRATE` (`template-layout.js`) was retained when the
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

/** Compiler output to publish with the browser bundle. */
export interface BuildResult {
  /** Serialized protobuf protocol. */
  protocol: Buffer;
  /** CSS files as alternating filename/content pairs. */
  cssFiles: string[];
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
  /** Startup entry path (`"aot/entry.client.mjs"`) for split AOT client modules, when `emitJsClient` was enabled. */
  jsClientEntry?: string;
  /** Dynamic route-loader path (`"aot/routes.client.mjs"`) for routed split AOT client modules, when `emitJsClient` was enabled. */
  jsClientRoutesEntry?: string;
  /** Split AOT JS client ES modules and `.d.mts` declarations keyed by relative path, when `emitJsClient` was enabled. */
  jsClientFiles?: Record<string, string>;
  /** Nonfatal plain-text compiler advisories. */
  warnings: string[];
  /** Native build statistics. */
  stats: BuildStats;
}

/** Optional v1 projection proof and AOT JS SSR/client settings used to finalize retained templates. */
export type FinishBuildOptions = Pick<
  BuildOptions,
  | "projectionManifests"
  | "projectionManifestObjects"
  | "emitJsSsr"
  | "emitJsClient"
  | "jsClientRuntimeSpecifier"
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

type NativeJsClientOutput = {
  entry: string;
  routesEntry?: string | null;
  files: string[];
};

type NativeBuildResult = Omit<
  BuildResult,
  "requiredCapabilities" | "jsClientFiles" | "jsClientRoutesEntry"
> & {
  requiredCapabilities: NativeRequiredCapabilities;
  jsClientRoutesEntry?: string | null;
  jsClientFiles?: string[] | null;
};

interface NativePreparedBuild {
  readonly lazyScriptsModule: GeneratedModule | null;
  readonly componentAssetFiles: string[];
  readonly lazyPackFiles: LazyPackFile[];
  readonly chunkGroups: ChunkGroup[];
  readonly runtimeFeatures: number;
  requiredCapabilities(): NativeRequiredCapabilities;
  writeModules(): void;
  finish(options: Pick<
    NativeBuildOptions,
    | "projectionManifests"
    | "projectionManifestObjects"
    | "emitJsSsr"
    | "emitJsClient"
    | "jsClientRuntimeSpecifier"
  >): NativeBuildResult;
}

interface NativeBuildAddon {
  build(options: NativeBuildOptions): NativeBuildResult;
  prepareBuild(options: NativeBuildOptions): NativePreparedBuild;
  emitJsSsr(
    protocol: Buffer,
    options?: { defaultEntry?: string; plugin?: string },
  ): JsSsrOutput;
  emitJsClient(
    protocol: Buffer,
    options?: { entry?: string; runtimeSpecifier?: string },
  ): NativeJsClientOutput;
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

function normalizeBuildResult(raw: NativeBuildResult): BuildResult {
  const { jsClientFiles, jsClientRoutesEntry, ...rest } = raw;
  return {
    ...rest,
    ...(jsClientRoutesEntry ? { jsClientRoutesEntry } : {}),
    ...(jsClientFiles ? { jsClientFiles: pairsToRecord(jsClientFiles) } : {}),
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
  hasAotRuntime: boolean;
  hasLinkStyles: boolean;
  hasLightLinkStyles: boolean;
  hasInlineStyles: boolean;
  hasModuleStyles: boolean;
  hasStaticHosts: boolean;
  hasAotStaticHosts: boolean;
  hasTemplateElement: boolean;
  hasTemplateLayout: boolean;
  hasStreamingRuntime: boolean;
  hasStreamingSpans: boolean;
  hasStreamingStyles: boolean;
  hasStreamingStaticHosts: boolean;
}

function scanCapabilityModulePath(raw: string, flags: ScannedCapabilities): void {
  const text = raw.includes("\\") ? raw.replaceAll("\\", "/") : raw;
  if (!isFrameworkModulePath(text)) return;
  if (hasMarker(text, "aot.") || hasMarker(text, "aot-element.")) {
    flags.hasAotRuntime = true;
  }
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
  if (hasMarker(text, "aot-static-hosts.")) {
    flags.hasAotStaticHosts = true;
  } else if (
    hasMarker(text, "static-hosts.", "streaming/") ||
    hasMarker(text, "static-host.")
  ) {
    flags.hasStaticHosts = true;
  }
  if (hasMarker(text, "template-element.")) {
    flags.hasTemplateElement = true;
  }
  if (hasMarker(text, "template-layout.")) {
    flags.hasTemplateLayout = true;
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

function isJsIdentChar(code: number): boolean {
  return (
    (code >= 48 && code <= 57) ||
    (code >= 65 && code <= 90) ||
    (code >= 97 && code <= 122) ||
    code === 95 ||
    code === 36
  );
}

type JsTokKind = "id" | "str" | "punct";
interface JsTok {
  readonly kind: JsTokKind;
  readonly value: string;
  readonly line: number;
}

const REGEX_PRECEDING_KEYWORDS = new Set([
  "return", "case", "throw", "typeof", "void", "in", "of", "new",
  "delete", "await", "yield", "else", "do", "instanceof", "export", "default",
]);
const CONTROL_PAREN_KEYWORDS = new Set(["if", "while", "for", "with", "catch"]);
const BLOCK_PRECEDING_KEYWORDS = new Set(["else", "do", "try", "finally"]);

function isExprEnd(tok: JsTok | undefined): boolean {
  if (!tok) return false;
  if (tok.kind === "str") return true;
  if (tok.kind === "id") return !REGEX_PRECEDING_KEYWORDS.has(tok.value);
  return tok.value === ")" || tok.value === "]" || tok.value === "}" || tok.value === "++p" || tok.value === "--p";
}

function canStartRegex(prev: JsTok | undefined): boolean {
  if (!prev) return true;
  if (prev.kind === "punct" && (prev.value === ")c" || prev.value === "}b")) return true;
  return !isExprEnd(prev);
}

function isBlockOpeningBrace(tokens: readonly JsTok[]): boolean {
  const prev = tokens[tokens.length - 1];
  if (!prev) return true;
  if (prev.kind === "punct") {
    return prev.value === ")c" || prev.value === ")f" || prev.value === ";" || prev.value === "{" || prev.value === "}b";
  }
  if (prev.kind === "id") {
    if (BLOCK_PRECEDING_KEYWORDS.has(prev.value)) return true;
    const prev2 = tokens[tokens.length - 2];
    if (prev2?.kind === "id" && (prev2.value === "class" || prev2.value === "extends")) {
      return true;
    }
  }
  return false;
}

function scanTemplateSegment(
  raw: string,
  start: number,
  state: { line: number },
  braceStack: Array<"block" | "expr" | "tpl">,
  tokens: JsTok[],
): number {
  let i = start;
  const len = raw.length;
  let val = "";
  const startLine = state.line;
  while (i < len) {
    const c = raw[i++];
    if (c === "\n") state.line++;
    if (c === "\\" && i < len) {
      const next = raw[i++];
      if (next === "\n") state.line++;
      val += next;
    } else if (c === "`") {
      tokens.push({ kind: "str", value: val, line: startLine });
      return i;
    } else if (c === "$" && i < len && raw[i] === "{") {
      i++;
      tokens.push({ kind: "str", value: val, line: startLine });
      tokens.push({ kind: "punct", value: "${", line: state.line });
      braceStack.push("tpl");
      return i;
    } else {
      val += c;
    }
  }
  tokens.push({ kind: "str", value: val, line: startLine });
  return i;
}

function tokenizeJs(raw: string): JsTok[] {
  const tokens: JsTok[] = [];
  const parenStack: Array<"ctrl" | "fn" | "expr"> = [];
  const braceStack: Array<"block" | "expr" | "tpl"> = [];
  const state = { line: 1 };
  let i = 0;
  const len = raw.length;
  while (i < len) {
    const code = raw.charCodeAt(i);
    if (code <= 32) {
      if (code === 10) state.line++;
      i++;
      continue;
    }
    const ch = raw[i];
    if (ch === "/" && i + 1 < len && raw[i + 1] === "/") {
      i += 2;
      while (i < len && raw[i] !== "\n") i++;
      continue;
    }
    if (ch === "/" && i + 1 < len && raw[i + 1] === "*") {
      i += 2;
      while (i + 1 < len && !(raw[i] === "*" && raw[i + 1] === "/")) {
        if (raw[i] === "\n") state.line++;
        i++;
      }
      i = Math.min(i + 2, len);
      continue;
    }
    if (ch === "/" && canStartRegex(tokens[tokens.length - 1])) {
      const startLine = state.line;
      i++;
      let inClass = false;
      while (i < len) {
        const c = raw[i++];
        if (c === "\\" && i < len) {
          if (raw[i] === "\n") state.line++;
          i++;
        } else if (c === "[") {
          inClass = true;
        } else if (c === "]") {
          inClass = false;
        } else if (c === "/" && !inClass) {
          break;
        } else if (c === "\n") {
          state.line++;
          break;
        }
      }
      while (i < len && isJsIdentChar(raw.charCodeAt(i))) i++;
      tokens.push({ kind: "str", value: "", line: startLine });
      continue;
    }
    if (ch === "'" || ch === '"') {
      const startLine = state.line;
      const quote = ch;
      let val = "";
      i++;
      while (i < len) {
        const c = raw[i++];
        if (c === "\n") state.line++;
        if (c === "\\" && i < len) {
          const next = raw[i++];
          if (next === "\n") state.line++;
          val += next;
        } else if (c === quote) {
          break;
        } else {
          val += c;
        }
      }
      tokens.push({ kind: "str", value: val, line: startLine });
      continue;
    }
    if (ch === "`") {
      i = scanTemplateSegment(raw, i + 1, state, braceStack, tokens);
      continue;
    }
    if (isJsIdentChar(code)) {
      const start = i++;
      while (i < len && isJsIdentChar(raw.charCodeAt(i))) i++;
      tokens.push({ kind: "id", value: raw.slice(start, i), line: state.line });
      continue;
    }
    if ((ch === "+" || ch === "-") && i + 1 < len && raw[i + 1] === ch) {
      const postfix = isExprEnd(tokens[tokens.length - 1]);
      tokens.push({ kind: "punct", value: postfix ? `${ch}${ch}p` : `${ch}${ch}`, line: state.line });
      i += 2;
      continue;
    }
    if (ch === "(") {
      const prev = tokens[tokens.length - 1];
      const prev2 = tokens[tokens.length - 2];
      if (prev?.kind === "id" && CONTROL_PAREN_KEYWORDS.has(prev.value)) {
        parenStack.push("ctrl");
      } else if (
        (prev?.kind === "id" && prev.value === "function")
        || (prev?.kind === "id" && prev2?.kind === "id" && prev2.value === "function")
      ) {
        parenStack.push("fn");
      } else {
        parenStack.push("expr");
      }
      tokens.push({ kind: "punct", value: "(", line: state.line });
      i++;
      continue;
    }
    if (ch === ")") {
      const kind = parenStack.pop() ?? "expr";
      tokens.push({ kind: "punct", value: kind === "ctrl" ? ")c" : kind === "fn" ? ")f" : ")", line: state.line });
      i++;
      continue;
    }
    if (ch === "{") {
      braceStack.push(isBlockOpeningBrace(tokens) ? "block" : "expr");
      tokens.push({ kind: "punct", value: "{", line: state.line });
      i++;
      continue;
    }
    if (ch === "}") {
      const kind = braceStack.pop() ?? "expr";
      if (kind === "tpl") {
        tokens.push({ kind: "punct", value: "}", line: state.line });
        i = scanTemplateSegment(raw, i + 1, state, braceStack, tokens);
      } else {
        tokens.push({ kind: "punct", value: kind === "block" ? "}b" : "}", line: state.line });
        i++;
      }
      continue;
    }
    tokens.push({ kind: "punct", value: ch, line: state.line });
    i++;
  }
  return tokens;
}

function isStmtBoundary(prev: JsTok | undefined): boolean {
  if (!prev) return true;
  if (prev.kind === "punct") {
    return prev.value === ";" || prev.value === "{" || prev.value === "}b" || prev.value === "}";
  }
  return prev.kind === "id" && (prev.value === "export" || prev.value === "declare");
}

function isTypeContinuation(tok: JsTok): boolean {
  if (tok.kind === "punct") {
    return tok.value === "|" || tok.value === "&" || tok.value === "." || tok.value === "?" || tok.value === ":" || tok.value === "=";
  }
  return tok.kind === "id" && (tok.value === "extends" || tok.value === "infer" || tok.value === "is" || tok.value === "keyof" || tok.value === "typeof");
}

function hasNamespaceAccessTok(tokens: readonly JsTok[], ns: string, member: string): boolean {
  const n = tokens.length;
  for (let i = 0; i + 2 < n; i++) {
    const tok = tokens[i];
    // Skip erased TypeScript `type Name = ...` and `interface Name { ... }` declarations.
    if (
      tok.kind === "id"
      && (tok.value === "type" || tok.value === "interface")
      && (isStmtBoundary(tokens[i - 1]) || (i > 0 && tokens[i - 1].line < tok.line))
      && tokens[i + 1]?.kind === "id"
    ) {
      let j = i + 2;
      if (tok.value === "interface") {
        let depth = 0;
        let sawBody = false;
        while (j < n) {
          const v = tokens[j].value;
          if (tokens[j].kind === "punct" && v === "{") { depth++; sawBody = true; }
          else if (tokens[j].kind === "punct" && (v === "}" || v === "}b")) {
            depth--;
            if (sawBody && depth <= 0) { j++; break; }
          }
          j++;
        }
        i = j - 1;
        continue;
      }
      // `type Name<...> = ...` (only skip if `=` appears before `;` / newline)
      let look = j;
      let angle = 0;
      while (look < n && look < j + 32) {
        const lt = tokens[look];
        if (lt.kind === "punct" && lt.value === "<") angle++;
        else if (lt.kind === "punct" && lt.value === ">") angle = Math.max(0, angle - 1);
        else if (angle === 0 && lt.kind === "punct" && lt.value === "=") break;
        else if (angle === 0 && lt.kind === "punct" && lt.value === ";") { look = n; break; }
        look++;
      }
      if (look < n && tokens[look].kind === "punct" && tokens[look].value === "=") {
        j = look + 1;
        let depth = 0;
        while (j < n) {
          const cur = tokens[j];
          const v = cur.value;
          if (cur.kind === "punct" && (v === "{" || v === "(" || v === "[" || v === "<")) depth++;
          else if (cur.kind === "punct" && (v === "}" || v === "}b" || v === ")" || v === ")c" || v === ")f" || v === "]" || v === ">")) {
            depth = Math.max(0, depth - 1);
          } else if (depth === 0 && cur.kind === "punct" && v === ";") {
            j++;
            break;
          } else if (
            depth === 0
            && j > look + 1
            && cur.line > tokens[j - 1].line
            && !isTypeContinuation(cur)
            && !isTypeContinuation(tokens[j - 1])
          ) {
            break;
          }
          j++;
        }
        i = j - 1;
        continue;
      }
    }

    if (
      tok.kind === "id" &&
      tok.value === ns &&
      tokens[i + 1].kind === "punct" &&
      tokens[i + 1].value === "." &&
      tokens[i + 2].kind === "id" &&
      tokens[i + 2].value === member
    ) {
      // Ignore erased TypeScript type queries / casts (`typeof ns.member`, `as ns.member`, `satisfies ns.member`).
      const prev = tokens[i - 1];
      if (prev?.kind === "id" && (prev.value === "typeof" || prev.value === "as" || prev.value === "satisfies")) {
        continue;
      }
      return true;
    }
  }
  return false;
}

function scanAotSourceImports(raw: string, flags: ScannedCapabilities): void {
  const aotPrefix = `${FRAMEWORK_SPECIFIER_PREFIX}aot.`;
  if (!raw.includes(aotPrefix)) return;
  const tokens = tokenizeJs(raw);
  const n = tokens.length;
  for (let i = 0; i < n; i++) {
    const tok = tokens[i];
    if (tok.kind !== "id" || tok.value !== "import") continue;
    if (i > 0 && tokens[i - 1].kind === "punct" && tokens[i - 1].value === ".") continue;
    let p = i + 1;
    if (p >= n) break;
    // Dynamic `import(...)` or `import.meta`
    if (tokens[p].kind === "punct" && (tokens[p].value === "(" || tokens[p].value === ".")) {
      continue;
    }
    // Side-effect import: `import './mod.js'`
    if (tokens[p].kind === "str") {
      if (tokens[p].value.startsWith(aotPrefix)) flags.hasAotRuntime = true;
      i = p;
      continue;
    }
    // Erased type-only import: `import type { ... } from '...'` / `import type * as ns from '...'`
    if (
      tokens[p].kind === "id" &&
      tokens[p].value === "type" &&
      p + 1 < n &&
      !(tokens[p + 1].kind === "id" && tokens[p + 1].value === "from") &&
      !(tokens[p + 1].kind === "punct" && tokens[p + 1].value === ",")
    ) {
      // Advance to the end of this `import type ... from '...'` declaration cleanly.
      while (p < n && !(tokens[p].kind === "id" && tokens[p].value === "from" && p + 1 < n && tokens[p + 1].kind === "str")) {
        if (tokens[p].kind === "punct" && tokens[p].value === ";") break;
        p++;
      }
      i = p + 1 < n && tokens[p].kind === "id" && tokens[p].value === "from" ? p + 1 : p;
      continue;
    }
    // Value import declaration: scan clause up to `from '<specifier>'`.
    const clauseStart = p;
    let fromIdx = -1;
    while (p < n) {
      if (tokens[p].kind === "punct" && tokens[p].value === ";") break;
      if (
        tokens[p].kind === "id" &&
        tokens[p].value === "from" &&
        p + 1 < n &&
        tokens[p + 1].kind === "str"
      ) {
        fromIdx = p;
        break;
      }
      p++;
    }
    if (fromIdx === -1) continue;
    const spec = tokens[fromIdx + 1].value;
    i = fromIdx + 1;
    if (!spec.startsWith(aotPrefix)) continue;

    // Count value bindings in `{ ... }` so `import { type X } from '.../aot.js'` stays type-only.
    let hasValueBinding = false;
    let j = clauseStart;
    while (j < fromIdx) {
      const t = tokens[j];
      if (t.kind === "punct" && t.value === "{") {
        j++;
        while (j < fromIdx && !(tokens[j].kind === "punct" && tokens[j].value === "}")) {
          if (tokens[j].kind === "punct" && tokens[j].value === ",") {
            j++;
            continue;
          }
          if (
            tokens[j].kind === "id" &&
            tokens[j].value === "type" &&
            j + 1 < fromIdx &&
            tokens[j + 1].kind === "id" &&
            tokens[j + 1].value !== "as"
          ) {
            // Skip type-only specifier until `,` or `}`.
            while (j < fromIdx && !(tokens[j].kind === "punct" && (tokens[j].value === "," || tokens[j].value === "}"))) j++;
            continue;
          }
          if (tokens[j].kind === "id") {
            hasValueBinding = true;
            if (tokens[j].value === "defineAotStaticHosts") flags.hasAotStaticHosts = true;
          }
          while (j < fromIdx && !(tokens[j].kind === "punct" && (tokens[j].value === "," || tokens[j].value === "}"))) j++;
        }
        j++;
        continue;
      }
      if (
        t.kind === "punct" &&
        t.value === "*" &&
        j + 2 < fromIdx &&
        tokens[j + 1].kind === "id" &&
        tokens[j + 1].value === "as" &&
        tokens[j + 2].kind === "id"
      ) {
        hasValueBinding = true;
        if (hasNamespaceAccessTok(tokens, tokens[j + 2].value, "defineAotStaticHosts")) {
          flags.hasAotStaticHosts = true;
        }
        j += 3;
        continue;
      }
      if (t.kind === "id") hasValueBinding = true;
      j++;
    }
    if (hasValueBinding) flags.hasAotRuntime = true;
  }
}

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
  if (hasMarker(raw, `${FRAMEWORK_SPECIFIER_PREFIX}static-hosts.`)) {
    flags.hasStaticHosts = true;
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
    hasAotRuntime: false,
    hasLinkStyles: false,
    hasLightLinkStyles: false,
    hasInlineStyles: false,
    hasModuleStyles: false,
    hasStaticHosts: false,
    hasAotStaticHosts: false,
    hasTemplateElement: false,
    hasTemplateLayout: false,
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
      for (const output of outputInputs) {
        for (const [key, contribution] of Object.entries(output.inputs!)) {
          if (
            contribution &&
            typeof contribution === "object" &&
            "bytesInOutput" in contribution &&
            (contribution as { bytesInOutput?: unknown }).bytesInOutput === 0
          ) {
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

    const hasMatchingStaticHosts = flags.hasAotRuntime
      ? flags.hasAotStaticHosts
      : flags.hasStaticHosts;
    if (required.staticHosts && !hasMatchingStaticHosts) {
      missing.push(
        flags.hasAotRuntime
          ? {
              capability: "staticHosts",
              importName: "defineAotStaticHosts",
              importSpecifier: "@microsoft/webui-framework/aot.js",
              message:
                "Missing dormant static-host capability: import { defineAotStaticHosts } from '@microsoft/webui-framework/aot.js' and pass startRuntime({ staticHosts: defineAotStaticHosts }).",
            }
          : {
              capability: "staticHosts",
              importName: "staticHosts",
              importSpecifier: "@microsoft/webui-framework/static-hosts.js",
              message:
                "Missing dormant static-host capability: import { staticHosts } from '@microsoft/webui-framework/static-hosts.js' and pass startRuntime({ staticHosts }).",
            },
      );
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
      flags.hasTemplateElement &&
      !flags.hasTemplateLayout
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
 * Compile serialized `protocol.bin` bytes into a split AOT JavaScript ESM
 * client module graph (`entry`, optional `routesEntry`, and per-component/style/route `files`).
 */
export function emitJsClient(protocol: Uint8Array, options?: JsClientOptions): JsClientOutput {
  const native = loadBinding<Partial<NativeBuildAddon>>("build-addon");
  if (typeof native.emitJsClient !== "function") {
    throw new Error(
      `[webui] Native build addon is incompatible: emitJsClient() is required. ${addonInstallHelp("build-addon")}`,
    );
  }
  const nativeOptions =
    options?.entry || options?.runtimeSpecifier
      ? {
          ...(options.entry ? { entry: options.entry } : {}),
          ...(options.runtimeSpecifier ? { runtimeSpecifier: options.runtimeSpecifier } : {}),
        }
      : undefined;
  const raw = native.emitJsClient(toUnsharedBuffer(protocol, "emitJsClient"), nativeOptions);
  return {
    entry: raw.entry,
    ...(raw.routesEntry ? { routesEntry: raw.routesEntry } : {}),
    files: pairsToRecord(raw.files),
  };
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
    requiredCapabilities() {
      return normalizeRequiredCapabilities(prepared.requiredCapabilities());
    },
    writeModules() { prepared.writeModules(); },
    finish(options = {}) {
      return normalizeBuildResult(prepared.finish(nativeBuildOptions(options)));
    },
  };
}
