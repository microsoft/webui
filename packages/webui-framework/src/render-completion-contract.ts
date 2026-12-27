// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Dependency-free contract for optional render-completion observation.
 *
 * Keeps `template-element.ts`, `decorators.ts`, and `element.ts` decoupled from
 * `render-completion.ts` (~6 KB raw) so apps that do not use `$whenRendered()`
 * drop `render-completion.ts` automatically in every bundler without requiring
 * compile-time defines.
 */

import { finishRender, type RENDER_PENDING } from './render-scheduler.js';

declare const __WEBUI_DEV__: boolean;

export interface WorkElement extends Element {
  [RENDER_PENDING]?: number;
}

export interface RenderTask {
  readonly element: Element;
}

/**
 * Internal render-completion observer surface read dynamically by `TemplateElement`.
 * Single-letter member names keep the opt-in boundary compact in minified bundles:
 * - `g`: `delivering` — whether guarded post-render callbacks are queued for microtask delivery.
 * - `n`: `enter` — enter an executing render/mount/callback frame (`previousActive = n(el, queued)`).
 * - `l`: `leave` — leave an executing frame and restore previous active observers (`l(el, previous)`).
 * - `x`: `fail` — report a render, mount, callback, or stylesheet failure for `el`.
 * - `c`: `disconnect` — handle disconnection or connected DOM move (`disconnectedCallback` / `connectedMoveCallback`).
 * - `m`: `remove` — begin expected structural DOM removal over `[start, end)` (`previous = m(start, end)`).
 * - `u`: `restoreRemoval` — end expected structural DOM removal (`u(previous)`).
 */
export interface RenderObserverLike {
  /** Whether guarded callbacks are pending microtask delivery (`delivering`). */
  readonly g: boolean;
  /** Enter executing render/mount work (`enter`). */
  n(element: WorkElement, queued?: boolean): unknown;
  /** Leave executing render/mount work (`leave`). */
  l(element: WorkElement, previous: unknown): void;
  /** Report a render, mount, callback, or stylesheet failure (`fail`). */
  x(element: Element, error: unknown): void;
  /** Handle disconnect or connected DOM move (`disconnect`). */
  c(element: Element): void;
  /** Mark expected structural removal range (`remove`). */
  m(start: Node, end?: Node | null): unknown;
  /** Restore prior structural removal range (`restoreRemoval`). */
  u(previous: unknown): void;
}

export interface RenderTaskOps {
  readonly q: (task: RenderTask) => void;
  readonly n: (task: RenderTask) => unknown;
  readonly l: (previous: unknown) => void;
  readonly f: (task: RenderTask, error?: { readonly value: unknown }) => void;
  readonly c: (task: RenderTask) => void;
  readonly a: (task: RenderTask, element: WorkElement) => boolean;
  readonly s: (element: Element, root: Node) => boolean;
}

export type RenderCompletionOps = readonly [
  queue: (element: WorkElement, kind: number, immediate?: boolean) => boolean,
  finish: (element: WorkElement, kind: number) => void,
  invoke: (
    element: Element,
    callback: (oldValue: unknown, newValue: unknown) => void,
    oldValue?: unknown,
    newValue?: unknown,
  ) => void,
  block: (element: Element, reason: string) => void,
  unblock: (element: Element) => void,
  destroy: (element: WorkElement) => void,
  whenRendered: <T>(
    element: Element,
    unavailable?: string,
    callback?: () => T,
  ) => Promise<Awaited<T> | undefined | void>,
  wrapObserver?: (work: RenderObserverLike | undefined) => RenderObserverLike | undefined,
  tasks?: RenderTaskOps,
];

export const UPDATE_WORK = 1;
export const MOUNT_WORK = 2;
export const STYLE_WORK = 4;

export let observingRender = false;
export let renderWork: RenderObserverLike | undefined;
let ops: RenderCompletionOps | undefined;

export function installRenderCompletionOps(next: RenderCompletionOps): void {
  ops ??= next;
}

export function wrapRenderCompletionOps(
  wrap: (base: RenderCompletionOps) => RenderCompletionOps,
): void {
  if (ops) ops = wrap(ops);
  renderWork = ops?.[7]?.(renderWork) ?? renderWork;
}

export function setRenderCompletionState(
  observing: boolean,
  work: RenderObserverLike | undefined,
): void {
  observingRender = observing;
  renderWork = ops?.[7]?.(work) ?? work;
}

export function queueRenderWork(element: WorkElement, kind: number, immediate?: boolean): boolean {
  return !!ops?.[0](element, kind, immediate);
}

export function finishRenderWork(element: WorkElement, kind: number): void {
  ops?.[1](element, kind);
}

export function invokeRenderCallback(
  element: Element,
  callback: (oldValue: unknown, newValue: unknown) => void,
  oldValue?: unknown,
  newValue?: unknown,
): void {
  if (ops) ops[2](element, callback, oldValue, newValue);
  else callback.call(element, oldValue, newValue);
}

export function blockRenderWork(element: Element, reason: string): void {
  ops?.[3](element, reason);
}

export function unblockRenderWork(element: Element): void {
  ops?.[4](element);
}

export function destroyRenderWork(element: WorkElement): void {
  if (ops) ops[5](element);
  else finishRender(element);
}

export function queueRenderTask(task: RenderTask): void {
  ops?.[8]?.q(task);
}

export function enterRenderTask(task: RenderTask): unknown {
  return ops?.[8]?.n(task);
}

export function leaveRenderTask(previous: unknown): void {
  ops?.[8]?.l(previous);
}

export function finishRenderTask(task: RenderTask, error?: { readonly value: unknown }): void {
  ops?.[8]?.f(task, error);
}

export function cancelRenderTask(task: RenderTask): void {
  ops?.[8]?.c(task);
}

export function associateRenderTask(task: RenderTask, element: WorkElement): boolean {
  return !!ops?.[8]?.a(task, element);
}

export function isElementInRenderScope(element: Element, root: Node): boolean {
  return !!ops?.[8]?.s(element, root);
}

export function requestWhenRendered<T>(
  element: Element,
  unavailable?: string,
  callback?: () => T,
): Promise<Awaited<T> | undefined | void> {
  return ops
    ? ops[6](element, unavailable, callback)
    : Promise.reject(new Error(
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? '[WebUI] $whenRendered() requires renderCompletion — pass { renderCompletion } to startRuntime({ renderCompletion }) from "@microsoft/webui-framework/render-completion.js".'
        : '[WebUI] Missing.',
    ));
}
