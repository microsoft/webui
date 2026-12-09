// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { readFileSync, realpathSync, statSync } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";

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
   * or custom bundler plugins). Return a resolved file path or module ID, or
   * `undefined` to use WebUI's built-in file and package `exports` resolution.
   */
  resolve?: (specifier: string, importerDir: string) => string | undefined | null;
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
  byPackage: Map<string, NormalizedEntry>;
  packageKeys: string[];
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

function stripModuleQuery(id: string): string {
  let end = id.length;
  const query = id.indexOf("?");
  if (query !== -1 && query < end) {
    end = query;
  }
  const hash = id.indexOf("#");
  if (hash !== -1 && hash < end) {
    end = hash;
  }
  return end === id.length ? id : id.slice(0, end);
}

function normalizeBundlerId(id: string): string | undefined {
  if (!id || id.charCodeAt(0) === 0) {
    return undefined;
  }
  let value = id;
  if (value.startsWith("\\\\?\\UNC\\")) {
    value = `//${value.slice("\\\\?\\UNC\\".length)}`;
  } else if (value.startsWith("\\\\?\\")) {
    value = value.slice("\\\\?\\".length);
  }
  const stripped = stripModuleQuery(value);
  if (!stripped) {
    return undefined;
  }
  return normalizePath(stripped);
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
  pkgJsonCache: Map<string, Record<string, unknown> | null>;
}

const SCRIPT_EXTENSIONS = ["ts", "tsx", "mts", "js", "jsx", "mjs", "cts", "cjs"] as const;
const PRIMARY_EXPORT_CONDITIONS = new Set([
  "browser",
  "module",
  "import",
  "development",
  "production",
  "default",
]);
const FALLBACK_EXPORT_CONDITIONS = new Set(["node", "require"]);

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

function pushFileAndRealpath(filePath: string, out: string[]): void {
  pushUnique(out, normalizePath(filePath));
  try {
    pushUnique(out, normalizePath(realpathSync(filePath)));
  } catch {
    // Keep the lexical normalized path when realpath is unavailable.
  }
}

