// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * TemplateElement — lightweight compiled-template custom element core.
 *
 * Supports Shadow DOM or light DOM, SSR hydration, reactive updates, and compiled
 * SSR content is reused by matching existing DOM nodes through compiled
 * template path mapping.  Client-created components use exact childNode
 * indices from the compiled template HTML.
 *
 * This module deliberately excludes decorator, event, ref, and custom-event
 * emitter code so authored components can use compiled-template hydration
 * without paying for features they do not use.
 *
 * ## SSR hydration markers
 *
 * The server-side handler plugin emits lightweight HTML comment markers
 * around structural boundaries so the client can hydrate in-place:
 *
 *   - `<!--wr-->` / `<!--/wr-->` — repeat (for-loop) block boundaries
 *   - `<!--wi-->` — repeat item boundary (one per item)
 *   - `<!--wc-->` / `<!--/wc-->` — conditional (if) block boundaries
 *   - `<!--wN-->` / `<!--/wN-->` — raw HTML ownership boundaries
 *
 * During hydration these markers are consumed: `<!--wi-->`, `<!--/wr-->`,
 * and `<!--/wc-->` are removed from the DOM. The `<!--wr-->` start
 * marker is kept as the runtime repeat anchor. A `<!--wc-->` marker remains only
 * while its conditional body is absent; visible bodies hold their position
 * directly and create an anchor lazily if they later become hidden. Raw HTML
 * markers remain as the minimum stable range required for sibling-safe reactive
 * replacement.
 *
 * **Marker removal is deferred** until after all path-based resolution
 * (`buildSSRIndex`, `$findSSRText`, `$finalize`) is complete.  This is
 * critical because both use marker pairs to skip structural
 * block content when counting element/text ordinals — removing a closing
 * marker mid-hydration would break later resolution calls.
 *
 * ## Comment anchors (client-created)
 *
 * For client-created components (no SSR), repeat blocks keep an empty comment
 * anchor. Conditional blocks keep one only while their body is absent. When SSR
 * markers are absent, the same fallback anchors are used.
 *
 * These comments are invisible to the user, weigh ~0 bytes, and are the
 * minimum DOM structure needed for the framework to operate.
 */

import {
  deferTemplateDefinition,
  getTemplate,
  hasPendingTemplateDefinition,
  templateRuntimeReady,
} from './template-registry.js';
import { lazyBlockOwner, findLazyFragment, requireLazyFragment } from './lazy-contract.js';
import { templateCacheHooks } from './template-cache-contract.js';
import {
  cloneTemplateContent,
  collectTemplateElements,
  createTemplateContainer,
} from './template-content.js';
import { getTemplateSSRLayout } from './template-layout.js';
import type {
  TemplateMeta,
  TemplateBlockMeta,
  TemplateBlockReference,
  CompiledAttrMeta,
  CompiledAttrPart,
  CompiledCondition,
  CompiledDepMap,
  CompiledTextRunMeta,
  PathRef,
  PathSpec,
  TemplateSlot,
} from './template.js';
import { hydrationStart, hydrationEnd } from './lifecycle.js';
import {
  batchingRender,
  enqueueRender,
  finishRender,
  flush,
  flushRender,
  FLUSH_UPDATES,
  RENDER,
  RENDER_PENDING,
  REQUEST_UPDATE,
} from './render-scheduler.js';
import {
  blockRenderWork,
  destroyRenderWork,
  finishRenderWork,
  invokeRenderCallback,
  MOUNT_WORK,
  observingRender,
  queueRenderWork,
  renderWork,
  requestWhenRendered,
  STYLE_WORK,
  unblockRenderWork,
  UPDATE_WORK,
} from './render-completion-contract.js';
import {
  ACTIVATION_ACTIVATED,
  ACTIVATION_ANCESTOR_BARRIER,
  ACTIVATION_MISSING_TEMPLATE,
  ACTIVATION_STATIC_HOST_OPT_OUT,
  isStreamingHydrationMode,
  resumeStreamingRoot,
  STREAMED_HOST_ATTR,
  STREAMING_BOUNDARY_ACTIVATE,
} from './streaming-mode.js';
import type { ActivationOutcome } from './streaming-mode.js';
import {
  clearRepeatKeyState,
  createRepeatBinding,
  findRootRepeat,
  lastInstanceNode,
  lastRepeatNode,
  moveInstanceBefore,
  seedHydratedRepeatKeys,
  syncRepeat,
} from './element/diff.js';
import { dotWalk, pathString } from './element/path.js';
import {
  findByOrdinal,
  buildSSRIndex,
  MARKER_NEED_COND,
  MARKER_NEED_RAW,
  MARKER_NEED_REPEAT,
  rangeChildAt,
  type SSRIndex,
} from './element/markers.js';
import {
  MARKER_COND_START,
  MARKER_RAW_END_PREFIX,
  MARKER_RAW_START_PREFIX,
} from './element/marker-names.js';
import { isComponentStyleMarker } from './element/style-markers.js';
import {
  componentStyleRuntime,
  requireComponentStyleRuntime,
  styleTargetFor,
  type ComponentStyleRuntime,
} from './element/style-runtime.js';
import {
  ATTR_KIND_BOOLEAN,
  ATTR_KIND_COMPLEX,
  ATTR_KIND_PROP_BOOL,
  ATTR_KIND_PROP_BOOL_PRIME,
  ATTR_KIND_PROP_STRING,
  ATTR_KIND_TEMPLATE,
} from './element/types.js';
import { fail } from './fail.js';
import { templateHasRoot } from './template-roots.js';
import { templateAttributes, templateRootForAttribute } from './attribute-name.js';
import { evaluateCondition, isConditionTruthy } from './template-conditions.js';
import type {
  RawTextState,
  RepeatBinding,
  ScopeFrame,
  TemplateEventListener,
  TemplateInstance,
} from './element/types.js';
// Type-only import: erased at compile time, so it never creates a runtime edge
// to the diagnostic module. That module's runtime code is reached solely through
// the dynamic `import()` in `$checkHydrationMismatch`, which is what lets a
// production bundler drop it (see the `__WEBUI_DEV__` note below).
import {
  enterFormHydration,
  leaveFormHydration,
  shouldPreserveFormEdit,
  type FormHydrationState,
} from './form-preservation.js';
import type { MismatchContext } from './hydration-mismatch.js';

// ── Development build flag ──────────────────────────────────────
// `__WEBUI_DEV__` is a compile-time constant a bundler folds to a literal
// (`esbuild --define:__WEBUI_DEV__=false`, webpack/rspack `DefinePlugin`, Vite
// and Rollup/rolldown `define`, swc `globals.vars`). `webui-press` folds it to
// `false` for `build` (production) and leaves it undefined for `serve` (dev).
//
// Guard diagnostic calls and the dynamic import directly in positive branches
// so production bundlers remove them before deciding chunk membership.
//
// The `typeof` guard keeps this safe when the flag is undefined (raw ESM, the
// framework's own `tsc` output, unit tests, un-defined esbuild builds): `typeof`
// on an undeclared identifier yields `"undefined"` instead of throwing a
// ReferenceError, so diagnostics default to on.
declare const __WEBUI_DEV__: boolean;
declare const __WEBUI_FEATURES__: number | undefined;

// ── Caches ──────────────────────────────────────────────────────

/** Encoded next marker boundary per text slot, built once per template. */
const textMarkerBoundaryCache = /* @__PURE__ */ new WeakMap<TemplateBlockMeta, ArrayLike<number>>();
const RAW_MARKER_BOUNDARY_BASE = 0x40000000;
const ORDINAL_TYPES = [1, 1, 3, 8];
// Bitmask per block: 1=hasCE, 2=hasCE known, 4=directText, 8=directText known.
const blockFlagsCache = /* @__PURE__ */ new WeakMap<TemplateBlockMeta, number>();
/** Pre-wired clone and whether node navigation gives the same slots as element navigation. */
type BpPlan = readonly [el: Element, childNav: boolean];

const bpPlanCache = /* @__PURE__ */ new WeakMap<TemplateBlockMeta, BpPlan | null>();
const bpSlots: Element[] = [];

function walkBpSlots(el: Element, ops: readonly number[], childNav?: boolean): boolean {
  bpSlots[0] = el;
  for (let s = 0; s < ops.length; s++) {
    const o = ops[s], base = bpSlots[o < 0 ? ~o : o];
    const next = childNav
      ? (o < 0 ? base.nextSibling : base.firstChild)
      : (o < 0 ? base.nextElementSibling : base.firstElementChild);
    if (!next) return false;
    bpSlots[s + 1] = next as Element;
  }
  return true;
}

function getBpPlan(meta: TemplateBlockMeta | undefined, container: Node, doc: Document): BpPlan | null {
  const bp = meta?.bp;
  if (!bp || doc !== document || (container.nodeType === 1 && !(container instanceof HTMLElement))) return null;
  let plan = bpPlanCache.get(meta);
  if (plan === undefined) {
    const [ops, txS] = bp;
    const first = cloneTemplateContent(meta, document).firstElementChild;
    if (first && !first.nextSibling && walkBpSlots(first, ops)) {
      // A leading binding can itself precede a nested target after wiring.
      for (const slot of txS) bpSlots[slot].insertBefore(document.createTextNode(''), bpSlots[slot].firstChild);
      const childNav = ops.every((o, s) =>
        (o < 0 ? bpSlots[~o].nextSibling : bpSlots[o].firstChild) === bpSlots[s + 1]);
      plan = [first, childNav];
    } else plan = null;
    bpSlots.length = 0;
    bpPlanCache.set(meta, plan);
  }
  return plan;
}

function mountBpRow(
  meta: TemplateBlockMeta,
  plan: BpPlan,
  item: unknown,
  itemVar: string,
  parentScope: ScopeFrame | undefined,
  parent: TemplateInstance,
  container: ParentNode & Node,
): TemplateInstance {
  const bp = meta.bp!, [ops, txS, aS] = bp;
  const el = plan[0].cloneNode(true) as Element;
  const inst = createTemplateInstance(container, meta, { name: itemVar, value: item, parent: parentScope, known: true, u: 0 });
  const targets = inst.targets;
  const txLen = txS.length;
  walkBpSlots(el, ops, plan[1]);
  for (let i = 0; i < txLen; i++) targets[i] = bpSlots[txS[i]].firstChild!;
  for (let j = 0; j < aS.length; j++) targets[txLen + j] = bpSlots[aS[j]];
  inst.parent = parent;
  inst.nodes = [el];
  patchBpRow(inst, bp, item, 1);
  return inst;
}

function applyBpRow(
  inst: TemplateInstance,
  bp: NonNullable<TemplateBlockMeta['bp']>,
  item: unknown,
  expectedLen: number,
): boolean {
  if (inst.targets.length !== expectedLen) return false;
  const s = inst.scope!;
  s.value = item;
  s.u = 1;
  patchBpRow(inst, bp, item);
  s.u = 0;
  return true;
}

function patchBpRow(
  instance: TemplateInstance,
  bp: NonNullable<TemplateBlockMeta['bp']>,
  item: unknown,
  fresh?: 1,
): void {
  const [, , , tk, ak, am] = bp;
  const obj = item && typeof item === 'object' ? item as Record<string, unknown> : undefined;
  const targets = instance.targets as unknown[];
  const txLen = tk.length;
  const aLen = ak.length;
  const tc = txLen + aLen;
  for (let i = 0; i < txLen; i++) {
    const raw = (obj ? obj[tk[i]] : undefined) ?? '';
    const vIdx = tc + i;
    const prev = targets[vIdx];
    const prim = typeof raw !== 'object';
    if (!fresh && prim && Object.is(prev, raw)) continue;
    const val = String(raw);
    const node = targets[i] as CharacterData;
    if (fresh ? val : ((prev !== undefined && prim && typeof prev === typeof raw) || node.data !== val)) {
      node.data = val;
    }
    targets[vIdx] = prim ? raw : undefined;
  }
  const attrs = instance.meta.a;
  for (let j = 0; j < aLen; j++) {
    const name = attrs![j][0];
    const mode = am[j];
    const vIdx = tc + txLen + j;
    const prev = targets[vIdx];
    const el = targets[txLen + j] as Element;
    const rawVal = obj ? obj[ak[j]] : undefined;
    if (mode) {
      const bool = (mode === 2) !== isConditionTruthy(rawVal);
      if (!fresh && prev === bool) continue;
      targets[vIdx] = bool;
      if (fresh ? bool : (prev !== undefined || el.hasAttribute(name) !== bool)) {
        if (bool) el.setAttribute(name, '');
        else el.removeAttribute(name);
      }
    } else {
      const raw = rawVal ?? null;
      const prim = raw === null || typeof raw !== 'object';
      if (!fresh && prim && Object.is(prev, raw)) continue;
      const text = raw === null ? null : String(raw);
      if (
        fresh
          ? text !== null
          : ((prev !== undefined && prim && ((prev === null) !== (raw === null) || typeof prev === typeof raw))
            || el.getAttribute(name) !== text)
      ) {
        if (text === null) el.removeAttribute(name);
        else el.setAttribute(name, text);
      }
      targets[vIdx] = prim ? raw : undefined;
    }
  }
}

function checkBlockFlag(meta: TemplateBlockMeta, staging?: Node): boolean {
  let f = blockFlagsCache.get(meta) ?? 0;
  if (staging) {
    if (!(f & 2)) {
      blockFlagsCache.set(meta, f |= 2 | (collectTemplateElements(staging).some(
        (e, i) => i > 0 && ((e as Element).localName.includes('-') || !!(e as Element).hasAttribute?.('is')),
      ) ? 1 : 0));
    }
    return !!(f & 1);
  }
  if (!(f & 8)) {
    blockFlagsCache.set(meta, f |= 8 | (meta.tx && !meta.c && !meta.r && !meta.tx.some(t => t[2] || t[0][1] || t[0][2]) ? 4 : 0));
  }
  return !!(f & 4);
}

/**
 * A dynamic node and the static DOM reference captured before wiring mutates
 * the cloned template. Raw HTML owns two nodes; every other slot owns one.
 */
interface PendingSlot {
  /** Parent element or fragment. */
  p: Node;
  /** Static child reference node. */
  b: Node | null;
  /** Relative order among colliding slots. */
  o: number;
  /** Dynamic node to insert. */
  n: Node | undefined;
  /** Paired raw-HTML end anchor. */
  e?: Comment;
}

function pendingSlot(elements: readonly (Node | undefined)[], slot: TemplateSlot): PendingSlot | undefined {
  const [index, before, order = 0] = slot;
  const parent = elements[index];
  const type = parent?.nodeType;
  if (type === 1 || type === 11) {
    return { p: parent!, b: before ? parent!.childNodes[before] ?? null : parent!.firstChild, o: order, n: undefined };
  }
}

function getTextMarkerBoundaries(meta: TemplateBlockMeta, texts: CompiledTextRunMeta[]): ArrayLike<number> {
  const cached = textMarkerBoundaryCache.get(meta);
  if (cached) return cached;
  const key = (s: TemplateSlot, o = 0): string => `${s[0]},${s[1]},${(s[2] ?? 0) + o}`;
  const markers = new Map<string, number>();
  meta.c?.forEach((c, i) => markers.set(key(c[2]), i + 1));
  meta.r?.forEach((r, i) => markers.set(key(r[3]), -(i + 1)));
  let rawIndex = 0;
  for (const t of texts) if (t[2] === 1) markers.set(key(t[0]), RAW_MARKER_BOUNDARY_BASE + ++rawIndex);
  let boundaries: Int32Array | undefined;
  for (let i = 0; i < texts.length; i++) {
    const m = markers.get(key(texts[i][0], 1));
    if (m) (boundaries ??= new Int32Array(texts.length))[i] = m;
  }
  const result = boundaries ?? EMPTY_ARR;
  textMarkerBoundaryCache.set(meta, result);
  return result;
}

// ── Sentinels ───────────────────────────────────────────────────

const EMPTY_ARR: never[] = [];
const EMPTY_SET: ReadonlySet<string> = /* @__PURE__ */ new Set<string>();
const MISSING_TEMPLATE = typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
  ? 'template metadata is unavailable'
  : 'missing';
