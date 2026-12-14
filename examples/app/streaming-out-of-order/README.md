# Out-of-Order Streaming Demo (Hybrid Declarative Partial Updates)

Demonstrates WebUI's Hybrid Declarative Partial Updates (DPU) out-of-order
streaming with minimal pure-ESM JavaScript budgets across all browsers.

## Routes

- `/` — **Interactive Hybrid Out-of-Order Dashboard**: uses bare
  `startStreaming()` (`@microsoft/webui-framework/streaming-runtime.js`, ~8 KB
  gzip, zero defines) + `startRuntime({ styles: lightLinkStyles })`. Flushes all
  4 `<fallback>` skeletons immediately, resolves slots in reverse order
  `[3 -> 2 -> 1 -> 0]` (including a scriptless pure-HTML slot and an `updatable`
  slot with a live `session.update()` push), and downloads **0 B** of DPU
  fallback JS on Chrome/Edge 150+ while automatically lazy-loading the ~1.4 KB
  brotli O(1)-observer fallback on Firefox/Safari.
- `/pure-html` — **Zero-JS Pure-HTML Out-of-Order Streaming**: 4 scriptless
  boundaries with `<fallback>` skeletons and a 1-line conditional
  `import('./dpu-fallback.js')`. Chrome/Edge 150+ downloads **0 bytes** of
  external JS; Firefox/Safari downloads only the ~1.4 KB brotli
  `dpu-fallback.js` leaf.
- `/bench?n=48&mode=pure|interactive&pace=streamed|burst` — **Multi-Boundary Out-of-Order
  Benchmark**: streams `48` or `120` deferred slots in reverse order to compare native
  HTML DPU (`htmlFor: true`) against JS fallback (`htmlFor: false`) in
  Playwright.

## Run

```bash
# Interactive dev mode
cargo xtask dev streaming-out-of-order

# Cross-browser E2E + Chromium vs Firefox proof tests
pnpm --filter streaming-out-of-order-example test
```
