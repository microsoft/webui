// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { stripBaseFromPathname } from './navigation-path.js';

/** Resolve one internal anchor intent (`pointermove` or `focusin`) to its request path. */
function anchorPreloadPath(
  event: Event,
  basePath: string,
  excludePaths: readonly string[],
  requireFocusVisible = false,
): string | null {
  const path = event.composedPath();
  let anchor: HTMLAnchorElement | undefined;
  for (let i = 0; i < path.length; i++) {
    if ((path[i] as Element)?.tagName === 'A') {
      anchor = path[i] as HTMLAnchorElement;
      break;
    }
  }
  if (!anchor) return null;

  if (requireFocusVisible && typeof anchor.matches === 'function') {
    try {
      if (!anchor.matches(':focus-visible')) return null;
    } catch {
      // Older engines without :focus-visible support still allow focusin.
    }
  }

  const href = anchor.getAttribute('href');
  if (!href || href.startsWith('#') || anchor.origin !== location.origin) {
    return null;
  }
  if (anchor.getAttribute('download') !== null) return null;
  const target = anchor.getAttribute('target');
  if (target && target !== '_self') return null;
  for (let i = 0; i < excludePaths.length; i++) {
    if (anchor.pathname.startsWith(excludePaths[i])) return null;
  }

  const stripped = stripBaseFromPathname(anchor.pathname, basePath);
  return (stripped + anchor.search) || '/';
}

/** Resolve one internal mouse-link intent to its request path. */
export function pointerPreloadPath(
  event: PointerEvent,
  basePath: string,
  excludePaths: readonly string[],
): string | null {
  if (event.pointerType !== 'mouse') return null;
  return anchorPreloadPath(event, basePath, excludePaths);
}

/** Resolve one internal keyboard/focus link intent to its request path. */
export function focusPreloadPath(
  event: FocusEvent,
  basePath: string,
  excludePaths: readonly string[],
): string | null {
  return anchorPreloadPath(event, basePath, excludePaths, true);
}

/**
 * Send a non-blocking `webui:warm-route` hint to an active Service Worker for
 * explicit programmatic prewarming (menus, viewport predictions, cache-only
 * offline warming). Ordinary hover/focus intents warm automatically through the
 * speculative partial request without duplicating work.
 */
export function warmServiceWorkerRoute(path: string, buildId?: string): void {
  if (!path || (document as { prerendering?: boolean }).prerendering) return;
  const controller = typeof navigator !== 'undefined' ? navigator.serviceWorker?.controller : undefined;
  if (!controller) return;
  try {
    controller.postMessage({
      type: 'webui:warm-route',
      path,
      ...(buildId ? { buildId } : {}),
    });
  } catch {
    // Best-effort hint — never block main-thread interactions.
  }
}

const MAX_LINK_HINTS = 16;
const MAX_WARM_LINKS = 32;
const WARM_LINK_TTL_MS = 5_000;

export interface TrackedWarmLink {
  readonly link: HTMLLinkElement;
  readonly timer: ReturnType<typeof setTimeout>;
}

/**
 * Deterministically parse RFC 8288 `Link` preload hints on partial responses
 * (no regex) so CSS/module prewarming can begin before a large body finishes.
 */
export function warmFromLinkHeader(
  response: Response,
  warmLinks: Map<string, TrackedWarmLink>,
  releaseWarmLink: (key: string) => void,
): void {
  if ((document as { prerendering?: boolean }).prerendering) return;
  const header = response.headers?.get?.('link');
  if (!header) return;

  const responseBase = response.url || documentBaseUri();
  const styleHrefs: string[] = [];
  const moduleHrefs: string[] = [];
  let pos = 0;
  let hints = 0;
  const len = header.length;

  while (pos < len && hints < MAX_LINK_HINTS) {
    const lt = header.indexOf('<', pos);
    if (lt < 0) break;
    const gt = header.indexOf('>', lt + 1);
    if (gt < 0) break;
    const href = header.slice(lt + 1, gt).trim();

    let end = gt + 1;
    let inQuotes = false;
    while (end < len) {
      const ch = header.charCodeAt(end);
      if (ch === 34) inQuotes = !inQuotes;
      else if (ch === 44 && !inQuotes) break;
      end++;
    }

    if (href) {
      const target = resolveLinkTarget(href, responseBase);
      if (target) {
        const { rel, as } = parseLinkParams(header, gt + 1, end);
        if (rel === 'preload' && as === 'style') {
          styleHrefs.push(target.href);
          hints++;
        } else if (rel === 'modulepreload' && target.origin === location.origin) {
          moduleHrefs.push(target.href);
          hints++;
        }
      }
    }
    pos = end + 1;
  }

  if (styleHrefs.length > 0) {
    const filtered = filterResidentStyleHrefs(styleHrefs);
    if (filtered.length > 0) {
      if (window.__webuiPreloadStyles) {
        window.__webuiPreloadStyles(filtered, 'low');
      } else {
        for (let i = 0; i < filtered.length; i++) {
          appendWarmLink('style', filtered[i], warmLinks, releaseWarmLink);
        }
      }
    }
  }
  for (let i = 0; i < moduleHrefs.length; i++) {
    appendWarmLink('module', moduleHrefs[i], warmLinks, releaseWarmLink);
  }
}

