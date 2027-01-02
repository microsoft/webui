// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Core DOM, Trusted Types, value-resolution, attribute/property patching,
 * event dispatch, and SSR hydration helpers for Build-time AOT Client JS.
 */

import {
  buildSSRIndexAot,
  findByOrdinal,
  rangeChildAt,
} from './markers.js';
import { dotWalk } from './path.js';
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
import { i18nBoxInitHook } from './i18n-contract.js';
import { aotUpgradeDeferHook, lazyAotEngine, setLazyStylesSink } from './lazy-contract.js';
export { aotRegistry };
export let pendingAotStyles: ComponentStyles[] | undefined;
let onAotRegistered: ((tag: string, spec: AotComponentSpec) => void) | undefined;
let onAotStyles: ((styles: ComponentStyles, deferLinks?: boolean) => void) | undefined;

export function connectAotRegistry(
  onSpec: (tag: string, spec: AotComponentSpec) => void,
  onStyles: (styles: ComponentStyles, deferLinks?: boolean) => void,
): void {
  onAotRegistered = onSpec;
  onAotStyles = onStyles;
  if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 128)) {
    setLazyStylesSink(onStyles);
  }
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

export function sameBuildId(a: string, b: string): boolean {
  return a === b || (
    (a.length === 23 ? b.startsWith(a) : b.length === 23 && a.startsWith(b))
    && a.startsWith('sha256:')
  );
}

function checkBuildId(buildId?: string): void {
  if (typeof buildId === 'string' && buildId && typeof window < 'u') {
    const prev = window.__webui?.buildId;
    if (prev && !sameBuildId(prev, buildId)) buildMismatch();
    if (!prev) (window.__webui ??= {}).buildId = buildId;
  }
}

function applyAotStyles(componentStyles: ComponentStyles): void {
  const deferLinks = (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 128) !== 0)
    && !!lazyAotEngine?.d();
  if (deferLinks) lazyAotEngine!.r(componentStyles);
  if (onAotStyles) onAotStyles(componentStyles, deferLinks);
  else (pendingAotStyles ??= []).push(componentStyles);
}

function registerOneAot(tag: string, spec: AotComponentSpec): void {
  if ((spec.dk as unknown) === 1) (spec as { dk?: readonly string[] }).dk = spec.tr;
  registerTrustedBox(spec.r.h);
  const bs = spec.bs;
  if (bs) for (let j = 0; j < bs.length; j++) registerTrustedBox(bs[j]);
  aotRegistry.set(tag, spec);
  onAotRegistered?.(tag, spec);
}

/** Batch multiple AOT component registrations so upgrades run once all specs are registered. */
export function _rb(fn: () => void): void {
  aotUpgradeDeferHook?.(1);
  try {
    fn();
  } finally {
    aotUpgradeDeferHook?.(-1);
  }
}

let emptySpec: AotComponentSpec | undefined;

/** Compact shared registration for empty static-host placeholder components (`th: 1, nb: 1`). */
export function _re(tag: string, buildId?: string): void {
  if (!emptySpec) {
    const box: AotHtmlBox = { h: '' };
    const noop = (): void => {};
    emptySpec = {
      r: {
        h: box,
        m: (h, s, pr, ct) => _vw(_clf(box, h.ownerDocument, ct, 0), s, pr, 0, 0, 0, noop),
        y: (_h, rt, s) => _vw(rt as ParentNode & Node, s, void 0, 0, 0, 0, noop),
        p: noop,
        e: 1,
      },
      th: 1,
      nb: 1,
      bs: [box],
    };
  }
  _r1(tag, emptySpec, void 0, buildId);
}

/** Compact Link-mode `ComponentStyles` builder for inlined component/lazy style closures. */
export function _cl(
  owner: string,
  entries: readonly (string | 0 | readonly (string | readonly string[])[])[],
): ComponentStyles {
  const resources: ComponentStyles['resources'] = Object.create(null);
  const closure: string[] = [];
  for (let i = 0; i < entries.length; ) {
    const f = entries[i++];
    const tuple = Array.isArray(f);
    const id = ((tuple ? f[0] : f) || owner) as string;
    const href = (tuple ? f[1] : entries[i++]) as string;
    const next = entries[i];
    const members = (
      tuple
        ? f[2]
        : Array.isArray(next) && !Array.isArray(next[2])
          ? entries[i++]
          : void 0
    ) as string[] | undefined;
    resources[id] = members ? { kind: 'link', href, members } : { kind: 'link', href };
    closure.push(id);
  }
  return { version: 1, strategy: 'link', resources, closures: { [owner]: closure } };
}