function resolveFileOnDisk(targetPath: string, out: string[]): boolean {
  if (isExistingFile(targetPath)) {
    pushFileAndRealpath(targetPath, out);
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
      pushFileAndRealpath(candidate, out);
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
        pushFileAndRealpath(candidate, out);
        return true;
      }
    }
    for (let i = 0; i < SCRIPT_EXTENSIONS.length; i++) {
      const candidate = path.join(targetPath, `index.${SCRIPT_EXTENSIONS[i]!}`);
      if (isExistingFile(candidate)) {
        pushFileAndRealpath(candidate, out);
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

function collectExportTargets(match: ExportMatch, conditions: ReadonlySet<string>): string[] {
  const targets: string[] = [];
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
      if (target.startsWith("./")) {
        pushUnique(targets, target);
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

  return targets;
}

function resolvePackageDir(
  pkgDir: string,
  subpath: string,
  ctx: ResolveContext,
  out: string[],
): boolean {
  const pkg = readPackageJson(pkgDir, ctx.pkgJsonCache);
  let resolvedAny = false;

  if (pkg !== null && Object.prototype.hasOwnProperty.call(pkg, "exports") && pkg.exports !== undefined) {
    const match = matchExportEntry(pkg.exports, subpath);
    if (!match) {
      return false;
    }
    const primary = collectExportTargets(match, PRIMARY_EXPORT_CONDITIONS);
    for (let i = 0; i < primary.length; i++) {
      if (resolveFileOnDisk(path.resolve(pkgDir, primary[i]!), out)) {
        resolvedAny = true;
      }
    }
    if (!resolvedAny) {
      const fallback = collectExportTargets(match, FALLBACK_EXPORT_CONDITIONS);
      for (let i = 0; i < fallback.length; i++) {
        if (resolveFileOnDisk(path.resolve(pkgDir, fallback[i]!), out)) {
          resolvedAny = true;
        }
      }
    }
    return resolvedAny;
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
      if (resolveFileOnDisk(path.resolve(pkgDir, entryCandidates[i]!), out)) {
        resolvedAny = true;
      }
    }
    return resolvedAny;
  }

  if (pkg !== null && pkg.browser !== null && typeof pkg.browser === "object" && !Array.isArray(pkg.browser)) {
    const browserMap = pkg.browser as Record<string, unknown>;
    const mapped = browserMap[subpath] ?? browserMap[`${subpath}.js`];
    if (typeof mapped === "string") {
      if (resolveFileOnDisk(path.resolve(pkgDir, mapped), out)) {
        resolvedAny = true;
      }
    }
  }

  if (resolveFileOnDisk(path.resolve(pkgDir, subpath), out)) {
    resolvedAny = true;
  }
  return resolvedAny;
}

function resolvePackageOnDisk(specifier: string, ctx: ResolveContext, out: string[]): boolean {
  const clean = stripModuleQuery(specifier);
  const parsed = parsePackageSpecifier(clean);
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
        return resolvePackageDir(pkgDir, parsed.subpath, ctx, out);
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
    const resolved = req.resolve(clean);
    if (resolved) {
      pushFileAndRealpath(resolved, out);
      return true;
    }
  } catch {
    // Package is not installed on disk; fall back to specifier matching.
  }

  return false;
}

function collectComponentKeys(
  component: ChunkGroupComponent,
  ctx: ResolveContext,
  pathsOut: string[],
  packagesOut: string[],
): void {
  if (component.file) {
    const cleanFile = stripModuleQuery(component.file);
    if (!resolveFileOnDisk(cleanFile, pathsOut)) {
      pushUnique(pathsOut, normalizePath(cleanFile));
    }
  }
  if (component.module) {
    if (ctx.resolve) {
      const custom = ctx.resolve(component.module, ctx.modulesDir);
      if (custom) {
        const cleanCustom = stripModuleQuery(custom);
        if (!resolveFileOnDisk(cleanCustom, pathsOut)) {
          pushUnique(pathsOut, normalizePath(cleanCustom));
        }
      }
    }
    if (isRelativeSpecifier(component.module)) {
      const cleanRel = stripModuleQuery(component.module);
      const target = path.resolve(ctx.modulesDir, cleanRel);
      if (!resolveFileOnDisk(target, pathsOut)) {
        pushUnique(pathsOut, normalizePath(target));
      }
    } else if (path.isAbsolute(component.module)) {
      const cleanAbs = stripModuleQuery(component.module);
      if (!resolveFileOnDisk(cleanAbs, pathsOut)) {
        pushUnique(pathsOut, normalizePath(cleanAbs));
      }
    } else {
      resolvePackageOnDisk(component.module, ctx, pathsOut);
      pushUnique(packagesOut, normalizePath(stripModuleQuery(component.module)));
    }
  }
}

interface ClaimedComponentKeys {
  paths: string[];
  packages: string[];
}

interface ResolvedGroups {
  perGroup: ClaimedComponentKeys[][];
  conflictedPaths: Set<string>;
  conflictedPackages: Set<string>;
}

function resolveGroups(
  groups: readonly ChunkGroup[],
  ctx: ResolveContext,
): ResolvedGroups {
  const perGroup: ClaimedComponentKeys[][] = new Array(groups.length);
  const pathOwner = new Map<string, number>();
  const packageOwner = new Map<string, number>();
  const conflictedPaths = new Set<string>();
  const conflictedPackages = new Set<string>();

  for (let i = 0; i < groups.length; i++) {
    const group = groups[i]!;
    const compKeys: ClaimedComponentKeys[] = new Array(group.components.length);
    for (let j = 0; j < group.components.length; j++) {
      const paths: string[] = [];
      const packages: string[] = [];
      collectComponentKeys(group.components[j]!, ctx, paths, packages);
      compKeys[j] = { paths, packages };

      for (let k = 0; k < paths.length; k++) {
        const key = paths[k]!;
        const owner = pathOwner.get(key);
        if (owner === undefined) {
          pathOwner.set(key, i);
        } else if (owner !== i) {
          conflictedPaths.add(key);
        }
      }
      for (let k = 0; k < packages.length; k++) {
        const key = packages[k]!;
        const owner = packageOwner.get(key);
        if (owner === undefined) {
          packageOwner.set(key, i);
        } else if (owner !== i) {
          conflictedPackages.add(key);
        }
      }
    }
    perGroup[i] = compKeys;
  }

  // If any resolved path or specifier of a component conflicts across groups
  // (for example, an entry tag and a lazy tag sharing one facade file or two
  // package exports mapping to the same dist module), mark every alias of that
  // component conflicted so it falls back to normal bundler placement rather
  // than pulling unrelated siblings from a lazy or route chunk.
  if (conflictedPaths.size > 0 || conflictedPackages.size > 0) {
    for (let i = 0; i < perGroup.length; i++) {
      const compKeys = perGroup[i]!;
      for (let j = 0; j < compKeys.length; j++) {
        const item = compKeys[j]!;
        let hasConflict = false;
        for (let k = 0; k < item.paths.length; k++) {
          if (conflictedPaths.has(item.paths[k]!)) {
            hasConflict = true;
            break;
          }
        }
        if (!hasConflict) {
          for (let k = 0; k < item.packages.length; k++) {
            if (conflictedPackages.has(item.packages[k]!)) {
              hasConflict = true;
              break;
            }
          }
        }
        if (hasConflict) {
          for (let k = 0; k < item.paths.length; k++) {
            conflictedPaths.add(item.paths[k]!);
          }
          for (let k = 0; k < item.packages.length; k++) {
            conflictedPackages.add(item.packages[k]!);
          }
        }
      }
    }
  }

  return { perGroup, conflictedPaths, conflictedPackages };
}

const CONFLICTED_ENTRY: NormalizedEntry = {
  chunkName: undefined,
  groupKind: "shared",
};

function indexGroups(
  groups: readonly ChunkGroup[],
  options: ChunkGroupingOptions,
): IndexedGroups {
  const prefix = options.prefix ?? "webui-";
  const entryChunk = options.entryChunk ?? false;
  const groupLazyPacks = options.groupLazyPacks ?? true;
  const ctx: ResolveContext = {
    modulesDir: options.modulesDir ?? process.cwd(),
    resolve: options.resolve,
    pkgJsonCache: new Map(),
  };

  const resolved = resolveGroups(groups, ctx);
  const byPath = new Map<string, NormalizedEntry>();
  const byPackage = new Map<string, NormalizedEntry>();

  for (let i = 0; i < groups.length; i++) {
    const group = groups[i]!;
    const entry: NormalizedEntry = {
      chunkName: resolveChunkName(group, prefix, entryChunk, groupLazyPacks),
      groupKind: group.kind,
    };
    const compKeys = resolved.perGroup[i]!;
    for (let j = 0; j < compKeys.length; j++) {
      const { paths, packages } = compKeys[j]!;
      for (let k = 0; k < paths.length; k++) {
        const key = paths[k]!;
        byPath.set(key, resolved.conflictedPaths.has(key) ? CONFLICTED_ENTRY : entry);
      }
      for (let k = 0; k < packages.length; k++) {
        const key = packages[k]!;
        byPackage.set(key, resolved.conflictedPackages.has(key) ? CONFLICTED_ENTRY : entry);
      }
    }
  }

  return {
    byPath,
    byPackage,
    packageKeys: Array.from(byPackage.keys()),
  };
}

function matchPackageSpec(normalizedId: string, specifier: string): boolean {
  if (normalizedId === specifier) {
    return true;
  }
  const marker = `/node_modules/${specifier}`;
  return normalizedId.endsWith(marker);
}

/**
 * Create a Rollup / Vite `output.manualChunks` function from WebUI's derived
 * route and lazy-pack component groups.
 *
 * Co-loaded components of each `<route>` coalesce into one chunk, shared
 * multi-route components coalesce by exact consumer set, and `<if lazy>`
 * pack components stay strictly isolated in per-pack lazy chunks.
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
      // entry or lazy-only WebUI components into an unrelated chunk.
      return byPath.chunkName;
    }

    if (indexed.packageKeys.length > 0) {
      const exact = indexed.byPackage.get(normalized);
      if (exact !== undefined) {
        return exact.chunkName;
      }
      for (let i = 0; i < indexed.packageKeys.length; i++) {
        const key = indexed.packageKeys[i]!;
        if (matchPackageSpec(normalized, key)) {
          return indexed.byPackage.get(key)?.chunkName;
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
  const ctx: ResolveContext = {
    modulesDir: options.modulesDir ?? process.cwd(),
    resolve: options.resolve,
    pkgJsonCache: new Map(),
  };

  const resolved = resolveGroups(groups, ctx);
  const rules: AdvancedChunkGroup[] = [];
  for (let i = 0; i < groups.length; i++) {
    const group = groups[i]!;
    const name = resolveChunkName(group, prefix, entryChunk, groupLazyPacks);
    if (!name) {
      continue;
    }
    const pathSet = new Set<string>();
    const packageList: string[] = [];
    const compKeys = resolved.perGroup[i]!;
    for (let j = 0; j < compKeys.length; j++) {
      const { paths, packages } = compKeys[j]!;
      for (let k = 0; k < paths.length; k++) {
        const key = paths[k]!;
        if (!resolved.conflictedPaths.has(key)) {
          pathSet.add(key);
        }
      }
      for (let k = 0; k < packages.length; k++) {
        const key = packages[k]!;
        if (!resolved.conflictedPackages.has(key) && !packageList.includes(key)) {
          packageList.push(key);
        }
      }
    }
    if (pathSet.size === 0 && packageList.length === 0) {
      continue;
    }

    const test = (id: string): boolean => {
      const normalized = normalizeBundlerId(id);
      if (!normalized) {
        return false;
      }
      if (pathSet.has(normalized)) {
        return true;
      }
      for (let p = 0; p < packageList.length; p++) {
        if (matchPackageSpec(normalized, packageList[p]!)) {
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
