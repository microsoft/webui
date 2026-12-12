// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import './demo-shell/demo-shell.js';

startRuntime({ styles: linkStyles });

window.addEventListener('webui:hydration-complete', () => {
  // eslint-disable-next-line no-console
  console.log('[demo-shell] hydration complete');
});
