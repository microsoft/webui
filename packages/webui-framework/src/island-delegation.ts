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

const WAKE = ['pointerdown', 'focusin', 'keydown'] as const;
const replayed = new WeakSet<Event>();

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
  const root: Document | Element | undefined =
    options.root ?? (typeof document < 'u' ? document : undefined);
  const pending = new Map<string, IslandSpec>();
  const inflight = new Map<string, Promise<void>>();
  const reserved = new Set<string>();
  const ce = typeof customElements < 'u' ? customElements : undefined;

  for (const [raw, entry] of Object.entries(islands)) {
    const tag = raw.toLowerCase();
    if (!ce?.get(tag)) pending.set(tag, typeof entry === 'function' ? { load: entry } : entry);
  }
  if (!root || !pending.size) return { dispose() {}, wake: () => Promise.resolve() };

  // Reserve pending tags on `window.__webui.templateHostExclusions` so earlier
  // island wakes keep SSR bootstrap state and do not overwrite later islands.
  const win = typeof window < 'u'
    ? (window as unknown as { __webui?: { templateHostExclusions?: Set<string> } })
    : undefined;
  let ownsExcl = false;
  if (win) {
    const bag = (win.__webui ??= {});
    if (!bag.templateHostExclusions) {
      bag.templateHostExclusions = new Set();
      ownsExcl = true;
    }
    for (const tag of pending.keys()) {
      bag.templateHostExclusions.add(tag);
      reserved.add(tag);
    }
  }

  let disposed = false;
  let listening = true;
  let io: IntersectionObserver | undefined;
  let idleId: number | undefined;
  let idleTimer = false;
  const events: readonly string[] = options.events?.length ? [...WAKE, ...options.events] : WAKE;

  const release = (tag: string): void => {
    if (!reserved.delete(tag)) return;
    const excl = win?.__webui?.templateHostExclusions;
    excl?.delete(tag);
    if (ownsExcl && excl && !excl.size) delete win!.__webui!.templateHostExclusions;
  };

  const teardown = (): void => {
    if (listening) {
      listening = false;
      for (const type of events) root.removeEventListener(type, onWake, true);
      root.removeEventListener('click', onClick, true);
    }
    io?.disconnect();
    io = undefined;
    if (idleId !== undefined) {
      if (idleTimer) clearTimeout(idleId);
      else if (typeof cancelIdleCallback === 'function') cancelIdleCallback(idleId);
      idleId = undefined;
    }
  };

  const loadTag = (tag: string): Promise<void> => {
    const key = tag.toLowerCase();
    const hit = inflight.get(key);
    if (hit) return hit;
    const spec = pending.get(key);
    if (!spec) return Promise.resolve();
    const p = Promise.resolve()
      .then(spec.load)
      .then(() => (ce && !ce.get(key) ? ce.whenDefined(key).then(() => {}) : undefined))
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

  const match = (event: Event): [string, EventTarget | null] | undefined => {
    const path = event.composedPath ? event.composedPath() : [event.target];
    for (let i = 0; i < path.length; i++) {
      const tag = (path[i] as Element | null)?.localName;
      if (tag && pending.has(tag)) return [tag, path[0] ?? event.target];
    }
    return undefined;
  };

  const onWake = (event: Event): void => {
    const hit = listening ? match(event) : undefined;
    if (hit) void loadTag(hit[0]).catch(() => {});
  };

  const onClick = (event: Event): void => {
    if (!listening || replayed.has(event)) return;
    const hit = match(event);
    if (!hit) return;
    const [tag, target] = hit;
    const clone = target ? cloneClick(event, target) : null;
    if (!target || !clone) {
      void loadTag(tag).catch(() => {});
      return;
    }
    event.preventDefault();
    event.stopImmediatePropagation();
    const replay = (): void => { if (!disposed) target.dispatchEvent(clone); };
    void loadTag(tag).then(replay, replay);
  };

  for (const type of events) root.addEventListener(type, onWake, true);
  root.addEventListener('click', onClick, true);

  const visible: string[] = [];
  const idle: string[] = [];
  for (const [tag, spec] of pending) {
    if (spec.on === 'visible') visible.push(tag);
    else if (spec.on === 'idle') idle.push(tag);
  }

  if (visible.length && typeof IntersectionObserver === 'function' && 'querySelectorAll' in root) {
    const nodes = root.querySelectorAll(visible.join(','));
    if (nodes.length) {
      io = new IntersectionObserver(
        (entries) => {
          for (const e of entries) {
            if (!e.isIntersecting) continue;
            io?.unobserve(e.target);
            void loadTag(e.target.localName).catch(() => {});
          }
        },
        { rootMargin: options.rootMargin ?? '200px' },
      );
      for (let i = 0; i < nodes.length; i++) io.observe(nodes[i]);
    }
  }

  if (idle.length) {
    const run = (): void => {
      idleId = undefined;
      for (const tag of idle) void loadTag(tag).catch(() => {});
    };
    if (typeof requestIdleCallback === 'function') idleId = requestIdleCallback(run, { timeout: 5000 });
    else {
      idleTimer = true;
      idleId = setTimeout(run, 1) as unknown as number;
    }
  }

  return {
    dispose() {
      disposed = true;
      teardown();
      for (const tag of [...reserved]) release(tag);
    },
    wake: loadTag,
  };
}

function cloneClick(event: Event, target: EventTarget): MouseEvent | null {
  const view = (target as { ownerDocument?: Document | null }).ownerDocument?.defaultView as
    | (Window & { MouseEvent?: typeof MouseEvent; PointerEvent?: typeof PointerEvent })
    | null
    | undefined;
  const MC = view?.MouseEvent ?? (typeof MouseEvent === 'function' ? MouseEvent : undefined);
  if (
    !MC || !(event instanceof MC) || !event.cancelable || event.defaultPrevented ||
    event.button !== 0 || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey
  ) {
    return null;
  }
  const PC = view?.PointerEvent ?? (typeof PointerEvent === 'function' ? PointerEvent : undefined);
  const clone = PC && event instanceof PC ? new PC('click', event) : new MC('click', event);
  replayed.add(clone);
  return clone;
}
