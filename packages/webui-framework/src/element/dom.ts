// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Core DOM, Trusted Types, value-resolution, attribute/property patching,
 * event dispatch, and SSR hydration helpers for Build-time AOT Client JS.
 */

import {
  buildSSRIndex,
  findByOrdinal,
  rangeChildAt,
} from './markers.js';
import { dotWalk } from './path.js';
import { isComponentStyleResourceMarker } from './style-markers.js';
import { fail } from '../fail.js';
import {
  enterFormHydration,
  leaveFormHydration,
  shouldPreserveFormEdit,
} from '../form-preservation.js';
import { blockRenderWork, renderWork } from '../render-completion-contract.js';
import { batchingRender, FLUSH_UPDATES } from '../render-scheduler.js';
import { registerTrustedTemplateBlock, setTemplateContent } from '../trusted-types-policy.js';
import type {
  AotBlockSpec,
  AotComponentSpec,
  AotFormHooks,
  AotHost,
  AotHtmlBox,
  AotListener,
  AotPatchFn,
  AotRawState,
  AotRepeat,
  AotScope,
  AotView,
  ComponentStyles,
} from './aot-types.js';
import type { PathSpec } from '../template-types.js';

declare const __WEBUI_DEV__: boolean;
declare const __WEBUI_FEATURES__: number | undefined;

/** Tree-shakeable form-hydration hook getter imported only by components with `fc`. */
export const _fh: AotFormHooks = () => [enterFormHydration, leaveFormHydration];

/** Shared AOT component spec registry populated by generated `*.client.mjs` modules. */
import { aotRegistry } from './registry.js';
export { aotRegistry };
const aotLazyBlocks = new Map<string, AotBlockSpec>();
const aotLazyLoaders = new Map<string, () => Promise<{ register(): void }>>();
const aotLazyPending = new Map<string, Promise<AotBlockSpec | undefined>>();
export let pendingAotStyles: ComponentStyles[] | undefined;

/** Register a compiled `<if lazy>` block descriptor and its Trusted Types HTML boxes. */
export function _rlz(id: string, block: AotBlockSpec, boxes?: readonly AotHtmlBox[]): void {
  registerTrustedBox(block.h);
  if (boxes) for (let i = 0; i < boxes.length; i++) registerTrustedBox(boxes[i]);
  aotLazyBlocks.set(id, block);
}

/** Register bundler-splittable dynamic `import()` loaders for `<if lazy>` regions. */
export function _rll(map: Readonly<Record<string, () => Promise<{ register(): void }>>>): void {
  for (const id of Object.keys(map)) aotLazyLoaders.set(id, map[id]);
}

/** Synchronously look up an already-registered `<if lazy>` block descriptor. */
export function _glz(id: string): AotBlockSpec | undefined {
  return aotLazyBlocks.get(id);
}

/** Load and register an `<if lazy>` region module on demand, deduplicating concurrent calls. */
export function loadAotLazyBlock(id: string): Promise<AotBlockSpec | undefined> {
  const ready = aotLazyBlocks.get(id);
  if (ready) return Promise.resolve(ready);
  const inflight = aotLazyPending.get(id);
  if (inflight) return inflight;
  const loader = aotLazyLoaders.get(id);
  if (!loader) return Promise.resolve(undefined);
  const pending = Promise.resolve()
    .then(() => loader())
    .then((mod) => {
      mod?.register();
      return aotLazyBlocks.get(id);
    })
    .finally(() => {
      aotLazyPending.delete(id);
    });
  aotLazyPending.set(id, pending);
  return pending;
}
let onAotRegistered: ((tag: string, spec: AotComponentSpec) => void) | undefined;
let onAotStyles: ((styles: ComponentStyles) => void) | undefined;

export function connectAotRegistry(
  onSpec: (tag: string, spec: AotComponentSpec) => void,
  onStyles: (styles: ComponentStyles) => void,
): void {
  onAotRegistered = onSpec;
  onAotStyles = onStyles;
  if (pendingAotStyles) {
    const queued = pendingAotStyles;
    pendingAotStyles = undefined;
    for (let i = 0; i < queued.length; i++) onStyles(queued[i]);
  }
}

export function buildMismatch(): never {
  fail(
    typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
      ? 'Resources use different builds. Reload the document.'
      : 'Invalid.',
  );
}

