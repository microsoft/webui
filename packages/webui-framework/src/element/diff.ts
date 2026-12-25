// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/** Positional and explicit-key reconciliation for `<for>` repeat blocks. */

import type { CompiledRepeatMeta, PathSpec } from '../template-types.js';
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
    d: false,
  };
}

/** Keep client-created, hydrated and virtual repeat records in the same shape. */
export function createRepeatBinding(
  owner: TemplateInstance,
  [collection, itemVar, blockIndex, , key]: CompiledRepeatMeta,
  paths: readonly PathSpec[],
  container: Node,
  start: Comment,
  synced?: boolean,
  count = 0,
): RepeatBinding {
  return {
    collection: paths[collection], itemVar, blockIndex,
    container: container as ParentNode & Node, start,
    scope: owner.scope, owner, instances: count ? new Array<TemplateInstance>(count) : [],
    keyState: key === undefined ? undefined : createRepeatKeyState(paths[key]),
    synced,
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
 * On collection-only updates (`!full`), rows with `meta.fs === 3` skip when
 * `Object.is(scope.value, item)` holds and scope state is unchanged (replace
 * the item object to update a row, matching `@observable`). Legacy v8 blocks
 * lacking `dp[itemVar]` or carrying pre-verification `fs: 1 | 2`,
 * unknown-to-known transitions, partial-scope transitions, rows with native
 * live-property item bindings (absent `fs`), explicit full refreshes, and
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
): boolean {
  const scope = instance.scope;
  if (!scope) return true;
  const partial = rep.partial || undefined;
  const meta = instance.meta;
  const kind = meta === m0 ? k0 : dpKind(meta, rep.itemVar);
  const mode: 1 | 2 = full || !scope.known || !kind ? 2 : 1;
  if (
    mode > 1
    || (kind !== 2 && (
      scope.u
      || meta.fs !== 3
      || !scope.partial !== !partial
      || !Object.is(scope.value, item)
    ))
  ) {
    if (mode > (scope.u ?? 0)) scope.u = mode;
  }
  scope.value = item;
  scope.known = true;
  scope.partial = partial;
  return !!scope.u;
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
  while (count--) {
    const inst = items[count];
    if (inst.nodes.length && (parent === undefined || inst.nodes[0].parentNode === parent)) return inst;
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

function repeatEndRef(rep: RepeatBinding, container: ParentNode & Node, count?: number): Node | null {
  const tail = lastRepeatNode(rep, count);
  return tail ? tail.nextSibling : container.firstChild;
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
  const active = doc && deepActiveElement(doc);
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
  if (!p && nodes.length === 1) {
    container.insertBefore(first, ref);
    return first;
  }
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

function removeRange(
  host: RepeatHost,
  rep: RepeatBinding,
  container: ParentNode & Node,
  from: number,
  to: number,
  keys?: (string | number)[],
): void {
  const instances = rep.instances;
  if (!from && to === instances.length && to > 1 && host.$rr) host.$rr(rep, container);
  else for (let i = from; i < to; i++) host.$removeInstance(instances[i]);
  if (keys) {
    instances.copyWithin(from, to);
    keys.copyWithin(from, to);
    instances.length = keys.length = instances.length - (to - from);
  }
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
  let firstDirty = reuseCount;
  let lastDirty = -1;

  for (let i = 0; i < reuseCount; i++) {
    if (rebindRow(instances[i], items[i], rep, full, m0, k0)) {
      if (i < firstDirty) firstDirty = i;
      lastDirty = i;
    }
  }
  // A throwing patch must leave pending row work visible to the next scan.
  // A fresh mount, including one in a full conditional render, is uniform.
  if (lastDirty >= 0 || rep.partial) rep.bpUniform = undefined;
  if (items.length > reuseCount) {
    const ref = repeatEndRef(rep, container, reuseCount);
    const done = host.$mb?.(rep, items, reuseCount, items.length, container, instances, reuseCount, ref) ?? -1;
    if (done >= 0) {
      nextCount = done;
      if (!oldLength && !rep.partial) rep.bpUniform = true;
    } else {
      rep.bpUniform = undefined;
      for (let i = reuseCount; i < items.length; i++) {
        const instance = host.$createBlockInstance(rep.blockIndex, itemScope(rep, items[i]), rep.owner, container);
        if (instance) instances[nextCount++] = instance;
      }
      if (nextCount > reuseCount) insertNewRange(host, ref, container, instances, reuseCount, nextCount);
    }
  } else {
    removeRange(host, rep, container, reuseCount, oldLength);
    if (!nextCount) rep.bpUniform = undefined;
  }
  instances.length = nextCount;
  for (let i = firstDirty; i <= lastDirty; i++) flushRow(host, instances[i], rep);
  if (nextCount !== oldLength) host.$changeStructure();
}

function keyPropOf(path: PathSpec): string | null {
  // Keep `length` on `dotWalk` so string items (`key="{{item.length}}"`) retain UTF-8 byte-length semantics.
  return typeof path === 'string' && path !== 'length' && path.indexOf('.') < 0 ? path : null;
}

function readKey(item: unknown, path: PathSpec, prop: string | null): string | number | undefined {
  const v = prop
    ? (item && typeof item === 'object' ? (item as Record<string, unknown>)[prop] : undefined)
    : (path ? dotWalk(item, path, 0) : item);
  return typeof v === 'string' || Number.isFinite(v) ? v as string | number : undefined;
}

function checkRow(
  inst: TemplateInstance,
  item: unknown,
  m0: TemplateInstance['meta'],
  partial?: boolean,
  uniform?: boolean,
): -1 | 0 | 1 {
  const s = inst.scope;
  return !uniform && (inst.meta !== m0 || !s?.known || s.u || (partial !== undefined && !!s.partial !== partial))
    ? -1 : Object.is(s!.value, item) ? 1 : 0;
}

function collectRepeatKeys(
  items: readonly unknown[],
  state: RepeatKeyState,
  instances?: readonly TemplateInstance[],
): 0 | 1 | 2 {
  const keys = state.nextKeys, oldKeys = state.keys;
  const oldLen = oldKeys.length, newLen = items.length;
  const path = state.path, prop = keyPropOf(path);
  keys.length = newLen;
  const m0 = instances && oldLen && oldLen === instances.length && instances[0].meta.fs === 3
    ? instances[0].meta : undefined;
  let oldEnd = oldLen, newEnd = newLen, readAny = false;

  if (m0) {
    while (oldEnd && newEnd && checkRow(instances![oldEnd - 1], items[newEnd - 1], m0) > 0) {
      keys[--newEnd] = oldKeys[--oldEnd];
    }
  }
  let sharedOrder = newEnd === newLen || oldLen === newLen, increasing = newEnd === newLen;

  try {
    for (let i = 0; i < newEnd; i++) {
      const value = m0 && i < oldEnd && checkRow(instances![i], items[i], m0) > 0
        ? oldKeys[i]
        : (readAny = true, readKey(items[i], path, prop));
      if (value === undefined) return 0;
      if (i < oldLen && value !== oldKeys[i]) sharedOrder = false;
      increasing &&= typeof value === 'number' && (!i || value > (keys[i - 1] as number));
      keys[i] = value;
    }
  } catch {
    return 0;
  }
  // Increasing finite numbers are distinct; a shared prefix or disjoint verified prefix/suffix inherits uniqueness.
  if (!increasing && readAny && (!sharedOrder || newLen > oldLen)) {
    const seen = state.map;
    for (const k of keys) seen.set(k, 0);
    const unique = seen.size === newLen;
    seen.clear();
    if (!unique) return 0;
  }
  return sharedOrder ? 1 : 2;
}

/** Match an unchanged order, one contiguous deletion, or one pair swap against already unique keys. */
function syncKeyedFast(
  host: RepeatHost,
  rep: RepeatBinding,
  items: readonly unknown[],
  container: ParentNode & Node,
  state: RepeatKeyState,
): boolean {
  const path = state.path, prop = keyPropOf(path);
  const instances = rep.instances, oldKeys = state.keys;
  const len = items.length, gap = instances.length - len;
  if (gap < 0 || oldKeys.length !== instances.length) return false;
  const m0 = instances[0].meta;
  if (m0.fs !== 3 || (dpKind(m0, rep.itemVar) & 1) === 0) return false;
  const partial = !!rep.partial, uniform = !!rep.bpUniform && !partial;
  let a = len, b = -1, count = 0, lo = len, hi = -1;
  try {
    for (let i = 0; i < len; i++) {
      const item = items[i];
      let old = i < a ? i : i === b ? a : i + gap;
      let r = checkRow(instances[old], item, m0, partial, uniform);
      if (r < 0) return false;
      if (!r) {
        const key = readKey(item, path, prop);
        if (key === undefined) return false;
        if (key !== oldKeys[old]) {
          if (a !== len) return false;
          a = i;
          old = gap ? old + gap : (b = oldKeys.indexOf(key, i + 1));
          if (old < 0 || key !== oldKeys[old]) return false;
          r = checkRow(instances[old], item, m0, partial, uniform);
          if (r < 0) return false;
        }
        if (!r) {
          if (!count++) lo = i;
          hi = i;
        }
      }
    }
  } catch {
    return false;
  }

  if (b >= 0) {
    const left = instances[a], right = instances[b], ln = left.nodes[0], rn = right.nodes[0];
    if (!ln || !rn
      || (a ? lastInstanceNode(instances[a - 1]) : rep.start)?.nextSibling !== ln
      || lastInstanceNode(instances[b - 1])?.nextSibling !== rn) return false;
    instances[a] = right;
    instances[b] = left;
    const key = oldKeys[a];
    oldKeys[a] = oldKeys[b];
    oldKeys[b] = key;
  }

  // Rebind all survivors before any DOM work can invoke authored code. For
  // two edits the endpoints are the entire dirty set, even when far apart.
  const step = count === 2 ? hi - lo : 1;
  const wasUniform = rep.bpUniform;
  if (count) {
    rep.bpUniform = undefined;
    for (let i = lo; i <= hi; i += step) {
      const scope = instances[i < a ? i : i + gap].scope!;
      const item = items[i];
      if (!Object.is(scope.value, item)) {
        scope.value = item;
        scope.u = 1;
      }
    }
  }
  if (gap) {
    removeRange(host, rep, container, a, a + gap, oldKeys);
  } else if (b >= 0) {
    const afterA = lastInstanceNode(instances[b])!.nextSibling;
    state.d = true;
    host.$insertInstanceBefore(lastInstanceNode(instances[a])!.nextSibling, container, instances[b]);
    if (b > a + 1) host.$insertInstanceBefore(afterA, container, instances[a]);
    state.d = false;
  }
  if (count) {
    if (!host.$bp?.(rep, instances, items, count, lo, hi, lo, hi)) {
      for (let i = lo; i <= hi; i += step) flushRow(host, instances[i], rep);
    }
    rep.bpUniform = wasUniform;
  }
  if (gap) host.$changeStructure();
  return true;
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
  state.d = false;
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
  let oldLen = instances.length;
  const newLen = items.length;
  const m0 = instances[0]?.meta;
  const k0 = dpKind(m0, rep.itemVar);

  let start = 0, oldEnd = oldLen, newEnd = newLen, anyDirty = false;
  while (start < oldEnd && start < newEnd && oldKeys[start] === nextKeys[start]) {
    if (rebindRow(instances[start], items[start], rep, full, m0, k0)) anyDirty = true;
    start++;
  }
  while (oldEnd > start && newEnd > start && oldKeys[oldEnd - 1] === nextKeys[newEnd - 1]) {
    if (rebindRow(instances[--oldEnd], items[--newEnd], rep, full, m0, k0)) anyDirty = true;
  }

  const suffixLen = oldLen - oldEnd;
  const midNewLen = newEnd - start;
  if (anyDirty || rep.partial) rep.bpUniform = undefined;
  let changed = false;
  let midCount = 0;
  let midInstances: TemplateInstance[] | undefined;
  let sources: Int32Array | undefined;
  let moved = false;
  let ref: Node | null = null;

  const map = state.map;
  if (!midNewLen) {
    removeRange(host, rep, container, start, oldEnd);
    changed = true;
  } else {
    for (let i = oldEnd; i < oldLen && !(ref = instances[i].nodes[0] ?? null); i++);
    ref ??= repeatEndRef(rep, container);
    midInstances = new Array<TemplateInstance>(midNewLen);
    try {
      for (let i = start; i < oldEnd; i++) map.set(oldKeys[i], i);
      // Pure insertion (`!map.size`, e.g. prepend) or pure replacement (0 reused keys in middle)
      // on blueprint-eligible rows: mount into detached `midInstances`, then remove old rows & insert.
      let pureBatch = !!host.$mb && !!m0?.bp && (!map.size || midNewLen > 1);
      if (pureBatch && map.size) {
        for (let i = start; i < newEnd; i++) if (map.has(nextKeys[i])) { pureBatch = false; break; }
      }
      if (pureBatch) {
        const done = host.$mb!(
          rep, items, start, newEnd, container, midInstances, 0, ref,
          () => {
            map.clear();
            if (oldEnd > start) removeRange(host, rep, container, start, oldEnd, oldKeys);
            return ref;
          },
        );
        if (done >= 0) {
          midCount = done;
          changed = true;
          if (oldEnd - start === oldLen && !rep.partial) rep.bpUniform = true;
          oldLen = instances.length;
          oldEnd = start;
        }
      }
      if (!changed) {
        rep.bpUniform = undefined;
        sources = new Int32Array(midNewLen);
        let maxOld = -1;
        for (let i = start; i < newEnd; i++) {
          const key = nextKeys[i], oldIdx = map.get(key);
          let instance: TemplateInstance | null;
          if (oldIdx !== undefined) {
            map.delete(key);
            instance = instances[oldIdx];
            if (rebindRow(instance, items[i], rep, full, m0, k0)) anyDirty = true;
            if (oldIdx < maxOld) moved = true;
            else maxOld = oldIdx;
            sources[midCount] = oldIdx + 1;
          } else {
            instance = host.$createBlockInstance(rep.blockIndex, itemScope(rep, items[i]), rep.owner, container);
            if (!instance) continue;
            changed = true;
          }
          midInstances[midCount] = instance;
          nextKeys[start + midCount++] = key;
        }
        if (map.size === oldLen) {
          changed = true;
          removeRange(host, rep, container, 0, oldLen, oldKeys);
          map.clear();
        }
        if (midCount) {
          state.d = true;
          try {
            const lis = moved ? computeLis(sources!, midCount) : undefined;
            let lisIdx = lis ? lis.length - 1 : -1;
            for (let i = midCount - 1; i >= 0; i--) {
              const instance = midInstances[i];
              if (lisIdx >= 0 && i === lis![lisIdx]) lisIdx--;
              else if (!sources![i]) {
                let runStart = i;
                while (runStart > 0 && !sources![runStart - 1]) runStart--;
                ref = insertNewRange(host, ref, container, midInstances, runStart, i + 1);
                i = runStart;
                continue;
              } else if (moved) host.$insertInstanceBefore(ref, container, instance);
              ref = instance.nodes[0] ?? ref;
            }
          } catch (err) {
            for (let i = midCount; i--;) {
              if (!sources![i]) host.$removeInstance(midInstances[i]);
            }
            throw err;
          }
          state.d = false;
        }
        if (map.size) {
          changed = true;
          for (const oldIdx of map.values()) host.$removeInstance(instances[oldIdx]);
        }
      }
    } finally {
      map.clear();
    }
  }

  const midEnd = start + midCount;
  const nextCount = midEnd + suffixLen;
  if (suffixLen && midEnd !== oldEnd) {
    if (nextCount > oldLen) instances.length = nextCount;
    instances.copyWithin(midEnd, oldEnd, oldLen);
  }
  for (let i = 0; i < midCount; i++) instances[start + i] = midInstances![i];
  if (midEnd !== newEnd) nextKeys.copyWithin(midEnd, newEnd, newLen);
  instances.length = nextKeys.length = nextCount;
  commitKeyIdentity(state);
  if (anyDirty) {
    for (let i = 0; i < instances.length; i++) {
      if (i < start || i >= midEnd || (sources && sources[i - start] > 0)) {
        flushRow(host, instances[i], rep);
      }
    }
  }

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

  const instances = rep.instances;
  // Preserve SSR children until the collection root is explicitly supplied.
  // An explicit [] must still remove them, so root presence - not length -
  // distinguishes missing state from an empty collection.
  if (
    !rep.synced
    && instances.length
    && !host.$hasStateRoot(rep.collection, rep.scope)
  ) return;
  rep.synced = true;

  const state = rep.keyState;
  let order: 0 | 1 | 2 = 0;
  if (state) {
    if (items.length) {
      if (state.d) {
        for (let i = instances.length, ref = repeatEndRef(rep, container); i--;) {
          host.$insertInstanceBefore(ref, container, instances[i]);
          ref = instances[i].nodes[0] ?? ref;
        }
        state.d = false;
      }
      if (!full && syncKeyedFast(host, rep, items, container, state)) return;
      order = collectRepeatKeys(items, state, instances);
      if (order === 2 && state.keys.length === instances.length) {
        return reconcileByKey(host, rep, items, container, state, full);
      }
      if (!order && (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__)) {
        warnKeyFallback(rep, state);
      }
    }
    if (!order) clearRepeatKeyState(state);
  }
  syncPositional(host, rep, items, container, full);
  if (order) {
    if (instances.length === items.length) commitKeyIdentity(state!);
    else clearRepeatKeyState(state!);
  }
}
