// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import type { HydrationBridge, HydrationEvent } from './hydration-completion-contract.js';

const HYDRATION_INTERACTION_FAILED: HydrationEvent = 2;

export {
  installIslandDelegation,
  isIslandReplay,
  type IslandDelegationHandle,
  type IslandDelegationOptions,
  type IslandLoader,
  type IslandMap,
  type IslandSpec,
} from './island-delegation.js';

/** Configuration for loading full component hydration on first interaction. */
export interface InteractionHydrationOptions {
  /**
   * Import, register, and hydrate the component graph.
   *
   * The promise must not resolve until component event listeners are ready.
   */
  load: () => Promise<unknown>;
  /** Surface a component-graph load failure to the application. */
  onError?: (error: unknown) => void;
  /** Root whose interactions wake hydration. Omit for one compiler-marked root. */
  root?: Element;
}

const INTERACTION_ROOT_SELECTOR = '[data-webui-interaction]';
const WAKE_EVENTS = [
  'pointerdown',
  'focusin',
  'keydown',
] as const;
const EDIT_EVENTS = [
  'input',
  'change',
] as const;
interface InstalledBoundary {
  readonly dispose: () => void;
  readonly wake: () => Promise<void>;
}

interface DisposalSlot {
  callback?: () => void;
}

const installedBoundaries = new WeakMap<Element, InstalledBoundary>();
const failedBoundaries = new WeakMap<Element, { readonly e: unknown }>();
let compilerRoot: WeakRef<Element> | undefined;

interface ReplayTrail {
  readonly boundary: Element;
  readonly previous?: ReplayTrail;
}

const interactionReplays = new WeakMap<Event, ReplayTrail>();

interface PendingInteractionEdit {
  readonly target: EventTarget;
  readonly type: string;
  event: Event;
  trail: ReplayTrail;
  pending: number;
  ok: boolean;
}

const pendingInteractionEdits: PendingInteractionEdit[] = [];
let drainingInteractionEdits = false;

function drainInteractionEdits(): void {
  drainingInteractionEdits = false;
  try {
    for (let i = 0; i < pendingInteractionEdits.length; ) {
      const item = pendingInteractionEdits[i];
      if (item.pending > 0) {
        i++;
        continue;
      }
      pendingInteractionEdits.splice(i, 1);
      if (item.ok) {
        interactionReplays.set(item.event, item.trail);
        item.target.dispatchEvent(item.event);
      }
    }
  } finally {
    if (!drainingInteractionEdits && pendingInteractionEdits.some((x) => x.pending === 0)) {
      drainingInteractionEdits = true;
      queueMicrotask(drainInteractionEdits);
    }
  }
}

function cloneEditEvent(event: Event, target: EventTarget): Event {
  const type = event.type;
  const ownerDocument = 'ownerDocument' in target
    ? (target as EventTarget & { readonly ownerDocument?: Document | null }).ownerDocument
    : undefined;
  const view = ownerDocument?.defaultView as (Window & { readonly InputEvent?: typeof InputEvent }) | null | undefined;
  const InputEventConstructor = view?.InputEvent
    ?? (typeof InputEvent === 'function' ? InputEvent : undefined);
  return InputEventConstructor && event instanceof InputEventConstructor
    ? new InputEventConstructor(type, event)
    : new Event(type, event);
}

/** Return whether an event was replayed by an interaction hydration boundary. */
export function isInteractionReplay(event: Event): boolean {
  return interactionReplays.has(event);
}

function publishBridge(): HydrationBridge | undefined {
  if (typeof window > 'u') return;
  const w = (window.__webui ??= {}) as HydrationBridge;
  w._ib = installedBoundaries;
  w._if = failedBoundaries;
  return w;
}

/**
 * Install a small interaction boundary that loads the full component graph on
 * demand. An unmodified primary click is replayed after `load()` resolves.
 *
 * @returns A function that removes the boundary without loading components.
 */
