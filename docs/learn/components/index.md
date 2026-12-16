---
title: "Components"
description: "Author reusable HTML components, choose Light or Shadow DOM, and discover local or packaged component libraries."
---

# Components

Create a hyphenated HTML file to define a component, then use its name as a tag
in another template. CSS and browser behavior are optional.

```html
<!-- user-card.html -->
<h3>{{name}}</h3>
<p>{{email}}</p>
```

```html
<!-- index.html, inside <body> -->
<user-card name="{{user.name}}" email="{{user.email}}"></user-card>
```

Supply `user.name` and `user.email` in the server state. Add a same-named
`.ts` or `.js` file only when the component needs
[interactive behavior](/learn/interactivity).

## Component Discovery

WebUI scans your app directory recursively at build time. The `webui` plugin
identifies HTML files with hyphenated names and associates
matching CSS and JavaScript or TypeScript files. Other built-in plugins may
support different source layouts. See [Plugins](/reference/plugins/) for
FAST component discovery.

### Component File Structure

```
my-component.html        # Required - component template
my-component.css         # Optional - component styles (inherits build --css)
my-component.link.css    # Optional - override CSS delivery to Link
my-component.style.css   # Optional - override CSS delivery to Style
my-component.module.css  # Optional - override CSS delivery to Module
my-component.js          # Optional - authored client behavior
```

Components must follow these naming conventions:

- **Hyphen required**: All component names must contain at least one hyphen (e.g., `user-card`, `nav-menu`, `data-table`)
- **File name = component name**: The HTML file name determines the component's tag name
- **Per-component CSS delivery**: Use `my-component.css` to inherit the build-wide `--css` strategy, or name the stylesheet `my-component.link.css`, `my-component.style.css`, or `my-component.module.css` to override delivery for that component (works for local and packaged components). Keep at most one stylesheet file per component; having more than one fails discovery. With `--css-bundle`, components only merge into chunks with matching effective strategies, and `module` overrides remain single-component chunks.

An HTML-only component still receives compiled browser template metadata, but
it contributes no initial browser state. When the framework runtime is loaded,
it can activate the component for browser-applied state or soft navigation. Add
the JavaScript or TypeScript file only for authored events, lifecycle code,
decorators, or imperative APIs.

### The `<template>` Tag

Most components write only their content. Shadow is the default fallback for
that unwrapped content; build with `--dom light` to render it directly in the
host:

```html
<!-- user-card.html -->
<img src="{{avatar}}" alt="{{name}}" />
<h3>{{name}}</h3>
<p>{{email}}</p>
```

A sole bare top-level `<template>` is an explicit Light-mode wrapper and is
unwrapped even when the build fallback is Shadow. A sole top-level `<template>`
carrying only root directives such as `@event="{handler($event)}"` (with
optional `.capture` / `.passive` modifiers) or `w-render` / `w-hydrate` follows
the build's DOM fallback: in an effective Light DOM component, the wrapper is
unwrapped and its root `@event` listeners attach once to the custom-element host
instead of emitting an inert `<template>` element; in a Shadow build, add
`shadowrootmode="open"` to declare an explicit Shadow root with host events.
For zero-wrapper compile-time Light DOM fragments with static `<slot>`
projection, use `<template w-inline>` (or `<template w-inline="host">` to keep
the host tag).

In a Light build, use a sole top-level
`<template shadowrootmode="open">` when a component must remain Shadow for
runtime/dynamic native `<slot>` projection or native Shadow encapsulation:

```html
<!-- task-list.html -->
<template shadowrootmode="open"
  @task-complete="{onTaskComplete(e)}"
  @task-delete="{onTaskDelete(e)}"
>
  <for each="task in tasks">
    <task-item id="{{task.id}}" title="{{task.title}}"></task-item>
  </for>
</template>
```

The wrapper must contain the complete component. Closed roots, invalid values
or placement, and additional top-level content fail the build. Native runtime
`<slot>` requires Shadow DOM; in Light DOM, static `<slot>` and
`<slot name="...">` are supported inside `<template w-inline>` and
`<template w-inline="host">` fragments and expanded at build time.

You can also declare standard static Shadow DOM options on the same top-level
`<template shadowrootmode="open">` tag — `shadowrootdelegatesfocus`,
`shadowrootclonable`, `shadowrootserializable`, and
`shadowrootreferencetarget="<id>"` — and WebUI preserves them in SSR HTML and
forwards them to `attachShadow()` for client-created instances:

```html
<!-- text-field.html -->
<template shadowrootmode="open" shadowrootdelegatesfocus shadowrootreferencetarget="field">
  <input id="field" type="text" :value="{{value}}" />
</template>
```

These shadow-root options must be static attributes on the sole top-level
`<template shadowrootmode="open">` wrapper (no `:`/`?`/`{{...}}` bindings, no
duplicates, and no placement on nested or non-`<template>` elements). The
boolean options accept only a bare attribute (or an empty/matching value), and
`shadowrootreferencetarget` requires a non-empty element ID without whitespace.

Component templates must use browser-valid HTML nesting. WebUI recognizes native
void tags case-insensitively and accounts for the `<colgroup>` and `<tbody>` that
browsers imply around direct `<col>` and `<tr>` runs. If an `<if>` or `<for>`
controls table columns or rows, write the `<colgroup>` or `<tbody>` explicitly
so its SSR hydration markers share one parser context.

## How Components Work

`webui build` compiles the templates and styles. A native handler then renders
them with request state; it does not execute your component TypeScript.
Unwrapped templates follow the build's Shadow/Light fallback, while explicit
root templates choose their own mode. The optional browser framework connects
bindings and events to this server-rendered HTML.

## Component Organization

