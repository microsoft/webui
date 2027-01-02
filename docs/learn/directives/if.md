---
title: "Conditional rendering"
description: "Render a region with if conditions, comparisons, and logical operators, using the same truthiness rules on server and client."
---

# `<if>` Conditional Directive

Use `<if condition="...">` to include a region when its condition is truthy.
The directive does not create an extra DOM element.

Its attributes are `condition`, optional `lazy` (with an optional prefetch
trigger), and optional component-scoped `@window:<event>` / `@document:<event>`
global event listeners (with optional `.capture` and `.passive` modifiers; see
[Global Event Listeners](../interactivity#global-event-listeners-window-and-document)).
Unsupported attributes, including `id` and local `@event` bindings, are build
errors.

## Basic Usage

```html
<if condition="isLoggedIn">
  <div class="welcome">Welcome back, {{username}}!</div>
</if>
```

The welcome message renders when `isLoggedIn` is truthy in the current state.

## Lazy bodies

Add `lazy` to keep an ordinary template body out of the startup client bundle
while its condition is false. The build compiles the body into a code-split ES
module that loads on demand when the condition becomes true:

```html
<if condition="settingsReady" lazy>
  <h2>Settings</h2>
  <p>{{displayName}}</p>
</if>
```

Bare `lazy` (or `lazy="demand"`) loads on demand when the condition becomes true,
or warms ahead of time when code calls `$prefetch()`.
Use `lazy="intent"` to prefetch on interaction anywhere inside the owning
component, `lazy="idle"` when the browser is idle, or `lazy="eager"` right after
startup. An initially true condition still renders on the server. The body keeps
its owning template's state, events, refs, and loop scope; it does not become a
component, and DOM-mode rules are unchanged. Await `this.$whenRendered()` after
turning the condition on before you use refs inside the body.

Use one `<if lazy>` at coarse-grained, initially-false boundaries (a secondary
section, dialog host, drawer, or popover) rather than micro-splitting tiny
fragments (`< 1-2 KiB` gzipped), icons, skeletons, or error states. Do not nest
`<if lazy>` when the inner branch activates on the same render or click as the
outer branch or for tiny sub-UI inside an already-lazy component; reserve nested
`<if lazy>` for genuinely heavy sub-surfaces opened by a distinct secondary user
interaction, paired with `@pointerenter` / `@focus` `$prefetch(path)`. See
[lazy template bodies](../lazy) for setup, boundary design, triggers,
prefetching from code, failures, and styles.

## Condition Expressions

Write the expression directly in `condition`, without binding braces:

### Simple Identifier

```html
<if condition="isAdmin">
  <!-- Admin-only content -->
</if>
```

### Comparison Operations

```html
<if condition="user.age > 18">
  <!-- Adult content -->
</if>
```

Supported comparison operators:
- `>` (greater than)
- `<` (less than)
- `==` (equal to)
- `!=` (not equal to)
- `>=` (greater than or equal to)
- `<=` (less than or equal to)

### Logical Operations

```html
<if condition="isAdmin && isActive">
  <!-- Active admin content -->
</if>
```

Supported logical operators:
- `&&` (logical AND)
- `||` (logical OR)

### Negation

```html
<if condition="!isBlocked">
  <!-- Content for non-blocked users -->
</if>
```

## Notes and Limitations

- Conditions may nest; each expression supports at most 5 logical operators
  (at most 6 operands). Exceeding 5 logical operators or mixing `&&` and `||`
  emits the `unsupported-condition-operators` warning and fails codegen/render.
  When consolidating sibling `<if>` or `<if lazy>` branches into one compound
  `a || b || c` wrapper, keep it within 5 logical operators or expose a single
  derived boolean so SSR and client evaluation stay compatible.
- You cannot mix different types of logical operators (`&&` and `||`) in the same condition
- Parentheses for grouping are not supported
- The condition is evaluated against the current state object

## Truthiness Rules

The `<if>` condition evaluator uses the same rules on the server and client.
Scalars follow JavaScript truthiness. Unlike JavaScript, empty arrays and
objects are falsy; nonempty collections are truthy.

| Value | Truthy? | Example |
|-------|---------|---------|
| `true` (boolean) | ✅ Yes | `@observable show = true` |
| `false` (boolean) | ❌ No | `@observable show = false` |
| `0` (number) | ❌ No | `@observable count = 0` |
| `1` or any non-zero number | ✅ Yes | `@observable count = 5` |
| `""` (empty string) | ❌ No | `@observable name = ''` |
| `"hello"` (non-empty string) | ✅ Yes | `@observable name = 'Alice'` |
| `"false"` (string) | ⚠️ **Yes** | Non-empty string is truthy! |
| `[]` (empty array) | ❌ No | `@observable items = []` |
| `{}` (empty object) | ❌ No | `@observable options = {}` |
| Nonempty array or object | ✅ Yes | `[0]` or `{ enabled: false }` |
| `null` / missing identifier | ❌ No | Missing state key |

A missing identifier is a falsy operand, not a failure of the complete
expression. Therefore `<if condition="missingPath">` does not render, while
`<if condition="!missingPath">` does render. This applies to dotted paths in
loop scopes, such as `!item.optionalFlag`.

<webui-blockquote appearance="warning" title="Warning" icon="⚠️">

The string `"false"` is truthy because it is a non-empty string. Never use
`@observable show = 'false'` with `<if condition="show">`. Use a real boolean:
`@observable show = false`.

</webui-blockquote>

Both `<if condition="items">` and `<if condition="items.length">` test whether
an array is nonempty. Use `.length` in comparisons such as
`<if condition="items.length > 1">` when the count matters. Nested collection
paths such as `<if condition="actions.trailing">` use the same rules.

### Supported Expression Patterns

| Pattern | Example |
|---------|---------|
| Simple truthiness | `<if condition="isActive">` |
| Negation | `<if condition="!isBlocked">` |
| Dot paths | `<if condition="items.length">` |
| Comparisons | `<if condition="status == 'active'">` |
| Compound AND | `<if condition="isAdmin && isActive">` |
| Compound OR | `<if condition="hasEmail \|\| hasPhone">` |

Each side of a comparison is a literal (number, quoted string, `true`, `false`)
or a dotted state path. There is no arithmetic and there are no function calls -
`<if condition="currentIndex == items.length - 1">` compares against a state key
literally named `items.length - 1`, never resolves, and is silently false. Send a
precomputed `lastIndex` from the server instead.
