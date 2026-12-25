// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { readFileSync, realpathSync, statSync } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";

import {
  createRuntimeDefines,
  RUNTIME_FEATURE_ALL,
  type RuntimeDefinesOptions,
  type RuntimeFeaturesInput,
} from "./runtime-defines.js";

export {
  createRuntimeDefines,
  RUNTIME_FEATURE_ALL,
  RUNTIME_FEATURE_CLIENT_MOUNT,
  RUNTIME_FEATURE_CONDITIONS,
  RUNTIME_FEATURE_FOR,
  RUNTIME_FEATURE_FORMS,
  RUNTIME_FEATURE_HYDRATE,
  RUNTIME_FEATURE_RAW_HTML,
  RUNTIME_FEATURE_STREAMING,
  type RuntimeDefinesOptions,
  type RuntimeFeaturesInput,
} from "./runtime-defines.js";

/** Delivery boundary category for a derived component chunk group. */
export type ChunkGroupKind = "entry" | "route" | "shared" | "lazy" | "lazy-shared";

/** One scripted component module belonging to a {@link ChunkGroup}. */
export interface ChunkGroupComponent {
  /** Custom element tag name (e.g. `"chat-row"`). */
  tag: string;
  /** Portable specifier relative to `modulesOut` (or `appDir`), or explicit `componentModules` specifier. */
  module: string;
  /** Canonical local filesystem path using `/` separators when the script is a local file. */
  file?: string;
}

/** One bundler-agnostic group of co-loaded WebUI component modules. */
export interface ChunkGroup {
  /** Stable, unique, filesystem-safe group name (e.g. `"entry"`, `"route-chats"`, `"lazy-chats-page-0"`). */
  name: string;
  /** Delivery boundary category. */
  kind: ChunkGroupKind;
  /** Delivery roots consuming this group (`"entry:..."`, `"route:..."`, `"lazy:..."`). */
  consumers: string[];
  /** Route paths consuming this group, when any. */
  routes?: string[];
  /** Lazy region identities consuming this group, when any. */
  regions?: string[];
  /** Scripted component modules belonging to this group. */
  components: ChunkGroupComponent[];
}

/**
 * Input accepted by chunk-grouping helpers: a group list, a `PreparedBuild` or
 * `BuildResult`, or a parsed `webui build --metafile` JSON object.
 */
export type ChunkGroupsInput =
  | readonly ChunkGroup[]
  | { readonly chunkGroups?: readonly ChunkGroup[] };

/** Rollup/Vite `manualChunks` metadata argument. */
export interface ManualChunkMeta {
  getModuleInfo?: (id: string) => unknown;
  getModuleIds?: () => Iterable<string>;
}

/** Rollup/Vite `output.manualChunks` callback signature. */
export type ManualChunksFunction = (
  id: string,
  meta?: ManualChunkMeta,
) => string | undefined;

/** Options for {@link createManualChunks} and {@link createAdvancedChunks}. */
export interface ChunkGroupingOptions {
  /**
   * Prefix prepended to emitted chunk names (default: `"webui-"`).
   * Set to `""` to use raw manifest group names.
   */
  prefix?: string;
  /**
   * Directory used to resolve relative `component.module` specifiers when a
   * component entry has no absolute `file` path (for example from a serialized
   * metafile or relative `componentModules` override). Defaults to `process.cwd()`.
   */
  modulesDir?: string;
  /**
   * Whether to assign `entry`-kind groups to a named chunk (default: `false`).
   *
   * When `false`, entry components return `undefined` so the bundler keeps them
   * inside the main entry chunk instead of adding a second startup request.
   * Pass `true` to use `${prefix}entry` or pass an explicit chunk name string.
   */
  entryChunk?: boolean | string;
  /**
   * Whether to coalesce components within each `<if lazy>` pack into an
   * isolated lazy chunk (default: `true`).
   *
   * Lazy-only components are never placed into `entry`, `route`, or eager
   * `shared` chunks regardless of this setting, and never fall through to
   * `fallback`.
   */
  groupLazyPacks?: boolean;
  /**
   * Optional custom module resolver (for example, to mirror Vite `resolve.alias`
   * or custom bundler plugins). Return a resolved file path or module ID to use
   * as the authoritative identity for that component, or `undefined`/`null` to
   * fall back to WebUI's built-in file and package `exports` resolution.
   */
  resolve?: (specifier: string, importerDir: string) => string | undefined | null;
  /**
   * Active `package.json` `exports` conditions used when resolving bare package
   * specifiers on disk (default: `["browser", "module", "import", "default"]`).
   *
   * Match your bundler's active conditions (for example include `"development"`
   * or `"production"` when resolving conditional package entries) so inactive
   * branches are never claimed by a lazy chunk.
   */
  conditions?: readonly string[];
  /**
   * Optional fallback `manualChunks` callback invoked only for modules not
   * owned by a WebUI component chunk group (such as `node_modules` packages).
   */
  fallback?: ManualChunksFunction;
}

/** Additional options for Rolldown / Vite 8 {@link createAdvancedChunks}. */
export interface AdvancedChunksOptions extends Omit<ChunkGroupingOptions, "fallback"> {
  /**
   * Controls Rolldown's `includeDependenciesRecursively` per group
   * (default: `false` so route groups never swallow lazy or cross-route modules).
   */
  includeDependenciesRecursively?: boolean;
}

/** One Rolldown / Vite 8 `codeSplitting.groups` (or `advancedChunks.groups`) rule. */
export interface AdvancedChunkGroup {
  /** Output chunk name. */
  name: string;
  /** Deterministic O(1) module-ID predicate (no regular expressions). */
  test: (id: string) => boolean;
  /** Priority ordering; lazy groups outrank eager groups so boundaries stay isolated. */
  priority: number;
  /** Whether Rolldown should recursively pull static dependencies into this group. */
  includeDependenciesRecursively: boolean;
}

