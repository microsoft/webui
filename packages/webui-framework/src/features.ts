// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Compile-time template feature bitmask constants for `__WEBUI_FEATURES__`.
 *
 * CSS strategy runtimes (`styles/*`), `$whenRendered()` (`render-completion.js`),
 * and dormant scriptless hosts (`static-hosts.js`) are tree-shaken by pure ES
 * module imports via `startRuntime(options?)` with zero bundler defines.
 *
 * `__WEBUI_FEATURES__` additionally dead-code-eliminates unused template-engine
 * subsystems inside `template-element.ts` when supplied by `webui app build` or
 * `createRuntimeDefines()`. When undefined, all 7 template features are enabled.
 */

/** `<for>` repeat hydration, updates, and keyed/positional reconciliation (`element/diff.ts`). */
export const FEATURE_FOR = 1 << 0;
/** `{{{...}}}` raw HTML `Range` hydration and patching. */
export const FEATURE_RAW_HTML = 1 << 1;
/** Client-side template cloning and wiring (`$wire`, `createStagingRoot`, `template-content.ts`). */
export const FEATURE_CLIENT_MOUNT = 1 << 2;
/** Progressive streaming deferral and boundary activation hooks (`streaming-mode.ts`). */
export const FEATURE_STREAMING = 1 << 3;
/** `<if>` conditional blocks and compiled condition evaluation (`template-conditions.ts`). */
export const FEATURE_CONDITIONS = 1 << 4;
/** Build-time flagged pre-hydration form edit and caret selection preservation. */
export const FEATURE_FORMS = 1 << 5;
/** SSR markup hydration and marker-based DOM adoption (`$hydrate`, `element/markers.ts`, `template-layout.ts`). */
export const FEATURE_HYDRATE = 1 << 6;
/** `<if lazy>` on-demand dynamic region loading hooks (`lazySlots`, `loadAotLazyBlock`). */
export const FEATURE_LAZY = 1 << 7;
/** `w-hydrate` / `w-render` deferred hydration work-policy hooks (`lazy-hydration-contract.ts`). */
export const FEATURE_WORK_POLICY = 1 << 8;

/** Bitmask with every built-in template feature enabled (matches undefined `__WEBUI_FEATURES__`). */
export const FEATURE_ALL =
  FEATURE_FOR |
  FEATURE_RAW_HTML |
  FEATURE_CLIENT_MOUNT |
  FEATURE_STREAMING |
  FEATURE_CONDITIONS |
  FEATURE_FORMS |
  FEATURE_HYDRATE |
  FEATURE_LAZY |
  FEATURE_WORK_POLICY;
