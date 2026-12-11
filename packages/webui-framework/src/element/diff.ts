// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/** Positional and explicit-key reconciliation for `<for>` repeat blocks. */

import type { PathSpec } from '../template-types.js';
import type {
  RepeatBinding,
  RepeatHost,
  RepeatKeyState,
  ScopeFrame,
  TemplateInstance,
} from './types.js';

const EMPTY_ITEMS: readonly unknown[] = [];

// ── Helpers ─────────────────────────────────────────────────────────

/** Walk a dotted path string or pre-split segment array without allocating. When `own` is true, returns whether every segment is an own property (or string `.length`). */
export function dotWalk(cursor: unknown, path: PathSpec, from: number, own?: boolean): unknown {
  const isStr = typeof path === 'string';
  for (const len = path.length; from <= len;) {
    const dot = isStr ? path.indexOf('.', from) : -1;
    const segment = isStr ? path.slice(from, dot < 0 ? undefined : dot) : path[from++];
    const last = isStr ? dot < 0 : from >= len;
    if (cursor == null || typeof cursor !== 'object') {
      return typeof cursor === 'string' && last && segment === 'length'
        ? (own || utf8Length(cursor))
        : (own ? false : undefined);
    }
    if (own && !Object.hasOwn(cursor, segment)) return false;
    cursor = (cursor as Record<string, unknown>)[segment];
    if (last) break;
    if (isStr) from = dot + 1;
  }
  return own || cursor;
}

function utf8Length(value: string): number {
  let bytes = value.length;
  let point: number | undefined;
  for (let i = 0; (point = value.codePointAt(i)) !== undefined; i++) {
    if (point >= 0x80) bytes += point < 0x800 ? 1 : 2;
    if (point >= 0x10000) i++;
  }
  return bytes;
}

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

function setItemScope(instance: TemplateInstance, item: unknown, partial?: boolean): void {
  if (!instance.scope) return;
  instance.scope.value = item;
  instance.scope.known = true;
  instance.scope.partial = partial;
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
  return undefined;
}

/** Return the root-container repeat owning `start`, descending only through active root conditionals. */
export function findRootRepeat(root: TemplateInstance, start: Node): RepeatBinding | undefined {
  const container = root.container;
  let cur: TemplateInstance | undefined = root;
  let stack: TemplateInstance[] | undefined;
  while (cur) {
    for (const rep of cur.repeats) if (rep.start === start) return rep;
    for (const cond of cur.conds) {
      if (cond.instance?.container === container) (stack ??= []).push(cond.instance);
    }
    cur = stack?.pop();
  }
  return undefined;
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
  let cur: Node | null = descendant;
  while (cur) {
    if (cur === ancestor) return true;
    cur = parentAcrossShadow(cur);
  }
  return false;
}

/** Progressive `ParentNode.prototype.moveBefore()` with focus-preserving `insertBefore` fallback. */
export function moveNodeBefore(container: ParentNode & Node, node: Node, ref: Node | null): void {
  if (node.parentNode === container && node.nextSibling === ref) return;
  const parent = container as ParentNode & { moveBefore?: (n: Node, r: Node | null) => void };
  if (typeof parent.moveBefore === 'function' && node.isConnected && container.isConnected) {
    try {
      parent.moveBefore(node, ref);
      return;
    } catch {
      // Fall through to insertBefore.
    }
  }
  const active = node.isConnected && node.nodeType === 1
    ? deepActiveElement(node.ownerDocument)
    : null;
  const restore = active && containsAcrossShadow(node, active)
    ? active as HTMLElement
    : null;
  container.insertBefore(node, ref);
  if (restore?.isConnected && deepActiveElement(restore.ownerDocument) !== restore) {
    restore.focus?.({ preventScroll: true });
  }
}

/** Move all live top-level nodes of `instance` immediately before `ref`, returning its last node (or `null` if empty). */
export function moveInstanceBefore(
  ref: Node | null,
  container: ParentNode & Node,
  instance: TemplateInstance,
): Node | null {
  const nodes = instance.nodes;
  if (nodes.length === 0) return null;
  const first = nodes[0];
  const last = lastInstanceNode(instance)!;
  if (first === ref || (first.parentNode === container && last.nextSibling === ref)) return last;
  for (let node: Node | null = first; node;) {
    const next: Node | null = node === last ? null : node.nextSibling;
    moveNodeBefore(container, node, ref);
    node = next;
  }
  return last;
}