/**
 * Rolldown / Vite 8 chunk-splitting configuration object, usable as either
 * `output.codeSplitting` (Rolldown 1.x / Vite 8) or `output.advancedChunks`.
 */
export interface AdvancedChunksConfig {
  groups: AdvancedChunkGroup[];
}

interface NormalizedEntry {
  chunkName: string | undefined;
  groupKind: ChunkGroupKind;
}

interface IndexedGroups {
  byPath: Map<string, NormalizedEntry>;
  byExactPackage: Map<string, NormalizedEntry>;
  bySuffixPackage: Map<string, NormalizedEntry>;
  suffixPackageKeys: string[];
}

function extractGroups(input: ChunkGroupsInput): readonly ChunkGroup[] {
  if (Array.isArray(input)) {
    return input;
  }
  const wrapped = input as { readonly chunkGroups?: readonly ChunkGroup[] };
  return wrapped.chunkGroups ?? [];
}

function isRelativeSpecifier(specifier: string): boolean {
  return specifier.startsWith("./") || specifier.startsWith("../");
}

function normalizePath(raw: string): string {
  let value = raw;
  if (value.startsWith("file://")) {
    value = value.slice("file://".length);
    if (value.length >= 3 && value[0] === "/" && value[2] === ":") {
      value = value.slice(1);
    }
  }
  if (value.startsWith("\\\\?\\UNC\\")) {
    value = `//${value.slice("\\\\?\\UNC\\".length)}`;
  } else if (value.startsWith("\\\\?\\")) {
    value = value.slice("\\\\?\\".length);
  }
  if (value.includes("\\")) {
    value = value.replaceAll("\\", "/");
  }
  // Normalize Windows drive letter casing so `E:/foo` and `e:/foo` always match.
  if (
    value.length >= 3
    && value[1] === ":"
    && value[2] === "/"
    && value.charCodeAt(0) >= 65
    && value.charCodeAt(0) <= 90
  ) {
    value = `${value[0]!.toLowerCase()}${value.slice(1)}`;
  }
  return value;
}

const IDENTITY_PRESERVING_QUERY_FLAGS = new Set([
  "commonjs-proxy",
  "commonjs-es-import",
  "commonjs-entry",
  "commonjs-exports",
  "commonjs-module",
  "commonjs-require",
  "commonjs-external",
]);

function isIdentityPreservingParam(param: string): boolean {
  if (!param) {
    return true;
  }
  if (IDENTITY_PRESERVING_QUERY_FLAGS.has(param)) {
    return true;
  }
  // Vite dev cache-busting query params (`?v=<hash>`, `?t=<timestamp>`).
  if (
    (param.startsWith("v=") && param.length > 2)
    || (param.startsWith("t=") && param.length > 2)
  ) {
    return true;
  }
  return false;
}

function stripLeadingVerbatim(id: string): string {
  if (id.startsWith("\\\\?\\UNC\\")) {
    return `//${id.slice("\\\\?\\UNC\\".length)}`;
  }
  if (id.startsWith("\\\\?\\")) {
    return id.slice("\\\\?\\".length);
  }
  return id;
}

/**
 * Split a specifier or bundler module ID into its base path/specifier and any
 * identity-bearing query suffix (`?raw`, `?url`, etc.).
 *
 * Preserves a leading `#` (Node.js subpath imports / `#alias` specifiers) and
 * strips only fragment suffixes (`#...` at index >= 1) plus bundler query
 * parameters known not to change module identity.
 */
function splitPreservedQuery(raw: string): { base: string; query: string } {
  let value = stripLeadingVerbatim(raw);
  const hash = value.indexOf("#", 1);
  if (hash !== -1) {
    value = value.slice(0, hash);
  }
  const queryIndex = value.indexOf("?");
  if (queryIndex === -1) {
    return { base: value, query: "" };
  }
  const base = value.slice(0, queryIndex);
  const rawQuery = value.slice(queryIndex + 1);
  if (!rawQuery) {
    return { base, query: "" };
  }
  const parts = rawQuery.split("&");
  const kept: string[] = [];
  for (let i = 0; i < parts.length; i++) {
    const part = parts[i]!;
    if (!isIdentityPreservingParam(part)) {
      kept.push(part);
    }
  }
  return {
    base,
    query: kept.length > 0 ? `?${kept.join("&")}` : "",
  };
}

function normalizeBundlerId(id: string): string | undefined {
  if (!id || id.charCodeAt(0) === 0) {
    return undefined;
  }
  const { base, query } = splitPreservedQuery(id);
  if (!base) {
    return undefined;
  }
  return `${normalizePath(base)}${query}`;
}

function resolveChunkName(
  group: ChunkGroup,
  prefix: string,
  entryChunk: boolean | string,
  groupLazyPacks: boolean,
): string | undefined {
  if (group.kind === "entry") {
    if (entryChunk === false) {
      return undefined;
    }
    return typeof entryChunk === "string" ? entryChunk : `${prefix}${group.name}`;
  }
  if ((group.kind === "lazy" || group.kind === "lazy-shared") && !groupLazyPacks) {
    return undefined;
  }
  return `${prefix}${group.name}`;
}

interface ResolveContext {
  modulesDir: string;
  resolve?: (specifier: string, importerDir: string) => string | undefined | null;
  conditions: ReadonlySet<string>;
  pkgJsonCache: Map<string, Record<string, unknown> | null>;
}