/** Register compiled AOT component specs, optional stylesheet catalog, and optional buildId. */
export function registerAotTemplates(
  templates: Readonly<Record<string, AotComponentSpec>>,
  componentStyles?: ComponentStyles,
  buildId?: string,
): void {
  if (typeof buildId === 'string' && buildId && typeof window < 'u') {
    const prev = window.__webui?.buildId;
    if (prev && prev !== buildId) buildMismatch();
    if (!prev) (window.__webui ??= {}).buildId = buildId;
  }
  if (componentStyles) {
    if (onAotStyles) onAotStyles(componentStyles);
    else (pendingAotStyles ??= []).push(componentStyles);
  }
  for (const tag of Object.keys(templates)) {
    const spec = templates[tag];
    registerTrustedBox(spec.r.h);
    if (spec.bs) for (let i = 0; i < spec.bs.length; i++) registerTrustedBox(spec.bs[i]);
    aotRegistry.set(tag, spec);
    onAotRegistered?.(tag, spec);
  }
}

/** Unique sentinel for uncached SSR slots (distinct from `undefined` and `null`). */
export const _U: unique symbol = Symbol('u');

export const EMPTY: never[] = [];

/** Shared single-key state hook interoperable with interpreted `TemplateElement`. */
export const WEBUI_SET_STATE_KEY = Symbol.for('microsoft.webui.setStateKey');

const registeredBoxes = new WeakSet<AotHtmlBox>();
const HTML_NS = 'http://www.w3.org/1999/xhtml';
const MATH_NS = 'http://www.w3.org/1998/Math/MathML';
const HTML_ENC = 'text/html';
const XHTML_ENC = 'application/xhtml+xml';
const tplCache = new WeakMap<AotHtmlBox, DocumentFragment>();
let foreignCache: WeakMap<AotHtmlBox, [string, string, boolean, DocumentFragment][]> | undefined;

/** Freeze and register a compiler-emitted static HTML box with the `'webui'` Trusted Types policy. */
export function registerTrustedBox(box: AotHtmlBox): void {
  if (!registeredBoxes.has(box)) {
    registeredBoxes.add(box);
    Object.freeze(box);
    if (typeof window < 'u') registerTrustedTemplateBlock(box);
  }
}

function hasHtmlEncoding(ctx: Element): boolean {
  const e = ctx.namespaceURI === MATH_NS && ctx.localName === 'annotation-xml'
    ? ctx.getAttribute('encoding')?.toLowerCase()
    : '';
  return e === HTML_ENC || e === XHTML_ENC;
}

function getTplFrag(box: AotHtmlBox, ctx?: Element): DocumentFragment {
  const ns = ctx && !(ctx instanceof HTMLElement) ? ctx.namespaceURI : null;
  if (!ns || ns === HTML_NS) {
    let frag = tplCache.get(box);
    if (!frag) {
      const tpl = document.createElement('template');
      setTemplateContent(tpl, box);
      tplCache.set(box, frag = tpl.content);
    }
    return frag;
  }
  const tag = ctx!.localName;
  const htmlEnc = hasHtmlEncoding(ctx!);
  const list = foreignCache?.get(box);
  const hit = list?.find((e) => e[0] === ns && e[1] === tag && e[2] === htmlEnc);
  if (hit) return hit[3];
  const tpl = document.createElement('template');
  const frag = tpl.content;
  const wrap = frag.ownerDocument.createElementNS(ns, tag);
  if (htmlEnc) wrap.setAttribute('encoding', HTML_ENC);
  setTemplateContent(wrap, box);
  while (wrap.firstChild) frag.appendChild(wrap.firstChild);
  const entry: [string, string, boolean, DocumentFragment] = [ns, tag, htmlEnc, frag];
  if (list) list.push(entry);
  else (foreignCache ??= new WeakMap()).set(box, [entry]);
  return frag;
}

