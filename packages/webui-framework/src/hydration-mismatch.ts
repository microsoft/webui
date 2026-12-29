// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Dev-only hydration-mismatch diagnostic (issue #379) for AOT components.
 *
 * Reached exclusively through a dynamic `import()` gated behind `__WEBUI_DEV__`
 * in `element.ts`, so production bundles tree-shake this entire module to 0 B.
 *
 * Comparisons run on an inert off-DOM clone (`createHTMLDocument('')`, which
 * has no browsing context and therefore never upgrades nested custom elements)
 * through a read-only Proxy over `host`, leaving the live SSR DOM untouched.
 */

import { disposeView, hydrateRoot } from './element/diff.js';
import type { AotComponentSpec, AotHost, AotView } from './element/aot-types.js';

interface ViewSnapshot {
  texts: string[];
  attrs: string[];
  conds: number[];
  repeats: number[];
}

const LIVE_FORM_ATTRS = new Set(['value', 'checked', 'selected']);
const FORM_TAGS = new Set(['INPUT', 'TEXTAREA', 'SELECT', 'OPTION']);
const BOOL_HTML_ATTRS = new Set([
  'disabled', 'hidden', 'readonly', 'required', 'multiple', 'open', 'inert',
  'autofocus', 'autoplay', 'controls', 'loop', 'muted', 'novalidate', 'reversed',
  'selected', 'checked', 'ismap', 'itemscope', 'nomodule', 'playsinline',
]);

function snapshotView(root: AotView): ViewSnapshot {
  const texts: string[] = [];
  const attrs: string[] = [];
  const conds: number[] = [];
  const repeats: number[] = [];
  const stack: AotView[] = [root];
  while (stack.length > 0) {
    const view = stack.pop()!;
    const rawTargets = view.rw;
    for (let i = 0; i < view.t.length; i++) {
      const node = view.t[i];
      if (!node) continue;
      if (node.nodeType === 3) {
        if (rawTargets?.[i]) continue;
        texts.push((node as CharacterData).data);
      } else if (node.nodeType === 1) {
        const el = node as Element;
        const isForm = FORM_TAGS.has(el.tagName);
        const list = el.attributes;
        let sig = '';
        for (let a = 0; a < list.length; a++) {
          const attr = list[a];
          if (isForm && LIVE_FORM_ATTRS.has(attr.name)) continue;
          if (attr.value === '' && !BOOL_HTML_ATTRS.has(attr.name)) continue;
          sig += `${attr.name}=${attr.value}\u0001`;
        }
        attrs.push(sig);
      }
    }
    for (let i = 0; i < view.cd.length; i++) {
      const slot = view.cd[i];
      const active = slot && (slot as AotView).up ? (slot as AotView) : undefined;
      const visible = !!active && active.n.some(
        (n) => n.nodeType !== 3 || (n as CharacterData).data !== '',
      );
      conds.push(visible ? 1 : 0);
      if (visible) stack.push(active!);
    }
    for (let i = 0; i < view.rp.length; i++) {
      const rep = view.rp[i];
      repeats.push(rep ? rep.rs.length : 0);
      if (rep && rep.f === 1) {
        for (let j = 0; j < rep.rs.length; j++) stack.push(rep.rs[j]);
      }
    }
  }
  return { texts, attrs, conds, repeats };
}

function snapshotsEqual(a: ViewSnapshot, b: ViewSnapshot): boolean {
  if (
    a.texts.length !== b.texts.length
    || a.attrs.length !== b.attrs.length
    || a.conds.length !== b.conds.length
    || a.repeats.length !== b.repeats.length
  ) return false;
  for (let i = 0; i < a.texts.length; i++) if (a.texts[i] !== b.texts[i]) return false;
  for (let i = 0; i < a.attrs.length; i++) if (a.attrs[i] !== b.attrs[i]) return false;
  for (let i = 0; i < a.conds.length; i++) if (a.conds[i] !== b.conds[i]) return false;
  for (let i = 0; i < a.repeats.length; i++) if (a.repeats[i] !== b.repeats[i]) return false;
  return true;
}

const noop = (): void => {};

