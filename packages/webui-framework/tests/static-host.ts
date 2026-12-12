// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Shared fixture bootstrap for scriptless dormant-host tests.
 *
 * These fixtures intentionally have no `element.ts`; importing the framework
 * runtime entry proves they do not need empty component stubs.
 */

import { startRuntime } from '../src/runtime.js';
import { linkStyles } from '../src/styles/link.js';
import { inlineStyles } from '../src/styles/style.js';
import { moduleStyles } from '../src/styles/module.js';
import { staticHosts } from '../src/static-hosts.js';

startRuntime({ styles: [linkStyles, inlineStyles, moduleStyles], staticHosts });