const DEFERRED_REASON = typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
  ? 'hydration is deferred'
  : 'blocked';
const ancestorReleaseQueue: TemplateElement[] = [];
let ancestorReleaseIndex = 0;
let ancestorReleaseActive = false;
/** Reusable marker-removal stack shared across nested `$hydrate` calls. */
const staleMarkerStack: Node[] = [];
/** Coalesced disconnect teardown queue with bounded background disposal. */
const DESTROY_SYNC_BATCH = 32;
const PENDING_DESTROY_LIMIT = 2000;
const pendingDestroy: Array<TemplateElement | undefined> = [];
let destroyCursor = 0;
let destroyQueued = 0; // 0 = idle, 1 = microtask, 2 = background, 3 = flush all
/** Branded single-key state writer used by framework bindings, not public duck typing. */
const WEBUI_SET_STATE_KEY = Symbol.for('microsoft.webui.setStateKey');
/** Branded fatal-stream cleanup hook, invoked before `data-ws` is removed. */
const STREAMING_BOUNDARY_ABANDON = Symbol.for('microsoft.webui.boundaryAbandon');

/** Ancestor-barrier deferral record: `[ancestor, hasBoundaryState, boundaryState]`. */
type AncestorDeferral = [
  ancestor: Element | undefined,
  hasBoundaryState: boolean | undefined,
  boundaryState: Record<string, unknown> | undefined,
];

const ancestorDeferrals = /* @__PURE__ */ new WeakMap<TemplateElement, AncestorDeferral>();
const deferredDescendants = /* @__PURE__ */ new WeakMap<Element, TemplateElement[]>();

interface PendingParentState {
  /** Initial SSR priming values (`replayAfterHydration === false`). */
  s?: Record<string, unknown>;
  /** Post-hydration live parent updates (`replayAfterHydration === true`). */
  d?: Record<string, unknown>;
}

type SSRHydrationContext = readonly [
  root: Node,
  index: SSRIndex,
  start: Node | undefined,
  end: Node | null,
  stale: Node[],
];

const pendingParentStateByElement = /* @__PURE__ */ new WeakMap<Element, PendingParentState>();
const styleGuarded = /* @__PURE__ */ new WeakSet<Element>();

const STATIC_META: TemplateBlockMeta = { h: '' };

// Unlike a movable or style-gated view, a mounted static root owns no record.
const STATIC_CLIENT_VIEW: TemplateInstance = createTemplateInstance(null as unknown as Node, STATIC_META);
const OPEN_SHADOW: ShadowRootInit = { mode: 'open' };

let observedStyleRuntime: ComponentStyleRuntime | undefined;
let activeBootstrapState: Record<string, unknown> | undefined;
let relaxedPartialHost: TemplateElement | null = null;
let activeHost: TemplateElement;
let activePaths: readonly PathSpec[] | undefined;

function resolveActivePath(path: PathRef, scope?: unknown): unknown {
  return activeHost.$resolveValue(activePaths![path], scope as ScopeFrame | undefined, 1);
}

/** Evaluate a compiled condition with its owning `TemplateMeta.p` table active. */
export function evalCondition(
  host: TemplateElement,
  condition: CompiledCondition,
  scope: ScopeFrame | undefined,
  paths: readonly PathSpec[] | undefined,
): boolean {
  if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 16)) {
    const prevHost = activeHost;
    const prevPaths = activePaths;
    activeHost = host;
    activePaths = paths;
    try {
      return evaluateCondition(condition, resolveActivePath, scope);
    } finally {
      activeHost = prevHost;
      activePaths = prevPaths;
    }
  }
  return false;
}

function handleStyleGuard(host: HTMLElement, state: number, error?: Error): void {
  if (!state) { styleGuarded.add(host); queueRenderWork(host, STYLE_WORK); return; }
  if (state > 1) styleGuarded.delete(host);
  const w = observingRender ? renderWork : undefined;
  const prev = w?.n(host);
  try {
    if (error) renderWork?.x(host, error);
  } finally {
    if (state > 1) finishRenderWork(host, STYLE_WORK);
    w?.l(host, prev);
  }
}

function bindingArray<T>(count?: number): T[] {
  return count ? new Array<T>(count) : EMPTY_ARR;
}

function hasInnerBindings(meta: TemplateBlockMeta): boolean {
  return !!(meta.tx || meta.a || meta.c || meta.r || meta.eg || meta.rf);
}

function createTemplateInstance(
  root: Node, meta: TemplateBlockMeta, scope?: ScopeFrame,
): TemplateInstance {
  const tc = (meta.tx?.length ?? 0) + (meta.a?.length ?? 0);
  const instance: TemplateInstance = {
    meta,
    scope,
    container: root as ParentNode & Node,
    nodes: EMPTY_ARR,
    targets: bindingArray(meta.bp ? tc * 2 : tc),
    conds: bindingArray(meta.c?.length),
    repeats: bindingArray(meta.r?.length),
  };
  const fragment = lazyBlockOwner(meta, instance);
  if (fragment) instance.fragment = fragment;
  return instance;
}

function queuePendingParentState(
  element: Element,
  name: string,
  value: unknown,
  replayAfterHydration: boolean,
): void {
  let pending = pendingParentStateByElement.get(element);
  if (!pending) pendingParentStateByElement.set(element, pending = {});
  if (replayAfterHydration) {
    // SSR seeding supplies values for DOM that has already rendered.
    blockRenderWork(
      element,
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? 'the component definition has not loaded'
        : 'blocked',
    );
  }
  (pending[replayAfterHydration ? 'd' : 's'] ??= Object.create(null) as Record<string, unknown>)[name] = value;
}

/** Internal seam for compiler-owned hosts defined after a parent state write. */
export function consumePendingParentState(
  element: Element,
  unblock?: boolean,
): PendingParentState | undefined {
  const pending = pendingParentStateByElement.get(element);
  if (pending) {
    pendingParentStateByElement.delete(element);
    if (unblock !== false && pending.d) unblockRenderWork(element);
  }
  return pending;
}

function isUnupgradedWebUITarget(element: Element): boolean {
  const tag = element.localName;
  if (!tag.includes('-')) return false;
  const ctor = customElements.get(tag);
  return ctor
    ? ctor.prototype instanceof TemplateElement
    : !!(getTemplate(tag) || hasPendingTemplateDefinition(tag) || window.__webui?.templateHostExclusions?.has(tag));
}

type TemplateObservedConstructor = CustomElementConstructor & {
  readonly observedAttributes?: readonly string[];
};

// ── Helper: snapshot child nodes without live NodeList allocation ──

function childNodesArray(parent: Node): Node[] {
  let node = parent.firstChild;
  if (!node) return EMPTY_ARR;
  if (!node.nextSibling) return [node];
  const result: Node[] = [];
  for (; node; node = node.nextSibling) result.push(node);
  return result;
}

/** Snapshot the siblings strictly between two block range boundaries, excluding descendant repeat items. */
function rangeNodesArray(start: Node, end: Node | null, owner?: TemplateInstance): Node[] {
  const first = start.nextSibling;
  if (!first || first === end) return [];
  const second = first.nextSibling;
  if (second === end) return [first];
  const skip = !!owner && (owner.repeats.length || owner.conds.length);
  if ((!skip || first.nodeType !== 8 /* COMMENT_NODE */) && second?.nextSibling === end) {
    return [first, second];
  }
  const parent = start.parentNode;
  const result: Node[] = [];
  for (let node: Node | null = first; node && node !== end; node = node.nextSibling) {
    result.push(node);
    if (skip && node.nodeType === 8 /* COMMENT_NODE */ && (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 1))) {
      const rep = findRootRepeat(owner!, node);
      const tail = rep && lastRepeatNode(rep);
      if (tail && tail.parentNode === parent) node = tail;
    }
  }
  return result;
}

/**
 * Register a constructor with authored and template-derived observed attributes.
 *
 * This is the key that makes `@attr` optional for HTML-only values: if a template
 * reads `title`, then a host `title="..."` mutation can update the hidden
 * template state even when the class never declared an `@attr title` property.
 */
function defineTemplateConstructor(
  constructor: Function,
  tagName: string,
  meta: TemplateMeta,
): void {
  const ctor = constructor as TemplateObservedConstructor;
  const attrs = templateAttributes(meta);
  if (attrs?.length) {
    Object.defineProperty(ctor, 'observedAttributes', {
      value: [...new Set([...(ctor.observedAttributes ?? EMPTY_ARR), ...attrs])],
      configurable: true,
    });
  }
  void requireComponentStyleRuntime(tagName, meta, globalThis.document, !meta.sd)?.pt?.(meta);
  customElements.define(tagName, ctor);
}

const authoredMembersCache = /* @__PURE__ */ new WeakMap<Function, ReadonlySet<string>>();

/**
 * Return true for properties intentionally provided by component code.
 *
 * Caches prototype-chain members per custom-element constructor (stopping at
 * `TemplateElement.prototype`) so hot reads avoid repeated prototype walks.
 */
function hasAuthoredMember(instance: object, key: string): boolean {
  if (Object.hasOwn(instance, key)) return true;
  const ctor = instance.constructor;
  let members = authoredMembersCache.get(ctor);
  if (!members) {
    let set: Set<string> | undefined;
    for (
      let proto: object | null = ctor.prototype as object | null;
      proto && proto !== TemplateElement.prototype;
      proto = Object.getPrototypeOf(proto) as object | null
    ) {
      for (const name of Object.getOwnPropertyNames(proto)) (set ??= new Set()).add(name);
    }
    authoredMembersCache.set(ctor, members = set ?? EMPTY_SET);
  }
  return members.has(key);
}

const MOUNTED = 1;
const HYDRATION_NOTIFIED = 2;

// ═══════════════════════════════════════════════════════════════════
//  TemplateElement - compiled rendering core (no decorators / events / refs / emit)
// ═══════════════════════════════════════════════════════════════════

/**
 * Compiled WebUI rendering core.
 *
 * This class hydrates SSR output, creates client-side template instances, keeps
 * template-only state for omitted `@observable` / `@attr` fields, and updates
 * DOM bindings. It deliberately contains no decorator, event, ref, or
 * custom-event emitter code so authored components have the smallest
 * reachable runtime.
 */
export class TemplateElement extends HTMLElement {
  declare private $root: TemplateInstance | null;
  private $meta?: TemplateMeta;
  declare private $rf: Set<TemplateBlockMeta> | undefined;
  declare private $ready: boolean;
  declare private $hydrated: boolean;
  declare private $dm: boolean | undefined;
  declare private $rs: boolean | undefined;
  /** Retained across teardown so reconnect is never mistaken for fresh SSR. */
  declare private $mp: number | undefined;
  declare private $deferredSSR: boolean;
  declare private $ad: boolean | undefined;
  declare private $sr: boolean | undefined;
  /** Opt-in class-level form-preservation marker (set on `WebUIFormElement`). */
  protected declare readonly $fc: 1 | undefined;
  /** True once a repeat produced an SSR item scope whose collection state is
   *  absent on the client. Only these instances need the per-binding
   *  scope-known walk; authored components never set this. */
  declare private $us: boolean | undefined;
  declare private $ts: Record<string, unknown> | undefined;
  declare private $pr: Set<string> | undefined;
  declare private $ds: Record<string, unknown> | undefined;
  declare private $dw: Set<string> | undefined;
  declare private $dp: string | Set<string> | null | undefined;
  declare private $dp2: string | undefined;
  declare [RENDER_PENDING]?: number;
  /** Disconnect/reconnect bitmask (`0` = connected/none, `1` = queued in
   *  `pendingDestroy`, `2` = synchronous move, `4` = detached `@attr` write
   *  awaiting attribute reflection on same-turn reconnect). */
  declare private $dq: number | undefined;
  /** Observable paths written while connected but before hydration finished
   *  (constructor, `@observable` field initializer, or before
   *  `super.connectedCallback()`). Checked against the SSR DOM at `$ready` to
   *  surface hydration mismatches (issue #379). Stays `undefined` for components
   *  that follow the lifecycle and is stripped from production builds. */
  declare private $pw: Set<string> | undefined;
  /** State roots written while lazy SSR hydration is deferred. The values live
   *  in normal authored/template state; this set prevents older bootstrap state
   *  from replacing them and requests one synchronous replay after wiring. */
  declare private $dr: Set<string> | undefined;
  declare $pu: Record<string, unknown> | undefined;
  declare $pk: boolean | undefined;
  /** Keep unavailable template-only roots from being replaced by empty values
   *  after a deferred SSR activation. */
  declare private $gu: boolean | undefined;
  /** Template roots that map to non-observable authored members (computed getters).
   *  `undefined` = not yet checked, `null` = none (common case, zero allocations). */
  declare private $wc:
    | string
    | readonly [readonly string[], WeakMap<CompiledDepMap, readonly number[] | null>]
    | null
    | undefined;

  // Preserve the initial lifecycle values without allocating an own slot on
  // each dormant host. Only primitive defaults are inherited.
  static {
    const host = this.prototype;
    host.$root = null;
    host.$ready = host.$hydrated = host.$deferredSSR = false;
  }

  /**
   * Whether this instance's initial mount hydrated existing server-rendered DOM.
   *
   * `true` for instances whose initial mount adopted SSR markup (eager,
   * visibility-deferred, or streamed), retained across disconnect/reconnect.
   * `false` for client-created mounts (`document.createElement`, `<if>`/`<for>`
   * client insertions, and soft-navigation route mounts) and before first
   * connection.
   *
   * For route-level data, prefer `static loader()` with router `ssrFresh`.
   * Check `$hydratedFromSSR` in component-level islands that fetch data on
   * mount to avoid double-fetching immediately after SSR hydration.
   */
  get $hydratedFromSSR(): boolean {
    return this.$sr || this.$deferredSSR;
  }

  /** Internal single-key state hook used by compiled parent-to-child bindings. */
  [WEBUI_SET_STATE_KEY](key: string, value: unknown): boolean {
    const owned = setStateKey(this, key, value);
    if (owned && this.$deferredSSR) recordDeferredWrite(this, key);
    this.$ew(owned);
    return owned;
  }

