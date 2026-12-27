// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';
import { registerAotClient } from '../.webui/aot/entry.client.mjs';
import { loadRouteAotClient } from '../.webui/aot/routes.client.mjs';
/**
 * Contact-book-manager entry point — bootstraps WebUI Framework hydration
 * and the client-side router.
 */

import { routeBoundaries, viewTransitions } from '@microsoft/webui-delivery/router.js';
import { ndjson } from '@microsoft/webui-delivery/resources.js';
import { router } from './router.js';

// Shell component — eagerly loaded.
import './cb-app/cb-app.js';

startRuntime({ client: registerAotClient, aotRoutes: loadRouteAotClient, styles: linkStyles, staticHosts, renderCompletion });

// Listen for the framework's global hydration-complete event.
window.addEventListener('webui:hydration-complete', onHydrationComplete);

function onHydrationComplete(): void {
  const total = performance.getEntriesByName('webui:hydrate:total', 'measure')[0];
  console.log(`Hydration complete in ${total?.duration.toFixed(1)}ms`);

  // Start router AFTER hydration — shadow roots are ready.
  // Page components use lazy loaders for code-split navigation.
  router.start({
    aotRoutes: loadRouteAotClient,
    transport: ndjson(),
    boundaries: routeBoundaries,
    transitions: viewTransitions,
    loaders: {
      'cb-contact-detail': () => import('./organisms/cb-contact-detail/cb-contact-detail.js'),
      'cb-contact-form': () => import('./organisms/cb-contact-form/cb-contact-form.js'),
    },
  });
}

// Fallback: if hydration already completed before the listener, log now
if (performance.getEntriesByName('webui:hydrate:total', 'measure').length > 0) {
  onHydrationComplete();
}