export function installInteractionHydration(
  options: InteractionHydrationOptions,
): () => void {
  const root = options.root ?? compilerMarkedRoot();
  const existing = installedBoundaries.get(root);
  if (existing) return existing.dispose;
  failedBoundaries.delete(root);
  publishBridge();

  let loading: Promise<void> | undefined;
  let listening = true;
  let disposed = false;
  let shadowChangeRoots: Set<EventTarget> | undefined;
  let ownedEdits: Set<PendingInteractionEdit> | undefined;
  const disposal: DisposalSlot = {};
  const dispose = createDisposer(disposal);

  const watchShadowRoot = (candidate: EventTarget | null | undefined): void => {
    if (
      !listening ||
      !candidate ||
      candidate === root ||
      (candidate as Node).nodeType !== 11 ||
      shadowChangeRoots?.has(candidate)
    ) return;
    (shadowChangeRoots ??= new Set()).add(candidate);
    candidate.addEventListener('change', replayEdit, true);
  };

  const watchEventShadow = (event: Event): void => {
    const path = event.composedPath ? event.composedPath() : [];
    for (let i = 0; i < path.length; i++) {
      const node = path[i];
      if (node === root) break;
      if ((node as Node | null)?.nodeType === 11) {
        watchShadowRoot(node);
        break;
      }
    }
  };

  const bag = typeof window < 'u'
    ? (window.__webui ??= {}) as { _sl?: number; _rb?: () => void; _ic?: number }
    : undefined;
  let leaseHeld = false;
  let leaseTimer: ReturnType<typeof setTimeout> | undefined;
  const releaseLease = (): void => {
    if (!leaseHeld) return;
    leaseHeld = false;
    if (leaseTimer !== undefined) {
      clearTimeout(leaseTimer);
      leaseTimer = undefined;
    }
    if (bag && bag._sl && !--bag._sl) {
      delete bag._sl;
      bag._rb?.();
    }
  };
  if (bag) {
    leaseHeld = true;
    bag._sl = (bag._sl ?? 0) + 1;
    bag._ic = (bag._ic ?? 0) + 1;
    leaseTimer = setTimeout(releaseLease, 15_000);
    (leaseTimer as { unref?: () => void }).unref?.();
  }

  const remove = (): void => {
    if (!listening) return;
    listening = false;
    for (let i = 0; i < WAKE_EVENTS.length; i++) {
      root.removeEventListener(WAKE_EVENTS[i], wake, true);
    }
    for (let i = 0; i < EDIT_EVENTS.length; i++) {
      root.removeEventListener(EDIT_EVENTS[i], replayEdit, true);
    }
    if (shadowChangeRoots) {
      for (const sr of shadowChangeRoots) sr.removeEventListener('change', replayEdit, true);
      shadowChangeRoots = undefined;
    }

    root.removeEventListener('click', replay, true);
    installedBoundaries.delete(root);
    disposal.callback = undefined;
    if (bag && bag._ic && !--bag._ic) delete bag._ic;
    releaseLease();
  };

  const finishEdit = (item: PendingInteractionEdit, ok: boolean): void => {
    if (!ownedEdits?.delete(item)) return;
    if (ok) item.ok = true;
    if (--item.pending === 0) {
      if (!item.ok) {
        const deadIdx = pendingInteractionEdits.indexOf(item);
        if (deadIdx >= 0) pendingInteractionEdits.splice(deadIdx, 1);
      } else if (!drainingInteractionEdits) {
        drainingInteractionEdits = true;
        queueMicrotask(drainInteractionEdits);
      }
    }
  };

  disposal.callback = () => {
    disposed = true;
    remove();
    if (ownedEdits) {
      for (const item of ownedEdits) finishEdit(item, false);
      ownedEdits = undefined;
    }
  };

  const ensureLoaded = (): Promise<void> => {
    loading ??= Promise.resolve().then(options.load).then(
      () => {
        remove();
      },
      (error) => {
        remove();
        if (!disposed) {
          failedBoundaries.set(root, { e: error });
          publishBridge()?._hc?.(root, HYDRATION_INTERACTION_FAILED, error);
        }
        reportFailure(error, options.onError);
        throw error;
      },
    );
    return loading;
  };

  const wake = (event: Event): void => {
    watchEventShadow(event);
    void ensureLoaded().catch(() => {});
  };

  const replayEdit = (event: Event): void => {
    if (!listening || hasTraversed(event, root)) return;
    watchEventShadow(event);
    const target = event.composedPath()[0] ?? event.target;
    const type = event.type;
    if (target) {
      const replayEvent = cloneEditEvent(event, target);
      const idx = pendingInteractionEdits.findIndex(
        (x) => x.target === target && x.type === type,
      );
      let item: PendingInteractionEdit;
      if (idx >= 0) {
        item = pendingInteractionEdits.splice(idx, 1)[0];
        item.event = replayEvent;
        if (!trailContains(item.trail, root)) {
          item.trail = { boundary: root, previous: item.trail };
        }
      } else {
        item = {
          target,
          type,
          event: replayEvent,
          trail: { boundary: root, previous: interactionReplays.get(event) },
          pending: 0,
          ok: false,
        };
      }
      pendingInteractionEdits.push(item);
      if (ownedEdits?.has(item)) return;
      item.pending++;
      (ownedEdits ??= new Set()).add(item);
      void ensureLoaded().then(
        () => finishEdit(item, true),
        () => finishEdit(item, false),
      );
      return;
    }
    void ensureLoaded().catch(() => {});
  };

  const replay = (event: Event): void => {
    if (!listening || hasTraversed(event, root)) return;
    watchEventShadow(event);
    const target = event.composedPath()[0] ?? event.target;
    const replayEvent = target ? cloneClick(event, target, root) : null;
    if (!replayEvent) {
      void ensureLoaded().catch(() => {});
      return;
    }
    event.preventDefault();
    event.stopImmediatePropagation();
    const dispatchReplay = (): void => {
      if (!disposed) target.dispatchEvent(replayEvent);
    };
    void ensureLoaded().then(dispatchReplay, dispatchReplay);
  };

  installedBoundaries.set(root, { dispose, wake: ensureLoaded });
  for (let i = 0; i < WAKE_EVENTS.length; i++) {
    root.addEventListener(WAKE_EVENTS[i], wake, true);
  }
  for (let i = 0; i < EDIT_EVENTS.length; i++) {
    root.addEventListener(EDIT_EVENTS[i], replayEdit, true);
  }
  watchShadowRoot(root.shadowRoot);
  root.addEventListener('click', replay, true);
  return dispose;
}