/** Build a pre-wired single-root prototype `Element` for a fast leaf `<for>` row. */
export function _el(
  box: AotHtmlBox,
  ops: readonly number[],
  txSlots: readonly number[],
): Element {
  const el = document.importNode(getTplFrag(box), true).firstElementChild!;
  if (txSlots.length > 0) {
    const slots = new Array<Element>(ops.length + 1);
    slots[0] = el;
    for (let i = 0; i < ops.length; i++) {
      const op = ops[i];
      slots[i + 1] = (op < 0 ? slots[~op].nextElementSibling : slots[op].firstElementChild)!;
    }
    for (let i = 0; i < txSlots.length; i++) {
      const p = slots[txSlots[i]];
      p.insertBefore(document.createTextNode(''), p.firstChild);
    }
  }
  return el;
}

/** Cold SSR element walker for fast leaf `<for>` row hydration. */
export function _wl(marker: Node, ops: readonly number[]): Element[] | null {
  const root = _ne(marker);
  if (!root) return null;
  const slots = new Array<Element>(ops.length + 1);
  slots[0] = root;
  for (let i = 0; i < ops.length; i++) {
    const op = ops[i];
    const next = op < 0 ? slots[~op].nextElementSibling : slots[op].firstElementChild;
    if (!next) return null;
    slots[i + 1] = next;
  }
  return slots;
}

/** Clone a general block's static HTML into `doc`, preserving foreign SVG/MathML context. */
export function _clf(
  box: AotHtmlBox,
  doc: Document,
  container: (ParentNode & Node) | null,
  hasCE: number,
): DocumentFragment | Element {
  const ctx = container && container.nodeType === 1 ? (container as Element) : undefined;
  const ns = ctx && !(ctx instanceof HTMLElement) ? ctx.namespaceURI : null;
  let staging: DocumentFragment | Element;
  if (!ns || ns === HTML_NS) {
    staging = doc.importNode(getTplFrag(box), true);
  } else {
    const wrap = doc.createElementNS(ns, ctx!.localName);
    if (hasHtmlEncoding(ctx!)) wrap.setAttribute('encoding', HTML_ENC);
    wrap.appendChild(doc.importNode(getTplFrag(box, ctx), true));
    staging = wrap;
  }
  if (hasCE) customElements.upgrade(staging);
  return staging;
}

let hydrateViewHook: ((view: AotView) => void) | undefined;

export function setHydrateViewHook(fn: ((view: AotView) => void) | undefined): void {
  hydrateViewHook = fn;
}

/** Create a fixed-shape `AotView` with exact-sized arrays (no V8 push over-allocation). */
export function _vw(
  container: (ParentNode & Node) | null,
  scope: AotScope | undefined,
  parent: AotView | undefined,
  targetCount: number,
  condCount: number,
  repeatCount: number,
  up: AotPatchFn,
): AotView {
  const view: AotView = {
    p: parent,
    c: container,
    n: EMPTY,
    s: scope,
    t: targetCount ? new Array<Node | undefined>(targetCount) : EMPTY,
    cd: condCount ? new Array<AotView | Comment | undefined>(condCount) : EMPTY,
    rp: repeatCount ? new Array<AotRepeat>(repeatCount) : EMPTY,
    up,
  };
  if (hydrateViewHook) hydrateViewHook(view);
  return view;
}

/** WebUI condition truthiness (empty arrays and plain objects are falsy). */
export function _t(value: unknown): boolean {
  if (!value) return false;
  if (Array.isArray(value)) return value.length > 0;
  if (typeof value === 'object') {
    for (const _ in value as Record<string, unknown>) return true;
    return false;
  }
  return true;
}

/** Collect all Element descendants of `root` in pre-order (index 0 = `root`). */
function collectTemplateElements(root: Node): Node[] {
  const out: Node[] = [root];
  const stack: Node[] = [];
  for (let child = root.lastChild; child; child = child.previousSibling) {
    if (child.nodeType === 1) stack.push(child);
  }
  while (stack.length > 0) {
    const el = stack.pop()!;
    out.push(el);
    for (let child = el.lastChild; child; child = child.previousSibling) {
      if (child.nodeType === 1) stack.push(child);
    }
  }
  return out;
}

/** UTF-8 byte length matching Rust `str::len()` for string `.length` bindings. */
export function _ul(value: string): number {
  let bytes = value.length;
  let point: number | undefined;
  for (let i = 0; (point = value.codePointAt(i)) !== undefined; i++) {
    if (point >= 0x80) bytes += point < 0x800 ? 1 : 2;
    if (point >= 0x10000) i++;
  }
  return bytes;
}

