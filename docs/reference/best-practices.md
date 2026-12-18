---
description: Avoid common WebUI authoring mistakes in initial state, observable updates, attributes, refs, and DOM mode.
---

# Best Practices

Use this as an authoring checklist. For a complete setup, follow
[getting-started lessons](/start/#start-here); for optimization choices, use the
[performance guide](/build/performance).

## SSR State Completeness

Trace each initial binding back to server state or a component attribute.
The server does not execute TypeScript field initializers or computed getters.

```html
<h1>{{product.name}}</h1>
<if condition="product.inStock">
  <p>{{product.quantity}} available</p>
</if>
```

```json
{
  "product": {
    "name": "Desk lamp",
    "inStock": true,
    "quantity": 12
  }
}
```

Missing text paths render empty; a missing condition identifier is falsy.
A whole-binding attribute is omitted for missing or `null` values, while
`""`, `0`, and `false` remain values. Do not rely on these fallbacks to catch
spelling mistakes.

## Use Template Expressions, Not Shadow Observables

Do not maintain both `items` and `hasItems` when the latter only mirrors
`items.length`. Bind the condition directly:

```html
<if condition="items.length">
  <p>{{items.length}} results</p>
</if>
```

### Supported condition expressions

Use paths, negation, comparisons, and limited logical operators:

```html
<if condition="isLoggedIn && hasPermission">...</if>
<button ?disabled="{{currentIndex == 0}}">Previous</button>
```

Text bindings only look up paths. Arithmetic, function calls, ternaries,
grouping parentheses, mixed `&&`/`||`, and more than five logical operators
are not supported. Compute more complex initial display values on the server,
then update them explicitly if browser interactions change their inputs.

## Boolean Attributes

### Use `@attr({ mode: 'boolean' })` for True/False State

For a custom element's boolean API:

```typescript
@attr({ mode: 'boolean' }) disabled = false;
```

For native or custom HTML boolean attributes, bind presence with `?`:

```html
<button ?disabled="{{isSaving}}">Save</button>
<input type="checkbox" ?checked="{{isSelected}}">
```

### The String `"false"` Trap

`disabled="false"` still disables a button because the attribute is present.
Use actual JSON booleans, not strings.

ARIA attributes are different: they often need a literal `"true"` or `"false"`
value. For example, use `aria-pressed="{{isActive}}"`, not
`?aria-pressed`.

## Observable Truthiness in `<if>` Conditions

WebUI uses the same rules on the server and browser. Unlike JavaScript, empty
arrays and objects are falsy.

| Value | Truthy? |
| --- | --- |
| `true`, a nonzero number, a nonempty string | Yes |
| `"false"` or `"0"` | Yes; both are nonempty strings |
| `false`, `0`, `""`, `null`, a missing path | No |
| `[]` or `{}` | No |
| A nonempty array or object | Yes, even if its contents are falsy |

### Common patterns

```html
<if condition="items">...</if>
<if condition="items.length > 1">...</if>
<if condition="!isLoading">...</if>
```

Use `.length` when comparing counts, and explicit booleans for independent
conditions.

<span id="react-patterns-to-avoid"></span>

## State and DOM Pitfalls

These are WebUI-specific rules, not rules against React. Immutable state
updates are valid in WebUI too. Choose the update that matches the observable
contract and the operation.

### 1. Updating One Item in an Observable Array

Both `@observable` and `<for>` compare references with `Object.is` — reassigning
an array skips any reused row whose item reference is unchanged. Replace the
changed item object while keeping untouched item references intact:

```typescript
toggleItem(id: string): void {
  this.items = this.items.map(item =>
    item.id === id ? { ...item, selected: !item.selected } : item,
  );
}
```

Do **not** mutate `item.selected = !item.selected` in place before
`this.items = [...this.items]` — because `item` keeps the same object reference,
`<for>` skips reconciling that row. Equally, do not clone every item in the
array unconditionally, or unchanged rows cannot skip in O(1). Use stable repeat
keys to preserve row identity when membership or order changes.

### 2. Changed-Callback Chains

A property callback is named `<property>Changed(oldValue, newValue)`, such as
`itemsChanged`. It runs after mounting for initial state, then synchronously on
live assignments; template updates are batched separately.

Use these callbacks for effects that genuinely follow an assignment. Avoid
chains of callbacks just to keep multiple copies of derived state in sync.
Compute the initial value on the server and update it with the operation that
changes its inputs, as the [Todo count](/start/todo-app#6-client-side-component-classes)
does.

### 3. Shadow Observables

If a value is display-only, keep it in server state. If two paths can render
directly, do not add another observable just to join them:

```html
<span>{{firstName}} {{lastName}}</span>
```

Not every derived value can be expressed in a template. A formatted total or
filtered count can be legitimate state; supply its initial value and keep its
later updates together.

### 4. Manual DOM Sync via `w-ref`

Keep state in properties, not in DOM text or attributes. Bind what the UI should
display:

```html
<button
  aria-pressed="{{isActive}}"
  ?data-active="{{isActive}}"
  @click="{toggle()}"
>
  Favorite
</button>
```

Use a braced ref such as `w-ref="{inputEl}"` for `focus()`, `showModal()`, or
another imperative browser API. Use `@input` to read user input from the event,
not a ref to synchronize application state manually.

### 5. Manual `classList` Toggle

Bind a styling attribute and let CSS respond:

```css
button[data-active] {
  font-weight: 700;
}
```

Keep layout, transitions, and animations in CSS. Honor
`prefers-reduced-motion` when adding motion.

## Lazy Boundary Pitfalls

`<if lazy>` works best when boundaries stay coarse, waterfall-free, and cleanly
separated from mount-time code. Avoid these common mistakes:

1. **Micro-splitting small fragments:** Wrapping `< 1-2 KiB` gzipped markup,
   individual `<svg>` icons, short error `<p>` tags, empty states, loading
   skeletons, or individual sibling notice bars in separate `<if lazy>` blocks
   costs more in pack metadata, manifest overhead, and async fetches than
   inlining. Place **one** `<if lazy>` around an entire secondary section,
   dialog host, drawer, or popover with non-lazy inner `<if>` branches. When
   consolidating sibling conditions into `a || b || c`, stay within the
   5-logical-operator `<if>` limit (never mixing `&&` and `||`), or expose a
   single derived boolean when combining more than 6 branches.
2. **Same-action `<if lazy>` waterfalls and tiny nested packs:** Do not nest
   `<if lazy>` (intra-template or across components) when the inner branch
   activates on the **same render or click** as the outer branch (turning one
   action into a 2-3x serial round-trip waterfall), or for tiny sub-UI
   (`< 1-2 KiB` gzipped, errors, spinners, small tabs) inside an already-lazy
   component. Nested `<if lazy>` is appropriate when a **distinct secondary user
   interaction** inside an already-lazy surface opens a genuinely heavy
   sub-surface (such as a code editor/workspace or rich picker inside a lazy
   drawer or modal), paired with `@pointerenter` / `@focus` prefetching: use
   `prefetchLazy(this, { path, mode: 'ready' })` after the outer body loads for
   same-template nesting (since `$prefetch(path)` only scans the owner's root
   template), or the child component's own `$prefetch(path)` when a separate
   component owns the inner region.
3. **Marking SSR-initial or feedback states `lazy`:** Keep SSR-initially-`true`
   regions, default-open tabs, sign-in/landing views, SSR-rendered notices,
   loading skeletons, and error/empty fallbacks inline so FCP, hydration, and
   immediate feedback are never delayed.
4. **Importing feature barrels on mount or eagerly pre-registering lazy-only
   components:** Do not unconditionally `import()` a barrel module of dialogs,
   menus, or pickers inside `hydratedCallback()` / `connectedCallback()`, and
   do not list `<if lazy>`-only components in eager route preload lists or
   static imports (`lazy-static-import-defeat`). Keep post-hydration boot in a
   tiny isolated module, let `lazy.webui.js` load lazy-only components on
   demand, pair intent triggers with `@pointerenter`/`@focus` `$prefetch()` or
   `prefetchLazy()`, and remove stale prefetch calls whenever `lazy` is removed
   from a branch.

See [Designing lazy boundaries](/learn/lazy#designing-lazy-boundaries) for
examples.

## Route-Scoped State

Prepare the data the current page needs, not every application collection.
Projection manifests can reduce browser hydration state, but do not replace
server data selection or access control.

Never put secrets in render state. See
[Build-Time State Projection](/build/hydration#build-time-state-projection)
for the optional payload optimization.

## Light DOM vs Shadow DOM

Use Light DOM when shared styles and document composition are intentional.
Its CSS is global in its containing tree. Use Shadow DOM for native slots,
host selectors, or a style boundary.

Unwrapped components default to Shadow. A sole bare `<template>` selects
Light; a sole open wrapper keeps a component Shadow even in a `--dom light`
build:

```html
<template shadowrootmode="open">
  <slot></slot>
</template>
```

`<slot>`, `:host`, `:host-context`, and `::slotted` are rejected in effective
Light components. A policy wrapper with `w-render` or `w-hydrate` does not
itself select a DOM mode.

## Summary

Before shipping a component:

- Verify its initial display with JavaScript disabled.
- Provide initial data on the server; do not derive it in a constructor.
- Add browser behavior and observables only where used.
- Notify observable setters when changing collections.
- Use native controls, labeled inputs, template bindings, and stable keys.
- Keep `<if lazy>` boundaries coarse-grained and initially-false, reserve nested
  `<if lazy>` for heavy sub-surfaces opened by a distinct secondary interaction
  with prefetching, and keep mount-time hydration boot separate from
  intent-loaded modules.
- Choose Light or Shadow DOM deliberately, and keep browser state public.
