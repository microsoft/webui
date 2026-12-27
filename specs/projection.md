# State projection contract

This is the internal contract between source and resolved-bundle evidence, the
build-only projection compiler, and the Rust WebUI build. See
[DESIGN.md](../DESIGN.md#build-time-state-projection) for why projection exists;
see the [hydration guide](../docs/build/hydration.md#build-time-state-projection)
for application usage. Projection is not a secrecy boundary.

## Default source evidence

Use the component registry's selected sibling script and analyze only compiled
components retained in the protocol. A same-named `.ts` and `.js` pair is
ambiguous. An explicit `component_modules` override is not proof of a match.
There must be one literal, top-level registration for the tag in the selected
module, resolving to a class defined there. Analyzable bases must reach
`WebUIElement` (from `@microsoft/webui-framework`) or `WebUIFormElement` (from
`@microsoft/webui-framework/form.js`, which contributes its inherited `disabled`
key). Field decorators must resolve to the canonical framework
symbols or to a proven state-neutral function. The same check applies
through inherited and factory-produced classes, including their method
decorators. Unsupported class, static, parameter, or accessor decorators,
static blocks, or potential static `define` overrides cannot prove identity.

A source-proven neutral decorator is a synchronous legacy field or instance
method decorator with simple parameters. It may return without a value,
return the original method descriptor unchanged, or record a member name
or primitive in a private module-local `WeakMap`. The map must be freshly
constructed, not exported or aliased, and used only through its native
operations. Modules containing direct `eval` cannot prove a neutral
decorator. A simple factory may directly return such a function and receive
primitive literals. Computed arguments, arbitrary side effects and unknown
bodies stay unproven. Neutral decorators never add state keys.

Follow only explicit relative `.ts` and `.js` paths during dependency lookup.
An explicit `.js` may identify `.ts` when it is the only candidate. Analysis
does not follow symlinked import paths, package imports other than the framework
entries (`@microsoft/webui-framework` and `@microsoft/webui-framework/form.js`),
wildcard export resolution, aliases, or bundler configuration. Relative
dependencies stay within app source, or the defining script's directory when
it was discovered outside app source. This assumes the external bundle uses the
same source and preserves registrations and import identities; it does not
prove which modules or chunks the browser receives.

An unproven component keeps `All` for both state surfaces and gets a build
warning. A proven empty surface is `None`. A nonempty hydration surface is
the set of proven decorator properties; navigation adds compiled template roots.
An unproven component only expands response state where the handler selects it.
No modulepreloads are derived from source evidence.

## Exact bundle proof

The adapter reports the bundler's resolved module graph, exact authored import
edges and resolved targets, final output-to-input membership after tree shaking,
and the bytes of every physical output. It must not infer membership from output
text or let the compiler resolve modules a second time. Registration discovery
and diagnostics are scoped to modules retained in final outputs while the full
graph remains available for resolving classes, bases, and decorators; a
component whose registration module is absent from all final outputs does not
appear in the manifest. The compiler identifies only proven WebUI component declarations
and exact state keys; an unproven scripted component is a build error when
manifests are selected.

The producer emits a `webui.state-projection/v1` JSON fragment
with producer and adapter identities, `root`, `analysisHash`, `buildId`,
`inputs`, `outputs`, `components`, and optional `entryClosures`. Each component
names its defining module, final output set, initial hydration keys, and
navigation keys. Navigation keys include hydration keys; WebUI adds compiled
template rendering roots when building the protocol. Both initial hydration
and partial navigation additionally include compiler-owned event reads.
Literals and the event object contribute no state. A scriptless component
needs no JavaScript analysis. When supplied, bundle proof requires exactly
one proven owner for every compiled scripted component.

Each fragment is validated independently before merging. Identical component
tags in separate fragments are an error, not a union of guessed key sets.
Physical file identity is resolved relative to each fragment's own canonical
root. Conflicting hashes for the same file are an error even if both fragments
were individually valid. The Rust build rechecks declared input and output
bytes against disk before using projection data; the handler never loads
manifests or bundle files per request.

A retained build may compile templates/CSS and publish projection-independent
generated modules before the client bundle completes. Finalization performs the
same state inference or bundle-proof validation as a one-shot build, then
computes final surfaces, any managed preloads, build identity, and protocol bytes.
Deferred fragments inherit the finalized owner's state contract while retaining
their compiled body roots. Preparation must not erase those roots through an
intermediate full-state fallback. Packs and generated module content do not
depend on projection; preparation and finalization share their original payloads.

### Template-owned narrow hydration state

The protobuf hydration read graph is separate from the JavaScript proof and
the whole-root navigation surface. One node describes one lexical name in one
compiled template section. A scope edge passes the same value into another
section; a repeat edge passes the items of its collection path and shadows the
item name. Equivalent facts are not multiplied by combinations of outer
scopes. A recursive edge participates in the same fixed point as any other
edge. The compiler bounds graph construction and rejects excessive input.
This bound covers the read graph, not the separate lexical name-set traversal
that produces template root metadata. During finalization, once authored hydration keys and parent-to-child dynamic
attribute bindings are known, the compiler prunes each component's read plan to
only its needed paths: event arguments, primed client-only native properties
(such as `:indeterminate`), conditions and transitive bodies of reactive
`<if>`/`<for>` blocks, sibling paths in mixed bindings that share a reactive
root, enclosing `<for>` scopes and keys needed by event or reactive descendants,
and free reads of descendant components reachable inside mountable blocks
(merged into the mounting parent's plan, gated behind every enclosing
`<if lazy>` edge chain so inactive lazy regions select nothing until open, and
forwarded at mount time via `ds` metadata propagated across both eager and
lazy descendant edges - narrowed during finalization to a sorted root list for
scriptless descendants and scripted descendants with proven exact projection
(`Keys`/`None`), falling back to `1` only when a reachable mountable
descendant remains in `All` mode (or for pre-projection standalone component
assets) - so static-only routes emit zero state, unrelated host/sibling keys
never collide across nested custom elements, ancestor-retained roots still
reach nested lazy descendants, and explicit callsite attributes or `:prop`
bindings take precedence). Non-selecting conflict guards (marked with
`reaches_event = false`) preserve full values across components at any depth
when another consumer reads `.length` on the same path or passes a prefix of a
selected path via `:prop`, without selecting that root on routes where no
reader selects it. Static SSR-only bindings and display-only components that
read the same root are otherwise pruned rather than duplicated into bootstrap
state.

The handler selects surviving roots where `reaches_event` is true outside
authored whole keys and unions only those pruned paths (plus any matching
non-selecting conflict guards) across reachable components. Non-reactive root
bindings, non-reactive `<if>`/`<for>` branches, and unused sibling fields stay
excluded from initial hydration. The browser tracks partial SSR bootstrap roots
and repeat scopes so unprojected siblings are skipped during hydration, guarded
same-turn reconnect, and partial repeat reconciliation, while targeted reactive
flushes keep updating when optional leaves are absent and explicit `setState`
writes clear partiality so deletions apply authoritatively. Same-turn reconnect
preserves SSR DOM; a structural remount after asynchronous microtask teardown
renders with only the state retained on the client.
Repeat arrays keep their positions; missing paths stay missing and reads of
complete values keep those values. String `.length` is the UTF-8 byte count in
both SSR and the browser. When length is the only observable read of a long
template-only string, the projected state may represent it as `{"length":N}`;
this avoids transferring, retaining, or scanning the text on click. Keep the
string if a consumer reads its value or truthiness, if lazy readers cannot be
ruled out, or if a whole-root contract takes precedence. Short strings need no
extra object. This representation is for projected state, never host input.
Inactive lazy edges contribute no initial requirement. Stream updates can
include explicitly provided event data for a newly opened lazy region.

For partial navigation, the matched resources select state even if their
templates are already in the client's inventory. Rendering and structural
bindings, including repeats, keep their existing whole-root contract, as do
authored navigation keys. Only roots introduced solely by reachable event
arguments use their selected paths. For example, `choose(shell.id)` can add
`{"shell":{"id":1}}`; if the route also renders `shell.title`, repeats over
`shell.items`, or passes `shell` itself, navigation keeps the complete `shell`.

The JSON stays in the existing `state` object. No client projection interpreter
or new build manifest schema is required. Compilers producing the read graph
must be deployed with a handler that consumes it. Native and WASM compilation
use the same parser graph.

### Shared native analysis

`webui-projection` owns semantic proof for both native and Node builds. It uses
Oxc 0.158.0 on original source. Source builds supply bounded filesystem
evidence; exact proofs use an adapter-owned resolution graph without opening
files for resolution. Neither executes application code. The Node build entry
passes the caller's evidence through N-API. Source loading and hash checks,
semantic analysis and manifest construction happen natively, independent of
the bundler or JavaScript compiler.

### External producer input

The Node `compileProjection()` and its Rust counterpart accept
`webui.projection-input/v1`. The returned absolute logical `manifestPath`
and standard manifest can be passed inline to retained-build finalization or
published to disk by the caller.

| Field | Contract |
|---|---|
| `project` | Directory containing all physical input and output files. |
| `manifestPath` | Canonical project-relative location with an existing parent directory. |
| `adapter` | `{ name, bundler }`, with `bundler` identifying the tool and version. |
| `entries` | Unique original entry module IDs. |
| `modules` | Unique `id` per record. Physical IDs use canonical `/`-separated project-relative keys with `hash` captured before transforms; keys under `node_modules/` (or `<canonical-dir>/node_modules/`) may resolve through a symlinked `node_modules` root or bounded pnpm/workspace/ancestor `node_modules` package symlinks, and multiple physical IDs that resolve to the same canonical file are rejected. NUL-prefixed virtual IDs omit `hash` and may include original UTF-8 `source`. Set `opaque` for non-script input; `syntax` optionally selects `js`, `ts`, `jsx`, or `tsx`. `packageName` may record established package identity. |
| `modules[].imports` | Exact authored `specifier`, optional `dynamic` and `external` flags (default false), and `resolved` ID for internal edges. Report `packageName` when the bundler established package identity, including for framework aliases and externals. |
| `outputs` | Unique canonical relative `path`, captured final `hash`, and `modules` (the contributing input IDs). Non-script outputs can have empty membership. |
| `entryClosures` | Optional map from emitted entry keys to ordered static JavaScript output keys to preload. |

Use `sha256:` plus 64 lowercase hex characters for physical hashes. The
producer compares original inputs and final outputs with files on disk.
The adapter must capture evidence from the same build and publish those exact
bytes; WebUI cannot reconstruct membership or verify completeness of a graph
that an external tool supplies. Finalization checks artifact hashes again and
requires exact scripted-component coverage, including when a component
definition's module was absent from all emitted outputs.

Renderer crates and standalone FFI hosts do not depend on these build crates.
The npm package ships separate build and request-time renderer addons compiled
from the same crate. `@microsoft/webui/build.js` loads only the build addon;
`@microsoft/webui` loads only the renderer. Type checking is a
separate native TSC operation, not a substitute for semantic projection proof.

### Exact state-key proof

The compiler resolves symbol identity through the adapter's import/re-export
graph, including aliases and namespaces, rather than matching names or
resolving modules from the filesystem again. It associates a class with a
literal custom-element tag only through a proven `Class.define(tag)` or
unshadowed `customElements.define(tag, Class)` call. An unrelated `.define()`
is ignored; mutable class references and dynamic tags cannot prove an exact
result. Inherited properties are followed through the symbol graph. Proven
framework `@observable` and `@attr` properties contribute their **JavaScript
property names**, not renamed HTML attribute names, to the exact key set.
Unrelated decorators are ignored, but ambiguous framework decorators,
unresolved bases, and unsupported reactive property forms fail the build
instead of emitting a guessed or partial manifest. A proven empty key set is
valid. Registration sites in tree-shaken modules are excluded while the full
graph stays available for resolving retained classes and decorators.

### Class-factory inheritance

Inheritance may contain nested calls to graph-resolved, named synchronous
function declarations, including imports, re-exports, and immutable aliases.
A supported factory either declares one named class and returns it immediately,
or directly returns a class expression. The returned class must extend one of
the function's plain identifier parameters; the corresponding positional call
argument supplies the next inheritance step. Additional configuration parameters
do not contribute state keys. Each returned class contributes only its proven
framework-decorated properties, using the factory module's import identities.
Factory parameters and class-local names must not shadow decorator targets.

This proof does not run application code or evaluate configuration values.
Inheritance traversal remains iterative, and repeated uses of one factory must
not lose the supplied base's properties. Conditional returns, extra factory-body
statements, async/generator factories, default/rest/destructured parameters,
spread or optional calls, class decorators, and static class members are not
proven. Factory, constructor, alias, and decorator references must retain their
module binding identity. Lexical parameters and declarations shadow module
names even when declared later in their scope. An unproven local binding is
rejected rather than resolved against a same-named module export.
Writes to module bindings invalidate them conservatively, including writes in
call arguments, nested closures, and destructuring. Assignments to an unrelated
shadowing local binding do not invalidate a module factory. Binding-pattern
property names and default-value reads are not writes; assignments inside those
default expressions still are. Parameter defaults and computed method names use
their evaluation scopes, not the method body's bindings. Static initialization
blocks own their `var` bindings, and erased TypeScript assertions do not hide
assignment targets.
Unproven factories retain the existing strict inheritance/coverage diagnostics;
they never produce a partial key set or switch a manifest build to full state.

## Canonical paths and hashes

- `root` is `"."` or a sequence of parent-only `..` segments relative to the
  manifest directory. Physical input, output, and module keys are relative to
  that root, use `/`, and cannot contain traversal segments (`..`).
- Physical outputs and manifest paths must canonicalize strictly within `root`.
- Physical inputs must canonicalize within `root`, except that keys under
  `node_modules/` (or `<dir>/node_modules/` where `<dir>` is canonical inside
  `root`) may resolve through a symlinked `node_modules` directory (never to
  `root` or an ancestor of `root`) or a package-level symlink targeting a
  strict descendant of that `node_modules` directory, `root`, the project's
  root `node_modules`, or an ancestor `node_modules` directory, preserving the
  exact relative subpath inside the resolved package. Multiple physical keys in
  one fragment that resolve to the same canonical file are rejected.
- Virtual module and output IDs start with a NUL in the adapter graph. Manifest
  keys encode the UTF-8 bytes *after* that NUL as `virtual:` followed by
  lowercase hex; only these keys may carry the literal hash `"virtual"`.
- Physical inputs hash their source UTF-8 bytes; physical outputs hash their
  exact emitted bytes. Hashes are `sha256:` plus 64 lowercase hex digits.
  Object keys, component output lists, and component key lists sort by raw
  UTF-8 bytes, not locale. Lists of keys and outputs are unique.
- An `entryClosures` value lists the *other* outputs transitively imported by
  one entry through static imports, in the bundler's load order (largest
  first). Dynamic imports are excluded. Unlike keys, closure values must
  **not** be sorted by the consumer. Empty closures can identify an entry
  unambiguously when fragments are merged.

## Cross-language identity

`analysisHash` hashes the normalized semantic graph, not raw JSON. Its
canonical records, in order, are `entries` (count), sorted `entry` IDs,
`modules` (count), sorted `module` records, `memberships` (count), and sorted
`membership` records. A `module` covers its ID, kind, owning package or empty
string, source hash, import count, and each sorted import's authored specifier,
resolved ID or empty string, external/internal flag, static/dynamic kind, and
owning package or empty string. A `membership` covers the output ID, member
count, and sorted contributing module IDs. Import edges sort by their
UTF-8-ordered composite key of those five edge properties, separated by NUL.

`buildId` hashes the entire declared proof. Append the following records in
order, writing each field as `<UTF-8 byte length>:<field>` after its literal
label and ending the record with LF:

```text
schema(schema-id)
producer(name, version)
adapter(name, bundler@version)
root(root)
analysis(analysisHash)
inputs(count)
input(path, hash) ... sorted by UTF-8 path bytes
outputs(count)
output(path, hash) ... sorted by UTF-8 path bytes
components(count)
component(tag, module, output-count, outputs...,
          hydration-key-count, hydration-keys...,
          navigation-key-count, navigation-keys...)
          ... sorted by UTF-8 tag bytes
entryClosures(count) ... only when nonempty
entryClosure(entry, member-count, members...) ... sorted by entry key
```

Hash the concatenated record bytes with SHA-256 and prefix the lowercase
digest with `sha256:`. This is **not** a hash of the JSON serialization.
Omitting `entryClosures` when empty also omits its hash records so earlier
fragments retain their original build IDs. The shared Unicode-bearing golden
vector is
`sha256:8319202a060626c39cce76df50197c92dee27aab29d601161183c188204d7c18`.
Do not change canonicalization without changing both producer and validator
and their shared vector.

## Defining sources

- [Semantic graph and compiler](../crates/webui-projection/src/lib.rs).
- [External input validation and proof construction](../crates/webui/src/external_projection/mod.rs).
- [Manifest schema, validator and shared golden vector](../crates/webui-protocol/src/projection_manifest.rs).
- [Native semantic conformance](../crates/webui-projection/tests/semantics.rs),
  [external esbuild proof fixture](../packages/webui/test/external-projection.test.ts), and
  [thin Node build binding](../crates/webui-node/src/build/client_build.rs).