/** Coerce a binding value to text (`null`/`undefined` -> `""`). */
export function _s(value: unknown): string {
  return value == null ? '' : String(value);
}

/** Resolve a root key on host when template-only state (`$ts`) is present. */
export function _r(host: AotHost, key: string): unknown {
  const ts = host.$ts;
  return ts && Object.hasOwn(ts, key) && !host.$a(key)
    ? ts[key]
    : (host as unknown as Record<string, unknown>)[key];
}

/** Resolve a dynamic scope root across linked `AotScope` frames, falling back to host. */
export function _rs(host: AotHost, scope: AotScope | undefined, key: string): unknown {
  for (let cur = scope; cur; cur = cur.p) {
    if (cur.n === key) return cur.v;
  }
  return host.$ts ? _r(host, key) : (host as unknown as Record<string, unknown>)[key];
}

/** Check whether all frames in `scope` have known state. */
export function _sk(scope: AotScope | undefined): boolean {
  for (let cur = scope; cur; cur = cur.p) {
    if (cur.k === false) return false;
  }
  return true;
}

/** Check whether `path` is backed by known state in `scope` or `host`. */
export function _hs(host: AotHost, scope: AotScope | undefined, path: PathSpec): boolean {
  return host.$k(path, scope);
}

/** Patch a `Text` node only when its string content changed. */
export function _pt(node: Node | undefined, value: string): void {
  if (node && (node as CharacterData).data !== value) {
    (node as CharacterData).data = value;
  }
}

/** Leaf-row text slot patcher (handles uncached SSR sentinel `_U`), returning new cache value. */
export function _lt(node: CharacterData, raw: unknown, prev: unknown): unknown {
  if (typeof raw === 'string') {
    if (typeof prev === 'string') {
      if (prev !== raw) node.data = raw;
      return raw;
    }
    if (node.data !== raw) node.data = raw;
    return raw;
  }
  const q = raw == null || typeof raw !== 'object' ? raw : _U;
  if (q === _U || !Object.is(prev, q)) {
    const s = raw == null ? '' : String(raw);
    if (node.data !== s) node.data = s;
  }
  return q;
}

/** Leaf-row string attribute patcher (handles uncached SSR sentinel `_U`). */
export function _la(el: Element, name: string, raw: unknown, str: string, prev: unknown): void {
  if (raw == null) {
    if (prev !== _U || el.hasAttribute(name)) el.removeAttribute(name);
  } else if (prev !== _U || el.getAttribute(name) !== str) {
    el.setAttribute(name, str);
  }
}

/** Leaf-row boolean attribute patcher (handles uncached SSR sentinel `_U`). */
export function _lb(el: Element, name: string, val: boolean, prev: unknown): void {
  if (prev !== _U || el.hasAttribute(name) !== val) {
    if (val) el.setAttribute(name, '');
    else el.removeAttribute(name);
  }
}

/** Cacheable primitive value or `_U` sentinel for non-null objects. */
export function _pr(v: unknown): unknown {
  return v == null || typeof v !== 'object' ? v : _U;
}

/** Patch a string attribute (`null`/`undefined` removes it). */
export function _sa(node: Node | undefined, name: string, value: unknown): void {
  const el = node as Element | undefined;
  if (!el) return;
  const text = value == null ? null : String(value);
  if (el.getAttribute(name) === text) return;
  if (isUnupgradedCustomElement(el)) {
    queuePendingParentAttr(el, name);
  }
  if (text === null) el.removeAttribute(name);
  else el.setAttribute(name, text);
}

/** Patch a boolean attribute (`?attr`). */
export function _sb(node: Node | undefined, name: string, value: boolean): void {
  const el = node as Element | undefined;
  if (!el || el.hasAttribute(name) === value) return;
  if (isUnupgradedCustomElement(el)) {
    queuePendingParentAttr(el, name);
  }
  if (value) el.setAttribute(name, '');
  else el.removeAttribute(name);
}

/** Patch a native live property (`:value`, `:checked`, `:selected`) with form-edit preservation. */
export function _sp(host: AotHost, node: Node | undefined, name: string, value: unknown): void {
  const el = node as (Element & Record<string, unknown>) | undefined;
  if (!el || el[name] === value) return;
  if (
    (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 32))
    && shouldPreserveFormEdit(host, el, name)
  ) return;
  el[name] = value;
}

