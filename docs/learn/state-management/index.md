---
title: "State management"
description: "Shape JSON for the first render, resolve paths and loop scopes, and keep browser-facing state free of secrets."
---

# State Management

Pass a JSON object to the renderer for the initial page. Templates read it
through dotted paths. Add browser-owned state only for values that interactive
code reads or changes; see [Interactivity](/learn/interactivity).

## State Structure

State is a flat or nested JSON object. Template bindings reference values using dot notation:

```json
{
  "title": "My App",
  "user": {
    "name": "Alice",
    "role": "admin",
    "profile": {
      "avatar": "/img/alice.png"
    }
  },
  "items": [
    { "id": "1", "label": "First", "done": false },
    { "id": "2", "label": "Second", "done": true }
  ]
}
```

```html
<h1>{{title}}</h1>
<img src="{{user.profile.avatar}}" alt="{{user.name}}" />
```

## Path Resolution

Bindings support these paths:

| Pattern | Example | Resolves to |
|---------|---------|-------------|
| Simple property | `title` | `"My App"` |
| Nested property | `user.profile.avatar` | `"/img/alice.png"` |
| Array index | `items.0.label` | `"First"` |
| Array length | `items.length` | `2` |

Paths are resolved at render time. If a path doesn't exist in the state, text
bindings render as empty. An attribute whose entire value is a binding is
omitted when the value is missing or `null`. An explicit empty string still
renders an empty attribute, such as `pattern=""`; zero and `false` are also
preserved as attribute values. Mixed static and dynamic attribute values retain
their static text.

In conditions, a missing identifier is
a falsy operand: `<if condition="path">` does not render, while
`<if condition="!path">` does render. No error is reported for a missing
identifier path.

## State in Loops

Inside `<for>`, use the loop variable to read the current item. Global state
remains available:

```html
<for each="item in items">
  <!-- Use the moniker to access loop item fields -->
  <p>{{item.label}}</p>
  
  <!-- Global state is still accessible -->
  <span>by {{user.name}}</span>
</for>
```

### Scoping Rules

