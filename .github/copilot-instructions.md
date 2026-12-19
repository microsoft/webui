# WebUI - Copilot Instructions

You are working on **WebUI**, a high-performance server-side rendering framework written in Rust that operates without JavaScript runtimes. It separates static and dynamic content at build time into a binary protocol that enables fast rendering in any host language.

Read and internalize these instructions at the start of every session. They are non-negotiable.

---

## Context you must load first

Before suggesting or applying **any** change, read these files - they are the ground truth:

1. **`DESIGN.md`** - The living high-level architecture for reimplementing WebUI in another technology. Treat its architectural boundaries and invariants as mandatory; use protobuf, source, tests, internal `specs/`, and public docs for exact schemas, APIs, and behavior.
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

Before opening **any** PR — especially `perf:` changes and core framework, runtime, or codegen diffs — review the full diff from `merge-base` in a fresh adversarial pass against `skills/code-review/SKILL.md` and `skills/perf/SKILL.md`. Explicitly verify cache eviction, buffer/slab retention, JS/UTF-8 edge-value parity, iterative traversal cycle termination, and server-vs-client reachability invariants, and fix all genuine findings *before* opening the PR (see `skills/pr/SKILL.md`).

---

## Performance is the top priority

Every decision - API design, data structure choice, algorithm, error path - must be evaluated through a performance lens first. WebUI's value proposition is speed; nothing else matters if it is slow.

### Hard constraints

| Rule | Rationale |
|------|-----------|
| **No recursion** in core algorithms | Use iterative loops with an explicit stack. Guard every stack/queue traversal over template, component, attribute, or route graphs with a `visited` set (or skip non-recursive edges) so cyclic/self-referential inputs always terminate. |
| **No regular expressions** in core logic | Deterministic scanners are faster and more predictable. |
| **Minimal runtime computation** | Move work to build time (the `webui build` CLI step) whenever possible. |
| **Protobuf binary serialization** via `prost` | Zero-copy decoding; JSON is for `webui inspect` debugging only. |
| **Buffer consolidation** | Reuse buffers, pre-allocate, avoid unnecessary allocations. |
| **Server vs. client reachability** | Never prune server-rendered state roots using a client template-inventory reachability set; server-only route-content fragments and template-less route components still read state during SSR and streaming. |

### Allocation discipline

- `Vec::with_capacity` / `String::with_capacity` when size is known or estimable.
- `push_str` / `write!` into existing buffers - never `format!` in hot paths.
- No unnecessary `.clone()` - pass `&str`, `&[T]`, or slices. Use `Cow<'_, str>` when a value is sometimes borrowed, sometimes owned.
- Prefer explicit state machines and stack-based traversal over recursive AST walking.
- Never clone large state trees for read-only lookups - use resolver closures or borrowed references.
- Never clone a `HashMap` to save/restore scope - save/restore only the overwritten key.
- Never call `.to_string()` on a `Cow` - write it directly to avoid defeating zero-copy.
- Iterate `split()` directly - never `collect::<Vec<_>>()` when sequential access suffices.
- Bounded caches must evict old entries (LRU/FIFO), never cap-and-freeze; reusable slabs/pools must compact small returned views, decay high-water hints, and promote buffers by output size rather than flush capability.
- Fast-path JS/AOT-JS optimizations must preserve semantic parity (class/cross-realm objects, `toJSON()` and boxed primitives, and split UTF-16 surrogates across chunked UTF-8 writes) — see `skills/perf/SKILL.md` and `skills/code-review/SKILL.md`.
- For performance patterns (speed and memory), see: `skills/perf/SKILL.md`.

### Measurement

- Identify hot paths first: parsing, expression evaluation, handler rendering, protocol serialization, state lookups.
- Measure **before** changing anything: `cargo bench -p <crate>` in `--release` mode.
- After the change, re-measure and report the delta (qualitatively if exact numbers aren't available).
- The smallest safe change that improves CPU time, allocation count, or cache locality wins. Do not over-engineer.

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
- **Code review** - `skills/code-review/SKILL.md` (includes FFI safety and protobuf hygiene)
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
| Test a single crate | `cargo test -p webui-parser` (or any crate name) |
| Benchmark a crate | `cargo bench -p webui-protocol` (or any crate name) |
| Build in release mode | `cargo build --release` |
| Docs site | `cd docs && pnpm build` |

---

## FFI boundary (`webui-ffi`)

The FFI crate exposes WebUI to many host languages via a C-compatible ABI and remains a high-sensitivity surface.

- Treat all FFI changes as safety- and compatibility-critical.
- Use the FFI boundary checklist in: `skills/code-review/SKILL.md` (section 10b).

---

## Protobuf schema evolution

Schema changes cascade through protocol → handler → FFI → CLI and should optimize runtime performance first.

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

## Terminal output styling

All terminal output uses `console::style()` from the `console` crate. This is the **only** approved method for colored/styled CLI output.

- Use `console::style(text).green()` for success indicators (`✔`).
- Use `console::style(text).red().bold()` for errors (`✘`).
- Use `console::style(text).cyan().bold()` for headers and highlights (`▸`).
- Use `console::style(text).yellow()` for warnings and hints.
- Use `console::style(text).dim()` for secondary/contextual info.
- Use `console::style(text).bold()` for values (file names, counts, paths).
- **Do not** create `Style` structs or `Printer` wrappers - use `console::style()` inline.
- Semantic output helpers live as **free functions** in `webui-cli/src/utils/output.rs` (`header`, `field`, `success`, `finish`, `error`, `hint`).

---

## Developer tooling auto-installation

`cargo xtask check` automatically installs missing Rust ecosystem tools:

- **Rustup components** (`clippy`, `rustfmt`) - via `rustup component add`.
- **Rustup targets** (`wasm32-unknown-unknown`) - via `rustup target add`.
- **Cargo tools** (`cargo-deny`, `wasm-pack`) - via `cargo install`.

Use the helpers in `xtask/src/util.rs`:
- `ensure_rustup_component(name)` - for rustup components.
- `ensure_rustup_target(name)` - for compilation targets.
- `ensure_cargo_install(crate_name, binary)` - for cargo-installed tools.

System-level tools (LLVM, wasi-sdk) cannot be auto-installed; show actionable per-platform hints using `console::style()` formatting.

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