const SCRIPT_EXTENSIONS = ["ts", "tsx", "mts", "js", "jsx", "mjs", "cts", "cjs"] as const;
const DEFAULT_EXPORT_CONDITIONS: readonly string[] = [
  "browser",
  "module",
  "import",
  "default",
];

function isExistingFile(filePath: string): boolean {
  try {
    return statSync(filePath).isFile();
  } catch {
    return false;
  }
}

function isExistingDir(dirPath: string): boolean {
  try {
    return statSync(dirPath).isDirectory();
  } catch {
    return false;
  }
}

function pushUnique(list: string[], value: string): void {
  if (!list.includes(value)) {
    list.push(value);
  }
}

function pushFileAndRealpath(filePath: string, query: string, out: string[]): void {
  pushUnique(out, `${normalizePath(filePath)}${query}`);
  try {
    pushUnique(out, `${normalizePath(realpathSync(filePath))}${query}`);
  } catch {
    // Keep the lexical normalized path when realpath is unavailable.
  }
}

function resolveFileOnDisk(targetPath: string, query: string, out: string[]): boolean {
  if (isExistingFile(targetPath)) {
    pushFileAndRealpath(targetPath, query, out);
    return true;
  }

  const ext = path.extname(targetPath).toLowerCase();
  const stem = ext ? targetPath.slice(0, -ext.length) : targetPath;
  let tsFallbacks: readonly string[] = [];
  if (ext === ".js") {
    tsFallbacks = [".ts", ".tsx"];
  } else if (ext === ".jsx") {
    tsFallbacks = [".tsx"];
  } else if (ext === ".mjs") {
    tsFallbacks = [".mts"];
  } else if (ext === ".cjs") {
    tsFallbacks = [".cts"];
  }
  for (let i = 0; i < tsFallbacks.length; i++) {
    const candidate = `${stem}${tsFallbacks[i]!}`;
    if (isExistingFile(candidate)) {
      pushFileAndRealpath(candidate, query, out);
      return true;
    }
  }

  if (
    ext !== ".js"
    && ext !== ".jsx"
    && ext !== ".mjs"
    && ext !== ".cjs"
    && ext !== ".ts"
    && ext !== ".tsx"
    && ext !== ".mts"
    && ext !== ".cts"
  ) {
    for (let i = 0; i < SCRIPT_EXTENSIONS.length; i++) {
      const candidate = `${targetPath}.${SCRIPT_EXTENSIONS[i]!}`;
      if (isExistingFile(candidate)) {
        pushFileAndRealpath(candidate, query, out);
        return true;
      }
    }
    for (let i = 0; i < SCRIPT_EXTENSIONS.length; i++) {
      const candidate = path.join(targetPath, `index.${SCRIPT_EXTENSIONS[i]!}`);
      if (isExistingFile(candidate)) {
        pushFileAndRealpath(candidate, query, out);
        return true;
      }
    }
  }

  return false;
}

function parsePackageSpecifier(specifier: string): { pkgName: string; subpath: string } | undefined {
  if (!specifier || specifier.startsWith(".") || specifier.startsWith("/")) {
    return undefined;
  }
  if (specifier.startsWith("@")) {
    const firstSlash = specifier.indexOf("/");
    if (firstSlash <= 1 || firstSlash === specifier.length - 1) {
      return undefined;
    }
    const secondSlash = specifier.indexOf("/", firstSlash + 1);
    if (secondSlash === -1) {
      return { pkgName: specifier, subpath: "." };
    }
    return {
      pkgName: specifier.slice(0, secondSlash),
      subpath: `./${specifier.slice(secondSlash + 1)}`,
    };
  }
  const firstSlash = specifier.indexOf("/");
  if (firstSlash === -1) {
    return { pkgName: specifier, subpath: "." };
  }
  return {
    pkgName: specifier.slice(0, firstSlash),
    subpath: `./${specifier.slice(firstSlash + 1)}`,
  };
}

function readPackageJson(
  pkgDir: string,
  cache: Map<string, Record<string, unknown> | null>,
): Record<string, unknown> | null {
  const cached = cache.get(pkgDir);
  if (cached !== undefined) {
    return cached;
  }
  const pkgJsonPath = path.join(pkgDir, "package.json");
  let parsed: Record<string, unknown> | null = null;
  if (isExistingFile(pkgJsonPath)) {
    try {
      const raw = JSON.parse(readFileSync(pkgJsonPath, "utf8")) as unknown;
      if (raw !== null && typeof raw === "object" && !Array.isArray(raw)) {
        parsed = raw as Record<string, unknown>;
      }
    } catch {
      parsed = null;
    }
  }
  cache.set(pkgDir, parsed);
  return parsed;
}

interface ExportMatch {
  entry: unknown;
  wildcard?: string;
  slashTail?: string;
}

