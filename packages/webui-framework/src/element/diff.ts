// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/** Positional and explicit-key reconciliation for `<for>` repeat blocks. */

import type { PathSpec } from '../template-types.js';
import { dotWalk, pathString } from './path.js';
import type {
  RepeatBinding,
  RepeatHost,
  RepeatKeyState,
  ScopeFrame,
  TemplateInstance,
} from './types.js';

export { dotWalk, pathString } from './path.js';

declare const __WEBUI_DEV__: boolean;

const EMPTY_ITEMS: readonly unknown[] = [];

// ── Helpers ─────────────────────────────────────────────────────────

/** Build a scope frame for a repeat item. */
function itemScope(rep: RepeatBinding, item: unknown): ScopeFrame {
  return { name: rep.itemVar, value: item, parent: rep.scope, known: true, partial: rep.partial };
}

/** Allocate keyed scratch state only for explicitly keyed repeats. */
export function createRepeatKeyState(path: PathSpec): RepeatKeyState {
  return {
    path,
    warned: false,
    keys: [],
    nextKeys: [],
    map: new Map(),
  };
}

/** Establish keyed identity from the bootstrap collection that produced SSR. */
export function seedHydratedRepeatKeys(
  rep: RepeatBinding,
  items: readonly unknown[],
): void {
  const state = rep.keyState;
  if (!state || items.length !== rep.instances.length) return;
  if (collectRepeatKeys(items, state)) commitKeyIdentity(state);
  else clearRepeatKeyState(state);
}

/**
 * Rebind a reused repeat row's scope before DOM mutations or callbacks run,
 * recording whether its bindings must flush (`u = 1` scoped, `u = 2` full) or
 * can skip (`u = 0`).
 *
 * On collection-only updates (`!full`), rows with `meta.fs` skip when identity
 * and scope state are unchanged and the item is a primitive (`fs === 1 | 2`) or
 * an `Object.freeze()` object on a compiler-proven shallow body (`fs === 1`).
 * Frozen rows are treated as immutable value snapshots whose bound properties
 * hold stable immutable values (primitives or frozen objects/arrays — not
 * stateful getters or mutable nested objects/arrays mutated in place); replace
 * the frozen row object or trigger an explicit full refresh when values change.
 * Non-frozen objects, legacy v8 blocks lacking `dp[itemVar]`, unknown-to-known
 * transitions, rows with native live-property item bindings (absent `fs`), and
 * retries after a failed update always reconcile.
 */
// Classify `meta.dp[itemVar]` once per repeat sync:
// `0` = `dp` missing `itemVar` (force full), `1` = non-empty `dp[itemVar]`,
// `2` = empty `dp[itemVar]` (skip scoped), `3` = no `dp` (allow `fs` skip, full on flush).
function dpKind(meta: TemplateInstance['meta'] | undefined, itemVar: string): number {
  const dp = meta?.dp;
  return !dp ? 3 : !Object.hasOwn(dp, itemVar) ? 0 : dp[itemVar].length ? 1 : 2;
}

function rebindRow(
  instance: TemplateInstance,
  item: unknown,
  rep: RepeatBinding,
  full: boolean | undefined,
  m0: TemplateInstance['meta'] | undefined,
  k0: number,
): void {
  const scope = instance.scope;
  if (!scope) return;
  const partial = rep.partial || undefined;
  const meta = instance.meta;
  const fs = meta.fs;
  const kind = meta === m0 ? k0 : dpKind(meta, rep.itemVar);
  const mode: 1 | 2 = full || !scope.known || !kind ? 2 : 1;
  if (
    mode > 1
    || (kind !== 2 && (
      scope.u
      || !fs
      || !scope.partial !== !partial
      || !Object.is(scope.value, item)
      || (fs < 3 && item && (typeof item === 'object' || typeof item === 'function') && (fs !== 1 || !Object.isFrozen(item)))
    ))
  ) {
    if (mode > (scope.u ?? 0)) scope.u = mode;
  }
  scope.value = item;
  scope.known = true;
  scope.partial = partial;
}

