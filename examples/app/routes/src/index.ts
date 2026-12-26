// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { registerAotClient } from '../.webui/aot/entry.client.mjs';
import { loadRouteAotClient } from '../.webui/aot/routes.client.mjs';
/**
 * Routes example — nested routing with WebUI Framework.
 *
 * Route structure:
 *   / → routes-app (shell with nav)
 *     ./sections/:id → section-page (topics list)
 *       ./topics/:topicId → topic-page (lessons list)
 *         ./lessons/:lessonId → lesson-page (lesson content)
 */
import { WebUIRouter, routeBoundaries, viewTransitions } from '@microsoft/webui-delivery/router.js';
import { ndjson } from '@microsoft/webui-delivery/resources.js';

const router = new WebUIRouter();

// Listen for the framework's global hydration-complete event.
// NOTE: ES module imports are hoisted, so hydration may complete before
// this listener is registered. Check for the performance mark as a fallback.
window.addEventListener('webui:hydration-complete', onHydrationComplete);

function onHydrationComplete(): void {
  const total = performance.getEntriesByName('webui:hydrate:total', 'measure')[0];
  console.log(`Hydration complete in ${total?.duration.toFixed(1)}ms`);

  router.start({
    aotRoutes: loadRouteAotClient,
    transport: ndjson(),
    boundaries: routeBoundaries,
    transitions: viewTransitions,
    loaders: {
      'section-page': () => import('./section-page/section-page.js'),
      'topic-page': () => import('./topic-page/topic-page.js'),
    },
  });
}

// Side-effect imports — register custom elements and trigger hydration
import './routes-app/routes-app.js';

startRuntime({
  client: registerAotClient,
  aotRoutes: loadRouteAotClient,
  styles: linkStyles,
  staticHosts,
});

// Fallback: if hydration already completed before the listener, log now
if (performance.getEntriesByName('webui:hydrate:total', 'measure').length > 0) {
  onHydrationComplete();
}
