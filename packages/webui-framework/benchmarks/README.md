# Framework render benchmark

Contributor tooling, not an application API.

From `packages/webui-framework`, start `node --experimental-strip-types
tests/server.ts`, then run `pnpm bench:render <baseline-ref> [comparison-ref]`
in a second terminal. Build the native addon first; set `WEBUI_ADDON_PATH` when
testing a specific build.

The benchmark bundles complete framework source snapshots with identical
production optimization and fixture HTML. Measurements rotate across snapshots
and verify nested DOM output. JSON output includes 30 samples, P50/P95,
fixture bundle sizes, and GC-collected heap usage. `retainedHeap` includes full
snapshot totals, node-type sizes, and external-string storage, including script
source. `retainedTree` and the churn `memory` series retain the VM-used-size
metric for comparison with older runs; that metric alone omits external source.

Normal-update measurements use equal microtask turns for this three-level
fixture; they are not an application completion recipe. Cached manual flushing
is a historical baseline. Heap measurements include fixture/browser state,
not just framework allocations. Run without other builds or tests and compare
multiple runs before drawing conclusions.

For a strict heap comparison, use fresh contexts and independently launched
browsers, rotate case order, settle resources and two frames before full GC, and
compare full snapshot totals rather than only live objects or VM-used size.
Nonempty stylesheets must be applied in both versions before sampling; Module
CSS also requires preserved import attributes and browser support.

Set `BENCH_BINDING=complex` to measure two complex property bindings per child
instead of the default reflected-attribute binding. Both profiles verify the
final descendant DOM; the complex profile also verifies the second property.

## Runtime ABBA micro-benchmark (`bench:runtime`)

Self-contained Chromium (`--js-flags=--expose-gc --enable-precise-memory-info`)
harness requiring no external server:

```bash
pnpm --filter @microsoft/webui-framework bench:runtime                      # current baseline
pnpm --filter @microsoft/webui-framework bench:runtime origin/main          # ABBA vs origin/main
pnpm --filter @microsoft/webui-framework bench:runtime <base> <cand> --out results.json
```

Measures median (`P50`), `P95`, `IQR`, and post-GC JS heap (CDP
`HeapProfiler.collectGarbage` + `Runtime.getHeapUsage` and `performance.memory`)
across:

- `hydrate-cond-100` / `hydrate-cond-1000`: SSR hydration of 100 and 1,000 keyed
  rows with 12 `<if>` blocks per row.
- `for-single-edit-1000`, `for-partial-filter-1000`, `for-reverse-swap-1000`,
  `for-full-replace-1000`: keyed `<for>` mutation latencies on 1,000 rows.
- `bulk-unmount-1000`: simultaneous disconnection and microtask `$destroy()`
  teardown of 1,000 custom elements.

