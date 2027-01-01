# i18n Example

Demonstrates WebUI's immutable build-time message markers (`{{@key ...}}`) in English (`en`) and Spanish (`es`):

- **SSR first**: `webui serve` prepares the two private `server.json` files once per build. Each response uses one immutable pack, independently of application state and other requests.
- **Per-scope client packs**: `build.mjs` calls `compileLocale()` from `@microsoft/webui/build.js` and emits one JSON file per scope pinned to the wording release (`dist/i18n/<release>/<locale>/<sha256-hex>.json`). There is no observable translation store.
- **Static text & inert attributes**: Headings, labels, `placeholder`, `title`, and `aria-label` use immutable wording. Only state arguments can change.
- **Live numeric plurals**: Queue summary (`=0`, `one`, `other`) and lazy retention policy update live as items or days change.
- **Reordered arguments**: Named arguments (`owner`, `count`, `author`, `version`) render in natural locale order for English and Spanish.
- **Quoted vs. scoped values**: `{{@badge.channel "Stable Track"}}` folds as a static literal, while `{{@badge.channel activeChannel}}` reacts to state changes.
- **Repeat & demand-loaded `<if lazy="demand">`**: `<for>` rows localize per-item metadata and `aria-label`; opening the release policy fetches the lazy scope's pack on demand.

## Run

```bash
cargo xtask dev i18n
```

Open `http://127.0.0.1:3015/` or `http://127.0.0.1:3015/?lang=es`.
Switching languages loads a new document. The client watcher recompiles
the release after template, catalog or data edits. Both catalogs must
validate before the watcher publishes new client modules. If a template
uses a key missing in either language, the previous modules and their
translation packs stay together. Fix the error reported in the terminal
and save the catalog to retry. Use
`pnpm --filter i18n-example build` for a standalone build.

## How requests select a release

1. `build.mjs` writes the scoped browser files first and keeps previous
   releases available for lazy loads by open tabs. It writes
   `.i18n-server/{en,es}/server.json` separately, outside the public `dist`
   directory, and publishes `.i18n-server/release.json` with the release ID
   and a SHA-256 digest of each server file.
2. The CLI starts with `--locale-pack ./.i18n-server/en/server.json` and
   `--locale-pack ./.i18n-server/es/server.json`. The English default state
   is used for the startup render check.
3. `server/api.mjs` chooses `en` or `es` from `?lang=` and returns the digest
   in `X-WebUI-Locale-Pack` alongside ordinary JSON state. It does not load or
   send translation tables. A stale digest cannot select a different release.
4. The rendered `lang` and `data-i18n-release` attributes pin the browser's
   eager and lazy scope requests to that same language and wording release.

## Test

```bash
pnpm --filter i18n-example test
```
