# WUP2 Compact Binary Protocol Wire Specification

> Authoritative wire contract for WebUI `protocol.bin` (monolithic `WUP2`) and route-split `CompactShard` (`WUSHD02`) artifacts.
> Defining implementation: `crates/webui-protocol/src/compact/`.

The [i18n contract](i18n.md) defines the separate, release-specific message
data addressed by `OP_MESSAGE`. Monolithic `WUPR002` and shard `WUSHD02` use
version 4; route-split shell `WUSHL02` uses version 6. All three use the same
string-pool and opcode columns. Rebuild older artifacts with the matching
compiler, including the shell, shard hashes and manifest. A matching logical
`build_id` does not make different wire versions interchangeable.

## Goals & Architectural Invariants

1. **Zero external runtime schema/codec dependencies** — no `prost`, no Protobuf 3 tag/length framing, no generated message wrappers.
2. **Flat contiguous runtime arena (`CompactProtocol`)** — O(1) heap allocations (~20–25 boxed slices total regardless of app size), zero per-string `String` allocations, and a hard-enforced `size_of::<CompactOp>() == 12` on both `wasm32` and 64-bit native targets.
3. **Zero runtime IR tax** — build-time authoring IR (`WebUIProtocol` in `crates/webui-protocol/src/ir.rs`) and AST expression evaluation are gated behind the `compiler-ir` Cargo feature and compiled out of `webui-wasm` (`handler` / `handler-lite`) and `webui-ffi`.
4. **Deterministic & idempotent encoding** — identical inputs produce byte-identical output, and `encode -> decode -> to_ir -> encode` is byte-idempotent.
5. **Composable with route-split sharding** — monolithic `WUP2` (`\x00WUPR002`), route-split shells (`\x00WUSHL02`), and route-split shards (`\x00WUSHD02`) share the identical `CompactBodyBlock` payload (`SEC_BODY_BLOCK = 0x02`).
6. **Fail-fast decoding & memory safety** — zero `unsafe`, zero recursion, strict bounds validation on every index and offset before execution, and immediate rejection of legacy v1/unknown bytes with an actionable `webui build` rebuild message.

## File Header (12 bytes fixed)

| Offset | Size | Field | Value |
|---:|---:|---|---|
| 0 | 8 | `magic` | `\x00WUPR002` (monolithic), `\x00WUSHL02` (shell), or `\x00WUSHD02` (shard) |
| 8 | 2 | `version` | `4u16` for monolithic (`WUPR002`) and shard (`WUSHD02`), `6u16` for shell (`WUSHL02`) (little-endian) |
| 10 | 2 | `flags` | `0u16` (little-endian; non-zero reserved flags are rejected) |

The leading `0x00` byte is illegal in Protobuf 3 field tags, guaranteeing immediate rejection in both directions when stale artifacts are mismatched against a runtime.

## Section Framing

Immediately following the 12-byte header is a sequence of sections in **strictly ascending `section_id` order** (duplicates or out-of-order section IDs are rejected):

```text
[section_id: u8][payload_len: LEB128 u32][payload: payload_len bytes]
```

Empty optional sections are omitted from the wire. Unknown section IDs are rejected.