function syncPositional(
  host: RepeatHost,
  rep: RepeatBinding,
  items: readonly unknown[],
  container: ParentNode & Node,
): void {
  const instances = rep.instances;
  const oldLength = instances.length;
  const reuseCount = Math.min(oldLength, items.length);
  let nextCount = reuseCount;
  let created = false;

  for (let i = 0; i < reuseCount; i += 1) {
    setItemScope(instances[i], items[i], rep.partial);
  }
  for (let i = reuseCount; i < items.length; i += 1) {
    const instance = host.$createBlockInstance(
      rep.blockIndex,
      itemScope(rep, items[i]),
      rep.owner,
      container,
    );
    if (instance) {
      instances[nextCount] = instance;
      nextCount += 1;
      created = true;
    }
  }
  for (let i = reuseCount; i < oldLength; i += 1) {
    host.$removeInstance(instances[i]);
  }
  instances.length = nextCount;

  if (nextCount > reuseCount) {
    const tail = lastRepeatNode(rep, reuseCount);
    const ref = tail ? tail.nextSibling : container.firstChild ?? null;
    for (let i = reuseCount; i < nextCount; i += 1) {
      host.$insertInstanceBefore(ref, container, instances[i]);
    }
  }
  for (let i = 0; i < reuseCount; i += 1) {
    host.$updateInstance(instances[i], rep.partial || undefined);
  }
  if (created || oldLength > reuseCount) host.$changeStructure();
}

