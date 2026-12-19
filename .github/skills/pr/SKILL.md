---
name: pr
description: Guidance for branch naming, commit messages, PR titles, and PR descriptions.
---

# Pull Request Conventions

## Branch discipline

- **Never commit to `main` directly.** Create a branch: `<user>/<short-description>` (e.g. `mmansour/optimize-handler-allocs`).
- One logical change per commit. Write imperative messages: *"Add …"* not *"Added …"*.

## Mandatory pre-PR self-review

Before opening **any** PR — especially `perf:` changes and core framework, runtime, or codegen diffs — complete an adversarial self-review gate:

1. **Run the quality gate**: `cargo xtask check` must pass cleanly.
2. **Review the full diff from `merge-base`** (`git diff $(git merge-base origin/main HEAD)...HEAD`) in a fresh adversarial review pass against `skills/code-review/SKILL.md` and `skills/perf/SKILL.md`.
3. **Verify high-risk invariants explicitly**:
   - Bounded caches evict (LRU/FIFO) instead of capping and freezing.
   - Reusable buffers/slabs compact small returned views, decay high-water marks, and promote buffers by output size rather than flush capability.
   - JS/AOT-JS fast paths preserve semantic parity for class/cross-realm objects, `toJSON()` and boxed primitives, and split UTF-16 surrogate pairs across chunked UTF-8 writes.
   - Every iterative graph traversal guards against cycles and terminates on self-referential inputs.
   - Server-rendered state reachability is never pruned using a client template-inventory reachability set.
4. **Fix every genuine finding and add regression coverage** (see `skills/testing/SKILL.md`) *before* opening the PR.

## PR title format

PR titles must use a [Conventional Commits](https://www.conventionalcommits.org/) prefix:

| Prefix | When to use | Example |
|--------|-------------|---------|
| `feat:` | New feature or capability | `feat: add HTTP/2 support to hyper example` |
| `fix:` | Bug fix | `fix: render missing signals as empty` |
| `perf:` | Speed or memory improvement, measured | `perf: reduce allocations on hot paths` |
| `chore:` | Maintenance, refactoring, CI, docs, dependencies | `chore: move shared files to examples/app` |


The prefix is **lowercase**, followed by a colon and a space, then a short imperative description.

A `perf:` PR must report before/after numbers in its description - see the **perf** skill for how to measure.

## Linking PRs to issues

When a PR is meant to close a GitHub issue, include the keyword `Closes` followed by the issue number in the PR description body (not the title):

```
Closes #42
```

For multiple issues, use one per line:

```
Closes #42
Closes #43
```

> **Note:** Issue-linking keywords only work when the PR targets the repository's default branch. See [GitHub docs: linking a pull request to an issue](https://docs.github.com/en/issues/tracking-your-work-with-issues/using-issues/linking-a-pull-request-to-an-issue#linking-a-pull-request-to-an-issue-using-a-keyword) for the full reference.

## PR description style

Write for a busy human reviewer who has 30 seconds to understand the PR before reading the diff. Review all changes from the branch's merge-base before writing the summary so nothing is missed.

### Structure (above the fold — keep under ~25 lines)

1. **`## What this does`** — 2–3 plain-English sentences explaining the user- or developer-visible change and why it matters. Add a tiny 3–6 line code/HTML/CLI snippet when it clarifies behavior faster than prose.
2. **`## When it runs` / `## How to run`** — 2–4 short bullets (scope, opt-in/default behavior, or exact commands to invoke).
3. **`## Headline results (Before vs After)`** — **one** compact table (5–8 rows max) with columns `Metric | Before (origin/main) | After | Delta`. Bold the winning/key numbers.
   - Include only metrics that actually changed or matter to a reviewer (latency/throughput, post-GC JS heap, bundle size raw/gzip/brotli, `protocol.bin` size, test/guardrail coverage).
   - For test-only or zero-runtime-change PRs, **never** show a noisy Before-vs-After benchmark diff of identical production code—state `0 runtime files / 0 B bundle delta` in the impact table and label any new benchmark numbers clearly as a **Captured baseline**.

### Progressive disclosure (below the fold)

Put deep implementation details, full multi-profile bundle tables, secondary benchmark runs, and verbose test lists inside collapsed `<details>` blocks:

- `<details><summary><strong>Technical details</strong></summary>...</details>`
- `<details><summary><strong>Full before/after benchmarks</strong></summary>...</details>`
- `<details><summary><strong>Verification</strong></summary>...</details>`

### Anti-patterns to avoid

- Do not open with internal file paths, algorithm names, commit SHAs, or raw tool flags.
- Do not repeat the same numbers in prose and multiple tables.
- Do not dump 10+ rows of `0 B` bundle profiles above the fold—summarize as `0 B across all N profiles` unless specific profiles changed.
- Do not include `Co-authored-by` trailers in the PR body—if you want to credit a co-author, add them as a reviewer instead.
