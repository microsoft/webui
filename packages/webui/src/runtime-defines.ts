// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/** Document / Light DOM `<link>` stylesheet installation and `documentLinks`. */
export const RUNTIME_FEATURE_CSS_LIGHT_LINK = 1 << 0;
/** Shadow DOM `<link>` promotion, FOUC guards, ResourceTiming, and template link staging. */
export const RUNTIME_FEATURE_CSS_SHADOW_LINK = 1 << 1;
/** Inline `<style>` harvesting, capture-before-remove, and shared `CSSStyleSheet` promotion. */
export const RUNTIME_FEATURE_CSS_STYLE = 1 << 2;
/** CSS Modules import-map installation and `import(..., { with: { type: 'css' } })`. */
export const RUNTIME_FEATURE_CSS_MODULE = 1 << 3;
/** `$whenRendered()` render-completion observer and `FinalizationRegistry` tracking. */
export const RUNTIME_FEATURE_RENDER_COMPLETION = 1 << 4;
/** `<for>` repeat hydration, updates, and keyed/positional reconciliation (`element/diff.ts`). */
export const RUNTIME_FEATURE_FOR = 1 << 5;
/** `{{{...}}}` raw HTML `Range` hydration and patching. */
export const RUNTIME_FEATURE_RAW_HTML = 1 << 6;
/** Client-side template cloning and wiring (`$wire`, `createStagingRoot`, `template-content.ts`). */
export const RUNTIME_FEATURE_CLIENT_MOUNT = 1 << 7;
/** Progressive streaming deferral and boundary activation hooks (`streaming-mode.ts`). */
export const RUNTIME_FEATURE_STREAMING = 1 << 8;
/** Compiler-owned dormant `StaticTemplateHost` registration (`static-host.ts`). */
export const RUNTIME_FEATURE_STATIC_HOSTS = 1 << 9;
/** `<if>` conditional blocks and compiled condition evaluation (`template-conditions.ts`). */
export const RUNTIME_FEATURE_CONDITIONS = 1 << 10;

/** Bitmask enabling every built-in browser runtime feature. */
export const RUNTIME_FEATURE_ALL =
  RUNTIME_FEATURE_CSS_LIGHT_LINK
  | RUNTIME_FEATURE_CSS_SHADOW_LINK
  | RUNTIME_FEATURE_CSS_STYLE
  | RUNTIME_FEATURE_CSS_MODULE
  | RUNTIME_FEATURE_RENDER_COMPLETION
  | RUNTIME_FEATURE_FOR
  | RUNTIME_FEATURE_RAW_HTML
  | RUNTIME_FEATURE_CLIENT_MOUNT
  | RUNTIME_FEATURE_STREAMING
  | RUNTIME_FEATURE_STATIC_HOSTS
  | RUNTIME_FEATURE_CONDITIONS;

const CSS_ALL_BITS =
  RUNTIME_FEATURE_CSS_LIGHT_LINK
  | RUNTIME_FEATURE_CSS_SHADOW_LINK
  | RUNTIME_FEATURE_CSS_STYLE
  | RUNTIME_FEATURE_CSS_MODULE;

/** CSS strategy preset accepted by {@link createRuntimeDefines}. */
export type RuntimeCssPreset =
  | "all"
  | "none"
  | "light-link"
  | "link"
  | "style"
  | "module";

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
  /** Override which CSS delivery engines remain in the bundle. */
  css?: RuntimeCssPreset;
  /** Include `$whenRendered()` / `render-completion.ts` tracking. */
  renderCompletion?: boolean;
  /** Include `<for>` repeat reconciliation (`element/diff.ts`). */
  for?: boolean;
  /** Include `{{{...}}}` raw HTML `Range` patching. */
  rawHtml?: boolean;
  /** Include client-side template cloning (`$wire` / `template-content.ts`). */
  clientMount?: boolean;
  /** Include progressive streaming deferral hooks. */
  streaming?: boolean;
  /** Include dormant `StaticTemplateHost` registration (`static-host.ts`). */
  staticHosts?: boolean;
  /** Include `<if>` conditional evaluation (`template-conditions.ts`). */
  conditions?: boolean;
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

function cssBitsForPreset(preset: RuntimeCssPreset): number {
  switch (preset) {
    case "all":
      return CSS_ALL_BITS;
    case "none":
      return 0;
    case "light-link":
      return RUNTIME_FEATURE_CSS_LIGHT_LINK;
    case "link":
      return RUNTIME_FEATURE_CSS_LIGHT_LINK | RUNTIME_FEATURE_CSS_SHADOW_LINK;
    case "style":
      return RUNTIME_FEATURE_CSS_STYLE;
    case "module":
      return RUNTIME_FEATURE_CSS_MODULE;
  }
}

/**
 * Build bundler `define` replacements (`__WEBUI_DEV__` and `__WEBUI_FEATURES__`)
 * for Vite, Rollup, Rolldown, or esbuild so unused CSS strategy engines,
 * `$whenRendered()` tracking, and unused template runtime subsystems are
 * dead-code-eliminated without changing application code.
 *
 * Accepts either a compiler result (`PreparedBuild`, `BuildResult`, parsed
 * `--metafile`, or numeric bitmask) with optional overrides, or a standalone
 * {@link RuntimeDefinesOptions} object.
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
  } else if (input !== undefined) {
    options = input;
  }

  if (options) {
    if (options.css !== undefined) {
      mask = (mask & ~CSS_ALL_BITS) | cssBitsForPreset(options.css);
    }
    mask = setBit(mask, RUNTIME_FEATURE_RENDER_COMPLETION, options.renderCompletion);
    mask = setBit(mask, RUNTIME_FEATURE_FOR, options.for);
    mask = setBit(mask, RUNTIME_FEATURE_RAW_HTML, options.rawHtml);
    mask = setBit(mask, RUNTIME_FEATURE_CLIENT_MOUNT, options.clientMount);
    mask = setBit(mask, RUNTIME_FEATURE_STREAMING, options.streaming);
    mask = setBit(mask, RUNTIME_FEATURE_STATIC_HOSTS, options.staticHosts);
    mask = setBit(mask, RUNTIME_FEATURE_CONDITIONS, options.conditions);
  }

  return {
    __WEBUI_DEV__: options?.development ? "true" : "false",
    __WEBUI_FEATURES__: String(mask),
  };
}
