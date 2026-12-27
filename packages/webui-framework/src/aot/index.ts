// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * `@microsoft/webui-framework/aot.js` — thin public application runtime for
 * Build-time AOT Client JS (`--emit-js-client` / `emitJsClient: true`).
 *
 * Exports the same authored component API (`WebUIElement`, `observable`,
 * `attr`, `startRuntime`, `renderCompletion`, `getSSRState`, `retainSSRState`)
 * without bundling the generic JSON `TemplateMeta` interpreter.
 */

export {
  getSSRState,
  retainSSRState,
  startRuntime,
  WebUIElement,
  type ClientRegistrar,
  type RuntimeOptions,
  type StyleInstaller,
} from './element.js';
export { staticHosts } from './static-hosts.js';
export { attr, observable, type AttrOptions } from '../decorators.js';
export { hydrationEnd, hydrationStart } from '../lifecycle.js';
export { renderCompletion } from '../render-completion-entry.js';
export { flush } from '../render-scheduler.js';
export {
  resolveCspNonce,
  trustedTypesPolicy,
  type TrustedTypesInstaller,
  type WebUITrustedTypesPolicy,
} from '../trusted-types-policy.js';
export type { ComponentStyles } from './types.js';
