// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Zero-import leaf contract linking `element/dom.ts` and `element/lazy-aot.ts`
 * to the opt-in i18n runtime (`i18n-core.ts` / `element/i18n-aot.ts`) so apps
 * without localization drop all i18n loader, validator, and formatter code to 0 B.
 */

import type { AotHtmlBox } from './aot-types.js';

export type I18nBoxInitHook = (
  box: AotHtmlBox,
  fragment: DocumentFragment,
  init: (fragment: DocumentFragment) => void,
) => void;

export type I18nBoxEvictHook = (box: AotHtmlBox) => void;

export interface I18nLazyBridge {
  /** Return `true` iff every scope ID in `ids` is currently admitted in memory. */
  readonly r: (ids: readonly string[]) => boolean;
  /** Coalesced re-prepare for scope IDs (e.g. reopening a lazy region after `collectI18n`). */
  readonly p: (ids: readonly string[]) => Promise<void>;
}

export let i18nBoxInitHook: I18nBoxInitHook | undefined;
export let i18nBoxEvictHook: I18nBoxEvictHook | undefined;
export let i18nLazyBridge: I18nLazyBridge | undefined;

export function setI18nBoxHooks(
  init: I18nBoxInitHook | undefined,
  evict: I18nBoxEvictHook | undefined,
): void {
  i18nBoxInitHook = init;
  i18nBoxEvictHook = evict;
}

export function setI18nLazyBridge(bridge: I18nLazyBridge | undefined): void {
  i18nLazyBridge = bridge;
}
