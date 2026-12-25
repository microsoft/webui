# WebUI TypeScript TLA+ Formal Verification Suite

This directory holds exhaustive TLA+ state-machine models for WebUI's browser
TypeScript runtimes (`@microsoft/webui-delivery` and
`@microsoft/webui-framework`), checked with [TLA-ts](https://tla-ts.com)
(`tla@0.0.22`, TLC2 breadth-first state-space exploration).

Each `.tla` + `.cfg` pair models async/lifecycle state transitions split across
`await`, microtask, timer, and event boundaries in the corresponding TypeScript
source files.

## Verified Models (10)

| Model | Package & Source Files | Verified Safety Invariants |
|---|---|---|
| `DeliveryInventoryEpoch` | `webui-delivery`: `inventory.ts`, `templates.ts`, `router-core.ts` | `InventorySubsetOfResident` — document-local epoch guard prevents concurrent fetches from resurrecting evicted inventory bits after `router.gc()`. |
| `DeliveryCacheAccounting` | `webui-delivery`: `cache.ts` | `BytesExactSum`, `BytesWithinMax`, `EntriesWithinMax`, `TagIndexExact` — exact byte/entry budgets and reverse `tagIndex` across `store`, `evict`, `invalidateTags`, and `clear`. |
| `FrameworkLazyShareInFlight` | `webui-framework`: `lazy-prefetch-entry.ts` | `RefsNonNegative`, `NoAbortWhileWaiting`, `RefsMatchWaiters` — ref-counted shared asset prefetch never aborts an active waiter or leaks `refs`. |
| `FrameworkLazyReleaseRevive` | `webui-framework`: `lazy-runtime.ts`, `template-cache.ts` | `InvBitImpliesResident`, `RegAndRelDisjoint` — `WeakRef` release, GC, revival, and `collectTemplates()` keep `registered`, `released`, and inventory bits consistent. |
| `FrameworkLazyHydrationLifecycle` | `webui-framework`: `lazy-hydration-coordinator.ts`, `lifecycle.ts` | `PendingNeverNegative`, `NoPrematureCompletion` — startup observation gate, time-sliced IO drain, and interaction wake events balance `hydrationStart()`/`hydrationEnd()`. |
| `FrameworkStreamingSpans` | `webui-framework`: `streaming-spans.ts`, `streaming-coordinator.ts`, `streaming-deferred.ts` | `MirrorPendingValid`, `PatchNotLeakedAfterHydrate` — parked span mirror `pendingRoots` and `patch` stay balanced across nested deferred updatable boundaries and terminal commit. |
| `FrameworkStreamingDpuPause` | `webui-framework`: `streaming-coordinator.ts`, `streaming-install.ts` | `NeverFalselyHalts` — under valid HTML wire order (`seq 0` -> `<template for>` -> `terminal` -> `DOMContentLoaded`), lazy DPU fallback pause/resume and `replay` sorting never falsely halt. |
| `FrameworkRenderScheduler` | `webui-framework`: `render-scheduler.ts` | `DirtyImpliesScheduled`, `IdleImpliesCompacted`, `NoDuplicateSlots` — microtask batching, synchronous `flushRender`, and throwing render jobs preserve queue compaction and drain remaining targets. |
| `FrameworkRenderCompletion` | `webui-framework`: `render-completion.ts` | `OpeningCountExact`, `ObservingFlagExact`, `ObserverBijection` — overlapping `$whenRendered()` completions, opening windows, shared observer sets, and disconnect teardown stay bijective. |
| `FrameworkHydrationCompletion` | `webui-framework`: `hydration-completion.ts` | `CountsExact` — `activeWaiterCount`, `deliveryCount`, `token.count`, and `lazyListenerInstalled` stay exact across tracked and fast-path waiters, delivery, disconnect, and failure. |

## Running Locally

```bash
# Install tla@0.0.22 in a temporary directory and verify all models:
npm --prefix /tmp/tla-runner install --no-save tla@0.0.22 --registry=https://registry.npmjs.org/
for spec in verification/tla/*.tla; do
  /tmp/tla-runner/node_modules/.bin/tla "$spec" -config "${spec%.tla}.cfg" -deadlock -noTE
done
```

In CI, all models run automatically in `.github/workflows/nightly-verification.yml`.