function flushRow(
  host: RepeatHost,
  instance: TemplateInstance,
  rep: RepeatBinding,
): void {
  const scope = instance.scope;
  const mode = scope ? scope.u : 2;
  if (!mode) return;
  host.$updateInstance(instance, rep.partial || undefined, mode < 2 && instance.meta.dp ? rep.itemVar : undefined);
  if (scope) scope.u = 0;
}

function lastNonEmpty(
  items: readonly TemplateInstance[],
  count: number,
  parent?: Node | null,
): TemplateInstance | undefined {
  while (count > 0) {
    const inst = items[--count];
    if (inst.nodes.length && (parent === undefined || inst.nodes[0].parentNode === parent)) {
      return inst;
    }
  }
}

/** Return the root-container repeat owning `start`, descending only through active root conditionals. */
export function findRootRepeat(root: TemplateInstance, start: Node): RepeatBinding | undefined {
  const container = root.container;
  let cur: TemplateInstance | undefined = root;
  let stack: TemplateInstance[] | undefined;
  while (cur) {
    for (const rep of cur.repeats) if (rep.start === start) return rep;
    for (const slot of cur.conds) {
      if (slot && (slot as TemplateInstance).meta && (slot as TemplateInstance).container === container) {
        (stack ??= []).push(slot as TemplateInstance);
      }
    }
    cur = stack?.pop();
  }
}

/** Return the last live DOM node owned by `instance` in its container, or `null` if empty. */
export function lastInstanceNode(instance: TemplateInstance): Node | null {
  let cur: TemplateInstance | undefined = instance;
  let last: Node | null = null;
  while (cur) {
    const nodes = cur.nodes;
    if (!nodes.length) return last;
    last = nodes[nodes.length - 1];
    if (last.nodeType !== 8 /* COMMENT_NODE */) return last;
    const rep = findRootRepeat(cur, last);
    if (!rep) return last;
    cur = lastNonEmpty(rep.instances, rep.instances.length, last.parentNode);
  }
  return last;
}

/** Return the last live DOM node in `rep.instances[0..count - 1]`, or `rep.start`. */
export function lastRepeatNode(rep: RepeatBinding, count = rep.instances.length): Node | null {
  const inst = lastNonEmpty(rep.instances, count, rep.start?.parentNode);
  return inst ? lastInstanceNode(inst) : rep.start;
}

/** Cross-realm ShadowRoot-safe deep activeElement lookup. */
export function deepActiveElement(doc: Document | null): Element | null {
  let active: Element | null = doc?.activeElement ?? null;
  while (active?.shadowRoot?.activeElement) active = active.shadowRoot.activeElement;
  return active;
}

export function parentAcrossShadow(node: Node): Node | null {
  return node.parentNode ?? (node.nodeType === 11 ? (node as ShadowRoot).host : null);
}

/** Cross-realm ShadowRoot-safe ancestry check (`nodeType === 11` + `.host`). */
export function containsAcrossShadow(ancestor: Node, descendant: Node | null): boolean {
  for (let cur = descendant; cur; cur = parentAcrossShadow(cur)) {
    if (cur === ancestor) return true;
  }
  return false;
}

/** Progressive `ParentNode.prototype.moveBefore()` with focus-preserving `insertBefore` fallback. */
export function moveNodeBefore(container: ParentNode & Node, node: Node, ref: Node | null): void {
  if (node === ref || (node.parentNode === container && node.nextSibling === ref)) return;
  const connected = node.isConnected;
  const mb = connected && container.isConnected && (container as ParentNode & { moveBefore?: (n: Node, r: Node | null) => void }).moveBefore;
  if (typeof mb === 'function') {
    try {
      mb.call(container, node, ref);
      return;
    } catch { /* fall through to insertBefore */ }
  }
  const doc = connected && node.nodeType === 1 ? node.ownerDocument : null;
  const active = doc ? deepActiveElement(doc) : null;
  const keep = active && containsAcrossShadow(node, active) ? active : null;
  container.insertBefore(node, ref);
  if (keep?.isConnected && deepActiveElement(doc) !== keep) {
    (keep as HTMLElement).focus?.({ preventScroll: true });
  }
}

