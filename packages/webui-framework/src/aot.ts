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
  AotElement,
  getAotTemplate,
  getSSRState,
  registerAotTemplates,
  retainSSRState,
  startRuntime,
  WebUIElement,
  type AotRuntimeOptions,
  type StyleInstaller,
} from './aot-element.js';
export { defineAotStaticHosts } from './aot-static-hosts.js';
export { attr, observable, type AttrOptions } from './decorators.js';
export { hydrationEnd, hydrationStart } from './lifecycle.js';
export { renderCompletion } from './render-completion-entry.js';
export { flush } from './render-scheduler.js';
export type { AotComponentSpec, ComponentStyles } from './aot-types.js';
