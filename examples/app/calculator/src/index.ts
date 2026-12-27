// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { registerAotClient } from '../.webui/aot/entry.client.mjs';
/**
 * Calculator hydration entry point.
 *
 * The server pre-renders HTML with hydration markers via `webui build --plugin=webui`.
 * Registered custom elements hydrate through WebUI Framework. Scriptless
 * components remain SSR-only.
 */

window.addEventListener('webui:hydration-complete', logHydrationTiming);

function logHydrationTiming(): void {
  const total = performance.getEntriesByName('webui:hydrate:total', 'measure')[0];
  if (total) {
    console.log(`Calculator hydration complete in ${total.duration.toFixed(1)}ms`);
  }
}

// Side-effect imports — register custom elements and trigger hydration.
import './calc-app/calc-app.js';
import './calc-button/calc-button.js';

startRuntime({ client: registerAotClient, styles: linkStyles, staticHosts });

// Fallback: if hydration already completed before the listener, log now
if (performance.getEntriesByName('webui:hydrate:total', 'measure').length > 0) {
  logHydrationTiming();
}