/** Move all live top-level nodes of `instance` immediately before `ref`, returning its last node (or `null` if empty). */
export function moveInstanceBefore(
  ref: Node | null,
  container: ParentNode & Node,
  instance: TemplateInstance,
): Node | null {
  const nodes = instance.nodes;
  if (!nodes.length) return null;
  const first = nodes[0];
  const p = first.parentNode;
  if (p && p !== container && p.nodeType === 11 && !(p as ShadowRoot).host) {
    const last = p.lastChild;
    container.insertBefore(p, ref);
    return last;
  }
  const last = lastInstanceNode(instance)!;
  if (first === ref || (p === container && last.nextSibling === ref)) return last;
  for (let node: Node | null = first; node;) {
    const next: Node | null = node === last ? null : node.nextSibling;
    moveNodeBefore(container, node, ref);
    node = next;
  }
  return last;
}

function insertNewRange(
  host: RepeatHost,
  ref: Node | null,
  container: ParentNode & Node,
  instances: readonly TemplateInstance[],
  start: number,
  end: number,
): Node | null {
  const frag = end - start > 1 ? container.ownerDocument?.createDocumentFragment() : undefined;
  let lead: TemplateInstance | undefined;
  for (let i = start; i < end; i++) {
    const inst = instances[i];
    lead ??= inst.nodes.length ? inst : undefined;
    if (frag) moveInstanceBefore(null, frag, inst);
    else host.$insertInstanceBefore(ref, container, inst);
  }
  if (frag && lead) host.$insertInstanceBefore(ref, container, lead);
  return lead?.nodes[0] ?? ref;
}

function syncPositional(
  host: RepeatHost,
  rep: RepeatBinding,
  items: readonly unknown[],
  container: ParentNode & Node,
  full?: boolean,
): void {
  const instances = rep.instances;
  const oldLength = instances.length;
  const reuseCount = Math.min(oldLength, items.length);
  const m0 = instances[0]?.meta;
  const k0 = dpKind(m0, rep.itemVar);
  let nextCount = reuseCount;

  for (let i = 0; i < reuseCount; i++) {
    rebindRow(instances[i], items[i], rep, full, m0, k0);
  }
  for (let i = reuseCount; i < items.length; i++) {
    const instance = host.$createBlockInstance(
      rep.blockIndex,
      itemScope(rep, items[i]),
      rep.owner,
      container,
    );
    if (instance) instances[nextCount++] = instance;
  }
  for (let i = reuseCount; i < oldLength; i++) {
    host.$removeInstance(instances[i]);
  }
  instances.length = nextCount;

  if (nextCount > reuseCount) {
    const tail = lastRepeatNode(rep, reuseCount);
    insertNewRange(host, tail ? tail.nextSibling : container.firstChild, container, instances, reuseCount, nextCount);
  }
  for (let i = 0; i < reuseCount; i++) {
    flushRow(host, instances[i], rep);
  }
  if (nextCount !== oldLength) host.$changeStructure();
}

function collectRepeatKeys(items: readonly unknown[], state: RepeatKeyState): 0 | 1 | 2 {
  const keys = state.nextKeys;
  const seen = state.map;
  const path = state.path;
  keys.length = items.length;
  seen.clear();
  let sharedOrder = true;

  try {
    for (let i = 0; i < items.length; i++) {
      const value = path ? dotWalk(items[i], path, 0) : items[i];
      if (typeof value !== 'string' && !Number.isFinite(value)) return 0;
      keys[i] = value as string | number;
      if (i < state.keys.length && value !== state.keys[i]) sharedOrder = false;
    }
  } catch {
    return 0;
  }
  // An unchanged prefix inherits its uniqueness proof, but not its values.
  if (!sharedOrder || items.length > state.keys.length) {
    for (const key of keys) seen.set(key, 0);
    const unique = seen.size === keys.length;
    seen.clear();
    if (!unique) return 0;
  }
  return sharedOrder ? 1 : 2;
}

