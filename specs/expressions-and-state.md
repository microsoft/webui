# Expressions, state paths, and canonical JSON contract

This reference defines the exact cross-language evaluation semantics shared by
`webui-expressions`, `webui-state`, `webui-handler`, `webui-codegen-rust`,
`webui-codegen-js`, and `@microsoft/webui-framework` (`evalCondition` /
`dotWalk`). Any clean-room rewrite on either server or browser MUST match
every rule below to prevent SSR/hydration divergence.

## Dotted path resolution and `.length`

1. Paths split on `.` (`a.b.c`). An empty path `""` resolves to missing (`None` / `undefined`).
2. Scope resolution order inside components and loops:
   - Closest enclosing `<for>` lexical item variable(s) (innermost first),
   - Active component forwarded props (an unresolved forwarded prop shadows
     outer state as explicitly absent rather than falling back to global state),
   - Request/global state root.
3. **Synthetic `.length` property:**
   - On arrays: exact element count (integer `u64`).
   - On strings: **UTF-8 byte length** (matching Rust `str::len()` and JS
     `new TextEncoder().encode(str).byteLength`, NOT JS UTF-16 code units).
     For example, `"A\u{1F642}".length === 5` (1 + 4 bytes) and lone UTF-16
     surrogates count as 3 bytes (U+FFFD) each.
   - Accessing `.length.extra` or numeric string indexing (`"abc".0`):
     - In the browser (`dotWalk`), `.length` is synthesized **only** on the
       final segment, so `"abc".length.extra` and `"abc".0` resolve to
       `undefined`.
     - **Current server divergence:** Rust's `webui-state` JSON/tape walkers
       currently return the synthetic `length` value immediately upon encountering
       the `length` segment even if trailing segments follow (so `title.length.extra`
       resolves to `title`'s UTF-8 byte length during SSR while the browser sees
       `undefined`). Authors should not traverse past `.length`.
   - When an object has an actual own property named `"length"`, normal member
     lookup takes precedence.

## Truthiness table (shared across Rust SSR and browser JS)

| JSON / JS Value | Truthy? |
|---|---|
| `null`, missing (`undefined`) | `false` |
| `false` / `true` | `false` / `true` |
| `0`, `-0.0`, `NaN` | `false` |
| Any other finite number | `true` |
| `""` (empty string) | `false` |
| Any non-empty string (including `"0"`, `"false"`) | `true` |
| `[]` (empty array) | **`false`** (differs from JS!) |
| Non-empty array | `true` |
| `{}` (empty object) | **`false`** (differs from JS!) |
| Object with >= 1 own key | `true` |

## Condition expression grammar & operator limits

- Allowed AST nodes (`ConditionExpr` in `crates/webui-protocol/src/ir.rs`, lowered to short-circuiting single-register bytecode in `WUP2` `cond_tape` — see [`specs/protocol-wire.md`](protocol-wire.md)):
  - `Identifier(path)` — literal `"true"` => `true`, `"false"` => `false`; any
    other path resolves via dotted lookup, where **missing paths evaluate to
    `false`** (not an error).
  - `Not(inner)` — logical negation `!inner`.
  - `Compound(left, op, right)` — short-circuiting `&&` (`AND`) or `||` (`OR`).
  - `Predicate(left_path, comp_op, right_operand)` — `==`, `!=`, `>`, `<`,
    `>=`, `<=`.
- **Hard limits (enforced iteratively without unbounded recursion):**
  - At most **5 logical operators** (`&&` / `||`) per expression
    (`ExpressionError::TooManyOperators(total_logical_ops)`).
  - **Mixing `&&` and `||`** in the same expression is forbidden
    (`ExpressionError::MixedOperators`).
  - **Precedence:** When an expression has both `> 5` logical operators and
    mixed `&&`/`||`, `TooManyOperators(total_logical_ops)` is checked **before**
    `MixedOperators`.
- **Malformed IR condition nodes:** Empty `ConditionExpr` (`expr: None`), missing
  `Not`/`Compound` children, `LogicalOperator::Unspecified`, and
  `ComparisonOperator::Unspecified` return `ExpressionError::Evaluation`.

## Predicate equality vs. numeric ordering coercion

