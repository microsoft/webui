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
  retryFailed,
  warmTemplatePack,
  watch,
} from './lazy-runtime.js';
import {
  installRenderCompletionRuntime,
  installRenderTaskRetry,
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
import type { TemplateMeta } from './template-types.js';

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
     * activation that follows retries and reports them.
     */
    $prefetch(path?: string): void;
  }
}

declare global {
  interface HTMLElementEventMap {
    /**
     * A lazy region of this element failed to load its pack or scripts.
     * Cancel the event to handle the error instead of reporting it.
     */
    lazyerror: CustomEvent<{ error: unknown }>;
  }
}

/** Element internals this runtime extends. */
interface Host extends HTMLElement {
  $toggleCond(owner: TemplateInstance, index: number, requireKnown?: boolean, cascade?: boolean): void;
  $meta?: TemplateMeta;
  $changeStructure(): void;
  $disposeInstance(root: TemplateInstance, removeNodes: boolean, retainFragments?: boolean): void;
  $destroy(): void;
  disconnectedCallback(): void;
  $mount(...args: unknown[]): void;
  $prefetch(path?: string): void;
}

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
  $toggleCond(this: Host, owner: TemplateInstance, index: number, rk?: boolean, cs?: boolean): void {
    const entry = owner.meta.c?.[index];
    if (!entry) return;
    const region = entry[1];
    const slot = owner.conds[index];
    if (typeof region !== 'string' || (slot && (slot as TemplateInstance).meta)) return toggle.call(this, owner, index, rk, cs);
    const ownerMeta = owner.fragment ?? this.$meta;
    // A closed region needs its template only once its condition holds.
    if (!evalCondition(this as unknown as TemplateElement, entry[0], owner.scope, ownerMeta?.p)) {
      return cancelActivation(this, findLazyHandle(owner, index));
    }
    const handle = getLazyHandle(owner, index, region);
    const container = (slot as Comment | undefined)?.parentNode ? ownerMeta : undefined;
    if (activate(this, handle, container?.lp?.[region], container?.lc?.[region], meta => (
      requireComponentStyleRuntime(region, meta, this.ownerDocument)
        ?.installLazy?.(region, styleTargetFor(this), this, waitLazyLinks)
    ))) return;
    toggle.call(this, owner, index, rk, cs);
    if ((owner.conds[index] as TemplateInstance | undefined)?.meta) opened(region, handle);
  },
  $mount(this: Host, ...args: unknown[]): void {
    const previous = mounting;
    const associated = joinHydratedMount(this, lastInstanceNode);
    const previousRender = associated ? renderWork?.enter(this) : undefined;
    mounting = this;
    try {
      mount.apply(this, args);
    } finally {
      mounting = previous;
      if (associated) renderWork?.leave(this, previousRender);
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
      link.removeEventListener('load', settled);
      link.removeEventListener('error', settled);
      if (event.type === 'load') return resolve();
      onError(link);
      reject(new Error(`[WebUI] Stylesheet failed to load: ${link.href}`));
    };
    link.addEventListener('load', settled, { once: true });
    link.addEventListener('error', settled, { once: true });
  }))).then(done);
}

installRenderCompletionRuntime();
installRenderTaskRetry(retryFailed);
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