  /**
   * Internal hook invoked by the streaming coordinator (`streaming.ts`) once
   * a boundary containing this element has committed. Returns one of the
   * shared `ActivationOutcome` codes (`streaming-mode.ts`) so the
   * allocation-sensitive coordinator can distinguish activation, an
   * intentional static-host opt-out, missing metadata, and an unfinished
   * ancestor without per-root result objects. The union is the contract: a
   * code this method invents but the coordinator cannot decode is a compile
   * error here, and a runtime one on the coordinator side. The optional
   * `state` is this element's boundary-local SSR state, handed straight
   * through to hydration instead of via the global `window.__webui.state`
   * handoff.
   *
   * `bypassAncestor`, when supplied, is one already-resolved ancestor element
   * this root may skip exactly once while looking for its hydration barrier.
   * The coordinator owns that resolution — which compiler attributes name the
   * ancestor, and whether this root is entitled to skip it — so the
   * always-shipped bundle carries a plain identity comparison and no streaming
   * attribute names at all.
   */
  [STREAMING_BOUNDARY_ACTIVATE](
    state?: Record<string, unknown>,
    bypassAncestor?: Element,
  ): ActivationOutcome {
    if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 8)) {
      if (!this.$deferredSSR) {
        if (!this.hasAttribute(STREAMED_HOST_ATTR)) return ACTIVATION_ACTIVATED;
        this.$deferredSSR = this.$ready = true;
      }
      const meta = this.$meta = templateMeta(this);
      if (!meta) {
        blockRenderWork(this, MISSING_TEMPLATE);
        return ACTIVATION_MISSING_TEMPLATE;
      }
      if (!this.$sb()) {
        installStyles(this, meta, false, undefined, !this.shadowRoot);
        this.$pb(state, true);
        return ACTIVATION_STATIC_HOST_OPT_OUT;
      }
      const ancestor = nearestHydrationBarrier(this, bypassAncestor);
      if (ancestor) {
        registerHydrationBarrier(this, ancestor, true, state);
        return ACTIVATION_ANCESTOR_BARRIER;
      }
      detachDeferredAncestor(this, true);
      this.$ad = true;
      try {
        this.$activateDeferredSSR(state);
      } finally {
        this.$ad = false;
      }
    }
    return ACTIVATION_ACTIVATED;
  }

  /** Clear element-owned streaming deferral after a fatal stream failure. */
  [STREAMING_BOUNDARY_ABANDON](): void {
    if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 8)) {
      detachDeferredAncestor(this, true);
      drainDeferredDescendants(this);
      if (!this.$mp) this.$sr = false;
      this.$deferredSSR = this.$ad = this.$ready = false;
      if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) this.$pw = undefined;
      this.$dw = this.$dr = undefined;
    }
  }

  /**
   * Declare this constructor; register it once rendering and its metadata are ready.
   */
  static define(tagName: string): void {
    const ctor = this as TemplateObservedConstructor;
    const meta = templateRuntimeReady ? getTemplate(tagName) : undefined;
    if (!meta) {
      // Shared chunks can evaluate before the entry's installers. Metadata
      // can also arrive later; native define() snapshots its observer surface.
      deferTemplateDefinition(tagName, ctor, defineTemplateConstructor);
      return;
    }
    defineTemplateConstructor(ctor, tagName, meta);
  }

  // ── Lifecycle ─────────────────────────────────────────────────

  connectedCallback(): void {
    const dq = this.$dq;
    if (dq) { this.$dq = 0; if (dq === 2 && !this.$dp) return; }
    if (this.$deferredSSR || (this.$hydrated && this.$root)) return restoreConnection(this, dq === 1);

    // Streamed SSR hosts carry an explicit `data-ws` marker emitted by the
    // server/parser on every streamed component host root (and only those). It
    // is the sole signal that this element's SSR subtree is still being
    // streamed and its boundary has not committed yet: defer, and let the
    // streaming coordinator (`streaming.ts`) activate this instance once its
    // boundary commits — by which point its subtree has fully parsed. It also
    // resolves the reused-tag race (an earlier boundary already registered
    // this tag's metadata, but the parser has not yet appended *this*
    // instance's own SSR children): $mount() would misclassify it as
    // client-created, so deferring on the marker sidesteps that entirely.
    //
    // A genuinely client-created empty element made during the streaming
    // window has no `data-ws` and falls through to mount normally below — the
    // marker, not an empty-subtree heuristic, is what distinguishes the two.
    if (
      (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 8)) &&
      !this.$mp &&
      isStreamingHydrationMode() &&
      this.hasAttribute(STREAMED_HOST_ATTR)
    ) {
      takePreUpgrade(this, 1);
      this.$deferredSSR = this.$ready = true;
      if (resumeStreamingRoot?.(this)) return;
      this.$dd();
      return;
    }

    const meta = this.$meta = templateMeta(this);
    if (!meta) {
      blockRenderWork(this, MISSING_TEMPLATE);
      if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
        console.warn(
          `[WebUI] Template metadata for <${this.localName}> not found. Ensure the component is included in the SSR output or registered via __webui.templates.`,
        );
      }
      return;
    }
    // Under WebUI's loading contract, deferred scripts run after parsing and
    // blocking scripts follow every component instance they may upgrade.
    // Mount synchronously so super.connectedCallback() is the hydration boundary.
    this.$mount(meta, false, undefined, false, !!this.$mp);
  }

  /** Mount the component after children are available. */
  private $mount(
    meta: TemplateMeta,
    forceSSR: boolean,
    ssrState?: Record<string, unknown>,
    hasBoundaryState?: boolean,
    reconnecting?: boolean,
  ): void {
    if (this.$hydrated) return;
    const w = observingRender ? renderWork : undefined;
    const prev = w?.n(this);
    try {
      mountTemplate(this, meta, forceSSR, ssrState, hasBoundaryState, reconnecting);
    } catch (error) {
      renderWork?.x(this, error);
      if (!this.$hydrated && styleGuarded.delete(this)) {
        componentStyleRuntime?.cm?.(null, this);
        finishRenderWork(this, STYLE_WORK);
      }
      throw error;
    } finally {
      w?.l(this, prev);
    }
  }

  disconnectedCallback(): void {
    renderWork?.c(this);
    if (this.isConnected) return void (this.$hydrated && (this.$dq = this.$dq! | 2));
    detachDeferredAncestor(this);
    // Coalesce teardown into a shared queue — if re-connected before teardown
    // runs (e.g. repeat reconciliation), connectedCallback clears $dq in O(1).
    const guarded = styleGuarded.has(this);
    if (this.$root || guarded) {
      if (!(this.$dq! & 1)) {
        this.$dq = this.$dq! | 1;
        pendingDestroy.push(this);
      }
      const urgent = guarded || observingRender || pendingDestroy.length - destroyCursor > PENDING_DESTROY_LIMIT;
      const prev = destroyQueued;
      if (!prev || (urgent && prev !== 3)) {
        destroyQueued = urgent ? 3 : 1;
        if (prev !== 1) queueMicrotask(drainDestroy);
      }
    }
  }

  /** Preserve live template, listener, and form state across atomic `moveBefore()` reorders. */
  connectedMoveCallback(): void {
    if (ancestorDeferrals.has(this)) restoreConnection(this);
    else renderWork?.c(this);
  }

  /**
   * Permanently destroy this component's own bindings and DOM references.
   * Each component is responsible for its own cleanup — child WebUI
   * elements handle theirs via their own `disconnectedCallback`.
   */
  $destroy(): void {
    this.$dq = 0;
    const hasStyleGuard = styleGuarded.delete(this);
    takePreUpgrade(this, 2);
    destroyRenderWork(this);
    pendingParentStateByElement.delete(this);
    const shadowRoot = this.shadowRoot;
    if (
      (shadowRoot || hasStyleGuard) &&
      componentStyleRuntime?.cm?.(shadowRoot, hasStyleGuard ? this : undefined)
    ) {
      this.$rs = true;
    }
    this.$ready = this.$us = false;
    if (!this.$root) {
      detachDeferredAncestor(this, true);
      drainDeferredDescendants(this);
      if (this.$deferredSSR) this.$sr = true;
      this.$deferredSSR = false;
      this.$dr = undefined;
      return;
    }
    if (this.$root !== STATIC_CLIENT_VIEW) this.$disposeInstance(this.$root, false, true);
    this.$root = null;
    clearDirty(this);
    this.$wc = undefined;
    if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) this.$pw = undefined;
    this.$hydrated = this.$dm = false;
  }

  attributeChangedCallback(
    name: string,
    oldValue: string | null,
    newValue: string | null,
  ): void {
    if (Object.is(oldValue, newValue)) return;
    const meta = templateMeta(this);
    const property = meta && templateRootForAttribute(meta, name);
    let changed = false;
    if (property && !hasAuthoredMember(this, property)) {
      if (this.$deferredSSR) recordDeferredWrite(this, property);
      changed = this.$st(property, newValue);
    }
    this.$ew(changed);
  }

  /** Populate component state from server or router state.
   *
   * Decorated properties are set through their reactive setters. Template-only
   * bindings are stored internally so app code does not need public
   * `@observable` fields just to receive server state.
   */
  setState(state: Record<string, unknown>): void {
    captureDescendantState(this, state, true);
    let owned = false;
    for (const key of Object.keys(state)) {
      if (setStateKey(this, key, state[key])) {
        if (this.$deferredSSR) recordDeferredWrite(this, key);
        owned = true;
      }
    }
    this.$ew(owned);
    this[FLUSH_UPDATES]();
  }

  protected $on(): ReadonlySet<string> {
    return EMPTY_SET;
  }

  protected $ew(_applied: boolean): void {
  }

  /**
   * Decide whether an SSR instance should remain dormant until client use.
   *
   * Authored components defer only when their compiler-owned `data-ws` marker
   * is present; `connectedCallback()` handles that case before mounting.
   * Keeping the default false prevents unrelated client-created light-DOM
   * components on a streaming page from becoming permanently dormant.
   * Compiler-owned static hosts override this to retain their existing
   * dormant-until-state-write behavior.
   */
  protected $sd(_meta?: TemplateMeta): boolean {
    return false;
  }

  /** Respond after an SSR instance enters or reconnects in deferred mode. */
  protected $dd(): void {
  }

  /** Retain boundary-local state when a streamed child remains visibility-deferred. */
  protected $dds(
    _state: Record<string, unknown> | undefined,
  ): void {
    this.$dd();
  }

  /** Return this instance's compiled component metadata when available. */
  protected $cm(): TemplateMeta | undefined {
    return templateMeta(this);
  }

  /** True when deferred live writes are waiting to replay on activation. */
  protected $hw(): boolean {
    return !!(this.$dr || this.$pu || pendingParentStateByElement.get(this)?.d);
  }

  /**
   * Seed ordinary bootstrap state before a lazy root releases the initial
   * `window.__webui.state` handoff. Values stay in component-local fields, so
   * delayed activation does not retain the page-wide bootstrap object.
   */
  protected $primeSSRStateForDeferral(): void {
    if (this.$su()) {
      this.$ai(window.__webui?.state);
    }
    this.$pp(true);
  }

  /** Retain projected bootstrap state on a dormant host before `window.__webui.state` is cleared. */
  protected $pb(
    state: Record<string, unknown> | undefined,
    fromBoundary?: boolean,
  ): void {
    if (fromBoundary) {
      const ds = this.$ds;
      if (ds) for (const k in ds) if (!this.$dw?.has(k)) delete ds[k];
      const ts = this.$ts;
      if (ts) {
        for (const k in ts) {
          if (!this.$dr?.has(k) && shouldApplyTemplateSSR(this, k)) {
            delete ts[k];
            this.$pr?.delete(k);
          }
        }
      }
    }
    this.$ai(state);
  }

  /**
   * Decide whether a streamed boundary commit should activate this instance.
   * Authored/base components activate immediately; compiler-owned static
   * hosts (`static-host.ts`) opt out to keep their existing
   * dormant-until-state-write contract.
   */
  protected $sb(): boolean {
    return true;
  }

  /** Activate a previously deferred SSR instance. `state` is the boundary-local
   *  SSR state supplied by the streaming coordinator; ordinary (non-streaming)
   *  activations omit it and fall back to the global handoff inside `$mount`. */
  protected $activateDeferredSSR(state?: Record<string, unknown>): void {
    activateDeferredSSRWithState(this, state, !!this.$ad);
  }

  /**
   * Activate deferred SSR using retained boundary-local state after the
   * streaming coordinator has released its boundary record.
   */
  protected $adb(
    state?: Record<string, unknown>,
  ): void {
    activateDeferredSSRWithState(this, state, true);
  }

  /** Decide whether this component consumes the global SSR bootstrap state. */
  protected $su(): boolean {
    return true;
  }

  /** Decide whether a decorated property should be initialized from SSR state. */
  protected $sas(_key: string): boolean {
    return true;
  }

  /** Sync authored attribute-backed properties after mount. */
  protected $sa(): void {
  }

  /**
   * Runs synchronously once after this instance first hydrates or mounts.
   *
   * Unlike `connectedCallback()`, this hook does not run again on reconnect and
   * is not called until a deferred streamed or static host actually activates.
   */
  protected hydratedCallback(): void {
  }

  protected $nh(): void {
    invokeRenderCallback(this, deliverHydration);
  }

  /** Write hidden template state and update bindings that read this root. */
  protected $st(key: string, value: unknown): boolean {
    const changed = writeTemplateState(this, key, value);
    if (this.$pr?.delete(key) || changed) {
      this[REQUEST_UPDATE](key);
      return true;
    }
    return false;
  }

  /**
   * Apply SSR state to this instance's `@observable`/`@attr` and template
   * backing fields.
   *
   * `state` is supplied by the caller: ordinary hydration passes
   * `window.__webui.state` (the consolidated SSR bootstrap block), while a
   * streamed activation passes its boundary-local state directly so a late
   * activation sees the state that was live when its *own* boundary committed
   * rather than whatever the global handoff currently holds. Authored state
   * is supplied whole; template-only state may contain only the fields needed
   * for event arguments and to reconcile those bindings.
   *
   * Parent bindings take precedence over page state and also initialize plain
   * properties. Newer writes made while deferred take precedence over both.
   * Neither source schedules updates before bindings are wired.
   */
  private $ai(state: Record<string, unknown> | undefined, fromParent?: boolean): void {
    if (!state || typeof state !== 'object') return;
    const observableNames = this.$on();
    const deferredWrites = this.$dr;
    for (const key of Object.keys(state)) {
      if (deferredWrites?.has(key)) continue;
      const value = state[key];
      if (observableNames.has(key)) {
        if (fromParent || this.$sas(key)) {
          (this as Record<string, unknown>)[`_${key}`] = value;
          if ((typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) && !this.$ad) this.$pw?.delete(key);
        }
      } else if (usesTemplateState(this, key)) {
        if (fromParent || shouldApplyTemplateSSR(this, key)) {
          writeTemplateState(this, key, value);
          if (fromParent) this.$pr?.delete(key);
          else if (value && typeof value === 'object') {
            (this.$pr ??= new Set()).add(key);
          }
          if ((typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) && !this.$ad) this.$pw?.delete(key);
        }
      } else if (fromParent) {
        (this as Record<string, unknown>)[key] = value;
      }
    }
    if (!fromParent) captureDescendantState(this, state);
  }

  private $pp(replay: boolean): Record<string, unknown> | undefined {
    const p = pendingParentStateByElement.get(this);
    if (!p) return;
    const defer = replay && this.$deferredSSR;
    if (p.s && !(defer && this.$pu)) {
      this.$ai(p.s, true);
      delete p.s;
    }
    if (defer) {
      if (p.d) blockRenderWork(this, DEFERRED_REASON);
      else if (!p.s) pendingParentStateByElement.delete(this);
      return;
    }
    pendingParentStateByElement.delete(this);
    if (p.d) {
      if (replay) return p.d;
      this.$ai(p.d, true);
    }
  }

  [REQUEST_UPDATE](path?: string): void {
    if (!this.$ready || !this.$root) {
      if (this.$dm) return;
      if (path && this.$deferredSSR) recordDeferredWrite(this, path);
      // A reactive write arrived while connected but before hydration
      // completed. No binding can touch the DOM yet, so record the path and
      // check it against the SSR DOM once hydrated (see #379). Production
      // bundles never allocate the tracking Set.
      if ((typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) && path && this.isConnected) {
        (this.$pw ??= new Set()).add(path);
      }
      return;
    }

    if (path) {
      if (this.$root === STATIC_CLIENT_VIEW) return;
      const dp = this.$meta?.dp;
      if ((dp && Object.hasOwn(dp, path)) || resolveWildcards(this)) {
        // Batch path-specific updates via microtask coalescing.
        markDirty(this, path);
        enqueueRender(this);
      }
      return;
    }

    // Explicit full refresh, not a reactive write.
    clearDirty(this);
    const tracked = queueRenderWork(this, UPDATE_WORK, true);
    const previous = tracked ? renderWork?.n(this) : undefined;
    try {
      this.$updateInstance(this.$root);
    } catch (error) {
      renderWork?.x(this, error);
      throw error;
    } finally {
      if (tracked) {
        finishRenderWork(this, UPDATE_WORK);
        renderWork?.l(this, previous);
      }
    }
  }

  [FLUSH_UPDATES](): void {
    if (this.$mp === MOUNTED) this.$nh();
    if (this[RENDER_PENDING]) flushRender(this);
  }

  /**
   * Synchronously commit pending batched template updates in enqueue order,
   * including cascading updates to affected WebUI descendants.
   *
   * Use when subsequent code needs immediate post-update DOM measurement or
   * imperative browser APIs (such as `focus()`, `showModal()`, or layout
   * reads) without awaiting a microtask. Does not require `renderCompletion`
   * and does not wait for asynchronous work such as `<if lazy>` pack/script
   * loads, stylesheet-gated mounts, or deferred hydration — use
   * `await this.$whenRendered()` when asynchronous completion is needed.
   *
   * Safe to call re-entrantly from `<property>Changed`,
   * `attributeChangedCallback`, or a nested render. If called while a host is
   * already mid-render, other queued hosts drain immediately up to a bounded
   * nesting depth (32) and any new writes on that active host commit before its
   * in-flight render returns; deeper nested calls defer to the enclosing
   * iterative drain.
   */
  $flush(): void {
    flush();
  }

  /**
   * Await pending rendering in this component and its affected descendants.
   *
   * Includes synchronous render consequences, activated lazy regions, and
   * started DOM-gated mounts, but not unrelated later work, layout, or paint.
   * Without a callback, disconnect, destruction, or loss of captured work
   * abandons pending waits without resuming them. With a callback, the
   * framework invokes `callback` only if the component stays connected in the
   * same connection until delivery and resolves with its return value; if
   * cancelled or disconnected, `callback` is skipped and the promise resolves
   * `undefined`. Blocked affected work and genuine rendering failures still
   * reject without invoking `callback`.
   */
  $whenRendered(): Promise<void>;
  $whenRendered<T>(callback: () => T): Promise<Awaited<T> | undefined>;
  $whenRendered<T>(callback?: () => T): Promise<Awaited<T> | undefined | void> {
    const unavailable = this.$deferredSSR || !this.$hydrated || !this.$root
      ? (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? (this.$deferredSSR ? DEFERRED_REASON : 'the component has not mounted')
        : 'blocked')
      : undefined;
    return requestWhenRendered(this, unavailable, callback);
  }

  /** Reconcile authored state; false postpones hydration notification. */
  protected $ra(): boolean {
    return true;
  }

  /** True only when this instance's own DOM has completed mounting. */
  protected $ce(): boolean {
    return !!(this.$hydrated && this.$root && this.$ready && !this.$dm && this.isConnected);
  }

  /** Flush all queued path updates. Handles re-entrant setter calls. */
  [RENDER](
    requireKnownState = !!this.$gu,
    full?: boolean,
  ): void {
    if (!this[RENDER_PENDING]) return;
    const root = this.$root;
    if (!this.$ready || !root) clearDirty(this);
    if (!this.$dp || isDisconnected(this)) return finishRender(this);
    const previousRelaxed = relaxedPartialHost;
    relaxedPartialHost = this;
    try {
      while (this.$dp && this.$root === root && !isDisconnected(this)) {
        // Detach the current batch so re-entrant writes are not consumed by it.
        const dirty = this.$dp;
        let dirty2 = this.$dp2;
        clearDirty(this);

        const paths = typeof dirty === 'string' ? undefined : dirty.values();
        let path = paths ? paths.next().value : dirty as string;
        try {
          while (path) {
            updateRoot(this, root!, path, requireKnownState, full);
            if (this.$root !== root || isDisconnected(this)) break;
            path = paths ? paths.next().value : dirty2;
            dirty2 = undefined;
          }
        } finally {
          // Retain only the unprocessed tail (and pending wildcard refresh on
          // disconnect) after a mid-render disconnect or throw.
          if (path && this.$root === root) {
            if (paths) for (const remaining of paths) markDirty(this, remaining);
            else if (dirty2) markDirty(this, dirty2);
            if (!this.$dp && isDisconnected(this) && resolveWildcards(this)) this.$dp = '*';
          }
        }
        // Update wildcard roots once per flush when the batch completed on the live root.
        const wildcards = !path && resolveWildcards(this);
        if (wildcards) updateRoot(this, root!, wildcards, requireKnownState, full);
      }
    } catch (error) {
      renderWork?.x(this, error);
      throw error;
    } finally {
      relaxedPartialHost = previousRelaxed;
      // A rejected sink still propagates its error. Release scheduling and keep
      // unprocessed and re-entrant writes, without retrying the failed path.
      finishRender(this);
      if (this.$dp && !isDisconnected(this)) {
        enqueueRender(this);
      }
    }
  }

  // ── DOM resolution: client-created path ───────────────────────
  // Compiled paths are childNode indices in meta.h parsed by the browser.
  // For client-created components the DOM matches meta.h exactly.

  // ═══════════════════════════════════════════════════════════════
  //  Client-created wiring — exact childNode index resolution
  // ═══════════════════════════════════════════════════════════════

  private $wire(root: Node, meta: TemplateBlockMeta, scope?: ScopeFrame): TemplateInstance {
    if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 4)) {
      const ownerDocument = this.ownerDocument;
      const instance = createTemplateInstance(root, meta, scope);
      const elements = collectTemplateElements(root);
      const texts = meta.tx;
      const targets = instance.targets;

      if (checkBlockFlag(meta)) {
        for (let i = texts!.length; i--;) {
          const p = elements[texts![i][0][0]];
          if (p) p.insertBefore(targets[i] = ownerDocument.createTextNode(''), p.firstChild);
        }
      } else if (texts || meta.c || meta.r) {
        const pendingSlots = bindingArray<PendingSlot>(
          (texts?.length ?? 0) + instance.conds.length + instance.repeats.length,
        );
        let pendingSlotCount = 0;
        let rawIndex = 0;
        if (texts) {
          for (let i = 0; i < texts.length; i++) {
            const entry = texts[i];
            const pending = pendingSlot(elements, entry[0]);
            if (!pending) continue;
            if (entry[2] === 1) {
              const index = rawIndex++;
              const e = ownerDocument.createComment(MARKER_RAW_END_PREFIX + index);
              targets[i] = pending.n = ownerDocument.createComment(MARKER_RAW_START_PREFIX + index);
              (instance.raws ??= bindingArray(texts.length))[i] = { e };
              pending.e = e;
            } else {
              targets[i] = pending.n = ownerDocument.createTextNode('');
            }
            pendingSlots[pendingSlotCount++] = pending;
          }
        }
        if (meta.c || meta.r) {
          pendingSlotCount = this.$wireStructuralSlots(instance, meta, elements, pendingSlots, pendingSlotCount);
        }
        pendingSlots.length = pendingSlotCount;
        if (pendingSlots.some(s => s.o > 0)) pendingSlots.sort((a, b) => a.o - b.o);
        for (const s of pendingSlots) {
          s.p.insertBefore(s.n!, s.b);
          if (s.e) s.p.insertBefore(s.e, s.b);
        }
      }

      wireAttrs(this, instance, meta, elements);
      this.$finalize(instance, meta, elements);
      return instance;
    }
    return STATIC_CLIENT_VIEW;
  }

  private $wireStructuralSlots(
    instance: TemplateInstance,
    meta: TemplateBlockMeta,
    elements: readonly (Node | undefined)[],
    pendingSlots: PendingSlot[],
    pendingSlotCount: number,
  ): number {
    if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 4)) {
      const ownerDocument = this.ownerDocument;
      const paths = pathsOf(this, instance);
      const queueAnchor = (slotMeta: TemplateSlot): PendingSlot | undefined => {
        const pending = pendingSlot(elements, slotMeta);
        if (pending) {
          pending.n = ownerDocument.createComment('');
          pendingSlots[pendingSlotCount++] = pending;
        }
        return pending;
      };
      if (meta.c) {
        for (let i = 0; i < meta.c.length; i++) {
          const pending = queueAnchor(meta.c[i][2]);
          if (pending) instance.conds[i] = pending.n as Comment;
        }
      }

      let repeatCount = 0;
      if ((typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 1)) && meta.r) {
        for (const entry of meta.r) {
          const pending = queueAnchor(entry[3]);
          if (!pending) continue;
          instance.repeats[repeatCount++] = createRepeatBinding(instance, entry, paths!, pending.p, pending.n as Comment);
        }
      }

      instance.repeats.length = repeatCount;
    }
    return pendingSlotCount;
  }

  // ═══════════════════════════════════════════════════════════════
  //  SSR hydration — marker-based in-place DOM matching
  // ═══════════════════════════════════════════════════════════════

  /**
   * Hydrate SSR-rendered DOM against compiled template metadata.
   *
   * Component hydration passes its render root, whose children are the
   * section. Block hydration passes the live parent and the exclusive markers
   * around the block's rendered range, so the block adopts that range in place:
   * its nodes never leave the document, and the instance owns every node in it.
   */
  private $hydrate(
    ssrRoot: Node,
    meta: TemplateBlockMeta,
    scope?: ScopeFrame,
    rangeStart?: Node,
    rangeEnd: Node | null = null,
  ): TemplateInstance {
    if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 64)) {
      const ownerDocument = this.ownerDocument;
      // A block range snapshots its nodes once its own markers are gone.
      const instance = createTemplateInstance(ssrRoot, meta, scope);
      const layout = getTemplateSSRLayout(meta);

      if (hasInnerBindings(meta)) {
        const hasStructural = !!((typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 17)) && (meta.c || meta.r));

        let rawTextCount = 0;
        if ((typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 2)) && meta.tx) {
          for (const entry of meta.tx) if (entry[2] === 1) rawTextCount++;
        }
        const needMarkers = (hasStructural ? (meta.c ? MARKER_NEED_COND : 0) | (meta.r ? MARKER_NEED_REPEAT : 0) : 0)
          | (rawTextCount ? MARKER_NEED_RAW : 0);
        const ssrIndex = buildSSRIndex(
          layout,
          ssrRoot,
          needMarkers,
          rangeStart ? rangeStart.nextSibling : ssrRoot.firstChild,
          rangeEnd,
        );
        const ssrElements = ssrIndex.elements;
        const textMarkerBoundaries = meta.tx && needMarkers
          ? getTextMarkerBoundaries(meta, meta.tx)
          : EMPTY_ARR;
        const paths = pathsOf(this, instance);
        if (meta.tx) {
          const targets = instance.targets;
          const rawRanges = ssrIndex.raws.length === rawTextCount ? ssrIndex.raws : null;
          let rawIndex = 0;
          for (let i = 0; i < meta.tx.length; i++) {
            const [slot, parts, raw, textRef] = meta.tx[i];
            const ssrParent = ssrElements[slot[0]];
            if (!ssrParent) continue;
            if (rawTextCount && raw === 1) {
              const rawRange = rawRanges?.[rawIndex++];
              if (!rawRange) continue;
              targets[i] = rawRange[0];
              (instance.raws ??= bindingArray(meta.tx.length))[i] = {
                e: rawRange[1],
                v: (!scope || scopeIsKnown(scope)) && pathsAreKnown(this, parts, paths, scope)
                  ? resolveParts(this, parts, paths, scope)
                  : undefined,
              };
            } else if (raw !== 1) {
              const rootStart = ssrParent === ssrRoot ? rangeStart : undefined;
              const slotEnd = rootStart ? rangeEnd : null;
              const mb = textMarkerBoundaries[i] ?? 0;
              const marker = mb >= RAW_MARKER_BOUNDARY_BASE
                ? ssrIndex.raws[mb - RAW_MARKER_BOUNDARY_BASE - 1]?.[0]
                : mb > 0 && ssrIndex.conds.length === meta.c!.length * 2
                  ? ssrIndex.conds[(mb - 1) * 2]
                  : mb < 0 && ssrIndex.repeats.length === meta.r!.length
                    ? ssrIndex.repeats[-mb - 1].start
                    : null;
              const insertRef = marker?.parentNode === ssrParent
                ? marker
                : textRef
                  ? findByOrdinal(ssrParent, ORDINAL_TYPES[textRef & 3], textRef >> 2, rootStart ? rootStart.nextSibling : ssrParent.firstChild, slotEnd)
                  : null;
              const before = insertRef ?? slotEnd;
              let previous = before ? before.previousSibling : ssrParent.lastChild;
              if (
                previous?.nodeType === 8
                && !(previous as Comment).data
                && previous.previousSibling?.nodeType === 3
              ) {
                previous = previous.previousSibling;
              }
              targets[i] = previous?.nodeType === 3
                ? previous as Text
                : ssrParent.insertBefore(ownerDocument.createTextNode(''), before);
            }
          }
        }

        wireAttrs(this, instance, meta, ssrElements, !this.$mp);

        const staleBase = staleMarkerStack.length;
        try {
          if (hasStructural) {
            const context: SSRHydrationContext = [
              ssrRoot, ssrIndex, rangeStart, rangeEnd, staleMarkerStack,
            ];
            if ((typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 16)) && meta.c) {
              const condsMeta = meta.c;
              const condMarkers = ssrIndex.conds.length === condsMeta.length * 2 ? ssrIndex.conds : null;
              for (let i = 0; i < condsMeta.length; i++) {
                const [, blockIndex, slotMeta] = condsMeta[i];
                const marker = condMarkers?.[i * 2];
                const condAnchor = marker ?? hydrateAnchor(ownerDocument, context, slotMeta);
                let condInst: TemplateInstance | undefined;
                if (marker) {
                  const endMarker = condMarkers![i * 2 + 1];
                  if (marker.nextSibling !== endMarker) {
                    const blockMeta = this.$block(blockIndex, instance.fragment)
                      ?? (typeof blockIndex === 'string' ? requireLazyFragment(blockIndex, this.localName) : undefined);
                    if (blockMeta) {
                      (condInst = this.$hydrate(condAnchor.parentNode ?? ssrRoot, blockMeta, scope, marker, endMarker)).parent = instance;
                    }
                  }
                  if (endMarker) staleMarkerStack.push(endMarker);
                }

                instance.conds[i] = condInst
                  ? (condInst.nodes.length ? staleMarkerStack.push(condAnchor) : condInst.anchor = condAnchor, condInst)
                  : condAnchor;
              }
            }
            if (meta.r) this.$hydrateRepeats(instance, meta.r, context);
          }
          this.$finalize(instance, meta, ssrElements);
          for (let i = staleBase; i < staleMarkerStack.length; i++) {
            staleMarkerStack[i].parentNode?.removeChild(staleMarkerStack[i]);
          }
        } finally {
          staleMarkerStack.length = staleBase;
        }
      } else {
        // Fast path: binding-free SSR templates skip the DOM index walk and marker array.
        this.$finalize(instance, meta, [ssrRoot]);
      }
      if (rangeStart) {
        // The parent still holds this range's boundary markers.
        instance.nodes = rangeNodesArray(rangeStart, rangeEnd, instance);
      }

      return instance;
    }
    return STATIC_CLIENT_VIEW;
  }

  private $hydrateRepeats(
    instance: TemplateInstance,
    repeats: NonNullable<TemplateBlockMeta['r']>,
    context: SSRHydrationContext,
  ): void {
    if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 65) === 65) {
      const [ssrRoot, ssrIndex, , , staleMarkers] = context;
      const scope = instance.scope;
      const paths = pathsOf(this, instance);
      const repMarkers = ssrIndex.repeats.length === repeats.length ? ssrIndex.repeats : null;
      for (let i = 0; i < repeats.length; i++) {
        const [collectionRef, itemVar, blockIndex, slotMeta] = repeats[i];
        const collection = paths![collectionRef];
        const marker = repMarkers?.[i];
        const blockMeta = this.$block(blockIndex, instance.fragment);
        const anchor = marker?.start ?? hydrateAnchor(this.ownerDocument, context, slotMeta);
        const hasCollectionState = this.$hasStateRoot(collection, scope);
        const itemsArr = this.$resolveValue(collection, scope);
        const items = Array.isArray(itemsArr) ? itemsArr as unknown[] : EMPTY_ARR;

        let endMarker: Node | null = marker?.end ?? null;
        let itemMarkers = marker?.items ?? EMPTY_ARR;
        let resync = false;
        const parent = anchor.parentNode;
        let staleRows: Node[] | undefined;
        if (endMarker) {
          staleMarkers.push(endMarker);
          if (anchor.nextSibling!.nodeType === 1) {
            const direct = !hasCollectionState && itemMarkers[0]?.parentNode === parent;
            const nodes = rangeNodesArray(anchor, direct ? itemMarkers[0] : endMarker);
            if (!direct) {
              itemMarkers = EMPTY_ARR;
              if (hasCollectionState) resync = true;
              else staleRows = nodes.splice(1, nodes.length - 2);
            }
            staleMarkers.push(...nodes, (endMarker = endMarker.previousSibling)!);
          }
        }

        const count = blockMeta && parent ? itemMarkers.length : 0;
        const binding = createRepeatBinding(instance, repeats[i], paths!, parent ?? ssrRoot, anchor, hasCollectionState, count);
        const { instances, keyState } = binding;
        if (count) {
          if ((typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) && !this.$ad && hasCollectionState && count !== items.length) {
            console.warn(
              `[webui] hydration: repeat marker count (${count}) ≠ data length (${items.length}) for "${pathString(collection)}"`,
            );
          }
          const partial = isPartialScope(this, collection, scope);
          for (let j = 0; j < count; j++) {
            const known = hasCollectionState && j < items.length;
            if (!known) this.$us = true;
            const item = this.$hydrate(
              parent!,
              blockMeta!,
              { name: itemVar, value: items[j], parent: scope, known, partial },
              itemMarkers[j],
              itemMarkers[j + 1] ?? endMarker,
            );
            item.parent = instance;
            instances[j] = item;
            staleMarkers.push(itemMarkers[j]);
          }
        }

        if (keyState) {
          if (hasCollectionState) seedHydratedRepeatKeys(binding, items);
          else if (staleRows?.length) {
            (instances[0] = createTemplateInstance(parent!, STATIC_META)).nodes = staleRows;
            keyState.keys = [NaN];
          }
        }
        if (resync) syncRepeat(this, binding);
        instance.repeats[i] = binding;
      }
    }
  }

  /**
   * Hook for wiring interactivity (events + refs). This template-only base class
   * does nothing here; the interactive {@link WebUIElement} subclass overrides
   * it. Client wiring and SSR hydration share the compiler-indexed element table.
   */
  protected $finalize(
    _instance: TemplateInstance,
    _meta: TemplateBlockMeta,
    _elements: readonly (Node | undefined)[],
  ): void {}

  /** Whether binding-free client templates can omit wiring for this host. */
  protected $uf(): boolean {
    return this.$finalize === defaultFinalizer;
  }

  // ═══════════════════════════════════════════════════════════════
  //  Reactive update system (static per-section dp + flat targets[])
  // ═══════════════════════════════════════════════════════════════

  /** Reconcile every binding of a complete instance (mount, reconnect, repeat row rebind). */
  $updateInstance(
    instance: TemplateInstance,
    requireKnownState = !!this.$gu,
    root?: string,
  ): void {
    const scope = instance.scope;
    const meta = instance.meta;
    const bp = meta.bp;
    if (
      (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 1))
      && bp && !requireKnownState && scope && !scope.partial
      && (!root || root === scope.name)
      && (!this.$us || scopeIsKnown(scope))
      && instance.targets.length === (bp[3].length + bp[4].length) * 2
    ) {
      patchBpRow(instance, bp, scope.value);
      return;
    }
    if (root) return updateRoot(this, instance, root, requireKnownState);
    if (this.$us && scope && !scopeIsKnown(scope)) return;
    const paths = pathsOf(this, instance);
    for (let i = 0, n = meta.tx?.length ?? 0; i < n; i++) patchTextAt(this, instance, i, paths, requireKnownState);
    for (let i = 0, n = meta.a?.length ?? 0; i < n; i++) patchAttrAt(this, instance, i, paths, requireKnownState);
    for (let i = 0, n = instance.conds.length; i < n; i++) toggleCondIfKnown(this, instance, i, paths, requireKnownState, true);
    for (const rep of instance.repeats) updateRepeatIfKnown(this, rep, requireKnownState, true);
  }

  /** Reconcile one repeat binding (internal hook extended by the opt-in virtual runtime). */
  $ur(binding: RepeatBinding, full?: boolean): void {
    if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 1)) {
      const prev = relaxedPartialHost;
      relaxedPartialHost = null;
      binding.partial = isPartialScope(this, binding.collection, binding.scope);
      try {
        syncRepeat(this, binding, full);
      } finally {
        relaxedPartialHost = prev;
      }
    }
  }

  private $toggleCond(owner: TemplateInstance, index: number, requireKnown?: boolean, cascade?: boolean): void {
    if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 16)) {
      const entry = owner.meta.c?.[index];
      if (!entry) return;
      const slot = owner.conds[index];
      const active = slot && (slot as TemplateInstance).meta ? slot as TemplateInstance : undefined;
      const scope = owner.scope;
      if (evalCondition(this, entry[0], scope, pathsOf(this, owner))) {
        if (active) {
          if (cascade) this.$updateInstance(active, requireKnown || undefined);
          return;
        }

        const anchor = slot as Comment | undefined;
        const container = anchor?.parentNode as (ParentNode & Node) | null;
        if (!anchor || !container) return;
        const instance = this.$createBlockInstance(
          entry[1],
          scope,
          owner,
          container,
        );
        if (!instance) return;
        owner.conds[index] = instance;
        const nodes = instance.nodes;
        this.$insertInstanceBefore(anchor.nextSibling, container, instance);
        if (nodes.length) {
          swapOwnedRange(owner, anchor, nodes);
          anchor.remove();
        } else {
          instance.anchor = anchor;
        }
        this.$changeStructure();
      } else if (active) {
        const first = active.nodes[0];
        const container = first?.parentNode;
        let anchor = active.anchor;
        if (first && container) {
          container.insertBefore(anchor = this.ownerDocument.createComment(''), first);
          swapOwnedRange(owner, active.nodes, anchor, lastInstanceNode(active));
        }
        this.$removeInstance(active);
        owner.conds[index] = anchor;
        this.$changeStructure();
      } else if (slot && (slot as Comment).data === MARKER_COND_START) {
        // Reconciled to known-inactive: end provisional empty-SSR body tracking.
        (slot as Comment).data = '';
      }
    }
  }

  // ── Value resolution ──────────────────────────────────────────

  $resolveValue(path: PathSpec, scope?: ScopeFrame, dotless?: 1): unknown;
  $resolveValue(path: PathSpec, scope?: unknown, dotless?: 1): unknown {
    const root = dotless && typeof path === 'string' ? path : pathRoot(path);
    const frame = findScope(root, scope as ScopeFrame | undefined);
    const state = this.$ts;
    const value = frame
      ? frame.value
      : state && Object.hasOwn(state, root) && !hasAuthoredMember(this, root)
        ? state[root]
        : (this as Record<string, unknown>)[root];
    return typeof path === 'string'
      ? (path.length === root.length ? value : dotWalk(value, path, root.length + 1))
      : dotWalk(value, path, 1);
  }

  /** Return whether a binding path's scope or component value is available. */
  $hasStateRoot(path: PathSpec, scope?: ScopeFrame): boolean {
    const root = pathRoot(path);
    const frame = findScope(root, scope);
    if (frame
      ? frame.known === false
      : !hasAuthoredMember(this, root)
        && !(this.$ts && Object.hasOwn(this.$ts, root))) {
      return false;
    }
    return relaxedPartialHost === this
      || !(frame ? frame.partial : this.$pr?.has(root))
      || !!dotWalk(
        frame ? frame.value : this.$ts![root],
        path,
        typeof path === 'string' ? root.length + 1 : 1,
        true,
      );
  }

  // ── Block instance management ─────────────────────────────────

  $block(blockIndex: TemplateBlockReference, fragment?: TemplateMeta): TemplateBlockMeta | undefined {
    if (typeof blockIndex === 'string') return findLazyFragment(blockIndex, this.localName);
    return blockIndex < 0 ? fragment?.b?.[-blockIndex - 1] : this.$meta?.b?.[blockIndex];
  }

  $createBlockInstance(
    blockIndex: TemplateBlockReference,
    scope: ScopeFrame | undefined,
    parent: TemplateInstance,
    container: ParentNode & Node,
  ): TemplateInstance | null {
    if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 4)) {
      const bm = typeof blockIndex === 'number'
        ? this.$block(blockIndex, parent.fragment)
        : requireLazyFragment(blockIndex, this.localName);
      if (!bm) {
        if (typeof blockIndex === 'number' && blockIndex < 0) {
          fail(
            typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
              ? 'Missing lazy block. Reload matching resources.'
              : 'Missing.',
          );
        }
        return null;
      }
      const doc = this.ownerDocument;
      if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 1)) {
        const plan = scope && !scope.partial && !this.$us && getBpPlan(bm, container, doc);
        if (plan) {
          try {
            return mountBpRow(bm, plan, scope!.value, scope!.name, scope!.parent, parent, container);
          } finally {
            bpSlots.length = 0;
          }
        }
      }
      const staging = createStagingRoot(doc, bm, container.nodeType === 1 ? container as Element : undefined);
      const inst = this.$wire(staging, bm, scope);
      // Snapshot own root nodes before initial updates expand nested repeats.
      inst.nodes = childNodesArray(staging);
      this.$updateInstance(inst, false);
      inst.repeats.length || inst.conds.length
        ? replaceInstanceContainer(inst, staging, container)
        : (inst.container = container);
      inst.parent = parent;
      return inst;
    }
    return null;
  }

  $removeInstance(instance: TemplateInstance): void {
    this.$disposeInstance(instance, true);
  }

  $mb(
    rep: RepeatBinding,
    items: readonly unknown[],
    start: number,
    end: number,
    container: ParentNode & Node,
    out: TemplateInstance[],
    outStart: number,
    ref: Node | null,
    beforeInsert?: () => Node | null,
  ): number {
    if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 5) === 5) {
      if (rep.partial || this.$us) return -1;
      const bm = this.$block(rep.blockIndex, rep.owner.fragment);
      const plan = getBpPlan(bm, container, this.ownerDocument);
      if (!plan) return -1;
      const directFrag = !beforeInsert && !ref && container.nodeType === 11 && !(container as ShadowRoot).host;
      const frag = directFrag ? container : (end - start > 1 ? document.createDocumentFragment() : null);
      const itemVar = rep.itemVar;
      const parentScope = rep.scope;
      const owner = rep.owner;
      // When replacing existing rows (`beforeInsert`), the caller passes a
      // detached staging array as `out` so exceptions never leave detached rows in `rep.instances`.
      let cursor = outStart;
      try {
        for (let idx = start; idx < end; idx++) {
          const inst = mountBpRow(bm!, plan, items[idx], itemVar, parentScope, owner, container);
          if (frag) frag.appendChild(inst.nodes[0]);
          out[cursor++] = inst;
        }
      } finally {
        bpSlots.length = 0;
      }
      if (beforeInsert) ref = beforeInsert();
      if (!directFrag && cursor > outStart) container.insertBefore(frag ?? out[outStart].nodes[0], ref);
      return cursor;
    }
    return -1;
  }

  $bp(
    rep: RepeatBinding,
    instances: readonly TemplateInstance[],
    items: readonly unknown[],
    count: number,
    d0: number,
    d1: number,
    lo: number,
    hi: number,
  ): boolean {
    if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 1)) {
      if (rep.partial || this.$us) return false;
      const bp = instances[0]?.meta.bp;
      if (!bp) return false;
      const expectedLen = (bp[3].length + bp[4].length) * 2;
      if (count <= 2) {
        return applyBpRow(instances[d0], bp, items[d0], expectedLen)
          && (count === 1 || applyBpRow(instances[d1], bp, items[d1], expectedLen));
      }
      for (let i = lo; i <= hi; i++) {
        const s = instances[i].scope!;
        if ((s.u || !Object.is(s.value, items[i])) && !applyBpRow(instances[i], bp, items[i], expectedLen)) {
          return false;
        }
      }
      return true;
    }
    return false;
  }

  $rr(rep: RepeatBinding, container: ParentNode & Node, noFallback?: boolean): boolean {
    if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 1)) {
      const insts = rep.instances, a = rep.start;
      const lead = container.firstChild;
      const keepLead = !!(noFallback && lead && lead !== a && lead.nodeType === 8 && lead.nextSibling === a);
      if (container.nodeType === 1 && a && (a === lead || keepLead)
        && a.nextSibling === insts[0]?.nodes[0] && lastInstanceNode(insts[insts.length - 1]) === container.lastChild) {
        const m0 = insts[0]?.meta;
        const bpOnly = !!m0?.bp && (!!rep.bpUniform || insts.every(i => i.meta === m0));
        if (!bpOnly) for (const inst of insts) this.$disposeInstance(inst, 2);
        rep.bpUniform = undefined;
        componentStyleRuntime?.cb?.([container]);
        withRenderRemoval(a, null, () => {
          container.textContent = '';
          if (keepLead) container.appendChild(lead!);
          container.appendChild(a);
        });
        return true;
      }
      if (noFallback) return false;
      rep.bpUniform = undefined;
      for (const inst of insts) this.$removeInstance(inst);
    }
    return true;
  }

  private $disposeInstance(root: TemplateInstance, removeNodes: boolean | 2, retainFragments?: boolean): void {
    let stack: TemplateInstance[] | undefined;
    for (let instance: TemplateInstance | undefined = root; instance; instance = stack?.pop()) {
      if (retainFragments && instance.fragment) {
        (this.$rf ??= new Set()).add(instance.fragment);
      }
      if (instance.refs || instance.listeners) disposeInstanceEffects(this, instance, !!removeNodes);
      if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 1)) {
        for (const repeat of instance.repeats) {
          if (
            removeNodes !== true || retainFragments || repeat.instances.length < 2
            || !repeat.container || repeat.container !== instance.container
            || !this.$rr(repeat, repeat.container, true)
          ) {
            for (const child of repeat.instances) (stack ??= []).push(child);
          }
          repeat.instances.length = 0;
          repeat.container = repeat.start = null;
          if (repeat.keyState) clearRepeatKeyState(repeat.keyState);
        }
      }
      if (removeNodes === true) removeInstanceNodes(instance.nodes);
      for (const slot of instance.conds) {
        if (slot && (slot as TemplateInstance).meta) (stack ??= []).push(slot as TemplateInstance);
      }
      instance.scope = instance.parent = instance.raws = instance.fragment = instance.anchor = undefined;
      instance.container = null;
      instance.nodes.length = instance.targets.length =
        instance.conds.length = instance.repeats.length = 0;
    }
  }

  $changeStructure(): void {}

  $insertInstanceBefore(ref: Node | null, container: ParentNode & Node, instance: TemplateInstance): void {
    if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 17)) {
      replaceInstanceContainer(instance, instance.container, container);
      withBootstrap(this.$ds, () => moveInstanceBefore(ref, container, instance));
    }
  }
}

