// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Opt-in render-completion entry (`@microsoft/webui-framework/render-completion.js`).
 *
 * Pass `renderCompletion` to `startRuntime({ renderCompletion })` to enable
 * `$whenRendered()` and render-work observation. Apps that never call
 * `$whenRendered()` omit this module and pay 0 bytes for `render-completion.ts`.
 */

export {
  installRenderCompletionRuntime as renderCompletion,
  installRenderCompletionRuntime,
  whenRendered,
} from './render-completion.js';