function parseLinkParams(
  header: string,
  start: number,
  end: number,
): { rel: string; as: string } {
  let rel = '';
  let as = '';
  let pos = start;
  while (pos < end) {
    const semi = header.indexOf(';', pos);
    if (semi < 0 || semi >= end) break;
    let next = semi + 1;
    let inQuotes = false;
    while (next < end) {
      const ch = header.charCodeAt(next);
      if (ch === 34) inQuotes = !inQuotes;
      else if (ch === 59 && !inQuotes) break;
      next++;
    }
    const eq = header.indexOf('=', semi + 1);
    if (eq > semi && eq < next) {
      const key = header.slice(semi + 1, eq).trim().toLowerCase();
      let val = header.slice(eq + 1, next).trim();
      if (val.length >= 2 && val.charCodeAt(0) === 34 && val.charCodeAt(val.length - 1) === 34) {
        val = val.slice(1, -1);
      }
      val = val.toLowerCase();
      if (key === 'rel') rel = val;
      else if (key === 'as') as = val;
    }
    pos = next;
  }
  return { rel, as };
}

function documentBaseUri(): string {
  return typeof document.baseURI === 'string' && document.baseURI
    ? document.baseURI
    : location.href;
}

function assetBaseUrl(): string | URL {
  const base = window.__webui?.assetBase
    ?? document.querySelector?.<HTMLMetaElement>('meta[name=webui-asset-base]')?.content;
  const docBase = documentBaseUri();
  return base ? new URL(base, docBase) : docBase;
}

function resolveLinkTarget(href: string, base: string): URL | null {
  try {
    const url = new URL(href, base);
    return url.protocol === 'https:' || url.protocol === 'http:' ? url : null;
  } catch {
    return null;
  }
}

function filterResidentStyleHrefs(hrefs: readonly string[]): string[] {
  const docLinks = window.__webui?.documentLinkRoot
    ? window.__webuiDocumentLinks?.(document, true)
    : undefined;
  if (!docLinks || docLinks.byId.size === 0) return [...hrefs];
  const resident = new Set<string>();
  for (const link of docLinks.byId.values()) resident.add(link.href);
  const filtered: string[] = [];
  for (let i = 0; i < hrefs.length; i++) {
    if (!resident.has(hrefs[i])) filtered.push(hrefs[i]);
  }
  return filtered;
}

export function resolveAssetUrl(href: string): string {
  return new URL(href, assetBaseUrl()).href;
}

export function appendWarmLink(
  kind: 'fetch' | 'module' | 'style',
  resolvedHref: string,
  warmLinks: Map<string, TrackedWarmLink>,
  releaseWarmLink: (key: string) => void,
): void {
  if (!document.head || typeof document.createElement !== 'function') return;
  const key = `${kind}:${resolvedHref}`;
  if (warmLinks.has(key) || warmLinks.size >= MAX_WARM_LINKS) return;
  if (typeof document.head.querySelectorAll === 'function') {
    const selector = kind === 'module'
      ? 'link[rel="modulepreload"]'
      : kind === 'style'
        ? 'link[rel="preload"][as="style"]'
        : 'link[rel="preload"][as="fetch"]';
    const existing = document.head.querySelectorAll<HTMLLinkElement>(selector);
    for (let i = 0; i < existing.length; i++) {
      if (existing[i].href === resolvedHref) return;
    }
  }
  const link = document.createElement('link');
  if (kind === 'module') {
    link.rel = 'modulepreload';
    const nonce = window.__webui?.nonce
      || document.querySelector?.<HTMLMetaElement>('meta[name="webui-nonce"]')?.content;
    if (nonce) link.nonce = nonce;
  } else {
    link.rel = 'preload';
    link.as = kind;
    if (kind === 'fetch') link.crossOrigin = 'anonymous';
  }
  link.href = resolvedHref;
  link.fetchPriority = 'low';
  document.head.appendChild(link);
  const timer = setTimeout(() => releaseWarmLink(key), WARM_LINK_TTL_MS);
  warmLinks.set(key, { link, timer });
}
