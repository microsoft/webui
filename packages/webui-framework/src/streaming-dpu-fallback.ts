// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Automatic Declarative Partial Updates fallback for browsers without native
 * `<template for>` (`HTMLTemplateElement.prototype.htmlFor`, e.g. Firefox and
 * Safari). Chrome/Edge 150+ short-circuit immediately with zero allocations.
 */

const WB_NAME = /^wb\d+$/;
const BOUNDARY_ATTR = 'data-webui-boundary';

let observer: MutationObserver | null = null;
let markers: Map<string, readonly [Comment, Comment | null]> | null = null;
let pending: Map<HTMLTemplateElement, MutationObserver> | null = null;
let activeScriptless: Array<[HTMLTemplateElement, Comment]> | null = null;
let indexed = false;
let flushing = false;

function indexMarkers(root: Node): void {
  const map = markers ?? (markers = new Map());
  const walker = document.createTreeWalker(root, 128 /* SHOW_COMMENT */);
  const open: Array<[string, Comment]> = [];
  let node: Comment | null;
  while ((node = walker.nextNode() as Comment | null)) {
    const d = node.data;
    if (d[0] !== '?') continue;
    if (d.endsWith('"')) {
      const m = d.startsWith('?marker name="')
        ? d.slice(14, -1)
        : d.startsWith('?start name="')
          ? d.slice(13, -1)
          : '';
      if (WB_NAME.test(m)) {
        if (d[1] === 'm') map.set(m, [node, null]);
        else open.push([m, node]);
      }
    } else if (d === '?end' && open.length > 0) {
      const [name, start] = open.pop()!;
      map.set(name, [start, node]);
    }
  }
  indexed = true;
}

function prepareFragment(fragment: DocumentFragment): void {
  const stack: ParentNode[] = [fragment];
  while (stack.length > 0) {
    for (let el = stack.pop()!.firstElementChild, n: Element | null; el; el = n) {
      n = el.nextElementSibling;
      const tag = el.tagName;
      if (tag === 'TEMPLATE') {
        const mode = el.getAttribute('shadowrootmode');
        if (mode === 'open' || mode === 'closed') {
          const host = el.parentElement;
          if (host && !host.shadowRoot) {
            const has = (k: string): boolean => el!.hasAttribute('shadowroot' + k);
            const sr = host.attachShadow({
              mode,
              delegatesFocus: has('delegatesfocus'),
              clonable: has('clonable'),
              serializable: has('serializable'),
            });
            const inner = document.adoptNode((el as HTMLTemplateElement).content);
            stack.push(inner);
            sr.appendChild(inner);
          }
          el.remove();
        }
      } else if (
        tag === 'SCRIPT' &&
        !el.hasAttribute(BOUNDARY_ATTR) &&
        (el as HTMLScriptElement).type !== 'application/json'
      ) {
        const s = document.createElement('script');
        for (let i = 0, a = el.attributes; i < a.length; i++) {
          s.setAttribute(a[i].name, a[i].value);
        }
        if (el.textContent) s.textContent = el.textContent;
        el.replaceWith(s);
      } else if (el.firstElementChild) {
        stack.push(el);
      }
    }
  }
}

function isInteractiveTemplate(content: DocumentFragment): boolean {
  const first = content.firstChild;
  return first?.nodeType === 8 && (first as Comment).data.startsWith('wb:');
}

function finalizeScriptless(): void {
  if (!activeScriptless) return;
  for (let i = activeScriptless.length - 1; i >= 0; i--) {
    const [tpl, anchor] = activeScriptless[i];
    if (tpl.nextSibling || document.readyState !== 'loading') {
      if (tpl.content.childNodes.length > 0 && anchor.parentNode) {
        const frag = document.adoptNode(tpl.content);
        prepareFragment(frag);
        anchor.parentNode.insertBefore(frag, anchor);
      }
      pending?.get(tpl)?.disconnect();
      pending?.delete(tpl);
      anchor.remove();
      tpl.remove();
      activeScriptless.splice(i, 1);
    }
  }
}

function watchTemplateContent(tpl: HTMLTemplateElement): void {
  const map = pending ?? (pending = new Map());
  if (map.has(tpl)) return;
  const obs = new MutationObserver(() => applyTemplate(tpl));
  map.set(tpl, obs);
  obs.observe(tpl.content, { childList: true });
}