| Section ID | Constant | Scope | Contents |
|---:|---|---|---|
| `0x01` | `SEC_HEADER` | Monolithic / Shell | `build_id`, `asset_base`, `css_strategy`, `initial_state_strategy`, `component_render_css: StrId` |
| `0x02` | `SEC_BODY_BLOCK` | Monolithic / Shell / Shard | Self-contained `CompactBodyBlock` (string pool, prop overrides, slot offsets/flags, `op_tape`, `for_loops`, `attr_ext`, `messages`, `message_args`, `cond_tape`, `plugin_blob`, `virtual_configs`) |
| `0x03` | `SEC_NAMED_ROOTS` | Monolithic / Shell | Sorted `(name: StrId, slot: FragId)` entries for externally addressable roots (entries, component tags, style closure roots, client fragments, lazy `<if>` targets) |
| `0x04` | `SEC_COMPONENTS` | Monolithic / Shell | Sorted `CompactComponent` records (`CompId` = dense array index) + flattened `hydration_keys` / `navigation_keys` `StrId` runs |
| `0x05` | `SEC_ROUTES` | Monolithic / Shell | Flat `CompactRoute` records, flattened `route_children: [u32]`, and flattened `cache_tags` / `invalidates` `StrId` runs |
| `0x06` | `SEC_BOUNDARIES` | Monolithic / Shell | `CompactBoundary` declarations (`declaration_id`, owner/fallback slots, name/key `StrId`, flags) |
| `0x07` | `SEC_TOKENS` | Monolithic / Shell | Packed `StrId` design-token list |
| `0x08` | `SEC_MODULE_PRELOADS` | Monolithic / Shell | Packed `StrId` entry modulepreload hrefs |
| `0x09` | `SEC_STYLE_CLOSURES` | Monolithic / Shell | Sorted `CompactStyleClosure` records + flattened tag `StrId` & chunk `u32` runs |
| `0x0A` | `SEC_STYLE_CHUNKS` | Monolithic / Shell | `CompactStyleChunk` records + flattened member tag `StrId` runs |
| `0x0B` | `SEC_CLIENT_FRAGS` | Monolithic / Shell | Sorted `CompactClientFragment` records + flattened dependency & deduplicated `state_keys` `StrId` runs |
| `0x0C` | `SEC_HYDRATION_READS` | Monolithic / Shell | Flattened `CompactHydrationReads` arena (`plans`, `roots`, `nodes`, `paths`, `repeats`, `scopes`, `fields`) |
| `0x0D` | `SEC_ASSET_STYLE_PRELOADS` | Monolithic / Shell | `CompactAssetStylePreload` records + flattened href `StrId` runs |
| `0x10` | `SEC_SHARD_HEADER` | Shard (`WUSHD02`) | `build_id`, `shard_id`, `name`, `depends_on: [u32]`, `global_slots: [u32]` |
| `0x11` | `SEC_SHELL_META` | Shell (`WUSHL02` v6) | `shell_flags`, `entry_slot: FragId` (must exist in `SEC_NAMED_ROOTS`), dense `shards` descriptors (implicit 1-based `shard_id`), columnar global `directory` (`owner_shard` varints, `flags` `u8` bytes, `fragment_count` varints, `edge_count` varints, and delta-packed edge runs emitted in directory-slot order where `prev_pos` resets to `0` at the start of each slot, positions are non-decreasing (`pos >= prev_pos`), and each edge encodes `[((pos - prev_pos) << 3) | (kind - 1)]` with `delta < 2^29` + optional `operand` omitted for `Outlet`; non-empty named root IDs come from `SEC_NAMED_ROOTS` and must occupy dense global slots `0..named_roots.len()` in sorted name order, unnamed synthetic slots `named_roots.len()..directory.len()` must have empty `fragment_id`, and `local_slot`/`shell_global_slots` are reconstructed deterministically from `owner_shard`; compared to v5, v6 omits the leading `schema_version` varint—implied by the `WUSHL02` header version—along with the `entry_id` string, explicit per-shard `shard_id`, `shell_global_slots`, per-slot `fragment_id` strings, per-slot `local_slot`, and `Outlet` operand words), `boundaries` summaries (each summary must have a unique `declaration_id` matching a unique `SEC_BOUNDARIES` record, an `owner_slot` referencing a named root in `0..named_roots.len()`, and matching `owner_slot == owner_frag`, `named_roots[owner_slot]` name `== owner_name`, and `name`), and `message_masks` (`[count: varint][mask_i: varint (u16)]...`, bit `i` = `1` iff arg `i` is `Path`, `0` for static/literal-only labels, indexed by dense global server slot) |

## `CompactBodyBlock` Layout (`SEC_BODY_BLOCK`)

1. **`StringPool` (`blob: Box<str>`, `offsets: Box<[u32]>`):**
   - Single contiguous UTF-8 byte blob validated once via `std::str::from_utf8` + O(1) `is_char_boundary` offset checks.
   - `StrId(0)` is the sole canonical representation of `""`; noncanonical zero-length numbered entries (`len == 0` for `StrId(1..=count)`) are rejected at decode.
   - `StrId(1..=K)` hold raw `!attr_skip` attribute names whose camelCase component prop name differs from the raw attribute name, paired 1:1 with `prop_name_overrides: Box<[StrId]>` so runtime `body.prop_name(id)` is a single branch + array index with zero hashing or allocation.
   - Remaining strings are frequency-tiered (`1..=127` 1-byte varints, `128..=16_383` 2-byte varints, tail) and sorted lexicographically within each tier for deterministic LZ77/brotli clustering.
   - Plain pool: `[count][blob_len][blob bytes][count full lengths]`. Empty pool: `[0][0]`. Integers are LEB128 `u32`.
   - For nonzero `count`, a zero length marker selects sparse prefix sharing: `[count][0][expanded_len][literal_len][literal bytes][count full lengths][patch_count][(index_delta, prefix_len)...]`. Full lengths are nonzero and sum to `expanded_len`, which must not exceed `4 * literal_len`. A positive delta advances a zero-based string index, initially zero. Each patch omits the first `prefix_len` bytes of that entry from the literals and copies them from the immediately preceding reconstructed entry. Indices strictly increase and stay below `count`; the nonzero prefix must fit both entries. At least one patch is required. Consume all literals exactly and validate the reconstructed UTF-8 blob and every string boundary; a byte prefix may end inside a code point.
   - The deterministic writer considers pools with at least 256 strings, takes adjacent longest common byte prefixes of at least 16 bytes, and uses sharing only if they save more than 10% of blob bytes before patch overhead and respect the expansion bound. Otherwise it writes the plain pool.
