# WebUI Verification & Formal Assurance Map

This directory indexes every verification layer protecting `microsoft/webui`
across Rust and TypeScript — both for hardening the live codebase and for
validating clean-room rewrites behind an implementation-agnostic Outside
Harness.

## Verification Layers at a Glance

| Layer | Tool | Location | Verifies live code directly? | CI Cadence |
|---|---|---|---|---|
| **Outside Harness (L1 Behavioral + L2 Wire)** | Playwright + static boundary guard | `packages/webui-framework/tests/conformance-manifest.ts`, `packages/webui-framework/src/fixture-conformance-boundaries.test.ts` | Yes (Chromium, Firefox, WebKit) | PR (Chromium + Firefox/WebKit smoke) & Nightly (full 3-browser) |
| **Rust Property Testing** | `proptest` | `crates/webui-{state,expressions,css,handler}/tests/proptest_*.rs` | Yes | PR (`cargo xtask test`) & Nightly (`PROPTEST_CASES=10000`) |
| **Cross-Engine & Rust↔TS Differential Oracles** | `proptest` + Node | `crates/webui/tests/differential_oracle.rs`, `crates/webui/tests/js_ssr_differential_parity.rs`, `crates/webui-codegen-rust/tests/` | Yes | PR & Nightly |
| **TypeScript Property Oracles** | `fast-check` | `packages/webui-framework/src/fastcheck-oracle.test.ts`, `packages/webui-framework/tests/fixtures/fastcheck-oracle/` | Yes | PR & Nightly |
| **Coverage-Guided Fuzzing** | `cargo-fuzz` (`libFuzzer`) | `fuzz/fuzz_targets/fuzz_*.rs`, `fuzz/corpus/`, `crates/webui/tests/fuzz_corpus_replay.rs` | Yes | PR (seed replay) & Nightly (timed fuzzing) |
| **Undefined-Behavior VM (C ABI)** | Miri (`-Zmiri-strict-provenance`) | `crates/webui-ffi/tests/ffi_test.rs` | Yes (`webui-ffi`) | PR & Nightly |
| **Exhaustive State-Machine Checking** | Stateright | `crates/webui-handler/tests/stateright_streaming_vm.rs`, `crates/webui/tests/stateright_delivery_epochs.rs` | Yes (`StreamingSession`) + delivery epoch model | PR & Nightly |
| **Bounded Formal Proofs (2^64 bit-level)** | Kani (`#[cfg(kani)]`) | `crates/webui-handler/src/html_encode.rs`, `crates/webui-state/src/tape/mod.rs` | Yes (in-module) | Nightly |
| **Unbounded Deductive Proofs** | Verus (Z3) | `verification/verus/` | Standalone reference models (isolated from workspace) | Nightly |
| **Mutation Testing** | `cargo-mutants` | Configured in `.github/workflows/nightly-verification.yml` | Yes | Nightly |
| **Non-Functional Gates (Memory, Heap, Bundle, Allocs)** | WeakRef + CDP + esbuild + counting `GlobalAlloc` | `packages/webui-framework/tests/fixtures/memory-leak/`, `packages/webui-delivery/tests/router-memory-leak.spec.ts`, `packages/webui-delivery/src/bundle-boundaries.test.ts`, `crates/webui/tests/ssr_allocation_budget.rs` | Yes | PR & Nightly |

## Quick Commands

```bash
# Full PR quality gate (fmt, clippy, deny, workspace/Node tests, wasm, examples, docs)
cargo xtask check

# Targeted Rust property, differential, Stateright & allocation suites
cargo test -p microsoft-webui-state --test proptest_tape
cargo test -p microsoft-webui-expressions --test proptest_expressions
cargo test -p microsoft-webui-css --test proptest_css
cargo test -p microsoft-webui-handler --test proptest_handler_kernels --test stateright_streaming_vm
cargo test -p microsoft-webui --test differential_oracle --test fuzz_corpus_replay --test ssr_allocation_budget --test stateright_delivery_epochs

# Strict-provenance Miri check on webui-ffi
MIRIFLAGS="-Zmiri-strict-provenance" cargo +nightly miri test -p microsoft-webui-ffi --test ffi_test

# Outside-Harness Level-1 behavioral conformance (Chromium / Firefox / WebKit)
cargo xtask e2e --level1
cargo xtask e2e --level1 --browsers=chromium,firefox,webkit

# Deep nightly tools (Linux/macOS/WSL2; automated in .github/workflows/nightly-verification.yml)
cargo +nightly fuzz run fuzz_parser_html -- -max_total_time=120
cargo kani -p microsoft-webui-handler --harness verify_word_has_escape_matches_naive_across_all_u64
verus verification/verus/src/lib.rs
cargo mutants -p microsoft-webui-expressions
```
