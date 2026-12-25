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
| `src/html_encode_swar.rs` | `crates/webui-handler/src/html_encode.rs` | 256-entry `ESCAPE_LUT` initialization equivalence, 8-byte unrolled OR-reduction fast-skip equivalence, chunk+tail loop termination, and exact first-escape index for all slice lengths `N >= 0`. |
| `src/expressions_stack.rs` | `crates/webui-expressions/src/lib.rs` | Stack-based logical operator counter termination, `<= 5` operator cap, and strict mixed `AND`/`OR` rejection. |
| `src/json_tape_bounds.rs` | `crates/webui-state/src/tape/mod.rs` | `(raw_end, non_compact)` and `(key_len, escaped)` bit-packing bijections (`NODE_RAW_END_MASK` / `KEY_ESCAPED_FLAG`), plus numeric slice-bound range checks (`s <= e <= input_len`). |
| `src/streaming_transitions.rs` | `packages/webui-framework/src/streaming-coordinator.ts` & `crates/webui-handler/src/streaming/session.rs` | Browser-shaped 16×`u32` bitset (`BoundaryInstanceId < 512`) bounds, duplicate rejection, and frame preservation, plus monotonic sequence numbering across modeled boundary commits and the single terminal record (note: the Rust server VM uses `[u64; 8]` and also sequences update/span-completion records). |

## Running Locally

```bash
verus --crate-type=lib verification/verus/src/lib.rs
```

In CI, this runs automatically in `.github/workflows/nightly-verification.yml`.