function matchExportEntry(exportsField: unknown, subpath: string): ExportMatch | undefined {
  if (exportsField === null || exportsField === undefined) {
    return undefined;
  }
  if (typeof exportsField === "string" || Array.isArray(exportsField)) {
    return subpath === "." ? { entry: exportsField } : undefined;
  }
  if (typeof exportsField !== "object") {
    return undefined;
  }

  const record = exportsField as Record<string, unknown>;
  const keys = Object.keys(record);
  if (keys.length === 0) {
    return undefined;
  }

  const isSubpathMap = keys[0]!.startsWith(".");
  if (!isSubpathMap) {
    return subpath === "." ? { entry: record } : undefined;
  }

  if (Object.prototype.hasOwnProperty.call(record, subpath)) {
    return { entry: record[subpath] };
  }

  let bestWildcard: ExportMatch | undefined;
  let bestPrefixLen = -1;
  let bestSuffixLen = -1;
  let bestSlash: ExportMatch | undefined;
  let bestSlashLen = -1;

  for (let i = 0; i < keys.length; i++) {
    const key = keys[i]!;
    const star = key.indexOf("*");
    if (star !== -1 && key.indexOf("*", star + 1) === -1) {
      const prefix = key.slice(0, star);
      const suffix = key.slice(star + 1);
      if (
        subpath.length >= prefix.length + suffix.length
        && subpath.startsWith(prefix)
        && subpath.endsWith(suffix)
        && (prefix.length > bestPrefixLen
          || (prefix.length === bestPrefixLen && suffix.length > bestSuffixLen))
      ) {
        bestPrefixLen = prefix.length;
        bestSuffixLen = suffix.length;
        bestWildcard = {
          entry: record[key],
          wildcard: subpath.slice(prefix.length, subpath.length - suffix.length),
        };
      }
    } else if (key.endsWith("/") && subpath.startsWith(key) && key.length > bestSlashLen) {
      bestSlashLen = key.length;
      bestSlash = {
        entry: record[key],
        slashTail: subpath.slice(key.length),
      };
    }
  }

  return bestWildcard ?? bestSlash;
}

/**
 * Resolve a matched `package.json` `exports` entry following standard
 * conditional-exports precedence: walk condition keys in declaration order and
 * return the first active branch whose target exists on disk so inactive
 * branches (such as `development` during a production build) are never claimed.
 */
function resolveExportEntry(
  match: ExportMatch,
  pkgDir: string,
  query: string,
  conditions: ReadonlySet<string>,
  out: string[],
): boolean {
  const stack: unknown[] = [match.entry];

  while (stack.length > 0) {
    const node = stack.pop();
    if (node === null || node === undefined) {
      continue;
    }
    if (typeof node === "string") {
      let target = node;
      if (match.wildcard !== undefined) {
        target = target.replaceAll("*", match.wildcard);
      } else if (match.slashTail !== undefined) {
        target = `${target}${match.slashTail}`;
      }
      if (target.startsWith("./") && resolveFileOnDisk(path.resolve(pkgDir, target), query, out)) {
        return true;
      }
    } else if (Array.isArray(node)) {
      for (let i = node.length - 1; i >= 0; i--) {
        stack.push(node[i]);
      }
    } else if (typeof node === "object") {
      const record = node as Record<string, unknown>;
      const keys = Object.keys(record);
      for (let i = keys.length - 1; i >= 0; i--) {
        const key = keys[i]!;
        if (conditions.has(key)) {
          stack.push(record[key]);
        }
      }
    }
  }

  return false;
}

function resolvePackageDir(
  pkgDir: string,
  subpath: string,
  query: string,
  ctx: ResolveContext,
  out: string[],
): boolean {
  const pkg = readPackageJson(pkgDir, ctx.pkgJsonCache);

  if (pkg !== null && Object.prototype.hasOwnProperty.call(pkg, "exports") && pkg.exports !== undefined) {
    const match = matchExportEntry(pkg.exports, subpath);
    if (!match) {
      return false;
    }
    return resolveExportEntry(match, pkgDir, query, ctx.conditions, out);
  }

  if (subpath === ".") {
    const entryCandidates: string[] = [];
    if (pkg !== null) {
      if (typeof pkg.browser === "string") {
        entryCandidates.push(pkg.browser);
      }
      if (typeof pkg.module === "string") {
        entryCandidates.push(pkg.module);
      }
      if (typeof pkg.main === "string") {
        entryCandidates.push(pkg.main);
      }
    }
    entryCandidates.push("./index");
    for (let i = 0; i < entryCandidates.length; i++) {
      if (resolveFileOnDisk(path.resolve(pkgDir, entryCandidates[i]!), query, out)) {
        return true;
      }
    }
    return false;
  }

  if (pkg !== null && pkg.browser !== null && typeof pkg.browser === "object" && !Array.isArray(pkg.browser)) {
    const browserMap = pkg.browser as Record<string, unknown>;
    const mapped = browserMap[subpath] ?? browserMap[`${subpath}.js`];
    if (typeof mapped === "string" && resolveFileOnDisk(path.resolve(pkgDir, mapped), query, out)) {
      return true;
    }
  }

  return resolveFileOnDisk(path.resolve(pkgDir, subpath), query, out);
}

function resolvePackageOnDisk(
  baseSpecifier: string,
  query: string,
  ctx: ResolveContext,
  out: string[],
): boolean {
  const parsed = parsePackageSpecifier(baseSpecifier);
  if (!parsed) {
    return false;
  }

  const startDirs = [path.resolve(ctx.modulesDir)];
  const cwd = path.resolve(process.cwd());
  if (!startDirs.includes(cwd)) {
    startDirs.push(cwd);
  }

  const visitedDirs = new Set<string>();
  for (let s = 0; s < startDirs.length; s++) {
    let dir = startDirs[s]!;
    while (true) {
      if (visitedDirs.has(dir)) {
        break;
      }
      visitedDirs.add(dir);
      const pkgDir = path.join(dir, "node_modules", parsed.pkgName);
      if (isExistingDir(pkgDir)) {
        return resolvePackageDir(pkgDir, parsed.subpath, query, ctx, out);
      }
      const parent = path.dirname(dir);
      if (parent === dir) {
        break;
      }
      dir = parent;
    }
  }

  try {
    const req = createRequire(path.join(path.resolve(ctx.modulesDir), "lazy.webui.js"));
    const resolved = req.resolve(baseSpecifier);
    if (resolved) {
      pushFileAndRealpath(resolved, query, out);
      return true;
    }
  } catch {
    // Package is not installed on disk; fall back to specifier matching.
  }

  return false;
}

interface ClaimedComponentKeys {
  paths: string[];
  exactPackages: string[];
  suffixPackages: string[];
}