2. **Dense `FragId` slots & 12-byte `CompactOp` arena:**
   - Named roots occupy the lowest dense `FragId(0..named_count)`; all internal synthetic IDs (`if-*`, `for-*`, `attr-*`, route content, boundary fallbacks) are omitted from the wire and string pool.
   - `slot_flags` precomputes `SLOT_FLAG_CONTAINS_BOUNDARY`, `SLOT_FLAG_HAS_ROUTES`, `SLOT_FLAG_HAS_ROOT_VIRTUAL_FOR`, and (for malformed/test dangling targets only) `SLOT_FLAG_MISSING`.
   - After slot counts and flags, `op_tape` is `[one opcode byte per op][operand_byte_len: varint][operands in op order]`. The sum of the slot op counts frames the first column. The second column must be consumed exactly. Operands are LEB128 `u32` unless stated otherwise.
   - Opcodes `0x40..=0x7f` encode a raw string ID as `(opcode & 0x3f) << 8 | low_byte` with a single `u8` operand. The writer uses `OP_RAW` (`0x01`) with a varint for IDs above 16,383. Opcodes `0x80..=0xff` encode attributes: bits 0-3 are the attribute flags, bits 4-6 select value, template and condition operands respectively after the required name. The former `0x0c` tag is invalid.
   - `OP_MESSAGE` (`0x13`) has operands `[slot: varint][key: StrId][args_len: varint]` followed by `args_len` triples `[kind: u8 (0=Path, 1=Text, 2=Number)][name: StrId][value: StrId]`, reconstructing the flat `messages` and `message_args` side tables on decode with zero extra wire bytes when no messages are present. Non-empty `key`, `args_len <= MAX_MESSAGE_ARGS` (16), valid `kind`, in-bounds `StrId`s, and non-empty `name` for multi-argument calls are enforced during decode.
3. **Single-Register Short-Circuit Condition Bytecode (`cond_tape`):**
   - Flat byte stream evaluated iteratively with a single `bool` accumulator (`acc`), zero heap allocations, and exact JS/WebUI short-circuit semantics (`COND_OP_AND_SKIP(skip)` / `COND_OP_OR_SKIP(skip)` jump forward over RHS when `acc` already determines the result).
   - Invalid authoring conditions (`> 5` logical operators or mixed `&&`/`||`) carry a leading `COND_OP_ERR_TOO_MANY(n)` or `COND_OP_ERR_MIXED` opcode so runtime evaluation fails in O(1) while `to_ir()` reconstructs the original AST losslessly.

## Schema Evolution & Reserved Ranges

`WUP2` is a closed, fail-fast wire contract owned jointly by `webui build` and the runtime handler:

- **Unknown sections are rejected** (`UnknownSection`), and **non-zero header `flags` are rejected** (`InvalidFlag`). Because the decoder never skips unknown sections, **every wire change — including adding a new section ID — is a versioned schema change** and MUST bump `PROTOCOL_V2_VERSION` (for backwards-incompatible changes within the container family) or the 8-byte `magic` (for a new container kind).
- **Section ID allocation:**
  - `0x01`–`0x0D`: monolithic/shell protocol sections (`SEC_HEADER`..`SEC_ASSET_STYLE_PRELOADS`).
  - `0x0E`–`0x0F`: reserved for future monolithic/shell sections (bumps `PROTOCOL_V2_VERSION` when allocated).
  - `0x10`: shard header (`SEC_SHARD_HEADER`, valid only in `WUSHD02`).
  - `0x11`: shell metadata (`SEC_SHELL_META`, valid only in `WUSHL02`).
  - `0x12`–`0x1F`: reserved for future shard/shell metadata sections.
  - `0x20`–`0xFF`: unassigned / rejected.
- **Upgrade workflow:** Existing v1 Protobuf `protocol.bin` artifacts are rejected immediately on the 12-byte magic header with an actionable error instructing callers to regenerate `protocol.bin` with the matching `webui build`.

## Validation & Security Guarantees

- All LEB128 varints reject >5 bytes and non-canonical overflow bits (`byte[4] > 0x0F`).
- Every section length is checked against remaining input bytes before reading; counts never pre-allocate unbounded `Vec`s from untrusted varints.
- Every `StrId`, `FragId`, `CompId`, `CondId`, `ForLoop`, `AttrExt`, `Message`, `MessageArg`, `Route`, `Boundary`, and slice `(start, len)` span is bounds-checked during decode before returning `Ok(CompactProtocol)`.
- Unknown `StateProjectionMode` values fail-safe to `StateProjectionMode::All` (complete state) rather than silently dropping hydration state.
