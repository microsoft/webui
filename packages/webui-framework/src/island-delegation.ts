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

const WAKE = ['pointerdown', 'focusin', 'keydown', 'input', 'change', 'click'] as const;
const OK = Promise.resolve();
const noop = (): void => {};
const replayed = new WeakSet<Event>();
// Maps an exclusions Set to ref-counts per tag; key '' === 1 marks a delegator-created Set.
const exclCounts = new WeakMap<Set<string>, Map<string, number>>();

type Edit = [target: EventTarget, ev: Event, pending: number, ok: number];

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

  for (const [raw, entry] of Object.entries(islands)) {
    const tag = raw.toLowerCase();
    if (!ce?.get(tag)) pending.set(tag, typeof entry === 'function' ? { load: entry } : entry);
  }
  if (!root || !pending.size) return { dispose: noop, wake: () => OK };

  const bag = g.window && (g.window.__webui ??= {});
  let excl: Set<string> | undefined;
  let counts: Map<string, number> | undefined;
  if (bag) {
    const created = !bag.templateHostExclusions;
    excl = bag.templateHostExclusions ??= new Set();
    counts = exclCounts.get(excl) ?? (exclCounts.set(excl, counts = new Map()), counts);
    if (created) counts.set('', 1);
  }
  const visible = new Set<string>();
  let hasIdle = false;
  for (const [tag, { on }] of pending) {
    if (excl && counts && (counts.has(tag) || !excl.has(tag))) {
      excl.add(tag);
      bump(counts, tag, 1);
      reserved.add(tag);
    }
    if (on === 'visible') visible.add(tag);
    else if (on === 'idle') hasIdle = true;
  }

  let disposed = false;
  let listening = true;
  let io: IntersectionObserver | undefined;
  let idleId: number | undefined;
  const rIC = g.requestIdleCallback;
  const shadows = new Map<EventTarget, number>();
  const events: readonly string[] = options.events ? [...WAKE, ...options.events] : WAKE;

  const pushTag = (tags: Set<string>, node: unknown): void => {
    const tag = (node as Element | null)?.localName;
    if (tag && pending.has(tag)) tags.add(tag);
  };

  const unwatch = (s: EventTarget, delta = -1): void => {
    if (!bump(shadows, s, delta)) s.removeEventListener('change', onEvent, true);
  };

  const release = (tag: string): void => {
    if (!reserved.delete(tag) || !excl || !counts || bump(counts, tag, -1)) return;
    excl.delete(tag);
    if (bag?.templateHostExclusions === excl && !excl.size && counts.has('')) {
      delete bag.templateHostExclusions;
      bag._rb?.();
    }
  };

  const teardown = (): void => {
    if (listening) {
      listening = false;
      for (const type of events) root.removeEventListener(type, onEvent, true);
    }
    for (const [s, n] of shadows) unwatch(s, -n);
    io?.disconnect();
    io = undefined;
    if (idleId) {
      (rIC ? g.cancelIdleCallback : clearTimeout)?.(idleId);
      idleId = undefined;
    }
  };

  const loadTag = (key: string): Promise<void> => {
    const hit = inflight.get(key);
    if (hit) return hit;
    const spec = pending.get(key);
    if (!spec) return OK;
    const p = OK
      .then(spec.load)
      .then(() => (ce && !ce.get(key) ? ce.whenDefined(key) : undefined))
      .then(
        () => {
          pending.delete(key);
          inflight.delete(key);
          release(key);
          if (!pending.size) teardown();
        },
        (err) => {
          inflight.delete(key);
          if (options.onError) options.onError(key, err);
          else queueMicrotask(() => { throw err; });
          throw err;
        },
      );
    inflight.set(key, p);
    return p;
  };

  const loadChain = (tags: Set<string>): Promise<void> => {
    let p = OK;
    for (const t of [...tags].reverse()) p = p.then(() => loadTag(t));
    return p;
  };

  const walkAncestors = (tags: Set<string>, start: Node | null): void => {
    for (
      let n = start;
      n;
      n = (n as Element).assignedSlot ?? n.parentNode ?? (n.nodeType === 11 ? (n as ShadowRoot).host : null)
    ) {
      pushTag(tags, n);
    }
  };

  const onEvent = (event: Event): void => {
    if (!listening || replayed.has(event)) return;
    const path = event.composedPath?.() ?? [event.target];
    const tags = new Set<string>();
    let shadow: EventTarget | undefined;
    for (const node of path) {
      if (!shadow && node !== root && (node as Node | null)?.nodeType === 11) shadow = node as EventTarget;
      pushTag(tags, node);
    }
    if (shadow && path[path.length - 1] === shadow) walkAncestors(tags, shadow as Node);
    if (!tags.size) return;
    const target = path[0] ?? event.target;
    const load = loadChain(tags);
    if (shadow) {
      if (bump(shadows, shadow, 1) === 1) shadow.addEventListener('change', onEvent, true);
      const drop = (): void => unwatch(shadow);
      void load.then(drop, drop);
    }
    const clone = target ? cloneEvent(event, target) : null;
    if (clone) {
      if (event.type === 'click') {
        event.preventDefault();
        event.stopImmediatePropagation();
        const replay = (): void => { if (!disposed) target!.dispatchEvent(clone); };
        void load.then(replay, replay);
      } else {
        let item: Edit | undefined;
        for (const x of edits) if (x[0] === target && x[1].type === event.type) item = x;
        if (!item) edits.add(item = [target!, clone, 0, 0]);
        item[1] = clone;
        item[2]++;
        const end = (): void => {
          if (!--item[2]) {
            edits.delete(item);
            if (item[3]) target!.dispatchEvent(item[1]);
          }
        };
        void load.then(() => { if (!disposed) item[3] = 1; end(); }, end);
      }
      return;
    }
    void load.catch(noop);
  };

  for (const type of events) root.addEventListener(type, onEvent, true);

  if (visible.size && g.IntersectionObserver && (root as Partial<Document>).querySelectorAll) {
    const stack: ParentNode[] = [root];
    while (stack.length) {
      for (const el of stack.pop()!.querySelectorAll('*')) {
        if (visible.has(el.localName)) {
          (io ??= new g.IntersectionObserver(
            (entries) => {
              for (const e of entries) {
                if (e.isIntersecting) {
                  io?.unobserve(e.target);
                  const tags = new Set<string>();
                  walkAncestors(tags, e.target);
                  if (tags.size) void loadChain(tags).catch(noop);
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

  if (hasIdle) {
    const run = (): void => {
      idleId = undefined;
      for (const [tag, { on }] of pending) if (on === 'idle') void loadTag(tag).catch(noop);
    };
    idleId = rIC
      ? rIC(run, { timeout: 5000 })
      : setTimeout(run, 1) as unknown as number;
  }

  return {
    dispose() {
      disposed = true;
      teardown();
      for (const tag of reserved) release(tag);
    },
    wake: (tag) => loadTag(tag.toLowerCase()),
  };
}

type EventView = Window & {
  MouseEvent?: typeof MouseEvent;
  PointerEvent?: typeof PointerEvent;
  InputEvent?: typeof InputEvent;
};

function cloneEvent(event: Event, target: EventTarget): Event | null {
  const type = event.type;
  const view = (target as { ownerDocument?: Document | null }).ownerDocument?.defaultView as
    | EventView
    | null
    | undefined;
  let Ctor: (new (type: string, init?: EventInit) => Event) | undefined;
  if (type === 'click') {
    const MC = view?.MouseEvent ?? g.MouseEvent;
    if (
      !MC || !(event instanceof MC) || !event.cancelable || event.defaultPrevented ||
      event.button || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey
    ) {
      return null;
    }
    const PC = view?.PointerEvent ?? g.PointerEvent;
    Ctor = PC && event instanceof PC ? PC : MC;
  } else if (type === 'input' || type === 'change') {
    const IE = view?.InputEvent ?? g.InputEvent;
    Ctor = IE && event instanceof IE ? IE : Event;
  } else {
    return null;
  }
  const clone = new Ctor(type, event);
  replayed.add(clone);
  return clone;
}
