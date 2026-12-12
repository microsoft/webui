// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Opt-in dormant scriptless host runtime (`@microsoft/webui-framework/static-hosts.js`).
 *
 * Pass `staticHosts` to `startRuntime({ staticHosts })` when your application
 * uses scriptless components inside client routes or creates scriptless
 * templates dynamically on the client.
 */

export {
  installTemplateElementRuntime as staticHosts,
  installTemplateElementRuntime,
} from './static-host.js';