function collectRepeatKeys(items: readonly unknown[], state: RepeatKeyState): 0 | 1 | 2 {
  const keys = state.nextKeys;
  const seen = state.map;
  const path = state.path;
  keys.length = items.length;
  seen.clear();
  let sharedOrder = true;

  try {
    for (let i = 0; i < items.length; i += 1) {
      const value = path ? dotWalk(items[i], path, 0) : items[i];
      if (typeof value !== 'string' && (typeof value !== 'number' || !Number.isFinite(value))) {
        return 0;
      }
      keys[i] = value;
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
  state.nextKeys = oldKeys;
  oldKeys.length = 0;
}

/** Release retained keys and scratch indexes when a repeat loses its identity. */
export function clearRepeatKeyState(state: RepeatKeyState): void {
  state.keys.length = state.nextKeys.length = 0;
  state.map.clear();
}

export function pathString(path: PathSpec): string {
  return typeof path === 'string' ? path : path.join('.');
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
  for (let i = 0; i < len; i += 1) {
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
  let idx = k > 0 ? tails[k - 1] : -1;
  while (k > 0) {
    tails[--k] = idx;
    idx = prev[idx];
  }
  return tails;
}

function reconcileByKey(
  host: RepeatHost,
  rep: RepeatBinding,
  items: readonly unknown[],
  container: ParentNode & Node,
  state: RepeatKeyState,
): void {
  const instances = rep.instances;
  const oldKeys = state.keys;
  const nextKeys = state.nextKeys;
  const oldLen = instances.length;
  const newLen = items.length;
  const partial = rep.partial || undefined;

  // 1. Skip common prefix (identical keys already in order at the start).
  let start = 0;
  while (start < oldLen && start < newLen && oldKeys[start] === nextKeys[start]) {
    setItemScope(instances[start], items[start], rep.partial);
    start += 1;
  }

  // 2. Skip common suffix (identical keys already in order at the end).
  let oldEnd = oldLen;
  let newEnd = newLen;
  while (oldEnd > start && newEnd > start && oldKeys[oldEnd - 1] === nextKeys[newEnd - 1]) {
    oldEnd -= 1;
    newEnd -= 1;
    setItemScope(instances[oldEnd], items[newEnd], rep.partial);
  }

  const suffixLen = oldLen - oldEnd;
  const midNewLen = newEnd - start;
  let created = false;
  let removed = false;
  let midCount = 0;
  let midInstances: TemplateInstance[] | undefined;
  let sources: Int32Array | undefined;
  let moved = false;
  let ref: Node | null = null;

  if (midNewLen === 0) {
    // Pure middle/head deletion: zero Map ops, zero DOM moves.
    for (let i = start; i < oldEnd; i += 1) {
      host.$removeInstance(instances[i]);
      removed = true;
    }
  } else {
    // Capture the anchor immediately after the middle range before any removals or moves.
    for (let i = oldEnd; i < oldLen; i += 1) {
      if (instances[i].nodes.length > 0) {
        ref = instances[i].nodes[0];
        break;
      }
    }
    if (!ref) {
      const tail = lastRepeatNode(rep);
      ref = tail ? tail.nextSibling : container.firstChild ?? null;
    }

    const map = state.map;
    for (let i = start; i < oldEnd; i += 1) map.set(oldKeys[i], i);
    midInstances = new Array<TemplateInstance>(midNewLen);
    sources = new Int32Array(midNewLen);
    let maxOld = -1;
    for (let i = start; i < newEnd; i += 1) {
      const key = nextKeys[i];
      const oldIdx = map.get(key);
      let instance: TemplateInstance | null;
      if (oldIdx !== undefined) {
        map.delete(key);
        instance = instances[oldIdx];
        setItemScope(instance, items[i], rep.partial);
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
        if (instance) created = true;
      }
      if (instance) {
        midInstances[midCount] = instance;
        nextKeys[start + midCount] = key;
        midCount += 1;
      }
    }
    for (const oldIdx of map.values()) {
      host.$removeInstance(instances[oldIdx]);
      removed = true;
    }
    map.clear();
  }

  const nextCount = start + midCount + suffixLen;
  if (suffixLen > 0 && start + midCount !== oldEnd) {
    if (nextCount > oldLen) instances.length = nextCount;
    instances.copyWithin(start + midCount, oldEnd, oldLen);
  }
  if (midCount > 0) {
    for (let i = 0; i < midCount; i += 1) instances[start + i] = midInstances![i];
  }
  instances.length = nextCount;
  if (start + midCount !== newEnd) {
    nextKeys.copyWithin(start + midCount, newEnd, newLen);
  }
  nextKeys.length = nextCount;

  // Place newly created and non-LIS moved middle instances backward before `ref`.
  if (midCount > 0) {
    const lis = moved ? computeLis(sources!, midCount) : undefined;
    let lisIdx = lis ? lis.length - 1 : -1;
    for (let i = midCount - 1; i >= 0; i -= 1) {
      const instance = instances[start + i];
      if (lisIdx >= 0 && i === lis![lisIdx]) {
        lisIdx -= 1;
      } else if (moved || sources![i] === 0) {
        host.$insertInstanceBefore(ref, container, instance);
      }
      if (instance.nodes.length > 0) ref = instance.nodes[0];
    }
  }

  // Update reused instances in forward document order.
  for (let i = 0; i < nextCount; i += 1) {
    if (i < start || i >= start + midCount || sources![i - start] > 0) {
      host.$updateInstance(instances[i], partial);
    }
  }

  commitKeyIdentity(state);
  if (created || removed) host.$changeStructure();
}

function syncKeyed(
  host: RepeatHost,
  rep: RepeatBinding,
  items: readonly unknown[],
  container: ParentNode & Node,
  state: RepeatKeyState,
): void {
  const order = collectRepeatKeys(items, state);
  if (!order) {
    warnKeyFallback(rep, state);
    clearRepeatKeyState(state);
  }

  if (order !== 2 || state.keys.length !== rep.instances.length) {
    syncPositional(host, rep, items, container);
    if (order) {
      if (rep.instances.length === items.length) commitKeyIdentity(state);
      else clearRepeatKeyState(state);
    }
    return;
  }

  reconcileByKey(host, rep, items, container, state);
}

// ── Reconciliation ──────────────────────────────────────────────────

/**
 * Reconcile a repeat binding against its current collection value.
 *
 * Called by `$updateInstance` on every reactive update.  Resolves the
 * collection path and applies either positional or explicit-key identity.
 */
export function syncRepeat(
  host: RepeatHost,
  rep: RepeatBinding,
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

  if (rep.keyState && items.length) {
    syncKeyed(host, rep, items, container, rep.keyState);
  } else {
    syncPositional(host, rep, items, container);
    if (rep.keyState) clearRepeatKeyState(rep.keyState);
  }
}
