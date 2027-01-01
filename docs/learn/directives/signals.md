---
title: "Text and raw HTML bindings"
description: "Read state through dotted paths, escape text by default, and reserve raw bindings and document injection for trusted HTML."
---

<a id="signal-directives"></a>

# Text Bindings

Insert state with `{{path}}`. Use triple braces only for
trusted HTML. These bindings read values; they do not evaluate arbitrary
JavaScript, call functions, or perform arithmetic.

## Escaped Signals: `{{}}`

The double curly braces syntax (`{{}}`) inserts a value from the state object with HTML escaping applied:

```html
<p>Hello, {{user.name}}!</p>
```


HTML characters in the value are escaped so they display as text rather than
markup. This is not URL validation: validate URL-bearing values separately.

### Example
State:
```json
{
  "user": {
    "name": "John <script>alert('XSS')</script>"
  }
}
```

Output:
```html
<p>Hello, John &lt;script&gt;alert(&#x27;XSS&#x27;)&lt;&#x2F;script&gt;!</p>
```

## Localized messages

Use `{{@key}}` for wording that stays fixed until the document reloads.
`{{strings.title}}` still reads ordinary state. A message key is not a
state path, a function call or a binding to a dictionary.

```html
<h1>{{@heading}}</h1>
<button aria-label="{{@close}}">{{@close}}</button>
<p>{{@title "foo"}}</p>
<p>{{@title foo}}</p>
<p>{{@files items.length}}</p>
<for each="item in items">
  <span title="{{@title item.name}}">{{@sent author=item.sender date=item.date}}</span>
</for>
```

Provide a flat JSON catalog for each language. This is compiler input, not
the object sent to the browser:

```json
{
  "heading": "Downloads",
  "close": "Close",
  "title": "File: {name}",
  "files": { "=0": "No files", "one": "{count} file", "other": "{count} files" },
  "sent": "On {date}, {author} sent"
}
```

With `foo` set to `report.pdf`, the two paragraphs say `File: foo` and
`File: report.pdf`. Only the second changes when `foo` changes. Static
messages and messages with only literal arguments create no reactive binding.
If a sentence depends on two paths, either one can update the whole sentence.
Translators can reorder or repeat placeholders.

- Write one unquoted key, such as `downloads.remove`. Use one positional value
  for a single placeholder, or name every argument (`author=item.sender`).
  Use quotes for literal text and the opposite quote inside an HTML attribute.
  Use `{{` and `}}` in catalog text for literal braces.
- A plural object selects on `count`, even if some forms omit `{count}`.
  Supply a nonnegative safe integer, not a numeric string or a fractional
  count. Exact matches such as `=0` precede the language's cardinal category
  (`zero`, `one`, `two`, `few`, `many`, `other`). Always supply `other`.
  Numbers display as plain numbers. Supply preformatted date or list text
  as a separate argument when needed.
- Use plain text or `title`, `label`, `aria-label`, `aria-description`,
  `alt` and `placeholder` values. WebUI escapes the result; translation
  text cannot introduce HTML, links, event handlers, CSS or scripts.
  Triple braces and computed keys are unsupported.

Build the templates once, then [compile each catalog](/reference/cli/#webui-i18n).
Your host chooses the language, fallback policy and storage. For server
messages, [choose a host](/build/integrations/#localized-server-rendering)
that can prepare `server.json` once and pass the handle separately from state.
The Dart, Go and .NET wrappers do not support server messages.

Use the same language and wording release for the whole document, including
SPA navigation. A scriptless page needs only the rendered HTML. For an
interactive app, see [loading client translations](/build/integrations/node#localized-messages)
and `examples/app/i18n`.

## Raw Signals: `{{{}}}`

The triple curly braces syntax (``{{{}}}``) inserts a value from the state object without HTML escaping:

```html
<div>{{{rawHtmlContent}}}</div>
```

**Warning:** Only use raw signals with trusted content, as unescaped HTML can lead to security vulnerabilities.

### Example

State:
```json
{
  "rawHtmlContent": "<strong>Bold Text</strong> and <em>Emphasized Text</em>"
}
```

Output:
```html
<div><strong>Bold Text</strong> and <em>Emphasized Text</em></div>
```

## Accessing Nested Properties

You can access nested properties using dot notation:

```html
<span>{{user.address.city}}, {{user.address.country}}</span>
```

## Special Values

Use `.length` to read an array or string size:

- `array.length` - Returns the number of items in the array
- `string.length` - Returns the number of UTF-8 bytes in the string

Example:
```html
<p>There are {{items.length}} items in the list.</p>
```

## Body Signals

Hosts can add trusted HTML at document boundaries through the reserved
`$webui` state object. Authors do not write `body_start` or `body_end` bindings
in their templates. The same object can also carry `assetBase`, the public URL
or path the response loads stylesheets and lazy packs from (see the
[CLI reference](/reference/cli/)).

### Example

State:
```json
{
  "$webui": {
    "bodyStart": "<!-- host-owned content -->",
    "bodyEnd": "<script src=\"/livereload.js\"></script>"
  }
}
```

Output:
```html
<body>
  <!-- host-owned content -->
  <app-shell></app-shell>
  <script src="/livereload.js"></script>
</body>
```

`headEnd` is also supported. These strings are emitted without escaping, and
the reserved object is excluded from browser state. Never populate it from
untrusted request data. See the [host integration reference](/build/integrations/).