function collectComponentKeys(
  component: ChunkGroupComponent,
  ctx: ResolveContext,
): ClaimedComponentKeys {
  const paths: string[] = [];
  const exactPackages: string[] = [];
  const suffixPackages: string[] = [];

  // When a custom resolver returns a result, treat it as authoritative and do
  // not also claim the unaliased `component.file` or built-in disk candidates.
  if (ctx.resolve && component.module) {
    const custom = ctx.resolve(component.module, ctx.modulesDir);
    if (custom) {
      const { base, query } = splitPreservedQuery(custom);
      if (base) {
        if (!resolveFileOnDisk(base, query, paths)) {
          pushUnique(paths, `${normalizePath(base)}${query}`);
        }
      }
      return { paths, exactPackages, suffixPackages };
    }
  }

  if (component.file) {
    const { base, query } = splitPreservedQuery(component.file);
    if (base && !resolveFileOnDisk(base, query, paths)) {
      pushUnique(paths, `${normalizePath(base)}${query}`);
    }
  }

  if (component.module) {
    const { base, query } = splitPreservedQuery(component.module);
    if (base) {
      if (isRelativeSpecifier(base)) {
        const target = path.resolve(ctx.modulesDir, base);
        if (!resolveFileOnDisk(target, query, paths)) {
          pushUnique(paths, `${normalizePath(target)}${query}`);
        }
      } else if (path.isAbsolute(base)) {
        if (!resolveFileOnDisk(base, query, paths)) {
          pushUnique(paths, `${normalizePath(base)}${query}`);
        }
      } else {
        const resolvedOnDisk = resolvePackageOnDisk(base, query, ctx, paths);
        const normalizedSpec = `${normalizePath(base)}${query}`;
        pushUnique(exactPackages, normalizedSpec);
        // Only fall back to `/node_modules/<specifier>` suffix matching when
        // the package is not installed on disk (e.g. synthetic/offline configs).
        // Once resolved on disk, match its exact resolved file identities so
        // nested duplicate copies under other packages are never claimed.
        if (!resolvedOnDisk && !base.startsWith("#")) {
          pushUnique(suffixPackages, normalizedSpec);
        }
      }
    }
  }

  return { paths, exactPackages, suffixPackages };
}

interface ResolvedGroups {
  perGroup: ClaimedComponentKeys[][];
  conflictedPaths: Set<string>;
  conflictedExactPackages: Set<string>;
  conflictedSuffixPackages: Set<string>;
}

function recordOwnership(
  keys: readonly string[],
  groupIndex: number,
  ownerMap: Map<string, number>,
  conflicts: Set<string>,
): void {
  for (let k = 0; k < keys.length; k++) {
    const key = keys[k]!;
    const owner = ownerMap.get(key);
    if (owner === undefined) {
      ownerMap.set(key, groupIndex);
    } else if (owner !== groupIndex) {
      conflicts.add(key);
    }
  }
}

function hasAnyConflict(keys: readonly string[], conflicts: ReadonlySet<string>): boolean {
  for (let k = 0; k < keys.length; k++) {
    if (conflicts.has(keys[k]!)) {
      return true;
    }
  }
  return false;
}

function addAll(keys: readonly string[], target: Set<string>): void {
  for (let k = 0; k < keys.length; k++) {
    target.add(keys[k]!);
  }
}

function resolveGroups(
  groups: readonly ChunkGroup[],
  ctx: ResolveContext,
): ResolvedGroups {
  const perGroup: ClaimedComponentKeys[][] = new Array(groups.length);
  const pathOwner = new Map<string, number>();
  const exactPackageOwner = new Map<string, number>();
  const suffixPackageOwner = new Map<string, number>();
  const conflictedPaths = new Set<string>();
  const conflictedExactPackages = new Set<string>();
  const conflictedSuffixPackages = new Set<string>();

  for (let i = 0; i < groups.length; i++) {
    const group = groups[i]!;
    const compKeys: ClaimedComponentKeys[] = new Array(group.components.length);
    for (let j = 0; j < group.components.length; j++) {
      const claimed = collectComponentKeys(group.components[j]!, ctx);
      compKeys[j] = claimed;
      recordOwnership(claimed.paths, i, pathOwner, conflictedPaths);
      recordOwnership(claimed.exactPackages, i, exactPackageOwner, conflictedExactPackages);
      recordOwnership(claimed.suffixPackages, i, suffixPackageOwner, conflictedSuffixPackages);
    }
    perGroup[i] = compKeys;
  }

  // If any resolved path or specifier of a component conflicts across groups
  // (for example, an entry tag and a lazy tag sharing one facade file or two
  // package exports mapping to the same dist file), mark every alias of that
  // component conflicted so it falls back to normal bundler placement rather
  // than pulling unrelated siblings from a lazy or route chunk.
  if (
    conflictedPaths.size > 0
    || conflictedExactPackages.size > 0
    || conflictedSuffixPackages.size > 0
  ) {
    for (let i = 0; i < perGroup.length; i++) {
      const compKeys = perGroup[i]!;
      for (let j = 0; j < compKeys.length; j++) {
        const item = compKeys[j]!;
        if (
          hasAnyConflict(item.paths, conflictedPaths)
          || hasAnyConflict(item.exactPackages, conflictedExactPackages)
          || hasAnyConflict(item.suffixPackages, conflictedSuffixPackages)
        ) {
          addAll(item.paths, conflictedPaths);
          addAll(item.exactPackages, conflictedExactPackages);
          addAll(item.suffixPackages, conflictedSuffixPackages);
        }
      }
    }
  }

  return {
    perGroup,
    conflictedPaths,
    conflictedExactPackages,
    conflictedSuffixPackages,
  };
}

