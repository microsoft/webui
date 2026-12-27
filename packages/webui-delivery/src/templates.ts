// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Resource & CSS registration for partial navigation.
 *
 * Publishes component styles, merges scriptless `staticHosts`, materializes
 * optional legacy declarative `<f-template>` strings, and announces newly
 * discovered static hosts so optional runtimes can load dormant hosts on demand.
 */

import type { ComponentStyleResource, ComponentStyles } from './types.js';

/** Shared event name understood by optional framework runtimes. */
const STATIC_HOSTS_REGISTERED_EVENT = 'webui:static-hosts-registered';
const READINESS_COMPLETE = (): true => true;
const IGNORE_READINESS_RESULTS = (): void => {};
type StyleInventoryReceiver = (styleInventory: string) => void;

export interface TemplateResourceResponse {
  /** Scriptless `th: 1` static host component tags emitted by AOT partials. */
  staticHosts?: string[];
  /** Optional legacy declarative HTML template strings (e.g. FAST `<f-template>`). */
  templates?: Record<string, string>;
  componentStyles?: ComponentStyles;
  styleInventory?: string;
  buildId?: string;
  css?: string[];
}

/**
 * Register component styles, static hosts, and legacy declarative templates
 * from a server partial response.
 */
export function registerTemplatesAndStyles(
  data: TemplateResourceResponse,
  _nonce: string,
  updateStyleInventory: StyleInventoryReceiver,
): Promise<void> | undefined {
  if (data.buildId !== undefined) {
    if (typeof data.buildId !== 'string' || data.buildId.length === 0) {
      throw new Error('[WebUI] Invalid resource build identity.');
    }
    const expected = window.__webui?.buildId;
    if (
      expected
      && expected !== data.buildId
      && !(
        ((expected.length === 23 && data.buildId.startsWith(expected))
          || (data.buildId.length === 23 && expected.startsWith(data.buildId)))
        && expected.startsWith('sha256:')
      )
    ) {
      throw new Error('[WebUI] Resources belong to a different document build. Reload the document.');
    }
    (window.__webui ??= {}).buildId = data.buildId;
  }
  const componentStyles = data.componentStyles
    ? validateComponentStyles(data.componentStyles)
    : undefined;
  validateLegacyTemplates(data.templates);
  const styleRegistration = componentStyles
    ? registerComponentStyleCatalog(componentStyles, 'chain' in data)
    : undefined;

  if (data.templates) {
    const tags = Object.keys(data.templates);
    for (let i = 0; i < tags.length; i++) {
      const template = data.templates[tags[i]];
      if (typeof template === 'string') {
        const container = document.createDocumentFragment();
        const temp = document.createElement('div');
        temp.innerHTML = template;
        for (const root of temp.querySelectorAll<HTMLTemplateElement>('f-template > template')) {
          const link = root.content.querySelector<HTMLLinkElement>('link[data-webui-stylesheet]');
          if (link) link.href = resolveAssetHref(link.getAttribute('href')!);
        }
        while (temp.firstChild) container.appendChild(temp.firstChild);
        document.body.appendChild(container);
      }
    }
  }

  let registeredStaticHosts: string[] | undefined;
  if (Array.isArray(data.staticHosts) && data.staticHosts.length > 0) {
    const runtime = window.__webui ??= {};
    const list = Array.isArray(runtime.staticHosts)
      ? runtime.staticHosts
      : (runtime.staticHosts = []);
    for (let i = 0; i < data.staticHosts.length; i++) {
      const tag = data.staticHosts[i];
      if (typeof tag === 'string' && tag.length > 0) {
        if (!list.includes(tag)) list.push(tag);
        (registeredStaticHosts ??= []).push(tag);
      }
    }
  }

  // The bridge already accepted this exact payload. Only fallback listeners
  // need styles included with the static-host announcement.
  const readiness = notifyStaticHostsRegistered(
    registeredStaticHosts,
    styleRegistration?.bridged ? undefined : componentStyles,
  );
  const complete = styleRegistration?.ready && readiness
    ? Promise.all([styleRegistration.ready, readiness]).then(IGNORE_READINESS_RESULTS)
    : styleRegistration?.ready ?? readiness;
  const styles = data.styleInventory;
  if (!styles) return complete;
  if (complete) return complete.then(() => updateStyleInventory(styles));
  updateStyleInventory(styles);
}

