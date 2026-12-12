// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '../../../src/runtime.js';
import { staticHosts } from '../../../src/static-hosts.js';
import '../../../src/lazy-hydration-entry.js';
import { WebUIElement } from '../../../src/index.js';

startRuntime({ staticHosts });

class LightOffscreenItem extends WebUIElement {
}
LightOffscreenItem.define('light-offscreen-item');
