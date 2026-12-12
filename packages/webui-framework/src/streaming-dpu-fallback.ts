// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Automatic Declarative Partial Updates fallback for browsers without native
 * `<template for>` (`HTMLTemplateElement.prototype.htmlFor`, e.g. Firefox and
 * Safari). Chrome/Edge 150+ never load this module; in-order responses on
 * non-DPU browsers also skip loading it.
 */

const WB_NAME = /^wb\d+$/;
const BOUNDARY_ATTR = 'data-webui-boundary';

type ImportMapSetter = (script: HTMLScriptElement, json: string, view: Window | null) => void;

let observer: MutationObserver | null = null;
let markers: Map<string, readonly [Comment, Comment | null]> | null = null;
let pending: Map<HTMLTemplateElement, MutationObserver> | null = null;
let waitingTemplates: Set<HTMLTemplateElement> | null = null;
let activeScriptless: Array<[HTMLTemplateElement, Comment]> | null = null;
let importMapSetter: ImportMapSetter | null = null;
let indexed = false;
let flushing = false;
let applying = false;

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
            const opts: ShadowRootInit & { referenceTarget?: string } = {
              mode,
              delegatesFocus: has('delegatesfocus'),
              clonable: has('clonable'),
              serializable: has('serializable'),
            };
            const refTarget = el.getAttribute('shadowrootreferencetarget');
            if (refTarget) opts.referenceTarget = refTarget;
            const sr = host.attachShadow(opts);
            sr.appendChild(document.adoptNode((el as HTMLTemplateElement).content));
            stack.push(sr);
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
        const text = el.textContent;
        if (text) {
          if (s.type === 'importmap' && importMapSetter) importMapSetter(s, text, window);
          else s.textContent = text;
        }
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

function finalizeWaiting(force = false): void {
  if (waitingTemplates) {
    for (const tpl of [...waitingTemplates]) {
      if (force || tpl.nextSibling || document.readyState !== 'loading') {
        waitingTemplates.delete(tpl);
        applyTemplate(tpl, force);
      }
    }
  }
  if (!activeScriptless) return;
  for (let i = activeScriptless.length - 1; i >= 0; i--) {
    const [tpl, anchor] = activeScriptless[i];
    if (force || tpl.nextSibling || document.readyState !== 'loading') {
      if (tpl.content.childNodes.length > 0 && anchor.parentNode) {
        const frag = document.adoptNode(tpl.content);
        prepareFragment(frag);
        applying = true;
        try {
          anchor.parentNode.insertBefore(frag, anchor);
        } finally {
          applying = false;
        }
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
  const obs = new MutationObserver(() => {
    if (flushing) return;
    flushing = true;
    try {
      applyTemplate(tpl);
    } finally {
      flushing = false;
    }
  });
  map.set(tpl, obs);
  obs.observe(tpl.content, { childList: true });
}

function applyTemplate(el: Element, forceComplete = false): void {
  if (el.tagName !== 'TEMPLATE' || !el.isConnected) return;
  const tpl = el as HTMLTemplateElement;
  const name = tpl.getAttribute('for');
  if (!name || !WB_NAME.test(name)) return;
  const content = tpl.content;
  const closed = forceComplete || tpl.nextSibling !== null || document.readyState !== 'loading';
  if (content.childNodes.length === 0 && !closed) {
    watchTemplateContent(tpl);
    return;
  }
  const interactive = isInteractiveTemplate(content);
  if (interactive) {
    if (content.lastElementChild?.tagName !== 'WEBUI-HYDRATE') {
      // Wait for the parser to finish appending `<webui-hydrate>` after `</script>`
      // (WebKit and chunked HTTP streams fire a microtask checkpoint at `</script>`).
      watchTemplateContent(tpl);
      return;
    }
  } else if (!closed && content.querySelector('script,template') !== null) {
    // Wait for `</template>` before running `prepareFragment` on a scriptless
    // patch containing `<script>` or declarative `<template>`, so a network
    // chunk split mid-element never detaches a still-open parser node.
    (waitingTemplates ??= new Set()).add(tpl);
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
  applying = true;
  try {
    parent.insertBefore(frag, start);
  } finally {
    applying = false;
  }
  markers?.delete(name);

  if (!interactive && !closed) {
    // Pure-HTML scriptless patch arrived at the current parse tail; keep `start`
    // anchored until the next sibling or terminal closes `<template>`.
    (activeScriptless ??= []).push([tpl, start]);
    const map = pending ?? (pending = new Map());
    map.get(tpl)?.disconnect();
    const obs = new MutationObserver(() => {
      if (tpl.content.childNodes.length > 0 && start.parentNode) {
        const extra = document.adoptNode(tpl.content);
        prepareFragment(extra);
        applying = true;
        try {
          start.parentNode.insertBefore(extra, start);
        } finally {
          applying = false;
        }
      }
    });
    map.set(tpl, obs);
    obs.observe(tpl.content, { childList: true });
    return;
  }

  waitingTemplates?.delete(tpl);
  pending?.get(tpl)?.disconnect();
  pending?.delete(tpl);
  start.remove();
  tpl.remove();
}

function drainRecords(records: MutationRecord[]): void {
  finalizeWaiting();
  for (let i = 0; i < records.length; i++) {
    for (let j = 0, a = records[i].addedNodes; j < a.length; j++) {
      if (a[j].nodeType === 1) applyTemplate(a[j] as Element);
    }
  }
  finalizeWaiting();
}

function flushPending(): void {
  if (flushing || applying) return;
  flushing = true;
  try {
    if (observer) drainRecords(observer.takeRecords());
    else finalizeWaiting();
  } finally {
    flushing = false;
  }
}

function observeBody(body: HTMLElement): void {
  observer?.disconnect();
  observer = new MutationObserver((records) => {
    if (flushing || applying) return;
    flushing = true;
    try {
      drainRecords(records);
    } finally {
      flushing = false;
    }
  });
  observer.observe(body, { childList: true });
  flushing = true;
  try {
    finalizeWaiting();
    for (let el = body.firstElementChild, n: Element | null; el; el = n) {
      n = el.nextElementSibling;
      applyTemplate(el);
    }
    finalizeWaiting();
  } finally {
    flushing = false;
  }
}

/** Install the automatic `<template for>` fallback and return `[disconnect, flush]`. */
export function installDpuFallback(
  setImportMap?: ImportMapSetter,
): readonly [() => void, () => void] {
  importMapSetter = setImportMap ?? null;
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
  return [disconnectDpuFallback, flushPending];
}

/** Disconnect the fallback observer and release indexed comment markers. */
export function disconnectDpuFallback(): void {
  observer?.disconnect();
  observer = null;
  finalizeWaiting(true);
  waitingTemplates?.clear();
  waitingTemplates = null;
  activeScriptless = null;
  if (pending) {
    for (const obs of pending.values()) obs.disconnect();
    pending.clear();
    pending = null;
  }
  markers?.clear();
  markers = null;
  indexed = false;
}