function withBootstrap(state: Record<string, unknown> | undefined, fn: () => void): void {
  const prev = activeBootstrapState;
  activeBootstrapState = state;
  try {
    fn();
  } finally {
    activeBootstrapState = prev;
  }
}

function captureDescendantState(
  host: TemplateElement,
  state: Record<string, unknown>,
  explicit?: boolean,
): void {
  const ds = templateMeta(host)?.ds;
  if (!ds) return;
  const keep = !explicit ? host['$dw'] : undefined;
  const record = explicit && host['$deferredSSR'];
  for (const key of ds === 1 ? Object.keys(state) : ds) {
    if (!keep?.has(key) && Object.hasOwn(state, key)) {
      (host['$ds'] ??= {})[key] = state[key];
      if (record) (host['$dw'] ??= new Set()).add(key);
    }
  }
}

function isPartialScope(host: TemplateElement, path: PathSpec, scope?: ScopeFrame): boolean {
  const root = pathRoot(path);
  const frame = findScope(root, scope);
  return !!(frame ? frame.partial : host['$pr']?.has(root));
}

function createStagingRoot(
  owner: Document,
  meta: TemplateBlockMeta,
  context?: Element,
): Element | DocumentFragment {
  const staging = !context || context instanceof HTMLElement
    ? cloneTemplateContent(meta, owner)
    : createTemplateContainer(owner, context);
  if (staging.nodeType === 1) staging.appendChild(cloneTemplateContent(meta, owner, staging as Element));
  if (checkBlockFlag(meta, staging)) customElements.upgrade(staging);
  return staging;
}

