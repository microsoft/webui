// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Tiny, zero-dependency per-island event delegator for O(interacted) startup.
 *
 * Keeps startup bundles under ~1.2 KB gzip with zero `customElements.define()`,
 * zero `connectedCallback` upgrade storm, zero `TemplateInstance` allocations,
 * and zero `#webui-data` `JSON.parse()` until a user interacts with (or an
 * explicit `visible`/`idle` trigger wakes) a specific custom-element island.
 *
 * Works across both Light DOM and open Shadow DOM via `event.composedPath()`,
 * replays unmodified primary clicks after the target island upgrades, and
 * tears down all document listeners once every registered island has loaded
 * (preserving browser bfcache eligibility).
 */

/** Dynamic import loader that defines (and starts runtime for) one island tag. */
export type IslandLoader = () => Promise<unknown>;

/** Declarative wake configuration for one custom-element island. */
export interface IslandSpec {
  readonly load: IslandLoader;
  /**
   * Optional secondary wake trigger in addition to user interaction:
   * - `'interaction'` (default): load only when the user interacts with this tag
   * - `'visible'`: also load when any instance nears the viewport (`IntersectionObserver`)
   * - `'idle'`: also load when the main thread is idle (`requestIdleCallback`)
   */
  readonly on?: 'interaction' | 'visible' | 'idle';
}

/** Map of custom-element tag names to dynamic loaders or {@link IslandSpec}s. */
export type IslandMap = Readonly<Record<string, IslandLoader | IslandSpec>>;

/** Options for {@link installIslandDelegation}. */
export interface IslandDelegationOptions {
  /** Delegation root (defaults to `document`). */
  readonly root?: Document | Element;
  /** Additional capture wake events beyond `pointerdown`, `focusin`, `keydown`. */
  readonly events?: readonly string[];
  /** Called if a dynamic island loader rejects. */
  readonly onError?: (tag: string, error: unknown) => void;
  /** `IntersectionObserver` rootMargin for `on: 'visible'` islands (default `'200px'`). */
  readonly rootMargin?: string;
}

/** Control handle returned by {@link installIslandDelegation}. */
export interface IslandDelegationHandle {
  /** Remove all listeners and observers without loading remaining islands. */
  readonly dispose: () => void;
  /** Programmatically load and upgrade one registered island tag. */
  readonly wake: (tag: string) => Promise<void>;
}

const OK = Promise.resolve();
const replayed = new WeakSet<Event>();
// Maps an exclusions Set to ref-counts per tag; key '' === 1 marks a delegator-created Set.
const exclCounts = new WeakMap<Set<string>, Map<string, number>>();

type Edit = [target: EventTarget, ev: Event, pending: number, ok: number];
type OwnedEdit = [item: Edit, tags: Set<string>];

const edits = new Set<Edit>();

type GlobalBag = { templateHostExclusions?: Set<string>; _rb?: () => void };

const g = globalThis as unknown as {
  document?: Document;
  window?: { __webui?: GlobalBag };
  customElements?: CustomElementRegistry;
  IntersectionObserver?: typeof IntersectionObserver;
  requestIdleCallback?: typeof requestIdleCallback;
  cancelIdleCallback?: typeof cancelIdleCallback;
  MouseEvent?: typeof MouseEvent;
  PointerEvent?: typeof PointerEvent;
  InputEvent?: typeof InputEvent;
};

function bump<K>(map: Map<K, number>, key: K, delta: number): number {
  const next = (map.get(key) ?? 0) + delta;
  if (next > 0) map.set(key, next);
  else map.delete(key);
  return next;
}

/** Return whether an event was replayed after per-island delegation hydrated its target. */
export function isIslandReplay(event: Event): boolean {
  return replayed.has(event);
}

/**
 * Install one lightweight document-level event delegator that loads and
 * hydrates each custom-element island independently on first interaction.
 */
