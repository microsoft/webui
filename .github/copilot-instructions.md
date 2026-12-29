# WebUI - Copilot Instructions

You are working on **WebUI**, a high-performance server-side rendering framework written in Rust that operates without JavaScript runtimes. It separates static and dynamic content at build time into a binary protocol that enables fast rendering in any host language.

Read and internalize these instructions at the start of every session. They are non-negotiable.

---

## Context you must load first

Before suggesting or applying **any** change, read these files - they are the ground truth:

1. **`DESIGN.md`** - The living high-level architecture for reimplementing WebUI in another technology. Treat its architectural boundaries and invariants as mandatory; use `specs/protocol-wire.md`, source, tests, internal `specs/`, and public docs for exact schemas, APIs, and behavior.
2. **`Cargo.toml`** (workspace root) - Workspace members, dependency versions, and release profile.
3. **`clippy.toml`** - Lint policy (bans `unwrap`/`expect`, caps cognitive complexity at 20, limits function arguments to 5).
4. **`deny.toml`** - Allowed licenses and advisory ignore-list.
5. The specific crate(s) under `crates/` that are relevant to the task at hand.

---

## The one rule that gates everything

Before creating **any** commit, run:

```bash
cargo xtask check
```

This executes, in order: `license-headers → fmt → clippy → deny → test → build`. Work is **not done** until this passes cleanly. If it fails, fix every reported issue before proceeding. No exceptions.

### Mandatory pre-PR adversarial self-review

Before opening **any** PR — especially `perf:` changes and core framework, runtime, or codegen diffs — review the full diff from `merge-base` in a fresh adversarial pass against `skills/code-review/SKILL.md` and `skills/perf/SKILL.md`, and fix all genuine findings *before* opening the PR (see `skills/pr/SKILL.md`).

---

## Performance is the top priority

Every decision - API design, data structure choice, algorithm, error path - must be evaluated through a performance lens first. WebUI's value proposition is speed; nothing else matters if it is slow.

### Hard constraints

| Rule | Rationale |
|------|-----------|
| **No recursion** in core algorithms | Use iterative loops with an explicit stack. Guard every stack/queue traversal over template, component, attribute, or route graphs with a `visited` set (or skip non-recursive edges) so cyclic/self-referential inputs always terminate. |
| **No regular expressions** in core logic | Deterministic scanners are faster and more predictable. |
| **Minimal runtime computation** | Move work to build time (the `webui build` CLI step) whenever possible. |
| **`WUP2` compact binary serialization** (`crates/webui-protocol/src/compact/`) | Flat arena decoding with zero runtime codec deps; JSON is for `webui inspect` debugging only. |
| **Buffer consolidation** | Reuse buffers, pre-allocate, avoid unnecessary allocations. |
| **Server vs. client reachability** | Never prune server-rendered state roots using a client template-inventory reachability set; server-only route-content fragments and template-less route components still read state during SSR and streaming. |

### Allocation & memory discipline

- **Client code optimizes memory first** — minimize shipped JS (parsed/compiled code consumes heap), size retained per-instance arrays exactly (`new Array(n)`), and keep hot JS objects monomorphic.
- **Avoid hot-path allocations in Rust** — pre-allocate buffers, write directly (`push_str`/`write!`, never `format!`), borrow via `&str`/`&[T]`/`Cow<'_, str>`, iterate `split()` directly, and never clone large state trees or scope `HashMap`s.
- **Caches, slabs, and JS/AOT-JS fast paths** — evict bounded caches (LRU/FIFO, never cap-and-freeze), compact small views off reusable slabs and decay high-water marks, promote buffers by output size, and preserve full JS/UTF-8 semantic parity.
- For the full Rust, Node/AOT-JS, and client speed/memory checklists, see `skills/perf/SKILL.md` and `skills/code-review/SKILL.md`.

### Measurement

- Identify hot paths first: parsing, expression evaluation, handler rendering, protocol serialization, state lookups.
- Measure **before** changing anything: `cargo bench -p <crate>` in `--release` mode (workspace crate names are prefixed, e.g. `microsoft-webui-protocol`).
- After the change, re-measure and report P50 latency, peak RSS / post-GC heap, and (for client changes) bundle size deltas.
- The smallest safe change that improves memory, CPU time, or cache locality wins. Do not over-engineer.

---

## Rust architecture standards

### Error handling
- Library crates (`webui-parser`, `webui-handler`, `webui-expressions`, `webui-state`, `webui-protocol`, `webui-ffi`) use **custom error enums** via `thiserror`.
- Binary crates (`webui-cli`, `xtask`) may use `anyhow`.
- **No `unwrap()` or `expect()`** in library code - `clippy.toml` enforces this.
- **Never `panic!` on recoverable input.** Bad template/CLI/state input must return `Result` - `panic = "abort"` in release would kill any FFI/WASM/Node host. Build-time authoring mistakes are returned as a structured `ParserError::Template(Box<Diagnostic>)`.
- Errors must be **actionable**: tell the caller what went wrong *and* what they can do about it (a `help:` line, plus a "did you mean …?" suggestion for typos).
- Diagnostics are **plain, color-free data** carrying a stable machine-readable `code`, source location (`--> owner:line:column`), snippet, and `help:`. **Color belongs only in `webui-cli`** (via `console::style()`); FFI/WASM/Node and the browser get the plain `Display` text. `webui-cli --format json` emits each error as a machine-readable object on stdout for tools/agents.
- **Error construction is a cold path:** mark error builders `#[cold]`/`#[inline(never)]` and keep hot fast-paths inlinable - cold error code inlined into a hot function perturbs its layout and regresses performance.
- For the full error-handling and diagnostics workflow, use the skill: `skills/diagnostics/SKILL.md`.