function createDisposer(slot: DisposalSlot): () => void {
  return () => slot.callback?.();
}

/** Begin loading one installed interaction boundary before another wake event. */
export function wakeInteractionHydration(root?: Element): Promise<void> {
  const target = root ?? compilerMarkedRoot();
  const boundary = installedBoundaries.get(target);
  if (!boundary) {
    throw new Error('[WebUI] interaction hydration boundary is not installed.');
  }
  return boundary.wake();
}

function compilerMarkedRoot(): Element {
  const cached = compilerRoot?.deref();
  if (cached && cached.isConnected !== false) return cached;
  const roots = compilerMarkedRoots();
  if (roots.length !== 1) {
    throw new Error(
      `[WebUI] interaction hydration requires exactly one compiler-marked root; found ${roots.length}.`,
    );
  }
  const root = roots[0];
  root.removeAttribute('data-webui-interaction');
  compilerRoot = new WeakRef(root);
  return root;
}

function compilerMarkedRoots(): Element[] {
  const matches: Element[] = [];
  const scopes: ParentNode[] = [document];
  for (let scopeIndex = 0; scopeIndex < scopes.length; scopeIndex++) {
    const scope = scopes[scopeIndex];
    const marked = scope.querySelectorAll(INTERACTION_ROOT_SELECTOR);
    for (let i = 0; i < marked.length; i++) matches.push(marked[i]);
    const elements = scope.querySelectorAll('*');
    for (let i = 0; i < elements.length; i++) {
      const shadowRoot = elements[i].shadowRoot;
      if (shadowRoot) scopes.push(shadowRoot);
    }
  }
  return matches;
}

function cloneClick(
  event: Event,
  target: EventTarget,
  boundary: Element,
): MouseEvent | null {
  type EventConstructorWindow = Window & {
    readonly MouseEvent: typeof MouseEvent;
    readonly PointerEvent?: typeof PointerEvent;
  };
  const ownerDocument = 'ownerDocument' in target
    ? (target as EventTarget & { readonly ownerDocument?: Document | null })
        .ownerDocument
    : undefined;
  const view = (
    ownerDocument?.defaultView
  ) as EventConstructorWindow | null;
  const MouseEventConstructor = view?.MouseEvent
    ?? (typeof MouseEvent === 'function' ? MouseEvent : undefined);
  if (
    !MouseEventConstructor
    || !(event instanceof MouseEventConstructor)
    || !event.cancelable
    || event.defaultPrevented
    || event.button !== 0
    || event.altKey
    || event.ctrlKey
    || event.metaKey
    || event.shiftKey
  ) {
    return null;
  }

  const PointerEventConstructor = view?.PointerEvent
    ?? (typeof PointerEvent === 'function' ? PointerEvent : undefined);
  const replayEvent = PointerEventConstructor
      && event instanceof PointerEventConstructor
    ? new PointerEventConstructor('click', event)
    : new MouseEventConstructor('click', event);
  interactionReplays.set(replayEvent, {
    boundary,
    previous: interactionReplays.get(event),
  });
  return replayEvent;
}

function trailContains(trail: ReplayTrail | undefined, boundary: Element): boolean {
  while (trail) {
    if (trail.boundary === boundary) return true;
    trail = trail.previous;
  }
  return false;
}

function hasTraversed(event: Event, boundary: Element): boolean {
  return trailContains(interactionReplays.get(event), boundary);
}

function reportFailure(
  error: unknown,
  onError: ((error: unknown) => void) | undefined,
): void {
  if (onError) {
    try {
      onError(error);
    } catch (onErrorFailure) {
      console.error(
        '[WebUI] interaction hydration error handler failed:',
        onErrorFailure,
      );
    }
    return;
  }
  console.error(
    `[WebUI] interaction hydration failed: ${
      error instanceof Error ? error.message : String(error)
    }`,
  );
}
