---
title: "Interactivity"
description: "Add component behavior with WebUIElement, reactive properties, template events, refs, and hydration-safe lifecycle hooks."
---

# Interactivity

Add a TypeScript or JavaScript file when a component needs event handlers,
browser APIs, or client-owned state. Its HTML and CSS stay in paired files;
the optional `@microsoft/webui-framework` runtime connects that behavior to
server-rendered content.

WebUI uses [Trusted Types](/build/hydration#trusted-types) automatically for compiled
templates. Applications control enforcement through CSP; raw state HTML is not
promoted through the compiler policy.

## Runtime entrypoints

The default `@microsoft/webui-framework` entry exports component classes,
decorators, and data helpers without installing a runtime. Component modules
import their APIs normally:

```typescript
import { WebUIElement, observable } from '@microsoft/webui-framework';
```

Start rendering once in the application entry, after its imports, passing only
the optional capabilities your application uses:

```typescript
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { registerAotClient } from './aot/entry.client.mjs';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import './my-component.js';

startRuntime({ client: registerAotClient, styles: linkStyles });
```

`startRuntime(options?)` is lean by default so standard ES module bundlers
tree-shake unused subsystems automatically. Pass `{ client: registerAotClient }`
from generated `aot/entry.client.mjs` to wire your compiled component modules.
Styleless apps and Light DOM SSR-only Link/Style pages can omit `styles`. Pass
`{ styles }` (`lightLinkStyles`, `linkStyles`, `inlineStyles`, or
`moduleStyles`, or an array such as `[linkStyles, inlineStyles]` when
per-component `.link.css` / `.style.css` / `.module.css` overrides mix
strategies in one build) for Shadow DOM or client-created styled components;
pass `{ staticHosts }` for scriptless dormant custom elements; pass
`{ renderCompletion }` if your components call `$whenRendered()` directly.
Initial hydration, route partials, lazy region modules, and component assets
all share the single installed stylesheet catalog and engine. Component modules
declare their classes with `.define()`. `startRuntime()` registers available
declarations synchronously; declarations whose compiled module loads later wait
for it to arrive. Repeated startup calls do not repeat installation.

| Entry | Use |
| --- | --- |
| Package root | `WebUIElement`, `observable`, `attr`, `flush`, `getSSRState`, `retainSSRState`, `hydrationStart`, `hydrationEnd`, and `ComponentStyles` (side-effect-free) |
| `runtime.js` | `startRuntime(options?)` starts hydration and client mounting with pure-ESM opt-in `{ client, styles, staticHosts, renderCompletion }` |
| `i18n.js` | `configureI18n`, `prepareI18n`, and `collectI18n` load and release [localized messages](/build/integrations/node#localized-messages) for one document |
| `styles/light-link.js` | `lightLinkStyles` - Light DOM `<link>` stylesheet runtime (`--dom light --css link`) |
| `styles/link.js` | `linkStyles` - Shadow + Light DOM `<link>` stylesheet runtime (`--css link`) |
| `styles/style.js` | `inlineStyles` - inline `<style>` harvesting and shared-sheet promotion (`--css style`) |
| `styles/module.js` | `moduleStyles` - CSS Modules import-map and `with { type: 'css' }` loader (`--css module`) |
| `static-hosts.js` | `staticHosts` - dormant custom-element host runtime for scriptless components |
| `render-completion.js` | `renderCompletion` - opt-in `$whenRendered()` observer (auto-enabled by `virtual.js` or `<if lazy>` regions) |
| `hydration.js` | `hydrationCompletion` and `whenHydrated()` - opt-in `$whenHydrated()` / pre-upgrade hydration completion |
| `streaming-runtime.js` | `startStreaming(options?)` - progressive HTML streaming hydration with pure-ESM opt-in `{ spans, styles, staticHosts }` |
| `lazy-hydration.js` | Visibility-based hydration coordination (`w-hydrate="lazy"` / `w-render="lazy"`) |
| `interaction-hydration.js` | Interaction-based activation (`w-hydrate="interaction"`) |
| `island-delegation.js` | Lightweight per-island event-delegated resumable loader |
| `virtual.js` | Opt-in virtualizer for `<for virtual-*>` (fixed 1D, measured 1D, 2D grids, segmented rail) |
| `form.js` | Opt-in `WebUIFormElement` base class for Form-Associated Custom Elements |
| `stream-text.js` | Opt-in `createStreamText()` rAF-coalesced `Text.appendData()` primitive for high-frequency token streaming |

[Lazy template bodies](./lazy) let an ordinary `<if>` keep complex UI out
of initial delivery until it is needed. The build compiles each lazy body into
a code-split ES module loaded on demand when the condition becomes true.

## Component Files

Keep structure, styles, and behavior separate:

```
my-counter/
├── my-counter.html   ← Template (structure and bindings)
├── my-counter.css    ← Authored styles
└── my-counter.ts     ← Behavior (TypeScript class)
```

- **HTML** defines what the component renders and where dynamic values appear
- **CSS** styles the component. Light DOM uses the owning tree's global cascade;
  Shadow components use the browser's native boundary
- **TypeScript** defines JS-visible reactive properties, event handlers, and component logic

Components that do not need client-side behavior can omit the TypeScript file:

```
product-card/
├── product-card.html
└── product-card.css
```

Write a custom element class only for authored behavior. `@observable` and
`@attr` are optional; add them when JavaScript needs the value or it is part of
the component's public API.

The sibling `.ts` or `.js` file is the authored behavior boundary. With
a proven projection, `@observable` and `@attr` fields receive their
whole values. Template event arguments also receive the fields they read:
`open(project.id)` does not require declaring `project` as an observable.
Display-only roots remain in the server-rendered DOM.
Without a client module, bindings, conditionals, and loops still render on the
server, but the component contributes no projected keys. If the framework is
loaded, it can later activate the compiled template for browser-applied state or
soft navigation. If WebUI cannot prove a component's state surface, it
preserves full state and warns. See
[Hydration](/build/hydration) for the full contract.

## The Component Class

Every interactive component extends `WebUIElement` and registers itself as a custom element:

```typescript
import { WebUIElement, attr, observable } from '@microsoft/webui-framework';

export class MyCounter extends WebUIElement {
  @attr label = 'Count';
  @observable count = 0;

  increment(): void {
    this.count += 1;
  }
}

MyCounter.define('my-counter');
```

The matching template (`my-counter.html`):

```html
<button @click="{increment()}">
  {{label}}: {{count}}
</button>
```

Styles for the default Shadow DOM mode (`my-counter.css`):

```css
:host {
  display: inline-block;
}

button {
  padding: 0.5rem 1rem;
  font-size: 1rem;
  cursor: pointer;
}
```

Supply `{ "label": "Count", "count": 0 }` in the initial server state and
import the component module from your browser entry. Class field defaults do
not replace the data needed for SSR.

### Deferring offscreen components

For a component repeated beyond the initial viewport, put the offscreen
policy on its root template:

```html
<!-- todo-row.html -->
<template w-render="lazy" w-reserve-block-size="72px">
  <!-- Component content -->
</template>
```

Select the optional coordinator in the application entry before startup:

```typescript
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import '@microsoft/webui-framework/lazy-hydration.js';
import './todo-row.js';

startRuntime();
```

This combines visibility-deferred hydration with `content-visibility: auto`.
Use `w-hydrate="lazy"` alone when rendering containment would break layout.
On an instance, `w-hydrate="eager"` keeps rendering deferral but hydrates
immediately; `w-render="eager"` disables both. Put setup that needs bindings or
refs in `hydratedCallback()`.

See [Lazy Component Policy](/learn/directives/lazy) for all combinations.

## The `<template>` Tag

Unwrapped components default to Shadow DOM. Build with `--dom light` to render
unwrapped content directly into the component host.

A sole bare top-level `<template>` explicitly selects Light DOM and is unwrapped
even when the build fallback is Shadow. A template with attributes or
`w-render`/`w-hydrate` is not a mode selector. Nested HTML `<template>` elements
remain inert static content (`HTMLTemplateElement.content`): bindings and
`w-ref` on the `<template>` tag itself work normally, while dynamic bindings,
directives, `w-ref`, or `@event` inside a nested inert `<template>` fail the
build with `inert-template-binding`.

**Light DOM (`--dom light`):**
```html
<!-- my-counter.html -->
<button @click="{increment()}">{{label}}: {{count}}</button>
```

The paired CSS remains authored/global in the owning CSS tree. Use ordinary
selectors such as `my-counter`; Shadow-only `:host` and `::slotted` selectors
fail in effective Light CSS.

**Authored Shadow island (including inside a Light build):**
```html
<!-- todo-app.html -->
<template shadowrootmode="open"
  @toggle-item="{onToggleItem(e)}"
  @delete-item="{onDeleteItem(e)}"
>
  <h1>{{title}}</h1>
  <div class="todo-list">
    <for each="item in items">
      <todo-item id="{{item.id}}" title="{{item.title}}"></todo-item>
    </for>
  </div>
</template>
```

The open template must be the sole top-level element and wrap the complete
component. Use it when the component needs runtime Shadow `<slot>` composition
or a native Shadow boundary. **Root host events** - listeners on the component
root that catch events from child elements (`@toggle-item`, `@delete-item`,
`@click`, `@focus.capture`) - work on both `<template shadowrootmode="open">`
in Shadow DOM and a sole top-level `<template @event="{...}">` in Light DOM.
For stateless Light DOM primitives that need compile-time `<slot>` projection
and zero wrapper elements, wrap the template in `<template w-inline>` (or
`<template w-inline="host">` to keep the host tag). `closed`, another value,
invalid placement, multiple wrappers, or extra top-level content fails the
build. A native `<slot>` fails only on standalone Light DOM components that are
neither Shadow nor `<template w-inline>`.

To reach a root binding from a **child component** across a Shadow boundary, an event must **bubble** and be **composed** (`this.$emit()` always sets both, including for a Light component nested in another component's Shadow tree). A hand-built `new CustomEvent('my-event')` defaults to neither - bind it on the child element instead, or pass `{ bubbles: true, composed: true }` yourself. In Light DOM, there is no shadow boundary, so bubbling events and `.capture` listeners on `<template>` see inner `e.target` elements directly.

A root binding lives on the **host element**, so it also catches events targeted at the host itself - what host-interactive components (host `tabindex`, presentational shadow content) rely on. Across a shadow boundary it does not see non-composed events (`change`, `submit`, `select`, media events); bind those per element - `<input @change="{onChange(e)}">`.

In Shadow DOM, `e.target` is retargeted to the host for events raised inside the shadow tree; use `e.composedPath()[0]` to get the element that was actually hit.

Decorators define how properties behave and how they connect to the template.

### `@attr` - HTML Attributes

Use `@attr` for values passed from a parent element via HTML attributes. These are part of the component's public API.

**String mode** (default):

```typescript
@attr label = 'Default Label';
```

```html
<my-counter label="Items"></my-counter>
```

**Boolean mode** - attribute presence means `true`, absence means `false`:

```typescript
@attr({ mode: 'boolean' }) disabled = false;
```

```html
<!-- disabled = true -->
<my-button disabled></my-button>

<!-- disabled = false -->
<my-button></my-button>
```

When build-time projection is enabled, `@attr` property names are included in
initial state metadata. If SSR already emitted the corresponding host
attribute, that attribute is authoritative during hydration. Projected state
fills the property only when the host attribute is absent.
After a component is connected and hydrated, assigning an `@attr` property
reflects its host attribute synchronously. Before connection, values are stored
and reflected on the first mount, never in the constructor.

### `@observable` - Reactive State

Use `@observable` for internal state that changes over time. When an observable value changes, the framework automatically updates any template bindings that reference it.

```typescript
@observable count = 0;
@observable items: Item[] = [];
@observable isOpen = false;
```

Observable values are readable immediately. Changes to bindings are targeted
and batched in a microtask, so multiple assignments in one turn normally cause
one DOM update. Use `$whenRendered()` when subsequent code needs the updated
DOM. Multiple parent property bindings to the same child are batched too.

You do not need `@observable` for values that are only read by the template.
Add `@observable` when TypeScript code needs to read or mutate the value, for
example in an event handler.

### Wait for affected rendering

**Change state, await rendering, then use the updated DOM.** Pass
`{ renderCompletion }` from `@microsoft/webui-framework/render-completion.js` to
`startRuntime()` (installed automatically when
`@microsoft/webui-framework/virtual.js` is loaded), then use
`await this.$whenRendered()` for focus, scrolling, or other DOM work that
depends on the change. It waits for this component **and its affected WebUI
descendants**. Reactive assignments already request rendering; no explicit
update or flush is needed.

For example, show a button in the template:

```html
<button @click="{revealAction()}">Show action</button>
<if condition="showAction">
  <button w-ref="{actionButton}">Continue</button>
</if>
```

Then focus it from the component's event handler:

```typescript
@observable showAction = false;
declare actionButton: HTMLButtonElement;

async revealAction(): Promise<void> {
  this.showAction = true;
  await this.$whenRendered();
  this.actionButton.focus();
}
```

Declare `showAction: false` in the initial server state as well. This example
assumes focus intent is still current when rendering completes. For a wait
that can outlast the interaction, revalidate that intent before moving focus.
Routine component teardown needs no `try/catch`, `isConnected` check, revision
counter, or extra scheduling around this pattern.

The promise preserves batching and waits for a **finite batch of DOM updates**:
pending work, changes in the current synchronous turn, and updates they cause
in affected WebUI descendants. This includes Shadow, Light, and slotted
descendants, activated lazy regions, and DOM insertion already waiting for
component stylesheets.
Untouched dormant components are not activated.

It does **not** wait for later independent updates, timers, fetches, asynchronous
user callbacks, or non-WebUI rendering. Completion does not imply layout or
paint, loaded images or fonts, or finished animations. Use this method instead
of timers or counting microtasks.

Call it after the component mounts. If it genuinely disconnects or is destroyed
while the wait is pending, the framework abandons that wait by default: it
neither rejects nor resumes the code after `await`. Reconnecting after removal
does not revive an old wait; new interactions can await rendering normally. A
call made while disconnected is also abandoned. Synchronous connected DOM moves
(such as `<for>` reorders via `moveBefore()` or fallback `insertBefore()`, or
reparenting a connected element with `insertBefore()` / `appendChild()`) keep
the moved element's own waits alive and prune only ancestor waits whose scope
it left. The same cancellation behavior applies if captured descendant work is
removed, moves outside the component, or an activated lazy region is cancelled
independently. Structural removal performed by the captured render still
completes normally for the parent.
Abandoned promises stay pending, so do not use plain `$whenRendered()` as a
general-purpose task or teardown signal.

When an async method must return a result or run `try/finally` cleanup even if
the component disconnects mid-render (such as a host awaiting
`dialog.openFor(anchor)`), pass a post-render callback:

```typescript
async openFor(anchor: Element): Promise<boolean> {
  this.opening = true;
  try {
    this.anchor = anchor;
    this.visible = true;
    return (await this.$whenRendered(() => {
      this.dialogEl.showModal();
      return true;
    })) ?? false;
  } finally {
    this.opening = false;
  }
}
```

With a callback, WebUI checks connection state right before invoking it, so
the callback only runs while the same connection is still active and never
needs manual `isConnected` checks. If the wait is cancelled (already
disconnected, disconnected, destroyed, same-turn reconnected before delivery,
or captured descendant work lost/cancelled), the callback is skipped and the
promise resolves `undefined`. Genuine rendering failures and errors thrown by
the callback still reject.

Genuine failures still reject and belong at your application's error boundary:

| Failure | Meaning |
|---|---|
| `InvalidStateError` | The component or affected work is not ready, such as deferred hydration, incomplete streaming, or unloaded definitions/templates. Wait for readiness before making a new request. |
| Original error | Rendering, a property callback, or a required mount stylesheet failed. |

Stylesheet waits have no deadline. Once a promise has settled, later teardown
cannot cancel its continuation. The DOM can change again before your code
resumes; focus selection and avoiding focus theft remain application policy.

### Synchronous DOM commit (`$flush()` / `flush()`)

Default microtask batching plus `await this.$whenRendered()` is the right
choice for most interactions, and is required whenever a change can trigger
asynchronous work such as `<if lazy>` template packs, component script imports,
or stylesheet-gated mounts.

When a caller must read layout or invoke an imperative DOM API in the same
synchronous turn without awaiting a microtask - for example measuring a
revealed element, calling `focus()` / `showModal()` synchronously during a user
gesture, or committing updates from an external synchronous store - call
`this.$flush()` on any WebUI element or the top-level `flush()` helper exported
from `@microsoft/webui-framework`:

```typescript
import { WebUIElement, flush, observable } from '@microsoft/webui-framework';

@observable showAction = false;
declare actionButton: HTMLButtonElement;

revealActionSync(): void {
  this.showAction = true;
  this.$flush();
  this.actionButton.focus();
}
```

- **Full synchronous cascade:** `this.$flush()` and `flush()` commit all
  pending batched updates in FIFO enqueue order, including cascading attribute
  and property updates across affected WebUI descendants.
- **Zero extra runtime required:** works with bare `startRuntime()`; it does
  not require `renderCompletion`.
- **Re-entrancy and error isolation:** safe to call inside `<property>Changed`
  callbacks, `attributeChangedCallback`, or nested renders (when called while a
  host is already mid-render, other queued hosts drain immediately up to a
  bounded nesting depth of 32 while deeper calls defer to the enclosing
  iterative drain, and new writes on that active host commit before its
  in-flight render returns). If a component throws during flush, the error
  propagates to the caller while remaining queued components stay scheduled and
  still run.
- **Synchronous boundary only:** does not force deferred hydration or wait for
  `<if lazy>` pack/script loads or stylesheet-gated mounts. Use
  `await this.$whenRendered()` whenever asynchronous completion is needed.

### Wait for Hydration or Upgrade (`$whenHydrated()` / `whenHydrated()`)

`$whenRendered()` observes reactive updates on an already-mounted component and
rejects with `InvalidStateError` when called before mount or while hydration is
deferred. When application code needs to wait passively for a component to
upgrade and finish its initial hydration or mount - for example a
`w-hydrate="lazy"`, `w-render="lazy"`, `w-hydrate="interaction"`, streamed
`<boundary>`, pre-mount `createElement()`, or not-yet-upgraded custom element -
opt into `@microsoft/webui-framework/hydration.js`:

```typescript
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { registerAotClient } from './aot/entry.client.mjs';
import { hydrationCompletion, whenHydrated } from '@microsoft/webui-framework/hydration.js';

// Installs both $whenRendered() and $whenHydrated() on WebUIElement:
startRuntime({ client: registerAotClient, renderCompletion: hydrationCompletion });

// Works even before the custom element's class has upgraded:
const panel = document.querySelector('my-lazy-panel')!;
await whenHydrated(panel);

// Guarded callback form (skips and resolves undefined if disconnected before delivery):
const height = await whenHydrated(panel, () => panel.offsetHeight);

// Inside a WebUIElement subclass method, you can also call this.$whenHydrated():
// const height = await this.$whenHydrated(() => this.panelEl.offsetHeight);
```

`$whenHydrated()` / `whenHydrated()` never forces deferred hydration to run
early, survives synchronous connected DOM moves, skips guarded callbacks on
disconnect (`undefined`), and rejects without hanging on missing template
metadata, mount or `hydratedCallback()` errors, abandoned streaming boundaries,
or enclosing `lazyerror` failures. Apps that do not import
`@microsoft/webui-framework/hydration.js` ship zero bytes for it.

### Migrating render calls

The removal of `$update(path?)`, `$flushUpdates()`, and lazy `$rendered()` is an
**intentional breaking change**. Migrate existing callers to reactive
assignments and asynchronous render completion.

| Previous API | Migration |
|---|---|
| `$update(path?)` | Assign an `@observable` or `@attr` property to request rendering. For an in-place object or array mutation, replace the observable root instead; awaiting completion does not notify an unobserved mutation. |
| `$flushUpdates()` | Prefer making DOM-dependent code asynchronous and awaiting `$whenRendered()` after changing state. When a caller genuinely needs an immediate synchronous commit in the same turn (without `<if lazy>` or stylesheet waits), use `this.$flush()` or top-level `flush()` from `@microsoft/webui-framework`, which also commits cascading updates to affected WebUI descendants. |
| Lazy `$rendered()` | Await `$whenRendered()` on the connected, mounted owner. It includes activated lazy regions and affected descendants, rather than preserving the old owner-only wait. |

For example, replace mutating `settings.theme` followed by
`$update('settings.theme')` with an assignment to the `@observable settings`
property:

```typescript
this.settings = { ...this.settings, theme: 'dark' };
await this.$whenRendered();
```

`$whenRendered()` is an asynchronous completion boundary, not an update request.
For synchronous DOM measurement or imperative APIs that cannot await a
microtask, use `this.$flush()` or `flush()`.

### React to Property Changes

Implement a `<property>Changed(oldValue, newValue)` method to synchronize
behavior with an `@attr` or `@observable` property:

```typescript
disabledChanged(_oldValue: boolean | undefined, newValue: boolean): void {
  this.internals.ariaDisabled = String(newValue);
}
```

Each initialized property with a callback is reconciled once **after this component's
DOM, event bindings, and `w-ref` fields are ready**, with `undefined` as the
initial old value and the final field, attribute, or SSR value as the new value.
Callbacks do not run during construction or deferred hydration. After mounting,
each assignment invokes its callback synchronously with the previous and new
values; template bindings still batch in a microtask. Changes while disconnected
are reconciled on reconnection without repeating the initial callback.
Constructor-created `ElementInternals` is available in these callbacks.
For work that runs only once regardless of property values, use
`hydratedCallback()`. Optional resources and deferred descendants may still
need readiness checks.

Callback errors propagate. The failed callback is not retried; reconnecting
the element resumes other pending initial callbacks.

### Initial Hydration State

For the initial page, WebUI automatically narrows proven component state to top-level
`@observable` and `@attr` values from authored components. Template bindings
still render on the server, but they do not automatically become JavaScript
state. Only components reachable on the active route contribute projected
values. An unproven component keeps full state with a build warning.

See [Hydration](/build/hydration) for HTML-only components, soft
navigation, and payload behavior.

### Derived State

For derived values like "has items?" or "total count", use template expressions directly instead of computed properties:

```html
<!-- Use dot-path expressions in the template -->
<if condition="items.length">
  <span>{{items.length}} items</span>
</if>
```

The condition evaluator supports dot paths (`items.length`), comparisons (`count > 0`), truthiness, and negation (`!isEmpty`). This keeps derived state declarative and works on both server and client.

For complex derived state that can't be expressed in template syntax, compute it on the server and provide it in the JSON state, or compute it in an event handler and store it in an `@observable`.

## Template Syntax for Interactivity

### Reactive Text

Use double curly braces to bind property values into the template:

```html
<span>{{label}}: {{count}}</span>
<p>Hello, {{user.name}}!</p>
```

### Event Binding

Attach event handlers with `@event` syntax:

```html
<!-- Call a method -->
<button @click="{increment()}">Add</button>

<!-- Access the event object -->
<input @keydown="{onKeydown(e)}" />

<!-- Pass repeat-scope values and literals -->
<for each="item in items">
  <button @click="{selectItem(item.id, 'details', e)}">
    {{item.name}}
  </button>
</for>

<!-- Multiple events on one element -->
<div @mouseenter="{onHover()}" @mouseleave="{onLeave()}">
  Hover me
</div>
```

Components that use `@event` must have authored `.ts` or `.js` code that
defines a `WebUIElement` for the tag. HTML-only components do not provide
application event handlers.

Event handlers use method-call syntax only. Arguments can be:

- `e` for the native DOM event
- Dotted component or repeat-scope paths such as `item.id`
- String, number, boolean, and `null` literals

General JavaScript expressions and nested function calls are not parsed in
templates. Compute those values in the component class or pass a supported path.

Invalid handler syntax, such as a general expression like
`@click="e.preventDefault()"` or a bare name like `@click="{closeMenu}"`, fails
the build with an actionable
error that names the offending component and element.

### DOM References

Use `w-ref` to get a direct reference to a DOM element:

```html
<input w-ref="{inputEl}" type="text" />
<button @click="{focusInput()}">Focus</button>
```

```typescript
inputEl!: HTMLInputElement;

focusInput(): void {
  this.inputEl.focus();
}
```

`w-ref` must use braces to bind to a component property: `w-ref="{inputEl}"`
(or the unquoted `w-ref={inputEl}`), never `w-ref="inputEl"`. The build fails
with an actionable error otherwise.

Read the component property, not a `[w-ref]` DOM attribute. `w-ref` is an
authoring directive and is removed from delivered HTML.

Refs inside `<if>` or `<for>` bodies are cleared to `undefined` when their owning
view is removed. Declare those refs as optional, such as
`inputEl?: HTMLInputElement`, and use them only while the body is mounted.

`w-ref` is scalar. Reusing a name inside `<for>` writes the same property, so
the last wired occurrence wins; repeat keys and positions do not create an
indexed ref collection. For lookup by item identity, author a stable `id` and
use the owning document or shadow root's `getElementById()`, or move the ref
into an item component.

### Conditional Rendering

Render content based on expressions:

```html
<if condition="count > 0">
  <p>You have {{count}} items.</p>
</if>

<if condition="!isLoggedIn">
  <a href="/login">Sign in</a>
</if>
```

### Boolean Attributes

Toggle HTML attributes with the `?` prefix:

```html
<button ?disabled="{{isLoading}}">Submit</button>
<input ?checked="{{isSelected}}" type="checkbox" />
<details ?open="{{isExpanded}}">...</details>
```

### Property Bindings

Use the `:` prefix to pass rich values directly to child DOM properties:

```html
<profile-card :config="{{settings}}"></profile-card>
```

For client-created component trees, WebUI applies initial property bindings before child `connectedCallback` methods run. This lets a child read a parent-provided property during setup. If the parent has not provided a value, the child can initialize a fallback in `connectedCallback`; later parent updates still flow through the live binding.

### List Rendering

Iterate over arrays with `<for>`:

```html
<ul>
  <for each="item in items">
    <li>{{item.name}} - {{item.price}}</li>
  </for>
</ul>
```

## Event Handling Patterns

### Direct Method Calls

The simplest pattern - call a method when an event fires:

```typescript
@observable count = 0;

increment(): void {
  this.count += 1;
}
```

```html
<button @click="{increment()}">+1</button>
```

### Using the Event Object

Access the native DOM event by passing `e`:

```typescript
onKeydown(e: KeyboardEvent): void {
  if (e.key === 'Enter') {
    this.submit();
  }
}
```

```html
<input @keydown="{onKeydown(e)}" />
```

### Passing Values from Repeats

Handlers inside a `<for>` block can receive the current item through a dotted
path. The framework captures the active repeat scope during hydration and
resolves the argument when the event fires:

```typescript
selectItem(id: string, e: MouseEvent): void {
  e.preventDefault();
  this.selectedId = id;
}
```

```html
<for each="item in items">
  <button @click="{selectItem(item.id, e)}">
    {{item.title}}
  </button>
</for>
```

### How Event Bindings Are Wired

Every `@event` attaches a direct listener to the element it is written on -
bindings are never delegated through a global or per-block root listener.

To keep memory and dispatch cost low across large templates and repeated lists,
WebUI optimizes direct listeners in four ways:

- **Shared `EventListenerObject` dispatch:** each binding registers a small
  `EventListenerObject` record backed by one shared dispatch function rather
  than allocating a closure per `@event` binding. Common handler arities (up to
  four arguments) also dispatch without allocating a temporary arguments array.
- **Exact-capacity listener tracking:** each template block pre-sizes its
  listener array to the exact compiled binding count, avoiding over-allocated
  array growth across repeated rows.
- **Deterministic teardown:** when an `<if>` branch hides, a `<for>` row is
  removed, or the component disconnects, WebUI calls `removeEventListener` for
  every listener owned by that block and clears its array so removed DOM nodes
  are not retained.
- **Direct target dispatch:** firing an event runs only the listener on the
  bound element instead of fanning out through per-block listeners on a shared
  root, keeping native `event.currentTarget` without per-dispatch overrides.

Direct listeners also preserve standard DOM semantics:

- **Non-bubbling events work.** `@focus`, `@blur`, `@mouseenter`, `@load`,
  `@error`, `@toggle`, and non-bubbling custom events fire normally without an
  event-name denylist.
- **`stopPropagation()` behaves as written.** An ancestor stopping an event as
  it bubbles cannot suppress a handler bound to the element the event started
  on.

When you want even fewer startup or per-row listeners:

- **Single-listener root host events:** on very long lists, bind events on a
  top-level Light DOM `<template @click="{...}" @focus.capture="{...}">` (reading
  `e.target` directly) or on `<template shadowrootmode="open">` (inspecting
  `e.composedPath()[0]`). Use `.capture` and `.passive` modifiers on any
  element or root `@event` binding when capture-phase interception or passive
  scroll/wheel listeners are needed. Because `.` is reserved for listener
  modifiers, name custom events with hyphens (`cart-updated`) or colons
  (`cart:updated`) rather than dots. Direct bindings remain simpler when a
  handler needs loop-item state or non-composed events across a shadow boundary.
- **Deferred listener attachment:** components using `w-hydrate="lazy"`,
  `w-render="lazy"`, or `w-hydrate="interaction"` do not attach event listeners
  until they activate, keeping offscreen or unused listener counts at zero
  during startup.

### Global Event Listeners (`@window:*` and `@document:*`)

Bind global browser listeners declaratively in templates with `@window:<event>`
and `@document:<event>` (plus optional `.capture` and `.passive` modifiers):

```html
<template
  @window:resize.passive="{onResize(e)}"
  @document:visibilitychange="{onVisibilityChange()}"
>
  <button @click="{toggleMenu()}">Menu</button>

  <!-- Attached only while menuOpen is true; removed automatically on close -->
  <if
    condition="menuOpen"
    @document:keydown.capture="{onMenuKeydown(e)}"
    @document:click="{onOutsideClick(e)}"
  >
    <div class="menu">...</div>
  </if>
</template>
```

- **Exact prefix disambiguation:** only the exact `window:` and `document:`
  prefixes resolve to global targets (`host.ownerDocument.defaultView` and
  `host.ownerDocument`). Custom colon-namespaced events such as `@cart:updated`
  remain ordinary element or root-host listeners.
- **Conditional and iframe-safe lifecycle:** global listeners start when their
  owning component or `<if>` branch mounts and stop immediately when the branch
  closes or the component disconnects, so detached hosts do not receive global
  events. They re-attach without duplicates on reconnect, migrate cleanly when
  adopted into another document (such as an `<iframe>`), and skip window
  attachment safely when `ownerDocument.defaultView` is `null`.
- **Supported placements:** valid on scripted component root `<template>`
  wrappers, `<if>` blocks (including `<if lazy>` and `<if>` inside `<for>`),
  and inner elements. Placing `@window:*` or `@document:*` on `<for>`, on an
  entry page `<if>`, or inside / passed to a `<template w-inline>` fragment
  fails the build with `invalid-global-event`.
- **Deferred hydration (`w-hydrate="interaction"` / island delegation):**
  global listeners attach when the component hydrates. While an island is
  deferred behind `w-hydrate="interaction"` or `installIslandDelegation()`,
  events fired directly on `window` or `document` (such as `resize` or
  `visibilitychange`) will not wake the island before a local interaction. Use
  eager hydration, call `wakeInteractionHydration(root?)` from
  `@microsoft/webui-framework/interaction-hydration.js`, or call
  `handle.wake(tag)` on the handle returned by `installIslandDelegation()` for
  components that must observe global events before local interaction.

### Custom Events and Parent-Child Communication

Components communicate upward by emitting custom events with `this.$emit()`:

**Child component** (`color-picker.ts`):

```typescript
export class ColorPicker extends WebUIElement {
  @observable selectedColor = '';

  selectColor(color: string): void {
    this.selectedColor = color;
    this.$emit('color-change', { color });
  }
}
```

**Parent template** catches the event:

```html
<color-picker @color-change="{onColorChange(e)}"></color-picker>
<p>Selected: {{currentColor}}</p>
```

**Parent class** handles the event:

```typescript
onColorChange(e: CustomEvent): void {
  this.currentColor = e.detail.color;
}
```

The child emits data without depending on the parent's implementation.

## Form-Associated Components and `ElementInternals`

When a component participates in native HTML `<form>` submission, reset,
`<fieldset disabled>`, or constraint validation, extend the opt-in
`WebUIFormElement` base class from `@microsoft/webui-framework/form.js`:

```typescript
import { attr } from '@microsoft/webui-framework';
import { WebUIFormElement } from '@microsoft/webui-framework/form.js';

export class EmailField extends WebUIFormElement {
  @attr name = '';
  @attr value = '';
  @attr({ mode: 'boolean' }) required = false;

  inputEl!: HTMLInputElement;
  private defaultValue = '';
  private hydrated = false;
  private pendingReset = false;

  protected override hydratedCallback(): void {
    this.hydrated = true;
    this.defaultValue = this.value;
    this.$delegateNativeValidation(this.inputEl);
    if (this.pendingReset) {
      this.pendingReset = false;
      this.applyReset();
      return;
    }
    this.$setFormValue(this.value);
    this.syncValidity();
  }

  protected override $syncFormDisabled(disabled: boolean): void {
    this.inputEl.disabled = disabled;
    this.$setFormValue(this.value);
  }

  onInput(e: Event): void {
    this.value = (e.target as HTMLInputElement).value;
    this.$setState('dirty', true);
  }

  valueChanged(): void {
    if (!this.hydrated) return;
    if (this.inputEl.value !== this.value) {
      this.inputEl.value = this.value;
    }
    this.$setFormValue(this.value);
    this.syncValidity();
  }

  requiredChanged(): void {
    if (!this.hydrated) return;
    this.syncValidity();
  }

  formResetCallback(): void {
    if (!this.hydrated) {
      this.pendingReset = true;
      return;
    }
    this.applyReset();
  }

  private applyReset(): void {
    this.value = this.defaultValue;
    this.inputEl.value = this.defaultValue;
    this.$setState('dirty', false);
    this.$setFormValue(this.value);
    this.syncValidity();
  }

  private syncValidity(): void {
    if (this.required && !this.value.trim()) {
      this.$setValidity({ valueMissing: true }, 'Please enter an email.', this.inputEl);
    } else {
      this.$setValidity({});
    }
  }
}

EmailField.define('email-field');
```

```html
<!-- email-field.html -->
<input
  w-ref="{inputEl}"
  type="email"
  :value="{{value}}"
  ?required="{{required}}"
  ?disabled="{{isDisabled}}"
  @input="{onInput(e)}"
/>
```

```css
/* email-field.css */
:host(:state(dirty)) input {
  border-color: var(--accent);
}
```

`@microsoft/webui-framework/form.js` is side-effect-free and separate from the
default entry point, so applications that do not import it leave it out of
their bundle. See [Hydration](/build/hydration) for how build-time state
projection handles `WebUIFormElement` and `static formAssociated = true`.

### What `WebUIFormElement` provides

- `static formAssociated = true` and `protected readonly internals: ElementInternals`
  attached in the constructor.
- `@attr({ mode: 'boolean' }) disabled = false` merged cleanly with subclass
  `@attr` declarations, plus `isDisabled` (`this.disabled || formDisabled`).
- Hydration-safe `formDisabledCallback(disabled)`: stores ancestor
  `<fieldset disabled>` state without mutating the authored `disabled` attribute
  and invokes `protected $syncFormDisabled(disabled)` only once hydrated and
  connected (so `w-ref` targets always exist, even under `w-hydrate="lazy"`).
- Spec-compliant getters and methods: `form`, `labels` (zero-allocation direct
  return of `this.internals.labels`), `validity`, `validationMessage` (`""` when
  valid), `willValidate`, `checkValidity()`, `reportValidity()`, and
  `setCustomValidity(message)`.
- Protected helpers:
  - `$setFormValue(value, state?)` - automatically submits `null` when `this.isDisabled`.
  - `$setValidity(flags?, message?, anchor?)` - automatically clears validity
    when `this.isDisabled`, snapshots live `ValidityState` flags, preserves any
    active `setCustomValidity()` message across constraint updates, and omits
    detached/pre-hydration anchors so `NotFoundError` cannot be thrown.
  - `$setState(name, active)` - toggles `CustomStateSet` entries on
    `this.internals.states` for CSS `:state(...)` matching without DOM attribute mutations.
  - `$delegateNativeValidation(control)` and `$reportNativeValidity(control?)` -
    opt-in workaround for Chromium's silent validation-popup bug on shadow-wrapped
    `<input>`/`<textarea>`/`<select>` controls, with automatic listener and timer
    cleanup on disconnect and teardown.

### `ElementInternals` lifecycle best practices

Follow these rules whether extending `WebUIFormElement` or calling
`this.attachInternals()` directly on `WebUIElement`:

- **Prefer semantic shadow elements for zero-JS SSR landmarks and controls.**
  Native `<button>`, `<input>`, `<nav>`, and `<label>` elements expose full
  accessibility semantics from the first SSR paint before JavaScript loads.
  Reserve `internals.role` and `internals.aria*` for host-level custom controls
  where an inner semantic element cannot carry the role.
- **Attach `internals` and set static `internals.role` in `constructor()`.**
  Call `this.attachInternals()` once in field initialization or the constructor
  and configure static `internals.role` there - never mutate host DOM attributes
  in the constructor.
- **Preserve pre-hydration FACE callbacks until `hydratedCallback()`.**
  `formDisabledCallback(disabled)`, `formResetCallback()`, and
  `formStateRestoreCallback(state, mode)` can fire during element upgrade or
  while `w-hydrate="lazy"` is deferred, before `w-ref` targets are wired or
  authored defaults are captured. Record or queue the callback without mutating
  the authored `disabled` attribute, overwriting defaults, or touching `w-ref`s,
  then apply it once hydrated (`$syncFormDisabled()` handles this automatically
  for disabled state).
- **Split CSS state by SSR visibility: HTML attributes for SSR, `:state(...)` for runtime-only.**
  Use HTML attributes (`?data-*`) and native `:disabled` for states that must
  render styled on the server's first paint. Use `internals.states`
  (`:state(dirty)`, `:state(dragging)`) via `$setState()` for internal
  runtime-only states so you avoid mutating host DOM attributes.

## Streaming Text (`stream-text.js`)

For high-frequency text streaming (such as live token or log streams arriving at
50-200+ chunks/sec), replacing an `@observable` string on every chunk copies the
full accumulated prefix on each update and resets active user text selection.

Use the opt-in pure-ESM `@microsoft/webui-framework/stream-text.js` subpath
(not included in `startRuntime()` unless imported) to coalesce incoming deltas
into a single `CharacterData.prototype.appendData(delta)` write per animation
frame:

```typescript
import { WebUIElement } from '@microsoft/webui-framework';
import { createStreamText, type StreamText } from '@microsoft/webui-framework/stream-text.js';

export class LiveTranscript extends WebUIElement {
  outputEl!: HTMLParagraphElement;
  private stream?: StreamText;
  private transcript = '';

  private ensureStream(): StreamText {
    const stream = (this.stream ??= createStreamText({
      onFlush: (_delta, _totalLength) => {
        // Optional post-commit hook (for example auto-scroll when pinned).
      },
    }));
    // Keep detached while disconnected so offline chunks stay buffered in `pending`;
    // on connect/remount, restore saved text without discarding buffered chunks.
    if (this.isConnected && this.outputEl && stream.node?.parentNode !== this.outputEl) {
      const pending = stream.pending;
      stream.attach(this.outputEl);
      if (this.transcript && stream.node) {
        stream.reset(this.transcript);
        if (pending) stream.append(pending);
      }
    }
    return stream;
  }

  protected override mountedCallback(): void {
    this.ensureStream();
  }

  pushChunk(delta: string): void {
    this.ensureStream().append(delta);
  }

  finishStream(): string {
    const stream = this.ensureStream();
    if (stream.node) {
      this.transcript = stream.finalize();
    } else {
      // Disconnected: merge buffered offline deltas into the saved prefix once and clear pending.
      this.transcript += stream.finalize();
      stream.dispose();
    }
    return this.transcript;
  }

  override disconnectedCallback(): void {
    // Flush pending deltas before disposing so temporary disconnects never drop text;
    // save the accumulated text if the host can structurally remount on reconnect.
    if (this.stream) {
      this.transcript = this.stream.finalize();
      this.stream.dispose();
    }
    super.disconnectedCallback();
  }
}

LiveTranscript.define('live-transcript');
```

```html
<!-- live-transcript.html -->
<!-- Keep the streaming target free of reactive text bindings so updates never overwrite streamed text. -->
<p class="output" w-ref="{outputEl}"></p>
```

- **`attach(target)`** binds a `Text` node or container `Element`. When given an
  element whose `lastChild` is already a `Text` node (such as static SSR text),
  it adopts that node in place without creating extra DOM nodes. Avoid sharing
  the same target with a reactive `{{...}}` binding whose updates or remounts
  would overwrite committed streamed text.
- **`append(chunk)`** buffers deltas (even before `attach()`) and commits at
  most one `appendData()` per `requestAnimationFrame` (falling back to
  `queueMicrotask` when `requestAnimationFrame` is unavailable), preserving
  active `Selection` ranges inside already-streamed prefix text.
- **`flush()`**, **`reset(initialText?)`**, **`finalize()`**, and
  **`dispose()`** provide synchronous commit, tail-block handoff (for promoting
  completed blocks into `<for>`), final text retrieval, and cleanup.
  `dispose()` discards any buffered unflushed delta and removes the controller
  from the shared frame queue - call `flush()` or `finalize()` first when you
  want pending text committed before detaching.

## Loading Static Component Assets

When you are not using `@microsoft/webui-delivery`, deferred UI can still be
loaded from static files. Build the root components as assets:

```bash
webui build ./src --out ./dist --plugin=webui \
  --emit-component-assets settings-dialog,mail-thread \
  --modules-out ./.webui
```

WebUI writes stable intermediate ESM inputs into `.webui`: one module for each
asset-owned component and a thin `<tag>.webui.js` root entry with static imports
for its closure. Import the root from application code and let the application
bundler decide final chunks, hashes, public paths, caching, and delivery.
Entry-reachable dependencies remain in the normal application bundle and
protocol. Asset-only fragments and component records do not remain in
`protocol.bin`.

Static component assets and `<route>` cannot be used in the same build. Use
`@microsoft/webui-delivery` for routed components, or use component assets for
non-routed deferred UI.

During development, pass the same flag to `webui serve` so these roots are
validated and served without a separate build step:

```bash
webui serve ./src --state ./data/state.json --plugin=webui \
  --emit-component-assets settings-dialog,mail-thread \
  --modules-out ./.webui \
  --metafile ./component-assets-meta.json --watch
```

The dev server parses and validates each root on every build. HTML and
theme-token errors in a lazily loaded component fail the build instead of being
missed because the component is outside the initial SSR tree. The dev server
refreshes the generated ESM inputs after each successful rebuild and also serves
them over HTTP. Immutable dependencies remain on disk until consumers of older
roots have finished. Stop readers before cleaning the generated directory; a
fixed number of watch rebuilds is not a safe cleanup boundary. Unchanged inputs
keep their modification times. A successful watch build atomically replaces `--metafile`; a
failed build preserves the previous valid graph and generated files.

Load the component module before creating or revealing the component. If the
generated module exports `i18nScopes`, await `prepareI18n(client.i18nScopes)`
before `client.register()`. Repeat preparation after releasing the component's
translations, even if the module is still cached.

```typescript
import { WebUIElement, observable } from '@microsoft/webui-framework';

const loadSettings = async () => {
  const [client] = await Promise.all([
    import('../../.webui/aot/components/settings-dialog.client.mjs'),
    import('../settings-dialog/settings-dialog.js'),
  ]);
  client.register();
};

export class AppShell extends WebUIElement {
  @observable loadError = '';
  panelSlot!: HTMLDivElement;

  preloadSettings(): void {
    void loadSettings().catch(() => {});
  }

  async openSettings(): Promise<void> {
    try {
      const [, state] = await Promise.all([
        loadSettings(),
        fetch('/settings-dialog-data.json').then(response => {
          if (!response.ok) throw new Error(`Settings data: HTTP ${response.status}`);
          return response.json();
        }),
      ]);
      const dialog = document.createElement('settings-dialog');
      (dialog as HTMLElement & { setState(value: unknown): void }).setState(state);
      this.panelSlot.replaceChildren(dialog);
      this.loadError = '';
    } catch (error) {
      console.error('Settings loading failed:', error);
      this.loadError = 'Settings could not load. Reload the page to try again.';
    }
  }

  reloadPage(): void {
    location.reload();
  }
}
```

Render that error in the shell's template with an explicit recovery action:

```html
<if condition="loadError">
  <p role="alert">{{loadError}}</p>
  <button @click="{reloadPage()}">Reload page</button>
</if>
```

Import stable generated root paths, not content-hashed stylesheet filenames.
`preloadComponentAssetStyles(root)` prepares Shadow styles before the dynamic
import; automatic style preloading requires HTML rendered through WebUI.
`defineComponentAsset()` prepares the component and returns a reusable facade.
Load the root and application data together when first-use latency matters.

Stylesheet failures are reported and do not leave the component permanently
hidden, though it may render unstyled. A failed native module import can stay
failed until the page reloads. Let your bundler handle chunk recovery, or show
an explicit **Reload page** action when opening fails. Do not reload during
speculative hover/focus preloading; keep real open failures visible and preserve
their diagnostic details.

Do not put `<settings-dialog>` in an SSR-reachable `<if>` block for this pattern.
If the server state ever makes that condition true, the component is part of the
initial SSR graph instead of being loaded only from the static asset. Always
load the normal application entry bundle first; component assets treat all
entry-reachable templates as external prerequisites and fail clearly when one
is missing.

## Styling

Keep styles in the ordinary paired `.css` file. For an effective Light
component, CSS is authored/global in the owning CSS tree: selectors are not
rewritten or marker-scoped. For effective Shadow roots, the browser provides
native style scoping.

### The `:host` Selector (Shadow DOM only)

Style an effective Shadow component's root element with `:host`:

```css
:host {
  display: block;
  padding: 1rem;
  border: 1px solid #e0e0e0;
}
```

In effective Light DOM, target the component tag directly instead:

```css
my-card {
  display: block;
  padding: 1rem;
}
```

### Attribute-Based Styling

In Shadow DOM, style component attributes with `:host([attr])`:

```css
:host([variant="primary"]) {
  background: #0078d4;
  color: white;
}

:host([disabled]) {
  opacity: 0.5;
  pointer-events: none;
}
```

The equivalent global Light selector is `my-card[variant="primary"]` or
`my-card[disabled]`. `:host`, `:host-context`, and `::slotted` in effective
Light CSS fail with `unsupported-light-css`; use ordinary selectors or opt the
component into Shadow DOM.

### CSS Ownership Rules

- Light DOM uses authored/global selectors and normal inheritance/cascade
- Light CSS can reach other Light DOM in the same Document or ShadowRoot
- Use deliberate names, `@layer`, and custom properties for global composition
- Shadow DOM provides a native style boundary
- Shadow-only selectors in Light components fail the build
- No CSS-in-JS - styles stay in `.css` files, separate from behavior
- Use CSS custom properties (`--my-color`) to allow external theming

## SSR + Interactivity Lifecycle

The server provides initial content; browser behavior attaches afterward.

### 1. Server renders HTML

The handler renders the component's template using JSON state data. No
JavaScript runs. In a Light build, unwrapped content is emitted directly:

```html
<my-counter>
  <button>Count: 0</button>
</my-counter>
```

The default build and authored Shadow islands emit Declarative Shadow DOM with
styles installed inside the shadow root.

### 2. Browser displays content

The browser can display the HTML before component JavaScript loads. It still
needs to download resources, parse the document, calculate styles, and paint.
Check CSS delivery and loading states rather than assuming a flash-free render.

### 3. JavaScript loads and components hydrate

The framework detects the existing Light or Shadow SSR DOM and upgrades
elements in place:

- Bindings are wired to class properties
- Event handlers are attached
- `@observable` properties become reactive
- Existing host attributes take precedence over projected `@attr` state
- The component is now interactive

### 4. User interacts

Changes to `@observable` properties update their bindings without requiring a
server round trip. Event handlers can still call your backend when needed.

### Component lifecycle, `$signal`, and cleanup return

`WebUIElement` keeps native `connectedCallback()`, `disconnectedCallback()`, and
`connectedMoveCallback()` 100% standard and unwrapped (preserving
pre-`super.connectedCallback()` setup and direct `customElements.define()`
registration), and provides symmetric post-hydration lifecycle hooks with zero
overhead when unused:

- **`protected mountedCallback(): void | (() => void)`** runs only after the
  component is connected and hydrated (synchronously on client/eager SSR mounts,
  or upon activation for lazy, ancestor-barrier, streamed, or stylesheet-gated
  mounts) and re-runs symmetrically on every subsequent reconnect (same-turn
  reattach, post-teardown remount, or `insertBefore()` reparenting).
- **`this.$signal: AbortSignal`** is allocated lazily on first connected read
  (0 bytes when unused) and aborted automatically on disconnect or `$destroy()`
  before returned cleanup and `unmountedCallback()`. Reading `$signal` while
  detached returns a fresh pre-aborted `AbortSignal`.
- **Optional cleanup return:** returning a `() => void` function from
  `mountedCallback()` runs that cleanup automatically on disconnect or
  `$destroy()` (after `$signal` aborts and before `unmountedCallback()`).
- **`protected unmountedCallback()`** is strictly 1:1 paired with
  `mountedCallback()` and never runs unpaired if a deferred element detaches
  before hydrating.
- **Atomic `moveBefore()`:** fires native `connectedMoveCallback()` while
  keeping `$signal` live and skipping `unmountedCallback()`/`mountedCallback()`
  churn.
- **`protected hydratedCallback()`** runs once per instance immediately before
  the first `mountedCallback()` and is never retried on reconnect.

```ts
export class ResizeWatcher extends WebUIElement {
  panel!: HTMLDivElement;

  protected override mountedCallback(): () => void {
    window.addEventListener('resize', this.onResize, { signal: this.$signal });
    const ro = new ResizeObserver(() => this.measure());
    ro.observe(this.panel);
    return () => ro.disconnect();
  }

  private onResize = (): void => { this.measure(); };
  private measure(): void { /* read this.panel */ }
}
```

### Setting observable state during setup

The server owns the first paint, and the framework **trusts** the HTML it
produced. Hydration wires bindings to the existing DOM instead of re-rendering
it. A value you write *before hydration finishes*, in an `@observable` field
initializer, the `constructor`, or before you call `super.connectedCallback()`,
updates the property's backing field but cannot touch the DOM yet, so it is
dropped. The property can then disagree with what is on screen.

Development builds warn when the framework detects a mismatch:

```
[WebUI] Hydration mismatch on <my-counter>: "count" changed at or before
super.connectedCallback() to a value that differs from the server-rendered DOM…
```

Follow these rules to stay correct:

- **A value that must appear in the first render belongs in the SSR state.** Provide it in the JSON state so the server renders it; the client then hydrates against a matching DOM.
- **Assign post-hydration state from `mountedCallback()` (or `hydratedCallback()` for once-ever setup)**, where
  `@observable` writes flow through live bindings on ordinary, lazy, streamed,
  and client-created components.

Buffered pages rely on loading authored component code with a parser-inserted,
non-async ES module script or a classic `defer` script. If a classic script
blocks parsing, place it after every SSR instance it may upgrade. An opt-in
[progressive streaming page](/build/hydration#progressive-streaming-hydration)
instead loads an early async module and gates each component until its complete
streaming occurrence or generated span commits.

Descendants must not structurally mutate a containing WebUI component's SSR
subtree before that component hydrates. Inserting, removing, or reordering nodes
can shift compiled element indices before WebUI wires them.

```ts
export class MyCounter extends WebUIElement {
  @observable count = 0;

  constructor() {
    super();
    // ✗ Wrong: this runs before hydration, so the write is dropped and warns.
    // this.count = 3;
  }

  protected override mountedCallback(): void {
    // ✓ Correct: runs after hydration in every mode (eager, lazy, streamed, client).
    this.count = 3;
  }
}
```

If `count` should already read `3` in the server-rendered HTML, seed it in the SSR state instead of assigning it on the client at all.

For component-level islands that fetch data when mounted (outside a route's
`static loader()` + `ssrFresh`), check the read-only `this.$hydratedFromSSR`
property to avoid double-fetching right after initial SSR hydration:

```ts
export class LivePriceBadge extends WebUIElement {
  @observable price = '';

  protected override hydratedCallback(): void {
    // Server already rendered initial price on SSR; only fetch on client-created
    // or soft-navigated mounts.
    if (!this.$hydratedFromSSR) {
      void this.refreshPrice();
    }
  }
}
```

`$hydratedFromSSR` is `true` for eager, lazy-deferred (`w-hydrate="lazy"` /
`w-render="lazy"`), and streamed (`<boundary>`) SSR instances, `false` for
client-created mounts (`document.createElement`, `<if>`/`<for>` client
insertions, soft-navigation mounts), and sticky across disconnect/reconnect.

#### Development warning

Define `__WEBUI_DEV__` as `false` in your production bundler to remove the
development mismatch warning. For example, with esbuild:

```typescript
import { build } from 'esbuild';

await build({
  entryPoints: ['app.ts'],
  outdir: 'dist',
  bundle: true,
  format: 'esm',
  define: { __WEBUI_DEV__: 'false' },
  minify: true,
});
```


## When NOT to Hydrate

Do not add an authored module merely to render data.

**Skip hydration for:**

- **Static content pages** - about, docs, marketing, legal.
- **Read-only data displays** - lists, tables, cards with no user interaction. Server-rendered HTML is sufficient.
- **Layout components** - headers, footers, sidebars with only links. Standard `<a>` tags work without JS.

**Hydrate when a component needs:**

- Event handlers (`@click`, `@keydown`, `@input`)
- Reactive state updates (`@observable` properties that change)
- User input handling (forms, search, filters)
- Client-side data manipulation (sorting, filtering, pagination)

Scriptless components can still activate for soft navigation or browser-applied
state when the framework is loaded. Avoid an empty class; it is not required
for either capability.