function withRenderRemoval(start: Node, end: Node | null | undefined, fn: () => void): void {
  const prev = renderWork?.m(start, end);
  try {
    fn();
  } finally {
    renderWork?.u(prev);
  }
}

function removeInstanceNodes(nodes: readonly Node[]): void {
  componentStyleRuntime?.cb?.(nodes);
  for (const node of nodes) {
    const prev = renderWork?.m(node);
    try {
      node.parentNode?.removeChild(node);
    } finally {
      renderWork?.u(prev);
    }
  }
}

/** Internal parent-binding write, shared by SSR priming and reactive patches. */
export function writeComplexProperty(
  element: Element,
  name: string,
  value: unknown,
  replayAfterHydration: boolean,
): void {
  const target = element as unknown as Record<string | symbol, unknown>;
  const setStateKey = target[WEBUI_SET_STATE_KEY];
  if (typeof setStateKey === 'function') {
    const host = element as TemplateElement;
    if (!host['$hydrated'] && !host['$mp'] && (!replayAfterHydration || !element.isConnected)) {
      const pu = replayAfterHydration && host.$pu;
      if (pu && name in pu) return void (pu[name] = value);
      return queuePendingParentState(element, name, value, replayAfterHydration);
    }
    if ((setStateKey as (key: string, value: unknown) => boolean).call(element, name, value)) {
      if (!batchingRender) host[FLUSH_UPDATES]?.();
      return;
    }
  } else if (isUnupgradedWebUITarget(element)) {
    if (replayAfterHydration) delete target[name];
    return queuePendingParentState(element, name, value, replayAfterHydration);
  }
  target[name] = value;
}

