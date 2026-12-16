// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { templateHasMarkup, templateHtmlMayContainLink } from '../template-content.js';
import type { TemplateMeta } from '../template-types.js';
import { fail } from '../fail.js';
import type { ComponentStyles } from './style-catalog.js';
import {
  installedStyleCaps,
  pendingCatalogStyles,
  styleCatalogBridge,
} from './style-catalog-contract.js';

declare const __WEBUI_DEV__: boolean;

export type LazyLinkWaiter = (
  links: readonly HTMLLinkElement[],
  onError: (link: HTMLLinkElement) => void,
  done: () => void,
) => Promise<void> | undefined;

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
    waitLinks: LazyLinkWaiter,
  ) => Promise<void> | undefined;
  pt?: typeof import('./link-styles.js').prepareTemplateLinkStyles;
  pr?: typeof import('./link-styles.js').prepareRegisteredLinkStyles;
  ps?: typeof import('./link-styles.js').prepareComponentStyleLinks;
  hl?: typeof import('./link-styles.js').templateMayContainLinkStyles;
  il?: typeof import('./link-styles.js').installTemplateLinkStyles;
  cm?: typeof import('./link-styles.js').cancelTemplateLinkStyleMount;
  og?: typeof import('./link-styles.js').setLinkGuardHook;
  cb?: (nodes: ArrayLike<Node>) => void;
}

export let componentStyleRuntime: ComponentStyleRuntime | undefined;
export let lazyComponentStylesRequested = false;

const templatesWithoutLinks = new WeakSet<TemplateMeta>();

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
  const has = (s: ComponentStyles | undefined): boolean => {
    const c = s?.closures?.[rootId];
    if (c) for (const id of c) if (!onlyModule || s.resources?.[id]?.kind === 'module') return true;
    return false;
  };
  if (has((doc?.defaultView ?? globalThis.window)?.__webui?.componentStyles)) return true;
  if (pendingCatalogStyles) {
    for (const e of pendingCatalogStyles) {
      if ((e[1] ?? globalThis.document) === doc && has(e[0] as ComponentStyles | undefined)) return true;
    }
  }
  return false;
}

export function requireComponentStyleRuntime(
  tag: string,
  meta: TemplateMeta,
  ownerDocument: Document = globalThis.document,
  ssrLight?: boolean,
): ComponentStyleRuntime | undefined {
  if (componentStyleRuntime && (installedStyleCaps & 2)) return componentStyleRuntime;
  if (
    containsTemplateLinks(meta) ||
    (!componentStyleRuntime && hasCatalogStyleWork(tag, ownerDocument, ssrLight))
  ) {
    if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
      const links = !!componentStyleRuntime || containsTemplateLinks(meta);
      const s = (ownerDocument?.defaultView ?? globalThis.window)?.__webui?.componentStyles;
      const k = links
        ? 'l'
        : ssrLight
          ? 'm'
          : s?.resources?.[s.closures?.[tag]?.[0] ?? '']?.kind || s?.strategy || '';
      const i = k ? 'l_sm'.indexOf(k[0]) || (meta.sd || links ? 1 : 0) : -1;
      let h = '';
      if (i >= 0) {
        const [fn, sub] = [['lightLinkStyles', 'light-link'], ['linkStyles', 'link'], ['inlineStyles', 'style'], ['moduleStyles', 'module']][i];
        h = ` (import { ${fn} } from '@microsoft/webui-framework/styles/${sub}.js')`;
      }
      fail(`Pass { styles } to startRuntime() before mounting styled <${tag}>${h}.`);
    }
    fail('Missing.');
  }
  return componentStyleRuntime;
}

/** Resolve the Document or ShadowRoot that owns a host's styles. */
export function styleTargetFor(host: HTMLElement): Document | ShadowRoot {
  const root = host.shadowRoot ?? host.getRootNode();
  return root.nodeType === 11 && 'host' in root ? root as ShadowRoot : host.ownerDocument;
}

function containsTemplateLinks(meta: TemplateMeta): boolean {
  return !templatesWithoutLinks.has(meta) &&
    (templateHasMarkup(meta, templateHtmlMayContainLink) || (templatesWithoutLinks.add(meta), false));
}
