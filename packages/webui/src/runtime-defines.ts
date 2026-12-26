// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/** `<for>` repeat hydration, updates, and keyed/positional reconciliation (`element/diff.ts`). */
export const RUNTIME_FEATURE_FOR = 1 << 0;
/** `{{{...}}}` raw HTML `Range` hydration and patching. */
export const RUNTIME_FEATURE_RAW_HTML = 1 << 1;
/** Client-side template cloning and wiring (`$wire`, `createStagingRoot`, `template-content.ts`). */
export const RUNTIME_FEATURE_CLIENT_MOUNT = 1 << 2;
/** Progressive streaming deferral and boundary activation hooks (`streaming-mode.ts`). */
export const RUNTIME_FEATURE_STREAMING = 1 << 3;
/** `<if>` conditional blocks and compiled condition evaluation (`template-conditions.ts`). */
export const RUNTIME_FEATURE_CONDITIONS = 1 << 4;
/** Build-time flagged pre-hydration form edit and caret selection preservation. */
export const RUNTIME_FEATURE_FORMS = 1 << 5;
/**
 * SSR markup hydration and marker-based DOM adoption (`$hydrate`, `element/markers.ts`, `template-layout.ts`).
 *
 * Note: callers passing hand-coded 6-bit numeric masks (or persisted masks from
 * older builds) must include `RUNTIME_FEATURE_HYDRATE` (`64`) when hydrating
 * server-rendered components, or regenerate metadata via `createRuntimeDefines(prepared)`.
 */
export const RUNTIME_FEATURE_HYDRATE = 1 << 6;
/** `<if lazy>` on-demand dynamic region loading hooks (`lazySlots`, `loadAotLazyBlock`). */
export const RUNTIME_FEATURE_LAZY = 1 << 7;
/** `w-hydrate` / `w-render` deferred hydration work-policy hooks (`lazy-hydration-contract.ts`). */
export const RUNTIME_FEATURE_WORK_POLICY = 1 << 8;

/** Bitmask enabling every built-in template-engine feature. */
export const RUNTIME_FEATURE_ALL =
  RUNTIME_FEATURE_FOR
  | RUNTIME_FEATURE_RAW_HTML
  | RUNTIME_FEATURE_CLIENT_MOUNT
  | RUNTIME_FEATURE_STREAMING
  | RUNTIME_FEATURE_CONDITIONS
  | RUNTIME_FEATURE_FORMS
  | RUNTIME_FEATURE_HYDRATE
  | RUNTIME_FEATURE_LAZY
  | RUNTIME_FEATURE_WORK_POLICY;

/**
 * Compiler output accepted by {@link createRuntimeDefines}: a `PreparedBuild`,
 * `BuildResult`, parsed `--metafile` JSON object, or raw feature bitmask number.
 */
export type RuntimeFeaturesInput =
  | number
  | { readonly runtimeFeatures?: number };

/** Declarative overrides for {@link createRuntimeDefines}. */
export interface RuntimeDefinesOptions {
  /** Emit `__WEBUI_DEV__: "true"` when `true`, `"false"` when `false` (default: `false`). */
  development?: boolean;
  /** Include `<for>` repeat reconciliation (`element/diff.ts`). */
  for?: boolean;
  /** Include `{{{...}}}` raw HTML `Range` patching. */
  rawHtml?: boolean;
  /** Include client-side template cloning (`$wire` / `template-content.ts`). */
  clientMount?: boolean;
  /** Include progressive streaming deferral hooks. */
  streaming?: boolean;
  /** Include `<if>` conditional evaluation (`template-conditions.ts`). */
  conditions?: boolean;
  /** Include pre-hydration form edit and caret selection preservation. */
  forms?: boolean;
  /** Include SSR markup hydration and marker-based DOM adoption (`$hydrate`, `element/markers.ts`, `template-layout.ts`). */
  hydrate?: boolean;
  /** Include `<if lazy>` on-demand dynamic region loading hooks. */
  lazy?: boolean;
  /** Include `w-hydrate` / `w-render` deferred hydration work-policy hooks. */
  workPolicy?: boolean;
}

function isFeaturesSource(
  value: RuntimeFeaturesInput | RuntimeDefinesOptions | undefined,
): value is RuntimeFeaturesInput {
  return typeof value === "number"
    || (typeof value === "object" && value !== null && "runtimeFeatures" in value);
}

function setBit(mask: number, bit: number, enabled: boolean | undefined): number {
  if (enabled === undefined) {
    return mask;
  }
  return enabled ? (mask | bit) : (mask & ~bit);
}

/**
 * Build bundler `define` replacements (`__WEBUI_DEV__` and `__WEBUI_FEATURES__`)
 * for Vite, Rollup, Rolldown, or esbuild so unused template-engine subsystems
 * (`<for>`, raw HTML, client mount `$wire`, streaming hooks, `<if>` conditions)
 * are dead-code-eliminated without changing application code.
 *
 * CSS strategy engines, dormant static hosts, and `$whenRendered()` are
 * pure-ESM opt-in options on `startRuntime(...)` and tree-shake automatically
 * without bundler defines.
 */
export function createRuntimeDefines(
  input?: RuntimeFeaturesInput | RuntimeDefinesOptions,
  overrides?: RuntimeDefinesOptions,
): Record<string, string> {
  let mask = RUNTIME_FEATURE_ALL;
  let options: RuntimeDefinesOptions | undefined = overrides;

  if (isFeaturesSource(input)) {
    const derived = typeof input === "number" ? input : input.runtimeFeatures;
    if (typeof derived === "number" && Number.isInteger(derived) && derived >= 0) {
      mask = derived & RUNTIME_FEATURE_ALL;
    }
  } else if (input !== undefined && input !== null) {
    options = overrides ? { ...input, ...overrides } : input;
  }

  if (options) {
    mask = setBit(mask, RUNTIME_FEATURE_FOR, options.for);
    mask = setBit(mask, RUNTIME_FEATURE_RAW_HTML, options.rawHtml);
    mask = setBit(mask, RUNTIME_FEATURE_CLIENT_MOUNT, options.clientMount);
    mask = setBit(mask, RUNTIME_FEATURE_STREAMING, options.streaming);
    mask = setBit(mask, RUNTIME_FEATURE_CONDITIONS, options.conditions);
    mask = setBit(mask, RUNTIME_FEATURE_FORMS, options.forms);
    mask = setBit(mask, RUNTIME_FEATURE_HYDRATE, options.hydrate);
    mask = setBit(mask, RUNTIME_FEATURE_LAZY, options.lazy);
    mask = setBit(mask, RUNTIME_FEATURE_WORK_POLICY, options.workPolicy);
  }

  return {
    __WEBUI_DEV__: options?.development ? "true" : "false",
    __WEBUI_FEATURES__: String(mask),
  };
}
