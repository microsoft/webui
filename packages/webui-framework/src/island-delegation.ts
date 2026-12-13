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
const replayed = new WeakSet<Event>();
// Maps an exclusions Set to ref-counts per tag; key '' === 1 marks a delegator-created Set.
const exclCounts = new WeakMap<Set<string>, Map<string, number>>();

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
};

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
  if (!root || !pending.size) return { dispose() {}, wake: () => OK };

  // Ref-count exclusions so overlapping delegators or external owners (e.g. router) stay intact.
  const win = g.window;
  let excl: Set<string> | undefined;
  let counts: Map<string, number> | undefined;
  if (win) {
    const bag = (win.__webui ??= {});
    const created = !bag.templateHostExclusions;
    excl = created ? (bag.templateHostExclusions = new Set()) : bag.templateHostExclusions!;
    counts = exclCounts.get(excl) ?? (exclCounts.set(excl, counts = new Map()), counts);
    if (created) counts.set('', 1);
    for (const [tag] of pending) {
      const n = counts.get(tag) ?? 0;
      if (!n && excl.has(tag)) continue;
      excl.add(tag);
      counts.set(tag, n + 1);
      reserved.add(tag);
    }
  }

  let disposed = false;
  let listening = true;
  let io: IntersectionObserver | undefined;
  let idleId: number | undefined;
  const edits = new Map<EventTarget, number>();
  const shadows = new Map<EventTarget, number>();
  const events: readonly string[] = options.events?.length ? [...WAKE, ...options.events] : WAKE;

  const pushTag = (tags: Set<string>, node: unknown): void => {
    const tag = (node as Element | null)?.localName;
    if (tag && pending.has(tag)) tags.add(tag);
  };

  const unwatch = (s: EventTarget, n = (shadows.get(s) ?? 1) - 1): void => {
    if (n > 0) shadows.set(s, n);
    else if (shadows.delete(s)) s.removeEventListener('change', onEvent, true);
  };

  const release = (tag: string): void => {
    if (!reserved.delete(tag) || !excl || !counts) return;
    const next = (counts.get(tag) ?? 1) - 1;
    if (next > 0) {
      counts.set(tag, next);
      return;
    }
    counts.delete(tag);
    excl.delete(tag);
    const bag = win?.__webui;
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
    for (const [s] of shadows) unwatch(s, 0);
    io?.disconnect();
    io = undefined;
    if (idleId !== undefined) {
      (g.requestIdleCallback ? g.cancelIdleCallback : clearTimeout)?.(idleId);
      idleId = undefined;
    }
  };

  const loadTag = (tag: string): Promise<void> => {
    const key = tag.toLowerCase();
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

  const loadChain = (tags: Set<string>): Promise<void> =>
    [...tags].reverse().reduce((p, t) => p.then(() => loadTag(t)), OK);

  const walkAncestors = (tags: Set<string>, start: Node | null): void => {
    for (
      let n = start;
      n;
      n = (n as Element).assignedSlot ?? n.parentNode ?? (n.nodeType === 11 ? (n as ShadowRoot).host ?? null : null)
    ) {
      pushTag(tags, n);
    }
  };

  const onEvent = (event: Event): void => {
    if (!listening || replayed.has(event)) return;
    const path = event.composedPath ? event.composedPath() : [event.target];
    const tags = new Set<string>();
    let shadow: EventTarget | undefined;
    let last: unknown;
    for (const node of path) {
      last = node;
      if (!shadow && node !== root && (node as Node | null)?.nodeType === 11) shadow = node as EventTarget;
      pushTag(tags, node);
    }
    if (shadow && last === shadow) walkAncestors(tags, (shadow as ShadowRoot).host ?? null);
    if (!tags.size) return;
    const target = path[0] ?? event.target;
    const load = loadChain(tags);
    if (shadow) {
      const n = shadows.get(shadow) ?? 0;
      if (!n) shadow.addEventListener('change', onEvent, true);
      shadows.set(shadow, n + 1);
      const drop = (): void => unwatch(shadow);
      void load.then(drop, drop);
    }
    const type = event.type;
    if (target) {
      if (type === 'click') {
        const clone = cloneClick(event, target);
        if (clone) {
          event.preventDefault();
          event.stopImmediatePropagation();
          const replay = (): void => { if (!disposed) target.dispatchEvent(clone); };
          void load.then(replay, replay);
          return;
        }
      } else {
        const bit = type === 'input' ? 1 : type === 'change' ? 2 : 0;
        const prev = edits.get(target) ?? 0;
        if (bit && !(prev & bit)) {
          edits.set(target, prev | bit);
          const ev = new Event(type, { bubbles: true, composed: bit < 2 });
          replayed.add(ev);
          const clear = (): void => { edits.delete(target); };
          void load.then(() => { clear(); if (!disposed) target.dispatchEvent(ev); }, clear);
          return;
        }
      }
    }
    void load.catch(() => {});
  };

  for (const type of events) root.addEventListener(type, onEvent, true);

  const visible = new Set<string>();
  const idle: string[] = [];
  for (const [tag, spec] of pending) {
    if (spec.on === 'visible') visible.add(tag);
    else if (spec.on === 'idle') idle.push(tag);
  }

  if (visible.size && g.IntersectionObserver && (root as Partial<Document>).querySelectorAll) {
    const nodes: Element[] = [];
    const stack: ParentNode[] = [root];
    while (stack.length) {
      for (const el of stack.pop()!.querySelectorAll('*')) {
        if (visible.has(el.localName)) nodes.push(el);
        if (el.shadowRoot) stack.push(el.shadowRoot);
      }
    }
    if (nodes.length) {
      io = new g.IntersectionObserver(
        (entries) => {
          for (const e of entries) {
            if (!e.isIntersecting) continue;
            io?.unobserve(e.target);
            const tags = new Set<string>();
            walkAncestors(tags, e.target);
            if (tags.size) void loadChain(tags).catch(() => {});
          }
        },
        { rootMargin: options.rootMargin ?? '200px' },
      );
      for (const node of nodes) io.observe(node);
    }
  }

  if (idle.length) {
    const run = (): void => {
      idleId = undefined;
      for (const tag of idle) void loadTag(tag).catch(() => {});
    };
    idleId = g.requestIdleCallback
      ? g.requestIdleCallback(run, { timeout: 5000 })
      : setTimeout(run, 1) as unknown as number;
  }

  return {
    dispose() {
      disposed = true;
      teardown();
      for (const tag of reserved) release(tag);
    },
    wake: loadTag,
  };
}

function cloneClick(event: Event, target: EventTarget): MouseEvent | null {
  const view = (target as { ownerDocument?: Document | null }).ownerDocument?.defaultView as
    | (Window & { MouseEvent?: typeof MouseEvent; PointerEvent?: typeof PointerEvent })
    | null
    | undefined;
  const MC = view?.MouseEvent ?? g.MouseEvent;
  if (
    !MC || !(event instanceof MC) || !event.cancelable || event.defaultPrevented ||
    event.button !== 0 || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey
  ) {
    return null;
  }
  const PC = view?.PointerEvent ?? g.PointerEvent;
  const clone = PC && event instanceof PC ? new PC('click', event) : new MC('click', event);
  replayed.add(clone);
  return clone;
}
