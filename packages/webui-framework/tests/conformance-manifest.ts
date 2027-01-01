// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Canonical Outside-Harness conformance classification for `webui-framework`
 * Playwright fixtures.
 *
 * - **Level 1 (Behavioral Conformance):** Every fixture spec NOT listed in
 *   `LEVEL2_WIRE_AND_INTERNAL_SPECS`. Must exercise only public
 *   `@microsoft/webui-framework` / `@microsoft/webui` APIs, HTML, DOM, CSS,
 *   ARIA, focus, events, and network contracts — zero private imports and zero
 *   assertions on `window.__webui`, `#webui-data`, `data-webui-*`,
 *   `data-ws-style`, or SSR comment markers. Enforced statically by
 *   `fixture-conformance-boundaries.test.ts`.
 * - **Level 2 (Wire, ABI, Memory & Internal Runtime Conformance):** Specs that
 *   verify drop-in protocol/wire compatibility (`#webui-data`, `TemplateMeta`
 *   v8, SSR markers, streaming 4-tuples, `data-ws-style`), Chromium CDP GC
 *   gates, benchmarks, or explicit white-box runtime hooks.
 */
export const LEVEL2_WIRE_AND_INTERNAL_SPECS: readonly string[] = [
  'bench/bench.spec.ts',
  'binding-index/binding-index.spec.ts',
  'client-runtime/client-runtime.spec.ts',
  'component-link-sharing/component-link-sharing.spec.ts',
  'conditional/conditional.spec.ts',
  'css-link/css-link.spec.ts',
  'css-mixed/css-mixed.spec.ts',
  'dom-default/dom-default.spec.ts',
  'dom-download-paint-bench/dom-download-paint-bench.spec.ts',
  'empty-text-slot/empty-text-slot.spec.ts',
  'fast-assets/fast-assets.spec.ts',
  'feature-split/feature-split.spec.ts',
  'for-immutable-stream/for-immutable-stream.spec.ts',
  'foreign-content/foreign-content.spec.ts',
  'html-only-ssr/html-only-ssr.spec.ts',
  'hydration-bench/hydration-bench.spec.ts',
  'inline-light-dom/inline-light-dom.spec.ts',
  'interaction-hydration/interaction-hydration.spec.ts',
  'island-delegation/island-delegation.spec.ts',
  'lazy-hydration/lazy-hydration.spec.ts',
  'lazy-light-css/lazy-light-css.spec.ts',
  'lazy-light-link/lazy-light-link.spec.ts',
  'lazy-link/lazy-link.spec.ts',
  'lazy-pages/lazy-pages.spec.ts',
  'lazy-ui/lazy-ui.spec.ts',
  'light-dom/light-dom.spec.ts',
  'light-fragments-events/light-fragments-events.spec.ts',
  'memory-leak/memory-leak.spec.ts',
  'nested-repeat/nested-repeat.spec.ts',
  'optional-template-state/optional-template-state.spec.ts',
  'pre-hydration-forms/pre-hydration-forms.spec.ts',
  'recursive-repeat/recursive-repeat.spec.ts',
  'render-completion/render-completion.spec.ts',
  'shadowroot-options/shadowroot-options.spec.ts',
  'split-repeat/split-repeat.spec.ts',
  'state-seed/state-seed.spec.ts',
  'streaming-bootstrap/streaming-bootstrap.spec.ts',
  'streaming-bootstrap/streaming-dpu.spec.ts',
  'streaming-bootstrap/streaming-light-routed-dpu.spec.ts',
  'streaming-bootstrap/streaming-static-activation.spec.ts',
  'stylesheet-preload/stylesheet-preload.spec.ts',
  'template-owner-document/template-owner-document.spec.ts',
  'trusted-types/trusted-types.spec.ts',
  'virtualization-fallback/virtualization-fallback.spec.ts',
  'virtualization/virtualization.spec.ts',
];

/**
 * Level-1 specs that depend on Chromium-only capabilities (DeclarativeCSSModules,
 * CDP `newCDPSession()`, or explicit Chromium launch) and are excluded from
 * Firefox/WebKit runs.
 */
export const CHROMIUM_ONLY_L1_SPECS: readonly string[] = [
  'css-module/css-module.spec.ts',
  'form-associated/form-associated.spec.ts',
  'i18n-component-assets/i18n-release.spec.ts',
  'mpa-navigation/mpa-navigation.spec.ts',
];
