// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { registerAotClient } from '#webui/aot/entry.client.mjs';
import { register as registerAppCounter } from '#webui/aot/components/app-counter.client.mjs';
import './app-counter/app-counter.js';

startRuntime({
  client: [registerAotClient, registerAppCounter],
  styles: linkStyles,
});
