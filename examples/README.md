# Examples

This directory contains runnable WebUI examples.

## Structure

- `app/` — source app examples (templates, assets, data)
- `integration/` — host-language integrations that load `protocol.bin` and render HTML

Current entries:

| Example | Description |
|---------|-------------|
| `app/hello-world` | Basic WebUI app with signals, for-loops, if-conditions |
| `app/calculator` | WebUI Framework calculator with custom views and events |
| `app/todo-fast` | @microsoft/fast-element 3.x hydration app with components, `@event` bindings, `f-ref`, and `<f-template>` injection |
| `app/todo-webui` | WebUI Framework hydration app — components, `@click`, `w-ref`, compiled templates |
| `app/contact-book-manager` | Full CRUD contact manager with WebUI Framework + router + Node API |
| `app/component-assets` | No-router WebUI Framework app that lazy-loads a static component asset on demand |
| `app/lazy-ui` | Native popover and dialog with inline lazy bodies, build-time template packs, bundler-split region scripts, scoped `$prefetch`, failure handling, and cancellation |
| `app/i18n` | Immutable build-time message markers (`{{@key}}`) in English and Spanish with SSR, live numeric plurals, reordered arguments, quoted vs. scoped values, and per-scope client packs |
| `app/commerce` | WebUI Framework hydration app with a Rust backend for commerce demo app, dozens of controls |
| `app/routes` | Nested declarative routing demo showing 4-level deep routes, full server side and client handoff |
| `app/service-worker` | Static/CDN service worker app using `webui_wasm_handler` to stream WASM-rendered chunks from public API state |
| `app/streaming` | Progressive hydration demo with runtime-discovered component boundaries, descriptor-driven backend pacing, and a bounded browser stream |
| `app/streaming-out-of-order` | Hybrid Declarative Partial Updates (DPU) out-of-order streaming demo with pure-ESM `startStreaming()`, zero-JS pure-HTML streaming on Chrome/Edge 150+, automatic Firefox/Safari fallback, and a 48-slot cross-browser proof benchmark |
| `integration/node` | Node.js integration via native addon |
| `integration/node-addon-bench` | Node/V8/N-API runtime benchmark for the native addon |
| `integration/lazy-ui-bench` | Reproducible eager/lazy startup, prefetch-trigger, interaction, payload, retained-heap, and portal-shaped comparison with component assets |
| `integration/rust` | Rust integration via `webui-handler` |
| `integration/tauri` | Rust-only Tauri snapshot viewer for pre-built WebUI apps |

## Quick Start

Run any app with the `dev` xtask. It builds + serves the app and watches for changes:

```bash
# From the repository root:
pnpm install

# Run any app — replace <name> with a directory under examples/app/
cargo xtask dev <name>

# Examples
cargo xtask dev hello-world
cargo xtask dev calculator
cargo xtask dev contact-book-manager
cargo xtask dev component-assets
cargo xtask dev lazy-ui
cargo xtask dev i18n
cargo xtask dev todo-webui
```

Each app's `package.json` also exposes `pnpm start`, which delegates to the same xtask.

## Client builds

The shared `build-client.mjs` helper bundles with esbuild and enables WebUI
projection. Production builds use Terser without property mangling, disable
development diagnostics by default, and generate the projection manifest from
the final optimized bytes. Source maps, exports, and custom output paths are
preserved. Watch builds keep esbuild's development output and diagnostics.

Pass `minify: false` to retain readable production JavaScript, or override
`define.__WEBUI_DEV__` explicitly when diagnostics are needed. Neither option
changes the availability of framework APIs such as `$whenRendered()`.

The returned metafile's `outputs[path].bytes` is the final emitted size.
For each Terser-processed JavaScript output, `outputs[path].webui` records:

| Field | Meaning |
|---|---|
| `inputBytesInOutput: "before-minification"` | `inputs[*].bytesInOutput` contains esbuild's attribution before Terser, not final per-input sizes. |
| `bytesBeforeMinification` | The output's total byte count before Terser. |

Input membership, imports, and exports remain available for dependency analysis.
Use emitted bytes for production size budgets; do not sum input attribution as
a final bundle size. CSS, source maps, watch builds, and `minify: false` do not
carry the JavaScript minification marker.

## More Details

See integration-specific READMEs:

- [integration/node/README.md](integration/node/README.md)
- [integration/node-addon-bench/README.md](integration/node-addon-bench/README.md)
- [integration/rust/README.md](integration/rust/README.md)
- [integration/tauri/README.md](integration/tauri/README.md)
- [app/service-worker/README.md](app/service-worker/README.md)
