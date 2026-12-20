# DOM-Ops Hill-Climb Benchmark (`dom-ops/`)

Contributor tooling for hill-climbing `@microsoft/webui-framework` (`webui-light`)
directly against the `vanilla` DOM reference ceiling across 19 keyed list,
deep-tree, small-list, and concurrent-interruption workloads plus CDP 3× forced
GC V8 heap metrics.

## Local Workspace Wiring

- **Framework source**: `webui-light` bundles directly against
  `packages/webui-framework/src/*.ts` via `tsconfig.test.json`, so edits to
  `packages/webui-framework/src/` are reflected immediately on the next run.
- **Compiler & SSR**: Protocol compilation and initial HTML rendering use the
  local workspace `@microsoft/webui` package (`packages/webui/dist/`) and the
  newest local Cargo native addons in `target/{release,debug}/` and
  `target/node-build/{release,debug}/`. Build them once after Rust edits:

```bash
cargo xtask build-node-addons --release
pnpm --filter @microsoft/webui build
```

## Quick Start

```bash
# Fast JS-only hill-climb loop (all 19 cases + DOM parity in a few seconds)
cargo xtask bench dom-ops -- --fast

# 1-round smoke run including full paint + CDP 3x-GC heap
cargo xtask bench dom-ops -- --quick

# Standard 3-round interleaved fresh-browser benchmark
cargo xtask bench dom-ops

# Focus on specific hill-climb targets while iterating
cargo xtask bench dom-ops -- --js-only --reuse-browser --cases create10k,update1RowOf10k,updateAll10k,clear10k --rounds 3

# Fast hill-climb loop: save and compare with matching --fast flags
cargo xtask bench dom-ops --save-baseline before-fast -- --fast
# ... make optimization edits ...
cargo xtask bench dom-ops --baseline before-fast -- --fast

# Final confirmation: save and compare with matching full 3-round runs
cargo xtask bench dom-ops --save-baseline before
# ... make optimization edits ...
cargo xtask bench dom-ops --baseline before

# Force rebuilding local Rust addons + @microsoft/webui after Rust edits
cargo xtask bench dom-ops -- --rebuild --fast
```

Direct pnpm equivalents (`pnpm --filter @microsoft/webui-framework bench:dom-ops:fast`,
`bench:dom-ops:quick`, `bench:dom-ops`) remain available when iterating without Cargo.

## Operations Covered (19 Timing Cases + CDP Heap)

| Category | Cases |
|---|---|
| **10,000-row keyed list** | `create10k`, `update1RowOf10k`, `updateAll10k`, `updateParent10k`, `clear10k` |
| **1,000-row keyed list** | `clear1k`, `swap1k`, `replace1k`, `append1k`, `prepend1k`, `removeOne1k`, `update10th1k`, `select1k` |
| **Deep component tree** | `deep200` (update leaf state inside a verified 200-level deep tree) |
| **Small lists** | `small2`, `small4`, `small8`, `small16` |
| **Concurrent / interrupted** | `interrupted8Times` (open a 2,000-row rich card view while interrupted 8× by urgent input updates) |
| **V8 JS Heap (3× CDP GC)** | `heapBaselineMB`, `heapAfterUpdate10kMB`, `heapUpdate10kDeltaMB`, `heapAfterClear10kMB`, `heapClear10kDeltaMB` |

## Reading the Report

- **`webui / vanilla`**: Overhead ratio (`webui-light / vanilla`). `1.00x` is
  Vanilla parity; lower is closer to (or faster than) Vanilla.
- **Top Hill-Climb Targets**: Ranks the largest `webui-light / vanilla` `jsMs`
  overhead ratios so the highest-leverage runtime gaps stand out immediately.
- **Baseline Comparison (`--compare` / `--baseline`)**: Shows per-operation
  `jsMs` and `paintMs` deltas, `webui / vanilla` gap shifts (`base -> cur`),
  heap delta changes, and production bundle size deltas.

## Tests

```bash
# Fast unit tests (CLI parsing, report aggregation, baseline comparison, COOP/COEP server)
pnpm --filter @microsoft/webui-framework test:unit

# Full dom-ops suite including Chromium end-to-end DOM parity & postconditions
pnpm --filter @microsoft/webui-framework test:dom-ops
```