export interface PendingParentState {
  s?: Record<string, unknown>;
  d?: Record<string, unknown>;
  a?: Set<string>;
}

const pendingParentState = new WeakMap<Element, PendingParentState>();
let isKnownWebUITag: ((tag: string) => boolean) | undefined;

export function setKnownTagChecker(fn: (tag: string) => boolean): void {
  isKnownWebUITag = fn;
}

function isUnupgradedCustomElement(el: Element): boolean {
  const tag = el.localName;
  if (!tag.includes('-') || WEBUI_SET_STATE_KEY in el) return false;
  const ctor = customElements.get(tag);
  return ctor
    ? WEBUI_SET_STATE_KEY in (ctor.prototype as object)
    : !!(isKnownWebUITag?.(tag) || window.__webui?.templates?.[tag]);
}

function queuePendingParentAttr(el: Element, name: string): void {
  let pending = pendingParentState.get(el);
  if (!pending) pendingParentState.set(el, pending = {});
  blockRenderWork(
    el,
    typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
      ? 'the component has not upgraded'
      : 'blocked',
  );
  (pending.a ??= new Set()).add(name);
}

export function queuePendingParentState(
  el: Element,
  name: string,
  value: unknown,
  replay: boolean,
): void {
  let pending = pendingParentState.get(el);
  if (!pending) pendingParentState.set(el, pending = {});
  if (replay) {
    blockRenderWork(
      el,
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? 'the component definition has not loaded'
        : 'blocked',
    );
  }
  (pending[replay ? 'd' : 's'] ??= Object.create(null) as Record<string, unknown>)[name] = value;
}

export function takePendingParentState(el: Element): PendingParentState | undefined {
  const pending = pendingParentState.get(el);
  if (pending) pendingParentState.delete(el);
  return pending;
}

export function peekPendingParentState(el: Element): PendingParentState | undefined {
  return pendingParentState.get(el);
}

/** Patch a complex `:prop` binding on a child element (interoperable with `TemplateElement`). */
export function _sc(
  node: Node | undefined,
  name: string,
  value: unknown,
  replay: boolean,
): void {
  const el = node as (Element & Record<string | symbol, unknown>) | undefined;
  if (!el) return;
  const setKey = el[WEBUI_SET_STATE_KEY];
  if (typeof setKey === 'function') {
    if (!el['$h'] && !el['$hydrated'] && !el['$mp'] && (!replay || !el.isConnected)) {
      const pu = replay && (el['$pu'] as Record<string, unknown> | undefined);
      if (pu && name in pu) {
        pu[name] = value;
        return;
      }
      queuePendingParentState(el, name, value, replay);
      return;
    }
    if ((setKey as (k: string, v: unknown) => boolean).call(el, name, value)) {
      if (!batchingRender) (el[FLUSH_UPDATES] as (() => void) | undefined)?.();
      return;
    }
  } else if (isUnupgradedCustomElement(el)) {
    if (replay) delete el[name];
    queuePendingParentState(el, name, value, replay);
    return;
  }
  el[name] = value;
}

/** Patch a raw HTML (`{{{...}}}`) comment-bounded range or raw-text element node (Trusted Types enforced by browser). */
export function _raw(
  startNode: Node | undefined,
  state: AotRawState | undefined,
  value: string,
  ownerView: AotView,
): void {
  if (!startNode) return;
  if (!state) {
    if (startNode.nodeType === 3 && (startNode as CharacterData).data !== value) {
      (startNode as CharacterData).data = value;
    }
    return;
  }
  if (state.v === value) return;
  const start = startNode as Comment;
  const end = state.e;
  const range = document.createRange();
  range.setStartAfter(start);
  range.setEndBefore(end);
  const frag = value ? range.createContextualFragment(value) : undefined;
  const prev = renderWork?.m(start, end);
  try {
    range.deleteContents();
  } finally {
    renderWork?.u(prev);
  }
  const container = start.parentNode;
  const rawNodes = container === ownerView.c ? (frag ? _cn(frag) : EMPTY) : undefined;
  if (frag) range.insertNode(frag);
  if (rawNodes) {
    for (let cur: AotView | undefined = ownerView; cur && cur.c === container; cur = cur.p) {
      const nodes = cur.n;
      const si = nodes.indexOf(start);
      const ei = nodes.indexOf(end, si + 1);
      if (si >= 0 && ei > si) {
        nodes.splice(si + 1, ei - si - 1, ...rawNodes);
      }
    }
  }
  state.v = value;
}