const CONFLICTED_ENTRY: NormalizedEntry = {
  chunkName: undefined,
  groupKind: "shared",
};

function makeResolveContext(options: ChunkGroupingOptions): ResolveContext {
  return {
    modulesDir: options.modulesDir ?? process.cwd(),
    resolve: options.resolve,
    conditions: new Set(options.conditions ?? DEFAULT_EXPORT_CONDITIONS),
    pkgJsonCache: new Map(),
  };
}

function indexGroups(
  groups: readonly ChunkGroup[],
  options: ChunkGroupingOptions,
): IndexedGroups {
  const prefix = options.prefix ?? "webui-";
  const entryChunk = options.entryChunk ?? false;
  const groupLazyPacks = options.groupLazyPacks ?? true;
  const ctx = makeResolveContext(options);

  const resolved = resolveGroups(groups, ctx);
  const byPath = new Map<string, NormalizedEntry>();
  const byExactPackage = new Map<string, NormalizedEntry>();
  const bySuffixPackage = new Map<string, NormalizedEntry>();

  for (let i = 0; i < groups.length; i++) {
    const group = groups[i]!;
    const entry: NormalizedEntry = {
      chunkName: resolveChunkName(group, prefix, entryChunk, groupLazyPacks),
      groupKind: group.kind,
    };
    const compKeys = resolved.perGroup[i]!;
    for (let j = 0; j < compKeys.length; j++) {
      const { paths, exactPackages, suffixPackages } = compKeys[j]!;
      for (let k = 0; k < paths.length; k++) {
        const key = paths[k]!;
        byPath.set(key, resolved.conflictedPaths.has(key) ? CONFLICTED_ENTRY : entry);
      }
      for (let k = 0; k < exactPackages.length; k++) {
        const key = exactPackages[k]!;
        byExactPackage.set(
          key,
          resolved.conflictedExactPackages.has(key) ? CONFLICTED_ENTRY : entry,
        );
      }
      for (let k = 0; k < suffixPackages.length; k++) {
        const key = suffixPackages[k]!;
        bySuffixPackage.set(
          key,
          resolved.conflictedSuffixPackages.has(key) ? CONFLICTED_ENTRY : entry,
        );
      }
    }
  }

  return {
    byPath,
    byExactPackage,
    bySuffixPackage,
    suffixPackageKeys: Array.from(bySuffixPackage.keys()),
  };
}

function matchUnresolvedPackageSuffix(normalizedId: string, specifier: string): boolean {
  const marker = `/node_modules/${specifier}`;
  if (!normalizedId.endsWith(marker)) {
    return false;
  }
  // Reject nested copies like `/app/node_modules/other/node_modules/@pkg/sub.js`.
  const prefix = normalizedId.slice(0, normalizedId.length - marker.length);
  return !prefix.includes("/node_modules/");
}

/**
 * Create a Rollup / Vite `output.manualChunks` function from WebUI's derived
 * route and lazy-pack component groups.
 *
 * Co-loaded components of each `<route>` coalesce into one chunk, shared
 * multi-route components coalesce by exact consumer set, and `<if lazy>`
 * pack components stay strictly isolated in per-pack lazy chunks.
 *
 * When configuring Rollup 4.35+ or Vite (Rollup), also set
 * `output.onlyExplicitManualChunks: true` alongside `manualChunks` so Rollup
 * does not implicitly merge a startup-shared helper into a named lazy chunk.
 */
export function createManualChunks(
  input: ChunkGroupsInput,
  options: ChunkGroupingOptions = {},
): ManualChunksFunction {
  const groups = extractGroups(input);
  const indexed = indexGroups(groups, options);
  const fallback = options.fallback;

  return function webuiManualChunks(id: string, meta?: ManualChunkMeta): string | undefined {
    const normalized = normalizeBundlerId(id);
    if (!normalized) {
      return fallback ? fallback(id, meta) : undefined;
    }

    const byPath = indexed.byPath.get(normalized);
    if (byPath !== undefined) {
      // Return directly (even when undefined) so fallback rules can never pull
      // entry, conflicted, or lazy-only WebUI components into an unrelated chunk.
      return byPath.chunkName;
    }

    const exact = indexed.byExactPackage.get(normalized);
    if (exact !== undefined) {
      return exact.chunkName;
    }

    if (indexed.suffixPackageKeys.length > 0) {
      for (let i = 0; i < indexed.suffixPackageKeys.length; i++) {
        const key = indexed.suffixPackageKeys[i]!;
        if (matchUnresolvedPackageSuffix(normalized, key)) {
          return indexed.bySuffixPackage.get(key)?.chunkName;
        }
      }
    }

    return fallback ? fallback(id, meta) : undefined;
  };
}

function groupPriority(kind: ChunkGroupKind): number {
  switch (kind) {
    case "lazy":
    case "lazy-shared":
      return 20;
    case "route":
    case "shared":
      return 10;
    case "entry":
      return 5;
  }
}

/**
 * Create a Rolldown / Vite 8 `output.codeSplitting` (or `output.advancedChunks`)
 * configuration object from WebUI's derived route and lazy-pack component groups.
 *
 * Each group uses an O(1) normalized module-ID predicate (no regular
 * expressions), gives `<if lazy>` groups higher priority than eager groups,
 * and defaults `includeDependenciesRecursively` to `false` so route chunks
 * cannot cross `<if lazy>` boundaries.
 */