/** Register initial bootstrap styles before announcing already-published static hosts. */
export function registerInitialResources(
  staticHosts: readonly string[] | undefined,
  componentStyles: ComponentStyles,
): void {
  const styles = validateComponentStyles(componentStyles);
  const styleRegistration = registerComponentStyleCatalog(styles, true);
  notifyStaticHostsRegistered(
    staticHosts,
    styleRegistration.bridged ? undefined : styles,
  );
}

function residentLinks(): ReadonlyMap<string, HTMLLinkElement> | undefined {
  return window.__webuiDocumentLinks?.(document, true).byId;
}

function registerComponentStyleCatalog(componentStyles: ComponentStyles, route: boolean): {
  bridged: boolean;
  ready?: Promise<void>;
} {
  const register = window.__webuiRegisterComponentStyles;
  if (register) {
    const resident = route && window.__webui?.documentLinkRoot ? residentLinks : undefined;
    return { bridged: true, ready: register(componentStyles, resident) };
  }
  const w = window as Window;
  if (!w.__webui) w.__webui = {};
  w.__webui.componentStyles = mergeFallbackComponentStyles(
    w.__webui.componentStyles,
    componentStyles,
  );
  return { bridged: false };
}

export function mergeFallbackComponentStyles(
  current: ComponentStyles | undefined,
  next: ComponentStyles,
): ComponentStyles {
  if (!current) return next;
  if (current.strategy !== next.strategy) {
    throw new Error('[Router] Conflicting componentStyles strategies.');
  }
  const resources = { ...current.resources };
  const closures = { ...current.closures };
  for (const id of Object.keys(next.resources)) {
    const existing = resources[id];
    const incoming = next.resources[id];
    if (existing && !sameComponentStyleResource(existing, incoming)) {
      throw new Error(`[Router] Conflicting component style resource "${id}".`);
    }
    if (!existing || (existing.kind === 'style' && existing.css === null && incoming.kind === 'style' && incoming.css !== null)) {
      resources[id] = incoming;
    }
  }
  for (const root of Object.keys(next.closures)) {
    const existing = closures[root];
    if (existing && (
      existing.length !== next.closures[root].length ||
      existing.some((id, index) => id !== next.closures[root][index])
    )) {
      throw new Error(`[Router] Conflicting component style closure "${root}".`);
    }
    closures[root] = next.closures[root];
  }
  return {
    version: 1,
    strategy: next.strategy,
    resources,
    closures,
  };
}

function sameComponentStyleResource(
  current: ComponentStyleResource,
  next: ComponentStyleResource,
): boolean {
  if (current === next) return true;
  const currentMembers = current.members;
  const nextMembers = next.members;
  if (
    currentMembers?.length !== nextMembers?.length ||
    currentMembers?.some((member, index) => member !== nextMembers?.[index])
  ) {
    return false;
  }
  switch (current.kind) {
    case 'link':
      return next.kind === 'link' && current.href === next.href;
    case 'style':
      return next.kind === 'style' && (
        current.css === next.css || current.css === null || next.css === null
      );
    case 'module':
      return next.kind === 'module' &&
        current.specifier === next.specifier &&
        current.css === next.css;
  }
}

function validateLegacyTemplates(
  templates: Record<string, string> | undefined,
): void {
  if (!templates) return;
  for (const tag of Object.keys(templates)) {
    const template = templates[tag];
    if (typeof template === 'string' && !template.startsWith('<')) {
      throw new Error(`[Router] Unsupported executable template payload for ${tag}.`);
    }
  }
}

/**
 * Inject stylesheet links from a response's `css` list.
 *
 * Compiler-emitted hrefs are relative to the asset base, which the server
 * publishes as `window.__webui.assetBase` when assets are not served relative
 * to the document. The raw href stays the deduplication key.
 */
export function injectCssLinks(
  data: { css?: string[] },
  injectedCss: Set<string>,
): void {
  if (data.css) {
    let nonce: string | undefined;
    for (const href of data.css) {
      if (!injectedCss.has(href)) {
        if (nonce === undefined) {
          nonce = window.__webui?.nonce;
          if (!nonce) {
            const meta = document.querySelector?.<HTMLMetaElement>('meta[name="webui-nonce"]');
            nonce = meta?.content || meta?.getAttribute?.('content') || '';
          }
        }
        const link = document.createElement('link');
        link.rel = 'stylesheet';
        link.href = resolveAssetHref(href);
        if (nonce) link.nonce = nonce;
        document.head.appendChild(link);
        injectedCss.add(href);
      }
    }
  }
}