export function installIslandDelegation(
  islands: IslandMap,
  options: IslandDelegationOptions = {},
): IslandDelegationHandle {
  const root: Document | Element | undefined = options.root ?? g.document;
  const pending = new Map<string, IslandSpec>();
  const inflight = new Map<string, Promise<void>>();
  const reserved = new Set<string>();
  const ce = g.customElements;

  for (const raw of Object.keys(islands)) {
    const tag = raw.toLowerCase();
    const entry = islands[raw];
    if (!ce?.get(tag)) pending.set(tag, typeof entry === 'function' ? { load: entry } : entry);
  }
  if (!root || !pending.size) return { dispose() {}, wake: () => OK };

  const bag = g.window && (g.window.__webui ??= {});
  let excl: Set<string> | undefined;
  let counts: Map<string, number> | undefined;
  if (bag) {
    const created = !bag.templateHostExclusions;
    excl = bag.templateHostExclusions ??= new Set();
    counts = exclCounts.get(excl) ?? (exclCounts.set(excl, counts = new Map()), counts);
    if (created) bump(counts, '', 1);
  }
  let trig = 0;
  for (const [tag, spec] of pending) {
    if (counts && (counts.has(tag) || !excl!.has(tag))) {
      excl!.add(tag);
      bump(counts, tag, 1);
      reserved.add(tag);
    }
    trig |= spec.on === 'visible' ? 1 : spec.on === 'idle' ? 2 : 0;
  }

  const release = (tag: string): void => {
    if (!reserved.delete(tag) || bump(counts!, tag, -1)) return;
    excl!.delete(tag);
    if (bag!.templateHostExclusions === excl && !excl!.size && counts!.has('')) {
      delete bag!.templateHostExclusions;
      bag!._rb?.();
    }
  };

  let disposed = false;
  let io: IntersectionObserver | undefined;
  let idleId = 0;
  const shadows = new Map<EventTarget, number>();
  const owned = new Set<OwnedEdit>();
  const events: readonly string[] = [
    'pointerdown', 'focusin', 'keydown', 'input', 'change', 'click',
    ...(options.events ?? []),
  ];

  const loadTag = (raw: string): Promise<void> => {
    const key = raw.toLowerCase();
    let p = inflight.get(key);
    const spec = !p && pending.get(key);
    if (!spec) return p ?? OK;
    inflight.set(key, p = OK
      .then(spec.load)
      .then((): unknown => !ce?.get(key) && ce?.whenDefined(key))
      .then(
        () => {
          inflight.delete(key);
          pending.delete(key);
          release(key);
          if (!pending.size) teardown();
        },
        (err) => {
          inflight.delete(key);
          if (options.onError) options.onError(key, err);
          else queueMicrotask(() => { throw err; });
          throw err;
        },
      ));
    return p;
  };

  const loadChain = (tags: Set<string>): Promise<void> => {
    let p = OK;
    for (const t of [...tags].reverse()) p = p.then(() => loadTag(t));
    return p;
  };

  const walk = (start: Node | null, tags = new Set<string>()): Set<string> => {
    for (
      let n = start;
      n;
      n = (n as Element).assignedSlot ?? n.parentNode ?? (n.nodeType === 11 ? (n as ShadowRoot).host : null)
    ) {
      if (pending.has((n as Element).localName)) tags.add((n as Element).localName);
    }
    return tags;
  };

  const endEdit = (entry: OwnedEdit, ok?: number): void => {
    const [item] = entry;
    if (!owned.delete(entry)) return;
    if (ok) item[3] = 1;
    if (!--item[2]) {
      if (item[3]) {
        void OK.then(() => {
          for (const x of edits) {
            if (!x[2]) {
              edits.delete(x);
              x[0].dispatchEvent(x[1]);
            }
          }
        });
      } else {
        edits.delete(item);
      }
    }
  };

  const onEvent = (event: Event): void => {
    if (disposed || !pending.size || replayed.has(event)) return;
    const path = event.composedPath?.() ?? [event.target];
    const tags = new Set<string>();
    let shadow: EventTarget | undefined;
    for (const node of path) {
      if ((node as Node | null)?.nodeType === 11 && node !== root) shadow ??= node as EventTarget;
      if (pending.has((node as Element | null)?.localName as string)) tags.add((node as Element).localName);
    }
    if (shadow && path.at(-1) === shadow) walk(shadow as Node, tags);
    if (!tags.size) return;
    const target = path[0] ?? event.target;
    const type = event.type;
    const view = (target as { ownerDocument?: Document | null } | null)?.ownerDocument?.defaultView as
      | EventView
      | null
      | undefined;
    let item: Edit | undefined;
    if (target && (type === 'input' || type === 'change')) {
      const IE = view?.InputEvent ?? g.InputEvent;
      const clone = new (IE && event instanceof IE ? IE : Event)(type, event);
      replayed.add(clone);
      for (const x of edits) if (x[0] === target && x[1].type === type) item = x;
      if (item) edits.delete(item);
      else item = [target, clone, 0, 0];
      item[1] = clone;
      edits.add(item);
      next: if (!shadow || shadows.has(shadow)) {
        scan: for (const t of tags) {
          for (const e of owned) if (e[0] === item && e[1].has(t)) continue scan;
          break next;
        }
        return;
      }
    }
    const load = loadChain(tags);
    if (shadow) {
      if (bump(shadows, shadow, 1) === 1) shadow.addEventListener('change', onEvent, true);
      const drop = (): void => {
        if (!bump(shadows, shadow, -1)) shadow.removeEventListener('change', onEvent, true);
      };
      void load.then(drop, drop);
    }
    if (item) {
      const entry: OwnedEdit = [item, tags];
      item[2]++;
      owned.add(entry);
      void load.then(() => endEdit(entry, 1), () => endEdit(entry));
      return;
    }
    if (target && type === 'click') {
      const MC = view?.MouseEvent ?? g.MouseEvent;
      if (
        MC && event instanceof MC && event.cancelable && !event.defaultPrevented &&
        !event.button && !event.altKey && !event.ctrlKey && !event.metaKey && !event.shiftKey
      ) {
        const PC = view?.PointerEvent ?? g.PointerEvent;
        const clone = new (PC && event instanceof PC ? PC : MC)(type, event);
        replayed.add(clone);
        event.preventDefault();
        event.stopImmediatePropagation();
        const replay = (): void => { if (!disposed) target.dispatchEvent(clone); };
        void load.then(replay, replay);
        return;
      }
    }
    void load.catch(() => {});
  };

  for (const type of events) root.addEventListener(type, onEvent, true);

  if (trig & 1 && g.IntersectionObserver && (root as Partial<Document>).querySelectorAll) {
    const stack: ParentNode[] = [root];
    while (stack.length) {
      for (const el of stack.pop()!.querySelectorAll('*')) {
        if (pending.get(el.localName)?.on === 'visible') {
          (io ??= new g.IntersectionObserver(
            (entries) => {
              for (const e of entries) {
                if (e.isIntersecting) {
                  io?.unobserve(e.target);
                  void loadChain(walk(e.target)).catch(() => {});
                }
              }
            },
            { rootMargin: options.rootMargin ?? '200px' },
          )).observe(el);
        }
        if (el.shadowRoot) stack.push(el.shadowRoot);
      }
    }
  }

  if (trig & 2) {
    const run = (): void => {
      idleId = 0;
      for (const [tag, spec] of pending) if (spec.on === 'idle') void loadTag(tag).catch(() => {});
    };
    idleId = g.requestIdleCallback
      ? g.requestIdleCallback(run, { timeout: 5000 })
      : setTimeout(run, 1) as unknown as number;
  }

  const teardown = (): void => {
    for (const type of events) root.removeEventListener(type, onEvent, true);
    for (const [s] of shadows) s.removeEventListener('change', onEvent, true);
    shadows.clear();
    io?.disconnect();
    if (idleId) {
      (g.requestIdleCallback ? g.cancelIdleCallback : clearTimeout)?.(idleId);
      idleId = 0;
    }
  };

  return {
    dispose() {
      disposed = true;
      teardown();
      for (const tag of reserved) release(tag);
      for (const entry of owned) endEdit(entry);
    },
    wake: loadTag,
  };
}

type EventView = Window & {
  MouseEvent?: typeof MouseEvent;
  PointerEvent?: typeof PointerEvent;
  InputEvent?: typeof InputEvent;
};