/** Zero-wrapper single-component registration emitted by `aot/components/*.client.mjs`. */
export function _r1(
  tag: string,
  spec: AotComponentSpec,
  componentStyles?: ComponentStyles | 0,
  buildId?: string,
): void {
  checkBuildId(buildId);
  if (aotRegistry.get(tag) === spec) return;
  if (componentStyles) applyAotStyles(componentStyles);
  registerOneAot(tag, spec);
}

/** Register compiled AOT component specs, optional stylesheet catalog, and optional buildId. */
export function registerAotTemplates(
  templates: Readonly<Record<string, AotComponentSpec>>,
  componentStyles?: ComponentStyles,
  buildId?: string,
): void {
  checkBuildId(buildId);
  const keys = Object.keys(templates);
  if (keys.length && keys.every((k) => aotRegistry.get(k) === templates[k])) return;
  if (componentStyles) applyAotStyles(componentStyles);
  for (let i = 0; i < keys.length; i++) registerOneAot(keys[i], templates[keys[i]]);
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
const tplCache = new Map<AotHtmlBox, DocumentFragment>();
let foreignCache: Map<AotHtmlBox, [string, string, boolean, DocumentFragment][]> | undefined;
let tplVisDoc: Document | undefined;

const onTplVis = (): void => {
  if (tplVisDoc?.visibilityState === 'hidden') clearTplCache();
};

function armTplVis(): void {
  if (typeof document > 'u' || tplVisDoc === document) return;
  tplVisDoc?.removeEventListener?.('visibilitychange', onTplVis);
  tplVisDoc = document;
  document.addEventListener?.('visibilitychange', onTplVis);
}

function disarmTplVis(): void {
  if (!tplVisDoc) return;
  tplVisDoc.removeEventListener?.('visibilitychange', onTplVis);
  tplVisDoc = undefined;
}

/** Return the current number of cached parsed `<template>` `DocumentFragment` entries. */
export function getTplCacheSize(): number {
  return tplCache.size + (foreignCache?.size ?? 0);
}

/** Evict all cached parsed `<template>` `DocumentFragment`s (re-parsed on demand if mounted again). */
export function clearTplCache(): number {
  const count = tplCache.size + (foreignCache?.size ?? 0);
  tplCache.clear();
  foreignCache?.clear();
  foreignCache = undefined;
  disarmTplVis();
  return count;
}

/**
 * Evict cached parsed `<template>` `DocumentFragment`s for Route-GC / idle sweeps.
 *
 * When `liveTags` is provided, keeps cached fragments whose `AotHtmlBox` belongs
 * to a tag in `liveTags` and evicts all others; when omitted, clears every cached
 * fragment. Registered `aotRegistry` specs remain intact so revisited SPA routes
 * keep working without re-executing ES modules.
 */
export function collectAotTemplates(liveTags?: ReadonlySet<string>): number {
  if (!liveTags) return clearTplCache();
  if (!tplCache.size && !foreignCache?.size) return 0;
  const keep = new Set<AotHtmlBox>();
  for (const tag of liveTags) {
    const spec = aotRegistry.get(tag);
    if (!spec) continue;
    keep.add(spec.r.h);
    const bs = spec.bs;
    if (bs) for (let i = 0; i < bs.length; i++) keep.add(bs[i]);
  }
  let evicted = 0;
  for (const box of tplCache.keys()) {
    if (!keep.has(box)) { tplCache.delete(box); evicted++; }
  }
  if (foreignCache) {
    for (const box of foreignCache.keys()) {
      if (!keep.has(box)) { foreignCache.delete(box); evicted++; }
    }
    if (!foreignCache.size) foreignCache = undefined;
  }
  if (!tplCache.size && !foreignCache) disarmTplVis();
  return evicted;
}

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

const capSet = <K, V>(m: Map<K, V>, k: K, v: V, max: number): V => {
  if (m.size > max) m.delete(m.keys().next().value!);
  m.set(k, v);
  return v;
};

/** Evict a single cached `AotHtmlBox` fragment (used when `collectI18n` invalidates prototypes). */
export function evictTplBox(box: AotHtmlBox): void {
  tplCache.delete(box);
  if (foreignCache) {
    foreignCache.delete(box);
    if (!foreignCache.size) foreignCache = undefined;
  }
  if (!tplCache.size && !foreignCache) disarmTplVis();
}

function initTplFrag(box: AotHtmlBox, frag: DocumentFragment): void {
  const init = box.i;
  if (!init) return;
  if (i18nBoxInitHook) i18nBoxInitHook(box, frag, init);
  else init(frag);
}

function getTplFrag(box: AotHtmlBox, ctx?: Element): DocumentFragment {
  const ns = ctx && !(ctx instanceof HTMLElement) ? ctx.namespaceURI : null;
  if (!ns || ns === HTML_NS) {
    let frag = tplCache.get(box);
    if (!frag) {
      const tpl = document.createElement('template');
      setTemplateContent(tpl, box);
      frag = tpl.content;
      if (box.i) initTplFrag(box, frag);
      capSet(tplCache, box, frag, 63);
      armTplVis();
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
  if (box.i) initTplFrag(box, frag);
  const entry: [string, string, boolean, DocumentFragment] = [ns, tag, htmlEnc, frag];
  if (list) list.push(entry);
  else capSet(foreignCache ??= new Map(), box, [entry], 15);
  armTplVis();
  return frag;
}

/** Build a pre-wired single-root prototype `Element` for a fast leaf `<for>` row. */
export function _el(
  box: AotHtmlBox,
  ops?: readonly number[],
  txSlots?: readonly number[],
): Element {
  const el = document.importNode(getTplFrag(box), true).firstElementChild!;
  if (txSlots?.length) {
    const slots = new Array<Element>(ops!.length + 1);
    slots[0] = el;
    for (let i = 0; i < ops!.length; i++) {
      const op = ops![i];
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
    staging = box.h ? doc.importNode(getTplFrag(box), true) : doc.createDocumentFragment();
  } else {
    const wrap = doc.createElementNS(ns, ctx!.localName);
    if (hasHtmlEncoding(ctx!)) wrap.setAttribute('encoding', HTML_ENC);
    if (box.h) wrap.appendChild(doc.importNode(getTplFrag(box, ctx), true));
    staging = wrap;
  }
  if (hasCE && box.h) customElements.upgrade(staging);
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

/** UTF-8 byte length for strings or `.length` for objects/arrays (`undefined` otherwise). */
export function _ul(value: unknown): number | undefined {
  if (value == null) return void 0;
  if (typeof value === 'object') return (value as { length?: number }).length;
  if (typeof value !== 'string') return void 0;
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

/** Guard an arbitrary value to a non-null object (returns `undefined` for primitives/nullish). */
export const _ob = (v: unknown): Record<string, unknown> | undefined =>
  v != null && typeof v === 'object' ? (v as Record<string, unknown>) : void 0;

/** Resolve a root key on host as an object (or `undefined` if primitive/nullish). */
export function _ro(host: AotHost, key: string): Record<string, unknown> | undefined {
  return _ob(_r(host, key));
}

/** Resolve a dynamic scope root across linked `AotScope` frames, falling back to host. */
export function _rs(host: AotHost, scope: AotScope | undefined, key: string): unknown {
  for (; scope; scope = scope.p) if (scope.n === key) return scope.v;
  return host.$ts ? _r(host, key) : (host as unknown as Record<string, unknown>)[key];
}

/** Resolve a dynamic scope root as an object (or `undefined` if primitive/nullish). */
export function _rso(host: AotHost, scope: AotScope | undefined, key: string): Record<string, unknown> | undefined {
  return _ob(_rs(host, scope, key));
}

/** Check whether all frames in `scope` have known state. */
export function _sk(scope: AotScope | undefined): boolean {
  for (; scope; scope = scope.p) if (scope.k === false) return false;
  return true;
}

/** Check whether `path` is backed by known state in `scope` or `host`. */
export function _hs(host: AotHost, scope: AotScope | undefined, path: PathSpec): boolean {
  return host.$k(path, scope);
}

/** Hoisted root known-ness check: `0` = unknown, `1` = known partial, `2` = known complete (or relaxed). */
export function _hk(host: AotHost, scope: AotScope | undefined, root: string): 0 | 1 | 2 {
  return !host.$k(root, scope) ? 0 : (host.$x || !host.$i(root, scope)) ? 2 : 1;
}

/** Own-property check for partial-root member guards matching `dotWalk(..., own = true)`. */
export function _ho(obj: Record<string, unknown> | undefined, prop: string): boolean {
  return obj != null && Object.hasOwn(obj, prop);
}

/** Patch a `Text` node only when its string content changed. */
export function _pt(node: Node | undefined, value: string): void {
  if (node && (node as CharacterData).data !== value) {
    (node as CharacterData).data = value;
  }
}

/** Leaf-row text slot patcher (handles `Text` nodes, sole-child `Element`s, and SSR `_U`). */
export function _lt(node: Node, raw: unknown, prev: unknown): unknown {
  const q = raw == null || typeof raw !== 'object' ? raw : _U;
  if (q === _U || !Object.is(prev, q)) {
    const s = typeof raw === 'string' ? raw : raw == null ? '' : String(raw);
    const fc = node.nodeType === 3 ? node : node.firstChild;
    if (fc && (fc === node || (fc.nodeType === 3 && !fc.nextSibling))) {
      if ((fc as CharacterData).data !== s) (fc as CharacterData).data = s;
    } else if (node.textContent !== s) {
      node.textContent = s;
    }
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
  if (!el || (name === 'value' && el.localName === 'input' && el.type === 'file') || el[name] === value) return;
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
    : !!(isKnownWebUITag?.(tag) || window.__webui?.staticHosts?.includes(tag));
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

function applyBinding(
  h: AotHost,
  t: readonly (Node | undefined)[],
  slot: number,
  op: number,
  attr: string,
  val: unknown,
): void {
  if (!op) _pt(t[slot], _s(val));
  else if (op === 1) _sa(t[slot], attr, val);
  else if (op === 2) _sb(t[slot], attr, _t(val));
  else if (op === 3) _sb(t[slot], attr, !_t(val));
  else if (op === 4) _sc(t[slot], attr, val, true);
  else if (op === 5) _sp(h, t[slot], attr, _s(val));
  else if (op === 6) _sp(h, t[slot], attr, _t(val));
  else _sp(h, t[slot], attr, !_t(val));
}

/** Tree-shakeable SSR hydration prime helper for simple single-root host `:prop` bindings (`spec[0] === _pr`). */
export function _pr(
  h: AotHost,
  v: AotView,
  s: AotScope | undefined,
  spec: readonly unknown[],
): void {
  for (let i = 1; i < spec.length; i += 3) {
    const sl = spec[i] as number;
    const nm = spec[i + 1] as string;
    const p = (spec[i + 2] || nm) as string;
    if (v.t[sl] && h.$k(p, s)) _sc(v.t[sl], nm, _r(h, p), false);
  }
}

/** Tree-shakeable `w-ref` + optional events wiring helper for `_db` blocks (`spec = [_wr, eventsOr0, elemIdx, refName, ...]`). */
export function _wr(
  h: AotHost,
  v: AotView,
  s: AotScope | undefined,
  rt: Node,
  e: readonly (Node | undefined)[] | null,
  spec: readonly unknown[],
  isRoot: number,
): void {
  const ev = spec[1] as readonly unknown[] | 0;
  if (ev) _evs(h, v, s, rt, e, ev);
  const rfs = isRoot ? void 0 : new Array<string | Node>(spec.length - 2);
  let k = 0;
  for (let i = 2; i < spec.length; i += 2) {
    const idx = spec[i] as number;
    const el = idx ? e?.[idx] : rt;
    if (el?.nodeType === 1) {
      const name = spec[i + 1] as string;
      (h as unknown as Record<string, unknown>)[name] = el;
      if (rfs) {
        rfs[k++] = name;
        rfs[k++] = el;
      }
    }
  }
  if (k) {
    rfs!.length = k;
    v.rf = rfs;
  }
}

/** Batch patch simple single-segment root bindings from a module-level descriptor table. */
export function _pb(
  h: AotHost,
  t: readonly (Node | undefined)[],
  s: AotScope | undefined,
  k: string | number | undefined,
  rk: boolean,
  d: readonly (number | string)[],
): void {
  const dk = typeof k === 'number' ? (h as unknown as { $s?: AotComponentSpec }).$s?.dk : void 0;
  for (let i = 0; i < d.length; ) {
    const a = d[i++];
    const root = (dk ? dk[a as number] : a) as string;
    const slot = d[i++] as number;
    const op = d[i++] as number;
    const attr = op ? (d[i++] as string) : '';
    if ((dk ? ((k as number) & (1 << (a as number))) : (k === void 0 || k === root)) && (!rk || _hs(h, s, root))) {
      const val = s
        ? _rs(h, s, root)
        : h.$ts
          ? _r(h, root)
          : (h as unknown as Record<string, unknown>)[root];
      if (!op) _pt(t[slot], _s(val));
      else applyBinding(h, t, slot, op, attr, val);
    }
  }
}

/** Batch patch simple 2-segment member bindings (`root.prop`, `prop !== "length"`) on a hoisted object. */
export function _po(
  h: AotHost,
  t: readonly (Node | undefined)[],
  o: Record<string, unknown> | undefined,
  u: 1 | 2,
  d: readonly (number | string)[],
): void {
  for (let i = 0; i < d.length; ) {
    const slot = d[i++] as number;
    const op = d[i++] as number;
    const prop = d[i++] as string;
    const attr = op ? (d[i++] as string) : '';
    if (u > 1 || (o != null && Object.hasOwn(o, prop))) {
      applyBinding(h, t, slot, op, attr, o?.[prop]);
    }
  }
}

/** Batch insert text (`0`), conditional (`1`), and repeat-anchor (`2`) placeholders in `_m`. */
export function _ms(
  v: AotView,
  doc: Document,
  els: readonly (Node | undefined)[] | null,
  root: Node,
  spec: readonly number[],
  ra?: Comment[],
): void {
  for (let i = 0; i < spec.length; ) {
    const pIdx = spec[i++];
    const before = spec[i++];
    let count = spec[i++];
    const p = pIdx ? els?.[pIdx] : root;
    if (!p) { i += count * 2; continue; }
    const ref = before ? p.childNodes[before] || null : p.firstChild;
    while (count--) {
      const kind = spec[i++];
      const idx = spec[i++];
      const n = kind ? doc.createComment('') : doc.createTextNode('');
      if (kind === 1) v.cd[idx] = n as Comment;
      else if (kind === 2) ra![idx] = n as Comment;
      else v.t[idx] = n;
      p.insertBefore(n, ref);
    }
  }
}

interface GlobalAotListener extends AotListener {
  /** Active DOM EventTarget (`ownerDocument` or `defaultView`), or `null` when detached/inert. */
  gt: EventTarget | null;
  /** Packed global flags: bit 1 = passive, bit 2 = document, bit 3 = window. */
  readonly gf: number;
  /** Invoked by `disposeView()` via `l.t.removeEventListener(l.e, l, l.c)`. */
  removeEventListener(): void;
}

let hostGlobals: WeakMap<AotHost, Set<GlobalAotListener>> | undefined;

function globalTarget(host: AotHost, gf: number): EventTarget | null {
  const doc = host.ownerDocument;
  return !doc ? null : gf & 8 ? doc.defaultView : doc;
}

function disposeGlobalListener(this: GlobalAotListener): void {
  if (this.gt) {
    this.gt.removeEventListener(this.e, this, this.c);
    this.gt = null;
  }
  const set = hostGlobals?.get(this.o);
  if (set) {
    set.delete(this);
    if (!set.size) {
      hostGlobals!.delete(this.o);
      this.o.$g = void 0;
    }
  }
}

function syncGlobalEv(this: AotHost): void {
  const set = hostGlobals?.get(this);
  if (!set) { this.$g = void 0; return; }
  const attach = this.isConnected;
  for (const l of set) {
    const next = attach ? globalTarget(this, l.gf) : null;
    if (l.gt !== next) {
      l.gt?.removeEventListener(l.e, l, l.c);
      l.gt = next;
      if (next) next.addEventListener(l.e, l, l.gf & 2 ? { capture: l.c, passive: true } : l.c || undefined);
    }
  }
}

function handleAotEvent(this: AotListener, event: Event): void {
  const { o, m, d, s } = this;
  if (d === 0) m.call(o);
  else if (d === 1) m.call(o, event);
  else if (typeof d === 'function') d(o, m, event, s);
  else if (Array.isArray(d)) m.apply(o, d.map((a) => (a === _U ? event : a)));
  else m.call(o, d);
}

/** Batch attach listeners from a compact flat descriptor `[targetIdx, ev, handler, disp, flags, ...]`. */
export function _evs(
  host: AotHost,
  view: AotView,
  scope: AotScope | undefined,
  root: Node,
  els: readonly (Node | undefined)[] | null,
  spec: readonly unknown[],
): void {
  const n = spec.length / 5;
  const single = n === 1;
  if (!single) view.ls = new Array<AotListener>(n);
  for (let i = 0, slot = 0; i < spec.length; i += 5, slot++) {
    const ti = spec[i] as number;
    _ev(
      host,
      view,
      ti < -1 ? void 0 : ti < 0 ? host : ti ? els?.[ti] : root,
      spec[i + 1] as string,
      spec[i + 2] as string,
      spec[i + 3] as AotListener['d'],
      (spec[i + 4] as number) | (ti < -1 ? (ti === -3 ? 8 : 4) : 0),
      scope,
      single ? void 0 : slot,
    );
  }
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
  const gf = flags & 12 ? flags & 14 : 0;
  if (!gf && (!target || (target !== host && (target as Node).nodeType !== 1))) return;
  const method = (host as unknown as Record<string, unknown>)[handlerName];
  if (typeof method !== 'function') return;
  const capture = !!(flags & 1);
  const opts = flags & 2 ? { capture, passive: true } : capture || undefined;
  let listener: AotListener;
  if (gf) {
    const resolved = host.isConnected ? globalTarget(host, gf) : null;
    const gl: GlobalAotListener = {
      o: host,
      t: null as unknown as EventTarget,
      e: eventName,
      c: capture,
      m: method as (...args: unknown[]) => unknown,
      d: dispatcher,
      s: scope,
      handleEvent: handleAotEvent,
      gt: resolved,
      gf,
      removeEventListener: disposeGlobalListener,
    };
    (gl as { t: EventTarget }).t = gl as unknown as EventTarget;
    if (resolved) resolved.addEventListener(eventName, gl, opts);
    let set = (hostGlobals ??= new WeakMap()).get(host);
    if (!set) hostGlobals.set(host, set = new Set());
    set.add(gl);
    host.$g = syncGlobalEv;
    listener = gl;
  } else {
    listener = {
      o: host,
      t: target!,
      e: eventName,
      c: capture,
      m: method as (...args: unknown[]) => unknown,
      d: dispatcher,
      s: scope,
      handleEvent: handleAotEvent,
    };
    target!.addEventListener(eventName, listener, opts);
  }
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

export function deepActiveElement(doc: Document | null): Element | null {
  let active: Element | null = doc?.activeElement ?? null;
  while (active?.shadowRoot?.activeElement) active = active.shadowRoot.activeElement;
  return active;
}

export function parentOf(n: Node | null): Node | null {
  return !n ? null : n.parentNode ?? (n.nodeType === 11 ? (n as ShadowRoot).host : null);
}

export function containsAcrossShadow(ancestor: Node, descendant: Node | null): boolean {
  for (; descendant; descendant = parentOf(descendant)) if (descendant === ancestor) return true;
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

/** Build SSR element + marker index without allocating an intermediate wrapper object. */
export const _ssi = buildSSRIndexAot;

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
