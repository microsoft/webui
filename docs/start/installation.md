---
description: Install the WebUI CLI, verify your setup, and choose a backend integration when you are ready to deploy.
---

# Installation

There are two ways to get started:

- **Follow the lessons:** install the CLI with a package manager and create
  `hello-webui`. Start below.
- **Generate an application:** install the [native toolchain](#native-toolchain),
  choose a server language, and run [`webui init`](#scaffold-an-application).
  Frontend compilation does not need Node.js.

Either way, you can choose your backend independently of your frontend tools.

<span id="install-the-cli"></span>
<span id="package-managed-lesson-setup"></span>

## Set up the lesson project

Install a current **Node.js LTS** release and use npm, pnpm, Yarn, or Bun.
You do not need Rust when installing a supported prebuilt package.

Create a project directory:

```bash
mkdir hello-webui
cd hello-webui
```

Create `package.json` with these scripts. If you already have one, merge the
scripts into it.

**`package.json`**

```json
{
  "name": "hello-webui",
  "private": true,
  "type": "module",
  "scripts": {
    "dev": "webui serve ./src --state ./data/state.json",
    "build": "webui build ./src --out ./dist"
  }
}
```

Install the CLI as a development dependency:

<webui-press-tabs sync="package-manager" storage="local">
<webui-press-tab slot="tab" value="npm" active>npm</webui-press-tab>
<webui-press-tab slot="tab" value="pnpm">pnpm</webui-press-tab>
<webui-press-tab slot="tab" value="yarn">Yarn</webui-press-tab>
<webui-press-tab slot="tab" value="bun">Bun</webui-press-tab>
<webui-press-tab-panel active>

```bash
npm install --save-dev @microsoft/webui
```

</webui-press-tab-panel>
<webui-press-tab-panel>

```bash
pnpm add -D @microsoft/webui
```

</webui-press-tab-panel>
<webui-press-tab-panel>

```bash
yarn add --dev @microsoft/webui
```

</webui-press-tab-panel>
<webui-press-tab-panel>

```bash
bun add --dev @microsoft/webui
```

</webui-press-tab-panel>
</webui-press-tabs>

Keep optional dependencies enabled; they supply the native binaries for
Windows, macOS, and Linux on x64 and ARM64. Commit your lockfile so teammates
and CI use the same versions.

## Verify the CLI

<webui-press-tabs sync="package-manager" storage="local">
<webui-press-tab slot="tab" value="npm" active>npm</webui-press-tab>
<webui-press-tab slot="tab" value="pnpm">pnpm</webui-press-tab>
<webui-press-tab slot="tab" value="yarn">Yarn</webui-press-tab>
<webui-press-tab slot="tab" value="bun">Bun</webui-press-tab>
<webui-press-tab-panel active>

```bash
npm exec --no -- webui --help
```

</webui-press-tab-panel>
<webui-press-tab-panel>

```bash
pnpm exec webui --help
```

</webui-press-tab-panel>
<webui-press-tab-panel>

```bash
yarn run webui --help
```

</webui-press-tab-panel>
<webui-press-tab-panel>

```bash
bun run webui --help
```

</webui-press-tab-panel>
</webui-press-tabs>

You should see the CLI help. npm's `--no` prevents it from installing a package
if the local command is missing.

If the command fails, check [Installation policies](#installation-policies).
Use `@microsoft/webui`, not the unrelated package named `webui`; a global
installation is not needed.

<span id="configure-packagejson"></span>

## Create your first page

Your CLI is ready. Continue with [Your first page](/start/first-page) in the
same directory to create the HTML template and JSON data used by `dev`.
You do not need a browser runtime or production server for that lesson.

## Native toolchain

Use this setup if you want to generate an application rather than follow the
lessons. It compiles your frontend without Node.js and runs it with your
chosen server.

### Install the toolchain

You need the WebUI CLI and its matching native TypeScript compiler. A CLI
installed through Cargo or npm alone is not enough for `webui app check`.

1. Download the `webui-toolchain-<version>-<target-triple>.tar.gz` archive for
   your operating system and CPU, plus its matching `.sha256` file, from
   [WebUI Releases](https://github.com/microsoft/webui/releases).
   Use the same WebUI version as your project.
2. Verify the archive against the `.sha256` file, then extract it.
3. Add the extracted `bin/` directory to your `PATH`. Keep the archive's
   directories together:

```text
webui-toolchain/
  bin/webui                 # webui.exe on Windows
  compiler/tsc              # tsc.exe on Windows; lib*.d.ts beside it
  notices/
  toolchain.json
```

Run `webui --help` to verify the CLI.

The toolchain supports macOS, GNU/Linux, and MSVC Windows on x64 and ARM64.
Linux musl targets are not supported.

If you keep the toolchain elsewhere, set `WEBUI_TOOLCHAIN_DIR` to its extracted
root and use the matching CLI. An invalid override causes an error; WebUI will
not look elsewhere. Native checking requires the bundled TypeScript 7.0.2
compiler and does not use a `tsc` on your `PATH` or download one for you.

### Install your server's prerequisites

The WebUI toolchain does not install your server language or its SDK.
Install the requirements for the server you plan to use:

| Server | Prerequisites |
| --- | --- |
| Rust | Rust 1.100.0+ and Cargo; see [Rust installation](/build/integrations/rust#installation) |
| Go | Go 1.25+, a cgo C compiler, and the matching [standalone SDK](/build/integrations/go#installation) |
| C/C++ | CMake 3.24+, a native C/C++ toolchain, and the matching [standalone SDK](/build/integrations/ffi#standalone-native-sdk) |
| .NET | .NET 8 SDK and an approved source for matching [Microsoft.WebUI packages](/build/integrations/dotnet) |
| Node | Node.js 22+ with native-addon support |
| Bun | Bun with Node-API support |

For Go, C, and C++, install the standalone SDK separately at `.webui/sdk` or
set `WEBUI_SDK_DIR` to its location. Run `webui sdk check` to verify it.
Rust uses Cargo packages, .NET uses NuGet runtime packages, and Node/Bun use
the native addon instead.

### Scaffold an application

With the toolchain and server prerequisites installed, create a Rust app:

```bash
webui init my-app --server rust --install --no-interactive
cd my-app
webui app check
webui app dev
```

Replace `rust` with `dotnet`, `c`, `cpp`, `go`, `node`, or `bun` to use another
server. `--install` restores that server's dependencies; it does not install
system toolchains or download the standalone SDK.

The starter has server-rendered Home and About pages and an interactive
counter. Links use ordinary document navigation, and About needs no
JavaScript. It does not include a UI kit, database, authentication, or client
router.

Every starter uses `webui.toml`. Rust, Go, C, C++, and .NET projects have no
`package.json` or JavaScript build scripts. Node and Bun projects have a
`package.json` for server dependencies, but use the same native frontend
tooling.

To create files without installing dependencies, omit `--install`. Generation
works offline once the CLI is installed and never overwrites existing files.
Without `--no-interactive`, a terminal session offers dependency installation
and the optional [AI reference skill](#ai-coding-agents).

When you are ready for a production build, run:

```bash
webui app build
webui app start
```

`start` runs the recorded build without restoring dependencies or compiling
again. `webui app build` also verifies automatically that your browser runtime
and streaming imports include the capabilities required by your compiled
templates. See the [`webui init` reference](/reference/cli/#webui-init) for
automation flags and package-manager options.

<details>
<summary>Only need the standalone CLI?</summary>

If you already have Rust 1.100.0+, you can install the CLI through Cargo:

```bash
cargo install microsoft-webui-cli
```

This is enough for standalone template compilation. It does not install the
native TypeScript compiler required by `webui app check`.

</details>

<span id="deep-integrations"></span>

## Choose a backend

The lessons use the CLI to serve local previews. For production, use the
renderer from your backend. Each guide covers installation and server
integration:

| Backend | Guide |
| --- | --- |
| Rust | [Build and render with the Rust API](/build/integrations/rust) |
| Node.js and Bun | [Use the native addon](/build/integrations/node) |
| .NET | [Integrate with ASP.NET](/build/integrations/dotnet) |
| Go | [Use the native Go binding](/build/integrations/go) |
| Dart | [Use the native Dart binding](/build/integrations/dart) |
| C, Python, and other languages | [Use the C ABI](/build/integrations/ffi) |
| WebAssembly | [Render in a browser host](/build/integrations/wasm) |

For Node hosts, `@microsoft/webui` provides rendering APIs.
Custom Node build scripts use `@microsoft/webui/build.js` for compilation.
See [Choose an entry point](/build/integrations/node#choose-an-entry-point).

## AI coding agents

The optional WebUI reference skill gives your coding agent offline guides
that match your installed version.

**For a native application**, add `--ai-skill` when creating the project:

```bash
webui init my-app --ai-skill --no-interactive
```

The project-local skill finds the bundled reference through
`webui reference --path`. It needs neither Node.js nor a network connection.
Keep your CLI version aligned with `webui.toml`.

**For a package-managed frontend**, install the skill from your project:

```bash
npx skills add microsoft/webui --skill webui-reference
```

Add `--global` if you want the skill available across projects. It reads
`@microsoft/webui/ai.md` and the guides bundled with the package, including
in hoisted workspaces. Install `@microsoft/webui` even if you only use the
browser framework, and keep their versions aligned.

Upgrading WebUI updates the reference without reinstalling the skill. If you
have an older skill that cannot read local guides, reinstall it once in the
same scope. Missing guides should be reported, not replaced with the latest
online version. Website tools and external links still need a network.

See the [AI authoring reference](/ai) for more detail.

<span id="add-what-your-app-needs"></span>

### Add the optional browser runtime

Static SSR pages need no browser JavaScript. When a page needs client-side
interactivity or progressive streaming, install `@microsoft/webui-framework` at
the same version as `@microsoft/webui`:

```bash
npm install @microsoft/webui-framework
```

`@microsoft/webui-framework` has no package-root side effects. Import your
component modules and call `startRuntime(options?)` from
`@microsoft/webui-framework/runtime.js` with only the capabilities your build
uses:

```ts
// Minimal tree-shaken entry (for Shadow + Light `--css link`)
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { registerAotClient } from './aot/entry.client.mjs';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import './my-counter.js';

startRuntime({ client: registerAotClient, styles: linkStyles });
```

Choose or omit each `startRuntime()` option to tree-shake unused subsystems:

- `client: registerAotClient` from generated `aot/entry.client.mjs` (emitted automatically for `--plugin webui`).
- `styles: linkStyles` from `@microsoft/webui-framework/styles/link.js` for Shadow + Light `--css link`.
- `styles: lightLinkStyles` from `@microsoft/webui-framework/styles/light-link.js` for Light-only `--dom light --css link`.
- `styles: inlineStyles` from `@microsoft/webui-framework/styles/style.js` for `--css style`.
- `styles: moduleStyles` from `@microsoft/webui-framework/styles/module.js` for `--css module`.
- Omit `styles` for styleless apps or Light DOM SSR-only Link/Style pages where `<head>` owns CSS.
- `staticHosts` from `@microsoft/webui-framework/static-hosts.js` only when scriptless components mount dynamically in routes, `<if>`, or `<for>`.
- `renderCompletion` from `@microsoft/webui-framework/render-completion.js` only when calling `$whenRendered()` directly.
- `renderCompletion: hydrationCompletion` (and standalone `whenHydrated()`) from `@microsoft/webui-framework/hydration.js` when awaiting pre-upgrade or deferred component hydration via `$whenHydrated()` / `whenHydrated()`.

`startRuntime()` validates required runtime and style capabilities immediately
at startup and throws an actionable error naming the exact missing import if a
required style strategy is omitted.

### Full startup example

Pass `registerAotClient` from generated `aot/entry.client.mjs`, pick the CSS
strategy matching your build's `--css` flag - or an array of the matching
installers listed in `requiredCapabilities.styleStrategies` when per-component
`.link.css`, `.style.css`, or `.module.css` overrides mix strategies - and omit
`staticHosts` or `renderCompletion` if your app does not need them:

```ts
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { registerAotClient } from './aot/entry.client.mjs';
// Match your build's --css flag: linkStyles (styles/link.js),
// lightLinkStyles (styles/light-link.js), inlineStyles (styles/style.js),
// or moduleStyles (styles/module.js).
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';

startRuntime({
  client: registerAotClient,
  styles: linkStyles,
  staticHosts,
  renderCompletion,
});
```

For progressive streaming (`<boundary>`), call bare `startStreaming()` from
`@microsoft/webui-framework/streaming-runtime.js` when `<boundary>` is only in
the entry document with external `<link>` or no CSS and scripted/native
elements, or pass the optional streaming capabilities your page uses:

```ts
import { startStreaming } from '@microsoft/webui-framework/streaming-runtime.js';
import { streamingSpans } from '@microsoft/webui-framework/streaming/spans.js';
import { streamingStyles } from '@microsoft/webui-framework/streaming/styles.js';
import { streamingStaticHosts } from '@microsoft/webui-framework/streaming/static-hosts.js';

startStreaming({
  spans: streamingSpans,
  styles: streamingStyles,
  staticHosts: streamingStaticHosts(() =>
    import('@microsoft/webui-framework/static-hosts.js').then((m) => m.staticHosts()),
  ),
});
```

Include `spans: streamingSpans` when `<boundary>` lives inside reusable
component templates, `styles: streamingStyles` when streaming `--css style`
inline stylesheets, and `staticHosts: streamingStaticHosts(...)` when boundaries
stream scriptless custom-element hosts. `startStreaming()` fails immediately
and loudly with exact import instructions if any of these capabilities are
needed at runtime without the matching import. See [Hydration](/build/hydration)
for full details.

## Next steps

- [Browser interaction](/start/add-interactivity): add the optional component runtime.
- [Routing](/build/routing): add client-side navigation.
- [Language integrations](/build/integrations/): embed the renderer in your backend.

## Installation policies

If your package install or CLI check fails, first distinguish a blocked setup
script from a failed download. They have different fixes.

<details>
<summary>Setup scripts blocked?</summary>

`@microsoft/webui` uses `postinstall` to prepare the native CLI. Your package
manager may require approval before running it. Review the package and your
team's policy first. In a workspace, make approvals at the root that owns
the policy.

<webui-press-tabs sync="package-manager" storage="local">
<webui-press-tab slot="tab" value="npm" active>npm</webui-press-tab>
<webui-press-tab slot="tab" value="pnpm">pnpm</webui-press-tab>
<webui-press-tab slot="tab" value="yarn">Yarn</webui-press-tab>
<webui-press-tab slot="tab" value="bun">Bun</webui-press-tab>
<webui-press-tab-panel active>

**npm 12 and later:** list pending scripts, approve the reviewed package,
then run setup:

```bash
npm install-scripts ls
npm install-scripts approve @microsoft/webui
npm rebuild @microsoft/webui
```

Approval is recorded in `allowScripts` in `package.json`, pinned to the
installed version by default. Review it again after upgrading.

**npm 11 and earlier** normally run scripts unless disabled and do not have
`npm install-scripts`. Check for an `ignore-scripts` setting or explicit denial
and resolve it through your project's policy. Do not use
`--dangerously-allow-all-scripts` to bypass review.

See [npm install-script approvals](https://docs.npmjs.com/cli/v12/commands/npm-install-scripts/)
and [npm rebuild](https://docs.npmjs.com/cli/v12/commands/npm-rebuild/).

</webui-press-tab-panel>
<webui-press-tab-panel>

**pnpm 12:** an install can stop with `ERR_PNPM_IGNORED_BUILDS` while packages
await approval. After reviewing WebUI, run:

```bash
pnpm approve-builds @microsoft/webui
pnpm install
```

Named approval affects only WebUI and rebuilds it if approval was pending.
Rerunning install completes an interrupted setup. Decisions are recorded in
`pnpm-workspace.yaml` under `allowBuilds`, or under `permissions` when that
policy is configured in pnpm 12.11 or later.

For **pnpm 10.1 and later versions without named approvals**, run
`pnpm approve-builds` interactively and select only reviewed packages.
Do not use `--all` or disable build-script enforcement.

See [pnpm approve-builds](https://pnpm.io/cli/approve-builds) and
the [pnpm 10 approval workflow](https://pnpm.io/10.x/cli/approve-builds).

</webui-press-tab-panel>
<webui-press-tab-panel>

**Yarn 2 and later:** if scripts are disabled through `enableScripts`, add
this per-package approval to the root `package.json`. Preserve existing
`dependenciesMeta` entries:

```json
{
  "dependenciesMeta": {
    "@microsoft/webui": {
      "built": true
    }
  }
}
```

Then run:

```bash
yarn install
yarn rebuild @microsoft/webui
```

**Yarn Classic (1.x)** normally runs dependency scripts unless disabled.
It does not use the approval and rebuild workflow above.

See [Yarn script policy](https://yarnpkg.com/configuration/yarnrc#enableScripts),
[per-package build permissions](https://yarnpkg.com/configuration/manifest#dependenciesMeta.built),
and [yarn rebuild](https://yarnpkg.com/cli/rebuild).

</webui-press-tab-panel>
<webui-press-tab-panel>

Bun runs lifecycle scripts only for trusted packages. Review the pending
packages, then trust WebUI:

```bash
bun pm untrusted
bun pm trust @microsoft/webui
```

This runs pending scripts and adds WebUI to `trustedDependencies` in
`package.json`. An explicit list replaces Bun's default trust list, so preserve
other reviewed entries. Do not use `bun pm trust --all`.

See [Bun lifecycle scripts](https://bun.sh/docs/pm/lifecycle) and
[bun pm trust](https://bun.sh/docs/pm/cli/pm#trust).

</webui-press-tab-panel>
</webui-press-tabs>

Other tools may need separate approval. Commit reviewed settings and your
lockfile for teammates and CI. Do not enable every dependency's scripts or
override an intentional denial just to make one package work.

</details>

<details>
<summary>Download, registry, or proxy errors?</summary>

Approving scripts will not fix a download or authentication error. Check the
error message, package-manager version, configured registry, and tarball
hostname against your organization's registry and proxy policy.

In **npm 12**, `allow-remote` defaults to `none`, but tarballs on the configured
registry's hostname are allowed. Direct URL dependencies or registries serving
tarballs from another hostname can need additional configuration.
Do not use `--allow-remote=all` as a blanket fix.
See [allow-remote](https://docs.npmjs.com/cli/v12/using-npm/config/#allow-remote)
and [replace-registry-host](https://docs.npmjs.com/cli/v12/using-npm/config/#replace-registry-host).
This npm flag is not shared by pnpm, Yarn, or Bun.

When asking for help, share the error and relevant hostnames with credentials
removed. Do not share tokens or an unredacted configuration file.

</details>
