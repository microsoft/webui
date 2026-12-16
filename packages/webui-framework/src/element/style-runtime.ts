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
        : 'Style runtime already installed.',
    );
  }
  componentStyleRuntime = runtime;
}

function rawHasStyleWork(
  styles: ComponentStyles | undefined,
  rootId: string,
  onlyModule: boolean,
): boolean {
  return (!onlyModule || styles?.strategy === 'module')
    && (styles?.closures?.[rootId]?.length ?? 0) > 0;
}

/** Whether one component has registered or pre-startup queued style work. */
export function hasCatalogStyleWork(
  rootId: string,
  document: Document = globalThis.document,
  onlyModule = false,
): boolean {
  if (styleCatalogBridge) return styleCatalogBridge[4](rootId, document, onlyModule);
  const bag = (document?.defaultView ?? globalThis.window)?.__webui;
  if (rawHasStyleWork(bag?.componentStyles, rootId, onlyModule)) return true;
  if (pendingCatalogStyles) {
    for (let i = 0; i < pendingCatalogStyles.length; i++) {
      const entry = pendingCatalogStyles[i];
      if (
        (entry[1] ?? globalThis.document) === document &&
        rawHasStyleWork(entry[0] as ComponentStyles | undefined, rootId, onlyModule)
      ) {
        return true;
      }
    }
  }
  return false;
}

export function requireComponentStyleRuntime(
  tag: string,
  meta: TemplateMeta,
  ownerDocument: Document = globalThis.document,
  ssrLight = false,
): ComponentStyleRuntime | undefined {
  if (componentStyleRuntime && (!meta.sd || installedStyleCaps !== 1)) return componentStyleRuntime;
  const links = containsTemplateLinks(meta);
  if (links || hasCatalogStyleWork(tag, ownerDocument, ssrLight && !componentStyleRuntime)) {
    if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
      const s = links ? 'link' : (ownerDocument?.defaultView ?? globalThis.window)?.__webui?.componentStyles?.strategy;
      const h = s === 'module' ? " (import { moduleStyles } from '@microsoft/webui-framework/styles/module.js')"
        : s === 'style' ? " (import { inlineStyles } from '@microsoft/webui-framework/styles/style.js')"
        : s === 'link' ? (meta.sd || links ? " (import { linkStyles } from '@microsoft/webui-framework/styles/link.js')" : " (import { lightLinkStyles } from '@microsoft/webui-framework/styles/light-link.js')")
        : '';
      fail(`Pass { styles } to startRuntime() before mounting styled <${tag}>${h}.`);
    }
    fail(`Missing styles for <${tag}>.`);
  }
  return componentStyleRuntime;
}

/** Resolve the Document or ShadowRoot that owns a host's styles. */
export function styleTargetFor(host: HTMLElement): Document | ShadowRoot {
  const root = host.shadowRoot ?? host.getRootNode();
  return root.nodeType === 11 && 'host' in root ? root as ShadowRoot : host.ownerDocument;
}

function containsTemplateLinks(meta: TemplateMeta): boolean {
  if (templatesWithoutLinks.has(meta)) return false;
  if (templateHasMarkup(meta, templateHtmlMayContainLink)) return true;
  templatesWithoutLinks.add(meta);
  return false;
}