function hydrateAnchor(
  ownerDocument: Document,
  context: SSRHydrationContext,
  slot: TemplateSlot,
): Comment {
  const parent = context[1].elements[slot[0]] ?? context[0];
  const start = parent === context[0] ? context[2] : undefined;
  return parent.insertBefore(
    ownerDocument.createComment(''),
    rangeChildAt(start ? start.nextSibling : parent.firstChild, start ? context[3] : null, slot[1]),
  );
}

function offListener(l: { t: EventTarget; e: string; c?: boolean } & EventListenerObject): void {
  l.t.removeEventListener(l.e, l, l.c);
}

function disposeInstanceEffects(
  host: TemplateElement,
  instance: TemplateInstance,
  removeNodes: boolean,
): void {
  const { refs, listeners } = instance;
  if (refs) {
    if (removeNodes) {
      const target = host as unknown as Record<string, unknown>;
      for (let i = 0; i < refs.length; i += 2) {
        const name = refs[i] as string;
        if (target[name] === refs[i + 1]) target[name] = undefined;
      }
    }
    refs.length = 0;
  }
  if (listeners) {
    if (Array.isArray(listeners)) {
      for (const l of listeners) offListener(l);
      listeners.length = 0;
    } else {
      offListener(listeners);
      instance.listeners = undefined;
    }
  }
}

function pathsOf(host: TemplateElement, instance: TemplateInstance): readonly PathSpec[] | undefined {
  return (instance.fragment ?? host['$meta'])?.p;
}

function templateMeta(host: TemplateElement): TemplateMeta | undefined {
  return host['$meta'] ?? (host.localName ? getTemplate(host.localName) : undefined);
}

function usesTemplateState(host: TemplateElement, key: string): boolean {
  const meta = templateMeta(host);
  return !!meta && templateHasRoot(meta, key) && !hasAuthoredMember(host, key);
}

function setStateKey(host: TemplateElement, key: string, value: unknown, own?: boolean): boolean {
  const rec = host as unknown as Record<string, unknown>;
  const isObs = host['$on']().has(key);
  if (isObs && key in host) return (rec[key] = value, true);
  if (isObs || own) {
    rec[isObs ? `_${key}` : key] = value;
    host[REQUEST_UPDATE](key);
    return true;
  }
  return usesTemplateState(host, key) && (host['$st'](key, value), true);
}

function wireAttrs(
  host: TemplateElement,
  instance: TemplateInstance,
  meta: TemplateBlockMeta,
  elements: readonly (Node | undefined)[],
  primeSSRComplexProperties?: boolean,
): void {
  const { a, ag, bp } = meta;
  const txLen = meta.tx?.length ?? 0;
  const targets = instance.targets;
  if (a && ag) {
    const paths = primeSSRComplexProperties ? pathsOf(host, instance) : undefined;
    for (const [targetIndex, start, count] of ag) {
      const element = elements[targetIndex] as Element | undefined;
      if (element?.nodeType !== 1) continue;
      for (let j = 0; j < count; j++) {
        const idx = start + j;
        targets[txLen + idx] = element;
        if (primeSSRComplexProperties && (a[idx][1] === ATTR_KIND_COMPLEX || a[idx][1] === ATTR_KIND_PROP_BOOL_PRIME)) {
          patchAttrAt(host, instance, idx, paths, true, true);
        }
      }
    }
  }
  if (bp) {
    const tc = targets.length >> 1;
    for (let i = tc; i--;) if (!targets[i]) { targets.length = tc; break; }
  }
}

let mismatchModule: typeof import('./hydration-mismatch.js') | undefined;

function freezeMismatchLeaf(v: unknown, asText?: boolean): unknown {
  if (v == null || typeof v !== 'object') return v;
  let snap: object;
  if (Array.isArray(v)) snap = new Array(v.length);
  else {
    snap = {};
    for (const k in v) if (Object.hasOwn(v, k)) { (snap as { _?: 1 })._ = 1; break; }
  }
  if (asText) {
    const text = String(v);
    Object.defineProperty(snap, 'toString', { value: () => text });
  }
  return snap;
}

function snapshotHydrationMismatch(
  host: TemplateElement,
  writes: ReadonlySet<string>,
  root: TemplateInstance,
): {
  readonly writes: Set<string>;
  readonly root: TemplateInstance;
  readonly ctx: MismatchContext;
} {
  const ownerMeta = host['$meta'];
  const partsByScope = new Map<ScopeFrame | undefined, Map<readonly CompiledAttrPart[], string>>();
  const valsByScope = new Map<ScopeFrame | undefined, Map<PathSpec, unknown>>();

  const saveParts = (
    snapScope: ScopeFrame | undefined,
    parts: readonly CompiledAttrPart[],
    paths: readonly PathSpec[] | undefined,
    srcScope: ScopeFrame | undefined,
  ): void => {
    let m = partsByScope.get(snapScope);
    if (!m) partsByScope.set(snapScope, m = new Map());
    if (!m.has(parts)) m.set(parts, resolveParts(host, parts, paths, srcScope));
  };
  const saveVal = (
    snapScope: ScopeFrame | undefined,
    path: PathSpec,
    value: unknown,
  ): void => {
    let m = valsByScope.get(snapScope);
    if (!m) valsByScope.set(snapScope, m = new Map());
    if (!m.has(path)) m.set(path, value);
  };
  const snapCond = (
    cond: CompiledCondition,
    paths: readonly PathSpec[] | undefined,
    srcScope: ScopeFrame | undefined,
  ): CompiledCondition => {
    const result = evalCondition(host, cond, srcScope, paths);
    return [() => result, EMPTY_ARR];
  };

  const clonedMap = new Map<TemplateInstance, TemplateInstance>();
  const scopeMap = new Map<ScopeFrame, ScopeFrame>();
  const cloneScope = (s: ScopeFrame | undefined): ScopeFrame | undefined => {
    if (!s) return undefined;
    let out = scopeMap.get(s);
    if (!out) {
      out = { name: s.name, value: undefined, parent: cloneScope(s.parent) };
      scopeMap.set(s, out);
    }
    return out;
  };

  const reachable = new Set<TemplateInstance>([root]);
  const stack: TemplateInstance[] = [root];
  const postOrder: TemplateInstance[] = [];
  while (stack.length) {
    const inst = stack.pop()!;
    postOrder.push(inst);
    const im = inst.meta;
    const idp = im.dp;
    if (!idp) {
      if (inst !== root) {
        for (const s of inst.conds) {
          if (s && (s as TemplateInstance).meta) {
            reachable.add(s as TemplateInstance);
            stack.push(s as TemplateInstance);
          }
        }
      }
      continue;
    }
    const txLen = im.tx?.length ?? 0;
    const attrLen = im.a?.length ?? 0;
    const condLen = im.c?.length ?? 0;
    const condEnd = txLen + attrLen + condLen;
    const condDescEnd = condEnd + condLen;
    for (const w of writes) {
      if (!Object.hasOwn(idp, w)) continue;
      const slots = idp[w];
      for (let si = 0; si < slots.length; si++) {
        const slot = slots[si];
        const k = slot < 0 ? ~slot : slot - condEnd;
        if (slot < 0 && k >= condLen) {
          const children = inst.repeats[k - condLen]?.instances;
          if (children) {
            for (const c of children) if (!reachable.has(c)) { reachable.add(c); stack.push(c); }
          }
        } else if (k >= 0 && k < condLen) {
          const s = inst.conds[k];
          if (s && (s as TemplateInstance).meta && !reachable.has(s as TemplateInstance)) {
            reachable.add(s as TemplateInstance);
            stack.push(s as TemplateInstance);
          }
        }
      }
    }
  }
  for (let i = postOrder.length - 1; i >= 0; i--) {
    const src = postOrder[i];
    const m = src.meta;
    const paths = (src.fragment ?? ownerMeta)?.p;
    const snapScope = cloneScope(src.scope);
    const txLen = m.tx?.length ?? 0;
    const attrLen = m.a?.length ?? 0;
    const condLen = m.c?.length ?? 0;
    const dp = m.dp;
    let visitAll = !dp && src !== root;
    let hitText: Set<number> | undefined;
    let hitAttr: Set<number> | undefined;
    let hitCond: Set<number> | undefined;
    let hitRep: Set<number> | undefined;
    if (dp) {
      const attrEnd = txLen + attrLen;
      const condDescEnd = attrEnd + condLen * 2;
      for (const w of writes) {
        if (!Object.hasOwn(dp, w)) continue;
        const slots = dp[w];
        for (let si = 0; si < slots.length; si++) {
          const slot = slots[si];
          if (slot < 0) continue;
          if (slot < txLen) (hitText ??= new Set()).add(slot);
          else if (slot < attrEnd) (hitAttr ??= new Set()).add(slot - txLen);
          else if (slot < condDescEnd) {
            const ci = slot - (slot >= attrEnd + condLen ? attrEnd + condLen : attrEnd);
            (hitCond ??= new Set()).add(ci);
          } else (hitRep ??= new Set()).add(slot - condDescEnd);
        }
      }
    }
    const targets = new Array<Node | undefined>(src.targets.length);
    let snapA: TemplateBlockMeta['a'];
    let snapC: TemplateBlockMeta['c'];
    if (m.tx && (visitAll || hitText)) {
      for (let t = 0; t < txLen; t++) {
        if (!visitAll && !hitText!.has(t)) continue;
        const entry = m.tx[t];
        const node = src.targets[t];
        if (!node) continue;
        targets[t] = { data: (node as CharacterData).data } as unknown as Node;
        if (entry[2] !== 1) saveParts(snapScope, entry[1], paths, src.scope);
      }
    }
    if (m.a && (visitAll || hitAttr)) {
      for (let ai = 0; ai < attrLen; ai++) {
        if (!visitAll && !hitAttr!.has(ai)) continue;
        const attr = m.a[ai];
        const node = src.targets[txLen + ai];
        if (!node) continue;
        const el = node as Element & Record<string, unknown>;
        const [attrName, kind, operand] = attr;
        const has = el.hasAttribute(attrName);
        const val = has ? el.getAttribute(attrName) : null;
        const snapEl: Record<string, unknown> = {
          localName: el.localName,
          hasAttribute: (n: string) => n === attrName && has,
          getAttribute: (n: string) => (n === attrName ? val : null),
        };
        if (
          kind === 0 &&
          (attrName === 'value' || attrName === 'checked' || attrName === 'selected') &&
          attrName in el
        ) snapEl[attrName] = undefined;
        targets[txLen + ai] = snapEl as unknown as Node;
        if (kind === ATTR_KIND_BOOLEAN) {
          snapA ??= m.a.slice();
          snapA[ai] = [attrName, kind, snapCond(operand as CompiledCondition, paths, src.scope)];
        } else if (kind === ATTR_KIND_TEMPLATE) {
          saveParts(snapScope, operand as CompiledAttrPart[], paths, src.scope);
        } else if (kind === 0 && paths) {
          const p = paths[operand as PathRef];
          saveVal(snapScope, p, freezeMismatchLeaf(host.$resolveValue(p, src.scope), true));
        }
      }
    }
    if (m.c && (visitAll || hitCond)) {
      snapC = m.c.slice();
      for (let ci = 0; ci < condLen; ci++) {
        if (!visitAll && !hitCond!.has(ci)) continue;
        const [cond, blockIdx, slot] = m.c[ci];
        snapC[ci] = [snapCond(cond, paths, src.scope), blockIdx, slot];
      }
    }
    const inert = { meta: {}, targets: EMPTY_ARR, conds: EMPTY_ARR, repeats: EMPTY_ARR } as unknown as TemplateInstance;
    const conds = src.conds.map(s => (s && (s as TemplateInstance).meta
      ? clonedMap.get(s as TemplateInstance) ?? inert
      : undefined)) as TemplateInstance['conds'];
    const repeats = src.repeats.map((rep, ri) => {
      const repScope = cloneScope(rep.scope);
      if (visitAll || hitRep?.has(ri)) {
        const col = host.$resolveValue(rep.collection, rep.scope);
        saveVal(repScope, rep.collection, Array.isArray(col) ? new Array(col.length) : undefined);
      }
      return {
        ...rep,
        scope: repScope,
        container: null,
        start: null,
        instances: rep.instances.map(c => clonedMap.get(c) ?? inert),
      };
    });
    clonedMap.set(src, {
      meta: snapA || snapC ? { ...m, a: snapA ?? m.a, c: snapC ?? m.c } : m,
      scope: snapScope,
      fragment: src.fragment,
      container: null,
      nodes: EMPTY_ARR,
      targets,
      conds,
      repeats,
    });
  }

  return {
    writes: new Set(writes),
    root: clonedMap.get(root)!,
    ctx: {
      resolveParts: (parts, _paths, scope) => partsByScope.get(scope)?.get(parts) ?? '',
      resolveValue: (path, scope) => valsByScope.get(scope)?.get(path),
      ownerMeta,
    },
  };
}

function checkHydrationMismatch(host: TemplateElement): void {
  if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
    const writes = host['$pw'];
    host['$pw'] = undefined;
    const root = host['$root'];
    if (!writes || writes.size === 0 || !root || root === STATIC_CLIENT_VIEW) return;
    const tag = host.localName;
    try {
      if (mismatchModule) {
        mismatchModule.reportHydrationMismatch(tag, writes, root, {
          resolveParts: (parts, paths, scope) => resolveParts(host, parts, paths, scope),
          resolveValue: (path, scope) => host.$resolveValue(path, scope),
          ownerMeta: host['$meta'],
        });
        return;
      }
      const snap = snapshotHydrationMismatch(host, writes, root);
      void import('./hydration-mismatch.js').then((m) => {
        mismatchModule = m;
        try {
          m.reportHydrationMismatch(tag, snap.writes, snap.root, snap.ctx);
        } catch { /* diagnostic failure must not surface as unhandled rejection */ }
      }, () => {});
    } catch { /* dev mismatch diagnostic must never abort hydration */ }
  }
}

function installStyles(
  host: TemplateElement,
  meta: TemplateMeta,
  freshShadow?: boolean,
  root?: ShadowRoot | HTMLElement,
  ssrLight?: boolean,
): void {
  const tag = host.localName;
  const styles = requireComponentStyleRuntime(tag, meta, host.ownerDocument, ssrLight);
  if (!styles) return;
  if (observedStyleRuntime !== styles) {
    observedStyleRuntime = styles;
    styles.og?.(handleStyleGuard);
  }
  void styles.install(
    tag,
    root?.nodeType === 11 ? root as ShadowRoot : styleTargetFor(host),
    host,
    !!freshShadow,
    meta,
  )?.catch(console.error);
}

function deliverHydration(this: TemplateElement): void {
  this['$mp'] ||= MOUNTED;
  if (!this['$ra']()) return;
  if (this['$mp'] === MOUNTED) {
    this['$mp'] = HYDRATION_NOTIFIED;
    this['hydratedCallback']();
  }
}

