// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Opt-in render-completion entry (`@microsoft/webui-framework/render-completion.js`).
 *
 * Pass `installRenderCompletionRuntime` to `startMinimalRuntime({ renderCompletion })`
 * or import `whenRendered` directly when using minimal runtime composition.
 * When using compile-time `__WEBUI_FEATURES__`, enable `FEATURE_RENDER_COMPLETION`
 * (`16`) so both `$whenRendered()` and render-work tracking are compiled in.
 */

import { fail } from './fail.js';
export { whenRendered } from './render-completion.js';

declare const __WEBUI_FEATURES__: number | undefined;

/** Verify `$whenRendered()` support is compiled into minimal runtime builds. */
export function installRenderCompletionRuntime(): void {
  if (typeof __WEBUI_FEATURES__ !== 'undefined' && !(__WEBUI_FEATURES__ & 16)) {
    fail('Render completion was stripped by __WEBUI_FEATURES__; include FEATURE_RENDER_COMPLETION (16).');
  }
}