function resolveAssetHref(href: string): string {
  const base = window.__webui?.assetBase
    ?? document.querySelector<HTMLMetaElement>('meta[name=webui-asset-base]')?.content;
  return new URL(href, base ? new URL(base, document.baseURI) : document.baseURI).href;
}

/** Await optional runtime readiness while allowing a stale navigation to stop promptly. */
export function waitForTemplateReadiness(
  ready: Promise<unknown>,
  signal?: AbortSignal,
): Promise<boolean> {
  if (!signal) return ready.then(READINESS_COMPLETE);
  if (signal.aborted) return Promise.resolve(false);
  return new Promise<boolean>((resolve, reject) => {
    const onAbort = (): void => {
      signal.removeEventListener('abort', onAbort);
      resolve(false);
    };
    signal.addEventListener('abort', onAbort, { once: true });
    ready.then(
      () => {
        signal.removeEventListener('abort', onAbort);
        resolve(true);
      },
      error => {
        signal.removeEventListener('abort', onAbort);
        reject(error);
      },
    );
  });
}

/** Announce newly registered scriptless static hosts. */
export function notifyStaticHostsRegistered(
  staticHosts: readonly string[] | undefined,
  componentStyles?: ComponentStyles,
): Promise<void> | undefined {
  if (
    !staticHosts?.length ||
    typeof window === 'undefined' ||
    typeof CustomEvent !== 'function' ||
    typeof window.dispatchEvent !== 'function'
  ) {
    return undefined;
  }

  let pending: PromiseLike<unknown>[] | undefined;
  let accepting = true;
  const waitUntil = (promise: PromiseLike<unknown>): void => {
    if (!accepting) {
      throw new Error(
        '[Router] webui:static-hosts-registered waitUntil() must be called during event dispatch.',
      );
    }
    (pending ??= []).push(promise);
  };
  try {
    window.dispatchEvent(new CustomEvent(STATIC_HOSTS_REGISTERED_EVENT, {
      detail: { staticHosts, componentStyles, waitUntil },
    }));
  } finally {
    accepting = false;
  }
  return pending
    ? Promise.all(pending).then(IGNORE_READINESS_RESULTS)
    : undefined;
}

function validateComponentStyles(value: unknown): ComponentStyles {
  if (
    !value ||
    typeof value !== 'object' ||
    Array.isArray(value) ||
    (value as { version?: unknown }).version !== 1
  ) {
    throw new Error('[Router] componentStyles must use version 1.');
  }
  const styles = value as unknown as ComponentStyles;
  if (
    styles.strategy !== 'link' &&
    styles.strategy !== 'style' &&
    styles.strategy !== 'module'
  ) {
    throw new Error('[Router] Invalid componentStyles strategy.');
  }
  if (
    !styles.resources ||
    typeof styles.resources !== 'object' ||
    Array.isArray(styles.resources) ||
    !styles.closures ||
    typeof styles.closures !== 'object' ||
    Array.isArray(styles.closures)
  ) {
    throw new Error('[Router] componentStyles must contain resources and closures.');
  }
  for (const id of Object.keys(styles.resources)) {
    const resource = styles.resources[id];
    const k = resource?.kind;
    if (
      !id ||
      !(k === 'link'
        ? resource.href && typeof resource.href === 'string'
        : k === 'style'
          ? typeof resource.css === 'string' || resource.css === null
          : k === 'module' &&
            resource.specifier && typeof resource.specifier === 'string' &&
            typeof resource.css === 'string')
    ) {
      throw new Error(`[Router] Invalid component style resource "${id}".`);
    }
    if (
      resource.members !== undefined &&
      (
        !Array.isArray(resource.members) ||
        resource.members.length < 2 ||
        resource.members.some(member => typeof member !== 'string' || !member) ||
        new Set(resource.members).size !== resource.members.length
      )
    ) {
      throw new Error(`[Router] Invalid component style resource members "${id}".`);
    }
  }
  for (const root of Object.keys(styles.closures)) {
    const closure = styles.closures[root];
    if (!root || !Array.isArray(closure) || closure.some(id => typeof id !== 'string' || !id)) {
      throw new Error(`[Router] Invalid component style closure "${root}".`);
    }
  }
  return styles;
}
