// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Opt-in render-completion entry (`@microsoft/webui-framework/render-completion.js`).
 *
 * Pass `installRenderCompletionRuntime` to `startMinimalRuntime({ renderCompletion })`
 * or import `whenRendered` directly when using minimal runtime composition.
 */

import { installWhenRenderedHook } from './render-completion-contract.js';
import { whenRendered } from './render-completion.js';

export { whenRendered } from './render-completion.js';

/** Install `$whenRendered()` support for minimal runtime builds. */
export function installRenderCompletionRuntime(): void {
  installWhenRenderedHook(whenRendered);
}
