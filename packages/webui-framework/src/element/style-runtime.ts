// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { templateHasMarkup, templateHtmlMayContainLink } from '../template-content.js';
import type { TemplateMeta } from '../template-types.js';
import { fail } from '../fail.js';
import type { ComponentStyles } from './style-catalog.js';
import {
  installedStyleCaps,
  styleBags,
  styleCatalogBridge,
} from './style-catalog-contract.js';

declare const __WEBUI_DEV__: boolean;

export interface ComponentStyleRuntime {
  /**
   * Claim SSR styles and install a mounting component's closure into `target`.
   * `freshShadow` is true when the host attached that shadow root in this mount.
   */
  install: (
    tag: string,
    target: Document | ShadowRoot,
    host: HTMLElement,
    freshShadow: boolean,
    meta: TemplateMeta,
  ) => Promise<void> | undefined;
  lz?: (
    rootId: string,
    target: Document | ShadowRoot,
    host: HTMLElement,
  ) => Promise<void> | undefined;
  pt?: typeof import('./link-styles.js').prepareTemplateLinkStyles;
  pr?: typeof import('./link-styles.js').prepareRegisteredLinkStyles;
  ps?: typeof import('./link-styles.js').prepareComponentStyleLinks;
  hl?: typeof import('./link-styles.js').templateMayContainLinkStyles;
  il?: typeof import('./link-styles.js').installAotTemplateLinkStyles;
  cm?: typeof import('./link-styles.js').cancelTemplateLinkStyleMount;
  og?: typeof import('./link-styles.js').setLinkGuardHook;
  cb?: (nodes: ArrayLike<Node>) => void;
}

export let componentStyleRuntime: ComponentStyleRuntime | undefined;
export let lazyComponentStylesRequested = false;

const templatesWithoutLinks = /* @__PURE__ */ new WeakSet<TemplateMeta>();

/** Enable lazy SSR style claiming without statically importing the stylesheet engine. */
export function requestLazyComponentStyles(): void {
  lazyComponentStylesRequested = true;
}

export function installComponentStyleRuntime(runtime: ComponentStyleRuntime): void {
  if (componentStyleRuntime && componentStyleRuntime !== runtime) {
    fail(
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? 'A component style runtime is already installed. Import one shared framework instance.'
        : 'Invalid.',
    );
  }
  componentStyleRuntime = runtime;
}

/** Whether one component has registered or pre-startup queued style work. */
export function hasCatalogStyleWork(
  rootId: string,
  doc: Document = globalThis.document,
  onlyModule?: boolean,
): boolean {
  if (styleCatalogBridge) return styleCatalogBridge[4](rootId, doc, onlyModule);
  const bags = styleBags(doc);
  for (const s of bags) {
    const c = s?.closures?.[rootId];
    if (c) for (const id of c) if (!onlyModule || bags.some(x => x?.resources?.[id]?.kind === 'module')) return true;
  }
  return false;
}

export function failMissingStyle(tag: string, kindIdx: number): never {
  if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
    let h = '';
    if (kindIdx >= 0) {
      const [fn, sub] = [
        ['lightLinkStyles', 'light-link'],
        ['linkStyles', 'link'],
        ['inlineStyles', 'style'],
        ['moduleStyles', 'module'],
      ][kindIdx];
      h = ` (import { ${fn} } from '@microsoft/webui-framework/styles/${sub}.js')`;
    }
    fail(`Pass { styles } to startRuntime() before mounting styled <${tag}>${h}.`);
  }
  fail('Missing.');
}

export function requireAotStyleRuntime(
  tag: string,
  hasLinks: boolean,
  sd: boolean,
  ownerDocument: Document = globalThis.document,
  ssrLight?: boolean,
  hasHtml?: boolean,
): ComponentStyleRuntime | undefined {
  if (hasHtml === undefined && componentStyleRuntime && (!sd || installedStyleCaps !== 1)) {
    return componentStyleRuntime;
  }
  if (hasLinks && (!componentStyleRuntime || (sd && installedStyleCaps === 1))) {
    failMissingStyle(tag, 1);
  }
  if (!componentStyleRuntime && hasCatalogStyleWork(tag, ownerDocument, ssrLight)) {
    let i = -1;
    if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
      const s = (ownerDocument?.defaultView ?? globalThis.window)?.__webui?.componentStyles;
      const k = ssrLight ? 'm' : s?.resources?.[s.closures?.[tag]?.[0] ?? '']?.kind || s?.strategy || '';
      i = k ? 'l_sm'.indexOf(k[0]) || (sd ? 1 : 0) : -1;
    }
    failMissingStyle(tag, i);
  }
  if (hasHtml !== undefined) {
    const bags = styleBags(ownerDocument);
    for (const b of bags) {
      const def = b?.strategy, ids = b?.closures?.[tag];
      if (!def || !ids) continue;
      for (const id of ids) {
        let k = styleCatalogBridge?.[5](id, ownerDocument);
        if (!k) for (const x of bags) if ((k = x?.resources?.[id]?.kind)) break;
        const i = 'l_sm'.indexOf((k || def)[0]) || (sd ? 1 : 0);
        if (i >= 0 && (i > 2 || sd || hasHtml) && !(installedStyleCaps & (1 << i))) {
          failMissingStyle(tag, i);
        }
      }
    }
  }
  return componentStyleRuntime;
}

export function requireComponentStyleRuntime(
  tag: string,
  meta: TemplateMeta,
  ownerDocument: Document = globalThis.document,
  ssrLight?: boolean,
): ComponentStyleRuntime | undefined {
  if (componentStyleRuntime && (!meta.sd || installedStyleCaps !== 1)) return componentStyleRuntime;
  const links = !templatesWithoutLinks.has(meta) &&
    (templateHasMarkup(meta, templateHtmlMayContainLink) || (templatesWithoutLinks.add(meta), false));
  return requireAotStyleRuntime(tag, links, !!meta.sd, ownerDocument, ssrLight);
}

/** Resolve the Document or ShadowRoot that owns a host's styles. */
export function styleTargetFor(host: HTMLElement): Document | ShadowRoot {
  const root = host.shadowRoot ?? host.getRootNode();
  return root.nodeType === 11 && 'host' in root ? root as ShadowRoot : host.ownerDocument;
}
