// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Zero-import leaf contract linking `element.ts`, `element/diff.ts`, and
 * `element/dom.ts` to the opt-in `element/lazy-aot.ts` engine so apps without
 * `<if lazy>` drop all lazy loader, trigger, and retry code to 0 B even without
 * bundler defines, and static ESM import chains stay shallow.
 */

import type { AotBlockSpec, AotHost, AotScope, AotView, ComponentStyles } from './aot-types.js';

export type LazyPriority = 'high' | 'low';

export interface LazyErrorRecord {
  readonly error: unknown;
  readonly transient: boolean;
  readonly url?: string;
}

export interface LazyAotEngine {
  readonly g: (id: string) => AotBlockSpec | undefined;
  readonly a: (host: Element, regionIds?: readonly string[]) => void;
  readonly w: (host: Element) => void;
  readonly p: (ownerTag: string, path?: string) => Promise<void>;
  readonly d: () => boolean;
  readonly r: (styles: ComponentStyles) => void;
  readonly j: (host: AotHost) => void;
  readonly u: (anchor: Comment, rk: boolean, dk: string | undefined, fl: boolean | undefined) => void;
  readonly c: (anchor: Comment, clearSsr?: boolean) => void;
  readonly h: (
    host: AotHost,
    owner: AotView,
    idx: number,
    anchor: Comment,
    endMarker: Comment | null,
    id: string,
    mount: (block: AotBlockSpec, end: Comment | null, rk: boolean, cas: number, dk: string | undefined, fl: boolean | undefined) => void,
  ) => void;
  readonly t: (
    host: AotHost,
    owner: AotView,
    idx: number,
    anchor: Comment,
    id: string,
    rk: boolean,
    cas: number,
    dk: string | undefined,
    fl: boolean | undefined,
    mount: (block: AotBlockSpec, end: Comment | null, rk: boolean, cas: number, dk: string | undefined, fl: boolean | undefined) => void,
  ) => boolean;
}

export let lazyAotEngine: LazyAotEngine | undefined;
export let lazyStylesSink: ((styles: ComponentStyles, deferLinks?: boolean) => void) | undefined;
export let aotUpgradeDeferHook: ((delta: 1 | -1) => void) | undefined;

export function setLazyAotEngine(engine: LazyAotEngine): void {
  lazyAotEngine = engine;
}

export function setLazyStylesSink(sink: (styles: ComponentStyles, deferLinks?: boolean) => void): void {
  lazyStylesSink = sink;
}

export function setAotUpgradeDeferHook(hook: (delta: 1 | -1) => void): void {
  aotUpgradeDeferHook = hook;
}
