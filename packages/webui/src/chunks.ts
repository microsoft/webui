// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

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

function collectComponentKeys(
  component: ChunkGroupComponent,
  modulesDir: string,
  pathsOut: string[],
  packagesOut: string[],
): void {
  if (component.file) {
    pathsOut.push(normalizePath(component.file));
  }
  if (component.module) {
    if (isRelativeSpecifier(component.module)) {
      const resolved = normalizePath(path.resolve(modulesDir, component.module));
      if (!pathsOut.includes(resolved)) {
        pathsOut.push(resolved);
      }
    } else if (path.isAbsolute(component.module)) {
      const normalized = normalizePath(component.module);
      if (!pathsOut.includes(normalized)) {
        pathsOut.push(normalized);
      }
    } else {
      packagesOut.push(normalizePath(component.module));
    }
  }
}

function indexGroups(
  groups: readonly ChunkGroup[],
  options: ChunkGroupingOptions,
): IndexedGroups {
  const prefix = options.prefix ?? "webui-";
  const modulesDir = options.modulesDir ?? process.cwd();
  const entryChunk = options.entryChunk ?? false;
  const groupLazyPacks = options.groupLazyPacks ?? true;

  const byPath = new Map<string, NormalizedEntry>();
  const byPackage = new Map<string, NormalizedEntry>();

  for (let i = 0; i < groups.length; i++) {
    const group = groups[i]!;
    const entry: NormalizedEntry = {
      chunkName: resolveChunkName(group, prefix, entryChunk, groupLazyPacks),
      groupKind: group.kind,
    };
    for (let j = 0; j < group.components.length; j++) {
      const paths: string[] = [];
      const packages: string[] = [];
      collectComponentKeys(group.components[j]!, modulesDir, paths, packages);
      for (let k = 0; k < paths.length; k++) {
        byPath.set(paths[k]!, entry);
      }
      for (let k = 0; k < packages.length; k++) {
        byPackage.set(packages[k]!, entry);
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
  const modulesDir = options.modulesDir ?? process.cwd();
  const entryChunk = options.entryChunk ?? false;
  const groupLazyPacks = options.groupLazyPacks ?? true;
  const includeDependenciesRecursively = options.includeDependenciesRecursively ?? false;

  const rules: AdvancedChunkGroup[] = [];
  for (let i = 0; i < groups.length; i++) {
    const group = groups[i]!;
    const name = resolveChunkName(group, prefix, entryChunk, groupLazyPacks);
    if (!name) {
      continue;
    }
    const pathSet = new Set<string>();
    const packageList: string[] = [];
    for (let j = 0; j < group.components.length; j++) {
      const paths: string[] = [];
      const packages: string[] = [];
      collectComponentKeys(group.components[j]!, modulesDir, paths, packages);
      for (let k = 0; k < paths.length; k++) {
        pathSet.add(paths[k]!);
      }
      for (let k = 0; k < packages.length; k++) {
        if (!packageList.includes(packages[k]!)) {
          packageList.push(packages[k]!);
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
