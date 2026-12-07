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

import { deferTemplateDefinition, getTemplate, templateRuntimeReady } from './template-registry.js';
import { lazyBlockOwner, findLazyFragment, requireLazyFragment } from './lazy-contract.js';
import { templateCacheHooks } from './template-cache-contract.js';
import { cloneTemplateContent, createTemplateContainer } from './template-content.js';
import { getTemplateSSRLayout } from './template-layout.js';
import type {
  TemplateMeta,
  TemplateBlockMeta,
  TemplateBlockReference,
  CompiledAttrPart,
  CompiledCondition,
  CompiledTextRunMeta,
  TemplateSlot,
} from './template.js';
import { hydrationStart, hydrationEnd } from './lifecycle.js';
import {
  batchingRender,
  enqueueRender,
  finishRender,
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
  hasRenderWork,
  invokeRenderCallback,
  MOUNT_WORK,
  observingRender,
  queueRenderWork,
  renderWork,
  STYLE_WORK,
  unblockRenderWork,
  UPDATE_WORK,
  whenRendered,
} from './render-completion.js';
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
  createRepeatKeyState,
  clearRepeatKeyState,
  seedHydratedRepeatKeys,
  syncRepeat,
  dotWalk,
} from './element/diff.js';
import {
  findByOrdinal,
  buildSSRIndex,
  collectTemplateElements,
  rangeChildAt,
  rawMarker,
  type SSRIndex,
} from './element/markers.js';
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
import { templateHasRoot } from './template-roots.js';
import { templateAttributes, templateRootForAttribute } from './attribute-name.js';
import { evaluateCondition } from './template-conditions.js';
import type {
  AttrBinding,
  CondBinding,
  RepeatBinding,
  ScopeFrame,
  TemplateInstance,
  TextBinding,
  PathBindingTypes,
  PathBindings,
} from './element/types.js';
// Type-only import: erased at compile time, so it never creates a runtime edge
// to the diagnostic module. That module's runtime code is reached solely through
// the dynamic `import()` in `$checkHydrationMismatch`, which is what lets a
// production bundler drop it (see the `__WEBUI_DEV__` note below).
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

// ── Caches ──────────────────────────────────────────────────────

/** Encoded next marker boundary per text slot, built once per template. */
const textMarkerBoundaryCache = new WeakMap<TemplateBlockMeta, ArrayLike<number>>();
const RAW_MARKER_BOUNDARY_BASE = 0x40000000;

/**
 * A dynamic node and the static DOM reference captured before wiring mutates
 * the cloned template. Raw HTML owns two nodes; every other slot owns one.
 */
interface PendingSlot {
  parent: Node;
  before: Node | null;
  order: number;
  node: Node | undefined;
  /** Paired raw-HTML end anchor. */
  end?: Comment;
}

function comparePendingSlots(left: PendingSlot, right: PendingSlot): number {
  return left.order - right.order;
}

function pendingSlot(elements: readonly (Node | undefined)[], slot: TemplateSlot): PendingSlot | undefined {
  const [index, before, order = 0] = slot;
  const parent = elements[index];
  if (parent && (parent.nodeType === 1 || parent.nodeType === 11)) {
    return { parent, before: parent.childNodes[before] ?? null, order, node: undefined };
  }
}

/**
 * Insert queued dynamic nodes after all static references have been captured.
 *
 * `order` is local to slots sharing one `(parent, before)` reference. Sorting
 * the complete queue is safe because insertions at different references
 * commute; only colliding slots need a relative order.
 */
function insertPendingSlots(
  slots: PendingSlot[],
  count: number,
): void {
  for (let i = 0; i < count; i++) {
    if (slots[i].order > 0) {
      slots.length = count;
      slots.sort(comparePendingSlots);
      break;
    }
  }
  for (let i = 0; i < count; i++) {
    const slot = slots[i];
    slot.parent.insertBefore(slot.node!, slot.before);
    if (slot.end) slot.parent.insertBefore(slot.end, slot.before);
  }
}

function slotKey(slot: TemplateSlot, orderOffset = 0): string {
  return `${slot[0]},${slot[1]},${(slot[2] ?? 0) + orderOffset}`;
}

function appendPathBinding<T>(bindings: T[], binding: T): T[] {
  if (bindings === EMPTY_ARR) return [binding];
  // One binding's paths are processed together, so only the tail can duplicate it.
  if (bindings[bindings.length - 1] !== binding) bindings.push(binding);
  return bindings;
}

function indexEmptyBody(
  meta: TemplateBlockMeta,
  binding: CondBinding,
  append: (path: string, kind: 'conds', binding: CondBinding) => void,
): void {
  for (const text of meta.tx ?? EMPTY_ARR) {
    for (const part of text[1]) {
      if (typeof part !== 'string') append(part[0], 'conds', binding);
    }
  }
}

/**
 * Resolve the dynamic marker immediately after each text slot.
 *
 * Positive values encode `meta.c` indexes plus one; negative values encode
 * `meta.r` indexes plus one; large positive values encode raw-range indexes.
 * The compiler assigns gapless order values within each static slot.
 */
function getTextMarkerBoundaries(meta: TemplateBlockMeta, texts: CompiledTextRunMeta[]): ArrayLike<number> {
  const cached = textMarkerBoundaryCache.get(meta);
  if (cached) return cached;

  const markers = new Map<string, number>();
  if (meta.c) {
    for (let i = 0; i < meta.c.length; i++) {
      markers.set(slotKey(meta.c[i][2]), i + 1);
    }
  }
  if (meta.r) {
    for (let i = 0; i < meta.r.length; i++) {
      markers.set(slotKey(meta.r[i][3]), -(i + 1));
    }
  }
  let rawIndex = 0;
  for (let i = 0; i < texts.length; i++) {
    if (texts[i][2] !== 1) continue;
    markers.set(
      slotKey(texts[i][0]),
      RAW_MARKER_BOUNDARY_BASE + rawIndex + 1,
    );
    rawIndex++;
  }

  let boundaries: Int32Array | undefined;
  for (let i = 0; i < texts.length; i++) {
    const marker = markers.get(slotKey(texts[i][0], 1));
    if (marker) (boundaries ??= new Int32Array(texts.length))[i] = marker;
  }
  const result = boundaries ?? EMPTY_ARR;
  textMarkerBoundaryCache.set(meta, result);
  return result;
}

// ── Sentinels ───────────────────────────────────────────────────

const EMPTY_ARR: never[] = [];
const EMPTY_SET: ReadonlySet<string> = new Set<string>();
const MISSING_TEMPLATE = 'template metadata is unavailable';
const ancestorReleaseQueue: TemplateElement[] = [];
let ancestorReleaseIndex = 0;
let ancestorReleaseActive = false;
/** Branded single-key state writer used by framework bindings, not public duck typing. */
const WEBUI_SET_STATE_KEY = Symbol.for('microsoft.webui.setStateKey');
/** Branded fatal-stream cleanup hook, invoked before `data-ws` is removed. */
const STREAMING_BOUNDARY_ABANDON = Symbol.for('microsoft.webui.boundaryAbandon');

/** Ancestor-barrier deferral record: `[ancestor, hasBoundaryState, boundaryState]`. */
type AncestorDeferral = [
  ancestor: Element | undefined,
  hasBoundaryState: boolean,
  boundaryState: Record<string, unknown> | undefined,
];

const ancestorDeferrals = new WeakMap<TemplateElement, AncestorDeferral>();
const deferredDescendants = new WeakMap<Element, TemplateElement[]>();

interface PendingParentState {
  readonly values: Record<string, unknown>;
  replay?: Set<string>;
}

interface SSRHydrationContext {
  readonly root: Node;
  readonly index: SSRIndex;
  readonly start: Node | undefined;
  readonly end: Node | null;
  readonly stale: Node[];
}

const pendingParentStateByElement = new WeakMap<Element, PendingParentState>();

const FLAT_BINDINGS: PathBindings = {
  texts: EMPTY_ARR,
  attrs: EMPTY_ARR,
  conds: EMPTY_ARR,
  repeats: EMPTY_ARR,
};

// Unlike a movable or style-gated view, a mounted static root owns no record.
const STATIC_CLIENT_VIEW: TemplateInstance = Object.freeze({
  ...FLAT_BINDINGS, container: null, nodes: EMPTY_ARR,
});
const OPEN_SHADOW: ShadowRootInit = { mode: 'open' };

let observedStyleRuntime: ComponentStyleRuntime | undefined;
let activeBootstrapState: Record<string, unknown> | undefined;
let relaxedPartialHost: TemplateElement | null = null;

function handleStyleGuard(host: HTMLElement, state: number, error?: Error): void {
  if (!state) { queueRenderWork(host, STYLE_WORK); return; }
  const observed = observingRender;
  const previous = observed ? renderWork?.enter(host) : undefined;
  try {
    if (observed && error) renderWork?.fail(host, error);
  } finally {
    if (state > 1) finishRenderWork(host, STYLE_WORK);
    if (observed) renderWork?.leave(host, previous);
  }
}

function bindingArray<T>(entries?: readonly unknown[]): T[] {
  return entries?.length ? new Array<T>(entries.length) : EMPTY_ARR;
}

function createTemplateInstance(
  root: Node, meta: TemplateBlockMeta, scope?: ScopeFrame,
): TemplateInstance {
  const instance: TemplateInstance = {
    scope, container: root as ParentNode & Node, nodes: EMPTY_ARR,
    texts: bindingArray(meta.tx),
    attrs: bindingArray(meta.a),
    conds: bindingArray(meta.c),
    repeats: bindingArray(meta.r),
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
  if (!pending) {
    pending = {
      values: Object.create(null) as Record<string, unknown>,
    };
    pendingParentStateByElement.set(element, pending);
  }
  pending.values[name] = value;
  if (replayAfterHydration) {
    (pending.replay ??= new Set()).add(name);
    // SSR seeding supplies values for DOM that has already rendered.
    blockRenderWork(element, 'the component definition has not loaded');
  }
}

/** Internal seam for compiler-owned hosts defined after a parent state write. */
export function consumePendingParentState(
  element: Element,
  unblock = true,
): PendingParentState | undefined {
  const pending = pendingParentStateByElement.get(element);
  if (pending) {
    pendingParentStateByElement.delete(element);
    if (unblock && pending.replay) unblockRenderWork(element);
  }
  return pending;
}

function isUnupgradedWebUITarget(element: Element): boolean {
  const tagName = element.localName;
  if (tagName.indexOf('-') === -1) return false;
  const ctor = customElements.get(tagName);
  if (ctor) return ctor.prototype instanceof TemplateElement;
  return getTemplate(tagName) !== undefined;
}

type TemplateObservedConstructor = CustomElementConstructor & {
  readonly observedAttributes?: readonly string[];
};

// ── Helper: snapshot child nodes into a pre-allocated array ──────

function childNodesArray(parent: Node): Node[] {
  const children = parent.childNodes;
  const len = children.length;
  const result = new Array<Node>(len);
  for (let i = 0; i < len; i++) result[i] = children[i];
  return result;
}

/** Snapshot the siblings strictly between two block range boundaries. */
function rangeNodesArray(start: Node, end: Node | null): Node[] {
  const first = start.nextSibling;
  if (!first || first === end) return [];
  const second = first.nextSibling;
  if (second === end) return [first];
  if (second?.nextSibling === end) return [first, second];
  const result: Node[] = [first];
  for (let node = second; node && node !== end; node = node.nextSibling) result.push(node);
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
    const existing = ctor.observedAttributes ?? EMPTY_ARR;
    const merged = new Array<string>(existing.length + attrs.length);
    let count = existing.length;
    for (let i = 0; i < count; i++) {
      merged[i] = existing[i];
    }
    for (let attrIndex = 0; attrIndex < attrs.length; attrIndex++) {
      const attrName = attrs[attrIndex];
      if (merged.indexOf(attrName) === -1) merged[count++] = attrName;
    }
    merged.length = count;
    Object.defineProperty(ctor, 'observedAttributes', {
      value: merged,
      configurable: true,
    });
  }
  void requireComponentStyleRuntime(tagName, meta)?.prepareTemplate(meta);
  customElements.define(tagName, ctor);
}

