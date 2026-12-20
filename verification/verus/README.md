# WebUI Verus Unbounded Formal Verification Suite

This standalone directory holds Z3-backed deductive Rust proofs written with
[Verus](https://github.com/verus-lang/verus) to harden WebUI's pure, loop-heavy,
zero-`unsafe` core algorithms for **all input lengths `N >= 0`** (complementing
Miri C ABI checks, Stateright state-machine checking, `proptest`, and
`cargo-fuzz`).

It is excluded from the root Cargo workspace (`Cargo.toml` `exclude = [...]`)
so standard `cargo xtask check` and `rust-version = "1.100.0"` builds remain
completely unaffected.

## Verified Modules

| File | Target Kernel | Unbounded Properties Proven |
|---|---|---|
| `src/html_encode_swar.rs` | `crates/webui-handler/src/html_encode.rs` | `needs_escape` bitmask equivalence, chunk-loop termination, and exact first-escape index equivalence for all slice lengths `N >= 0`. |
| `src/expressions_stack.rs` | `crates/webui-expressions/src/lib.rs` | Stack-based logical operator counter termination, `<= 5` operator cap, and strict mixed `AND`/`OR` rejection. |
| `src/json_tape_bounds.rs` | `crates/webui-state/src/tape/mod.rs` | `NODE_RAW_END_MASK` / `KEY_ESCAPED_FLAG` disjoint packing bijection and zero-panic slice bounds for arbitrary tape lengths. |
| `src/streaming_transitions.rs` | `crates/webui-handler/src/streaming/session.rs` | Monotonic gapless `record_sequence`, single terminal record invariant, and `BoundaryInstanceId < 512` 16×`u32` bitset bounds & duplicate rejection. |

## Running Locally

```bash
verus --crate-type=lib verification/verus/src/lib.rs
```

In CI, this runs automatically in `.github/workflows/nightly-verification.yml`.