- **Loop items** are accessed via their moniker (e.g. `item.label`, `item.id`); global state remains accessible alongside them
- **Global state** is accessible throughout a template unless shadowed by an active loop moniker or a forwarded component input
- **Nested loops**: all active loop items remain accessible by their monikers (e.g. `{{category.name}}` inside a `product` loop). Inner loop monikers can shadow global state keys but do not hide outer loop monikers.
- **Components inside loops**: do **not** automatically inherit loop-item fields. Pass the data you need via component attributes (e.g. `&lt;contact-card name="{{contact.name}}"&gt;`), and inside the component template use the attribute names (e.g. `{{name}}`).
- **Forwarded component inputs**: a forwarded whole-value attribute (`href="{{missingUrl}}"`) or property (`:items="{{missingItems}}"`) bound on a component host shadows any outer/global state key of the same name during SSR even when the parent expression does not resolve. The binding stays absent inside the component rather than forwarding `""` or falling back to a colliding global key; ordinary host-only attributes (`class`, `style`, `role`, and `data-*`) stay on the host and do not shadow component state. See [Attribute directives](/learn/directives/attributes#missing-component-inputs-during-ssr).

```html
<for each="category in categories">
  <h2>{{category.name}}</h2>
  <for each="product in category.products">
    <!-- "product.*" is the inner loop item -->
    <!-- "category.*" is still accessible - outer loop monikers stay in scope -->
    <!-- "title" resolves from global state -->
    <p>{{category.name}}: {{product.name}} - {{product.price}}</p>
  </for>
</for>
```

## State in Conditions

`<if>` directives can reference both local (loop) and global state in the same condition:

```html
<for each="item in items">
  <if condition="item.done && showCompleted">
    <span class="done">{{item.label}}</span>
  </if>
</for>
```

Here, `item.done` comes from the loop item and `showCompleted` comes from global state.

## Designing State for WebUI

### Keep it flat where possible

Use names that make bindings easy to read. Both flat and nested objects work;
avoid adding nesting that serves no purpose:

```json
// Flat access: {{userName}}
{
  "userName": "Alice",
  "userRole": "admin"
}

// Nested access: {{user.profile.name}}
{
  "user": { "profile": { "name": "Alice" } }
}
```

### Structure collections as arrays of objects

Use arrays for collections. Objects keep each item's related fields together:

```json
{
  "contacts": [
    { "id": "1", "name": "Alice", "email": "alice@example.com", "avatar": "/img/alice.png" },
    { "id": "2", "name": "Bob", "email": "bob@example.com", "avatar": "/img/bob.png" }
  ]
}
```

### Provide all state upfront

For a buffered response, supply everything needed for the first render.
Missing text renders empty; missing whole-binding attributes are omitted.
A missing condition identifier is falsy, so its positive branch is hidden and
its negated branch is shown. If data becomes ready at different times, use
[streaming boundaries](/learn/directives/boundary) instead.

```json
// ✅ Complete - every binding has data
{
  "title": "Contacts",
  "contacts": [...],
  "showSearch": true,
  "emptyMessage": "No contacts found"
}

// ⚠️ Partial - "emptyMessage" renders empty, "showSearch" condition evaluates to false
{
  "title": "Contacts",
  "contacts": [...]
}
```

### Keep render state complete; project only browser transport

State projection does not change what the server renderer may read. Keep the
request state complete for every SSR binding, condition, loop, and event
argument. The WebUI plugin automatically projects whole `@observable` and
`@attr` values for proven components, plus the fields needed by event arguments
(and external bundlers can supply exact module-graph proof via
`compileProjection()` from `@microsoft/webui/build.js`).
Soft navigation also includes state needed to render the destination.
Unproven components keep full state with a build warning. Pass
`project.id` rather than `project` if the handler only needs the ID.
See [Hydration](/build/hydration#build-time-state-projection).

Projection reduces the browser payload; it is not an access-control boundary.
Never place credentials, private tokens, or other secrets in render state.

### SSR State Completeness for Route Pages

When using routing, each route page template has its own bindings. Every
`<for>`, `<if>`, and `{{binding}}` in the page template must have its key
populated in the server state JSON.

```html
<!-- email-detail.html -->
<h2>{{subject}}</h2>
<for each="msg in messages">
  <email-message body="{{msg.body}}"></email-message>
</for>
```

The server must provide both `subject` and `messages`:

```json
{
  "subject": "Q4 Budget Review",
  "messages": [
    { "body": "Please review the attached spreadsheet..." }
  ]
}
```

If `messages` is an empty array `[]`, the `<for>` loop correctly renders
zero items - even if the client would populate it later. The server is
the source of truth for the initial render.

### Use boolean flags for conditionals

Use real booleans for decisions supplied by the server. For values already
derivable from state, prefer a supported expression such as
`<if condition="items.length">` rather than maintaining a separate `hasItems`
flag:

```json
{
  "isAdmin": true,
  "hasItems": true,
  "showBanner": false
}
```

```html
<if condition="isAdmin">
  <div class="admin-panel"></div>
</if>
<if condition="!hasItems">
  <p>{{emptyMessage}}</p>
</if>
```

## Client-Side Reactive State

Initial display data comes from server JSON. When an interactive component
needs mutable client state, `@microsoft/webui-framework` provides low-level,
property-based reactivity without requiring an application-wide store:

- **`@observable`** tracks internal component state that TypeScript reads or
  mutates after hydration.
- **`@attr`** (string or `{ mode: 'boolean' }`) reflects public HTML attributes
  and stays reactive on the component.
- **Batched targeted updates:** assigning an `@observable` or `@attr` property
  updates only the bindings that depend on it, coalesced into one microtask per
  turn. Replace objects or arrays on assignment (`this.items = [...]`) rather
  than relying on unobserved nested mutations.
- **`<property>Changed(oldValue, newValue)`** runs once after mount with
  `oldValue` as `undefined`, then synchronously on each live assignment.
- **`await this.$whenRendered()`** waits for the current batched render,
  affected WebUI descendants, and activated lazy regions before running
  DOM-dependent code such as `focus()`.

Keep display-only values in server state JSON rather than declaring unused
observables. See [Interactivity](/learn/interactivity) for full lifecycle
rules.

### Composing with External Client Stores

WebUI's low-level `@observable` model composes cleanly with any
framework-agnostic external store (plain subscriber stores, signals, atoms, or
event emitters). Seed the initial value in server state JSON for matching SSR,
subscribe after hydration, assign store snapshots to `@observable` fields, and
unsubscribe on disconnect:

```typescript
import { WebUIElement, observable } from '@microsoft/webui-framework';
import { cartStore } from '../stores/cart.js';

export class CartSummary extends WebUIElement {
  @observable itemCount = 0;
  private hydrated = false;
  private unsubscribe?: () => void;

  protected override hydratedCallback(): void {
    this.hydrated = true;
    this.connectStore();
  }

  override connectedCallback(): void {
    super.connectedCallback();
    if (this.hydrated) this.connectStore();
  }

  override disconnectedCallback(): void {
    this.unsubscribe?.();
    this.unsubscribe = undefined;
    super.disconnectedCallback();
  }

  private connectStore(): void {
    if (this.unsubscribe) return;
    this.itemCount = cartStore.getSnapshot().itemCount;
    this.unsubscribe = cartStore.subscribe((snapshot) => {
      this.itemCount = snapshot.itemCount;
    });
  }
}

CartSummary.define('cart-summary');
```

Subscribing after `hydratedCallback()` avoids writing `@observable` state
before SSR adoption, while re-subscribing in `connectedCallback()` keeps the
component working if it is disconnected and reconnected (for example, across
DOM moves or `keep-alive` routes).

## HTML Escaping

By default, signal values are HTML-escaped to prevent XSS:

| Syntax | Escaping | Use case |
|--------|----------|----------|
| `{{value}}` | Escaped | User-provided text, names, labels |
| `{{{value}}}` | Raw (unescaped) | Pre-sanitized HTML content |

> ⚠️ Never use triple braces for user input or URL parameters. An attacker could inject `<script>` tags.

## Learn More

- [Signals](/learn/directives/signals) - Escaping and raw HTML
- [For loops](/learn/directives/for) - Iterating over collections
- [If conditions](/learn/directives/if) - Conditional rendering
- [Integrations](/build/integrations/) - Passing state to a native renderer