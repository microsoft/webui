---
title: "CLI reference"
description: "Build, serve, and inspect WebUI apps; configure CSS, themes, external components, and machine-readable diagnostics."
---

# CLI Reference

Use `webui init` and `webui app` for a native application, including browser
bundling and host supervision:

```bash
webui init my-app --no-interactive
webui app check --project ./my-app
webui app dev --project ./my-app
```

For a template preview with `src/index.html` and `data/state.json`:

```bash
webui serve ./src --state ./data/state.json --plugin=webui --watch
webui build ./src --out ./dist --plugin=webui
webui inspect ./dist/protocol.bin
```

For this lower-level workflow, bundle browser TypeScript or JavaScript
separately. `webui build`
produces the protocol and CSS; it does not replace your application bundler.

## Installation

For native application commands, use the complete release-matched
[native toolchain](/start/installation#native-toolchain).
The standalone CLI can compile browser assets without Node; native application
checking additionally needs the matching native TSC companion.

For package-managed frontend tooling, install with your package manager:

<webui-press-tabs sync="package-manager" storage="local">
<webui-press-tab slot="tab" value="npm" active>npm</webui-press-tab>
<webui-press-tab slot="tab" value="pnpm">pnpm</webui-press-tab>
<webui-press-tab slot="tab" value="yarn">Yarn</webui-press-tab>
<webui-press-tab slot="tab" value="bun">Bun</webui-press-tab>
<webui-press-tab-panel active>

```bash
npm install @microsoft/webui
```

</webui-press-tab-panel>
<webui-press-tab-panel>

```bash
pnpm add @microsoft/webui
```

</webui-press-tab-panel>
<webui-press-tab-panel>

```bash
yarn add @microsoft/webui
```

</webui-press-tab-panel>
<webui-press-tab-panel>

```bash
bun add @microsoft/webui
```

</webui-press-tab-panel>
</webui-press-tabs>

Install WebUI Press separately when you need the documentation/static-site
generator CLI:

<webui-press-tabs sync="package-manager" storage="local">
<webui-press-tab slot="tab" value="npm" active>npm</webui-press-tab>
<webui-press-tab slot="tab" value="pnpm">pnpm</webui-press-tab>
<webui-press-tab slot="tab" value="yarn">Yarn</webui-press-tab>
<webui-press-tab slot="tab" value="bun">Bun</webui-press-tab>
<webui-press-tab-panel active>

```bash
npm install @microsoft/webui-press
```

</webui-press-tab-panel>
<webui-press-tab-panel>

```bash
pnpm add @microsoft/webui-press
```

</webui-press-tab-panel>
<webui-press-tab-panel>

```bash
yarn add @microsoft/webui-press
```

</webui-press-tab-panel>
<webui-press-tab-panel>

```bash
bun add @microsoft/webui-press
```

</webui-press-tab-panel>
</webui-press-tabs>

Or install via Cargo for standalone CLI use:

```bash
cargo install microsoft-webui-cli
```

## Commands

Press commands require the optional `@microsoft/webui-press` native sidecar.
Both `webui press build` and
`webui press serve` accept `--show=all|content` (default `all`) to generate
the complete site or only page content. See [WebUI Press](/reference/webui-press)
for configuration, content-mode behavior, and template regions.

### Global options

These flags apply to `webui` commands except Press, which supports human output only:

| Option | Description | Default |
|--------|-------------|---------|
| `--format <FORMAT>` | Output format: `human` (colorized terminal) or `json` (machine-readable diagnostics on stdout) | `human` |

Use `--format json` in editors, CI, or AI/agent tooling that needs to parse build errors programmatically instead of scraping colorized terminal text. See [Error output and exit codes](#error-output-and-exit-codes).

### `webui press`

Run the native Press CLI after installing matching versions of
`@microsoft/webui` and `@microsoft/webui-press`:

```bash
webui press build
webui press serve --port 4000
```

The command starts Rust without a Node wrapper.
Missing support reports the install command; incompatible
versions fail explicitly. `WEBUI_PRESS_BINARY_PATH` overrides sidecar discovery.
See [WebUI Press](/reference/webui-press) for configuration.

### `webui init`

Create a small HTML-first application with server-rendered Home and About
pages, ordinary document navigation, and one interactive counter. No database,
authentication, UI kit, or client router is installed.

```bash
webui init my-app
webui init my-app --server node
webui init my-app --server bun --no-interactive
```

| Argument or option | Description | Default |
| --- | --- | --- |
| `PATH` | New or empty destination; existing `.git` metadata is allowed | `.` |
| `--server <SERVER>` | `rust`, `dotnet`, `c`, `cpp`, `node`, `bun`, or `go` | `rust` |
| `--package-manager <MANAGER>` | `npm`, `pnpm`, `yarn`, or `bun`; only for Node/Bun runtime packages | `bun` for Bun; otherwise `npm` when packages are used |
| `--install` | Restore the selected host's dependencies, or install package dependencies where applicable | Off |
| `--ai-skill` | Install the project-local WebUI reference loader offline | Off |
| `--no-interactive` | Do not ask onboarding questions | Off |

Generation is offline and does not require the selected server toolchain.
Existing files are never replaced. Choose a non-root directory without
regular-file or symlink path components or `..` path segments. Names use ASCII
letters, numbers, spaces, underscores, or hyphens and normalize to lowercase
with hyphen separators. The normalized name must start with a letter, contain
at most 64 characters, and not be `con`, `prn`, `aux`, `nul`, `com1` through
`com9`, `lpt1` through `lpt9`, or `node-modules`.

In a terminal, init offers dependency installation and installation of the
existing `webui-reference` skill separately. Both default to No. There are no
global installations, automatic toolchain installations, Git initialization,
or automatic server launches. Native Rust/Go/C/C++/.NET projects have no
`package.json` or `scripts/*.mjs`; `--package-manager` is rejected for them.
Node/Bun projects retain runtime packages and
`server/http.mjs`, not JavaScript build orchestration.
Package lifecycle scripts remain subject to your
package manager's approval policy.

Without a terminal, with `--no-interactive`, or with `--format json`, init never
prompts. Explicit `--install` and `--ai-skill` still run their requested steps.
`--ai-skill` copies the embedded loader to
`.github/skills/webui-reference/SKILL.md`; it resolves offline guides through
[`webui reference`](#webui-reference).
On Windows, package-manager installers that use `cmd.exe` reject UNC
destinations because that shell cannot retain their working directory.
The generated app is preserved; move it to a local drive or map the share
to a drive letter before installing. Offline generation on a UNC share is
still supported.

```bash
cd my-app
webui app check
webui app dev
webui app build
webui app start
```

The generated `README.md` describes the selected server's prerequisites and
commands. All seven hosts use the same native frontend tooling.
Rust needs Cargo; Node needs Node.js 22+ as its server runtime, and Bun needs
Bun with Node-API support. C/C++ need CMake 3.24+
and a native toolchain; Go needs Go 1.25+ and a cgo C compiler. These three
hosts require the [standalone native SDK](/build/integrations/ffi#standalone-native-sdk)
at `.webui/sdk` or the explicit `WEBUI_SDK_DIR` location, not in `node_modules`.
.NET needs the .NET 8 SDK and an approved source for matching
[Microsoft.WebUI NuGet packages](/build/integrations/dotnet).
Selecting a host does not install these system tools. Native `--install`
runs Cargo fetch, Go module download, .NET restore, CMake configuration, or
the selected Node/Bun runtime package manager. It does not acquire an SDK.
Rust and C/C++/Go/.NET production servers render without a JavaScript runtime;
Node and Bun use the native addon. Only Home loads the counter's JavaScript; About remains
scriptless. See [server integrations](/build/integrations/).
Native Rust roots use `Cargo.toml`, `src/main.rs`, and `web/`; Go roots use
`go.mod`, `cmd/server/main.go`, `cmd/server/main_test.go`, and `web/`.
Other native hosts also keep their manifest at the project root.
Rust app builds use the app-owned `target/` rather than an inherited
`CARGO_TARGET_DIR`.

JSON output includes the destination, selected server, package manager
(`null` for package-free hosts), created files, dependency/skill installation
outcomes, prerequisites, and next
commands. A failed requested installation leaves the generated app intact,
reports the failed command, and exits nonzero. Its result record is followed
by the normal JSON error record.

Init diagnostics use `init-unsafe-destination`, `init-directory-not-empty`,
`init-invalid-name`, `init-invalid-options`, and `init-install-failed`.
A nonempty destination exits with `73`; invalid names, destinations, or options
exit with `2`; installation failures exit with `1`; filesystem failures follow
the normal I/O exit convention.

### `webui app`

Check, build, develop, and run a native-frontend project containing `webui.toml`:

```bash
webui app --project ./my-app check
webui app build --project ./my-app
webui app build --frontend-only --project ./my-app
webui app dev --project ./my-app
webui app start --project ./my-app
```

These options apply throughout `app`, before or after the subcommand:

| Option | Description | Default |
| --- | --- | --- |
| `--project <DIR>` | Application directory containing `webui.toml` | `.` |
| `--control-stdin` | Accept one ASCII `S` byte or stdin EOF as a graceful stop request | Off |

| Command | Behavior |
| --- | --- |
| `check` | Run strict native TypeScript checking when `browser` is configured, then check the selected host |
| `build` | Bundle browser assets, compile matching templates/protocol, build the host, then publish to `dist/` |
| `build --frontend-only` | Publish only frontend assets and protocol for a direct host-toolchain build |
| `dev` | Watch source events, rebuild, and restart the host |
| `start` | Verify and run the last complete build; restore and compile nothing |

`check` uses Cargo check for Rust, Go tests for Go, and host checks for
Node/Bun. C/C++/.NET checks perform native builds, so they cannot run while
another app writer owns the project. Build, dev, and start are mutually
exclusive per project. The native checker comes only from the validated
[toolchain](/start/installation#native-toolchain), not PATH or npm.
Run `check` explicitly; browser bundling is not TypeScript type checking.

Build publishes matching frontend/protocol output only after the selected
host builds successfully. Start rejects a missing, mismatched, or modified
recorded executable or protocol; rerun `webui app build` to prepare a complete
generation. `--frontend-only` does not prepare a new start record.
Direct Cargo/Go/CMake/.NET builds consume prepared frontend artifacts.
Serve only `dist/public/` as static files, never the protocol, SDK, or sources.
Public output includes `webui-LICENSE.txt`; preserve it when deploying.
Production browser builds omit sourcemaps; dev emits them.

Development uses bounded native filesystem events, not periodic source-tree
scans. Edits coalesce while building; generated output is ignored. The previous
host stops before rebuilding. A failed build reports diagnostics and waits for
the next edit, without presenting the old generation as a successful rebuild.
Stopping an app command requests graceful host shutdown before owned-process
cleanup; active requests drain before renderer resources are released.

For machine supervision without console interaction, opt in with
`webui app dev --control-stdin` or `webui app start --control-stdin`.
The controller can write one ASCII `S` or close stdin to request graceful
shutdown. Any other first byte requests cleanup and reports an error.
Without the flag, stdin does not control app shutdown.

#### `webui.toml`

The Rust preset is:

```toml
schema = 1
version = "<WebUI release>"
server = "rust"
app = "web"
entry = "index.html"
browser = "index.ts"
manifest = "Cargo.toml"
target = "webui-app"
host = "src/main.rs"
```

Use the exact CLI release for `version`; unknown fields and mismatched schema
or version are errors. `server` accepts the same seven choices as init.
`app`, `manifest`, and `host` are project-relative; `entry` and `browser` are
relative to `app`. Paths cannot contain parent segments or be absolute.
`target` is a single native target name, not a path or command option.
Omit `browser` for HTML/CSS-only applications with no component scripts.

| Server | `manifest` | `target` | `host` |
| --- | --- | --- | --- |
| Rust | `Cargo.toml` | `webui-app` | `src/main.rs` |
| Go | `go.mod` | `webui-app` | `cmd/server` |
| C | `CMakeLists.txt` | `webui-app` | `main.c` |
| C++ | `CMakeLists.txt` | `webui-app` | `main.cpp` |
| .NET | `App.csproj` | `App` | `Program.cs` |
| Node | `package.json` | `webui-app` | `server/main.mjs` |
| Bun | `package.json` | `webui-app` | `server/main.ts` |

### `webui reference`

Read the release-matched offline authoring reference without Node/npm:

```bash
webui reference
webui reference --path
webui reference --path --project ./my-app
```

Without `--path`, print the core reference. With it, materialize the reference
and adjacent `docs/` guides under the project's `.webui/toolchain/<release>/`
cache and print the absolute core file path. `--project` defaults to `.`.
`--format json` with `--path` emits `path` and `version`.
Use a CLI matching the application's `webui.toml`; do not substitute the
latest online reference for an unavailable matching one.
Existing conflicting cached resources are errors, not silently overwritten.

### `webui sdk`

Validate a standalone C ABI SDK or run a native command with its include, link,
and shared-library search paths. These commands do not require Node or npm.

```bash
webui sdk check
webui sdk check --project ./my-app
webui sdk exec -- go build ./...
webui sdk exec --project ./my-app -- go test ./...
```

An explicit `WEBUI_SDK_DIR` selects the extracted SDK directory authoritatively;
otherwise the commands use `<project>/.webui/sdk`. An empty or invalid override
fails without trying another location. Validation checks the CLI's exact WebUI
version, schema, OS, architecture, ABI/libc, inventory, and each file's SHA-256.
Inventory files must be regular files contained within the SDK directory.

Acquire the matching standalone archive and its checksum from the approved
release source, verify the archive, and extract it before running these commands.
SHA-256 checks establish integrity, not independent authenticity.
The CLI never downloads, builds, or resolves an SDK from npm. See
[standalone SDK setup](/build/integrations/ffi#standalone-native-sdk).

`check` prints the validated directory, version, and target; `--format json`
emits those three fields as one object. Invalid metadata or integrity exits with
`65`, SDK read failures with `74`, and unsupported platforms with `69`.
Errors include stable `sdk-*` codes and setup help.

`exec` requires an executable and its arguments after `--`. It runs directly,
without a shell, from `--project` (default `.`), preserving the child command's
exit status. Only the child receives `WEBUI_SDK_DIR`, `CGO_ENABLED=1`, quoted
include/link flags, and platform loader paths. Existing flags and loader paths
are retained; no global environment is modified. On Unix the command replaces
the CLI process, preserving native signal behavior.

These commands prepare SDK consumers, not browser assets or templates.
Rust hosts use Cargo dependencies and do not need this standalone SDK; .NET
hosts use their matching NuGet runtime packages.

### `webui build`

Build a WebUI application from an app folder.

```bash
webui build [APP] --out <OUT> [--entry <FILE>] [--css <MODE>] [--dom <MODE>] [--css-bundle] [--minify] [--plugin <NAME>] [--components <SOURCE>]... [--projection-manifest <PATH>]... [--emit-component-assets <TAGS>] [--emit-js-ssr] [--protocol-shards[=<MODE>] | --protocol-shard-config <PATH>] [--protocol-shards-dir <DIR>] [--modules-out <DIR>] [--component-module <TAG=SPECIFIER>]... [--metafile <PATH>] [--theme <VALUE>] [--asset-file-name-template <TEMPLATE>] [--asset-base <BASE>] [--legal-comments <MODE>]
```

**Arguments:**

| Argument | Description | Default |
|----------|-------------|---------|
| `APP` | Path to the app folder | `.` (current directory) |
| `--out <OUT>` | Output folder for protocol and assets, or a `.bin` file path to set the protocol filename (e.g. `./dist/app1.bin`) | *(required)* |
| `--entry <FILE>` | Entry HTML file name | `index.html` |
| `--css <STRATEGY>` | Default CSS delivery strategy for `<name>.css` components: `link`, `style`, or `module` (individual components can override via `<name>.link.css`, `<name>.style.css`, or `<name>.module.css`) | `link` |
| `--dom <MODE>` | Fallback for components without an authored Shadow root: `shadow` or `light` | `shadow` |
| `--css-bundle` | Merge component stylesheets into shared chunks. Composes with `--css`; rejected with `--css module`. | *(off)* |
| `--plugin <NAME>` | Load a parser plugin | *(none)* |
| `--components <SOURCE>` | Additional component sources (npm packages or local paths). Repeatable. | *(none)* |
| `--projection-manifest <PATH>` | Optional proof from a completed browser build, repeatable and WebUI plugin only. | derive state from component source |
| `--emit-component-assets <TAGS>` | Comma-separated root component tags to compile as stable ESM inputs for the application bundler | *(none)* |
| `--emit-js-ssr` | Emit a self-contained JavaScript ESM SSR module (`<protocol>.ssr.mjs` and `<protocol>.ssr.d.mts`) for Node, Bun, Deno, and edge runtimes with no native addon. Supported for plain SSR and `--plugin webui`; aborts the build before writing outputs if the protocol contains `<if lazy>` or a virtualized `<for>` repeat (omit `--emit-js-ssr` and use native SSR for those templates). | *(off)* |
| `--protocol-shards[=<MODE>]` | Emit opt-in route-split protocol shards (`shell.<hash>.bin`, `shard.<group>.<hash>.bin`, and `shards.json`) alongside monolithic `protocol.bin` for Service Workers and edge WASM hosts. `MODE` is `auto` (default, places shared eager components in a `common` shard) or `shell-shared` (places shared components in `shell`). Cannot be combined with `--protocol-shard-config`. | *(off)* |
| `--protocol-shard-config <PATH>` | Path to a JSON configuration file specifying explicit `routeGroups`, `lazyRegions`, `sharedStrategy`, `splitLazyOverlays`, `offlineRoutes`, and `outDir` for route-split protocol shards. Cannot be combined with `--protocol-shards`. | *(none)* |
| `--protocol-shards-dir <DIR>` | Output-relative directory for emitted protocol shards. Requires `--protocol-shards` or `--protocol-shard-config`. | `protocol-shards` |
| `--modules-out <DIR>` | Directory for generated bundler inputs (compiled client ES modules for `--plugin webui` and component assets) | `--out` |
| `--component-module <TAG=SPECIFIER>` | Module that defines the custom element `TAG`, for components without a usable `.ts` or `.js` sibling. Generated client modules import `SPECIFIER` verbatim, overriding a discovered sibling. Repeatable. | *(none)* |
| `--metafile <PATH>` | Write the build metafile: the component asset graph in esbuild's format, `lazyPacks` summary metadata, and bundler-agnostic `chunkGroups`. | *(none)* |
| `--theme <VALUE>` | Design token theme to validate against: a JSON file path or npm package name. Missing required tokens fail the build. | *(none)* |
| `--asset-file-name-template <TEMPLATE>` | Emitted filename template for Link-mode CSS files. Tokens: `[name]`, `[hash]`, `[ext]` | `[name].[ext]` |
| `--asset-base <BASE>` | Public URL or path ending in `/` that maps to `--out`. WebUI writes base-relative stylesheet paths into the protocol and payloads; the handler prefixes SSR stylesheet links with it and passes it to the browser, which resolves stylesheet paths against it. Module preload hints and bundler-split ES modules follow the bundler's public path. Hosts override it per request with the reserved state key `$webui.assetBase`, for example when the CDN host or build ID is only known at runtime. | *(none)* |
| `--legal-comments <MODE>` | Legal comment handling: `inline` preserves legal CSS comments, `none` strips all comments | `inline` |
| `--minify` | Minify component `.css` files and inline `<style>` tags during build (respects `--legal-comments` and preserves CSS signal comments) | *(off)* |

Path inputs for `APP`, `--state`, `--servedir`, `--projection-manifest`,
`--modules-out`, and `--metafile` support absolute paths, relative
paths, `~/...`, and `file://...` URI-style values.

**CSS Modes:**

| Mode | Behavior |
|------|----------|
| `link` | Emits external `.css` files and installs their `<link>` resources in compiler-defined cascade order. |
| `style` | Installs compiled CSS in `<style>` elements. No separate CSS files are written. |
| `module` | Delivers compiled CSS with an SSR fallback and shares imported CSS module stylesheets across component instances when supported. No separate CSS files are written. |

All modes support Light and Shadow components. A component's ordinary paired
CSS file remains authored/global CSS in Light DOM and remains native Shadow CSS
in Shadow DOM. Resources are installed once per Document or ShadowRoot in
first-discovery order, including partial navigation, streaming, and static
component assets. Full-document SSR installs eager Document resources before
`</head>`. CSS exclusive to a lazy body is delivered only when that body is
active, before its content, even with `--css-bundle`. Shared eager CSS remains
eager; lazy activation reuses installed resources. When the document omits an explicit head, eager resources precede document
content while remaining immediately after any leading doctype.
Document fragment renders install resources before fragment content; a Shadow
component rendered directly as the entry installs them inside
its declarative root.

For long-lived CDN/browser caching, include `[hash]` in
`--asset-file-name-template`. `[hash]` is the emitted file's SHA-256 content hash
truncated to 8 hex characters. Templates must be ASCII filenames. URL delimiters
(`#`, `%`, and `?`), path separators, whitespace, control characters, and
Windows-reserved filename characters are rejected.

**Generated client ES modules (`--plugin webui`):**

For `--plugin webui`, `webui build` compiles templates, styles, routes, and
`<if lazy>` regions into CSP- and Trusted Types-compatible ES modules under
`--modules-out` (defaulting to `--out`):

- Import `registerAotClient` from `aot/entry.client.mjs` in your browser entry
  and pass it to `startRuntime({ client: registerAotClient, ... })`.
- For routed apps, import `loadRouteAotClient` from `aot/routes.client.mjs` and
  pass it to `router.start({ aotRoutes: loadRouteAotClient })`.

Your bundler splits, fingerprints, and serves route and `<if lazy>` chunks
using its own public path and caching. See [lazy template bodies](/learn/lazy).

A component's module is its `.ts` sibling, or its `.js` sibling when there is no
`.ts` file, written as a path relative to `--modules-out` with `/`
separators. For a package component without a usable sibling module, map its
tag to a module specifier, which is written verbatim:

```bash
webui build ./src --out ./dist --plugin=webui \
  --component-module settings-panel=@contoso/settings/panel.js
```

A tag must be a custom element name, and a specifier cannot contain whitespace,
quotes, or backslashes. A mapping for a tag that no component uses is an
`unknown-component-module` warning. A client-owned component that a lazy region
introduces without a known module is a `lazy-component-without-module`
warning; add a `--component-module` for it, or import it statically if it must
be defined at startup. A component module on another Windows drive than
`--modules-out` has no relative path and fails the build with
`unreachable-component-module`; write the generated modules on the same drive
or map the component.

**Build metafile:**

`--metafile <PATH>` writes one JSON file when the build emits component assets
or scripted component `chunkGroups`. `inputs` and `outputs` describe component
assets in esbuild's metafile format (empty objects without component assets),
so bundle analyzers can read the file, and `chunkGroups` lists route and
lazy-region component groups consumable by `@microsoft/webui/chunks.js`.
The metafile path is collision-checked with the other outputs before any file
is written.

**Asset base:**

Every asset path WebUI writes is relative to the asset base, which maps to
`--out`. A Link-mode stylesheet href is the emitted file name, such as
`my-card-36c58ce5.css`. Without an asset base, the browser resolves these paths
against the document's base URL. With
`--asset-base https://cdn.example.com/app/`:

- Server-rendered stylesheet links point at
  `https://cdn.example.com/app/my-card-36c58ce5.css`. Hrefs you author in
  templates are not changed, and neither are module preload hints: they name
  the static imports of your own entry scripts, which stay where you put them.
- The browser receives the base and resolves runtime stylesheet paths against
  it.
- The document head carries the base as
  `<meta name="webui-asset-base" content="https://cdn.example.com/app/">`, so
  your code can read it before the WebUI runtime starts.
- `protocol.bin` and partial-navigation responses keep base-relative paths, so
  the same build output can be published under any base.

When the base is only known per request, such as a market-specific CDN host or
a build ID in the path, set it in the render state. The request value overrides
`--asset-base`:

```json
{ "$webui": { "assetBase": "https://cdn.example.com/b123/" } }
```

A base must end with `/` and be an `http://` or `https://` URL, an absolute path
such as `/static/`, or a relative path such as `static/`. It cannot contain
whitespace, control characters, quotes, `<`, `>`, `\`, `?`, or `#`. An invalid
`--asset-base` fails the build; an invalid `$webui.assetBase` fails the render
before any output is written. Publish the stylesheets where the base points.
These checks cover basic form and character safety, not complete HTTP hostname
or port validation. Hosts must supply a valid deployment URL; browser asset
resolution can reject malformed URLs. FAST 2/3 Link-mode CSS uses the same base
for SSR, client-created components, and templates loaded through WebUI
delivery. Authored stylesheet links keep their authored URLs.

**Bundler public path:**

Your bundler decides where your scripts and code-split route or lazy chunks
load from. To load them from the same per-request base, set the bundler's
runtime public path from the meta tag first thing in your entry module. With
rspack or webpack:

```ts
__webpack_public_path__ =
  document.querySelector<HTMLMetaElement>('meta[name="webui-asset-base"]')?.content
  ?? __webpack_public_path__;
```

A module's static imports run before its own statements, so if your entry has
static imports, put this line in a separate module and import that module
first. This steers chunks that the bundler's runtime loads. With native ES
module output, chunks load relative to the entry script's URL instead, so serve
the entry script from the same base.

**CSS bundling:**

Use `--css-bundle` to group compatible component stylesheets into shared chunks
rather than requesting or inlining each separately:

```bash
webui build ./my-app --out ./dist --css link --css-bundle
```

It composes with `--css` rather than replacing it: bundling decides how
stylesheets are *grouped*, `--css` decides how they *reach the page*. A Link
build gets fewer `<link>` tags and requests, and a Style build gets fewer inline
blocks.

Bundling preserves cascade order and CSS-tree ownership. Styles share a chunk
only when the same trees need them in the same adjacent order; incompatible
groups remain separate.

Chunks are named `_chunk-<first-member>-<count>`, or the component's own tag when
a chunk has a single member. The leading underscore keeps multi-member resource
IDs distinct from legal component tags. Link builds retain per-component files
as independently loaded component and older-handler fallbacks, but current
handlers link only chunks on the bundled path, so the fallbacks add no requests.

Pair bundling with content-hashed filenames so chunks can be served immutably:

```bash
webui build ./my-app --out ./dist --css link --css-bundle \
  --asset-file-name-template "[name]-[hash].[ext]"
```

The default template is `[name].[ext]`, which emits `_chunk-nav-4.css`. That name
is stable across builds even when the CSS inside it changes, so it cannot carry a
long `Cache-Control: max-age=…, immutable`. With `[hash]` the same chunk becomes
`_chunk-nav-4-36c58ce5.css` and changes only when its bytes change, which is what
makes a shared chunk worth sharing: it stays in cache across deploys and across
routes.

Measure transferred CSS, stylesheet count, and cache reuse with your app and
delivery setup. Fewer resources do not guarantee a faster page on every
workload or transport.

`--css-bundle` is rejected with `--css module`, which already inlines every
stylesheet as a data URI: there is no request to merge, and module specifiers are
resolved per component at compile time. Bundling is off by default, so protocol
size and emitted resource names are unchanged unless you opt in.

**Component assets:**

Use `--emit-component-assets` with the WebUI plugin to generate semantic ESM
inputs for deferred UI such as dialogs loaded without `@microsoft/webui-delivery`:

```bash
webui build ./my-app --out ./dist --plugin=webui \
  --emit-component-assets mail-thread,compose-page \
  --modules-out ./.webui \
  --metafile ./dist/component-assets-meta.json
```

The flag is a strict comma-separated allowlist. Every tag must be a discovered
lowercase kebab-case component. Requested roots are compiled through synthetic
non-entry fragments, so they do not become part of initial SSR unless your entry
template also references them. A build containing both component assets and a
`<route>` fails with `component-assets-with-routes`; use the router's normal
partial-navigation pipeline for routed components.

WebUI emits one immutable `components/<tag>.<content-id>.webui.js` input per asset-owned
component and a thin `<root>.webui.js` entry with static imports for its
closure. Entry-reachable components stay in `protocol.bin` and the normal
application bundle, and become external prerequisites instead of being copied.
Asset-only records are removed from `protocol.bin`.

These files are intermediate bundler inputs, not final deployable chunks. Import
the stable root path from application code. The application bundler owns final
splitting, sharing, hashes, public paths, caching, and delivery.
WebUI preserves unchanged input modification times and overwrites current
roots, but does not delete
older content-addressed inputs or other files in the output directory. Remove
and recreate your disposable `dist` or component input directory when you need
a clean build.

`--metafile` writes esbuild-compatible `inputs` and `outputs`, including static
`import-statement` edges and exact byte attribution, beside the `lazyPacks`
report described above. It can be opened directly in an esbuild bundle analyzer
or consumed by build tooling.

Configure content hashing and long-lived JavaScript caching in the application
bundler. Link-mode CSS
continues to use `--asset-file-name-template`.

Load the component module before creating the component:

```typescript
const loadMailThread = async () => {
  const [client] = await Promise.all([
    import('../.webui/aot/components/mail-thread.client.mjs'),
    import('./mail-thread/mail-thread.js'),
  ]);
  client.register();
};

void loadMailThread().catch(() => {});
await loadMailThread();
panelSlot.replaceChildren(document.createElement('mail-thread'));
```

Keep the lazy component tag out of SSR-reachable templates unless it should be
eligible for initial SSR. Use a mount element or another non-HTML trigger, then
create the custom element after registering the generated module. The application must
load its normal entry bundle before component assets because entry-reachable
dependencies are external prerequisites. Light builds emit document
stylesheets with the entry because their CSS is globally scoped.

**Comment handling:**

WebUI strips HTML comments and CSS comments at build time. Bindings or
directives inside HTML comments are ignored and never produce fragments or
hydration metadata. Inside `<style>` tags, dynamic CSS fragments are valid only
when wrapped as exact CSS block comments, such as `/*{{{tokens.light}}}*/`.
With the default `--legal-comments inline`, CSS comments that contain
`@license` or `@preserve`, or start with `/*!` or `//!`, are preserved inline.
Use `--legal-comments none` to strip all non-signal comments.

**Component DOM ownership:**

Shadow is the backward-compatible default: unwrapped component content receives
a compiler-generated open Shadow root. Pass `--dom light` to render unwrapped
components as direct Light DOM children with authored/global CSS in their
owning CSS tree. Light CSS is not selector-rewritten or marker-scoped, so
ordinary selectors can reach other Light DOM in that tree. In either build mode,
a sole bare top-level `<template>` explicitly selects Light and is unwrapped.
A sole top-level `<template shadowrootmode="open">` is authoritative and keeps
that component Shadow, so either build can contain explicit Shadow islands.
Templates with attributes and policy wrappers such as `w-render` remain
ordinary/policy content rather than selecting a mode.

`:host`, `:host(...)`, `:host-context(...)`, and `::slotted(...)` are Shadow-only
and fail with `unsupported-light-css` in effective Light CSS. Use ordinary
selectors such as the component tag, or author an open Shadow root.

Closed roots and invalid values or placement always fail the build. Native
`<slot>` is allowed in effective Shadow components and rejected in effective
Light components.

FAST 2/3 plugins currently require effective Shadow components. Combining
`--plugin fast`, `fast-v2`, or `fast-v3` with an effective Light component
fails with `fast-light-dom-unsupported` instead of allowing the FAST client
runtime to replace Light SSR with a Shadow root.

See [Performance - Light DOM vs Shadow DOM](/build/performance#light-dom-vs-shadow-dom) for benchmarks and guidance.

**Examples:**

```bash
# Build from current directory
webui build --out ./dist

# Build a specific app folder
webui build ./my-app --out ./dist

# Use a custom entry file
webui build ./my-app --out ./dist --entry home.html

# Opt into mixed Light DOM with authored Shadow islands
webui build ./my-app --out ./dist --dom light

# Build with style CSS (no external CSS files)
webui build ./my-app --out ./dist --css style

# Build link-mode CSS with content-hashed filenames
webui build ./my-app --out ./dist --asset-file-name-template "[name]-[hash].[ext]"

# Publish the build output on a CDN
webui build ./my-app --out ./dist \
  --asset-file-name-template "[name]-[hash].[ext]" \
  --asset-base "https://cdn.example.com/assets/"

# Build with the WebUI Framework plugin (hydration support)
webui build ./my-app --out ./dist --plugin=webui

# Build with external component packages
webui build ./my-app --out ./dist --components @reactive-ui

# Validate CSS design tokens against a theme
webui build ./my-app --out ./dist --theme ./themes/brand.json

# Build with components from a local shared library
webui build ./my-app --out ./dist --components ./shared/components

# Customize the protocol filename (useful when building multiple apps to one folder)
webui build ./src/apps/app1 --out ./dist/app1.bin
webui build ./src/apps/app2 --out ./dist/app2.bin
```

The WebUI plugin automatically [projects state from component source](/build/hydration#build-time-state-projection).
No projection file is needed for automatic projection. If you supply
[exact bundle proof](/build/integrations/node#exact-proof-from-an-external-bundler),
it must cover every compiled scripted component and match the emitted browser files.

For progressive pages, use the
[bundler-independent coordinator delivery contract](/build/hydration#separate-coordinator-and-application-assets)
to keep application startup separate. The host's existing asset handoff owns
script URLs; there is no additional streaming manifest input. Authored module
scripts with `fetchpriority="low"` are excluded from automatic modulepreload
hints so deferred application code does not get promoted into the head.

### `webui i18n`

Templates using [localized messages](/learn/directives/signals#localized-messages)
produce `i18n-manifest.json` beside the protocol. Compile a resolved catalog
for each language against that same manifest. You do not need to compile the
app or bundle JavaScript again for each language.

```bash
webui build ./src --plugin webui --out ./dist
webui i18n --manifest ./dist/i18n-manifest.json --locale en-US --catalog ./locales/en-US.json --out ./packs/en-US
```

All four flags are required. `--locale` takes `language[-Script][-REGION]`,
for example `es-419` or `zh-Hant-TW`. `--catalog` takes
a flat JSON object. Missing translations, incompatible placeholders or
invalid plural forms fail the command. Supply fallback messages before
compilation. Extra keys not used by the app are omitted.

Prepare `server.json` once with your host's locale-pack API and pass the
prepared pack separately from state when rendering. For a local preview use
[`webui serve --locale-pack`](#localized-previews). Putting a pack in
`$webui.i18n` is an error. Publish only the necessary
`client/<hex>.json` packs to the browser. The file name
is the scope ID without its `sha256:` prefix. Scope IDs describe compatibility,
not the wording: use release- and language-specific URLs. Keep the manifest
and server pack out of public page bundles.

Use a fresh `--out` directory per release and locale. The CLI stages the
packs before replacing files and rolls replacements back on failure. It
does not delete older packs or unrelated files. Publish the directory only
after the command succeeds, and do not run concurrent writers against it.

### `webui inspect`

Inspect a `protocol.bin` file by converting it to JSON and printing to stdout. Useful for debugging and piping to tools like `jq`.

```bash
webui inspect <FILE>
```

**Arguments:**

| Argument | Description |
|----------|-------------|
| `FILE` | Path to a `protocol.bin` file |

**Examples:**

```bash
# Inspect a protocol file
webui inspect dist/protocol.bin

# Pretty-print a specific fragment with jq
webui inspect dist/protocol.bin | jq '.fragments["index.html"]'

# Count total fragments
webui inspect dist/protocol.bin | jq '.fragments | keys | length'
```

### `webui serve`

Start a development server that builds, renders, and serves a WebUI application. Enable live reload with `--watch`.

```bash
webui serve [APP] [--state <FILE>] [--locale-pack <FILE>]... [--servedir <DIR>] [--watch] [--port <PORT>] [--allowed-host <HOST[:PORT]>]... [--entry <FILE>] [--css <MODE>] [--dom <MODE>] [--css-bundle] [--minify] [--plugin <NAME>] [--components <SOURCE>]... [--projection-manifest <PATH>]... [--api-port <PORT>] [--emit-component-assets <TAGS>] [--modules-out <DIR>] [--component-module <TAG=SPECIFIER>]... [--metafile <PATH>] [--theme <VALUE>] [--asset-file-name-template <TEMPLATE>] [--asset-base <BASE>] [--legal-comments <MODE>]
```

**Arguments:**

| Argument | Description | Default |
|----------|-------------|---------|
| `APP` | Path to the template/component directory | `.` (current directory) |
| `--state <FILE>` | Path to a JSON file with application state | `{}` |
| `--locale-pack <FILE>` | Compiled `server.json` from `webui i18n`, required when the server graph contains localized messages. Repeatable with `--api-port`. | *(none)* |
| `--servedir <DIR>` | Directory served at `/*` | *(optional)* |
| `--watch` | Rebuild and reload after watched files change | `false` |
| `--shutdown-timeout <SECONDS>` | Opt in to supervised shutdown with a positive integer grace period, with or without `--watch` | *(none)* |
| `--port <PORT>` | Port to bind the development server (1-65535; port 0 is rejected) | `3000` |
| `--allowed-host <HOST[:PORT]>` | Permit an additional exact hostname or authority, for example when a reverse proxy forwards a custom Host. Repeatable; URLs and wildcards are not accepted. | *(none)* |
| `--entry <FILE>` | Entry HTML file name | `index.html` |
| `--css <MODE>` | CSS delivery strategy: `link`, `style`, or `module` | `link` |
| `--dom <MODE>` | Fallback for components without an authored Shadow root: `shadow` or `light` | `shadow` |
| `--css-bundle` | Merge component stylesheets into shared chunks. Composes with `--css`; rejected with `--css module`. | *(off)* |
| `--plugin <NAME>` | Load parser + handler plugins (e.g., `webui`) | *(none)* |
| `--components <SOURCE>` | Additional component sources (npm packages or local paths). Repeatable. | *(none)* |
| `--projection-manifest <PATH>` | Optional proof from a completed browser build, repeatable and WebUI plugin only. | derive state from component source |
| `--api-port <PORT>` | Proxy route requests to your API server. JSON responses provide buffered state; `application/x-webui-stream` responses drive progressive boundary rendering. Encoded paths and queries are forwarded unchanged. | *(none)* |
| `--emit-component-assets <TAGS>` | Comma-separated root component tags to compile as static WebUI component assets, matching `webui build`. Their templates and CSS are parsed and validated on every build. Roots are served from memory and immutable dependencies from disk. | *(none)* |
| `--modules-out <DIR>` | Directory refreshed after each successful build with generated bundler inputs (compiled client ES modules and component assets). With `--watch`, it cannot equal or contain the app or another watched source path. | *(none)* |
| `--component-module <TAG=SPECIFIER>` | Module that defines the custom element `TAG`, as for `webui build`. Repeatable. | *(none)* |
| `--metafile <PATH>` | Atomically replace the build metafile after each successful build, as for `webui build`. | *(none)* |
| `--theme <VALUE>` | Design token theme: a path to a JSON file or an npm package name. Missing required tokens fail the build; resolved tokens are injected into the render state. | *(none)* |
| `--asset-file-name-template <TEMPLATE>` | Emitted asset filename template for Link-mode CSS files. Tokens: `[name]`, `[hash]`, `[ext]` | `[name].[ext]` |
| `--asset-base <BASE>` | Public URL or path ending in `/` for the build output, as for `webui build`. A path such as `/static/` also serves the build output under that prefix. A URL on another host prints a hint, and the server keeps serving the build output at its usual paths. | *(none)* |
| `--legal-comments <MODE>` | Legal comment handling: `inline` preserves legal CSS comments, `none` strips all comments | `inline` |
| `--minify` | Minify component `.css` files and inline `<style>` tags during build | *(off)* |

The `APP` directory should contain your entry HTML and component files.

The server listens on `127.0.0.1` and accepts only `127.0.0.1`, `localhost`,
and valid subdomains of `.localhost` (such as `play.xbox.localhost`) on its
listening port by default. Requests with another, missing, or malformed Host
receive HTTP 400 before reaching the app or `--api-port` proxy. A `.localhost`
name must resolve to `127.0.0.1` on your machine to connect to this IPv4 server.
When a reverse proxy preserves a custom Host, pass `--allowed-host dev.example`
for that exact name at the server's port (or without a port), or
`--allowed-host dev.example:443` when the proxy forwards a different port.
Add only names whose DNS you control; this option does not enable CORS or
authenticate proxied API requests.

#### Localized previews

Use the same build flags as the [release build](#webui-i18n), including
the plugin and projection settings. Keep the server pack outside
`--servedir`. One file supplies the language for every request:

```bash
webui serve ./src --plugin webui --state ./data/state.json --locale-pack ./packs/en-US/server.json --watch
```

The CLI prepares each file (up to 64 MiB) once per build, not once per
request. With `--watch`, edits to a pack also trigger a rebuild. A missing,
malformed or incompatible pack prevents startup or causes a rebuild error.
If you change the templates, run `webui build` and `webui i18n` again for
the new build.

To preview multiple languages, repeat `--locale-pack` and let your API
choose the language and wording release:

```bash
webui serve ./src --plugin webui --state ./data/state.json --api-port 4000 \
  --locale-pack ./packs/en-US/server.json --locale-pack ./packs/es/server.json
```

The first pack is used for the initial render check. Supply any required
message arguments in `--state`, even if the API also provides them. For each
request the **API response** must include `X-WebUI-Locale-Pack: sha256:<hex>`,
where `<hex>` is the 64 lowercase hexadecimal digits of the SHA-256 digest
of the selected `server.json` file's exact bytes. Compute these identifiers
when publishing the release, not while handling requests. The digest
identifies wording as well as language; the protocol build ID alone does not.
Use the same header for buffered JSON state, navigation partials and
progressive HTML streams. A stream keeps its initial pack across all steps.
Missing, duplicate or unknown selectors return HTTP 502 rather than guessing
a language. Neither state fields nor headers from the browser select a file.
See `examples/app/i18n` for a bilingual API and release-pinned browser loader.

#### Bounded dev-server shutdown

Both `webui serve` and `webui press serve` accept `--shutdown-timeout`:

```bash
webui serve ./src --state ./data/state.json --watch --shutdown-timeout 10
webui press serve --shutdown-timeout 10
```

Without the flag, shutdown waits for the active rebuild to finish with no
deadline. With it, one supervised server process remains alive across rebuilds,
retaining the warm build cache. A first Ctrl-C (or Unix SIGTERM or SIGHUP when
supported by the platform signal handler) requests HTTP stop, then waits for the
active rebuild within the specified grace period. Existing HTTP connections are
stopped rather than drained.
A second stop request or an expired grace period terminates the owned server
process tree and returns a nonzero status. The flag also applies during initial
build and when `webui serve` runs without `--watch`.

The supervisor allows up to two additional seconds to confirm the server child
exited. Forced termination can leave incomplete generated files; rebuild before
using them. Normal child failures retain their exit codes.

Containment uses Windows Job Objects or Unix process groups. It does not cover
descendants that escape containment or daemonize, uninterruptible kernel tasks,
or force-killing the supervisor. OS scheduling means the timeout is not a hard
real-time guarantee. In supervised mode, stdin is reserved for shutdown control.
On Unix, output is relayed by the foreground supervisor so terminals with
`TOSTOP` do not suspend the contained server when it writes output.

**What it does:**

1. Builds the protocol from your `APP` directory (no separate `webui build` step needed)
2. Renders the entry template with state data
3. Serves the rendered HTML and configured static assets
4. If `--watch` is enabled, watches app, state, locale pack, and explicit projection manifest files for changes
5. If `--watch` is enabled, automatically rebuilds and re-renders when files change
6. If `--watch` is enabled, reloads connected browsers through the live-reload script

When `--api-port` is set, backend state requests and `/api/*` forwarding use
the encoded path and query exactly as received except for the entry route alias.
`/` and `/index.html` both resolve backend state at `/` (the entry path is
normalized), while still preserving the query string. All other request paths
forward their encoded path and query unchanged. Do not double-encode route
parameters for development. For example, `%2F` remains part of one parameter
instead of becoming a path separator.

For progressive HTML, the server sends
`Accept: application/x-webui-stream, application/json` to the API backend. A
backend can return a versioned NDJSON control stream:

```text
{"type":"start","version":2,"state":{"query":""}}
{"type":"defer","boundary":{"owner":"index.html","name":"slow-section"}}
{"type":"resume","boundary":{"owner":"ntp-page","name":"search-ready"},"state":{"query":""},"mode":"updatable"}
{"type":"update","boundary":{"owner":"ntp-page","name":"search-ready"},"state":{"query":"webui"}}
{"type":"resume","boundary":{"owner":"index.html","name":"slow-section"}}
```

`start` appears once. It renders until the first runtime occurrence or terminal.
`defer` parks a pending `deferrable` boundary with its placeholder so the shell
continues streaming immediately. Each `resume.boundary` targets either an
already-deferred boundary or the current pending cursor using `owner`, `name`,
and `key` (omitting `key` only when the descriptor has none; an optional
`declarationId` tightens the match). If `resume.boundary` names a later
boundary while the current cursor is `deferrable`, the CLI automatically defers
intervening deferrable boundaries until the target is reached. If a `resume`
targets an already-deferred boundary while later boundaries are still pending,
the CLI defers any remaining `deferrable` boundaries to `</body>` so the patch
flushes immediately (or queues the resume/update until any preceding
non-deferrable boundary completes and the shell reaches `</body>`). Resume `state`
is optional: provide an object to overlay state via core `resume`, or omit
`state` to reuse the retained state via `resume_current`. `mode` is `final` by
default or `updatable`. `update.boundary` uses the same identity to target one
previously committed updatable occurrence and requires object-valued `state`.

The control stream has no `advance` record because the CLI drives that core
operation:

| Core step state | CLI action |
|---|---|
| descriptor present | Wait for the matching `resume` control and call core `resume` |
| no descriptor and not done | Call core `advance` |
| done | Complete the browser response |

Core `resume` emits only the pending occurrence through its checkpoint. Core
`advance` emits the following parent or tail bytes through the next descriptor
or terminal. After the backend sends the resume for the final descriptor and
closes its NDJSON body, the CLI's final `advance` emits the terminal. There is
no separate end command.

The CLI owns response-local instance IDs and the browser transport. A
capacity-one command channel preserves backpressure, and each record is capped
at 2,000,000 bytes. Deferred `resume`/`update` records queued behind a pending
non-deferrable boundary are bounded at 1,024 operations and 4,000,000 aggregate
bytes. Before HTTP 200, bytes from `start` are staged without
copying up to a 4,000,000-byte limit. Dropping the browser response cancels the
backend stream. The backend must honor its HTTP writer's backpressure signal and
cap concurrent streams. Returning JSON retains ordinary buffered behavior. See
[`<boundary>`](/learn/directives/boundary) and
`examples/app/streaming`.

If the backend is unreachable, returns state the server cannot parse, or answers
a stream request with a non-success status such as `503` from its concurrency
cap, `webui serve` logs one warning and still renders the page from fallback
state unless multiple packs require an explicit selector. A refused request
never started a stream, so it degrades the same way an
unreachable backend does instead of replacing your app with the upstream error
body. A failure that occurs *after* the stream is live still fails the response,
because bytes already sent to the browser cannot be rewound.

After generated assets and `--servedir` files miss, route fallback is based on
the `Accept` header. Requests that explicitly accept `text/html` or
`application/xhtml+xml` receive the SSR document, and requests that explicitly
accept `application/json` receive the JSON partial response. `q=0` disables
that media type, while a malformed or out-of-range `q` value falls back to
`q=1.0`; when HTML and JSON are both acceptable, the higher `q` wins and exact
ties prefer JSON. Missing or wildcard-only `Accept` headers return 404, as do JS,
CSS, image, and other
non-HTML/non-JSON asset requests. Dots are valid in route segments, so paths
such as `/docs/v2.1` can still fall back to the route renderer.

**Examples:**

```bash
# Start serving the current directory
webui serve . --state ./state.json --servedir ./assets

# Serve the Hello World example after building its browser assets
webui serve ./examples/app/hello-world/src --state ./examples/app/hello-world/data/state.json --servedir ./examples/app/hello-world/dist --theme @microsoft/webui-examples-theme --watch

# Use a custom port
webui serve ./my-app --state ./state.json --servedir ./assets --port 9090 --watch

# Use style CSS mode
webui serve ./my-app --state ./state.json --servedir ./assets --css style --watch

# Use the WebUI Framework plugin for hydration
webui serve ./my-app --state ./state.json --plugin=webui --port 3001

# Rebuild with automatic state projection and a separate browser bundler
webui serve ./my-app --state ./state.json --plugin=webui --servedir ./dist --watch

# Dev server with external components (--watch watches local paths)
webui serve ./my-app --state ./state.json --components @reactive-ui --watch

# Proxy route requests to your API server (e.g. Express on port 4000)
webui serve ./my-app --state ./state.json --api-port 4000 --watch

# Apply a design token theme from an npm package
webui serve ./my-app --state ./state.json --theme @my-org/brand-tokens --watch

# Apply a design token theme from a local JSON file
webui serve ./my-app --state ./state.json --theme ./themes/dark.json --watch
```

When `--theme` is present on `build` or `serve`, every required token must
exist in every theme. Nested fallback tokens are validated individually:
`var(--a, var(--b, var(--c)))` requires `a`, `b`, and `c` unless a token is
defined by local or ancestor CSS. A `var()` usage with a literal fallback (e.g.
`var(--brand, #000)`) is exempt — the token is still hoisted for runtime
resolution but its absence does not fail the build. When such a literal-fallback
token is also absent from every theme it is surfaced as a non-fatal
`unthemed-token` **warning** (rendered like an error, with location, snippet, and
a `did you mean …?` suggestion) since it is usually a typo.

`--emit-component-assets` behaves identically on `serve` and `build`: each listed
root is parsed and validated on every build - its template and CSS are checked
for HTML and theme-token errors even though the component is not part of the
initial SSR tree - so authoring mistakes in lazily loaded components fail the
dev build instead of being silently skipped. Generated stable roots are served
from memory and immutable dependencies from disk. Without
`--modules-out`, the server owns a temporary input directory for its
lifetime. With `--modules-out`, successful
rebuilds also refresh the stable inputs consumed by an application bundler
watcher. In `serve --watch`, the output directory may be inside a watched source
root, such as `./.webui`, but cannot equal or contain one because generated
writes are excluded from source watching. With `--metafile`, a successful
rebuild atomically replaces the metafile; a failed rebuild leaves the last valid
metafile and generated inputs untouched. The metafile itself is ignored by the
watcher to prevent rebuild loops.

For `--plugin webui` apps with a separate bundler watcher, pass `--modules-out`
so every successful rebuild refreshes the generated client ES modules where
your bundler's watcher imports them.

Unchanged graph inputs keep their modification times. Older generated payloads
remain in persistent output directories; WebUI does not delete files from a
developer-owned directory. Clear and recreate the disposable output directory
when a clean build is needed. For native ESM loading, report real open failures
and offer an explicit reload, or use
application-bundler-owned chunk recovery. Resetting an import promise alone
cannot clear a failed native module from the browser cache.

In `serve --watch`, rebuild failures are sticky: the terminal and live-reload
SSE report the error, and refreshing the page returns the latest rebuild error
instead of stale HTML while keeping the live-reload connection active. The next
successful rebuild clears the error and reloads connected browsers.

**Routes:**

| Path | Description |
|------|-------------|
| `/` or `/index.html` | Rendered HTML with live-reload script |
| `/*.webui.js` | In-memory generated root and component modules emitted by `--emit-component-assets` |
| `/*` | Static files from `--servedir` (when provided) |
| `/*` with `Accept: text/html`, `application/xhtml+xml`, or `application/json` at q > 0 after asset misses | SPA route fallback (highest q wins; JSON wins exact ties) |
| Missing JS, CSS, image, and wildcard-only asset requests | 404 |
| `/hmr` | HMR version endpoint (polling backend, only when `--watch`) |

When `--asset-base` is a path such as `/static/`, stylesheets, generated
modules, and `--servedir` files are also served under that prefix, so
`/static/my-card.css` works locally. See [lazy template bodies](/learn/lazy)
for authoring lazy regions.

## Error output and exit codes

When a template has an authoring mistake, the CLI prints a structured diagnostic with a stable error code, the source location, the offending snippet, and an actionable `help:` line:

```
✘ error: invalid <for> each expression [invalid-for-each]
  --> index.html:67:5
    each="person inpeople"
  help: use the form each="item in collection", e.g. each="todo in todos"
```

Where the mistake is likely a typo, the `help:` line suggests the intended name — a misspelled directive attribute (`eahc` → `each`) or an unregistered custom-element tag that closely matches a registered component **in the same namespace** (`<mp-buton>` → `<mp-button>`). A custom element in a different namespace (e.g. a third-party `<md-button>`) is left untouched and passes through to the browser.

### JSON diagnostics

With `--format json`, each error, starter browser build warning, or state
projection warning is emitted as a single JSON object on **stdout** (the
colorized terminal output is suppressed), so editors and CI can consume it:

```bash
webui build ./my-app --out ./dist --format json
```

```json
{
  "severity": "error",
  "code": "invalid-for-each",
  "message": "invalid <for> each expression",
  "file": "index.html",
  "line": 67,
  "column": 5,
  "snippet": "each=\"person inpeople\"",
  "help": "use the form each=\"item in collection\", e.g. each=\"todo in todos\"",
  "chain": ["Build failed", "Failed to parse index.html", "..."]
}
```

Fields that don't apply to a diagnostic are `null`. Native browser build warnings,
state projection warnings (`PROJ-B003`), lazy static-import defeat warnings
(`lazy-static-import-defeat`), and native form-control attribute warnings
(`native-control-attribute`) use `"severity": "warning"` and an empty `chain`.
The `code` is stable across releases. Branch on it rather than on the
human-readable `message`.

### Exit codes

The process exit code follows the BSD `sysexits.h` conventions so scripts and CI can branch on the cause:

| Code | Meaning |
|------|---------|
| `0` | Success |
| `1` | Generic failure |
| `2` | Invalid arguments / usage |
| `65` | Template or authoring error, including an omitted required pack or invalid server pack (`EX_DATAERR`) |
| `66` | Missing input: app folder, `--state` or `--locale-pack` file, `--servedir`, or entry file (`EX_NOINPUT`) |
| `69` | Requested `--port` is already in use (`EX_UNAVAILABLE`) |
| `73` | Nonempty `webui init` destination (`EX_CANTCREAT`) |
| `74` | I/O error reading or writing files (`EX_IOERR`) |

## App Folder Structure

The CLI expects your app folder to contain an entry HTML file and optionally web component files:

```
my-app/
├── index.html          # Entry template (or specify with --entry)
├── my-card.html        # Web component: <my-card>
├── my-card.css         # Component styles (auto-discovered)
├── nav-bar.html        # Web component: <nav-bar>
├── nav-bar.css         # Component styles
├── styles.css          # Global styles
└── app.js              # Client-side scripts
```

### Component Discovery

The CLI automatically discovers web components in your app folder:

- **HTML files with a hyphen** in the name are treated as components (e.g., `my-card.html` → `<my-card>`)
- **CSS files** with the same name are automatically paired (e.g., `my-card.css`)
- Components are registered and available for use in your templates
- Discovery is recursive - components in subdirectories are also found

### Entry Template

Your entry HTML file is a standard HTML document using WebUI directives:

```html
<!DOCTYPE html>
<html lang="en">
<head>
    <title>My App</title>
    <link rel="stylesheet" href="styles.css">
</head>
<body>
    <h1>Hello, {{name}}!</h1>

    <for each="item in items">
        <my-card>{{item.title}}</my-card>
    </for>

    <if condition="showFooter">
        <footer>Thanks for visiting</footer>
    </if>
</body>
</html>
```

## Build Output

The `--out` folder will contain:

```
dist/
├── protocol.bin        # The WebUI protocol (WUP2 compact binary)
├── my-card.css         # Component CSS (Link strategy or .link.css override)
└── nav-bar.css         # Component CSS (Link strategy or .link.css override)
```

With `--css style` or `--css module`, no CSS files are written unless individual components opt into external files with `<component>.link.css`. Localized templates also emit `i18n-manifest.json`.

### protocol.bin

Load this binary artifact once in a [host integration](/build/integrations/),
then render with request-specific state. Do not edit it by hand or send it to
the browser for ordinary native SSR. Rebuild it from templates when the app
changes, and use `webui inspect` for a readable debugging view.

## Error Messages

The CLI provides helpful error messages with suggestions:

```
  ✘ Failed to read /path/to/app/index.html
  caused by: No such file or directory (os error 2)

  hint: Try using --entry <file> to specify a different entry file
```

```
  ✘ App folder not found: /nonexistent/path
  caused by: No such file or directory (os error 2)

  hint: Check that the app folder path exists
```

## Plugins

The `--plugin` flag loads framework-specific extensions that customize both parsing and rendering behavior. The available plugin identifiers are listed in the [Plugins](/reference/plugins/) reference. No plugin is enabled by default — output is plain SSR HTML unless one is selected.

```bash
# Load a plugin by name
webui build ./my-app --out ./dist --plugin=<name>
webui serve ./my-app --state ./state.json --plugin=<name>
```

See [Plugins](/reference/plugins/) for detailed documentation.

## External Component Sources

The `--components` flag lets you discover components from npm packages or local directories outside your app folder. This is useful for shared component libraries.

### npm Packages

Pass an npm package name. The package must already be installed in `node_modules/`.
Use an unscoped name, `@scope`, or `@scope/package`, optionally followed by `/*`.
Package subpaths, traversal, and backslashes are not valid package identifiers.
For a filesystem directory, pass an explicit local path such as `./shared/components`.

```bash
# Single package
webui build ./my-app --out ./dist --components my-widget

# Scoped package (discovers all sub-packages)
webui build ./my-app --out ./dist --components @reactive-ui

# Specific scoped sub-package
webui build ./my-app --out ./dist --components @reactive-ui/button
```

**Default WebUI package requirements:**

Provide `<component-name>.html` files beneath the package's `components/`
directory. There is no implicit package-root fallback.
Set `"webui": { "components": ["./src/components"] }` in the package's
`package.json` to select alternate ordinary HTML roots, or use an empty array
to disable ordinary HTML discovery. Declared roots must be readable directories
within the package.
The filename determines the component name, including in nested directories.
Matching `.css` supplies styles; a matching `.ts` or `.js` sibling marks that
component as authored. Package exports and CEM metadata do not select or rename
native templates, and no manifest is required.

See
[External components](/learn/components#external-component-sources)
for the native package layout.
**Resolution:** The CLI searches ancestor `node_modules/` directories for the
requested package or scope, not merely the nearest `node_modules/`. Symlinks
(pnpm, npm workspaces) are resolved automatically. A bare scope searches its
nearest matching directory, skips unrelated packages, and reports failures
in declared component packages.
Collection spellings `@scope/*` and `@scope/package/*` select the same sources as
`@scope` and `@scope/package`; quote them to avoid shell glob expansion.

### Local Paths

Pass a filesystem path to discover components the same way the app directory
is scanned. A sibling `.ts` or `.js` file marks a component as
authored/interactive. Otherwise the component remains HTML-only.

```bash
# Relative path
webui build ./my-app --out ./dist --components ./shared/components

# Absolute path
webui build ./my-app --out ./dist --components /libs/ui-kit
```

### Multiple Sources

Combine multiple `--components` flags:

```bash
webui build ./my-app --out ./dist \
  --components @reactive-ui \
  --components ./shared/components \
  --components my-widget
```

### Caching

Discovered npm package components are cached at `~/.webui/cache/components/`.
Source selection is reevaluated on each build. Changes to component inventory,
template/style contents, or script ownership invalidate cached results,
including optional file creation and removal.
Package discovery caches also invalidate on `package.json` changes, including
edits to `webui.components`.
Local path sources are always re-scanned.

## Next Steps

- [Your first page](/start/first-page) - Render HTML from a template and data
- [Components](/learn/components/) - Learn about web components
- [Template Directives](/learn/directives/) - `<for>`, `<if>`, and `{{}}`
- [Platform Handlers](/build/integrations/) - Render protocols with state at runtime
