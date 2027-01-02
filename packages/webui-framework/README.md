# `@microsoft/webui-framework`

Web Component runtime for WebUI applications. Use `WebUIElement`, `@observable`,
and `@attr` to add interactive behavior to server-rendered or client-created
components.

See the [Interactivity Guide](https://microsoft.github.io/webui/learn/interactivity)
for the complete authoring reference, or the [agent reference](https://microsoft.github.io/webui/ai.md)
for AI-assisted application development.

## Install

```bash
pnpm add @microsoft/webui-framework
```

Enable decorators in your TypeScript configuration:

```json
{
  "compilerOptions": {
    "experimentalDecorators": true,
    "useDefineForClassFields": false
  }
}
```

## Author a component

Place the component's HTML, optional CSS, and TypeScript in the same directory.
Import its TypeScript module from your application entry.

### `counter-card.ts`

```typescript
import { WebUIElement, attr, observable } from '@microsoft/webui-framework';

export class CounterCard extends WebUIElement {
  @attr label = 'Clicks';
  @observable count = 0;

  increment(): void {
    this.count += 1;
  }
}

CounterCard.define('counter-card');
```

### `counter-card.html`

```html
<p>{{label}}: {{count}}</p>
<button @click="{increment()}">Increment</button>
```

Start the runtime once in your application entry:

```typescript
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import './counter-card.js';

startRuntime();
```

Use the component in a page:

```html
<counter-card label="Taps"></counter-card>
```

Build templates with the WebUI plugin and bundle your application's browser
entry:

```bash
webui build ./src --out ./dist --plugin=webui
```

Seed initial reactive values in server state so the first render matches the
component. Add a TypeScript class only when a component needs event handlers,
lifecycle code, or imperative behavior. HTML-only components need no class.
See [Components](https://microsoft.github.io/webui/learn/components/)
and [State management](https://microsoft.github.io/webui/learn/state-management/).

## Component API

| API | Purpose |
|---|---|
| `@observable` | Reactive state read or changed by TypeScript |
| `@attr` | Reactive state reflected to an HTML attribute |
| `static define(tagName)` | Register the class as a custom element |
| `$emit(name, detail?)` | Dispatch a bubbling, composed custom event |
| `$flush()` / `flush()` | Synchronously commit pending batched template updates and cascading WebUI descendant updates in enqueue order (no `renderCompletion` required; does not wait for `<if lazy>`, stylesheets, or deferred hydration) |
| `$whenRendered(callback?)` | Await pending DOM updates and affected WebUI descendants (survives synchronous connected DOM moves; with a callback, runs only while the same connection stays active and resolves `undefined` on cancel) |
| `$whenHydrated(callback?)` | Opt-in (`@microsoft/webui-framework/hydration.js`): passively await custom-element upgrade and initial hydration/mount without forcing deferred hydration (also exported as standalone `whenHydrated(el, callback?)`) |
| `<property>Changed(oldValue, newValue)` | Respond to initial and subsequent reactive property values |
| `protected mountedCallback(): void \| (() => void)` | Post-hydration symmetric connect hook (runs once hydrated on initial mount and every reconnect; may return a per-connection cleanup function) |
| `protected unmountedCallback()` | Paired per-connection teardown hook (runs on disconnect or `$destroy()` only when `mountedCallback()` ran; never unpaired on pre-hydration detach) |
| `$signal` | Lazy per-connection `AbortSignal` (allocated on first connected read; aborted on disconnect/`$destroy()`; pre-aborted while detached) |
| `protected hydratedCallback()` | Run once per instance when this component's DOM and refs are first ready (before the first `mountedCallback()`) |
| `$hydratedFromSSR` | Read-only boolean: `true` if initial mount hydrated SSR DOM (eager, deferred, or streamed), `false` for client-created mounts |

Use `mountedCallback()` for connection-scoped setup (listeners via
`{ signal: this.$signal }`, observers via a returned cleanup function, or paired
`unmountedCallback()`), and `hydratedCallback()` only for strictly
once-per-instance work. Native `connectedCallback()`, `disconnectedCallback()`,
and `connectedMoveCallback()` remain standard unwrapped platform callbacks.

## Post-render DOM work

Reactive assignments request rendering automatically. Await completion when
subsequent code needs the updated DOM:

```typescript
this.showAction = true;
await this.$whenRendered();
this.actionButton.focus(); // w-ref="{actionButton}" on the conditional button
```

Call it after mounting. It includes affected WebUI
descendants and activated lazy regions, not unrelated future work or paint.
By default, disconnect or destruction abandons pending waits without rejection
or resuming post-await code, even after reconnect, and calls while disconnected
are also abandoned. Routine teardown needs no caller-side `try/catch`,
connection checks, revision counters, or scheduling workarounds. Cancelled or
moved captured descendant work also abandons the affected wait. For async methods whose caller awaits a result or `try/finally` cleanup, pass
a callback to `this.$whenRendered(() => { ... })`: WebUI runs it only while
the same connection remains active (no manual `isConnected` checks) and
otherwise skips it and resolves `undefined`. Genuine failures still reject;
handle them at the application's error boundary. Already-settled plain promises
cannot be cancelled retroactively, and focus intent remains application policy.
See
[Wait for affected rendering](https://microsoft.github.io/webui/learn/interactivity#wait-for-affected-rendering)
for the full contract and template example.

When synchronous code needs the updated DOM immediately in the same turn (for
example layout measurement or synchronous focus without `<if lazy>` or
stylesheet waits), call `this.$flush()` or `flush()` from
`@microsoft/webui-framework` - no `renderCompletion` setup is required.

The removal of `$update(path?)`, `$flushUpdates()`, and lazy `$rendered()` is
an intentional breaking change. Reactive assignments request rendering,
`$whenRendered()` observes asynchronous completion (including lazy regions and
stylesheets), and `$flush()` / `flush()` provides synchronous commit for
pending batched updates and affected descendants. See
[Migrating render calls](https://microsoft.github.io/webui/learn/interactivity#migrating-render-calls)
for existing applications.

For `<if lazy>` regions, each owning compiled client module (including
`aot/entry.client.mjs` for entry components) automatically registers its lazy
region loaders and scripts before `startRuntime()`. Setting the condition state
loads the region at high priority immediately; use `void this.$prefetch(path?)`
on hover or focus for optional speculative warming after `window` `load`. See
[Lazy UI](https://microsoft.github.io/webui/learn/lazy).

For high-frequency token or log streaming, import `createStreamText()` from
`@microsoft/webui-framework/stream-text.js` (0 B when unused) to coalesce
incoming deltas into one `Text.appendData()` write per animation frame while
preserving active user text selection. See
[Streaming Text](https://microsoft.github.io/webui/learn/interactivity#streaming-text-stream-textjs).

## Application guides

- [Localized messages](https://microsoft.github.io/webui/build/integrations/node#localized-messages):
  supply release-pinned translations with `configureI18n`, `prepareI18n` and
  `collectI18n` from `@microsoft/webui-framework/i18n.js`. See `examples/app/i18n`.
- [Template directives](https://microsoft.github.io/webui/learn/directives/):
  conditions, keyed lists, events, and DOM refs.
- [Hydration](https://microsoft.github.io/webui/build/hydration):
  lazy and interaction hydration, streaming setup, and Trusted Types.
- [Routing](https://microsoft.github.io/webui/build/routing):
  navigation and route-scoped state.
- [Performance](https://microsoft.github.io/webui/build/performance):
  application budgets, batching, and measurement.
- [CLI reference](https://microsoft.github.io/webui/reference/cli/):
  build options, CSS delivery, and component assets.

For runnable applications, see `examples/app/todo-webui`,
`examples/app/contact-book-manager`, and `examples/app/commerce`.
