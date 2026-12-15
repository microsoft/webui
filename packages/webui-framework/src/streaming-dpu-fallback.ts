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
let tailObs: MutationObserver | null = null;
let openTpl: HTMLTemplateElement | null = null;
let markers: Map<string, readonly [Comment, Comment | null]> | null = null;
let importMapSetter: ImportMapSetter | null = null;
let domReadyBound = false;
let standalone = false;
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

function onTailMutation(): void {
  if (flushing || applying || !openTpl || !observer) return;
  flushing = true;
  try {
    applyTemplate(openTpl);
  } finally {
    flushing = false;
  }
}

function watchOpenTail(tpl: HTMLTemplateElement, observeContent: boolean): void {
  if (openTpl && openTpl !== tpl) applyTemplate(openTpl, true);
  if (!observer) return;
  openTpl = tpl;
  if (observeContent) {
    tailObs?.disconnect();
    (tailObs ??= new MutationObserver(onTailMutation)).observe(tpl.content, { childList: true });
  } else {
    tailObs?.disconnect();
  }
}

function applyTemplate(el: Element, forceComplete = false): void {
  if (el.tagName !== 'TEMPLATE' || !el.isConnected) return;
  const tpl = el as HTMLTemplateElement;
  const name = tpl.getAttribute('for');
  if (!name || !WB_NAME.test(name)) return;
  const content = tpl.content;
  const closed = forceComplete || tpl.nextSibling !== null || document.readyState !== 'loading';
  if (!closed) {
    if (content.childNodes.length === 0) {
      watchOpenTail(tpl, true);
      return;
    }
    if (isInteractiveTemplate(content)) {
      if (content.lastElementChild?.tagName !== 'WEBUI-HYDRATE') {
        // Wait for `<webui-hydrate>` after `</script>` (chunked streams and
        // WebKit can run a microtask checkpoint immediately after `</script>`).
        watchOpenTail(tpl, true);
        return;
      }
    } else {
      // Never adopt a scriptless `<template for>` before `</template>` closes
      // (signaled by the server's trailing `\n` creating `tpl.nextSibling`, or
      // `DOMContentLoaded` / terminal flush). This guarantees mid-element and
      // declarative-shadow-DOM chunk splits never detach an open parser node,
      // and requires zero per-template `MutationObserver` instances.
      watchOpenTail(tpl, false);
      return;
    }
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
  if (openTpl === tpl) {
    openTpl = null;
    tailObs?.disconnect();
  }
  const frag = document.adoptNode(content);
  prepareFragment(frag);
  if (end && end.parentNode === parent) {
    for (let c = start.nextSibling, n: ChildNode | null; c && c !== end; c = n) {
      n = c.nextSibling;
      c.remove();
    }
    end.remove();
  }
  applying = true;
  try {
    parent.insertBefore(frag, start);
  } finally {
    applying = false;
  }
  markers?.delete(name);
  start.remove();
  tpl.remove();
}

function flushOpen(force = false): void {
  const tpl = openTpl;
  if (tpl && (force || tpl.nextSibling !== null || document.readyState !== 'loading')) {
    applyTemplate(tpl, force);
  }
}

function drainRecords(records: MutationRecord[]): void {
  flushOpen();
  for (let i = 0; i < records.length && observer; i++) {
    for (let j = 0, a = records[i].addedNodes; j < a.length && observer; j++) {
      if (a[j].nodeType === 1) applyTemplate(a[j] as Element);
    }
  }
  if (observer) flushOpen();
}

function flushPending(force = false): void {
  if (flushing || applying || !observer) return;
  flushing = true;
  try {
    drainRecords(observer.takeRecords());
    if (observer) flushOpen(force);
  } finally {
    flushing = false;
  }
}

function onDomContentLoaded(): void {
  domReadyBound = false;
  if (standalone) disconnectDpuFallback(true);
  else flushPending(true);
}

function observeBody(body: HTMLElement): void {
  observer?.disconnect();
  observer = new MutationObserver((records) => {
    if (flushing || applying || !observer) return;
    flushing = true;
    try {
      drainRecords(records);
    } finally {
      flushing = false;
    }
  });
  observer.observe(body, { childList: true });
  if (!domReadyBound && document.readyState === 'loading') {
    domReadyBound = true;
    document.addEventListener('DOMContentLoaded', onDomContentLoaded, { once: true });
  }
  flushing = true;
  try {
    flushOpen();
    for (let el = body.firstElementChild, n: Element | null; el && observer; el = n) {
      n = el.nextElementSibling;
      applyTemplate(el);
    }
    if (observer) flushOpen();
  } finally {
    flushing = false;
  }
  if (standalone && document.readyState !== 'loading') disconnectDpuFallback(true);
}

/** Install the automatic `<template for>` fallback and return `[disconnect, flush]`. */
export function installDpuFallback(
  setImportMap?: ImportMapSetter,
  onRegister?: (disconnect: (flush?: boolean) => void) => boolean | void,
): readonly [(flush?: boolean) => void, () => void] {
  importMapSetter = setImportMap ?? null;
  const hooks: readonly [(flush?: boolean) => void, () => void] = [
    disconnectDpuFallback,
    () => flushPending(),
  ];
  if (
    typeof HTMLTemplateElement !== 'undefined' &&
    !('htmlFor' in HTMLTemplateElement.prototype) &&
    typeof document !== 'undefined' &&
    typeof MutationObserver !== 'undefined' &&
    !observer &&
    onRegister?.(disconnectDpuFallback) !== false
  ) {
    standalone = !onRegister;
    if (document.body) {
      observeBody(document.body);
    } else if (document.documentElement) {
      observer = new MutationObserver(() => {
        if (observer && document.body) observeBody(document.body);
      });
      observer.observe(document.documentElement, { childList: true });
    }
  }
  return hooks;
}

/** Disconnect the fallback observer and release indexed comment markers. */
export function disconnectDpuFallback(flush = false): void {
  if (domReadyBound && typeof document !== 'undefined') {
    domReadyBound = false;
    document.removeEventListener('DOMContentLoaded', onDomContentLoaded);
  }
  if (flush && !applying) flushPending(true);
  observer?.disconnect();
  observer = null;
  tailObs?.disconnect();
  tailObs = null;
  openTpl = null;
  markers?.clear();
  markers = null;
  indexed = false;
  standalone = false;
}
