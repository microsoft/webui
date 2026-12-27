// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { inlineStyles } from '@microsoft/webui-framework/styles/style.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { register as registerStreamingPage } from '../.webui/aot/components/streaming-page.client.mjs';
import { register as registerMessageComposer } from '../.webui/aot/components/message-composer.client.mjs';
import { register as registerFeedItem } from '../.webui/aot/components/feed-item.client.mjs';
/**
 * Streaming priority-hydration entry point.
 *
 * The entry renders one `<streaming-page>` whose component template suspends
 * at priority-ordered runtime boundaries:
 *
 * 1. The weather boundary commits first. It carries no server data, so it is
 *    the cheapest checkpoint on the page — `weather-panel` hydrates while the
 *    response is still open and immediately fetches its own forecast, which
 *    then overlaps the rest of the stream.
 * 2. The composer boundary (`message-composer`) commits next and must be
 *    interactive before `DOMContentLoaded`, while the response is still open.
 * 3. Three feed boundaries commit afterward, each with its own `feed-item`
 *    islands, before the parent page component emits its tail and completes.
 *
 * The component modules import `@microsoft/webui-framework`, which no longer
 * installs the streaming coordinator on its own. This entry imports
 * `./streaming-init.js` (calling `startStreaming(...)` from
 * `@microsoft/webui-framework/streaming-runtime.js`) first — before those
 * component side-effect imports — so the coordinator is installed and the
 * streaming gate is open before any authored `.define()` runs.
 */

// Install the streaming coordinator before component imports so the gate is
// open before their `.define()` calls run.
import './streaming-init.js';

window.addEventListener('webui:hydration-complete', logHydrationTiming);

function logHydrationTiming(): void {
  const total = performance.getEntriesByName('webui:hydrate:total', 'measure')[0];
  if (total) {
    console.log(`Streaming hydration complete in ${total.duration.toFixed(1)}ms`);
  }
}

// Side-effect imports — register custom elements and trigger hydration.
// `weather-panel` is deliberately absent: it is an island whose `<script>`
// lives inside its own boundary, so its code is fetched when that chunk
// reaches the parser rather than being bundled into this critical entry.
import './message-composer/message-composer.js';
import './feed-item/feed-item.js';

startRuntime({
  client: [registerStreamingPage, registerMessageComposer, registerFeedItem],
  styles: inlineStyles,
  staticHosts,
});

// Fallback: if hydration already completed before the listener attached,
// log now instead of missing the event.
if (performance.getEntriesByName('webui:hydrate:total', 'measure').length > 0) {
  logHydrationTiming();
}
