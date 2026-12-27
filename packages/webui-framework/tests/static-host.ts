// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Shared fixture bootstrap for scriptless dormant-host tests.
 *
 * These fixtures intentionally have no `element.ts`; importing the framework
 * runtime entry proves they do not need empty component stubs.
 */

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { inlineStyles } from '@microsoft/webui-framework/styles/style.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';

startRuntime({ styles: inlineStyles, staticHosts });
