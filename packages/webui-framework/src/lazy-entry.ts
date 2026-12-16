// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Lazy-region runtime for `<if condition="..." lazy>`.
 *
 * Loads the build-time template pack and the custom element scripts of a
 * region when it activates or when its prefetch trigger fires, and releases
 * inactive region templates at idle. Import the generated `lazy.webui.js`
 * once before `startRuntime()`. The rendering core
 * carries no lazy code: this module extends the element, so pages without
 * lazy regions pay nothing.
 */

import { installLazyResolver } from './lazy-contract.js';
import {
  activate,
  blockOwner,
  cancelActivation,
  disconnectPending,
  disposeActivations,
  disposed,
  findLazyHandle,
  getLazyHandle,
  hydrated,
  joinHydratedMount,
  opened,
  prefetchRegions,
  resolve,
  warmTemplatePack,
  watch,
  type LazyErrorDetail,
  type LazyLoadDetail,
} from './lazy-runtime.js';
import {
  installRenderCompletionRuntime,
  renderWork,
} from './render-completion.js';
import { evalCondition, TemplateElement } from './template-element.js';
import { lastInstanceNode } from './element/diff.js';
import {
  requestLazyComponentStyles,
  requireComponentStyleRuntime,
  styleTargetFor,
} from './element/style-runtime.js';
import type { TemplateInstance } from './element/types.js';
import type { TemplateBlockReference, TemplateMeta } from './template-types.js';

export type { LazyErrorDetail, LazyLoadDetail };

requestLazyComponentStyles();

declare module './template-element.js' {
  interface TemplateElement {
    /**
     * Start loading this component's lazy regions before they activate.
     *
     * Without `path`, prefetches every region whose condition is in this
     * component's template, including `demand` regions. With `path`, only
     * regions whose condition reads that state path or a path below it, so
     * `$prefetch('settings')` covers `settings.open`. Call it from the control
     * that opens a `lazy="demand"` region, for example
     * `@pointerenter="{$prefetch('settingsOpen')}"`. Failures are silent; the
     * activation that follows surfaces them and retries transient failures.
     */
    $prefetch(path?: string): void;
  }
}

declare global {
  interface HTMLElementEventMap {
    lazyerror: CustomEvent<LazyErrorDetail>;
    lazyload: CustomEvent<LazyLoadDetail>;
  }
}

/** Element internals this runtime extends. */
interface Host extends HTMLElement {
  $toggleCond(
    owner: TemplateInstance,
    index: number,
    requireKnown?: boolean,
    cascade?: boolean,
    fbBlock?: TemplateBlockReference | false,
  ): void;
  $meta?: TemplateMeta;
  $changeStructure(): void;
  $disposeInstance(root: TemplateInstance, removeNodes: boolean, retainFragments?: boolean): void;
  $destroy(): void;
  disconnectedCallback(): void;
  $mount(...args: unknown[]): void;
  $prefetch(path?: string): void;
}

declare const __WEBUI_DEV__: boolean;

const element = TemplateElement.prototype as unknown as Host;
const {
  $toggleCond: toggle,
  $disposeInstance: dispose,
  $mount: mount,
  disconnectedCallback: disconnect,
} = element;
/** The host whose template is hydrating or mounting. */
let mounting: Host | undefined;

Object.assign(element, {
  $toggleCond(
    this: Host,
    owner: TemplateInstance,
    index: number,
    rk?: boolean,
    cs?: boolean,
    fb?: TemplateBlockReference | false,
  ): void {
    const go = (b?: TemplateBlockReference | false): void => toggle.call(this, owner, index, rk, cs, b);
    const entry = owner.meta.c?.[index];
    if (!entry) return;
    const region = entry[1];
    const slot = owner.conds[index] as TemplateInstance | undefined;
    const isFb = !!slot?.meta && !slot.meta.f;
    if (fb !== undefined || typeof region !== 'string' || (slot?.meta && !isFb)) return go(fb);
    const m = owner.fragment ?? this.$meta;
    if (!evalCondition(this as unknown as TemplateElement, entry[0], owner.scope, m?.p)) {
      cancelActivation(this, findLazyHandle(owner, index));
      if (isFb) go();
      return;
    }
    const handle = getLazyHandle(owner, index, region);
    const c = isFb || (slot as Comment | undefined)?.parentNode ? m : undefined;
    if (activate(this, handle, c?.lp?.[region], c?.lc?.[region], pm => (
      requireComponentStyleRuntime(region, pm, this.ownerDocument)
        ?.lz?.(region, styleTargetFor(this), this, waitLazyLinks)
    ))) {
      if (isFb || entry[4] !== undefined) go(entry[4]);
      return;
    }
    if (isFb) go(false);
    go();
    if ((owner.conds[index] as TemplateInstance | undefined)?.meta) opened(region, handle);
  },
  $mount(this: Host, ...args: unknown[]): void {
    const prev = mounting;
    const w = joinHydratedMount(this, lastInstanceNode) ? renderWork : undefined;
    const r = w?.enter(this);
    mounting = this;
    try {
      mount.apply(this, args);
    } finally {
      mounting = prev;
      w?.leave(this, r);
    }
    watch(this);
  },
  // Conditionals and repeats report each batch of blocks they render after the
  // host mounted; a block may arm intent regions.
  $changeStructure(this: Host): void {
    watch(this);
  },
  $disposeInstance(
    this: Host,
    root: TemplateInstance,
    removeNodes: boolean,
    retainFragments?: boolean,
  ): void {
    disposeActivations(this, root);
    dispose.call(this, root, removeNodes, retainFragments);
    disposed();
  },
  disconnectedCallback(this: Host): void {
    disconnectPending(this);
    disconnect.call(this);
  },
  $prefetch(this: Host, path?: string): void {
    prefetchRegions(this.$meta, path);
  },
});

function waitLazyLinks(
  links: readonly HTMLLinkElement[],
  onError: (link: HTMLLinkElement) => void,
  done: () => void,
): Promise<void> {
  return Promise.all(links.map(link => new Promise<void>((resolve, reject) => {
    const settled: EventListener = event => {
      const ok = event.type === 'load';
      link.removeEventListener(ok ? 'error' : 'load', settled);
      if (ok) return resolve();
      onError(link);
      reject(new Error(
        typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
          ? `[WebUI] Stylesheet failed to load: ${link.href}`
          : link.href,
      ));
    };
    link.addEventListener('load', settled, { once: true });
    link.addEventListener('error', settled, { once: true });
  }))).then(done);
}

installRenderCompletionRuntime();
window.__webuiPrefetchLazy = warmTemplatePack;
installLazyResolver(resolve, (meta, instance) => {
  // A region body rendered by the server hydrates with its templates but not
  // its scripts, so they load now at activation priority.
  const region = (meta as TemplateMeta).f;
  if (region && mounting) hydrated(mounting, region, instance);
  return blockOwner(meta);
});

/**
 * @internal Compiler-to-runtime bridge for generated `lazy.webui.js` only.
 * Registration starts no loads. This is not an application loader API.
 */
export { addScripts as registerGeneratedLazyScripts } from './lazy-scripts.js';