### Public API surface
- Expose the minimum necessary. Use `pub(crate)` for internal helpers.
- New public functions, structs, traits, and error variants must be documented with `///` doc-comments.
- Use `#[must_use]` on functions whose return value should not be silently discarded.

### Code organization
- One concern per module. When a file approaches ~400 lines, split it.
- Types are `PascalCase`, functions are `snake_case`, constants are `SCREAMING_SNAKE_CASE`.
- `cargo fmt --all` is the sole formatting authority - never override or disable it.

### License header

Every source file (`.rs`, `.ts`, `.js`, `.cs`, `.h`, `.proto`) **must** start with:

```
// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.
```

followed by a blank line before any code. `cargo xtask check` enforces this. Run `cargo xtask license-headers --fix` to add missing headers automatically.

Files excluded from the check: `.html`, `.css`, `.json`, `.yml`, `.xml`, and auto-generated files (e.g. `webui_ffi.h`).

### Dependencies
- Keep them minimal. Prefer the standard library. Before adding a crate, justify why std doesn't suffice.
- Every dependency must pass `cargo deny check` (license allowlist + security advisories).
- Prefer well-maintained crates under MIT or Apache-2.0.

### Safety
- No `unsafe` without a `// SAFETY:` comment explaining the invariant upheld.
- Prefer zero-copy borrowing over cloning. Prefer slices over owned collections when lifetime allows.
- Keep cognitive complexity under 20 per function (enforced by clippy). Refactor, don't suppress.

### Concurrency (when applicable)
- State explicit `Send + Sync` bounds.
- Prefer `tokio::sync::mpsc` channels over `Arc<Mutex<_>>`.
- Use atomics when a mutex is overkill.

---

## Tests are mandatory

Every code change ships with tests. No exceptions.

| Scenario | Requirement |
|----------|-------------|
| New public API | At least one unit test per function/method. |
| Bug fix | A regression test that **fails** without the fix. |
| Performance change | Benchmark comparison (before/after). |
| Refactor | Existing tests must continue to pass unchanged. |

- Unit tests live alongside code in `#[cfg(test)]` modules.
- Integration tests go in each crate's `tests/` directory.
- Run the **targeted** crate first (`cargo test -p <crate>`), then the full workspace (`cargo test --workspace`).
- Never remove, weaken, or `#[ignore]` an existing test unless the user explicitly asks.
- Performance, caching, serialization, and codegen changes must include adversarial parity and edge-case tests — see the matrix in `skills/testing/SKILL.md`.
- **Formal verification & Outside Harness (`specs/verification.md`):** Changes touching parsers/scanners/CSS/JSON/`WUP2` wire codecs, pure bit-level/bounds kernels, async/concurrent state machines, `unsafe`/FFI, cross-layer directives/expressions, or retained browser structures must ship with the matching verification artifact (`proptest`/fuzz seed, Verus proof, Stateright/TLA-ts/`fast-check` model, Miri test, Level-1 black-box fixture + differential parity case, or WeakRef/CDP leak gate) as defined in `specs/verification.md`.

---

## DESIGN.md is the living architecture

`DESIGN.md` describes the architecture needed to rebuild this system, not an
exhaustive reference for its current implementation.

- **Read it** before changing the architecture or an API that may cross a system boundary.
- **Update it** when responsibilities, data flow, build/runtime boundaries, cross-layer invariants, or technology choices change. Revise existing sections instead of appending implementation notes.
- **Do not add** exhaustive field tables, method signatures, error variants, marker byte layouts, bug-fix narratives, benchmarks, or dependency-specific workarounds. Put focused subsystem and cross-language behavioral contracts in `specs/`, exact layouts and local details with their defining source/tests, and supported application APIs in public docs.
- **Update the relevant `specs/` reference** when a subsystem contract changes without changing the overall architecture. Add a focused reference when a new cross-layer contract needs one; do not create a spec for a local implementation detail.
- If an architectural claim disagrees with code, reconcile both. A new API, field, or error by itself does not require a DESIGN.md change.

---

## Developer docs (`/docs`) stay current

The `docs/` directory is a VitePress site for external developers consuming WebUI.

- Any change to user-visible behavior, CLI usage, or public API **must** include a corresponding docs update in the same PR.
- For the full docs synchronization workflow, use the skill: `skills/docs-sync/SKILL.md`.

---

## Skills