export function createAdvancedChunks(
  input: ChunkGroupsInput,
  options: AdvancedChunksOptions = {},
): AdvancedChunksConfig {
  const groups = extractGroups(input);
  const prefix = options.prefix ?? "webui-";
  const entryChunk = options.entryChunk ?? false;
  const groupLazyPacks = options.groupLazyPacks ?? true;
  const includeDependenciesRecursively = options.includeDependenciesRecursively ?? false;
  const ctx = makeResolveContext(options);

  const resolved = resolveGroups(groups, ctx);
  const rules: AdvancedChunkGroup[] = [];
  for (let i = 0; i < groups.length; i++) {
    const group = groups[i]!;
    const name = resolveChunkName(group, prefix, entryChunk, groupLazyPacks);
    if (!name) {
      continue;
    }
    const pathSet = new Set<string>();
    const exactPackageSet = new Set<string>();
    const suffixPackageList: string[] = [];
    const compKeys = resolved.perGroup[i]!;
    for (let j = 0; j < compKeys.length; j++) {
      const { paths, exactPackages, suffixPackages } = compKeys[j]!;
      for (let k = 0; k < paths.length; k++) {
        const key = paths[k]!;
        if (!resolved.conflictedPaths.has(key)) {
          pathSet.add(key);
        }
      }
      for (let k = 0; k < exactPackages.length; k++) {
        const key = exactPackages[k]!;
        if (!resolved.conflictedExactPackages.has(key)) {
          exactPackageSet.add(key);
        }
      }
      for (let k = 0; k < suffixPackages.length; k++) {
        const key = suffixPackages[k]!;
        if (!resolved.conflictedSuffixPackages.has(key) && !suffixPackageList.includes(key)) {
          suffixPackageList.push(key);
        }
      }
    }
    if (pathSet.size === 0 && exactPackageSet.size === 0 && suffixPackageList.length === 0) {
      continue;
    }

    const test = (id: string): boolean => {
      const normalized = normalizeBundlerId(id);
      if (!normalized) {
        return false;
      }
      if (pathSet.has(normalized) || exactPackageSet.has(normalized)) {
        return true;
      }
      for (let p = 0; p < suffixPackageList.length; p++) {
        if (matchUnresolvedPackageSuffix(normalized, suffixPackageList[p]!)) {
          return true;
        }
      }
      return false;
    };

    rules.push({
      name,
      test,
      priority: groupPriority(group.kind),
      includeDependenciesRecursively,
    });
  }

  return { groups: rules };
}

/**
 * Compiler output accepted by bundler integration helpers: a `PreparedBuild`,
 * `BuildResult`, or parsed `webui build --metafile` JSON object.
 */
export type WebUIBundlerInput = {
  readonly chunkGroups?: readonly ChunkGroup[];
  readonly runtimeFeatures?: number;
};

/** Options for {@link createEsbuildOptions}. */
export interface EsbuildOptionsConfig {
  /**
   * Override derived `__WEBUI_DEV__` / `__WEBUI_FEATURES__` flags, or pass
   * `false` to opt out of automatic runtime defines entirely.
   */
  defines?: RuntimeDefinesOptions | false;
  /** Additional esbuild `define` entries merged after WebUI's runtime defines. */
  define?: Readonly<Record<string, string>>;
}

/** esbuild configuration fragment returned by {@link createEsbuildOptions}. */
export interface WebUIEsbuildOptions {
  define?: Record<string, string>;
}

/** Options for {@link createRolldownOptions}. */
export interface RolldownOptionsConfig extends AdvancedChunksOptions {
  /**
   * Override derived `__WEBUI_DEV__` / `__WEBUI_FEATURES__` flags, or pass
   * `false` to opt out of automatic runtime defines entirely.
   */
  defines?: RuntimeDefinesOptions | false;
  /** Additional Rolldown `define` entries merged after WebUI's runtime defines. */
  define?: Readonly<Record<string, string>>;
}

/** Rolldown configuration fragment returned by {@link createRolldownOptions}. */
export interface WebUIRolldownOptions {
  transform?: {
    define: Record<string, string>;
  };
  output: {
    codeSplitting: AdvancedChunksConfig;
  };
}

/** Options for {@link createViteConfig}. */
export interface ViteConfigOptions extends ChunkGroupingOptions {
  /**
   * Target Vite's Rollup output (`"rollup"`, default) or Vite 8 Rolldown
   * output (`"rolldown"`).
   */
  bundler?: "rollup" | "rolldown";
  /** Rolldown `includeDependenciesRecursively` when `bundler: "rolldown"`. */
  includeDependenciesRecursively?: boolean;
  /**
   * Override derived `__WEBUI_DEV__` / `__WEBUI_FEATURES__` flags, or pass
   * `false` to opt out of automatic runtime defines entirely.
   */
  defines?: RuntimeDefinesOptions | false;
  /** Additional Vite `define` entries merged after WebUI's runtime defines. */
  define?: Readonly<Record<string, string>>;
}

/** Minimal Vite plugin shape used by {@link createViteConfig} to derive `__WEBUI_DEV__` per command. */
export interface WebUIVitePlugin {
  name: string;
  config(
    userConfig: { readonly define?: Readonly<Record<string, unknown>> },
    env: { readonly command: string },
  ): { define: Record<string, string> } | undefined;
}

/** Vite configuration fragment returned by {@link createViteConfig}. */
export interface WebUIViteConfig {
  define?: Record<string, string>;
  plugins?: WebUIVitePlugin[];
  build: {
    rollupOptions?: {
      output: {
        onlyExplicitManualChunks: true;
        manualChunks: ManualChunksFunction;
      };
    };
    rolldownOptions?: {
      output: {
        codeSplitting: AdvancedChunksConfig;
      };
    };
  };
}

