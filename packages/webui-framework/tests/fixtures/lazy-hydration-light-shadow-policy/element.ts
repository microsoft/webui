// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import '@microsoft/webui-framework/lazy-hydration.js';
import { WebUIElement } from '@microsoft/webui-framework';

startRuntime({ staticHosts });

class LightOffscreenItem extends WebUIElement {
}
LightOffscreenItem.define('light-offscreen-item');