- **Pull request** - `skills/pr/SKILL.md`
- **Code review** - `skills/code-review/SKILL.md` (includes FFI safety and `WUP2` protocol hygiene)
- **Error handling & diagnostics** - `skills/diagnostics/SKILL.md`
- **Quality gate** - `skills/quality-gate/SKILL.md`
- **Docs synchronization** - `skills/docs-sync/SKILL.md`
- **Performance (speed + memory)** - `skills/perf/SKILL.md`
- **WebUI app development** - `skills/webui-dev/SKILL.md`
- **Testing** - `skills/testing/SKILL.md`

---

## Commands reference

| What | Command |
|------|---------|
| **Full gate (run before every commit)** | `cargo xtask check` |
| Format | `cargo xtask fmt` |
| Lint | `cargo xtask clippy` |
| License & advisory audit | `cargo xtask deny` |
| License headers check | `cargo xtask license-headers` |
| License headers fix | `cargo xtask license-headers --fix` |
| Tests (workspace) | `cargo xtask test` |
| Build (workspace) | `cargo xtask build` |
| Test a single crate | `cargo test -p microsoft-webui-parser` (packages under `crates/webui-*` use `microsoft-webui-*`) |
| Benchmark a crate | `cargo bench -p microsoft-webui-protocol` (or `microsoft-webui`) |
| Build in release mode | `cargo build --release` |
| Docs site | `cd docs && pnpm build` |

---

## FFI boundary (`webui-ffi`)

The FFI crate exposes WebUI to many host languages via a C-compatible ABI and remains a high-sensitivity surface.

- Treat all FFI changes as safety- and compatibility-critical.
- Use the FFI boundary checklist in: `skills/code-review/SKILL.md` (section 10b).

---

## `WUP2` binary protocol evolution

Schema changes cascade through protocol (`crates/webui-protocol/src/compact/` & `specs/protocol-wire.md`) → handler → FFI → CLI and should optimize runtime performance first.

- Use the protocol evolution checklist in: `skills/code-review/SKILL.md` (section 10).

---

## Workspace dependency management

All third-party dependency versions are centralized in the root `Cargo.toml` under `[workspace.dependencies]`.

- **Never** add a dependency version directly in a crate-level `Cargo.toml`. Use `dep = { workspace = true }` instead.
- Before adding any new dependency, check if the standard library or an existing workspace dependency covers the need.
- New dependencies must pass `cargo deny check` (license allowlist + advisory audit).

---

## Release profile awareness

The workspace ships with an aggressive release profile (`Cargo.toml`):

```toml
[profile.release]
lto = "thin"          # Thin link-time optimization
codegen-units = 1     # Maximum optimization (slower compile)
panic = "abort"       # No unwinding - smaller binary, but panics terminate immediately
strip = true          # Strip debug symbols
```

- **`panic = "abort"` means panics kill the process instantly** - reinforcing why `unwrap`/`expect` are banned in library code.
- Always validate performance claims in `--release` mode. Debug builds are not representative.
- Thin LTO with a single codegen unit keeps cross-crate optimization while reducing release build time compared with full LTO. Use `cargo test` (debug) for iteration, `cargo build --release` for final validation.

---

## Shared test utilities (`webui-test-utils`)

The `webui-test-utils` crate provides common test helpers, builders, and fixtures.

- Before writing new test helpers, check if `webui-test-utils` already has what you need.
- New shared test utilities belong in `webui-test-utils`, not duplicated across crates.
- Add it as a `[dev-dependencies]` entry: `webui-test-utils = { path = "../webui-test-utils" }`.

---

## CLI styling & xtask tooling

- **Terminal output (`webui-cli`)**: Use `console::style()` inline (no `Style`/`Printer` wrappers) and reuse the free helpers in `crates/webui-cli/src/utils/output.rs`.
- **Tool auto-install (`xtask`)**: Reuse `ensure_rustup_component`, `ensure_rustup_target`, and `ensure_cargo_install` in `xtask/src/util.rs`; show actionable per-platform hints for system tools (LLVM, wasi-sdk).

---

## Acceptance checklist

Before finishing any task, confirm **all** of these:

- [ ] `cargo xtask check` passes.
- [ ] Pre-PR adversarial self-review from `merge-base` against `skills/code-review/SKILL.md` and `skills/perf/SKILL.md` is complete with all genuine findings fixed.
- [ ] Changes include or update tests.
- [ ] `DESIGN.md` is updated if the architecture changed.
- [ ] `docs/` is updated if any user-facing behavior changed.
- [ ] No new recursion or regex in core paths.
- [ ] No new `unwrap`/`expect` in library code.
- [ ] No unnecessary allocations introduced; buffers reused where possible.
- [ ] Every new source file has the license header (`// Copyright (c) Microsoft Corporation.` / `// Licensed under the MIT license.`).
- [ ] FFI changes include `# Safety` docs and never panic across the boundary.
- [ ] Proto schema changes prioritize performance and are cascade-tested.
- [ ] New dependencies use `workspace = true` and pass `cargo deny check`.
- [ ] Commit is on a feature branch, not `main`.
- [ ] Commit message is imperative with Copilot co-author trailer.
