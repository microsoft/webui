// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { templateHasMarkup, templateHtmlMayContainLink } from '../template-content.js';
import type { TemplateMeta } from '../template-types.js';
import { fail } from '../fail.js';
import { hasCatalogStyleWork } from './style-catalog-contract.js';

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
  installLazy?: (
    rootId: string,
    target: Document | ShadowRoot,
    host: HTMLElement,
    waitLinks: LazyLinkWaiter,
  ) => Promise<void> | undefined;
  prepareTemplate?: typeof import('./link-styles.js').prepareTemplateLinkStyles;
  prepareRegisteredLinks?: typeof import('./link-styles.js').prepareRegisteredLinkStyles;
  prepareStyleLinks?: typeof import('./link-styles.js').prepareComponentStyleLinks;
  hasTemplateLinks?: typeof import('./link-styles.js').templateMayContainLinkStyles;
  installTemplateLinks?: typeof import('./link-styles.js').installTemplateLinkStyles;
  cancelTemplateMount?: typeof import('./link-styles.js').cancelTemplateLinkStyleMount;
  observeLinkGuard?: typeof import('./link-styles.js').setLinkGuardHook;
  captureBeforeRemove?: (nodes: ArrayLike<Node>) => void;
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
    fail('A component style runtime is already installed. Import one shared framework instance.');
  }
  componentStyleRuntime = runtime;
}

export function requireComponentStyleRuntime(
  tag: string,
  meta: TemplateMeta,
  ownerDocument: Document = globalThis.document,
  ssrLight = false,
): ComponentStyleRuntime | undefined {
  if (componentStyleRuntime) return componentStyleRuntime;
  if (containsTemplateLinks(meta)) {
    fail(`Pass { styles } to startRuntime() before mounting styled <${tag}>.`);
  }
  if (hasCatalogStyleWork(tag, ownerDocument)) {
    // Light DOM SSR-only Link/Style pages already have their CSS in <head>,
    // so they do not require a client stylesheet runtime unless using modules.
    const strategy = (ownerDocument?.defaultView ?? globalThis.window)?.__webui?.componentStyles?.strategy;
    if (!ssrLight || strategy === 'module') {
      fail(`Pass { styles } to startRuntime() before mounting styled <${tag}>.`);
    }
  }
  return undefined;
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