function throwHydrationErrors(errors: unknown[], devMessage?: string): never {
  if (errors.length === 1) throw errors[0];
  throw new AggregateError(errors, devMessage);
}

function finishHydration(host: TemplateElement): void {
  host['$rf'] = undefined;
  templateCacheHooks?.hydrated(host);
  let errs: unknown[] | undefined;
  try { host['$nh'](); } catch (e) { errs = [e]; }
  try { releaseDeferredDescendants(host); } catch (e) { (errs ??= []).push(e); }
  if (errs) {
    throwHydrationErrors(
      errs,
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? 'component callback and deferred descendant hydration failed'
        : undefined,
    );
  }
}

function activateDeferredSSRWithState(
  host: TemplateElement,
  state: Record<string, unknown> | undefined,
  hasBoundaryState: boolean,
): void {
  const meta = host['$meta'];
  if (!host['$deferredSSR'] || !meta) return;
  host['$deferredSSR'] = host['$ready'] = false;
  host['$gu'] = true;
  // The boundary handoff has already been captured. Only the development
  // repeat-mismatch diagnostic needs to know we're inside a deferred mount.
  if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
    host['$pw'] = undefined;
    const wasActivating = host['$ad'];
    host['$ad'] = true;
    try {
      host['$mount'](meta, true, state, hasBoundaryState);
    } finally {
      host['$ad'] = wasActivating;
    }
  } else {
    host['$mount'](meta, true, state, hasBoundaryState);
  }
}

function definePreUpgrade(
  host: Element,
  pu: Record<string, unknown>,
  k: string,
  mode?: 1 | 2,
): void {
  Object.defineProperty(host, k, mode === 2
    ? { configurable: true, enumerable: true, writable: true, value: pu[k] }
    : {
      configurable: true,
      get: () => pu[k],
      set: (v: unknown) => { if (!mode || host.matches(':defined')) pu[k] = v; },
    });
}

/** Capture pre-upgrade own properties matching `@observable` or template roots. */
export function capturePreUpgrade(
  host: TemplateElement,
  observables: ReadonlySet<string>,
): void {
  const rec = host as unknown as Record<string, unknown>;
  let tr: readonly string[] | undefined;
  for (const name of Object.getOwnPropertyNames(host)) {
    const isObs = observables.has(name);
    if (!isObs && !(tr ??= templateMeta(host)?.tr)?.includes(name)) continue;
    const pu = (host.$pu ??= (host.$pk = host.isConnected, Object.create(null) as Record<string, unknown>));
    pu[name] = rec[name];
    if (isObs) delete rec[name];
    else definePreUpgrade(host, pu, name, 1);
  }
}

function takePreUpgrade(host: TemplateElement, mode?: 1 | 2): Record<string, unknown> | undefined {
  const pu = host.$pu;
  if (!pu) return;
  const connected = host.$pk;
  host.$pk = undefined;
  if (mode === 1) blockRenderWork(host, DEFERRED_REASON);
  else host.$pu = undefined;
  const rec = host as unknown as Record<string, unknown>;
  const dr = host['$dr'];
  for (const k in pu) {
    const d = Object.getOwnPropertyDescriptor(rec, k);
    const data = d && 'value' in d;
    if (data && !connected) pu[k] = d.value;
    if (mode === 2) {
      if (d) definePreUpgrade(host, pu, k, 2);
      else if (!dr?.has(k)) rec[k] = pu[k];
    } else if (!mode) delete rec[k];
    else if (data) definePreUpgrade(host, pu, k);
  }
  return pu;
}

function applyLiveMap(
  host: TemplateElement,
  src: Record<string, unknown> | undefined,
  skip?: ReadonlySet<string>,
  own?: boolean,
): void {
  for (const k in src) {
    if (skip?.has(k)) continue;
    if (!setStateKey(host, k, src[k], own)) (host as unknown as Record<string, unknown>)[k] = src[k];
    host[REQUEST_UPDATE](k);
  }
}

function mountTemplate(
  host: TemplateElement,
  meta: TemplateMeta,
  forceSSR: boolean,
  ssrState: Record<string, unknown> | undefined,
  hasBoundaryState: boolean | undefined,
  reconnecting: boolean | undefined,
): void {
  const shadow = host.shadowRoot;
  const shadowInit = meta.sd;
  const renderShadow = shadow ?? (shadowInit
    ? host.attachShadow(shadowInit === 1 ? OPEN_SHADOW : shadowInit)
    : null);
  const resetClientShadow = host['$rs'];
  if (resetClientShadow) host['$rs'] = false;

  let root: ShadowRoot | HTMLElement = host;
  let isSSR = false;
  let clientRoot: Element | DocumentFragment | undefined;
  let freshShadow: boolean | undefined;

  if (reconnecting && (
    meta.c?.length || meta.r?.length
    || !(typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 64))
  )) {
    root = renderShadow ?? host;
    const retained = [...root.children].filter(isComponentStyleMarker);
    componentStyleRuntime?.cb?.(root.children);
    root.replaceChildren(...retained);
  } else if (shadow && !resetClientShadow) {
    root = shadow;
    isSSR = true;
  } else if (!shadowInit && host.firstChild) {
    isSSR = true;
  } else if (renderShadow) {
    freshShadow = !shadow;
    if (resetClientShadow) {
      componentStyleRuntime?.cb?.(renderShadow.children);
      renderShadow.replaceChildren();
    }
    root = renderShadow;
  }

  const ssr = isSSR || forceSSR;
  if (ssr && !reconnecting) host['$sr'] = true;

  installStyles(host, meta, freshShadow, root, ssr && !renderShadow);

  if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 64)) {
    if (isSSR && !forceSSR && !reconnecting) {
      const ancestor = nearestHydrationBarrier(host);
      if (ancestor || host['$sd'](meta)) {
        takePreUpgrade(host, 1);
        host['$deferredSSR'] = host['$ready'] = true;
        if (ancestor) {
          host['$primeSSRStateForDeferral']();
          registerHydrationBarrier(host, ancestor);
        } else {
          host['$dd']();
        }
        return;
      }
    }
  } else if (ssr || meta.se) {
    fail(
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? ((h: TemplateElement) => `<${h.localName}> ${h['$sr']
          ? 'has server-rendered DOM to hydrate, but FEATURE_HYDRATE is disabled in __WEBUI_FEATURES__. Enable hydrate (RUNTIME_FEATURE_HYDRATE) in createRuntimeDefines().'
          : 'was compiled as SSR-only (TemplateMeta.h elided) and cannot mount client-side while FEATURE_HYDRATE is disabled. Pass keepClientTemplates: true (--keep-client-templates) with FEATURE_CLIENT_MOUNT enabled.'}`)(host)
        : 'Missing.',
    );
  }

  let formState: FormHydrationState | undefined;
  let formOk = false;
  if (
    (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 32)) &&
    isSSR && (meta.fc || host['$fc'])
  ) {
    formState = enterFormHydration(root, host, !reconnecting);
  }
  hydrationStart();
  try {
    const preUpgrade = takePreUpgrade(host);
    let liveParentDelta: Record<string, unknown> | undefined;
    try {
      if (!reconnecting) {
        if (isSSR ? host['$su']() : activeBootstrapState) {
          host['$pb'](
            isSSR ? (hasBoundaryState ? ssrState : window.__webui?.state) : activeBootstrapState,
            isSSR && hasBoundaryState,
          );
        }
        host['$dw'] = undefined;
        liveParentDelta = host['$pp'](isSSR);
      }
      if (!isSSR) applyLiveMap(host, preUpgrade, undefined, true);

      if (isSSR) {
        host['$root'] = host['$hydrate'](root, meta);
      } else if ((typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 4)) && !meta.se) {
        clientRoot = createStagingRoot(host.ownerDocument, meta);
        host['$root'] = freshShadow && !hasInnerBindings(meta) && !meta.re && !meta.f &&
            host['$uf']()
          ? STATIC_CLIENT_VIEW
          : host['$wire'](clientRoot, meta);
      } else {
        if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
          console.warn(meta.se
            ? `[WebUI] <${host.localName}> was compiled as SSR-only so its client HTML (TemplateMeta.h) was elided from #webui-data. Pass --keep-client-templates if you instantiate <${host.localName}> imperatively on the client.`
            : `[WebUI] <${host.localName}> was created client-side, but FEATURE_CLIENT_MOUNT is disabled in __WEBUI_FEATURES__.`);
        }
        host['$root'] = STATIC_CLIENT_VIEW;
      }

      if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
        if (hasVirtualPlans(meta) && !(host as { $virtualInstalled?: 1 }).$virtualInstalled) {
          warnMissingVirtualRuntime(host.localName);
        }
        if (isSSR) checkHydrationMismatch(host);
        else host['$pw'] = undefined;
      }

      host['$hydrated'] = host['$ready'] = true;
      unblockRenderWork(host);
      if (isSSR && (liveParentDelta || preUpgrade || reconnecting)) {
        walkInstances(host['$root'], cur => {
          if (cur.raws) for (const raw of cur.raws) if (raw) raw.v = undefined;
        });
        const deferred = host['$dr'];
        applyLiveMap(host, liveParentDelta, deferred);
        applyLiveMap(host, preUpgrade, deferred, true);
      }
      host['$sa']();
      if (isSSR) {
        const writes = host['$dr'];
        if (writes) {
          host['$dr'] = undefined;
          for (const path of writes) markDirty(host, path);
          enqueueRender(host);
        }
        if (host[RENDER_PENDING]) flushRender(host, () => host[RENDER](true, !!writes));
        if (reconnecting) host.$updateInstance(host['$root'], true);
      }
      formOk = true;
    } finally {
      if ((typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 32)) && formState !== undefined) {
        leaveFormHydration(root, host, formState, formOk);
      }
    }

    if ((typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 4)) && clientRoot) {
      let instance = host['$root']!;
      const hasLinks = !!componentStyleRuntime?.hl?.(meta);
      if (hasLinks) {
        if (instance === STATIC_CLIENT_VIEW) instance = host['$root'] = createTemplateInstance(clientRoot, meta);
        instance.nodes = childNodesArray(clientRoot);
      }
      if (instance !== STATIC_CLIENT_VIEW) host.$updateInstance(instance);
      if (hasLinks && deferClientTemplate(host, meta, root, clientRoot, instance)) {
        host['$dm'] = true;
        host['$ready'] = false;
      } else {
        if (instance.repeats.length || instance.conds.length) replaceInstanceContainer(instance, clientRoot, root);
        if (clientRoot.firstChild) withBootstrap(host['$ds'], () => { root.appendChild(clientRoot!); });
        if (instance !== STATIC_CLIENT_VIEW) instance.container = root;
      }
    }
    if (!host['$dm']) finishHydration(host);
  } finally {
    hydrationEnd();
  }
}

function restoreConnection(host: TemplateElement, skipAttrSync?: boolean): void {
  renderWork?.c(host);
  if ((typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 64)) && host['$deferredSSR']) {
    host['$ready'] = true;
    const deferral = ancestorDeferrals.get(host);
    if (!deferral) return host['$dd']();
    detachDeferredAncestor(host);
    const ancestor = nearestHydrationBarrier(host);
    if (ancestor) registerHydrationBarrier(host, ancestor, deferral[1], deferral[2]);
    else releaseAncestorBarrier(host);
    return;
  }
  if (host['$dm']) return;
  hydrationStart();
  try {
    host['$ready'] = true;
    if (host['$dp']) enqueueRender(host);
    if (!skipAttrSync) host['$sa']();
    host['$nh']();
    if (host[RENDER_PENDING]) flushRender(host);
  } finally {
    hydrationEnd();
  }
}

function deferClientTemplate(
  host: TemplateElement,
  meta: TemplateMeta,
  root: ParentNode & Node,
  stagingRoot: Element | DocumentFragment,
  instance: TemplateInstance,
): boolean {
  const ok = (): boolean => host['$root'] === instance && host['$hydrated'];
  return componentStyleRuntime!.il!(
    host, meta, host.shadowRoot, stagingRoot, instance.targets,
    [
      () => { queueRenderWork(host, MOUNT_WORK); },
      () => { finishRenderWork(host, MOUNT_WORK); },
      (append) => {
        const previous = renderWork?.n(host);
        try {
          withBootstrap(host['$ds'], append);
        } catch (error) {
          renderWork?.x(host, error);
          finishRenderWork(host, MOUNT_WORK);
          throw error;
        } finally {
          renderWork?.l(host, previous);
        }
      },
      (error) => { renderWork?.x(host, error); },
      host['hydratedCallback'] !== TemplateElement.prototype['hydratedCallback'],
      () => { if (ok()) host.$updateInstance(instance); },
      () => {
        if (!ok()) return;
        replaceInstanceContainer(instance, stagingRoot, root);
        instance.container = root;
        host['$dm'] = false;
        host['$ready'] = true;
        finishHydration(host);
      },
    ],
  );
}

function writeTemplateState(host: TemplateElement, key: string, value: unknown): boolean {
  let state = host['$ts'];
  if (!state) state = host['$ts'] = Object.create(null) as Record<string, unknown>;
  if (Object.hasOwn(state, key) && Object.is(state[key], value)) return false;
  state[key] = value;
  return true;
}

function recordDeferredWrite(host: TemplateElement, path: string): void {
  blockRenderWork(host, DEFERRED_REASON);
  (host['$dr'] ??= new Set()).add(pathRoot(path));
}

function isDisconnected(host: TemplateElement): unknown {
  return (host['$dq']! & 1) || (host['$mp'] && !host.isConnected);
}

function clearDirty(host: TemplateElement): void {
  host['$dp'] = null;
  host['$dp2'] = undefined;
}

function markDirty(host: TemplateElement, path: string): void {
  const dirty = host['$dp'];
  if (!dirty || dirty === path) host['$dp'] = path;
  else if (typeof dirty === 'string') {
    const dirty2 = host['$dp2'];
    if (!dirty2 || dirty2 === path) host['$dp2'] = path;
    else {
      host['$dp'] = new Set([dirty, dirty2, path]);
      host['$dp2'] = undefined;
    }
  } else dirty.add(path);
}

function toggleCondIfKnown(
  host: TemplateElement,
  owner: TemplateInstance,
  index: number,
  paths: readonly PathSpec[] | undefined,
  requireKnown: boolean,
  cascade?: boolean,
): void {
  const entry = owner.meta.c?.[index];
  if (entry && (!requireKnown || pathsAreKnown(host, entry[0][1], paths, owner.scope))) {
    host['$toggleCond'](owner, index, requireKnown, cascade);
  }
}

function updateRepeatIfKnown(
  host: TemplateElement,
  rep: RepeatBinding | undefined,
  requireKnown: boolean,
  full?: boolean,
): void {
  if (rep && (!requireKnown || host.$hasStateRoot(rep.collection, rep.scope))) {
    host.$ur(rep, full);
  }
}

type WildcardEntry = readonly [
  readonly string[],
  WeakMap<CompiledDepMap, readonly number[] | null>,
];

function resolveWildcards(host: TemplateElement): string | WildcardEntry | null {
  if (host['$wc'] !== undefined) return host['$wc'];
  const dp = host['$meta']?.dp;
  const obs = host['$on']();
  const list = dp ? Object.keys(dp).filter(r => !obs.has(r) && hasAuthoredMember(host, r)) : EMPTY_ARR;
  return (host['$wc'] = list[1] ? [list, new WeakMap()] : list[0] ?? null);
}

function mergeSlots(
  dp: CompiledDepMap,
  [roots, cache]: WildcardEntry,
  attrEnd: number,
  condLen: number,
): readonly number[] | null {
  let result = cache.get(dp);
  if (result !== undefined) return result;
  let merged: Set<number> | undefined;
  for (const r of roots) {
    if (Object.hasOwn(dp, r)) for (const s of dp[r]) (merged ??= new Set()).add(s);
  }
  if (merged) {
    for (let ci = condLen, ce = attrEnd + condLen; ci--;) {
      const m = +merged.delete(attrEnd + ci) | (+merged.delete(ce + ci) * 3) | (+merged.delete(~ci) * 2);
      if (m) merged.add(m > 2 ? ce + ci : m & 1 ? attrEnd + ci : ~ci);
    }
  }
  cache.set(dp, result = merged ? [...merged] : null);
  return result;
}