function commitKeyIdentity(state: RepeatKeyState): void {
  const oldKeys = state.keys;
  state.keys = state.nextKeys;
  (state.nextKeys = oldKeys).length = 0;
}

/** Release retained keys and scratch indexes when a repeat loses its identity. */
export function clearRepeatKeyState(state: RepeatKeyState): void {
  state.keys.length = state.nextKeys.length = 0;
  state.map.clear();
}

function warnKeyFallback(rep: RepeatBinding, state: RepeatKeyState): void {
  if (state.warned) return;
  state.warned = true;
  const keyText = pathString(state.path);
  console.warn(
    `[webui] repeat "${pathString(rep.collection)}" produced duplicate or invalid values for child key="${keyText ? `${rep.itemVar}.${keyText}` : rep.itemVar}"; using positional reconciliation`,
  );
}

/** Return ascending indices in `0..len - 1` of the longest increasing subsequence of positive entries. */
function computeLis(sources: Int32Array, len: number): number[] {
  const tails: number[] = [];
  const prev = new Int32Array(len);
  for (let i = 0; i < len; i++) {
    const val = sources[i];
    if (val === 0) continue;
    let lo = 0;
    let hi = tails.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (sources[tails[mid]] < val) lo = mid + 1;
      else hi = mid;
    }
    if (lo > 0) prev[i] = tails[lo - 1];
    tails[lo] = i;
  }
  let k = tails.length;
  for (let idx = tails[k - 1]; k > 0; idx = prev[idx]) tails[--k] = idx;
  return tails;
}

function reconcileByKey(
  host: RepeatHost,
  rep: RepeatBinding,
  items: readonly unknown[],
  container: ParentNode & Node,
  state: RepeatKeyState,
  full?: boolean,
): void {
  const instances = rep.instances;
  const oldKeys = state.keys;
  const nextKeys = state.nextKeys;
  const oldLen = instances.length;
  const newLen = items.length;
  const m0 = instances[0]?.meta;
  const k0 = dpKind(m0, rep.itemVar);

  // 1. Skip common prefix (identical keys already in order at the start).
  let start = 0;
  while (start < oldLen && start < newLen && oldKeys[start] === nextKeys[start]) {
    rebindRow(instances[start], items[start], rep, full, m0, k0);
    start++;
  }

  // 2. Skip common suffix (identical keys already in order at the end).
  let oldEnd = oldLen;
  let newEnd = newLen;
  while (oldEnd > start && newEnd > start && oldKeys[oldEnd - 1] === nextKeys[newEnd - 1]) {
    rebindRow(instances[--oldEnd], items[--newEnd], rep, full, m0, k0);
  }

  const suffixLen = oldLen - oldEnd;
  const midNewLen = newEnd - start;
  let changed = false;
  let midCount = 0;
  let midInstances: TemplateInstance[] | undefined;
  let sources: Int32Array | undefined;
  let moved = false;
  let ref: Node | null = null;

  if (!midNewLen) {
    // Pure middle/head deletion: zero Map ops, zero DOM moves.
    for (let i = start; i < oldEnd; i++) {
      host.$removeInstance(instances[i]);
      changed = true;
    }
  } else {
    // Capture the anchor immediately after the middle range before any removals or moves.
    for (let i = oldEnd; i < oldLen && !(ref = instances[i].nodes[0] ?? null); i++);
    if (!ref) {
      const tail = lastRepeatNode(rep);
      ref = tail ? tail.nextSibling : container.firstChild;
    }

    const map = state.map;
    for (let i = start; i < oldEnd; i++) map.set(oldKeys[i], i);
    midInstances = new Array<TemplateInstance>(midNewLen);
    sources = new Int32Array(midNewLen);
    let maxOld = -1;
    for (let i = start; i < newEnd; i++) {
      const key = nextKeys[i];
      const oldIdx = map.get(key);
      let instance: TemplateInstance | null;
      if (oldIdx !== undefined) {
        map.delete(key);
        instance = instances[oldIdx];
        rebindRow(instance, items[i], rep, full, m0, k0);
        if (oldIdx < maxOld) moved = true;
        else maxOld = oldIdx;
        sources[midCount] = oldIdx + 1;
      } else {
        instance = host.$createBlockInstance(
          rep.blockIndex,
          itemScope(rep, items[i]),
          rep.owner,
          container,
        );
        if (!instance) continue;
        changed = true;
      }
      midInstances[midCount] = instance;
      nextKeys[start + midCount] = key;
      midCount++;
    }
    for (const oldIdx of map.values()) {
      host.$removeInstance(instances[oldIdx]);
      changed = true;
    }
    map.clear();
  }

  const nextCount = start + midCount + suffixLen;
  if (suffixLen && start + midCount !== oldEnd) {
    if (nextCount > oldLen) instances.length = nextCount;
    instances.copyWithin(start + midCount, oldEnd, oldLen);
  }
  for (let i = 0; i < midCount; i++) instances[start + i] = midInstances![i];
  if (start + midCount !== newEnd) nextKeys.copyWithin(start + midCount, newEnd, newLen);
  instances.length = nextKeys.length = nextCount;

  // Place newly created and non-LIS moved middle instances backward before `ref`,
  // coalescing contiguous newly created runs into a single forward batch insertion.
  if (midCount) {
    const lis = moved ? computeLis(sources!, midCount) : undefined;
    let lisIdx = lis ? lis.length - 1 : -1;
    for (let i = midCount - 1; i >= 0; i--) {
      const instance = instances[start + i];
      if (lisIdx >= 0 && i === lis![lisIdx]) {
        lisIdx--;
      } else if (!sources![i]) {
        let runStart = i;
        while (runStart > 0 && !sources![runStart - 1]) runStart--;
        ref = insertNewRange(host, ref, container, instances, start + runStart, start + i + 1);
        i = runStart;
        continue;
      } else if (moved) {
        host.$insertInstanceBefore(ref, container, instance);
      }
      if (instance.nodes.length) ref = instance.nodes[0];
    }
  }

  // Update reused instances in forward document order.
  for (let i = 0; i < nextCount; i++) {
    if (i < start || i >= start + midCount || sources![i - start] > 0) {
      flushRow(host, instances[i], rep);
    }
  }

  commitKeyIdentity(state);
  if (changed) host.$changeStructure();
}

