// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Shared constructable-stylesheet and link-event primitives.
 *
 * Kept dependency-free so inline Style and Light-DOM Link runtimes never pull
 * in Shadow-DOM Link promotion, ResourceTiming checks, or FOUC guards.
 */

/**
 * `installComponentLinkStyles` flag: promote a stylesheet on its first use.
 *
 * For roots whose cascade includes other author styles (a template's own
 * `<style>` or `<link>`, server-rendered content, or Light descendants), so
 * every instance adopts the same shared sheet.
 */
export const COMPONENT_LINKS_EAGER = 1;

/**
 * `installComponentLinkStyles` flag: the framework attached this ShadowRoot in
 * the current mount, so it cannot hold adopted sheets yet. Synchronous
 * adoption then writes `adoptedStyleSheets` without reading it; a read
 * materializes a per-root wrapper that lives as long as the root.
 */
export const COMPONENT_ROOT_FRESH = 2;

/** Only streamed owners with lazy declarations can add late lazy SSR markers. */
export const COMPONENT_LAZY_OWNER = 4;

/**
 * `installComponentLinkStyles` flag: append promoted sheets after already-adopted
 * sheets in `root.adoptedStyleSheets`, preserving lazy activation cascade order.
 */
export const COMPONENT_LINKS_APPEND = 8;

/**
 * `adoptPreparedSheets` flag: rethrow `adoptedStyleSheets` assignment errors
 * instead of swallowing them for element-fallback callers.
 */
export const COMPONENT_LINKS_STRICT = 16;

/**
 * `installComponentLinkStyles` flag: guard, preload-release, and authorize
 * native links without promoting them into `adoptedStyleSheets` ahead of
 * trailing DOM styles or modules.
 */
export const COMPONENT_LINKS_NO_SHARE = 32;

export function supportsConstructableStylesheets(): boolean {
  return (
    typeof CSSStyleSheet === 'function' &&
    typeof ShadowRoot === 'function' &&
    'adoptedStyleSheets' in ShadowRoot.prototype &&
    typeof CSSStyleSheet.prototype.replaceSync === 'function' &&
    typeof document === 'object' &&
    document.head !== null
  );
}

/** Sample the clock used to correlate native stylesheet requests with their mount. */
export function performanceNow(): number {
  return typeof performance?.now === 'function' ? performance.now() : Infinity;
}

export function listenLink(
  link: HTMLLinkElement,
  listener?: EventListener,
  remove = false,
): void {
  if (!listener) return;
  const method = remove ? 'removeEventListener' : 'addEventListener';
  link[method]('load', listener);
  link[method]('error', listener);
}

export function adoptPreparedSheets(
  root: Document | ShadowRoot,
  sheets: CSSStyleSheet[],
  flags = 0,
): boolean {
  if (!('adoptedStyleSheets' in root)) return false;
  const current = (flags & COMPONENT_ROOT_FRESH) !== 0 ? undefined : root.adoptedStyleSheets;
  let next = sheets;
  if (current?.length) {
    const append = (flags & COMPONENT_LINKS_APPEND) !== 0;
    next = append ? [] : sheets.slice();
    for (let i = 0; i < current.length; i++) {
      const sheet = current[i];
      if (!sheets.includes(sheet)) next.push(sheet);
    }
    if (append) next.push(...sheets);
    if (next.length === current.length && next.every((sheet, i) => sheet === current[i])) {
      return true;
    }
  }
  try {
    root.adoptedStyleSheets = next;
    return true;
  } catch (error) {
    if (flags & COMPONENT_LINKS_STRICT) throw error;
    return false;
  }
}