function handleAotEvent(this: AotListener, event: Event): void {
  const { o, m, d, s } = this;
  if (d === 0) m.call(o);
  else if (d === 1) m.call(o, event);
  else d(o, m, event, s);
}

/** Attach a zero-closure `EventListenerObject` listener and track it on `view` for teardown. */
export function _ev(
  host: AotHost,
  view: AotView,
  target: Node | EventTarget | undefined,
  eventName: string,
  handlerName: string,
  dispatcher: AotListener['d'],
  flags: number,
  scope: AotScope | undefined,
  slot?: number,
): void {
  if (!target) return;
  if (target !== host && (target as Node).nodeType !== 1) return;
  const method = (host as unknown as Record<string, unknown>)[handlerName];
  if (typeof method !== 'function') return;
  const capture = !!(flags & 1);
  const listener: AotListener = {
    o: host,
    t: target,
    e: eventName,
    c: capture,
    m: method as (...args: unknown[]) => unknown,
    d: dispatcher,
    s: scope,
    handleEvent: handleAotEvent,
  };
  target.addEventListener(
    eventName,
    listener,
    flags & 2 ? { capture, passive: true } : capture || undefined,
  );
  if (slot !== undefined) {
    (view.ls as AotListener[])[slot] = listener;
    return;
  }
  const existing = view.ls;
  if (!existing) view.ls = listener;
  else if (Array.isArray(existing)) existing.push(listener);
  else view.ls = [existing, listener];
}

// ── Cross-realm ShadowRoot-safe focus & moveBefore ──────────────────

function deepActiveElement(doc: Document | null): Element | null {
  let active: Element | null = doc?.activeElement ?? null;
  while (active?.shadowRoot?.activeElement) active = active.shadowRoot.activeElement;
  return active;
}

function containsAcrossShadow(ancestor: Node, descendant: Node | null): boolean {
  for (
    let cur = descendant;
    cur;
    cur = cur.parentNode ?? (cur.nodeType === 11 ? (cur as ShadowRoot).host : null)
  ) {
    if (cur === ancestor) return true;
  }
  return false;
}

/** Progressive `ParentNode.prototype.moveBefore()` with focus-preserving `insertBefore` fallback. */
export function _mv(container: ParentNode & Node, node: Node, ref: Node | null): void {
  if (node === ref || (node.parentNode === container && node.nextSibling === ref)) return;
  const connected = node.isConnected;
  const mb = connected && container.isConnected
    && (container as ParentNode & { moveBefore?: (n: Node, r: Node | null) => void }).moveBefore;
  if (typeof mb === 'function') {
    try {
      mb.call(container, node, ref);
      return;
    } catch { /* fall through to insertBefore */ }
  }
  const doc = connected && node.nodeType === 1 ? node.ownerDocument : null;
  const active = doc && deepActiveElement(doc);
  const keep = active && containsAcrossShadow(node, active) ? active : null;
  container.insertBefore(node, ref);
  if (keep?.isConnected && deepActiveElement(doc) !== keep) {
    (keep as HTMLElement).focus?.({ preventScroll: true });
  }
}

// ── DOM & SSR Hydration Helpers ─────────────────────────────────────

export const _els = collectTemplateElements;

export function _ssi(
  shape: readonly number[],
  root: Node,
  need: number,
  first: ChildNode | null,
  end: Node | null,
) {
  const idx = buildSSRIndex(shape, root, need, first, end);
  return { e: idx.elements, c: idx.conds, r: idx.repeats, w: idx.raws };
}

/** First non-style-resource element child starting from `rs?.nextSibling ?? root.firstChild`. */
export function _fc(root: Node | null | undefined, rangeStart?: Node): Element | null {
  if (!root) return null;
  let node: ChildNode | null = rangeStart ? rangeStart.nextSibling : root.firstChild;
  while (node) {
    if (node.nodeType === 1 && !isComponentStyleResourceMarker(node as Element)) {
      return node as Element;
    }
    node = node.nextSibling;
  }
  return null;
}

