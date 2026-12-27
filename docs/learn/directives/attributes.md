---
title: "Attribute and property bindings"
description: "Bind text attributes, conditional boolean attributes, and structured child properties from template state."
---

# Attribute Directives

Use an ordinary binding for an attribute value, `?` for conditional presence,
or `:` to pass a value to a child DOM property.

## Simple Dynamic Attributes

Use `{{}}` inside an attribute value to bind it to a state value:

```html
<a href="{{url}}">{{linkText}}</a>
<img src="{{imageUrl}}" alt="{{imageAlt}}" />
```

### Example

State:
```json
{
  "url": "https://example.com",
  "linkText": "Visit Example"
}
```

Output:
```html
<a href="https://example.com">Visit Example</a>
```

A whole-binding attribute is omitted when its value is missing or `null`.
Empty strings, `0`, and `false` remain attribute values; use `?` when presence
should depend on truthiness. Mixed attributes keep their static text.

### Missing Component Inputs During SSR

When a parent binds a forwarded whole-value component attribute
(`href="{{missingUrl}}"`) or property (`:items="{{missingItems}}"`) whose
source does not resolve during SSR, the binding stays absent inside the
component and shadows any outer state key with the same name. An explicit empty
string (`""`) stays present and forwards as `""`. Ordinary host-only attributes
(`class`, `style`, `role`, and `data-*`) stay on the host element and do not
enter or shadow component state.

Component (`my-link.html`):
```html
<template><a href="{{href}}">{{href}}</a></template>
```

Host template:
```html
<my-link href="{{missingUrl}}"></my-link>
```

With state `{ "href": "https://global.example" }` (`missingUrl` is missing),
both the host and the inner `<a>` omit `href`, `{{href}}` renders empty, and
the outer `href` key does not leak in:

```html
<my-link><a></a></my-link>
```

With state `{ "missingUrl": "" }`, the explicit empty string is forwarded to
both elements:

```html
<my-link href=""><a href=""></a></my-link>
```

The same shadowing rule applies to `:prop="{{missingSource}}"` bindings: an
unresolved source stays absent inside the component instead of falling back to
a same-named key in outer state.

## Boolean Attributes (`?` prefix)

Prefix an attribute name with `?` to make it conditional. The attribute is only rendered if the bound expression evaluates to a truthy value:

```html
<button ?disabled={{isDisabled}}>Submit</button>
<input type="checkbox" ?checked={{isSelected}} />
```

The value **must** be a pure binding: either a single path or an expression
accepted by `<if condition="...">`. Plain text and mixed static/dynamic values
cause the attribute to be silently dropped.

### Prefer Expressions Over Mirror Observables

Derive presence from existing state rather than maintaining parallel
`isFirst`, `isLast`, or `isSelected` observables:

```html
<!-- ✅ Good: derive from existing state -->
<button ?disabled="{{currentIndex == 0}}">Prev</button>
<button ?disabled="{{currentIndex == lastIndex}}">Next</button>
<option ?selected="{{item.id == selectedId}}">{{item.name}}</option>

<!-- ❌ Avoid: mirror observables that duplicate derivable state -->
<!-- @observable isPrevDisabled, isNextDisabled, isItemSelected — every
     update path now has to remember to recompute them. -->
<button ?disabled="{{isPrevDisabled}}">Prev</button>
```

The expression updates when a referenced value changes; a separate flag would
need to be kept in sync.

On native controls, attribute bindings set HTML defaults. The browser
decides how those defaults affect the live value, selection, and form reset.
For example, `?checked` and `?selected` set attribute presence; they do not
assign `checked` or `selected`. A plain `checked="0"` still counts as
present, so use `?checked` for boolean state. Use an explicit property binding
such as `:value`, `:checked`, or `:selected` when you intend to assign the live
DOM property, and `@input` or `@change` to read user edits into application
state. A `<textarea>` takes its HTML default from its content
(`<textarea>{{note}}</textarea>`), or binds its live value with an empty body
(`<textarea :value="{{note}}"></textarea>`).