function createReadOnlyHostProxy(host: AotHost, probeDoc: Document): AotHost {
  return new Proxy(host as unknown as Record<PropertyKey, unknown>, {
    get(target, prop) {
      if (prop === 'ownerDocument') return probeDoc;
      if (prop === 'addEventListener' || prop === 'removeEventListener') return noop;
      const val = Reflect.get(target, prop, target);
      return typeof val === 'function' ? val.bind(target) : val;
    },
    set() {
      return true;
    },
  }) as unknown as AotHost;
}

/** Build the developer-facing warning text for a set of diverged observables. */
export function formatHydrationMismatch(tag: string, paths: string[]): string {
  const list = paths.map((p) => `"${p}"`).join(', ');
  return (
    `[WebUI] Hydration mismatch on <${tag}>: ` +
    `${list} changed at or before super.connectedCallback() to a value that ` +
    `differs from the server-rendered DOM. The DOM keeps the server value ` +
    `(SSR content is trusted), so the element's state and DOM disagree. ` +
    `Add the value to the SSR state, or assign it after super.connectedCallback().`
  );
}

const warnedMismatches = new Set<string>();

/** Emit the hydration-mismatch warning once per `(tag, diverged-path-set)`. */
export function warnHydrationMismatch(tag: string, paths: string[]): void {
  const key = `${tag}\u0000${[...paths].sort().join('\u0000')}`;
  if (warnedMismatches.has(key)) return;
  warnedMismatches.add(key);
  console.warn(formatHydrationMismatch(tag, paths));
}

export function resetHydrationMismatchWarnings(): void {
  warnedMismatches.clear();
}

/**
 * Snapshot `ssrRoot` before hydration mutates/removes SSR markers, returning a
 * detached inert clone so `reportAotHydrationMismatch` can compare each written
 * observable path against the original server-rendered DOM.
 */
export function cloneSsrRootForMismatch(ssrRoot: ShadowRoot | HTMLElement): DocumentFragment | null {
  const doc = ssrRoot.ownerDocument;
  if (!doc?.implementation?.createHTMLDocument) return null;
  const probeDoc = doc.implementation.createHTMLDocument('');
  const frag = probeDoc.createDocumentFragment();
  for (let child = ssrRoot.firstChild; child; child = child.nextSibling) {
    frag.appendChild(probeDoc.importNode(child, true));
  }
  return frag;
}

/**
 * Compare each pre-ready observable write against an inert clone of the SSR DOM
 * and emit a single dev warning listing every path that disagreed.
 */
export function reportAotHydrationMismatch(
  tag: string,
  writes: ReadonlySet<string>,
  host: AotHost,
  spec: AotComponentSpec,
  ssrClone: DocumentFragment,
  snapshot?: Record<string, unknown>,
): void {
  const probeDoc = ssrClone.ownerDocument;
  if (!probeDoc) return;
  const proxyHost = snapshot
    ? new Proxy(host as unknown as Record<PropertyKey, unknown>, {
        get(target, prop) {
          if (prop === 'ownerDocument') return probeDoc;
          if (prop === 'addEventListener' || prop === 'removeEventListener') return noop;
          if (typeof prop === 'string' && Object.hasOwn(snapshot, prop)) return snapshot[prop];
          const val = Reflect.get(target, prop, target);
          return typeof val === 'function' ? val.bind(target) : val;
        },
        set() {
          return true;
        },
      }) as unknown as AotHost
    : createReadOnlyHostProxy(host, probeDoc);
  const mismatched: string[] = [];
  for (const path of writes) {
    const idx = spec.dk ? spec.dk.indexOf(path) : -1;
    if (spec.dk && idx < 0) continue;
    const perPathFrag = ssrClone.cloneNode(true) as DocumentFragment;
    let probeView: AotView | undefined;
    try {
      probeView = hydrateRoot(proxyHost, spec.r, perPathFrag);
      const before = snapshotView(probeView);
      probeView.up(proxyHost, probeView, void 0, (spec.bm ? 1 << idx : path) as string, true, false);
      const after = snapshotView(probeView);
      if (!snapshotsEqual(before, after)) mismatched.push(path);
    } catch {
      // Diagnostic failure must never disrupt hydration.
    } finally {
      if (probeView) disposeView(proxyHost, probeView, false);
    }
  }
  if (mismatched.length > 0) warnHydrationMismatch(tag, mismatched);
}