/** Next non-style-resource element sibling after `el` (skips link/style/importmap markers). */
export function _ns(el: Element | null | undefined): Element | null {
  let node: Element | null = el ? el.nextElementSibling : null;
  while (node) {
    if (!isComponentStyleResourceMarker(node)) return node;
    node = node.nextElementSibling;
  }
  return null;
}

/** First element sibling strictly after `marker` (for SSR leaf `<for>` rows). */
export function _ne(marker: Node): Element | null {
  let node: ChildNode | null = marker.nextSibling;
  while (node) {
    if (node.nodeType === 1) return node as Element;
    node = node.nextSibling;
  }
  return null;
}

/** Adopt or insert an escaped Text node bounded by an optional following marker or successor. */
export function _ft(
  parent: Node,
  successor = 0,
  rangeStart?: Node,
  rangeEnd: Node | null = null,
  marker?: Node | null,
): Text {
  const insertRef = marker?.parentNode === parent
    ? marker
    : successor
      ? findByOrdinal(
        parent,
        (successor & 3) < 2 ? 1 : (successor & 3) === 2 ? 3 : 8,
        successor >> 2,
        rangeStart ? rangeStart.nextSibling : parent.firstChild,
        rangeEnd,
      )
      : null;
  const before = insertRef ?? rangeEnd;
  let prev = before ? before.previousSibling : parent.lastChild;
  if (prev?.nodeType === 8 && !(prev as Comment).data && prev.previousSibling?.nodeType === 3) {
    prev = prev.previousSibling;
  }
  return prev?.nodeType === 3
    ? (prev as Text)
    : parent.insertBefore((parent.ownerDocument ?? document).createTextNode(''), before);
}

/** Snapshot child nodes into an exact-sized array (no over-allocation). */
export function _cn(parent: Node): Node[] {
  let node = parent.firstChild;
  if (!node) return EMPTY;
  if (!node.nextSibling) return [node];
  let count = 0;
  for (let cur: ChildNode | null = node; cur; cur = cur.nextSibling) count++;
  const out = new Array<Node>(count);
  for (let i = 0; node; node = node.nextSibling) out[i++] = node;
  return out;
}

let deferStaleHook: ((stale: Node[]) => void) | undefined;

export function setDeferStaleHook(fn: ((stale: Node[]) => void) | undefined): void {
  deferStaleHook = fn;
}

/** Remove all collected stale SSR markers (deferred until iterative root hydration succeeds). */
export function _rm(stale: Node[]): void {
  if (deferStaleHook) {
    deferStaleHook(stale);
    return;
  }
  for (let i = 0; i < stale.length; i++) {
    stale[i].parentNode?.removeChild(stale[i]);
  }
}

/** Insert a fallback Comment anchor during SSR hydration when a marker was absent. */
export function hydrateFallbackAnchor(
  doc: Document,
  elements: readonly (Node | undefined)[],
  root: Node,
  rangeStart: Node | undefined,
  rangeEnd: Node | null,
  parentIdx: number,
  beforeIdx: number,
): Comment {
  const parent = elements[parentIdx] ?? root;
  const isRoot = parent === root;
  return parent.insertBefore(
    doc.createComment(''),
    rangeChildAt(
      isRoot && rangeStart ? rangeStart.nextSibling : parent.firstChild,
      isRoot ? rangeEnd : null,
      beforeIdx,
    ),
  );
}

/** Remove owned nodes with render-completion & inline-style-harvest notifications. */
export function removeNodes(nodes: readonly Node[]): void {
  if (typeof window < 'u') window.__webuiCaptureStyles?.(nodes);
  for (let i = 0; i < nodes.length; i++) {
    const node = nodes[i];
    const prev = renderWork?.m(node, undefined);
    try {
      node.parentNode?.removeChild(node);
    } finally {
      renderWork?.u(prev);
    }
  }
}

export function withRenderRemoval(start: Node, end: Node | null | undefined, fn: () => void): void {
  const prev = renderWork?.m(start, end);
  try {
    fn();
  } finally {
    renderWork?.u(prev);
  }
}

export { dotWalk };
