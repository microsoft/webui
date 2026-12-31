# i18n Example

Demonstrates WebUI's immutable build-time message markers (`{{@key ...}}`) in English (`en`) and Spanish (`es`):

- **SSR first**: Initial HTML renders fully localized text on the server using the reserved `$webui.i18n` server pack (never sent to the browser).
- **Per-scope client packs**: `build.mjs` calls `compileLocale()` from `@microsoft/webui/build.js` and emits one JSON file per scope pinned to the wording release (`dist/i18n/<release>/<locale>/<sha256-hex>.json`). There is no observable translation store.
- **Static text & inert attributes**: Headings, labels, `placeholder`, `title`, and `aria-label` use immutable wording. Only state arguments can change.
- **Live numeric plurals**: Queue summary (`=0`, `one`, `other`) and lazy retention policy update live as items or days change.
- **Reordered arguments**: Named arguments (`owner`, `count`, `author`, `version`) render in natural locale order for English and Spanish.
- **Quoted vs. scoped values**: `{{@badge.channel "Stable Track"}}` folds as a static literal, while `{{@badge.channel activeChannel}}` reacts to state changes.
- **Repeat & demand-loaded `<if lazy="demand">`**: `<for>` rows localize per-item metadata and `aria-label`; opening the release policy fetches the lazy scope's pack on demand.

## Run

```bash
pnpm --filter i18n-example build
cargo xtask dev i18n
```

Open `http://127.0.0.1:3015/` or `http://127.0.0.1:3015/?lang=es`.
Switching languages loads a new document. Rebuild and restart after changing
the catalog or template contract so the server and browser use the same release.

## Test

```bash
pnpm --filter i18n-example test
```