function updateRoot(
  host: TemplateElement,
  root: TemplateInstance,
  roots: string | WildcardEntry,
  requireKnown: boolean,
  full?: boolean,
): void {
  const gated = host['$us'];
  let stack: TemplateInstance[] | undefined;
  for (let instance: TemplateInstance | undefined = root; instance; instance = stack?.pop()) {
    const meta = instance.meta;
    if (gated && instance.scope && !scopeIsKnown(instance.scope)) continue;
    const dp = meta.dp;
    if (!dp) {
      if (instance !== root) host.$updateInstance(instance, requireKnown);
      continue;
    }
    const textLen = meta.tx?.length ?? 0;
    const attrEnd = textLen + (meta.a?.length ?? 0);
    const condLen = instance.conds.length;
    const slots = typeof roots === 'string'
      ? (Object.hasOwn(dp, roots) ? dp[roots] : null)
      : mergeSlots(dp, roots, attrEnd, condLen);
    if (!slots) continue;
    const paths = pathsOf(host, instance);
    const condEnd = attrEnd + condLen;
    const condDescEnd = condEnd + condLen;

    for (const s of slots) {
      if (s < 0) {
        const k = ~s;
        if (k < condLen) {
          const slot = instance.conds[k];
          if (slot) {
            if ((slot as TemplateInstance).meta) (stack ??= []).push(slot as TemplateInstance);
            else if (
              (slot as Comment).data === MARKER_COND_START
              && host.$block(meta.c![k][1], instance.fragment)?.h === ''
            ) toggleCondIfKnown(host, instance, k, paths, requireKnown);
          }
        } else {
          const children = instance.repeats[k - condLen]?.instances;
          if (children) for (let j = children.length; j--;) (stack ??= []).push(children[j]);
        }
      } else if (s < textLen) {
        patchTextAt(host, instance, s, paths, requireKnown);
      } else if (s < attrEnd) {
        patchAttrAt(host, instance, s - textLen, paths, requireKnown);
      } else if (s < condDescEnd) {
        const desc = s >= condEnd;
        const ci = s - (desc ? condEnd : attrEnd);
        const slot = instance.conds[ci];
        const prev = slot && (slot as TemplateInstance).meta ? slot as TemplateInstance : undefined;
        toggleCondIfKnown(host, instance, ci, paths, requireKnown);
        if (desc && prev && instance.conds[ci] === prev) (stack ??= []).push(prev);
      } else {
        updateRepeatIfKnown(host, instance.repeats[s - condDescEnd], requireKnown, full);
      }
    }
  }
}

function patchTextAt(
  host: TemplateElement,
  instance: TemplateInstance,
  index: number,
  paths: readonly PathSpec[] | undefined,
  requireKnown: boolean,
): void {
  const node = instance.targets[index] as CharacterData | undefined;
  if (!node) return;
  const entry = instance.meta.tx![index];
  const parts = entry[1];
  const scope = instance.scope;
  if (requireKnown && !pathsAreKnown(host, parts, paths, scope)) return;
  const val = resolveParts(host, parts, paths, scope);
  if (entry[2] === 1 && (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 2))) {
    const rawState = instance.raws?.[index];
    if (rawState) patchRawText(node as Comment, rawState, val, instance);
  } else {
    if (instance.meta.bp) {
      const vIdx = instance.meta.tx!.length + (instance.meta.a?.length ?? 0) + index;
      if (vIdx < instance.targets.length) instance.targets[vIdx] = undefined;
    }
    if (node.data !== val) node.data = val;
  }
}

function patchAttrAt(
  host: TemplateElement,
  instance: TemplateInstance,
  attrIndex: number,
  paths: readonly PathSpec[] | undefined,
  requireKnown?: boolean,
  skipReplay?: boolean,
): void {
  const meta = instance.meta;
  const txLen = meta.tx?.length ?? 0;
  const el = instance.targets[txLen + attrIndex] as Element | undefined;
  const entry = meta.a![attrIndex];
  if (!el || !entry) return;
  const scope = instance.scope;
  const [name, kind, operand] = entry;
  const isCond = kind === ATTR_KIND_BOOLEAN || kind >= ATTR_KIND_PROP_BOOL;
  const isTpl = kind === ATTR_KIND_TEMPLATE;
  if (requireKnown && !(
    isCond || isTpl
      ? pathsAreKnown(host, isCond ? (operand as CompiledCondition)[1] : operand as CompiledAttrPart[], paths, scope)
      : host.$hasStateRoot(paths![operand as PathRef], scope)
  )) return;
  const value = isCond
    ? evalCondition(host, operand as CompiledCondition, scope, paths)
    : isTpl
      ? resolveParts(host, operand as CompiledAttrPart[], paths, scope)
      : host.$resolveValue(paths![operand as PathRef], scope, 1);
  if (kind === ATTR_KIND_COMPLEX) return writeComplexProperty(el, name, value, !skipReplay);
  if (kind >= ATTR_KIND_PROP_STRING) {
    const next = isCond ? value : String(value ?? '');
    const target = el as unknown as Record<string, unknown>;
    if (target[name] !== next && !(
      (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 32)) &&
      shouldPreserveFormEdit(host, el, name)
    )) target[name] = next;
    return;
  }
  const text = isCond ? value ? '' : null : value == null ? null : String(value);
  if (meta.bp) {
    const vIdx = txLen + meta.a!.length + txLen + attrIndex;
    if (vIdx < instance.targets.length) instance.targets[vIdx] = undefined;
  }
  if (isCond ? el.hasAttribute(name) === value : el.getAttribute(name) === text) return;
  if (!(el instanceof TemplateElement) && isUnupgradedWebUITarget(el)) {
    blockRenderWork(
      el,
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? 'the component has not upgraded'
        : 'blocked',
    );
  }
  if (text === null) el.removeAttribute(name);
  else el.setAttribute(name, text);
}

function pathsAreKnown(
  host: TemplateElement,
  list: readonly CompiledAttrPart[],
  paths: readonly PathSpec[] | undefined,
  scope?: ScopeFrame,
): boolean {
  for (const item of list) {
    if (typeof item === 'number' && !host.$hasStateRoot(paths![item], scope)) return false;
  }
  return true;
}

function resolveParts(
  host: TemplateElement,
  parts: readonly CompiledAttrPart[],
  paths: readonly PathSpec[] | undefined,
  scope?: ScopeFrame,
): string {
  const first = parts[0];
  if (parts.length === 1 && typeof first === 'number') {
    return String(host.$resolveValue(paths![first], scope, 1) ?? '');
  }
  let result = '';
  for (const p of parts) {
    result += typeof p === 'string' ? p : String(host.$resolveValue(paths![p], scope, 1) ?? '');
  }
  return result;
}

function patchRawText(
  start: Comment,
  state: RawTextState,
  value: string,
  ownerInstance: TemplateInstance,
): void {
  if (state.v === value) return;
  const end = state.e;
  const range = document.createRange();
  range.setStartAfter(start);
  range.setEndBefore(end);
  // Raw state is not compiler output. Enforce Trusted Types before removing DOM.
  const fragment = value ? range.createContextualFragment(value) : undefined;
  withRenderRemoval(start, end, () => range.deleteContents());
  const container = start.parentNode;
  const rawNodes = container === ownerInstance.container
    ? (fragment ? childNodesArray(fragment) : EMPTY_ARR)
    : undefined;
  if (fragment) range.insertNode(fragment);
  if (rawNodes) {
    for (let owner: TemplateInstance | undefined = ownerInstance; owner && owner.container === container; owner = owner.parent) {
      const nodes = owner.nodes;
      const startIndex = nodes.indexOf(start);
      const endIndex = nodes.indexOf(end, startIndex + 1);
      if (startIndex >= 0 && endIndex > startIndex) {
        nodes.splice(startIndex + 1, endIndex - startIndex - 1, ...rawNodes);
      }
    }
  }
  state.v = value;
}

const defaultFinalizer = TemplateElement.prototype['$finalize'];
let warnedMissingVirtual = false;
function hasVirtualPlans(meta: TemplateMeta): boolean {
  if (meta.vp?.length) return true;
  const blocks = meta.b;
  if (blocks) {
    for (let i = 0; i < blocks.length; i++) {
      if (blocks[i].vp?.length) return true;
    }
  }
  return false;
}
function warnMissingVirtualRuntime(tag: string): void {
  if (warnedMissingVirtual) return;
  warnedMissingVirtual = true;
  console.warn(
    `[WebUI] <${tag}> uses virtualized <for>, but ` +
    "'@microsoft/webui-framework/virtual/fixed.js' was not imported before startRuntime(). " +
    'Falling back to ordinary repeat rendering.',
  );
}

function nearestHydrationBarrier(
  start: Element,
  bypass?: Element,
): Element | undefined {
  for (let current: Element = start; ;) {
    let parent: Element | null = current.assignedSlot ?? current.parentElement;
    if (!parent) {
      const root = current.getRootNode?.();
      parent = root?.nodeType === 11 ? (root as ShadowRoot).host ?? null : null;
    }
    if (!parent) return;
    current = parent;
    if (parent === bypass) { bypass = undefined; continue; }
    const te = parent instanceof TemplateElement ? parent : null;
    const m = te ? te['$cm']() : getTemplate(parent.localName);
    if (te ? !m?.th && (te['$deferredSSR'] || !te['$hydrated']) : m && !m.th) return parent;
  }
}

function registerHydrationBarrier(
  child: TemplateElement,
  ancestor: Element,
  hasBoundaryState?: boolean,
  boundaryState?: Record<string, unknown>,
): void {
  detachDeferredAncestor(child);
  ancestorDeferrals.set(child, [ancestor, hasBoundaryState, boundaryState]);
  let list = deferredDescendants.get(ancestor);
  if (!list) deferredDescendants.set(ancestor, list = []);
  list.push(child);
}

function detachDeferredAncestor(child: TemplateElement, clear?: boolean): void {
  const deferral = ancestorDeferrals.get(child);
  const ancestor = deferral?.[0];
  if (ancestor) {
    deferral[0] = undefined;
    const list = deferredDescendants.get(ancestor);
    if (list) {
      const idx = list.indexOf(child);
      if (idx >= 0) list.splice(idx, 1);
      if (!list.length) deferredDescendants.delete(ancestor);
    }
  }
  if (clear) ancestorDeferrals.delete(child);
}

function drainDeferredDescendants(ancestor: Element, out?: TemplateElement[]): void {
  const descendants = deferredDescendants.get(ancestor);
  if (!descendants) return;
  deferredDescendants.delete(ancestor);
  for (const descendant of descendants) {
    const deferral = ancestorDeferrals.get(descendant);
    if (deferral?.[0] === ancestor) {
      deferral[0] = undefined;
      out?.push(descendant);
    }
  }
}

function shouldApplyTemplateSSR(host: TemplateElement, key: string): boolean {
  const meta = templateMeta(host);
  const attr = meta?.tr && templateAttributes(meta)?.[meta.tr.indexOf(key)];
  return !attr || !host.hasAttribute(attr);
}

function releaseAncestorBarrier(host: TemplateElement): void {
  const deferral = ancestorDeferrals.get(host);
  if (!deferral || !host.isConnected) return;
  ancestorDeferrals.delete(host);
  const [, has, state] = deferral;
  if (resumeStreamingRoot?.(host)) return;
  const meta = host['$meta'];
  meta && host['$sd'](meta)
    ? (has ? host['$dds'](state) : host['$dd']())
    : (has ? host['$adb'](state) : host['$activateDeferredSSR']());
}

function releaseDeferredDescendants(ancestor: TemplateElement): void {
  if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 64)) {
    drainDeferredDescendants(ancestor, ancestorReleaseQueue);
    if (ancestorReleaseActive) return;

    ancestorReleaseActive = true;
    let errors: unknown[] | undefined;
    try {
      while (ancestorReleaseIndex < ancestorReleaseQueue.length) {
        const descendant = ancestorReleaseQueue[ancestorReleaseIndex++];
        try {
          releaseAncestorBarrier(descendant);
        } catch (error) {
          (errors ??= []).push(error);
        }
      }
    } finally {
      ancestorReleaseQueue.length = ancestorReleaseIndex = 0;
      ancestorReleaseActive = false;
    }
    if (errors) {
      throwHydrationErrors(
        errors,
        typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
          ? 'multiple deferred descendants failed to hydrate'
          : undefined,
      );
    }
  }
}

function drainDestroy(): void {
  const all = destroyQueued === 3 || observingRender;
  destroyQueued = 0;
  let processed = 0;
  try {
    while (destroyCursor < pendingDestroy.length) {
      const el = pendingDestroy[destroyCursor]!;
      pendingDestroy[destroyCursor++] = undefined;
      if (el['$dq']! & 1) {
        el['$dq'] = 0;
        if (!el.isConnected) {
          el.$destroy();
          if (!all && ++processed >= DESTROY_SYNC_BATCH) break;
        }
      }
    }
  } finally {
    if (destroyCursor >= pendingDestroy.length) {
      pendingDestroy.length = destroyCursor = 0;
    } else if (!destroyQueued) {
      destroyQueued = 2;
      (globalThis as {
        scheduler?: { postTask?: (cb: () => void, o: { priority: string }) => unknown };
      }).scheduler?.postTask?.(drainDestroy, { priority: 'background' }) || setTimeout(drainDestroy);
    }
  }
}

function walkInstances(root: TemplateInstance, visit: (current: TemplateInstance) => void, skipBp?: boolean): void {
  const stack: TemplateInstance[] = [root];
  while (stack.length) {
    const current = stack.pop()!;
    visit(current);
    for (const slot of current.conds) {
      if (slot && (slot as TemplateInstance).meta) stack.push(slot as TemplateInstance);
    }
    for (const repeat of current.repeats) {
      if (!skipBp || !repeat.bpUniform) {
        for (const child of repeat.instances) stack.push(child);
      }
    }
  }
}

function replaceInstanceContainer(
  instance: TemplateInstance,
  previous: (ParentNode & Node) | null,
  next: (ParentNode & Node) | null,
): void {
  if (previous === next) return;
  walkInstances(instance, current => {
    if (current.container === previous) current.container = next;
    for (const repeat of current.repeats) {
      if (repeat.container === previous) {
        repeat.container = next;
        if (repeat.bpUniform) {
          for (const child of repeat.instances) {
            if (child.container === previous) child.container = next;
          }
        }
      }
    }
  }, true);
}

function pathRoot(path: PathSpec): string {
  if (typeof path !== 'string') return path[0];
  const dot = path.indexOf('.');
  return dot < 0 ? path : path.slice(0, dot);
}

function findScope(root: string, scope?: ScopeFrame): ScopeFrame | undefined {
  while (scope && scope.name !== root) scope = scope.parent;
  return scope;
}

function scopeIsKnown(scope?: ScopeFrame): boolean {
  for (; scope; scope = scope.parent) if (scope.known === false) return false;
  return true;
}

/** Swap one live range in every owner that shares its DOM container. */
function swapOwnedRange(
  owner: TemplateInstance,
  current: Node | readonly Node[],
  replacement: Node | readonly Node[],
  rangeLast?: Node | null,
): void {
  const curIsArr = Array.isArray(current);
  const first = curIsArr ? current[0] : current as Node;
  if (!first) return;
  const count = curIsArr ? current.length : 1;
  const last = curIsArr ? current[count - 1] : first;
  const container = first.parentNode;
  const repIsArr = Array.isArray(replacement);
  for (let inst: TemplateInstance | undefined = owner; container && inst && inst.container === container; inst = inst.parent) {
    const nodes = inst.nodes, index = nodes.indexOf(first);
    if (index < 0) continue;
    const end = rangeLast && rangeLast !== last ? nodes.indexOf(rangeLast, index) : -1;
    const span = end >= index ? end - index + 1 : nodes[index + count - 1] === last ? count : 0;
    if (span > 0) {
      if (repIsArr) nodes.splice(index, span, ...replacement);
      else nodes.splice(index, span, replacement as Node);
    }
  }
}
