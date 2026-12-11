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

function lastNonEmpty(items: readonly TemplateInstance[], count: number): TemplateInstance | undefined {
  while (count > 0) if (items[--count].nodes.length) return items[count];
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
    cur = lastNonEmpty(rep.instances, rep.instances.length);
  }
  return last;
}

/** Return the last live DOM node in `rep.instances[0..count - 1]`, or `rep.start`. */
export function lastRepeatNode(rep: RepeatBinding, count = rep.instances.length): Node | null {
  const inst = lastNonEmpty(rep.instances, count);
  return inst ? lastInstanceNode(inst) : rep.start;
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
    let cursor = lastRepeatNode(rep, reuseCount);
    for (let i = reuseCount; i < nextCount; i += 1) {
      cursor = host.$insertInstanceAfter(cursor, container, instances[i]);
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
    for (const key of keys) seen.set(key, null);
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

function reconcileByKey(
  host: RepeatHost,
  rep: RepeatBinding,
  items: readonly unknown[],
  container: ParentNode & Node,
  state: RepeatKeyState,
): void {
  const instances = rep.instances;
  const map = state.map;
  let nextCount = 0;
  let created = false;
  let removed = false;

  for (let i = 0; i < items.length; i += 1) {
    const key = state.nextKeys[i];
    let instance = map.get(key);
    if (instance) {
      map.set(key, null);
      setItemScope(instance, items[i], rep.partial);
    } else {
      instance = host.$createBlockInstance(
        rep.blockIndex,
        itemScope(rep, items[i]),
        rep.owner,
        container,
      ) ?? undefined;
      if (instance) created = true;
    }
    if (instance) {
      instances[nextCount] = instance;
      state.nextKeys[nextCount] = key;
      nextCount += 1;
    }
  }
  state.nextKeys.length = nextCount;

  for (const instance of map.values()) {
    if (instance) {
      host.$removeInstance(instance);
      removed = true;
    }
  }
  let cursor: Node | null = rep.start;
  for (let i = 0; i < nextCount; i += 1) {
    cursor = host.$insertInstanceAfter(cursor, container, instances[i]);
  }
  for (let i = 0; i < nextCount; i += 1) {
    if (map.get(state.nextKeys[i]) === null) {
      host.$updateInstance(instances[i], rep.partial || undefined);
    }
  }
  map.clear();

  instances.length = nextCount;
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

  for (let i = 0; i < state.keys.length; i += 1) {
    state.map.set(state.keys[i], rep.instances[i]);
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
