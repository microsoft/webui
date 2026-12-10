// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { templateHasMarkup, templateHtmlMayContainLink } from '../template-content.js';
import type { TemplateMeta } from '../template-types.js';
import { hasComponentStyleWork } from './style-catalog.js';

export interface ComponentStyleRuntime {
  /**
   * Claim SSR styles and install a mounting component's closure into `target`.
   * `freshShadow` is true when the host attached that shadow root in this mount.
   */
  readonly install: (
    tag: string,
    target: Document | ShadowRoot,
    host: HTMLElement,
    freshShadow: boolean,
    meta: TemplateMeta,
  ) => Promise<void> | undefined;
  readonly prepareTemplate?: typeof import('./link-styles.js').prepareTemplateLinkStyles;
  readonly hasTemplateLinks?: typeof import('./link-styles.js').templateMayContainLinkStyles;
  readonly installTemplateLinks?: typeof import('./link-styles.js').installTemplateLinkStyles;
  readonly cancelTemplateMount?: typeof import('./link-styles.js').cancelTemplateLinkStyleMount;
  readonly observeLinkGuard?: typeof import('./link-styles.js').setLinkGuardHook;
  readonly captureBeforeRemove?: (nodes: ArrayLike<Node>) => void;
}

export let componentStyleRuntime: ComponentStyleRuntime | undefined;

declare const __WEBUI_FEATURES__: number | undefined;

const templatesWithoutLinks = new WeakSet<TemplateMeta>();

export function installComponentStyleRuntime(runtime: ComponentStyleRuntime): void {
  if (componentStyleRuntime && componentStyleRuntime !== runtime) {
    throw new Error('[WebUI] A component style runtime is already installed. Import one shared framework instance.');
  }
  componentStyleRuntime = runtime;
}

export function requireComponentStyleRuntime(
  tag: string,
  meta: TemplateMeta,
  ownerDocument: Document = globalThis.document,
): ComponentStyleRuntime | undefined {
  if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 15)) {
    if (componentStyleRuntime) return componentStyleRuntime;
    if (hasComponentStyleWork(tag, ownerDocument) || containsTemplateLinks(meta)) {
      throw new Error(
        `[WebUI] Call startRuntime() before mounting styled <${tag}>.`,
      );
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