function buildAutoDefines(
  input: WebUIBundlerInput | RuntimeFeaturesInput | undefined,
  definesOption: RuntimeDefinesOptions | false | undefined,
  extraDefine: Readonly<Record<string, string>> | undefined,
): Record<string, string> | undefined {
  const base = definesOption === false
    ? undefined
    : createRuntimeDefines(input, definesOption);
  if (!base && !extraDefine) {
    return undefined;
  }
  return { ...base, ...extraDefine };
}

/**
 * Create an esbuild options fragment with compiler-derived `__WEBUI_DEV__` and
 * `__WEBUI_FEATURES__` defines auto-wired from a `PreparedBuild`, `BuildResult`,
 * or `--metafile` JSON object.
 *
 * Pass `{ defines: false }` to opt out of automatic runtime defines, or
 * `{ defines: { hydrate: true, ... } }` / `{ define: { ... } }` to override.
 */
export function createEsbuildOptions(
  input?: WebUIBundlerInput | RuntimeFeaturesInput,
  options: EsbuildOptionsConfig = {},
): WebUIEsbuildOptions {
  const define = buildAutoDefines(input, options.defines, options.define);
  return define ? { define } : {};
}

/**
 * Create a Rolldown options fragment combining auto-wired
 * {@link createRuntimeDefines} with {@link createAdvancedChunks}.
 *
 * Pass `{ defines: false }` to opt out of automatic runtime defines, or
 * `{ defines: { ... } }` / `{ define: { ... } }` to override.
 */
export function createRolldownOptions(
  input: WebUIBundlerInput,
  options: RolldownOptionsConfig = {},
): WebUIRolldownOptions {
  const { defines, define: extraDefine, ...chunkOptions } = options;
  const define = buildAutoDefines(input, defines, extraDefine);
  const codeSplitting = createAdvancedChunks(input, chunkOptions);
  return define
    ? { transform: { define }, output: { codeSplitting } }
    : { output: { codeSplitting } };
}

/**
 * Create a Vite configuration fragment combining auto-wired
 * {@link createRuntimeDefines} with WebUI route and lazy-pack chunk grouping
 * (`createManualChunks` for Rollup or `createAdvancedChunks` when
 * `bundler: "rolldown"`).
 *
 * Pass `{ defines: false }` to opt out of automatic runtime defines, or
 * `{ defines: { ... } }` / `{ define: { ... } }` to override.
 *
 * When neither `defines.development` nor `define.__WEBUI_DEV__` is explicitly
 * provided, the returned fragment includes a `webui:runtime-defines` plugin
 * that sets `__WEBUI_DEV__` from Vite's command (`serve` => `"true"`,
 * `build` => `"false"`). When composing with additional plugins, use Vite's
 * `mergeConfig(createViteConfig(prepared), { plugins: [...] })` or concatenate
 * `plugins: [...(fragment.plugins ?? []), ...myPlugins]` instead of replacing
 * `plugins`.
 */
export function createViteConfig(
  input: WebUIBundlerInput,
  options: ViteConfigOptions = {},
): WebUIViteConfig {
  const {
    bundler = "rollup",
    includeDependenciesRecursively,
    defines,
    define: extraDefine,
    ...chunkOptions
  } = options;
  const explicitDev =
    (defines !== false && defines?.development !== undefined) ||
    (extraDefine !== undefined && "__WEBUI_DEV__" in extraDefine);
  const explicitFeatures =
    (defines !== false &&
      defines !== undefined &&
      (defines.for !== undefined ||
        defines.rawHtml !== undefined ||
        defines.clientMount !== undefined ||
        defines.streaming !== undefined ||
        defines.conditions !== undefined ||
        defines.forms !== undefined ||
        defines.hydrate !== undefined)) ||
    (extraDefine !== undefined && "__WEBUI_FEATURES__" in extraDefine);
  const define = buildAutoDefines(input, defines, extraDefine);
  let plugins: WebUIVitePlugin[] | undefined;
  if (define && (!explicitDev || !explicitFeatures) && defines !== false) {
    // Keep production-safe `define` values (`__WEBUI_DEV__: "false"` and the
    // compiler-derived `__WEBUI_FEATURES__` mask) as static fallbacks even if a
    // caller overwrites `plugins`. During `vite serve`, enable dev diagnostics
    // and `RUNTIME_FEATURE_ALL` so live template edits (adding `<if>`/`<for>`)
    // work without restarting Vite, while preserving any explicit overrides.
    const defaultFeatures = define.__WEBUI_FEATURES__;
    plugins = [
      {
        name: "webui:runtime-defines",
        config(userConfig, env) {
          if (env.command !== "serve") {
            return undefined;
          }
          const next: Record<string, string> = {};
          if (!explicitDev) {
            const existingDev = userConfig.define?.__WEBUI_DEV__;
            if (existingDev === undefined || existingDev === "false") {
              next.__WEBUI_DEV__ = "true";
            }
          }
          if (!explicitFeatures) {
            const existingFeatures = userConfig.define?.__WEBUI_FEATURES__;
            if (existingFeatures === undefined || existingFeatures === defaultFeatures) {
              next.__WEBUI_FEATURES__ = String(RUNTIME_FEATURE_ALL);
            }
          }
          return Object.keys(next).length > 0 ? { define: next } : undefined;
        },
      },
    ];
  }
  const build = bundler === "rolldown"
    ? {
        rolldownOptions: {
          output: {
            codeSplitting: createAdvancedChunks(input, {
              ...chunkOptions,
              includeDependenciesRecursively,
            }),
          },
        },
      }
    : {
        rollupOptions: {
          output: {
            onlyExplicitManualChunks: true as const,
            manualChunks: createManualChunks(input, chunkOptions),
          },
        },
      };
  return {
    ...(define ? { define } : {}),
    ...(plugins ? { plugins } : {}),
    build,
  };
}