> **Server vs. current browser distinction (`template-conditions.ts`):**
> The strict JSON equality and Rust `f64` ordering rules below define the
> **server-side contract** (`webui-expressions`, `webui-handler`,
> `webui-codegen-rust`, `webui-codegen-js`). The current browser runtime
> (`packages/webui-framework/src/template-conditions.ts:55-64`) evaluates
> compiled comparison ops using native JavaScript `==` / `!=` and `<`/`>`/`<=`/`>=`
> (so cross-type comparisons like `"42" == 42` or `false == 0` coerce in the
> browser, and distinct object instances compare by reference rather than deep
> structural equality, while missing predicate operands evaluate via JS
> `undefined` rather than throwing `MissingValue`). Authors should compare
> like-typed scalar operands for guaranteed server/browser parity.

- **Missing operands in predicates (server):** Unlike bare identifiers, a missing `left`
  or missing `right` path in a comparison predicate returns
  `ExpressionError::MissingValue` at the `webui-expressions` API boundary (never
  silently `false`). At the SSR render boundary, `webui-handler::evaluate_condition`
  maps `MissingValue` to `false` for the **whole condition** (including negated
  conditions).
- **Right operand classification (`PredicateOperand::classify`):**
  - Quoted `'...'` / `"..."` -> string literal.
  - `true` / `false` -> boolean literal (`"null"` is **not** a literal and is
    classified as a state path).
  - Integer / finite float token -> numeric literal (non-finite float literal
    or `PredicateOperand::Invalid` returns `ExpressionError::TypeError`).
  - Otherwise -> dotted state path.
- **Equality (`==`, `!=`):** Uses exact JSON equality (`StateRef::json_equals`):
  - No cross-type coercion (`"1" != 1`, `true != 1`, `null != false`).
  - Numeric equality compares mathematically across `i64`/`u64`/`f64` for
    **top-level** operands (`1 == 1.0`, exact 64-bit integer comparison without
    `f64` precision loss).
  - Deep equality on nested array/object entries in **interpreted and AOT Rust SSR**
    uses `strict_shallow_equals` (`crates/webui-state/src/source.rs`), which does
    **not** coerce integer vs. floating-point representations inside containers
    (`[1] != [1.0]` and `{"a":1} != {"a":1.0}`). **AOT JS SSR exception
    (`webui-codegen-js`):** JSON decoding turns both `1` and `1.0` into the same
    JavaScript `Number`, and `_eq` in `crates/webui-codegen-js/src/runtime.rs`
    compares nested scalars with `===`, so `[1] == [1.0]` evaluates to `true` in
    AOT JS SSR.
- **Ordering (`>`, `<`, `>=`, `<=`):** Converts each operand to `f64` via:
  - Number -> `f64`
  - String -> Rust `str::parse::<f64>()` directly (including Rust's accepted
    non-finite tokens `"inf"`, `"-inf"`, `"NaN"`, where IEEE-754 `NaN`
    comparisons evaluate to `false`; unparseable strings return
    `ExpressionError::TypeError`)
  - Boolean -> `true => 1.0`, `false => 0.0`
  - `null`, array, or object -> `ExpressionError::TypeError`.

## Canonical JSON, key ordering, `__proto__`, and reserved keys

- **Canonical key order:** Serialized state and `#webui-data` emit object keys
  in **UTF-8 lexicographical byte order** — NOT JavaScript's `Object.keys()`
  order (which hoists integer-index keys like `"0"`, `"2"`, `"10"` ahead of
  non-integer keys). AOT JS SSR must explicitly sort keys in UTF-8 code-unit
  order to maintain byte parity with Rust.
- **Own `"__proto__"` keys:** Preserved as ordinary own JSON keys in both
  `JsonTape`, Rust SSR, and AOT JS SSR without mutating JS prototypes.
- **64-bit integers:** Large integers outside IEEE-754 safe range (`> 2^53 - 1`)
  are preserved verbatim in JSON serialization (`JsonTape` raw slices / `u64`/`i64`).
- **Reserved `$webui` host state key:**
  - `$webui.headEnd`, `$webui.bodyStart`, `$webui.bodyEnd`: trusted host HTML
    injections (emitted before `</head>`, immediately after `<body>`, and
    before `</body>`).
  - `$webui.assetBase`: per-request asset base override (validated for safe
    URL/attribute characters).
  - Reserved `$webui` keys are stripped from client-delivered `#webui-data` and
    partial-navigation state payloads.

## Defining sources

- `crates/webui-expressions/src/lib.rs`
- `crates/webui-state/src/source.rs` & `crates/webui-state/src/tape/`
- `packages/webui-framework/src/template-conditions.ts` & `packages/webui-framework/src/element/diff.ts`
- Parity tests: `verification/rust/tests/differential_oracle.rs` (nightly), `crates/webui/tests/js_ssr_differential_parity.rs` (PR)
