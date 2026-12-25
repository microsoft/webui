# WebUI Verification & Formal Assurance Map

This directory indexes every verification layer protecting `microsoft/webui`
across Rust and TypeScript — both for hardening the live codebase and for
validating clean-room rewrites behind an implementation-agnostic Outside
Harness.

## Verification Layers at a Glance

| Layer | Tool | Location | Verifies live code directly? | CI Cadence |
|---|---|---|---|---|
| **Outside Harness (L1 Behavioral + L2 Wire)** | Playwright + static boundary guard | `packages/webui-framework/tests/conformance-manifest.ts`, `packages/webui-framework/src/fixture-conformance-boundaries.test.ts` | Yes (Chromium, Firefox, WebKit) | PR (Chromium) & Nightly (full 3-browser) |
| **Rust Property Testing** | `proptest` | `verification/rust/tests/proptest_*.rs` (workspace-excluded; zero extra deps in `Cargo.lock`) | Yes | Nightly (`PROPTEST_CASES=10000`) & local |
| **Cross-Engine & Rust↔TS Differential Oracles** | `proptest` + Node | `verification/rust/tests/differential_oracle.rs`, `crates/webui/tests/js_ssr_differential_parity.rs`, `crates/webui-codegen-rust/tests/` | Yes | PR (`js_ssr_differential_parity`) & Nightly (`differential_oracle`) |
| **TypeScript Property Oracles** | `fast-check` | `packages/webui-framework/src/fastcheck-oracle.test.ts`, `packages/webui-framework/tests/fixtures/fastcheck-oracle/` | Yes | PR & Nightly |
| **Coverage-Guided Fuzzing** | `cargo-fuzz` (`libFuzzer`) | `fuzz/fuzz_targets/fuzz_*.rs`, `fuzz/corpus/`, `verification/rust/tests/fuzz_corpus_replay.rs` | Yes | Nightly (seed replay + timed fuzzing) |
| **Undefined-Behavior VM (C ABI)** | Miri (`-Zmiri-strict-provenance`) | `crates/webui-ffi/tests/ffi_test.rs` | Yes (`webui-ffi`) | Nightly |
| **Exhaustive State-Machine Checking (Rust)** | Stateright | `verification/rust/tests/stateright_streaming_vm.rs` (live `StreamingSession`), `verification/rust/tests/stateright_delivery_epochs.rs` (reference model) | Yes (`StreamingSession`) + spec model | Nightly & local |
| **Exhaustive State-Machine Checking (TypeScript)** | TLA-ts (TLC2) | `verification/tla/` (10 `.tla` + `.cfg` models) | Models `webui-delivery` & `webui-framework` async/lifecycle transitions | Nightly |
| **Unbounded Deductive Proofs (Rust)** | Verus (Z3) | `verification/verus/` | Standalone reference models (isolated from workspace) | Nightly |
| **Mutation Testing** | `cargo-mutants` | Configured in `.github/workflows/nightly-verification.yml` | Yes | Nightly |
| **Non-Functional Gates (Memory, Heap, Bundle, Allocs)** | WeakRef + CDP + esbuild + counting `GlobalAlloc` | `packages/webui-framework/tests/fixtures/memory-leak/`, `packages/webui-delivery/tests/router-memory-leak.spec.ts`, `packages/webui-delivery/src/bundle-boundaries.test.ts`, `crates/webui/tests/ssr_allocation_budget.rs` | Yes | PR & Nightly |

## Quick Commands

```bash
# Full PR quality gate (fmt, clippy, deny, workspace/Node tests, wasm, examples, docs)
cargo xtask check

# Standalone Rust property, differential, fuzz-replay & Stateright suites (zero root Cargo.lock deps)
pnpm --filter @microsoft/webui-framework build
cargo test --manifest-path verification/rust/Cargo.toml

# Workspace PR-level allocation & spec-drift guards
cargo test -p microsoft-webui --test ssr_allocation_budget --test spec_drift_guards

# Strict-provenance Miri check on webui-ffi
MIRIFLAGS="-Zmiri-strict-provenance" cargo +nightly miri test -p microsoft-webui-ffi --test ffi_test

# Outside-Harness Level-1 behavioral conformance (Chromium / Firefox / WebKit)
cargo xtask e2e --level1
cargo xtask e2e --level1 --browsers=chromium,firefox,webkit

# Deep nightly tools (automated in .github/workflows/nightly-verification.yml)
cargo +nightly fuzz run fuzz_parser_html -- -max_total_time=120
verus --crate-type=lib verification/verus/src/lib.rs
cargo mutants -p microsoft-webui-expressions
```