// ── Reconciliation ──────────────────────────────────────────────────

/**
 * Reconcile a repeat binding against its current collection value.
 *
 * Called by `$updateInstance` (with `full = true`) or reactive `dp` updates
 * (with `full = false`). Resolves the collection path and applies either
 * positional or explicit-key identity.
 */
export function syncRepeat(
  host: RepeatHost,
  rep: RepeatBinding,
  full?: boolean,
): void {
  const resolved = host.$resolveValue(rep.collection, rep.scope);
  const items = Array.isArray(resolved) ? resolved : EMPTY_ITEMS;

  // Wiring and relocation own the live container; disposal clears it.
  const container = rep.container;
  if (!container) return;

  // Preserve SSR children until the collection root is explicitly supplied.
  // An explicit [] must still remove them, so root presence - not length -
  // distinguishes missing state from an empty collection.
  if (
    !rep.synced
    && rep.instances.length > 0
    && !host.$hasStateRoot(rep.collection, rep.scope)
  ) return;
  rep.synced = true;

  const state = rep.keyState;
  const order = state && items.length ? collectRepeatKeys(items, state) : 0;
  if (order === 2 && state!.keys.length === rep.instances.length) {
    reconcileByKey(host, rep, items, container, state!, full);
    return;
  }
  if (state && !order) {
    if ((typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) && items.length) {
      warnKeyFallback(rep, state);
    }
    clearRepeatKeyState(state);
  }
  syncPositional(host, rep, items, container, full);
  if (state && order) {
    if (rep.instances.length === items.length) commitKeyIdentity(state);
    else clearRepeatKeyState(state);
  }
}