function applyTemplate(el: Element): void {
  if (el.tagName !== 'TEMPLATE') return;
  const tpl = el as HTMLTemplateElement;
  const name = tpl.getAttribute('for');
  if (!name || !WB_NAME.test(name)) return;
  const content = tpl.content;
  if (content.childNodes.length === 0) {
    if (!tpl.nextSibling && document.readyState === 'loading') {
      watchTemplateContent(tpl);
      return;
    }
  }
  const interactive = isInteractiveTemplate(content);
  if (interactive && content.lastElementChild?.tagName !== 'WEBUI-HYDRATE') {
    // Wait for the parser to finish appending `<webui-hydrate>` after `</script>`
    // (WebKit and chunked HTTP streams fire a microtask checkpoint at `</script>`).
    watchTemplateContent(tpl);
    return;
  }

  const body = document.body;
  if (!indexed && body) indexMarkers(body);
  let entry = markers?.get(name);
  if (!entry && body) {
    indexMarkers(body);
    entry = markers?.get(name);
  }
  const parent = entry?.[0].parentNode;
  if (!entry || !parent) return;

  const [start, end] = entry;
  if (end && end.parentNode === parent) {
    for (let c = start.nextSibling, n: ChildNode | null; c && c !== end; c = n) {
      n = c.nextSibling;
      c.remove();
    }
    end.remove();
  }
  const frag = document.adoptNode(content);
  prepareFragment(frag);
  parent.insertBefore(frag, start);
  markers?.delete(name);

  if (!interactive && !tpl.nextSibling && document.readyState === 'loading') {
    // Scriptless patch arrived at the current parse tail; keep `start` anchored
    // until the next sibling or terminal closes `<template>` so multi-packet
    // scriptless bodies append cleanly in place.
    (activeScriptless ??= []).push([tpl, start]);
    const map = pending ?? (pending = new Map());
    map.get(tpl)?.disconnect();
    const obs = new MutationObserver(() => {
      if (tpl.content.childNodes.length > 0 && start.parentNode) {
        const extra = document.adoptNode(tpl.content);
        prepareFragment(extra);
        start.parentNode.insertBefore(extra, start);
      }
    });
    map.set(tpl, obs);
    obs.observe(tpl.content, { childList: true });
    return;
  }

  pending?.get(tpl)?.disconnect();
  pending?.delete(tpl);
  start.remove();
  tpl.remove();
}

function flushBody(): void {
  if (flushing || !document.body) return;
  flushing = true;
  try {
    finalizeScriptless();
    for (let el = document.body.firstElementChild, n: Element | null; el; el = n) {
      n = el.nextElementSibling;
      applyTemplate(el);
    }
    finalizeScriptless();
  } finally {
    flushing = false;
  }
}

function observeBody(body: HTMLElement): void {
  observer?.disconnect();
  observer = new MutationObserver((records) => {
    finalizeScriptless();
    for (let i = 0; i < records.length; i++) {
      for (let j = 0, a = records[i].addedNodes; j < a.length; j++) {
        if (a[j].nodeType === 1) applyTemplate(a[j] as Element);
      }
    }
  });
  observer.observe(body, { childList: true });
  flushBody();
}

/** Install the automatic `<template for>` fallback and return `[disconnect, flush]`. */
export function installDpuFallback(): readonly [() => void, () => void] {
  if (
    typeof HTMLTemplateElement !== 'undefined' &&
    !('htmlFor' in HTMLTemplateElement.prototype) &&
    typeof document !== 'undefined' &&
    typeof MutationObserver !== 'undefined' &&
    !observer
  ) {
    if (document.body) {
      observeBody(document.body);
    } else if (document.documentElement) {
      observer = new MutationObserver(() => {
        if (document.body) observeBody(document.body);
      });
      observer.observe(document.documentElement, { childList: true });
    }
  }
  return [disconnectDpuFallback, flushBody];
}

/** Disconnect the fallback observer and release indexed comment markers. */
export function disconnectDpuFallback(): void {
  observer?.disconnect();
  observer = null;
  if (activeScriptless) {
    for (let i = 0; i < activeScriptless.length; i++) {
      const [tpl, anchor] = activeScriptless[i];
      if (tpl.content.childNodes.length > 0 && anchor.parentNode) {
        const frag = document.adoptNode(tpl.content);
        prepareFragment(frag);
        anchor.parentNode.insertBefore(frag, anchor);
      }
      anchor.remove();
      tpl.remove();
    }
    activeScriptless = null;
  }
  if (pending) {
    for (const obs of pending.values()) obs.disconnect();
    pending.clear();
    pending = null;
  }
  markers?.clear();
  markers = null;
  indexed = false;
}
