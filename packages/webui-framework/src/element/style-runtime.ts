// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { templateHasMarkup, templateHtmlMayContainLink } from '../template-content.js';
import type { TemplateMeta } from '../template-types.js';
import { fail } from '../fail.js';
import type { ComponentStyles } from './style-catalog.js';
import { pendingCatalogStyles, styleCatalogBridge } from './style-catalog-contract.js';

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

function rawHasStyleWork(
  styles: ComponentStyles | undefined,
  rootId: string,
  onlyModule: boolean,
): boolean {
  const closure = styles?.closures?.[rootId];
  return !!closure?.length && (
    !onlyModule ||
    closure.some(id => styles!.resources?.[id]?.kind === 'module')
  );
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
  if (componentStyleRuntime) return componentStyleRuntime;
  if (containsTemplateLinks(meta) || hasCatalogStyleWork(tag, ownerDocument, ssrLight)) {
    fail(`Pass { styles } to startRuntime() before mounting styled <${tag}>.`);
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