An unkeyed `<for>` reuses controls by position. If you remove or reorder
items, an unsaved edit can stay on that position and appear on a different
item. Use [explicit keys](/learn/directives/for#explicit-keys) to keep edits
with their item.

Expressions compare a dotted path against a literal or another dotted path. There is **no arithmetic**: `{{currentIndex == items.length - 1}}` is read as a comparison against a state key literally named `items.length - 1`, which never resolves, so the attribute is silently never rendered. Supply a precomputed `lastIndex` instead. A bare `.length` is fine on its own (`{{items.length > 0}}`).

### Dotted Paths

Boolean attributes support dotted path notation to access nested state:

```html
<div ?hidden={{layout.isPinned}}>Pinned content</div>
```

### Valid and Invalid Examples

```html
<!-- ✅ Valid: pure handlebars expression -->
<button ?disabled={{isDisabled}}>Click</button>

<!-- ✅ Valid: dotted path -->
<input ?checked={{form.agreed}} />

<!-- ✅ Valid: comparison expression (preferred over mirror observables) -->
<button ?disabled={{currentIndex == 0}}>Prev</button>
<option ?selected={{item.id == selectedId}}>{{item.name}}</option>

<!-- ❌ Invalid: plain value (attribute silently dropped) -->
<button ?disabled="true">Click</button>

<!-- ❌ Invalid: mixed content (attribute silently dropped) -->
<input ?checked="Hello {{name}}" />
```

### Example

State:
```json
{
  "isDisabled": true,
  "isSelected": false
}
```

Template:
```html
<button ?disabled={{isDisabled}}>Submit</button>
<input type="checkbox" ?checked={{isSelected}} />
```

Output:
```html
<button disabled>Submit</button>
<input type="checkbox" />
```

## Property Bindings (`:` prefix)

Prefix a name with `:` to write a DOM property directly — either structured
values on a custom element or live control properties on supported native HTML
elements:

```html
<!-- Custom element properties (objects, arrays, primitives) -->
<my-component :config="{{settings}}"></my-component>
<my-component :prop1="{{val1}}" :prop2="{{val2}}"></my-component>

<!-- Supported native control properties -->
<input type="text" :value="{{query}}" @input="{onInput(e)}" />
<input type="checkbox" :checked="{{isDone}}" :indeterminate="{{isMixed}}" />
<input type="radio" name="group" value="{{g}}" :checked="{{selectedGroup == g}}" />
<textarea :value="{{notes}}" @input="{onNotesInput(e)}"></textarea>
<option value="{{item.id}}" :selected="{{item.id == selectedId}}">{{item.name}}</option>
```

On native elements, `:` supports a curated set of safe live form-control DOM
properties on their matching HTML elements: `:value` (`<input>` with an omitted,
non-file, or dynamic `type`, `<textarea>`), `:checked` (`<input>`),
`:indeterminate` (`<input>`), `:selected` (`<option>`), `:disabled`,
`:readOnly`, and `:multiple`. Pairing `:value` with a static `<input type="file">`
fails at build time, while dynamic `type="{{...}}"` inputs guard `el.type !== 'file'`
at runtime; render separate `<input>` elements in `<if>` branches if you also need
a file control. Boolean native property bindings accept the same condition
expressions as `?` boolean attributes. SSR emits the corresponding HTML default
when one exists (including escaped text content for an empty
`<textarea :value="{{notes}}"></textarea>`), while hydration preserves
pre-hydration user edits on SSR-emitted properties and primes client-only
`:indeterminate` (which requires a scripted enclosing component, including when
expanded from `<template w-inline>` / `<template w-inline="host">`). For
`<select>` selection, bind `:selected` on each `<option>` so SSR and dynamic
option lists stay in sync. Note that client-created `:value`/`:checked`
bindings assign live properties without setting `defaultValue`/`defaultChecked`,
so use attribute bindings (`value`, `?checked`, `<textarea>{{notes}}</textarea>`)
when native `form.reset()` defaults are needed. Unsupported properties,
malformed conditions, or conflicting attribute pairs fail at build time.

For client-created custom element trees, initial property bindings are applied
before the child's `connectedCallback`. Later parent updates flow through the
same binding. See [Property Bindings](/learn/interactivity#property-bindings).

### Build-Time Warning: `native-control-attribute`

To catch native form-control attribute bindings that silently stop updating once
a user edits a control - or attributes that are not valid HTML - the parser
emits a non-fatal `native-control-attribute` build warning (also emitted in
`webui build --format json`) for:

- `<input value="{{expr}}">` paired with `@input` or `@change` on editable
  input types (omitted `type` or static types other than `hidden`, `radio`,
  `checkbox`, `file`, `button`, `submit`, `reset`, and `image`) - switch to
  `:value="{{expr}}"` for controlled live updates, or keep the input
  uncontrolled and read/clear it with `FormData` and `form.reset()`.
- `<input type="checkbox">` or `<input type="radio">` with `?checked="{{expr}}"`
  paired with `@change` or `@input` - switch to `:checked="{{expr}}"`.
- `<option ?selected="{{expr}}">` inside an ancestor `<select>` that listens to
  `@change` or `@input` - switch to `:selected="{{expr}}"`.
- `<textarea value="{{expr}}">` - `value` is not a valid HTML attribute on
  `<textarea>`; use `<textarea :value="{{expr}}"></textarea>` for live updates
  or `<textarea>{{expr}}</textarea>` for an HTML default.
- `<select value="{{expr}}">` - `value` is not a valid HTML attribute on
  `<select>`; remove it and bind `:selected="{{option == expr}}"` on each
  `<option>`.

```html
<!-- ⚠️ Warns (native-control-attribute) -->
<input type="text" value="{{query}}" @input="{onInput(e)}" />
<input type="checkbox" ?checked="{{isDone}}" @change="{onToggle(e)}" />
<select value="{{choice}}" @change="{onSelect(e)}">
  <option value="a" ?selected="{{choice == 'a'}}">A</option>
</select>
<textarea value="{{notes}}"></textarea>

<!-- ✅ Recommended -->
<input type="text" :value="{{query}}" @input="{onInput(e)}" />
<input type="checkbox" :checked="{{isDone}}" @change="{onToggle(e)}" />
<select @change="{onSelect(e)}">
  <option value="a" :selected="{{choice == 'a'}}">A</option>
</select>
<textarea :value="{{notes}}"></textarea>
```

Valid non-interactive and non-editable patterns remain warning-free:
uncontrolled defaults without `@input`/`@change`, constant `value` attributes on
radio/checkbox/option elements, `type="hidden"` / `file` / `button` / `submit` /
`reset` / `image`, mixed static+dynamic attributes, dynamic `type="{{...}}"`,
and custom elements.

## Mixed Attributes

When an attribute value contains a mix of static text and dynamic expressions, each part is resolved independently:

```html
<input value="hello {{world}}" />
<use href="#icon-{{iconName}}" />
```

### Example

State:
```json
{
  "world": "WebUI"
}
```

Output:
```html
<input value="hello WebUI" />
```

## Combining Attribute Types

You can mix static, dynamic, boolean, and complex attributes on the same element:

```html
<my-component
  id="comp"
  :config="{{settings}}"
  ?enabled="{{isEnabled}}"
>
</my-component>
```

Static attributes (like `id="comp"`) are passed through as-is. Dynamic, boolean, and complex attributes are resolved from state at render time.
