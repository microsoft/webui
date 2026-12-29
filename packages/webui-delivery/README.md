# @microsoft/webui-delivery

Templates, styles, and fresh state for [WebUI](https://microsoft.github.io/webui)
navigation. Delivery never imports a renderer or starts routing on import.

```bash
npm install @microsoft/webui-delivery
```

| Entry | Use |
| --- | --- |
| `router.js` | Server-authoritative navigation and optional route policies |
| `router/preload.js` | Prepare link intent before dynamically importing `router.js` |
| `resources.js` | Shared JSON/NDJSON transport and resource registration |
| `sw-shards.js` | Standalone Service Worker manager for opt-in route-split protocol shards (`createShardedProtocol`, `isPrefetchRequest`, `isMissingShardError`) |

Lazy `<if lazy>` regions do not use this package: the build compiles them into
code-split `aot/lazy/*.client.mjs` ES modules registered by each owning
component module (`aot/components/<owner>.client.mjs`, or `aot/entry.client.mjs`
when inlined into entry) and loaded automatically by `@microsoft/webui-framework`.

## Routing

```typescript
import { WebUIRouter } from '@microsoft/webui-delivery/router.js';

export const router = new WebUIRouter();
router.start();
```

The default requests JSON. Select and configure optional features once in
`start()`, not in the constructor:

```typescript
import {
  WebUIRouter, navigationCache, routeActions, routePreload,
  routeBoundaries, viewTransitions,
} from '@microsoft/webui-delivery/router.js';
import { ndjson } from '@microsoft/webui-delivery/resources.js';

const router = new WebUIRouter();
router.start({
  transport: ndjson(),
  cache: navigationCache({ maxEntries: 20, staleTime: 10_000 }),
  actions: routeActions(),
  preload: routePreload(),
  boundaries: routeBoundaries,
  transitions: viewTransitions,
  loaders: { 'settings-page': () => import('./settings-page.js') },
});
```

Selected listeners and transport implementations are ready at startup.
With WebUI Light DOM and `--css link`, navigation waits for the destination's
document stylesheets; revisits reuse loaded sheets without a host workaround.
Application component modules load on demand. Calling `start()` again while
active is an error; use `destroy()` before restarting. Do not mutate loader maps
after startup. For pre-hydration intent loading, statically import `routePreload`
from `@microsoft/webui-delivery/router/preload.js` so the router can stay in a
separate chunk. Call the policy's `prepare()` before activation and pass it to
`start()` after `import('@microsoft/webui-delivery/router.js')`.

`navigationCache({ maxBytes })` defaults to a 4 MiB estimated decoded-data
budget in addition to its entry limit. This is not exact heap usage. It covers
preloads and streamed state; oversized responses render without being cached.
`maxBytes: 0` disables retention, including preloads.

## Transports

The request deadline defaults to 10 seconds, including a deferred state tail.
`ndjson(maxRecordBytes?)` defaults to 256 KiB per record. JSON-only applications
do not ship the decoder when bundled with tree-shaking.

With the framework runtime started, native WebUI routes support both transports
under [Trusted Types enforcement](https://microsoft.github.io/webui/build/hydration#trusted-types)
alongside the normal nonce-based CSP.

See the [Routing guide](https://microsoft.github.io/webui/build/routing)
for HTML declarations, initialization ordering, server APIs, and cancellation.