/**
 * Return true for properties intentionally provided by component code.
 *
 * Hidden template state must not shadow authored fields, accessors, or methods.
 * The scan stops at `TemplateElement.prototype`, so native `HTMLElement` properties
 * like `title` and `id` do not block template-only state roots with those names.
 */
function hasAuthoredMember(instance: object, key: string): boolean {
  let proto: object | null = instance;
  while (proto && proto !== TemplateElement.prototype) {
    if (Object.hasOwn(proto, key)) return true;
    proto = Object.getPrototypeOf(proto) as object | null;
  }
  return false;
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
  private $root: TemplateInstance | null = null;
  private $meta?: TemplateMeta;
  declare private $retainedFragments: Set<TemplateBlockMeta> | undefined;
  private $ready = false;
  private $hydrated = false;
  private $deferredClientMount = false;
  private $resetClientShadow = false;
  /** Retained across teardown so reconnect is never mistaken for fresh SSR. */
  private $mountPhase = 0;
  private $deferredSSR = false;
  private $activatingDeferredSSR = false;
  /** True once a repeat produced an SSR item scope whose collection state is
   *  absent on the client. Only these instances need the per-binding
   *  scope-known walk in `$updateInstance`; authored components never set this,
   *  so their update loop skips the walk entirely. */
  private $hasUnknownScopes = false;
  private $templateState: Record<string, unknown> | null = null;
  declare private $pr: Set<string> | undefined;
  declare private $ds: Record<string, unknown> | undefined;
  declare private $dw: Set<string> | undefined;
  private $dirtyPaths: string | Set<string> | null = null;
  [RENDER_PENDING] = 0;
  /** Observable paths written while connected but before hydration finished
   *  (constructor, `@observable` field initializer, or before
   *  `super.connectedCallback()`). Checked against the SSR DOM at `$ready` to
   *  surface hydration mismatches (issue #379). Stays `null` for components
   *  that follow the lifecycle, so the common path allocates nothing. */
  private $preReadyWrites: Set<string> | null = null;
  /** State roots written while lazy SSR hydration is deferred. The values live
   *  in normal authored/template state; this set prevents older bootstrap state
   *  from replacing them and requests one synchronous replay after wiring. */
  declare private $deferredWrites: Set<string> | undefined;
  /** Keep unavailable template-only roots from being replaced by empty values
   *  after a deferred SSR activation. */
  declare private $guardUnknownState: boolean | undefined;
  /** Allocated only for components that evaluate a runtime condition. */
  declare private $resolver:
    | ((path: string, scope?: unknown) => unknown)
    | undefined;
  private $pathIndex?: Map<string, PathBindings> | string;
  /** Bindings that reference non-observable paths — updated on every flush. */
  private $wildcardBindings?: PathBindings | null;

  /** Internal single-key state hook used by compiled parent-to-child bindings. */
  [WEBUI_SET_STATE_KEY](key: string, value: unknown): boolean {
    const wasDeferred = this.$deferredSSR;
    this.$beforeExternalStateWrite();
    const owned = this.$setStateKey(key, value);
    if (owned && wasDeferred) this.$recordDeferredWrite(key);
    this.$afterExternalStateWrite(owned);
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
    // `customElements.upgrade()` installs this class on detached roots without
    // invoking connectedCallback(). Preserve the same marker-driven dormant
    // state those roots would have entered while connected before activation.
    if (!this.$deferredSSR && this.hasAttribute(STREAMED_HOST_ATTR)) {
      this.$deferredSSR = true;
      this.$ready = true;
    }
    if (!this.$deferredSSR) return ACTIVATION_ACTIVATED;
    // Report missing metadata explicitly. A silent no-op would let the
    // coordinator publish completion while this root remained inert.
    const meta = this.$templateMeta();
    if (!meta) {
      blockRenderWork(this, MISSING_TEMPLATE);
      return ACTIVATION_MISSING_TEMPLATE;
    }
    this.$meta = meta;
    if (!this.$shouldActivateOnBoundaryCommit()) {
      // A static host never activates, so this is the only chance to install
      // its styles and retain boundary-local bootstrap state for later wakes.
      this.$installStyles(meta);
      this.$pb(state, true);
      return ACTIVATION_STATIC_HOST_OPT_OUT;
    }
    const ancestor = nearestHydrationBarrier(this, bypassAncestor);
    if (ancestor) {
      registerHydrationBarrier(this, ancestor, true, state);
      return ACTIVATION_ANCESTOR_BARRIER;
    }
    // A root re-activated after its barrier lifted must not keep the stale
    // registration; the boundary state it carried is superseded by `state`.
    clearAncestorDeferral(this);
    this.$activatingDeferredSSR = true;
    try {
      this.$activateDeferredSSR(state);
    } finally {
      this.$activatingDeferredSSR = false;
    }
    return ACTIVATION_ACTIVATED;
  }

  /** Clear element-owned streaming deferral after a fatal stream failure. */
  [STREAMING_BOUNDARY_ABANDON](): void {
    clearAncestorDeferral(this);
    abandonDeferredDescendants(this);
    this.$deferredSSR = false;
    this.$activatingDeferredSSR = false;
    this.$ready = false;
    this.$preReadyWrites = null;
    this.$dw = this.$deferredWrites = undefined;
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
    const tag = this.tagName.toLowerCase();

    if (this.$deferredSSR || (this.$hydrated && this.$root)) {
      this.$restoreConnection();
      return;
    }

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
      !this.$mountPhase &&
      isStreamingHydrationMode() &&
      this.hasAttribute(STREAMED_HOST_ATTR)
    ) {
      this.$deferredSSR = true;
      this.$ready = true;
      if (resumeStreamingRoot?.(this)) return;
      this.$didDeferSSRHydration();
      return;
    }

    const meta = this.$templateMeta();
    if (!meta) {
      blockRenderWork(this, MISSING_TEMPLATE);
      console.warn(
        `[WebUI] Template metadata for <${tag}> not found. ` +
        `Ensure the component is included in the SSR output or registered via __webui.templates.`,
      );
      return;
    }
    this.$meta = meta;
    // Under WebUI's loading contract, deferred scripts run after parsing and
    // blocking scripts follow every component instance they may upgrade.
    // Mount synchronously so super.connectedCallback() is the hydration boundary.
    this.$mount(meta, false, undefined, false, !!this.$mountPhase);
  }

  private $restoreConnection(): void {
    if (this.$deferredSSR) {
      this.$ready = true;
      const deferral = ancestorDeferrals.get(this);
      if (deferral) {
        const ancestor = nearestHydrationBarrier(this);
        if (ancestor) {
          registerHydrationBarrier(this, ancestor, deferral[1], deferral[2]);
          return;
        }
        detachDeferredAncestor(this);
        this.$releaseAncestorBarrier();
      } else {
        this.$didDeferSSRHydration();
      }
      return;
    }
    if (this.$deferredClientMount) return;
    hydrationStart();
    try {
      this.$ready = true;
      this.$syncAuthoredAttributes();
      this.$notifyHydrated();
      if (this[RENDER_PENDING]) flushRender(this);
    } finally {
      hydrationEnd();
    }
  }

  /** Mount the component after children are available. */
  private $mount(
    meta: TemplateMeta,
    forceSSR: boolean,
    ssrState?: Record<string, unknown>,
    hasBoundaryState = false,
    reconnecting = false,
  ): void {
    if (this.$hydrated) return;
    const observed = observingRender;
    const previous = observed ? renderWork?.enter(this) : undefined;
    try {
      this.$mountTemplate(meta, forceSSR, ssrState, hasBoundaryState, reconnecting);
    } catch (error) {
      renderWork?.fail(this, error);
      if (!this.$hydrated && hasRenderWork(this, STYLE_WORK)) {
        componentStyleRuntime?.cancelTemplateMount(null, this);
        finishRenderWork(this, STYLE_WORK);
      }
      throw error;
    } finally {
      if (observed) renderWork?.leave(this, previous);
    }
  }

  private $mountTemplate(
    meta: TemplateMeta,
    forceSSR: boolean,
    ssrState: Record<string, unknown> | undefined,
    hasBoundaryState: boolean,
    reconnecting: boolean,
  ): void {
    // Auto-detect shadow vs light DOM
    const shadow = this.shadowRoot;
    const shadowInit = meta.sd;
    const renderShadow = shadow ?? (shadowInit
      ? this.attachShadow(shadowInit === 1 ? OPEN_SHADOW : shadowInit)
      : null);
    const resetClientShadow = this.$resetClientShadow;
    this.$resetClientShadow = false;
    const remountStructuralTemplate = reconnecting &&
      ((meta.c?.length ?? 0) !== 0 || (meta.r?.length ?? 0) !== 0);

    let root: ShadowRoot | HTMLElement = this;
    let isSSR = false;
    let clientRoot: Element | DocumentFragment | null = null;
    let freshShadow = false;

    if (remountStructuralTemplate) {
      root = renderShadow ?? this;
      const retainedStyles: Element[] = [];
      let child = root.firstElementChild;
      while (child) {
        if (isComponentStyleMarker(child)) retainedStyles.push(child);
        child = child.nextElementSibling;
      }
      root.replaceChildren(...retainedStyles);
    } else if (shadow && !resetClientShadow) {
      // Shadow DOM SSR — declarative shadow root already has content
      root = shadow;
      isSSR = true;
    } else if (!shadowInit && this.firstChild) {
      // SSR light-DOM — element already has server-rendered children.
      // Only treat as SSR when the template does NOT explicitly declare
      // shadow DOM (meta.sd).  When meta.sd is set, existing children
      // are slot content from an SPA partial, not SSR output.
      isSSR = true;
    } else if (renderShadow) {
      // Shadow DOM client-created (or SPA partial with slot content).
      // Existing children are slot content — they stay in light DOM
      // and project through the template's <slot>.
      freshShadow = shadow === null;
      if (resetClientShadow) renderShadow.replaceChildren();
      root = renderShadow;
    }

    // Styles are required even when a compiler-owned SSR host remains dormant.
    // Install them after root selection but before the hydration deferral.
    this.$installStyles(meta, freshShadow, root);

    if (isSSR && !forceSSR && !reconnecting) {
      const ancestor = nearestHydrationBarrier(this);
      if (ancestor) {
        this.$meta = meta;
        this.$deferredSSR = true;
        this.$ready = true;
        this.$primeSSRStateForDeferral();
        registerHydrationBarrier(this, ancestor);
        return;
      }
      if (this.$shouldDeferSSRHydration(meta)) {
        this.$meta = meta;
        this.$deferredSSR = true;
        this.$ready = true;
        this.$didDeferSSRHydration();
        return;
      }
    }

    let deferredHydrationFinish = false;
    hydrationStart();
    try {
      if (!reconnecting) {
        // Seed explicit authored state. A streamed activation (forceSSR)
        // supplies its boundary-local state directly; ordinary hydration
        // defaults to the global `window.__webui.state` handoff. Passing a
        // boundary's state as-is (even when undefined) keeps a stateless
        // streamed boundary from falling back to a later boundary's global
        // state.
        if (isSSR ? this.$shouldApplySSRBootstrapState() : activeBootstrapState) {
          this.$pb(
            isSSR ? (hasBoundaryState ? ssrState : window.__webui?.state) : activeBootstrapState,
            isSSR && hasBoundaryState,
          );
        }
        this.$dw = undefined;
        this.$applyPendingParentState(isSSR);
      }

      if (isSSR) {
        this.$root = this.$hydrate(root, meta);

      } else {
        clientRoot = createStagingRoot(this.ownerDocument, meta);
        this.$root = freshShadow && !meta.tx && !meta.a && !meta.c && !meta.r &&
            !meta.eg && !meta.re && !meta.rf && !meta.f &&
            this.$usesDefaultFinalizer() && this.$updateInstance === defaultUpdater
          ? STATIC_CLIENT_VIEW
          : this.$wire(clientRoot, meta);
      }

      this.$meta = meta;
      this.$hydrated = true;
      this.$ready = true;
      unblockRenderWork(this);
      this.$syncAuthoredAttributes();
      if (isSSR && this.$deferredWrites) this.$replayDeferredWrites();
      if (isSSR && reconnecting) {
        // Retained DOM is client-owned after the first mount. Reconcile roots
        // that are still available while preserving trusted values for any
        // template-only state the client never received.
        invalidateRawValues(this.$root);
        this.$updateInstance(this.$root, true);
      }

      if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
        if (hasVirtualPlans(meta) && !(this as { $virtualInstalled?: 1 }).$virtualInstalled) {
          warnMissingVirtualRuntime(this.localName);
        }
      }

      // SSR only: warn when a pre-ready write left an observable disagreeing
      // with the server-rendered DOM. Client-created components have no SSR
      // content to diverge from. The compile-time guard drops it in production.
      if (isSSR && (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__)) {
        this.$checkHydrationMismatch();
      } else {
        this.$preReadyWrites = null;
      }

      // Client-created components: flush current attr/observable values
      // into the freshly-wired template DOM. Call $updateInstance directly
      // to avoid the path-index build — it will be lazy-built
      // on the first reactive change instead.
      if (!isSSR && clientRoot) {
        deferredHydrationFinish = this.$mountClientTemplate(meta, root, clientRoot, this.$root);
      }
      if (!deferredHydrationFinish) this.$finishHydration();
    } finally {
      hydrationEnd();
    }
  }

  private $mountClientTemplate(
    meta: TemplateMeta,
    root: ParentNode & Node,
    stagingRoot: Element | DocumentFragment,
    instance: TemplateInstance,
  ): boolean {
    if (instance !== STATIC_CLIENT_VIEW) this.$updateInstance(instance);
    const structural = instance.repeats.length !== 0 || instance.conds.length !== 0;
    if (componentStyleRuntime?.hasTemplateLinks(meta)) {
      if (instance === STATIC_CLIENT_VIEW) {
        instance = this.$root = createTemplateInstance(stagingRoot, meta);
      }
      instance.nodes = childNodesArray(stagingRoot);
      if (this.$deferClientTemplate(meta, root, stagingRoot, instance)) {
        this.$deferredClientMount = true;
        this.$ready = false;
        return true;
      }
    }
    if (structural) replaceInstanceContainer(instance, stagingRoot, root);
    appendStagedChildren(root, stagingRoot, this);
    if (instance !== STATIC_CLIENT_VIEW) instance.container = root;
    return false;
  }

  private $deferClientTemplate(
    meta: TemplateMeta,
    root: ParentNode & Node,
    stagingRoot: Element | DocumentFragment,
    instance: TemplateInstance,
  ): boolean {
    return componentStyleRuntime!.installTemplateLinks(
      this, meta, this.shadowRoot, stagingRoot, instance.attrs,
      {
        guarded: () => { queueRenderWork(this, MOUNT_WORK); },
        settled: () => { finishRenderWork(this, MOUNT_WORK); },
        run: (append) => {
          const previous = renderWork?.enter(this);
          const previousBootstrap = activeBootstrapState;
          activeBootstrapState = this.$ds;
          try {
            append();
          } catch (error) {
            renderWork?.fail(this, error);
            finishRenderWork(this, MOUNT_WORK);
            throw error;
          } finally {
            activeBootstrapState = previousBootstrap;
            renderWork?.leave(this, previous);
          }
        },
        failed: (error) => { renderWork?.fail(this, error); },
        hasAuthorHydrationLifecycle:
          this.hydratedCallback !== TemplateElement.prototype.hydratedCallback,
        beforeAppend: () => {
          if (this.$root !== instance || !this.$hydrated) return;
          this.$updateInstance(instance);
          if (instance.repeats.length !== 0 || instance.conds.length !== 0) {
            instance.nodes = childNodesArray(stagingRoot);
          }
        },
        afterAppend: () => {
          if (this.$root !== instance || !this.$hydrated) return;
          replaceInstanceContainer(instance, stagingRoot, root);
          instance.container = root;
          this.$deferredClientMount = false;
          this.$ready = true;
          this.$finishHydration();
        },
      },
    );
  }

  private $installStyles(
    meta: TemplateMeta,
    freshShadow = false,
    root?: ShadowRoot | HTMLElement,
  ): void {
    const tag = this.localName;
    const owner = this.ownerDocument;
    const styles = requireComponentStyleRuntime(tag, meta, owner);
    if (!styles) return;
    if (observedStyleRuntime !== styles) {
      observedStyleRuntime = styles;
      styles.observeLinkGuard?.(handleStyleGuard);
    }
    // Streamed static hosts call this without going through mount selection.
    const styleTarget = root && root.nodeType === 11 && 'host' in root
      ? root as ShadowRoot
      : styleTargetFor(this);
    const installation = styles.install(tag, styleTarget, this, freshShadow, meta);
    if (installation) {
      void installation.catch((error) => {
        console.error(error);
      });
    }
  }

  disconnectedCallback(): void {
    renderWork?.disconnect(this);
    detachDeferredAncestor(this);
    // Schedule teardown on microtask — if the element is re-connected
    // before then (e.g. repeat reconciliation), skip the cleanup.
    if (this.$root || hasRenderWork(this, STYLE_WORK)) {
      queueMicrotask(() => {
        if (!this.isConnected) this.$destroy();
      });
    }
  }

  /**
   * Permanently destroy this component's own bindings and DOM references.
   * Each component is responsible for its own cleanup — child WebUI
   * elements handle theirs via their own `disconnectedCallback`.
   */
  $destroy(): void {
    const hasStyleGuard = hasRenderWork(this, STYLE_WORK);
    destroyRenderWork(this);
    pendingParentStateByElement.delete(this);
    const shadowRoot = this.shadowRoot;
    if (
      (shadowRoot || hasStyleGuard) &&
      componentStyleRuntime?.cancelTemplateMount(shadowRoot, hasStyleGuard ? this : undefined)
    ) {
      this.$resetClientShadow = true;
    }
    if (!this.$root) {
      clearAncestorDeferral(this);
      abandonDeferredDescendants(this);
      this.$deferredSSR = false;
      this.$ready = false;
      this.$hasUnknownScopes = false;
      if (this.$deferredWrites) this.$deferredWrites = undefined;
      return;
    }
    if (this.$root !== STATIC_CLIENT_VIEW) this.$disposeInstance(this.$root, false, true);
    this.$root = null;
    this.$pathIndex = undefined;
    this.$wildcardBindings = undefined;
    this.$dirtyPaths = null;
    this.$preReadyWrites = null;
    this.$hydrated = false;
    this.$deferredClientMount = false;
    this.$ready = false;
    this.$hasUnknownScopes = false;
  }

  attributeChangedCallback(
    name: string,
    oldValue: string | null,
    newValue: string | null,
  ): void {
    if (Object.is(oldValue, newValue)) return;
    const wasDeferred = this.$deferredSSR;
    this.$beforeExternalStateWrite();
    const meta = this.$templateMeta();
    const property = meta && templateRootForAttribute(meta, name);
    let changed = false;
    if (property && !hasAuthoredMember(this, property)) {
      if (wasDeferred) this.$recordDeferredWrite(property);
      changed = this.$setTemplateState(property, newValue);
    }
    this.$afterExternalStateWrite(changed);
  }

  /** Populate component state from server or router state.
   *
   * Decorated properties are set through their reactive setters. Template-only
   * bindings are stored internally so app code does not need public
   * `@observable` fields just to receive server state.
   */
  setState(state: Record<string, unknown>): void {
    const wasDeferred = this.$deferredSSR;
    this.$beforeExternalStateWrite();
    captureDescendantState(this, state, true);
    const keys = Object.keys(state);
    let owned = false;
    for (let i = 0; i < keys.length; i++) {
      const key = keys[i];
      const keyOwned = this.$setStateKey(key, state[key]);
      if (keyOwned && wasDeferred) this.$recordDeferredWrite(key);
      owned = keyOwned || owned;
    }
    this.$afterExternalStateWrite(owned);
    this[FLUSH_UPDATES]();
  }

  protected $observableNames(): ReadonlySet<string> {
    return EMPTY_SET;
  }

  /** Prepare a dormant template host before an external state write. */
  protected $beforeExternalStateWrite(): void {
  }

  /**
   * Finish preparing a dormant template host after an external state write.
   *
   * `applied` is true when the write reached this component's state — an owned
   * key (`setState` / parent binding) or a changed template attribute.
   */
  protected $afterExternalStateWrite(_applied: boolean): void {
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
  protected $shouldDeferSSRHydration(_meta?: TemplateMeta): boolean {
    return false;
  }

  /** Respond after an SSR instance enters or reconnects in deferred mode. */
  protected $didDeferSSRHydration(): void {
  }

  /** Retain boundary-local state when a streamed child remains visibility-deferred. */
  protected $didDeferStreamedSSRHydration(
    _state: Record<string, unknown> | undefined,
  ): void {
    this.$didDeferSSRHydration();
  }

  /** Return this instance's compiled component metadata when available. */
  protected $currentTemplateMetadata(): TemplateMeta | undefined {
    return this.$meta ?? this.$templateMeta();
  }

  /** True when deferred live writes are waiting to replay on activation. */
  protected $hasDeferredWrites(): boolean {
    return this.$deferredWrites !== undefined ||
      pendingParentStateByElement.get(this)?.replay !== undefined;
  }

  /** @internal */
  $releaseAncestorBarrier(): void {
    const deferral = ancestorDeferrals.get(this);
    if (!deferral || !this.isConnected) return;
    ancestorDeferrals.delete(this);
    const [, hasBoundaryState, boundaryState] = deferral;
    if (resumeStreamingRoot?.(this)) return;
    const meta = this.$meta;
    if (meta && this.$shouldDeferSSRHydration(meta)) {
      if (hasBoundaryState) {
        this.$didDeferStreamedSSRHydration(boundaryState);
      } else {
        this.$didDeferSSRHydration();
      }
      return;
    }
    if (hasBoundaryState) {
      this.$activateDeferredSSRFromBoundary(boundaryState);
    } else {
      this.$activateDeferredSSR();
    }
  }

  /**
   * Seed ordinary bootstrap state before a lazy root releases the initial
   * `window.__webui.state` handoff. Values stay in component-local fields, so
   * delayed activation does not retain the page-wide bootstrap object.
   */
  protected $primeSSRStateForDeferral(): void {
    if (this.$shouldApplySSRBootstrapState()) {
      this.$applyInitialState(window.__webui?.state);
    }
    this.$applyPendingParentState(true);
  }

  /** Retain projected bootstrap state on a dormant host before `window.__webui.state` is cleared. */
  protected $pb(
    state: Record<string, unknown> | undefined,
    fromBoundary?: boolean,
  ): void {
    if (fromBoundary) {
      const ds = this.$ds;
      if (ds) for (const k of Object.keys(ds)) if (!this.$dw?.has(k)) delete ds[k];
      const ts = this.$templateState;
      if (ts) {
        for (const k of Object.keys(ts)) {
          if (!this.$deferredWrites?.has(k) && this.$shouldApplyTemplateStateFromSSR(k)) {
            delete ts[k];
            this.$pr?.delete(k);
          }
        }
      }
    }
    this.$applyInitialState(state);
  }

  /**
   * Decide whether a streamed boundary commit should activate this instance.
   * Authored/base components activate immediately; compiler-owned static
   * hosts (`static-host.ts`) opt out to keep their existing
   * dormant-until-state-write contract.
   */
  protected $shouldActivateOnBoundaryCommit(): boolean {
    return true;
  }

  /** Activate a previously deferred SSR instance. `state` is the boundary-local
   *  SSR state supplied by the streaming coordinator; ordinary (non-streaming)
   *  activations omit it and fall back to the global handoff inside `$mount`. */
  protected $activateDeferredSSR(state?: Record<string, unknown>): void {
    this.$activateDeferredSSRWithState(
      state,
      this.$activatingDeferredSSR,
    );
  }

  /**
   * Activate deferred SSR using retained boundary-local state after the
   * streaming coordinator has released its boundary record.
   */
  protected $activateDeferredSSRFromBoundary(
    state?: Record<string, unknown>,
  ): void {
    this.$activateDeferredSSRWithState(state, true);
  }

  private $activateDeferredSSRWithState(
    state: Record<string, unknown> | undefined,
    hasBoundaryState: boolean,
  ): void {
    if (!this.$deferredSSR) return;
    // Both activation owners establish metadata before calling this hook:
    // static hosts retain it in `$mount()`, and streamed roots validate/cache it
    // in the coordinator hook.
    const meta = this.$meta;
    if (!meta) return;
    this.$deferredSSR = false;
    this.$guardUnknownState = true;
    this.$ready = false;
    this.$preReadyWrites = null;
    const wasActivating = this.$activatingDeferredSSR;
    this.$activatingDeferredSSR = true;
    try {
      this.$mount(meta, true, state, hasBoundaryState);
    } finally {
      this.$activatingDeferredSSR = wasActivating;
      // The streamed-host `data-ws` marker is NOT dropped here: the streaming
      // coordinator (`streaming.ts` `invokeActivationHook`) owns successful-path
      // removal in its own `finally`, so every committed root — including
      // no-hook and opt-out (static host) roots — is stripped uniformly, even
      // if this activation threw. Removing it here too would be redundant.
    }
  }

  /** Decide whether this component consumes the global SSR bootstrap state. */
  protected $shouldApplySSRBootstrapState(): boolean {
    return true;
  }

  /** Decide whether a decorated property should be initialized from SSR state. */
  protected $shouldApplySSRState(_key: string): boolean {
    return true;
  }

  /** Sync authored attribute-backed properties after mount. */
  protected $syncAuthoredAttributes(): void {
  }

  /**
   * Runs synchronously once after this instance first hydrates or mounts.
   *
   * Unlike `connectedCallback()`, this hook does not run again on reconnect and
   * is not called until a deferred streamed or static host actually activates.
   */
  protected hydratedCallback(): void {
  }

  protected $notifyHydrated(): void {
    invokeRenderCallback(this, this.$deliverHydration);
  }

  private $deliverHydration(): void {
    if (!this.$mountPhase) this.$mountPhase = MOUNTED;
    if (!this.$reconcileAuthoredState()) return;
    if (this.$mountPhase === MOUNTED) {
      // Latch only the callback being entered, not unrelated pending effects.
      this.$mountPhase = HYDRATION_NOTIFIED;
      this.hydratedCallback();
    }
  }

  private $finishHydration(): void {
    this.$retainedFragments = undefined;
    templateCacheHooks?.hydrated(this);
    let callbackFailed = false;
    let callbackError: unknown;
    try {
      this.$notifyHydrated();
    } catch (error) {
      callbackFailed = true;
      callbackError = error;
    }

    try {
      releaseDeferredDescendants(this);
    } catch (releaseError) {
      if (callbackFailed) {
        throw new AggregateError(
          [callbackError, releaseError],
          'component callback and deferred descendant hydration failed',
        );
      }
      throw releaseError;
    }
    if (callbackFailed) throw callbackError;
  }

  /** Decide whether hidden template state should be initialized from SSR state. */
  protected $shouldApplyTemplateStateFromSSR(key: string): boolean {
    const meta = this.$templateMeta();
    const attr = meta?.tr && templateAttributes(meta)?.[meta.tr.indexOf(key)];
    return !attr || !this.hasAttribute(attr);
  }

  /** Write hidden template state and update bindings that read this root. */
  protected $setTemplateState(key: string, value: unknown): boolean {
    const changed = this.$writeTemplateState(key, value);
    if (this.$pr?.delete(key) || changed) {
      this[REQUEST_UPDATE](key);
      return true;
    }
    return false;
  }

  private $writeTemplateState(key: string, value: unknown): boolean {
    if (!this.$templateState) {
      this.$templateState = Object.create(null) as Record<string, unknown>;
    }
    if (
      Object.hasOwn(this.$templateState, key) &&
      Object.is(this.$templateState[key], value)
    ) return false;
    this.$templateState[key] = value;
    return true;
  }

  private $templateMeta(): TemplateMeta | undefined {
    if (this.$meta) return this.$meta;
    const tag = this.localName;
    return tag ? getTemplate(tag) : undefined;
  }

  private $usesTemplateState(key: string): boolean {
    const meta = this.$templateMeta();
    return !!meta && templateHasRoot(meta, key) && !hasAuthoredMember(this, key);
  }

  /**
   * Route one external state key to an authored observable or hidden template
   * state, returning whether this component *owns* the key.
   *
   * The return is "owned", NOT "value changed": it stays `true` for an owned
   * key even when the write is a no-op. `$patchAttr`'s complex-binding fallback
   * relies on this — a `false` return makes the parent assign a plain DOM
   * property (`el[name] = v`) that would shadow owned template state. Do not
   * "optimize" this to real change-detection.
   */
  private $setStateKey(key: string, value: unknown): boolean {
    if (this.$observableNames().has(key)) {
      (this as Record<string, unknown>)[key] = value;
      return true;
    }
    if (this.$usesTemplateState(key)) {
      this.$setTemplateState(key, value);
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
  private $applyInitialState(state: Record<string, unknown> | undefined, fromParent = false): void {
    if (!state || typeof state !== 'object') return;
    const observableNames = this.$observableNames();
    const deferredWrites = this.$deferredWrites;
    const keys = Object.keys(state);
    for (let i = 0; i < keys.length; i++) {
      const key = keys[i];
      if (deferredWrites?.has(key)) continue;
      const value = state[key];
      if (observableNames.has(key)) {
        if (fromParent || this.$shouldApplySSRState(key)) {
          (this as Record<string, unknown>)[`_${key}`] = value;
        }
      } else if (this.$usesTemplateState(key)) {
        if (fromParent || this.$shouldApplyTemplateStateFromSSR(key)) {
          this.$writeTemplateState(key, value);
          if (fromParent) this.$pr?.delete(key);
          else if (value && typeof value === 'object') {
            (this.$pr ??= new Set()).add(key);
          }
        }
      } else if (fromParent) {
        (this as Record<string, unknown>)[key] = value;
      }
    }
    if (!fromParent) captureDescendantState(this, state);
  }

  /**
   * Apply instance-local state supplied by an SSR parent before this child
   * walks its own bindings. Parent values override page-wide bootstrap keys.
   */
  private $applyPendingParentState(replayAfterHydration: boolean): void {
    const pending = consumePendingParentState(this, false);
    if (!pending) return;

    this.$applyInitialState(pending.values, true);
    const replay = pending.replay;
    if (replayAfterHydration && replay) {
      if (this.$deferredSSR) blockRenderWork(this, 'hydration is deferred');
      const deferredWrites = this.$deferredWrites;
      if (deferredWrites) {
        for (const key of replay) deferredWrites.add(key);
      } else {
        this.$deferredWrites = replay;
      }
    }
  }

  [REQUEST_UPDATE](path?: string): void {
    if (!this.$ready || !this.$root) {
      if (this.$deferredClientMount) return;
      if (path && this.$deferredSSR) this.$recordDeferredWrite(path);
      // A reactive write arrived while connected but before hydration
      // completed. No binding can touch the DOM yet, so record the path and
      // check it against the SSR DOM once hydrated (see #379). Production
      // bundles never allocate the tracking Set.
      if ((typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) && path && this.isConnected) {
        (this.$preReadyWrites ??= new Set()).add(path);
      }
      return;
    }

    if (path) {
      if (this.$root === STATIC_CLIENT_VIEW) return;
      if (this.$pathBindings(path) || this.$wildcardBindings) {
        // Batch path-specific updates via microtask coalescing.
        this.$markDirty(path);
        enqueueRender(this);
      }
      return;
    }

    // Explicit full refresh, not a reactive write.
    this.$dirtyPaths = null;
    const tracked = queueRenderWork(this, UPDATE_WORK, true);
    const previous = tracked ? renderWork?.enter(this) : undefined;
    try {
      this.$updateInstance(this.$root);
    } catch (error) {
      renderWork?.fail(this, error);
      throw error;
    } finally {
      if (tracked) {
        finishRenderWork(this, UPDATE_WORK);
        renderWork?.leave(this, previous);
      }
    }
  }

  private $recordDeferredWrite(path: string): void {
    blockRenderWork(this, 'hydration is deferred');
    (this.$deferredWrites ??= new Set()).add(pathRoot(path));
  }

  private $markDirty(path: string): void {
    const dirty = this.$dirtyPaths;
    if (!dirty || dirty === path) this.$dirtyPaths = path;
    else if (typeof dirty === 'string') this.$dirtyPaths = new Set<string>().add(dirty).add(path);
    else dirty.add(path);
  }

  private $replayDeferredWrites(): void {
    const writes = this.$deferredWrites;
    if (!writes) return;
    this.$deferredWrites = undefined;
    for (const path of writes) this.$markDirty(path);
    enqueueRender(this);
    this[RENDER](true);
  }

  [FLUSH_UPDATES](): void {
    if (this.$mountPhase === MOUNTED) this.$notifyHydrated();
    if (this[RENDER_PENDING]) flushRender(this);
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
    const unavailable = this.$deferredSSR
      ? 'hydration is deferred'
      : !this.$hydrated || !this.$root
        ? 'the component has not mounted'
        : undefined;
    return whenRendered(this, unavailable, callback);
  }

  /** Reconcile authored state; false postpones hydration notification. */
  protected $reconcileAuthoredState(): boolean {
    return true;
  }

  /** True only when this instance's own DOM has completed mounting. */
  protected $canRunAuthoredEffects(): boolean {
    return this.$hydrated && this.$root !== null && this.$ready &&
      !this.$deferredClientMount && this.isConnected;
  }

  private $pathBindings(path: string): PathBindings | null | undefined {
    if (!this.$pathIndex) this.$buildPathIndex();
    const index = this.$pathIndex;
    return index === path ? this.$root : typeof index === 'object' ? index.get(path) : undefined;
  }

  private $restoreDirtyPaths(paths?: IterableIterator<string>): void {
    if (paths) for (const path of paths) this.$markDirty(path);
  }

  /** Flush all queued path updates. Handles re-entrant setter calls. */
  [RENDER](
    requireKnownState = this.$guardUnknownState === true,
  ): void {
    if (!this[RENDER_PENDING]) return;
    if (!this.$ready || !this.$root) {
      this.$dirtyPaths = null;
      finishRender(this);
      return;
    }
    const previousRelaxed = relaxedPartialHost;
    relaxedPartialHost = this;
    try {
      while (this.$dirtyPaths) {
        // Detach the current batch so re-entrant writes are not consumed by it.
        const dirty = this.$dirtyPaths;
        this.$dirtyPaths = null;

        const paths = typeof dirty === 'string' ? undefined : dirty.values();
        let path = typeof dirty === 'string' ? dirty : paths!.next().value;
        try {
          while (path !== undefined) {
            const entry = this.$pathBindings(path);
            if (entry) this.$updateInstance(entry, requireKnownState);
            path = paths?.next().value;
          }
        } catch (error) {
          // The iterator has passed the failed path; retain only its pending tail.
          this.$restoreDirtyPaths(paths);
          throw error;
        }
        // Update wildcard bindings once per flush (not per dirty path)
        if (!this.$pathIndex) this.$buildPathIndex();
        if (this.$wildcardBindings) {
          const wc = this.$wildcardBindings;
          this.$updateInstance(wc, requireKnownState);
        }
      }
    } catch (error) {
      renderWork?.fail(this, error);
      throw error;
    } finally {
      relaxedPartialHost = previousRelaxed;
      // A rejected sink still propagates its error. Release scheduling and keep
      // unprocessed and re-entrant writes, without retrying the failed path.
      finishRender(this);
      if (this.$dirtyPaths) {
        enqueueRender(this);
      }
    }
  }

  // ── Hydration mismatch diagnostic (#379) ──────────────────────
  // A reactive write that runs while the element is connected but before
  // hydration finishes (constructor, `@observable` field initializer, or
  // before `super.connectedCallback()`) is dropped by the pre-ready
  // guard. Record such writes and, once hydrated, report any that disagree
  // with the trusted SSR DOM. The read-only comparison lives in
  // `hydration-mismatch.ts` (see that module for the full rationale); this
  // class only records the writes and supplies a resolver context.
  //
  // Note: `$applyInitialState` (in `$mount`) has already overwritten the backing
  // field of every observable present in the SSR state before this runs, so
  // those reconcile to the server value and cannot disagree. In practice the
  // diagnostic only fires for observables omitted from the SSR state.
  //
  // Production stripping: the comparators and message string live in
  // `hydration-mismatch.ts`, reached only through the dynamic `import()` in
  // `$checkHydrationMismatch`. Guard the import directly: esbuild determines
  // dynamic chunk membership before eliminating unreachable method bodies.

  private $checkHydrationMismatch(): void {
    if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
      const writes = this.$preReadyWrites;
      this.$preReadyWrites = null;
      if (!writes || writes.size === 0 || !this.$root) return;
      if (!this.$pathIndex) this.$buildPathIndex();
      const index = this.$pathIndex;
      if (!index) return;
      const ctx: MismatchContext = {
        resolver: this.$conditionResolver(),
        resolveParts: (parts, scope) => resolveParts(this, parts, scope),
        resolveValue: (path, scope) => this.$resolveValue(path, scope),
      };
      const tag = this.tagName.toLowerCase();
      void import('./hydration-mismatch.js').then((m) =>
        m.reportHydrationMismatch(tag, writes, index, ctx, this.$root ?? undefined),
      );
    }
  }

  // ── DOM resolution: client-created path ───────────────────────
  // Compiled paths are childNode indices in meta.h parsed by the browser.
  // For client-created components the DOM matches meta.h exactly.

  // ═══════════════════════════════════════════════════════════════
  //  Client-created wiring — exact childNode index resolution
  // ═══════════════════════════════════════════════════════════════

  private $wire(root: Node, meta: TemplateBlockMeta, scope?: ScopeFrame): TemplateInstance {
    const ownerDocument = this.ownerDocument;
    const instance = createTemplateInstance(root, meta, scope);

    // Resolve every static insertion reference before inserting dynamic nodes.
    // Any insertion shifts childNodes and invalidates later compiled offsets.
    //
    // Cloned template DOM matches `h` exactly, so numbering its elements in
    // pre-order reproduces the indices the compiler assigned.
    const elements = collectTemplateElements(root);

    const pendingSlots = new Array<PendingSlot>(
      (meta.tx?.length ?? 0) + (meta.c?.length ?? 0) + (meta.r?.length ?? 0),
    );
    let pendingSlotCount = 0;

    // Text bindings: create direct nodes and queue their compiled placement.
    let rawIndex = 0;
    let textCount = 0;
    if (meta.tx) {
      for (let i = 0; i < meta.tx.length; i++) {
        const entry = meta.tx[i];
        const [slot, parts] = entry;
        const pending = pendingSlot(elements, slot);
        if (!pending) continue;
        if (entry[2] === 1) {
          const index = rawIndex++;
          const binding = makeRawText(
            ownerDocument.createComment(rawMarker(index)),
            ownerDocument.createComment(rawMarker(index, true)),
            parts, instance,
          );
          instance.texts[textCount++] = binding;
          pending.node = binding.node;
          pending.end = binding.rawEnd;
        } else {
          const textNode = ownerDocument.createTextNode('');
          instance.texts[textCount++] = { node: textNode, parts, scope };
          pending.node = textNode;
        }
        pendingSlots[pendingSlotCount++] = pending;
      }
    }

    instance.texts.length = textCount;

    if (meta.c || meta.r) {
      pendingSlotCount = this.$wireStructuralSlots(instance, meta, elements, pendingSlots, pendingSlotCount);
    }

    // Attribute bindings (no DOM mutation — safe to resolve inline)
    this.$wireAttrs(instance, meta, elements);

    // Events and refs must resolve before anchors shift child-node indices.
    this.$finalize(instance, meta, elements);
    insertPendingSlots(pendingSlots, pendingSlotCount);

    return instance;
  }

  private $wireStructuralSlots(
    instance: TemplateInstance,
    meta: TemplateBlockMeta,
    elements: readonly (Node | undefined)[],
    pendingSlots: PendingSlot[],
    pendingSlotCount: number,
  ): number {
    const ownerDocument = this.ownerDocument;
    const scope = instance.scope;
    // Conditional bindings: create insertion anchors and queue their placement.
    // Visible blocks release these anchors during the first binding pass.
    let condCount = 0;
    if (meta.c) {
      for (let i = 0; i < meta.c.length; i++) {
        const [condition, blockIndex, slotMeta] = meta.c[i];
        const pending = pendingSlot(elements, slotMeta);
        if (!pending) continue;
        const anchor = ownerDocument.createComment('');
        instance.conds[condCount++] = {
          condition: condition as CompiledCondition,
          blockIndex,
          anchor,
          scope,
          owner: instance,
          instance: null,
        };
        pending.node = anchor;
        pendingSlots[pendingSlotCount++] = pending;
      }
    }

    instance.conds.length = condCount;

    // Repeat bindings: create stable anchors and queue their placement.
    let repeatCount = 0;
    if (meta.r) {
      for (let i = 0; i < meta.r.length; i++) {
        const [collection, itemVar, blockIndex, slotMeta, keyPath] = meta.r[i];
        const pending = pendingSlot(elements, slotMeta);
        if (!pending) continue;
        const anchor = ownerDocument.createComment('');
        const binding: RepeatBinding = {
          collection, itemVar, blockIndex,
          container: pending.parent as ParentNode & Node, start: anchor,
          scope, owner: instance, instances: [],
          fixed: !hasRootStructuralSlot(this.$block(blockIndex, instance.fragment)),
        };
        if (keyPath !== undefined) {
          binding.keyState = createRepeatKeyState(keyPath);
        }
        instance.repeats[repeatCount++] = binding;
        pending.node = anchor;
        pendingSlots[pendingSlotCount++] = pending;
      }
    }

    instance.repeats.length = repeatCount;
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
    const ownerDocument = this.ownerDocument;
    // A block range snapshots its nodes once its own markers are gone.
    const instance = createTemplateInstance(ssrRoot, meta, scope);

    // Collect SSR markers for deferred removal.  Closing markers
    // (<!--/wc-->, <!--/wr-->) and item markers (<!--wi-->) must stay in
    // the DOM throughout the entire hydration pass so that the index walk
    // and $findSSRText can correctly skip structural block content when
    // counting element/text ordinals.  All collected markers are removed
    // in a single cleanup pass after $finalize() (events + refs).
    //
    // Hydration order:  text → attrs → conditionals → repeats → events
    // Every phase reads the index or the markers, so both must survive to the end.
    const staleMarkers: Node[] = [];

    // Resolve the whole subtree up front.  Every binding used to walk down
    // from the root on its own, rescanning each parent's children, which made
    // hydration cost O(bindings × width).  One pre-order pass pairs template
    // elements with their SSR counterparts and collects the block markers in
    // document order, so each binding below is an O(1) lookup.
    //
    // Built before any mutation: the phases below insert text nodes and
    // anchors, but never add or permanently remove elements outside a block
    // range, so the element pairing stays valid for the whole pass.
    let rawTextCount = 0;
    let textCount = 0;
    if (meta.tx) {
      for (let i = 0; i < meta.tx.length; i++) {
        if (meta.tx[i][2] === 1) rawTextCount++;
      }
    }
    const layout = getTemplateSSRLayout(meta);
    const ssrIndex = buildSSRIndex(
      layout,
      ssrRoot,
      meta.c !== undefined || meta.r !== undefined || rawTextCount !== 0,
      rangeStart ? rangeStart.nextSibling : ssrRoot.firstChild,
      rangeEnd,
    );
    const ssrElements = ssrIndex.elements;
    const textMarkerBoundaries = meta.tx && (meta.c?.length || meta.r?.length || rawTextCount)
      ? getTextMarkerBoundaries(meta, meta.tx)
      : EMPTY_ARR;
    if (meta.tx) {
      const rawRanges = ssrIndex.raws.length === rawTextCount ? ssrIndex.raws : null;
      let rawIndex = 0;
      for (let i = 0; i < meta.tx.length; i++) {
        const entry = meta.tx[i];
        const [slot, parts] = entry;
        const raw = entry[2] === 1;
        const [parentIndex] = slot;
        const ssrParent = ssrElements[parentIndex];
        if (!ssrParent) continue;
        if (raw) {
          const rawRange = rawRanges?.[rawIndex++];
          if (!rawRange) continue;
          instance.texts[textCount++] = this.$hydrateRawText(rawRange, parts, instance);
        } else {
          // A block range bounds its root-level slots, not the shared parent.
          const rootStart = ssrParent === ssrRoot ? rangeStart : undefined;
          const slotEnd = rootStart ? rangeEnd : null;
          const insertRef = findSSRSlotRef(
            ssrParent,
            meta,
            ssrIndex,
            textMarkerBoundaries[i] ?? 0,
            entry[3] ?? 0,
            rootStart ? rootStart.nextSibling : ssrParent.firstChild,
            slotEnd,
          );
          const before = insertRef ?? slotEnd;
          let previous = before ? before.previousSibling : ssrParent.lastChild;
          if (
            previous?.nodeType === 8
            && (previous as Comment).data === ''
            && previous.previousSibling?.nodeType === 3
          ) {
            previous = previous.previousSibling;
          }
          let textNode = previous?.nodeType === 3 ? previous as Text : null;
          if (textNode === null) {
            textNode = ownerDocument.createTextNode('');
            ssrParent.insertBefore(textNode, before);
          }
          instance.texts[textCount++] = { node: textNode, parts, scope };
        }
      }
    }
    instance.texts.length = textCount;

    // Attribute bindings
    this.$wireAttrs(
      instance,
      meta,
      ssrElements,
      !this.$mountPhase,
    );

    if (meta.c || meta.r) {
      const context: SSRHydrationContext = {
        root: ssrRoot, index: ssrIndex, start: rangeStart, end: rangeEnd, stale: staleMarkers,
      };
      if (meta.c) this.$hydrateConditions(instance, meta.c, context);
      if (meta.r) this.$hydrateRepeats(instance, meta.r, context);
    }

    // Events + refs - this is the last phase that reads the resolved index.
    // A block range has no subtree root of its own; its compiled events and
    // refs resolve through the SSR index.
    this.$finalize(instance, meta, ssrElements);

    // All path-based resolution is complete. Remove the SSR markers that
    // were kept alive for structural-block skipping. Repeat starts and starts
    // for absent conditions remain anchors; visible conditions discard theirs.
    for (let i = 0; i < staleMarkers.length; i++) {
      staleMarkers[i].parentNode?.removeChild(staleMarkers[i]);
    }
    if (rangeStart) {
      // The parent still holds this range's boundary markers.
      instance.nodes = rangeNodesArray(rangeStart, rangeEnd);
    }

    return instance;
  }

  private $hydrateRawText(
    range: [Comment, Comment], parts: CompiledAttrPart[], owner: TemplateInstance,
  ): TextBinding {
    const scope = owner.scope;
    const binding = makeRawText(range[0], range[1], parts, owner);
    if ((!scope || scopeIsKnown(scope)) && bindingStateIsKnown(this, binding)) {
      binding.rawValue = resolveParts(this, parts, scope);
    }
    return binding;
  }

  private $hydrateConditions(
    instance: TemplateInstance,
    conditions: NonNullable<TemplateBlockMeta['c']>,
    context: SSRHydrationContext,
  ): void {
    const { root: ssrRoot, index: ssrIndex, stale: staleMarkers } = context;
    const scope = instance.scope;

    // `conditions` is in source order and the server renders in source order, so
    // the markers collected in document order line up one-for-one.  Indexing
    // them is what makes a block's anchor unambiguous: reconstructing it from
    // a parent plus a scan cursor is what previously let a block claim a
    // marker belonging to a nested or already-hydrated sibling.
    const condMarkers = ssrIndex.conds.length === conditions.length * 2 ? ssrIndex.conds : null;
    for (let i = 0; i < conditions.length; i++) {
      const markerIndex = i * 2;
      const [condition, blockIndex, slotMeta] = conditions[i];
      let blockMeta = this.$block(blockIndex, instance.fragment);
      let condInstance: TemplateInstance | null = null;

      const marker = condMarkers ? condMarkers[markerIndex] : null;
      const condAnchor = marker ?? hydrateAnchor(this.ownerDocument, context, slotMeta);
      const ssrParent = condAnchor.parentNode ?? ssrRoot;
      if (marker) {
        // Trust the SSR marker range regardless of the current condition.
        // Parent bindings may not have arrived yet, so the client value can
        // temporarily disagree with SSR. An empty range must stay empty rather
        // than claiming the first static sibling after <!--/wc-->.
        const endMarker = condMarkers![markerIndex + 1];
        const rendered = marker.nextSibling !== endMarker;
        // A lazy body the server rendered hydrates from its inlined templates.
        if (!blockMeta && rendered && typeof blockIndex === 'string') {
          blockMeta = requireLazyFragment(blockIndex, this.localName);
        }
        if (blockMeta && rendered) {
          // Wire bindings only — do NOT call $updateInstance. SSR text
          // already holds trusted values; evaluating bindings now could
          // overwrite them with state a parent has not delivered yet.
          condInstance = this.$hydrate(ssrParent, blockMeta, scope, marker, endMarker);
          condInstance.parent = instance;
        }
        // Defer <!--/wc--> removal: later phases still need intact marker
        // pairs to skip structural block content.
        if (endMarker) staleMarkers.push(endMarker);
      }

      let liveAnchor: Comment | null = condAnchor;
      if (condInstance && condInstance.nodes.length > 0) {
        staleMarkers.push(condAnchor);
        liveAnchor = null;
      }
      const binding: CondBinding = {
        condition: condition as CompiledCondition, blockIndex,
        anchor: liveAnchor,
        scope, owner: instance, instance: condInstance ?? undefined,
      };
      instance.conds[i] = binding;
    }
  }

  private $hydrateRepeats(
    instance: TemplateInstance,
    repeats: NonNullable<TemplateBlockMeta['r']>,
    context: SSRHydrationContext,
  ): void {
    const { root: ssrRoot, index: ssrIndex, stale: staleMarkers } = context;
    const scope = instance.scope;

    // Indexed the same way as conditionals above.  A repeat whose collection
    // never reached the server renders no marker at all, so fall back to slot
    // positions unless every repeat in this section has one.
    const repMarkers = ssrIndex.repeats.length === repeats.length ? ssrIndex.repeats : null;
    for (let i = 0; i < repeats.length; i++) {
      const [collection, itemVar, blockIndex, slotMeta, keyPath] = repeats[i];
      const marker = repMarkers?.[i];
      const blockMeta = this.$block(blockIndex, instance.fragment);
      const anchor = marker?.start ?? hydrateAnchor(this.ownerDocument, context, slotMeta);
      const hasCollectionState = this.$hasStateRoot(collection, scope);
      const itemsArr = this.$resolveValue(collection, scope);
      const items = Array.isArray(itemsArr) ? itemsArr as unknown[] : EMPTY_ARR;

      const endMarker = marker?.end ?? null;
      // Virtualized SSR repeats begin with a leading spacer element directly after
      // <!--wr-->, whereas ordinary repeats always begin with <!--wi--> or <!--/wr-->.
      // When the opt-in virtual runtime is absent, only virtual repeats fall back to
      // full sync (or strip SSR spacers while keeping items on deferred state) so
      // sibling ordinary repeats still adopt their SSR nodes in place.
      const vp = endMarker && anchor.nextSibling?.nodeType === 1;
      const itemMarkers = vp && hasCollectionState ? EMPTY_ARR : marker?.items ?? EMPTY_ARR;

      const container = (anchor.parentNode ?? ssrRoot) as ParentNode & Node;
      const count = blockMeta && anchor.parentNode ? itemMarkers.length : 0;
      const instances = new Array<TemplateInstance>(count);
      const binding: RepeatBinding = {
        collection, itemVar, blockIndex,
        container,
        start: anchor,
        scope, owner: instance, instances,
        synced: hasCollectionState,
        fixed: !hasRootStructuralSlot(blockMeta),
      };
      if (count) {
        if (!this.$activatingDeferredSSR && hasCollectionState && count !== items.length) {
          console.warn(
            `[webui] hydration: repeat marker count (${count}) ≠ data length (${items.length}) for "${collection}"`,
          );
        }
        const partial = isPartialScope(this, collection, scope);
        for (let j = 0; j < count; j++) {
          const known = hasCollectionState && j < items.length;
          if (!known) this.$hasUnknownScopes = true;
          const item = this.$hydrate(
            container,
            blockMeta!,
            { name: itemVar, value: items[j], parent: scope, known, partial },
            itemMarkers[j],
            itemMarkers[j + 1] ?? (vp ? endMarker.previousSibling : endMarker),
          );
          item.parent = instance;
          instances[j] = item;
          // Defer <!--wi--> item marker removal (anchor <!--wr--> stays
          // as the runtime repeat anchor; <!--/wr--> collected below).
          staleMarkers.push(itemMarkers[j]);
        }
      }

      if (keyPath !== undefined) {
        binding.keyState = createRepeatKeyState(keyPath);
        if (hasCollectionState) seedHydratedRepeatKeys(binding, items);
      }
      // Defer <!--/wr--> end marker removal (including empty repeats).
      if (endMarker) staleMarkers.push(endMarker);
      if (vp) {
        staleMarkers.push(endMarker.previousSibling!, ...rangeNodesArray(anchor, itemMarkers[0] ?? endMarker));
        if (hasCollectionState) syncRepeat(this, binding);
      }
      instance.repeats[i] = binding;
    }
  }

  private $wireAttrs(
    instance: TemplateInstance,
    meta: TemplateBlockMeta,
    elements: readonly (Node | undefined)[],
    primeSSRComplexProperties = false,
  ): void {
    const { a, ag } = meta;
    const { attrs, scope } = instance;
    if (!a || !ag) {
      attrs.length = 0;
      return;
    }
    let attrCount = 0;
    for (const [targetIndex, start, count] of ag) {
      const element = elements[targetIndex] as Element | undefined;
      if (element?.nodeType !== 1) continue;
      for (let j = 0; j < count; j++) {
        const entry = a[start + j];
        if (!entry) continue;
        const [name, kind, operand] = entry;
        const field = kind === ATTR_KIND_BOOLEAN || kind >= ATTR_KIND_PROP_BOOL
          ? 'condition'
          : kind === ATTR_KIND_TEMPLATE ? 'parts' : 'path';
        const binding: AttrBinding = { element, name, kind, scope, [field]: operand };
        attrs[attrCount++] = binding;
        if (
          primeSSRComplexProperties
          && (kind === ATTR_KIND_COMPLEX || kind === ATTR_KIND_PROP_BOOL_PRIME)
          && bindingStateIsKnown(this, binding)
        ) {
          this.$patchAttr(binding, false);
        }
      }
    }
    attrs.length = attrCount;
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
  protected $usesDefaultFinalizer(): boolean {
    return this.$finalize === defaultFinalizer;
  }


  // ═══════════════════════════════════════════════════════════════
  //  Reactive update system
  // ═══════════════════════════════════════════════════════════════

  private $buildPathIndex(): void {
    const instance = this.$root;
    if (!instance) return;
    const observableNames = this.$observableNames();
    const plan = this.$meta?.rp;
    if (plan && (observableNames.has(plan) || this.$usesTemplateState(plan))) {
      this.$pathIndex = plan;
      return;
    }
    const index = new Map<string, PathBindings>();

    const append = <Kind extends keyof PathBindingTypes>(
      path: string, kind: Kind, binding: PathBindingTypes[Kind],
    ): void => {
      if (findScope(path, binding.scope)) return;
      const root = pathRoot(path);
      const key = observableNames.has(root) || this.$usesTemplateState(root) ? root : '*';
      let entry = index.get(key);
      if (!entry) {
        entry = { ...FLAT_BINDINGS };
        index.set(key, entry);
      }
      const bucket: Record<Kind, PathBindingTypes[Kind][]> = entry;
      bucket[kind] = appendPathBinding(bucket[kind], binding);
    };

    const collect = <Kind extends keyof PathBindingTypes>(
      binding: PathBindingTypes[Kind] & {
        path?: string; parts?: CompiledAttrPart[]; condition?: CompiledCondition;
      },
      kind: Kind,
    ): void => {
      if (binding.path) append(binding.path, kind, binding);
      else if (binding.parts) {
        for (const part of binding.parts) {
          if (typeof part !== 'string') append(part[0], kind, binding);
        }
      } else if (binding.condition) {
        for (const path of binding.condition[1]) append(path, kind, binding);
      }
    };

    const visit = (instance: TemplateInstance): void => {
      for (const text of instance.texts) collect(text, 'texts');
      for (const attr of instance.attrs) collect(attr, 'attrs');
      for (const c of instance.conds) {
        collect(c, 'conds');
        if (c.instance) visit(c.instance);
        else if (c.instance === undefined) {
          // A true text-only SSR body can serialize to an empty marker range.
          const block = this.$block(c.blockIndex, instance.fragment);
          if (block?.h === '') indexEmptyBody(block, c, append);
        }
      }
      for (const rep of instance.repeats) {
        append(rep.collection, 'repeats', rep);
        for (let i = 0; i < rep.instances.length; i++) {
          visit(rep.instances[i]);
        }
      }
    };
    visit(instance);

    // Store wildcard bindings separately — avoids duplicating them into every path
    const wc = index.get('*');
    if (wc) {
      index.delete('*');
    }
    this.$wildcardBindings = wc ?? null;
    this.$pathIndex = index;
  }

  /** Reconcile a complete instance or one indexed bucket with the same scope policy. */
  $updateInstance(
    bindings: PathBindings,
    requireKnownState = this.$guardUnknownState === true,
  ): void {
    // Fast path: with no client-absent SSR scopes (every authored component and
    // every fully-hydrated host) the walk is unnecessary, so skip it per binding.
    const gated = this.$hasUnknownScopes;
    const known = requireKnownState ? bindingStateIsKnown : undefined;
    updateBindings(this, bindings.texts, patchText, known, gated);
    updateBindings(this, bindings.attrs, this.$patchAttr, known, gated);
    updateBindings(this, bindings.conds, requireKnownState ? updateKnownCond : this.$toggleCond, requireKnownState ? condStateIsKnown : undefined, gated);
    updateBindings(this, bindings.repeats, updateRepeat, requireKnownState ? repeatStateIsKnown : undefined, gated);
  }

  private $patchAttr(b: AttrBinding, replay = true): void {
    const { element: el, name, kind, path, parts, condition, scope } = b;
    const value = condition ? evaluateCondition(condition, this.$conditionResolver(), scope)
      : parts ? resolveParts(this, parts, scope) : this.$resolveValue(path!, scope);
    if (kind === ATTR_KIND_COMPLEX) {
      writeComplexProperty(el, name, value, replay);
      return;
    }
    if (kind >= ATTR_KIND_PROP_STRING) {
      const next = condition ? value : String(value ?? '');
      const target = el as unknown as Record<string, unknown>;
      if (target[name] !== next) target[name] = next;
      return;
    }
    const text = condition ? value ? '' : null : value == null ? null : String(value);
    if (condition ? el.hasAttribute(name) === value : el.getAttribute(name) === text) return;
    if (!(el instanceof TemplateElement) && isUnupgradedWebUITarget(el)) {
      blockRenderWork(el, 'the component has not upgraded');
    }
    if (text === null) el.removeAttribute(name);
    else el.setAttribute(name, text);
  }


  private $toggleCond(c: CondBinding, requireKnown = false): void {
    const show = evaluateCondition(c.condition, this.$conditionResolver(), c.scope);
    if (show) {
      if (c.instance) {
        this.$updateInstance(c.instance, requireKnown || undefined);
        return;
      }

      const anchor = c.anchor;
      const container = anchor?.parentNode as (ParentNode & Node) | null;
      if (!anchor || !container) return;
      const instance = this.$createBlockInstance(
        c.blockIndex,
        c.scope,
        c.owner,
        container,
      );
      if (!instance) return;
      c.instance = instance;
      const nodes = instance.nodes;
      this.$insertInstanceAfter(anchor, container, instance);
      if (nodes.length > 0) {
        swapOwnedRange(c.owner, anchor, nodes);
        anchor.remove();
        c.anchor = null;
      }
      this.$changeStructure();
    } else if (c.instance) {
      const instance = c.instance;
      const block = this.$block(c.blockIndex, c.owner.fragment);
      const compactOwners = !!block && hasRootStructuralSlot(block);
      const first = instance.nodes[0] ?? null;
      const container = first?.parentNode as (ParentNode & Node) | null;
      if (first && container) {
        const anchor = this.ownerDocument.createComment('');
        container.insertBefore(anchor, first);
        swapOwnedRange(c.owner, instance.nodes, anchor);
        c.anchor = anchor;
      }
      this.$removeInstance(instance);
      c.instance = null;
      this.$changeStructure(compactOwners ? c.owner : undefined);
    } else if (c.instance === undefined) {
      c.instance = null;
      this.$changeStructure();
    }
  }

  // ── Value resolution ──────────────────────────────────────────

  $resolveValue(path: string, scope?: ScopeFrame): unknown;
  $resolveValue(path: string, scope?: unknown): unknown {
    const frame = findScope(path, scope as ScopeFrame | undefined);
    const root = frame?.name ?? pathRoot(path);
    const value = frame ? frame.value : resolveComponentRoot(this as Record<string, unknown>, this.$templateState, root);
    return path.length === root.length ? value : dotWalk(value, path, root.length + 1);
  }

  private $conditionResolver(): (path: string, scope?: unknown) => unknown {
    // Compiled conditions forward their binding's scope as an opaque value.
    return this.$resolver ??= this.$resolveValue.bind(this) as
      (path: string, scope?: unknown) => unknown;
  }

  /** Return whether a binding path's scope or component value is available. */
  $hasStateRoot(path: string, scope?: ScopeFrame): boolean {
    const frame = findScope(path, scope);
    const root = frame?.name ?? pathRoot(path);
    if (frame
      ? frame.known === false
      : !hasAuthoredMember(this, root)
        && !(this.$templateState && Object.hasOwn(this.$templateState, root))) {
      return false;
    }
    return relaxedPartialHost === this
      || path.length === root.length
      || !(frame ? frame.partial : this.$pr?.has(root))
      || !!dotWalk(frame ? frame.value : this.$templateState![root], path, root.length + 1, true);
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
    const bm = typeof blockIndex === 'number'
      ? this.$block(blockIndex, parent.fragment)
      : requireLazyFragment(blockIndex, this.localName);
    if (!bm && typeof blockIndex === 'number' && blockIndex < 0) {
      throw new Error('[WebUI] Missing lazy block. Reload matching resources.');
    }
    if (!bm) return null;
    const context = container.nodeType === 1 ? container as Element : undefined;
    const staging = createStagingRoot(this.ownerDocument, bm, context);
    const inst = this.$wire(staging, bm, scope);
    this.$updateInstance(inst, false);
    inst.nodes = childNodesArray(staging);
    if (inst.repeats.length !== 0 || inst.conds.length !== 0) {
      replaceInstanceContainer(inst, staging, container);
    } else {
      inst.container = container;
    }
    inst.parent = parent;
    return inst;
  }

  $removeInstance(instance: TemplateInstance): void {
    this.$disposeInstance(instance, true);
  }

  private $disposeInstance(root: TemplateInstance, removeNodes: boolean, retainFragments = false): void {
    const stack: TemplateInstance[] = [];
    for (let instance: TemplateInstance | undefined = root; instance; instance = stack.pop()) {
      if (retainFragments && instance.fragment) {
        (this.$retainedFragments ??= new Set()).add(instance.fragment);
      }
      if (instance.cleanups || instance.listeners) disposeInstanceEffects(instance, removeNodes);
      if (removeNodes) {
        removeInstanceNodes(instance.nodes);
      }
      for (const binding of instance.conds) {
        if (binding.instance) stack.push(binding.instance);
        binding.instance = null;
      }
      for (const repeat of instance.repeats) {
        for (const child of repeat.instances) stack.push(child);
        repeat.instances.length = 0;
        repeat.container = repeat.start = null;
        if (repeat.keyState) clearRepeatKeyState(repeat.keyState);
      }
      instance.scope = instance.parent = undefined;
      instance.container = null;
      instance.nodes.length = instance.texts.length = instance.attrs.length =
        instance.conds.length = instance.repeats.length = 0;
      if (instance.fragment) instance.fragment = undefined;
    }
  }

  $changeStructure(removedFrom?: TemplateInstance): void {
    if (removedFrom) {
      let current: TemplateInstance | undefined = removedFrom;
      while (current) {
        compactNodeArray(current);
        current = current.parent;
      }
    }
    this.$pathIndex = undefined;
    this.$wildcardBindings = undefined;
  }

  $insertInstanceAfter(cursor: Node | null, container: ParentNode & Node, instance: TemplateInstance): Node | null {
    replaceInstanceContainer(instance, instance.container, container);
    const nodes = instance.nodes;
    if (nodes.length === 0) return cursor;
    const ref = cursor ? cursor.nextSibling : container.firstChild;
    if (nodes[0] === ref) return nodes[nodes.length - 1];
    const previous = activeBootstrapState;
    activeBootstrapState = this.$ds;
    try {
      for (let i = 0; i < nodes.length; i++) container.insertBefore(nodes[i], ref);
    } finally {
      activeBootstrapState = previous;
    }
    return nodes[nodes.length - 1];
  }
}

function captureDescendantState(
  host: TemplateElement,
  state: Record<string, unknown>,
  explicit?: boolean,
): void {
  const ds = host['$templateMeta']()?.ds;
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

function isPartialScope(host: TemplateElement, path: string, scope?: ScopeFrame): boolean {
  const frame = findScope(path, scope);
  return frame ? !!frame.partial : !!host['$pr']?.has(pathRoot(path));
}

function createStagingRoot(
  owner: Document,
  meta: TemplateBlockMeta,
  context?: Element,
): Element | DocumentFragment {
  let staging: Element | DocumentFragment;
  if ((!context || context instanceof HTMLElement) && !meta.c && !meta.r) {
    staging = cloneTemplateContent(meta, owner);
  } else {
    const wrapper = createTemplateContainer(owner, context);
    wrapper.appendChild(cloneTemplateContent(meta, owner, wrapper));
    staging = wrapper;
  }
  customElements.upgrade(staging);
  return staging;
}

function appendStagedChildren(root: Node, stagingRoot: Node, host: TemplateElement): void {
  const first = stagingRoot.firstChild;
  if (!first) return;
  let node: Node = stagingRoot;
  if (stagingRoot.nodeType !== 11) {
    if (!first.nextSibling) node = first;
    else {
      node = host.ownerDocument.createDocumentFragment();
      while (stagingRoot.firstChild) node.appendChild(stagingRoot.firstChild);
    }
  }
  const previous = activeBootstrapState;
  activeBootstrapState = host['$ds'];
  try {
    root.appendChild(node);
  } finally {
    activeBootstrapState = previous;
  }
}

function removeInstanceNodes(nodes: readonly Node[]): void {
  for (let i = 0; i < nodes.length; i++) {
    const node = nodes[i];
    const previous = renderWork?.remove(node);
    try {
      node.parentNode?.removeChild(node);
    } finally {
      renderWork?.restoreRemoval(previous);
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
    if (
      !(element as TemplateElement)['$hydrated'] &&
      !(element as TemplateElement)['$mountPhase'] &&
      (!replayAfterHydration || !element.isConnected)
    ) {
      queuePendingParentState(element, name, value, false);
      return;
    }
    if ((setStateKey as (key: string, value: unknown) => boolean).call(element, name, value)) {
      const flush = !batchingRender && (element as TemplateElement)[FLUSH_UPDATES];
      if (typeof flush === 'function') flush.call(element);
      return;
    }
  } else if (isUnupgradedWebUITarget(element)) {
    queuePendingParentState(element, name, value, replayAfterHydration);
    return;
  }
  target[name] = value;
}

function resolveComponentRoot(
  instance: Record<string, unknown>,
  state: Record<string, unknown> | null,
  root: string,
): unknown {
  if (state && Object.hasOwn(state, root) && !hasAuthoredMember(instance, root)) {
    return state[root];
  }
  return instance[root];
}

function hydrateAnchor(
  ownerDocument: Document,
  context: SSRHydrationContext,
  slot: TemplateSlot,
): Comment {
  const parent = context.index.elements[slot[0]] ?? context.root;
  const start = parent === context.root ? context.start : undefined;
  const anchor = ownerDocument.createComment('');
  parent.insertBefore(anchor, rangeChildAt(
    start ? start.nextSibling : parent.firstChild,
    start ? context.end : null,
    slot[1],
  ));
  return anchor;
}

function disposeInstanceEffects(instance: TemplateInstance, removeNodes: boolean): void {
  const cleanups = instance.cleanups;
  if (cleanups) {
    for (const cleanup of cleanups) cleanup(removeNodes);
    cleanups.length = 0;
  }
  const listeners = instance.listeners;
  if (listeners) {
    for (const listener of listeners) {
      listener.target.removeEventListener(listener.eventName, listener);
    }
    listeners.length = 0;
  }
}

function updateBindings<T extends { scope?: ScopeFrame }>(
  host: TemplateElement,
  bindings: readonly T[],
  update: (this: TemplateElement, binding: T) => void,
  known: ((host: TemplateElement, binding: T) => boolean) | undefined,
  gated: boolean,
): void {
  for (let i = 0; i < bindings.length; i++) {
    const binding = bindings[i];
    if ((!gated || !binding.scope || scopeIsKnown(binding.scope)) &&
        (!known || known(host, binding))) {
      update.call(host, binding);
    }
  }
}

function updateKnownCond(this: TemplateElement, binding: CondBinding): void {
  this['$toggleCond'](binding, true);
}

function updateRepeat(this: TemplateElement, binding: RepeatBinding): void {
  const prev = relaxedPartialHost;
  relaxedPartialHost = null;
  binding.partial = isPartialScope(this, binding.collection, binding.scope);
  try {
    syncRepeat(this, binding);
  } finally {
    relaxedPartialHost = prev;
  }
}

function condStateIsKnown(host: TemplateElement, binding: CondBinding): boolean {
  return pathsAreKnown(host, binding.condition[1], binding.scope);
}

function repeatStateIsKnown(host: TemplateElement, binding: RepeatBinding): boolean {
  return host.$hasStateRoot(binding.collection, binding.scope);
}

function bindingStateIsKnown(host: TemplateElement, binding: {
  path?: string; parts?: CompiledAttrPart[]; condition?: CompiledCondition; scope?: ScopeFrame;
}): boolean {
  const { path, parts, condition, scope } = binding;
  return (!path || host.$hasStateRoot(path, scope)) &&
    (!parts || pathsAreKnown(host, parts, scope, true)) &&
    (!condition || pathsAreKnown(host, condition[1], scope));
}

function pathsAreKnown(
  host: TemplateElement,
  paths: CompiledAttrPart[],
  scope?: ScopeFrame,
  parts = false,
): boolean {
  for (const path of paths) {
    const literal = typeof path === 'string';
    if (!(literal && parts) && !host.$hasStateRoot(literal ? path : path[0], scope)) return false;
  }
  return true;
}

function resolveParts(host: TemplateElement, parts: CompiledAttrPart[], scope?: ScopeFrame): string {
  let result = '';
  for (const p of parts) {
    result += typeof p === 'string' ? p : String(host.$resolveValue(p[0], scope) ?? '');
  }
  return result;
}

function patchText(this: TemplateElement, b: TextBinding): void {
  const { parts, path, scope } = b;
  const val = parts ? resolveParts(this, parts, scope) : path ? String(this.$resolveValue(path, scope) ?? '') : undefined;
  if (val === undefined) return;
  if (b.raw && b.rawEnd) {
    patchRawText(b, val, b.rawEnd);
  } else if (b.node.data !== val) b.node.data = val;
}

function patchRawText(binding: TextBinding, value: string, end: Comment): void {
  if (binding.rawValue === value) return;
  const range = document.createRange();
  range.setStartAfter(binding.node);
  range.setEndBefore(end);
  // Raw state is not compiler output. Enforce Trusted Types before removing DOM.
  const fragment = value !== '' ? range.createContextualFragment(value) : undefined;
  const previousRemoval = renderWork?.remove(binding.node, end);
  try {
    range.deleteContents();
  } finally {
    renderWork?.restoreRemoval(previousRemoval);
  }
  const rawOwner = binding.rawOwner;
  const rawNodes = rawOwner && binding.node.parentNode === rawOwner.container
    ? (fragment ? childNodesArray(fragment) : [])
    : undefined;
  if (fragment) range.insertNode(fragment);
  if (rawNodes && rawOwner) {
    const container = binding.node.parentNode;
    let owner: TemplateInstance | undefined = rawOwner;
    while (owner && owner.container === container) {
      const ownerNodes = owner.nodes;
      const startIndex = ownerNodes.indexOf(binding.node);
      const endIndex = ownerNodes.indexOf(end, startIndex + 1);
      if (startIndex >= 0 && endIndex > startIndex) {
        ownerNodes.splice(startIndex + 1, endIndex - startIndex - 1, ...rawNodes);
      }
      owner = owner.parent;
    }
  }
  binding.rawValue = value;
}

const defaultFinalizer = TemplateElement.prototype['$finalize'];
const defaultUpdater = TemplateElement.prototype.$updateInstance;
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
  bypassAncestor?: Element,
): Element | undefined {
  let bypass = bypassAncestor;
  let current: Element = start;
  while (true) {
    let parent: Element | null = current.assignedSlot ?? current.parentElement;
    if (!parent) {
      const getRootNode = (current as Element & { getRootNode?: () => Node }).getRootNode;
      const root = typeof getRootNode === 'function' ? getRootNode.call(current) : null;
      parent = typeof ShadowRoot !== 'undefined' && root instanceof ShadowRoot ? root.host : null;
    }
    if (!parent) return undefined;
    if (parent === bypass) {
      bypass = undefined;
      current = parent;
      continue;
    }
    if (parent instanceof TemplateElement) {
      const parentMeta = parent['$currentTemplateMetadata']();
      if (parentMeta?.th) {
        current = parent;
        continue;
      }
      if (parent['$deferredSSR'] || !parent['$hydrated']) return parent;
    } else {
      const parentMeta = getTemplate(parent.tagName.toLowerCase());
      if (parentMeta && !parentMeta.th) return parent;
    }
    current = parent;
  }
}

function registerHydrationBarrier(
  child: TemplateElement,
  ancestor: Element,
  hasBoundaryState = false,
  boundaryState?: Record<string, unknown>,
): void {
  detachDeferredAncestor(child);
  ancestorDeferrals.set(child, [ancestor, hasBoundaryState, boundaryState]);
  let list = deferredDescendants.get(ancestor);
  if (!list) deferredDescendants.set(ancestor, list = []);
  list.push(child);
}

function detachDeferredAncestor(child: TemplateElement): void {
  const deferral = ancestorDeferrals.get(child);
  const ancestor = deferral?.[0];
  if (!ancestor) return;
  deferral[0] = undefined;
  if (removeFromList(deferredDescendants.get(ancestor), child)) {
    deferredDescendants.delete(ancestor);
  }
}

function clearAncestorDeferral(child: TemplateElement): void {
  detachDeferredAncestor(child);
  ancestorDeferrals.delete(child);
}

function abandonDeferredDescendants(ancestor: Element): void {
  const descendants = deferredDescendants.get(ancestor);
  if (!descendants) return;
  deferredDescendants.delete(ancestor);
  for (let i = 0; i < descendants.length; i++) {
    const deferral = ancestorDeferrals.get(descendants[i]);
    if (deferral?.[0] === ancestor) deferral[0] = undefined;
  }
}

function releaseDeferredDescendants(ancestor: TemplateElement): void {
  const descendants = deferredDescendants.get(ancestor);
  if (!descendants) return;
  deferredDescendants.delete(ancestor);
  for (let i = 0; i < descendants.length; i++) {
    const descendant = descendants[i];
    const deferral = ancestorDeferrals.get(descendant);
    if (deferral?.[0] !== ancestor) continue;
    deferral[0] = undefined;
    ancestorReleaseQueue.push(descendant);
  }
  if (ancestorReleaseActive) return;

  ancestorReleaseActive = true;
  let errors: unknown[] | undefined;
  try {
    while (ancestorReleaseIndex < ancestorReleaseQueue.length) {
      const descendant = ancestorReleaseQueue[ancestorReleaseIndex++];
      try {
        descendant.$releaseAncestorBarrier();
      } catch (error) {
        (errors ??= []).push(error);
      }
    }
  } finally {
    ancestorReleaseQueue.length = 0;
    ancestorReleaseIndex = 0;
    ancestorReleaseActive = false;
  }
  if (errors) {
    if (errors.length === 1) throw errors[0];
    throw new AggregateError(
      errors,
      'multiple deferred descendants failed to hydrate',
    );
  }
}

function removeFromList<T>(list: T[] | undefined, item: T): boolean {
  if (!list) return false;
  const index = list.indexOf(item);
  if (index >= 0) list.splice(index, 1);
  return list.length === 0;
}

function walkInstances(root: TemplateInstance, visit: (current: TemplateInstance) => void): void {
  const stack: TemplateInstance[] = [root];
  while (stack.length > 0) {
    const current = stack.pop()!;
    visit(current);
    for (let i = 0; i < current.conds.length; i++) {
      const child = current.conds[i].instance;
      if (child) stack.push(child);
    }
    for (let i = 0; i < current.repeats.length; i++) {
      const children = current.repeats[i].instances;
      for (let j = 0; j < children.length; j++) stack.push(children[j]);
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
    for (let i = 0; i < current.repeats.length; i++) {
      if (current.repeats[i].container === previous) current.repeats[i].container = next;
    }
  });
}

function hasRootStructuralSlot(meta: TemplateBlockMeta | undefined): boolean {
  // Index 0 is the section root. Nodes a nested block later inserts there
  // can be missing from this block's node snapshot, so owners compact after
  // removing it.
  if (!meta) return true;
  for (const binding of meta.c ?? EMPTY_ARR) if (binding[2][0] === 0) return true;
  for (const binding of meta.r ?? EMPTY_ARR) if (binding[3][0] === 0) return true;
  for (const binding of meta.tx ?? EMPTY_ARR) {
    if (binding[2] === 1 && binding[0][0] === 0) return true;
  }
  return false;
}

function findSSRSlotRef(
  ssrParent: Node,
  meta: TemplateBlockMeta,
  ssrIndex: SSRIndex,
  markerBoundary: number,
  staticBoundary: number,
  first: ChildNode | null,
  end: Node | null,
): Node | null {
  let marker: Comment | null = null;
  if (markerBoundary >= RAW_MARKER_BOUNDARY_BASE) {
    marker =
      ssrIndex.raws[markerBoundary - RAW_MARKER_BOUNDARY_BASE - 1]?.[0] ?? null;
  } else if (
    markerBoundary > 0
    && meta.c
    && ssrIndex.conds.length === meta.c.length * 2
  ) {
    marker = ssrIndex.conds[(markerBoundary - 1) * 2];
  } else if (
    markerBoundary < 0
    && meta.r
    && ssrIndex.repeats.length === meta.r.length
  ) {
    marker = ssrIndex.repeats[-markerBoundary - 1].start;
  }
  if (marker?.parentNode === ssrParent) return marker;

  if (!staticBoundary) return null;
  const kind = staticBoundary & 3;
  return findByOrdinal(
    ssrParent,
    kind === 1 ? 1 : kind === 2 ? 3 : 8,
    staticBoundary >> 2,
    first,
    end,
  );
}

function makeRawText(
  node: Comment, rawEnd: Comment, parts: CompiledAttrPart[], owner: TemplateInstance,
): TextBinding {
  return { node, parts, scope: owner.scope, raw: true, rawEnd, rawOwner: owner };
}

function invalidateRawValues(root: TemplateInstance): void {
  walkInstances(root, current => {
    for (let i = 0; i < current.texts.length; i++) {
      const binding = current.texts[i];
      if (binding.raw) binding.rawValue = undefined;
    }
  });
}

function pathRoot(path: string): string {
  const dot = path.indexOf('.');
  return dot === -1 ? path : path.slice(0, dot);
}

function findScope(path: string, scope?: ScopeFrame): ScopeFrame | undefined {
  let frame = scope;
  while (frame) {
    if (path === frame.name ||
        (path.charCodeAt(frame.name.length) === 46 && path.startsWith(frame.name))) {
      return frame;
    }
    frame = frame.parent;
  }
  return undefined;
}

function scopeIsKnown(scope: ScopeFrame): boolean {
  let frame: ScopeFrame | undefined = scope;
  while (frame) {
    if (frame.known === false) return false;
    frame = frame.parent;
  }
  return true;
}

/** Swap one live range in every owner that shares its DOM container. */
function swapOwnedRange(
  owner: TemplateInstance,
  current: Node | readonly Node[],
  replacement: Node | readonly Node[],
): void {
  const currentIsRange = Array.isArray(current);
  const first = currentIsRange ? current[0] : current as Node;
  if (!first) return;
  const count = currentIsRange ? current.length : 1;
  const last = currentIsRange ? current[count - 1] : first;
  const container = first.parentNode;
  let instance: TemplateInstance | undefined = owner;
  while (container && instance && instance.container === container) {
    const nodes = instance.nodes;
    const index = nodes.indexOf(first);
    if (index >= 0 && nodes[index + count - 1] === last) {
      if (Array.isArray(replacement)) {
        nodes.splice(index, count, ...replacement);
      } else {
        nodes.splice(index, count, replacement as Node);
      }
    }
    instance = instance.parent;
  }
}

function compactNodeArray(instance: TemplateInstance): void {
  const container = instance.container;
  if (!container) return;
  const nodes = instance.nodes;
  let write = 0;
  for (let read = 0; read < nodes.length; read++) {
    const node = nodes[read];
    if (node.parentNode === container) {
      nodes[write] = node;
      write++;
    }
  }
  nodes.length = write;
}
