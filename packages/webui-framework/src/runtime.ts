// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

export {
  getSSRState,
  releaseSSRBootstrapState,
  retainSSRState,
  startRuntime,
  withRouteLoaders,
  type ClientRegistrar,
  type RouteLoaders,
  type RuntimeOptions,
  type StyleInstaller,
} from './element.js';
export {
  clearTplCache,
  collectAotTemplates,
  getTplCacheSize,
} from './element/dom.js';
export {
  resolveCspNonce,
  trustedTypesPolicy,
  type TrustedTypesInstaller,
  type WebUITrustedTypesPolicy,
} from './trusted-types-policy.js';
