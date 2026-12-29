# Verification, Outside Harness, and Formal Assurance Contract

This reference defines WebUI's verification architecture across Rust and
TypeScript so ongoing feature development preserves correctness, memory safety,
low client heap overhead, and clean-room rewrite readiness.

## Two-Level Outside Harness

External behavioral conformance is split into two machine-enforced levels
(`packages/webui-framework/tests/conformance-manifest.ts`, enforced by
`packages/webui-framework/src/fixture-conformance-boundaries.test.ts`):

- **Level 1 (`--level1`, Behavioral Conformance):** Exercises only public
  `@microsoft/webui` / `@microsoft/webui-framework` / `@microsoft/webui-delivery`
  APIs, HTML, DOM, CSS, ARIA, focus/selection, events, and network behavior.
  Level-1 fixture files MUST contain **zero relative `../src/` or `../dist/`
  imports** and **zero wire assertions** (`window.__webui`, `#webui-data`,
  `data-webui-*`, `data-ws-style`, SSR comment markers, or `TemplateMeta` keys).
  Runs on Chromium (PR) and Chromium + Firefox + WebKit (nightly).
- **Level 2 (`--level2`, Wire, ABI & Runtime Conformance):** Verifies drop-in
  wire compatibility (`protocol.bin`, `#webui-data`, compiled AOT client
  modules, SSR markers, streaming 4-tuples, `webui_ffi.h` C/Go/Dart/C#/Python
  bindings), WeakRef/CDP memory-leak gates, and explicit white-box runtime hooks.

## Verification Trigger Table (Required on High-Risk Changes)

Ordinary UI/CLI glue requires standard unit/E2E tests. Changes touching any of
the six high-risk surfaces below MUST ship with the matching verification
artifact:

| Change Surface | Required Verification Artifact |
|---|---|
| **Parser, CSS, JSON tape, HTML scanner, or `WUP2` wire decoder** | `proptest` property test + `fuzz/corpus/` seed replayed in `verification/rust/tests/fuzz_corpus_replay.rs` |
| **Pure bit-level, SWAR, bitset, or bounds-packed Rust kernel** | Unbounded **Verus** Z3 proof in `verification/verus/src/` + `proptest` against a naive reference |
| **Async / concurrent / lifecycle state machine** (streaming, router, cache, lazy, virtualizer) | **Stateright** exhaustive model (Rust) or **TLA-ts / stateful `fast-check`** check (TS) covering `await`/abort/reconnect interleavings |
| **Any `unsafe` block or C FFI (`webui-ffi`)** | Strict-provenance **Miri** (`-Zmiri-strict-provenance`) clean test in `crates/webui-ffi/tests/ffi_test.rs` |
| **New directive, expression, or cross-layer SSR/hydration contract** | Pure **Level-1** Playwright fixture + case in `verification/rust/tests/differential_oracle.rs` + matching `specs/*.md` update |
| **New retained browser structure** (listeners, DOM, cache, observers) | WeakRef 0-leak scenario in `memory-leak.spec.ts` or `router-memory-leak.spec.ts` (plus CDP `JSEventListeners`/`Nodes`/`JSHeapUsedSize` bounds) |

## PR vs. Nightly CI Ownership

- **PR CI (`.github/workflows/pr.yml`, fast turnaround, zero extra Rust workspace deps):** `cargo xtask check`
  (lint, clippy, deny, workspace/Node/Go/Dart tests including `js_ssr_differential_parity`,
  `ssr_allocation_budget`, `spec_drift_guards`, core `regex` dependency ban) + Chromium E2E
  (including `fastcheck-oracle`, `fixture-conformance-boundaries`,
  `bundle-boundaries`, and WeakRef/CDP leak gates).
- **Nightly CI (`.github/workflows/nightly-verification.yml`, daily 06:00 UTC +
  `workflow_dispatch`):** standalone `verification/rust/` suite at 10,000 cases (`proptest`,
  `differential_oracle`, `fuzz_corpus_replay`, `stateright_*`), strict-provenance **Miri** on
  `webui-ffi`, timed **`cargo-fuzz`** across all 7 targets, **Verus** unbounded
  Z3 proofs (`verification/verus/src/lib.rs`), **TLA-ts** exhaustive TypeScript
  state-machine models (`verification/tla/*.tla`), **`cargo-mutants`** mutation
  audits, and full **Chromium + Firefox + WebKit** Level-1 conformance.

## Clean-Room Rewrite Go / No-Go Criteria

A subsystem is eligible for clean-room replacement only when:
1. Its observable contract is documented in `specs/*.md` (including [`specs/protocol-wire.md`](protocol-wire.md) for wire-compatible rewrites).
2. 100% of its behavioral contract passes through Level-1 (and, if drop-in, Level-2) Outside Harness suites across Chromium, Firefox, and WebKit.
3. Cross-engine differential & property oracles pass >= 10,000 randomized inputs with zero unexplained drift.
4. Fuzzing, Miri (on any `unsafe`), Stateright, and Verus proofs pass with zero crashes, UB, or invariant violations.
5. Non-functional gates (WeakRef 0-leak, CDP heap/listener ceilings, `bundle-boundaries`, and `ssr_allocation_budget` / release throughput baseline) remain within budget.

## Defining sources

- `verification/README.md` & `verification/verus/`
- `.github/workflows/nightly-verification.yml`
- `packages/webui-framework/tests/conformance-manifest.ts`
- `packages/webui-framework/src/fixture-conformance-boundaries.test.ts`
- `verification/rust/tests/` (`differential_oracle.rs`, `fuzz_corpus_replay.rs`, `proptest_*.rs`, `stateright_*.rs`)
- `crates/webui/tests/` (`ssr_allocation_budget.rs`, `spec_drift_guards.rs`)