Group components by feature or by role. Discovery does not require a particular
folder hierarchy; the filenames still determine the tags. For example:

```
app/
├── src/
│   ├── components/
│   │   ├── atoms/
│   │   │   ├── ui-button/
│   │   │   │   ├── ui-button.html
│   │   │   │   └── ui-button.css
│   │   │   ├── ui-input/
│   │   │   └── ui-icon/
│   │   ├── molecules/
│   │   │   ├── search-box/
│   │   │   ├── notification/
│   │   │   └── menu-item/
│   │   └── organisms/
│   │       ├── navigation/
│   │       ├── user-profile/
│   │       └── product-card/
│   ├── layouts/
│   │   ├── default-layout.html
│   │   └── dashboard-layout.html
│   ├── views/
│   │   ├── home/
│   │   ├── products/
│   │   └── settings/
│   └── app.html
├── public/
└── config.json
```

### Component Levels

These are organizational labels, not framework APIs:

- **Atoms**: Basic building blocks (buttons, inputs, icons)
- **Molecules**: Simple combinations of atoms (search boxes, menu items)
- **Organisms**: Complex UI sections composed of molecules and atoms
- **Layouts**: Page structures that components fit into
- **Views**: Complete page templates composed of various components

## Using Components

Compose discovered components directly in HTML. This example uses
`profile-page.html`, `user-card.html`, and `admin-controls.html`:

```html
<!-- profile-page.html -->
<div class="profile-container">
  <h1>User Profile</h1>
  <user-card></user-card>
  
  <if condition="isAdmin">
    <admin-controls></admin-controls>
  </if>
</div>
```

## Component TypeScript Classes

Interactive components have a TypeScript class that defines their behavior.
The class extends `WebUIElement` from `@microsoft/webui-framework`:

```typescript
import { WebUIElement, attr, observable } from '@microsoft/webui-framework';

export class UserCard extends WebUIElement {
  @attr name = '';
  @attr email = '';
  @observable isExpanded = false;

  toggle(): void {
    this.isExpanded = !this.isExpanded;
  }
}

UserCard.define('user-card');
```

The TypeScript file lives alongside the HTML and CSS:

```
user-card/
├── user-card.html   ← Template (declarative)
├── user-card.css    ← Styles (global in Light DOM, isolated in Shadow DOM)
└── user-card.ts     ← Behavior (TypeScript class)
```

### Separation of Concerns

WebUI intentionally keeps HTML, CSS, and TypeScript in separate files:

- **HTML** defines structure and data bindings (`{{expr}}`, `<if>`, `<for>`)
- **CSS** defines visual presentation. Light CSS is global within its Document
  or ShadowRoot; Shadow components use native CSS isolation
- **TypeScript** defines interactive behavior (event handlers, state mutations)

Templates use WebUI syntax, not JSX or JavaScript template literals. Compile
them with WebUI and bundle authored TypeScript separately. Interactive apps
load the browser framework and compiled template metadata as well as their
authored code; scriptless SSR does not require that behavior.

For the full interactivity guide, see [Interactivity](/learn/interactivity).

## External Component Sources

In addition to discovering components in your app directory, WebUI can load components from **npm packages** and **local paths** using the `--components` CLI flag.

### npm Packages

Install the package into `node_modules/`. Default WebUI discovery derives the
component name from each hyphenated `<component-name>.html` filename, exactly as
for local components. It scans the package's `components/` directory by default.
Nested directories are supported; a directory does not need to repeat the
component name.

```text
package.json
components/
  my-button.html
  my-button.css
  my-button.ts
```

This registers `<my-button>`. Matching `.css` provides styles; a matching `.ts`
or `.js` sibling marks only that component as authored. `.spec.ts` files and
package JavaScript exports do not make unrelated components scripted. Import
authored browser registrations through the package's module exports separately.
Scriptless components need neither a registration import nor a projection entry.

Other package directories such as `dist/` are not scanned by default. There is
no implicit fallback when `components/` is absent. To use another layout, declare
the catalog roots in the package's `package.json`:

```json
{
  "webui": {
    "components": ["./src/components"]
  }
}
```

When present, this array supplies the only ordinary HTML roots. Use `[]` for
no ordinary HTML components. Paths use forward slashes and must be readable
directories inside the resolved package, including any symlink targets.
Absolute paths, `..` traversal, missing declared directories, and invalid metadata
are errors, not reasons to scan somewhere else. Overlapping roots do not suppress
duplicate component errors. Use `["./"]` only when whole-package discovery is
intentional.

Hidden directories and nested `node_modules/` are skipped. These catalog rules
also apply to FAST's ordinary HTML fallback; CEM-declared assets keep their
separate manifest-based resolution, even when `webui.components` is empty.

**Scoped packages:** A bare scope such as `@reactive-ui` checks each installed
sub-package in the nearest matching scope directory for named HTML components.
An unrelated nearer `node_modules/` does not hide an ancestor's scope.
Packages without component sources are skipped; failures in declared components
are reported rather than silently omitted.
`@scope/*` and `@scope/package/*` can also be used as collection spellings.

### Local Paths

You can also point to directories outside your app folder:

```bash
webui build ./my-app --out ./dist --components ./shared/components
```

Local path discovery works identically to app directory scanning - HTML files with
hyphenated names are registered as components, matching CSS files are auto-paired,
and a sibling `.ts` or `.js` file marks that component as authored/interactive.
Explicit local paths are scanned as given, without selecting a package catalog.
Your app directory is already scanned and does not need to be repeated in
`--components`.

### Caching

npm package discovery results are cached at `~/.webui/cache/components/` and
updated automatically when package metadata or the selected discovery plugin's
source inputs change.
Local path sources are always re-scanned.

See the [CLI Reference](/reference/cli/) for full `--components` usage.
