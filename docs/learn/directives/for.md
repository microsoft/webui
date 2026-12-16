---
title: "Lists and loops"
description: "Repeat HTML over JSON arrays, preserve item identity with explicit keys, and render finite trees with named loop bodies."
---

# `<for>` Loop Directive

Use `<for each="item in items">` to repeat HTML for each array item.
The directive itself adds no DOM wrapper.

## Basic Usage

```html
<for each="item in items">
  <div class="item">
    <h3>{{item.title}}</h3>
    <p>{{item.description}}</p>
  </div>
</for>
```

Each iteration binds `item` to the current value. Missing or empty arrays
render no items. For lists that reorder, use [explicit keys](#explicit-keys)
to keep DOM and component state attached to the same item.

## Using the Loop Variable

The loop variable (e.g., `item` in the example above) is available within the loop body and can be used with the `{{}}` signal syntax:

```html
<ul>
  <for each="person in people">
    <li>{{person.name}} ({{person.age}} years old)</li>
  </for>
</ul>
```

## Nested Loops

You can nest `<for>` directives to iterate over nested collections:

```html
<for each="category in categories">
  <h2>{{category.name}}</h2>
  <ul>
    <for each="product in category.products">
      <li>{{product.name}} - ${{product.price}}</li>
    </for>
  </ul>
</for>
```

## Condition Format

The `each` attribute must follow this format:

```
itemName in collectionName
```

Where:
- `itemName` is the name for the current item variable
- `collectionName` is the path to the array in the state object

Write the `each` expression directly, without binding braces.

## Recursive Loops

Give a loop an `id` to reuse its body. A self-closing `<for>` with the same `id`
renders that body for a different collection, including an item's children:

```html
<ul>
  <for id="tree-item" each="child in items">
    <li>
      <span>{{child.name}}</span>
      <if condition="child.children.length">
        <ul>
          <for id="tree-item" each="child in child.children" />
        </ul>
      </if>
    </li>
  </for>
</ul>
```

Each level binds `child` to its own item. Missing or empty child arrays stop
the nested repeat.
Use finite tree data and iterate over a smaller child collection at each level;
repeating the original collection indefinitely does not terminate.

An `id` is local to its entry or component file, so different files can both
define `tree-item`. Define its body once with a paired `<for>...</for>` and use
self-closing references elsewhere in that file. References may appear before
the definition. The defining loop also renders normally; it is not a hidden
template declaration. A second definition with children fails with
`duplicate-for-id`; use a self-closing reference instead.

A reference must use the definition's item name. For a definition using
`each="foo in bar"`, recurse with `each="foo in foo.children"`. The collection
`foo.children` is evaluated using the parent's `foo` first; each child then
becomes the new `foo` inside the shared body. Returning from the nested loop
restores the parent's binding. A reference reuses only the body, not the
definition's original collection expression.

IDs are static, non-empty names containing ASCII letters, digits, `_`, or `-`.
`id` is the only supported naming attribute; replace `template` with `id` on
definitions and references. The removed `template` spelling is a build error.
An unknown reference, duplicate definition, incompatible item variable, or
conflicting identifier fails the build with an actionable diagnostic.

Recursive repeats use the same positional or explicit-key reconciliation as
ordinary repeats. Put an optional `key` on the definition's first concrete
child; references reuse that key, with uniqueness checked within each sibling
collection.

Named recursion is supported in server-rendered templates and the native WebUI
client. FAST component builds reject named references with
`fast-named-for-unsupported`; use the WebUI plugin for interactive recursive
trees or ordinary nested loops in FAST components.

## Notes and Limitations

- The collection must be an array
- The item variable is only available within the loop body
- You can access nested properties of the item using dot notation
- A missing collection renders zero items; a present non-array collection is a rendering error
- **Unnamed empty `<for>` bodies** (with no children) are silently skipped.
  A paired named loop can define an empty body; a self-closing named loop is a reference.

## Repeat Reconciliation

When an `@observable` array changes on the client, the `<for>` block reconciles
by array position by default. The existing block at index `i` receives the
current item at index `i`; new tail items are appended and excess tail blocks
are removed.

| Collection change | Runtime behavior |
|-------------------|------------------|
| Append | Reuse existing blocks and create the new tail |
| Truncate | Reuse the shared prefix and remove the excess tail |
| Replace or reorder | Rebind existing blocks at each position |

Duplicate values and duplicate attributes are safe. Dynamic attributes never
act as hidden keys, so changing their order cannot change reconciliation.

```html
<for each="tag in tags">
  <span class="{{tag.className}}">{{tag.label}}</span>
</for>
```

Because identity is positional, reordering items does not move their existing
subtrees by logical item. Browser-owned state such as focus or an uncontrolled
input value remains associated with its position.

### Mutable vs. immutable row items

When a collection updates, WebUI scopes reused row updates to item-dependent
bindings (skipping unchanged outer-scope bindings inside each row):

- **Mutable (non-frozen) objects** always re-evaluate their item bindings by
  default, so in-place mutations followed by reassigning the collection continue
  to update.
- **Primitive items** (`string`, `number`, `boolean`, `null`, `undefined`) and
  **`Object.freeze()` row objects** whose template reads only direct item
  properties (and has no native live-property bindings such as `:value` or
  `:checked` referencing the item) are skipped in O(1) when the same value or
  reference remains at that row.
- **Opt-in `<for ... immutable>` snapshot rows:** Add the boolean `immutable`
  attribute to `<for>` when your application replaces row objects on change
  instead of mutating them in place:

  ```html
  <for each="entry in entries" key="{{entry.id}}" immutable>
    <article>
      <strong>{{entry.author.name}}</strong>
      <entry-card :entry="{{entry}}"></entry-card>
    </article>
  </for>
  ```

  With `immutable`, unchanged rows skip in O(1) by `Object.is` identity even
  without `Object.freeze()`, and even when the row body reads nested paths
  (`entry.author.name`), forwards `:prop` bindings to child components, or
  contains nested `<for>` loops. Outer-scope bindings inside each row still
  update normally whenever their outer root changes, and rows binding native
  live form-control properties (`:value`, `:checked`, `:selected`) to the loop
  item continue to reconcile. On recursive named loops, place `immutable` on
  the defining `<for id="...">` - self-closing references inherit it and fail
  with `invalid-for-immutable` if they redeclare it.
- **Frozen / immutable stability contract:** Frozen and `<for immutable>` rows
  are treated as immutable value snapshots whose bound properties hold stable
  values (not getters reading external mutable state and not nested objects or
  arrays mutated in place). Replace the row object with a new snapshot whenever
  its bound values change.

### Explicit keys

Use an explicit key when reordered, prepended, or removed items must retain
their existing DOM and component-local state. Keyed updates move only the
minimum out-of-order subset of items, and contiguous newly mounted or inserted
rows are coalesced into a single `DocumentFragment` insertion. On browsers that
support atomic `moveBefore()`, moved items stay connected without firing
`disconnectedCallback()` or `connectedCallback()`, preserving live DOM state
such as focus and active custom elements. When `moveBefore()` is unavailable or
falls back to `insertBefore()`, WebUI still retains node identity and restores
focus when possible, though custom elements run `disconnectedCallback()` and
`connectedCallback()` during the move:

```html
<for each="item in items" key="{{item.id}}">
  <todo-row title="{{item.title}}"></todo-row>
</for>
```

Authoring `key` directly on `<for>` also supports multi-element bodies (such as
`<dt>` + `<dd>` pairs) and mutually exclusive `<if>` branches without repeating
`key` on each child:

```html
<dl>
  <for each="entry in entries" key="{{entry.slug}}">
    <dt>{{entry.term}}</dt>
    <dd>{{entry.definition}}</dd>
  </for>
</dl>
```

You may alternatively place `key="{{item.id}}"` on the first concrete element
inside `<for>` (leading `<if>` wrappers are transparent):

```html
<for each="item in items">
  <todo-row key="{{item.id}}" title="{{item.title}}"></todo-row>
</for>
```

For an array of unique strings or finite numbers, key the item itself:

```html
<for each="tag in tags" key="{{tag}}">
  <span>{{tag}}</span>
</for>
```

Specify `key` on `<for>` or on its first concrete child element, not both. A
nested `<for>` owns its own key. Putting `key` on `<if>`, `<outlet>`, a
self-closing `<for id="..." />` reference, or both `<for>` and a child element
fails with `invalid-for-key`.

The value must be a single binding to the loop variable or a dot-separated
property path rooted at it. Calls, brackets, operators, static values, empty
paths, unrelated variables, and `key` on another regular element fail with the
same diagnostic.

`key` is compiler-only metadata: it does not render into SSR or browser-created
HTML and does not become a reactive attribute binding. `data-key` remains a
normal application-visible attribute and does not control repeat identity.

Key values must be unique strings or finite numbers. If an update produces a
duplicate or invalid value, WebUI warns once and safely uses positional
reconciliation for that update. A later valid update re-establishes keyed
identity.
