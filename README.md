# <img src="docs/.webui-press/public/logo.svg" alt="" width="32" height="32"> WebUI

**WebUI** is a high-performance, language-agnostic server-side rendering framework built in Rust for high SSR throughput, low-overhead streaming, and low server and browser memory. It compiles HTML and CSS templates into a compact Protocol Buffer binary (`protocol.bin`) once at build time so runtime rendering streams or buffers HTML directly from request state without a JavaScript runtime, JIT warmup, or per-request template parsing. Interactive Web Components hydrate as islands on the client.

**Documentation:** [microsoft.github.io/webui](https://microsoft.github.io/webui)

## Highlights

- **High-throughput Rust SSR:** Compiled templates execute natively in Rust with no server-side JavaScript engine, JIT warmup, or garbage-collection pauses. Production hosts load and index `protocol.bin` once, share it immutably across requests, and render directly from borrowed state; see the JSON-driven [official benchmarks](https://microsoft.github.io/webui/reference/benchmarks/) and the [performance guide](https://microsoft.github.io/webui/build/performance).
- **Low-overhead streaming SSR:** Incremental, backpressured `StreamingResponse` and `<boundary>` streaming flush completed chunks directly to the transport without buffering entire documents or cloning full state trees, keeping streaming throughput high and memory bounded alongside a separate lightweight early streaming bootstrap.
- **Low memory on server and browser:** Native Rust rendering borrows state and bounds streaming continuations to keep server RSS low. In the browser, Light DOM (`--dom light`), scriptless HTML-only islands (no browser JavaScript required), automatic build-time state projection, deferred hydration, exact-capacity tracking arrays, and shared `EventListenerObject` dispatch keep JavaScript heap and renderer private memory low.
- **Compiled templates & language agnostic:** HTML and CSS compile once into `protocol.bin` with structured JSON diagnostics (`--format json`), rendered from Rust, Node/Bun, .NET/C#, Python, Go, Dart, WebAssembly, or C FFI.
- **Light DOM and Shadow DOM with flexible CSS:** Build with open Declarative Shadow DOM (default) or global Light DOM (`--dom light`, or bare `<template>` wrappers with explicit `<template shadowrootmode="open">` islands). Choose `--css link`, `style`, or `module`, group compatible stylesheets with `--css-bundle`, and use native `@layer` and CSS custom property themes (`--theme`).
- **Layered hydration, lazy packs, and component assets:** Keep static components scriptless (no browser JavaScript required). Defer offscreen work with `w-hydrate="lazy"` and `w-render="lazy"`, defer shells until use with `w-hydrate="interaction"`, split conditional templates into static packs with `<if lazy>`, or emit bundler-owned deferred components with `--emit-component-assets`.
- **Fine-grained client state and projection:** `@observable` and `@attr` drive targeted, microtask-batched DOM updates with `<property>Changed()` hooks and `$whenRendered()`. Automatic build-time state projection (plus `compileProjection()` for external bundlers) narrows initial payloads, and components compose cleanly with framework-agnostic external stores.
- **Nested server-authoritative routing:** Multi-level `<route>` and `<outlet />` hierarchies with `keep-alive`, client `static loader()` and `static action()`, tagged navigation cache and invalidation, hover/intent `routePreload`, pending/error boundaries, and tree-shakeable JSON or NDJSON partial navigation via `@microsoft/webui-delivery`.
- **CI-enforced client runtime budgets:** Production bundle ceilings for the default buffered runtime, progressive streaming early bootstrap, opt-in `<if lazy>` runtime, component-assets startup, and tree-shakeable router policies are enforced in CI (while scriptless pages ship no browser runtime); see the [performance guide](https://microsoft.github.io/webui/build/performance#client-runtime-bundle-budgets).
- **AI coding agent support & plugins:** Offline, version-matched authoring guides via `webui init --ai-skill` (`webui reference --path`) or `npx skills add microsoft/webui --skill webui-reference` (`@microsoft/webui/ai.md`), plus parser and handler plugins for framework-specific hydration and directives.

## Install

```bash
npm install @microsoft/webui
```

Or install the Rust CLI:

```bash
cargo install microsoft-webui-cli
```

For .NET server-side bindings:

```bash
dotnet add package Microsoft.WebUI
```

The NuGet package restores platform-specific `Microsoft.WebUI.Runtime.*` native assets transitively. Azure release validation retains unsigned npm tarballs, unsigned crate archives, signed NuGet packages, and a standalone asset folder containing direct-download native binaries and WASM files as pipeline artifacts. Production runs also attach all four artifact sets to the GitHub Release. Signed `.nupkg` and `.snupkg` files are used for manual NuGet.org publishing.
NuGet metadata uses `Authors=Microsoft`, the `Microsoft` package owner, a stable project URL, the SPDX `MIT` license expression with license acceptance required, release notes links, discoverability tags, and the required `© Microsoft Corporation. All rights reserved.` copyright notice. NuGet.org publishing is not automatic. Before publishing, staged packages and Authenticode-signable contents must be signed with a Microsoft certificate through the approved signing process.

For Python server-side bindings:

```bash
pip install ./microsoft_webui-<version>-cp311-abi3-<platform>.whl
```

`microsoft-webui` is a native PyO3 binding (not `ctypes`) for CPython 3.11+, distributed as prebuilt wheels for Windows, macOS, and manylinux on x86_64 and ARM64, plus one sdist. It is runtime-only: render `webui build` output, but don't compile templates from Python.

## Learn

| Resource | Link |
|----------|------|
| Full documentation | <https://microsoft.github.io/webui> |
| Getting started | <https://microsoft.github.io/webui/start/> |
| CLI reference | <https://microsoft.github.io/webui/reference/cli/> |
| Language integrations | <https://microsoft.github.io/webui/build/integrations> |
| Performance & bundle budgets | <https://microsoft.github.io/webui/build/performance> |
| Official cross-framework benchmarks | <https://microsoft.github.io/webui/reference/benchmarks/> ([`microsoft/webui-benchmarks`](https://github.com/microsoft/webui-benchmarks)) |
| AI coding agent reference | [`docs/ai.md`](docs/ai.md) (<https://microsoft.github.io/webui/start/installation#ai-coding-agents>) |
| Internal implementation benchmarks | [`BENCHMARKS.md`](BENCHMARKS.md) |

## Development

Prerequisites:

- Rust toolchain pinned in [`rust-toolchain.toml`](rust-toolchain.toml), with `clippy` and `rustfmt`
- Node.js 22+ with pnpm
- Go 1.25+ with `gofmt` and a cgo-compatible C compiler for Go-dependent tests
- Dart 3.14+ for Dart binding tests
- `tar` for native SDK archive tests
- Git and Bash for release-tag tests (Git for Windows supplies Bash on Windows)
- Python 3 for release artifact selection tests

Common commands:

| Command | Description |
|---------|-------------|
| `cargo xtask check` | Run the full repository quality gate before commits |
| `cargo xtask fmt` | Check formatting |
| `cargo xtask clippy` | Run clippy lints |
| `cargo xtask test` | Run Rust workspace, WebUI Node package, Go and Dart bindings, release-tag, and desktop contract tests |
| `cargo xtask test-go` | Check Go formatting, run native race tests and vet, and verify an external SDK consumer |
| `cargo xtask test-dart` | Check Dart formatting, run static analysis and native FFI tests, and verify a standalone CLI SDK consumer |
| `cargo xtask e2e` | Run browser end-to-end suites |
| `cargo xtask build` | Build the workspace and examples |
| `cargo xtask desktop-assets` | Build desktop browser assets into ignored target output |
| `cargo xtask package-check` | Generate transient assets and verify Cargo package archives |
| `cargo xtask dev <app>` | Run an example app in development mode |
| `cargo xtask bench <target>` | Run benchmarks |
| `cargo xtask build-windows-local` | Manually build and stage Windows MSVC artifacts on macOS |

`cargo xtask check` and `cargo xtask test` warn and skip tests that require the
Go or Dart executable when absent from `PATH`. If present, failures remain
fatal. `cargo xtask test-go` and `cargo xtask test-dart` always require their
respective toolchains.

### Manual Windows builds on macOS

`cargo xtask build-windows-local` is a local-only helper for producing Windows
x64 and ARM64 release bits from macOS. It does not run in CI and does not
install tools automatically.

Install the build prerequisites once:

```bash
brew install llvm lld
cargo install cargo-xwin --version 0.23.0
rustup target add x86_64-pc-windows-msvc aarch64-pc-windows-msvc
```

If Homebrew's `clang-cl` and LLD are not on `PATH`, add them before running the helper:

```bash
export PATH="$(brew --prefix llvm)/bin:$(brew --prefix lld)/bin:$PATH"
```

Build both Windows targets, or choose one target:

```bash
cargo xtask build-windows-local
cargo xtask build-windows-local --target x64
cargo xtask build-windows-local --target arm64
```

The command stages artifacts into `publish/native/`, `packages/webui-win32-*`,
and `dotnet/runtimes/win-*/native/`. `cargo-xwin` downloads Microsoft Windows
SDK and CRT assets; using it requires accepting the Microsoft SDK license terms
referenced by cargo-xwin.

For a quick local sanity check of the x64 CLI artifact, install Wine Stable:

```bash
brew install --cask wine-stable
```

Wine Stable may require explicit approval in macOS **System Settings** >
**Privacy & Security** because it is not notarized. After approving it, run:

```bash
WINEDEBUG=-all WINEPREFIX="$PWD/.wine-webui-x64" \
  "/Applications/Wine Stable.app/Contents/Resources/wine/bin/wine" \
  "$PWD/packages/webui-win32-x64/bin/webui.exe" --help
```

Use Wine only for the x64 artifact. Test the ARM64 Windows artifact on Windows
ARM hardware or a Windows ARM environment.

For contribution policy, issue guidelines, and the current pull request policy, see [`CONTRIBUTING.md`](CONTRIBUTING.md).

## Project layout

```text
crates/      Rust crates for the CLI, parser, handler, protocol, FFI, Python bindings, and integrations
packages/    npm packages for the CLI, WebUI Framework, router, and platform binaries
dotnet/      .NET bindings, runtime packages, and global tool packaging
go/          Go native C-ABI server-side rendering binding
dart/        Dart native FFI server-side rendering binding
docs/        WebUI Press documentation site
examples/    Example applications and integration samples
```

## Feedback and support

WebUI is an open-source framework built at Microsoft and used in Microsoft Edge, shipping versioned releases. We are not accepting unsolicited pull requests right now, but we do welcome well-documented issues:

| Need | Where to go |
|------|-------------|
| Report a bug | [Choose an issue template](https://github.com/microsoft/webui/issues/new/choose) |
| Request a feature | [Choose an issue template](https://github.com/microsoft/webui/issues/new/choose) |
| Report a documentation need | [Choose an issue template](https://github.com/microsoft/webui/issues/new/choose) |
| Get support guidance | [`SUPPORT.md`](SUPPORT.md) |
| Report a security issue | [`SECURITY.md`](SECURITY.md) |

This project has adopted the [Microsoft Open Source Code of Conduct](CODE_OF_CONDUCT.md).

## Trademarks

This project may contain trademarks or logos for projects, products, or services. Authorized use of Microsoft trademarks or logos is subject to [Microsoft's Trademark & Brand Guidelines](https://www.microsoft.com/en-us/legal/intellectualproperty/trademarks/usage/general). Use of Microsoft trademarks or logos in modified versions of this project must not cause confusion or imply Microsoft sponsorship. Any use of third-party trademarks or logos is subject to those third party policies.

## License

MIT
