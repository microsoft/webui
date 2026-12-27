// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * @microsoft/webui-framework — lightweight AOT Web Component runtime with SSR hydration.
 *
 * Applications import component decorators and base class here, then start
 * hydration explicitly via `@microsoft/webui-framework/runtime.js`.
 * Importing this API module does not install rendering or styling.
 */

export { WebUIElement, getSSRState, retainSSRState } from './element.js';
export { observable, attr, type AttrOptions } from './decorators.js';
export { flush } from './render-scheduler.js';
export { hydrationStart, hydrationEnd } from './lifecycle.js';
export type { ComponentStyles } from './element/aot-types.js';
export {
  resolveCspNonce,
  trustedTypesPolicy,
  type TrustedTypesInstaller,
  type WebUITrustedTypesPolicy,
} from './trusted-types-policy.js';
