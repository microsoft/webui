// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * @microsoft/webui-framework — lightweight Web Component runtime with SSR hydration.
 *
 * Provides a reactive base class, decorators, and hydration utilities for
 * building Web Components that work with WebUI's server-side rendering pipeline.
 * Applications call startRuntime() after optional installers and component declarations.
 * Importing this API module does not install rendering or styling.
 *
 * @example
 * ```ts
 * import { WebUIElement, observable, attr } from '@microsoft/webui-framework';
 *
 * class MyCounter extends WebUIElement {
 *   @attr count = 0;
 *   @observable label = 'Count';
 * }
 * MyCounter.define('my-counter');
 * ```
 *
 * @packageDocumentation
 */

export { WebUIElement } from './element.js';
export { observable, attr } from './decorators.js';
export { flush } from './render-scheduler.js';
export { getSSRState, getTemplate, registerTemplateData, retainSSRState } from './template-registry.js';
export type { TemplateMeta } from './template-types.js';
export { hydrationStart, hydrationEnd } from './lifecycle.js';
export {
  resolveCspNonce,
  trustedTypesPolicy,
  type TrustedTypesInstaller,
  type WebUITrustedTypesPolicy,
} from './trusted-types-policy.js';
