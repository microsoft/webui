// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Compile-time feature bitmask constants for `__WEBUI_FEATURES__`.
 *
 * When `__WEBUI_FEATURES__` is undefined (the backwards-compatible default),
 * every feature is enabled. Build tools (`webui app build`, `webui-press`, and
 * `createRuntimeDefines()` from `@microsoft/webui/build.js`) compute the exact
 * bitmask from the compiled `WebUIProtocol` so bundlers dead-code-eliminate
 * unused CSS strategies, render-completion tracking, `<for>` reconciliation,
 * raw HTML patching, client template cloning, streaming hooks, and dormant
 * static hosts with zero authoring changes.
 */

/** Document / Light DOM `<link>` stylesheet installation and `documentLinks`. */
export const FEATURE_CSS_LIGHT_LINK = 1 << 0;
/** Shadow DOM `<link>` promotion, FOUC guards, ResourceTiming, and template link staging. */
export const FEATURE_CSS_SHADOW_LINK = 1 << 1;
/** Inline `<style>` harvesting, capture-before-remove, and shared `CSSStyleSheet` promotion. */
export const FEATURE_CSS_STYLE = 1 << 2;
/** CSS Modules import-map installation and `import(..., { with: { type: 'css' } })`. */
export const FEATURE_CSS_MODULE = 1 << 3;
/** Any component CSS strategy (`FEATURE_CSS_LIGHT_LINK | SHADOW_LINK | STYLE | MODULE`). */
export const FEATURE_CSS_ANY =
  FEATURE_CSS_LIGHT_LINK |
  FEATURE_CSS_SHADOW_LINK |
  FEATURE_CSS_STYLE |
  FEATURE_CSS_MODULE;
/** `$whenRendered()` render-completion observer and `FinalizationRegistry` tracking. */
export const FEATURE_RENDER_COMPLETION = 1 << 4;
/** `<for>` repeat hydration, updates, and keyed/positional reconciliation (`element/diff.ts`). */
export const FEATURE_FOR = 1 << 5;
/** `{{{...}}}` raw HTML `Range` hydration and patching. */
export const FEATURE_RAW_HTML = 1 << 6;
/** Client-side template cloning and wiring (`$wire`, `createStagingRoot`, `template-content.ts`). */
export const FEATURE_CLIENT_MOUNT = 1 << 7;
/** Progressive streaming deferral and boundary activation hooks (`streaming-mode.ts`). */
export const FEATURE_STREAMING = 1 << 8;
/** Compiler-owned dormant `StaticTemplateHost` registration (`static-host.ts`). */
export const FEATURE_STATIC_HOSTS = 1 << 9;
/** `<if>` conditional blocks and compiled condition evaluation (`template-conditions.ts`). */
export const FEATURE_CONDITIONS = 1 << 10;

/** Bitmask with every built-in feature enabled (matches undefined `__WEBUI_FEATURES__`). */
export const FEATURE_ALL =
  FEATURE_CSS_ANY |
  FEATURE_RENDER_COMPLETION |
  FEATURE_FOR |
  FEATURE_RAW_HTML |
  FEATURE_CLIENT_MOUNT |
  FEATURE_STREAMING |
  FEATURE_STATIC_HOSTS |
  FEATURE_CONDITIONS;
