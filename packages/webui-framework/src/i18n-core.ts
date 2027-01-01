// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Pure, DOM-free localization store, pack admission validator, and message
 * formatter shared by the public `@microsoft/webui-framework/i18n.js` entry
 * and the internal AOT runtime helpers (`element/i18n-aot.ts`).
 *
 * No `window`, `document`, `eval`, regex, recursion, or top-level side effects.
 */

import { fail } from './fail.js';
import {
  i18nBoxEvictHook,
  setI18nLazyBridge,
  type I18nLazyBridge,
} from './element/i18n-contract.js';
import type { AotHtmlBox } from './element/aot-types.js';

/** Maximum number of positional/named message arguments supported per message. */
export const MAX_MESSAGE_ARGS = 16;
const MAX_MESSAGE_INSERTIONS = 1024;
const MAX_PLURAL_FORMS = 256;

declare const __WEBUI_DEV__: boolean;

function i18nTypeError(message: string): TypeError {
  return new TypeError(`[WebUI] ${message}`);
}

/** Alternating literal string and numeric argument index parts (`odd` length >= 1). */
export type MessageParts = readonly (string | number)[];

/** Plural selector program: `n` is the zero-based selector arg index, `other` is mandatory. */
export interface PluralProgram {
  readonly n: number;
  readonly other: string | MessageParts;
  readonly [key: string]: number | string | MessageParts | undefined;
}

/** One prepared message program inside a {@link LocalePack}. */
export type MessageProgram = string | MessageParts | PluralProgram;

/** Prepared client locale pack for one compiler-assigned scope identity. */
export interface LocalePack {
  readonly id: string;
  readonly locale: string;
  readonly messages: readonly MessageProgram[];
}

/** One-time per-document localization configuration. */
export interface I18nConfig {
  readonly locale: string;
  readonly load: (id: string) => LocalePack | Promise<LocalePack>;
}

type CompiledBranch = string | readonly (string | number)[];
type PluralCategory = 'zero' | 'one' | 'two' | 'few' | 'many' | 'other';

interface CompiledPlural {
  readonly n: number;
  readonly z: CompiledBranch | undefined;
  readonly e: Map<number, CompiledBranch> | undefined;
  readonly h: boolean;
  readonly zero: CompiledBranch | undefined;
  readonly one: CompiledBranch | undefined;
  readonly two: CompiledBranch | undefined;
  readonly few: CompiledBranch | undefined;
  readonly many: CompiledBranch | undefined;
  readonly other: CompiledBranch;
}

type CompiledProgram = CompiledBranch | CompiledPlural;

/** Stable lightweight handle bound to one compiler-assigned i18n scope ID. */
export interface I18nScope {
  readonly id: string;
  /** Currently admitted immutable message table, or `undefined` if unloaded/evicted. */
  m: readonly CompiledProgram[] | undefined;
  /** Cached localized fast-leaf prototypes (`_il`), released on `collectI18n`. */
  l: Map<AotHtmlBox, Element> | undefined;
  /** Template boxes initialized via `box.i` that read this scope, evicted on `collectI18n`. */
  b: Set<AotHtmlBox> | undefined;
}

interface InFlightEntry {
  p: Promise<void>;
  evicted: boolean;
}

let config: I18nConfig | undefined;
let pluralRules: Intl.PluralRules | undefined;
const loaded = new Map<string, readonly CompiledProgram[]>();
const inFlight = new Map<string, InFlightEntry>();
const scopes = new Map<string, I18nScope>();
let activeInitBox: AotHtmlBox | undefined;

const lazyBridge: I18nLazyBridge = {
  r(ids: readonly string[]): boolean {
    for (let i = 0; i < ids.length; i++) {
      if (!loaded.has(ids[i])) return false;
    }
    return true;
  },
  p: (ids: readonly string[]) => prepareI18n(ids),
};

function isArgIndex(value: unknown): value is number {
  return Number.isInteger(value) && (value as number) >= 0 && (value as number) < MAX_MESSAGE_ARGS;
}

/** Deterministic parser for exact plural keys `=N` (`0..MAX_SAFE_INTEGER`, no leading zeros). */
function parseExactKey(key: string): number {
  const len = key.length;
  if (len < 2 || key.charCodeAt(0) !== 61) return -1;
  if (len > 2 && key.charCodeAt(1) === 48) return -1;
  let value = 0;
  for (let i = 1; i < len; i++) {
    const digit = key.charCodeAt(i) - 48;
    if (digit < 0 || digit > 9) return -1;
    value = value * 10 + digit;
    if (value > Number.MAX_SAFE_INTEGER) return -1;
  }
  return value;
}

function validateParts(raw: unknown[], scopeId: string, slot: number): readonly (string | number)[] {
  const len = raw.length;
  if ((len & 1) === 0 || len > 2 * MAX_MESSAGE_INSERTIONS + 1) {
    fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Invalid i18n parts program at slot ${slot} in scope "${scopeId}": expected an odd-length array with at most ${MAX_MESSAGE_INSERTIONS} insertions.` : `i18n:pack:${scopeId}`);
  }
  const copy = new Array<string | number>(len);
  for (let i = 0; i < len; i++) {
    const part = raw[i];
    if ((i & 1) === 0) {
      if (typeof part !== 'string') {
        fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Invalid i18n literal part at slot ${slot}[${i}] in scope "${scopeId}".` : `i18n:pack:${scopeId}`);
      }
    } else if (!isArgIndex(part)) {
      fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Invalid i18n argument index at slot ${slot}[${i}] in scope "${scopeId}".` : `i18n:pack:${scopeId}`);
    }
    copy[i] = part as string | number;
  }
  return copy;
}

function validateBranch(raw: unknown, scopeId: string, slot: number): CompiledBranch {
  if (typeof raw === 'string') return raw;
  if (Array.isArray(raw)) return validateParts(raw, scopeId, slot);
  fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Invalid i18n branch program at slot ${slot} in scope "${scopeId}".` : `i18n:pack:${scopeId}`);
}

function validatePlural(
  raw: Record<string, unknown>,
  scopeId: string,
  slot: number,
): CompiledPlural {
  const n = Object.hasOwn(raw, 'n') ? raw.n : undefined;
  if (!isArgIndex(n)) {
    fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Invalid i18n plural selector "n" at slot ${slot} in scope "${scopeId}".` : `i18n:plural:${scopeId}`);
  }
  const keys = Object.getOwnPropertyNames(raw);
  if (keys.length > MAX_PLURAL_FORMS + 1) {
    fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Too many i18n plural forms at slot ${slot} in scope "${scopeId}": maximum ${MAX_PLURAL_FORMS}.` : `i18n:plural:${scopeId}`);
  }
  let z: CompiledBranch | undefined;
  let e: Map<number, CompiledBranch> | undefined;
  let h = false;
  let zero: CompiledBranch | undefined;
  let one: CompiledBranch | undefined;
  let two: CompiledBranch | undefined;
  let few: CompiledBranch | undefined;
  let many: CompiledBranch | undefined;
  let other: CompiledBranch | undefined;
  for (let i = 0; i < keys.length; i++) {
    const key = keys[i];
    if (key === 'n') continue;
    const branch = validateBranch(raw[key], scopeId, slot);
    if (key === 'other') other = branch;
    else if (key === 'one') { one = branch; h = true; }
    else if (key === 'zero') { zero = branch; h = true; }
    else if (key === 'two') { two = branch; h = true; }
    else if (key === 'few') { few = branch; h = true; }
    else if (key === 'many') { many = branch; h = true; }
    else if (key.charCodeAt(0) === 61) {
      const exactNum = parseExactKey(key);
      if (exactNum < 0) {
        fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Invalid exact plural key "${key}" at slot ${slot} in scope "${scopeId}".` : `i18n:plural:${scopeId}`);
      }
      if (exactNum === 0) z = branch;
      else (e ??= new Map()).set(exactNum, branch);
    } else {
      fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Unsupported plural key "${key}" at slot ${slot} in scope "${scopeId}".` : `i18n:plural:${scopeId}`);
    }
  }
  if (other === undefined) {
    fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Missing mandatory "other" plural branch at slot ${slot} in scope "${scopeId}".` : `i18n:plural:${scopeId}`);
  }
  return { n, z, e, h, zero, one, two, few, many, other };
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function validatePack(
  raw: unknown,
  expectedId: string,
  expectedLocale: string,
): readonly CompiledProgram[] {
  if (!isRecord(raw)) {
    fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Invalid i18n pack for scope "${expectedId}": expected an object.` : `i18n:pack:${expectedId}`);
  }
  if (raw.id !== expectedId) {
    fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
      ? `Incompatible i18n pack id: expected "${expectedId}", got ${typeof raw.id === 'string' ? `"${raw.id}"` : typeof raw.id}.`
      : `i18n:pack:${expectedId}`);
  }
  if (raw.locale !== expectedLocale) {
    fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
      ? `Incompatible i18n pack locale for scope "${expectedId}": expected "${expectedLocale}", got ${typeof raw.locale === 'string' ? `"${raw.locale}"` : typeof raw.locale}.`
      : `i18n:pack:${expectedId}`);
  }
  if (!Array.isArray(raw.messages)) {
    fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Invalid i18n pack for scope "${expectedId}": expected "messages" array.` : `i18n:pack:${expectedId}`);
  }
  const rawMessages = raw.messages;
  const out = new Array<CompiledProgram>(rawMessages.length);
  for (let i = 0; i < rawMessages.length; i++) {
    const prog: unknown = rawMessages[i];
    if (typeof prog === 'string') {
      out[i] = prog;
    } else if (Array.isArray(prog)) {
      out[i] = validateParts(prog, expectedId, i);
    } else if (isRecord(prog)) {
      out[i] = validatePlural(prog, expectedId, i);
      if (!pluralRules) {
        if (!Intl.PluralRules.supportedLocalesOf(expectedLocale).length) {
          fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `No cardinal plural rules for "${expectedLocale}".` : `i18n:plural:${expectedId}`);
        }
        pluralRules = new Intl.PluralRules(expectedLocale);
      }
    } else {
      fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Invalid i18n program at slot ${i} in scope "${expectedId}".` : `i18n:pack:${expectedId}`);
    }
  }
  return out;
}

/**
 * Configure document-wide localization once per document.
 *
 * The document locale and release are immutable; calling `configureI18n` more
 * than once throws an explicit error. Only construct a plural rule object
 * when the first plural program is admitted.
 */
export function configureI18n(options: I18nConfig): void {
  if (config) {
    fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? 'i18n is already configured for this document.' : 'i18n:config');
  }
  if (!isRecord(options)) {
    throw i18nTypeError(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? 'configureI18n() requires an options object.' : 'i18n:config');
  }
  const { locale, load } = options;
  if (typeof locale !== 'string' || locale.trim().length === 0) {
    throw i18nTypeError(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? 'configureI18n() requires a non-empty locale string.' : 'i18n:config');
  }
  if (typeof load !== 'function') {
    throw i18nTypeError(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? 'configureI18n() requires a load(id) function.' : 'i18n:config');
  }
  Intl.getCanonicalLocales(locale);
  config = { locale, load };
  setI18nLazyBridge(lazyBridge);
}

function admit(id: string, raw: unknown, locale: string): void {
  const compiled = validatePack(raw, id, locale);
  loaded.set(id, compiled);
  const handle = scopes.get(id);
  if (handle) handle.m = compiled;
}

function loadScope(id: string, cfg: I18nConfig): InFlightEntry | null {
  try {
    const raw = cfg.load(id);
    if (!isRecord(raw) || typeof raw.then !== 'function') {
      admit(id, raw, cfg.locale);
      return null;
    }
    const entry: InFlightEntry = { p: undefined!, evicted: false };
    entry.p = Promise.resolve(raw).then(
      (resolved) => {
        if (inFlight.get(id) === entry) inFlight.delete(id);
        if (config !== cfg || entry.evicted) {
          fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Preparation of i18n scope "${id}" was cancelled by collection.` : `i18n:cancelled:${id}`);
        }
        admit(id, resolved, cfg.locale);
      },
      (err) => {
        if (inFlight.get(id) === entry) inFlight.delete(id);
        throw err;
      },
    );
    inFlight.set(id, entry);
    return entry;
  } catch (err) {
    return { p: Promise.reject(err), evicted: false };
  }
}

/**
 * Ensure all requested i18n scope IDs are loaded and admitted.
 *
 * Concurrent calls for the same scope ID coalesce onto one `load(id)` call.
 * Failed loads are not cached, so subsequent calls retry cleanly. Repeated
 * calls do not maintain pin counts.
 */
export function prepareI18n(ids: readonly string[]): Promise<void> {
  if (!Array.isArray(ids)) {
    return Promise.reject(i18nTypeError(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? 'prepareI18n() requires an array of scope IDs.' : 'i18n:config'));
  }
  const len = ids.length;
  if (len === 0) return Promise.resolve();
  const cfg = config;
  if (!cfg) {
    return Promise.reject(new Error(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? '[WebUI] i18n is not configured. Call configureI18n() before prepareI18n().' : '[WebUI] i18n:config'));
  }
  // Reject a malformed batch before any loader can start an unobserved promise.
  for (let i = 0; i < len; i++) {
    if (typeof ids[i] !== 'string' || ids[i].length === 0) {
      return Promise.reject(i18nTypeError(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? 'prepareI18n() scope IDs must be non-empty strings.' : 'i18n:config'));
    }
  }
  let single: Promise<void> | undefined;
  let list: Promise<void>[] | undefined;
  for (let i = 0; i < len; i++) {
    const id = ids[i];
    if (loaded.has(id)) continue;
    let entry: InFlightEntry | null | undefined = inFlight.get(id);
    if (entry) {
      entry.evicted = false;
    } else {
      entry = loadScope(id, cfg);
      if (!entry) continue;
    }
    if (!single) {
      single = entry.p;
    } else if (entry.p !== single) {
      if (!list) list = [single, entry.p];
      else list.push(entry.p);
    }
  }
  if (!single) return Promise.resolve();
  if (len === 1) return single;
  // A sibling that was already ready can be collected while the rest load.
  return (list ? Promise.all(list) : single).then(() => {
    if (!lazyBridge.r(ids)) {
      fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? 'Preparation of i18n scopes was cancelled by collection.' : 'i18n:cancelled');
    }
  });
}

function evictScopeHandle(scope: I18nScope): void {
  scope.m = undefined;
  if (scope.l) {
    scope.l.clear();
    scope.l = undefined;
  }
  if (scope.b) {
    const evictBox = i18nBoxEvictHook;
    if (evictBox) {
      for (const box of scope.b) evictBox(box);
    }
    scope.b.clear();
    scope.b = undefined;
  }
}

/**
 * Evict all loaded i18n packs and their cached DOM prototypes whose scope ID
 * is not in `liveIds`.
 *
 * Applications pass the union of currently active and keep-alive scope IDs.
 * In-flight loads not in `liveIds` are marked stale so they will not resurrect
 * an evicted scope unless re-requested by a later `prepareI18n()` call.
 * Cancelled preparations reject rather than signal readiness for missing data.
 */
export function collectI18n(liveIds: ReadonlySet<string>): number {
  if (liveIds === null || typeof liveIds !== 'object' || typeof liveIds.has !== 'function') {
    throw i18nTypeError(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? 'collectI18n() requires a Set of live scope IDs.' : 'i18n:config');
  }
  for (const [id, entry] of inFlight) {
    if (!liveIds.has(id)) entry.evicted = true;
  }
  let evicted = 0;
  for (const id of loaded.keys()) {
    if (!liveIds.has(id)) {
      loaded.delete(id);
      evicted++;
      const handle = scopes.get(id);
      if (handle) evictScopeHandle(handle);
    }
  }
  return evicted;
}

/** @internal Return a stable lightweight handle for one compiler-assigned scope ID. */
export function getI18nScope(id: string): I18nScope {
  let scope = scopes.get(id);
  if (!scope) {
    scope = { id, m: loaded.get(id), l: undefined, b: undefined };
    scopes.set(id, scope);
  }
  return scope;
}

/** @internal Throw an explicit missing-pack error for an unloaded or evicted scope. */
export function missingPackError(id: string): never {
  fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Missing i18n pack for scope "${id}". Call prepareI18n() before rendering.` : `i18n:missing:${id}`);
}

/** @internal Run `box.i(frag)` while recording every scope read so `collectI18n` can evict `box`. */
export function runWithInitBox(
  box: AotHtmlBox,
  frag: DocumentFragment,
  init: (fragment: DocumentFragment) => void,
): void {
  const prev = activeInitBox;
  activeInitBox = box;
  try {
    init(frag);
  } finally {
    activeInitBox = prev;
  }
}

function messageProgram(scope: I18nScope, slot: number): CompiledProgram {
  const msgs = scope.m;
  if (!msgs) missingPackError(scope.id);
  if (!Number.isInteger(slot) || slot < 0 || slot >= msgs.length) {
    fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Out-of-range i18n slot ${String(slot)} for scope "${scope.id}".` : 'i18n:slot');
  }
  if (activeInitBox) (scope.b ??= new Set()).add(activeInitBox);
  return msgs[slot];
}

/** @internal Fast static message accessor (`_ix`). */
export function getStaticMessage(scope: I18nScope, slot: number): string {
  const prog = messageProgram(scope, slot);
  if (typeof prog !== 'string') {
    fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Expected static string program at i18n slot ${slot} for scope "${scope.id}".` : 'i18n:slot');
  }
  return prog;
}

function formatScalar(value: unknown, scopeId: string, slot: number, idx: number): string {
  const t = typeof value;
  if (t === 'string') return value as string;
  if (value === undefined || value === null) return '';
  if (t === 'number') {
    if (Number.isFinite(value)) return '' + value;
    fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Invalid non-finite i18n argument at slot ${slot} arg ${idx} in scope "${scopeId}".` : 'i18n:arg');
  }
  if (t === 'boolean' || t === 'bigint') return '' + value;
  fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Non-scalar i18n argument at slot ${slot} arg ${idx} in scope "${scopeId}".` : 'i18n:arg');
}

function isParts(prog: CompiledProgram): prog is MessageParts {
  return Array.isArray(prog);
}

/** @internal Dynamic message formatter (`_im`) with zero per-call argument arrays. */
export function formatDynamicMessage(
  scope: I18nScope,
  slot: number,
  ...args: readonly unknown[]
): string;
export function formatDynamicMessage(scope: I18nScope, slot: number): string {
  const prog = messageProgram(scope, slot);
  if (typeof prog === 'string') return prog;

  const argc = arguments.length - 2;
  let branch: CompiledBranch;
  if (isParts(prog)) {
    branch = prog;
  } else {
    const nIdx = prog.n;
    if (nIdx >= argc) {
      fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Missing i18n plural selector arg ${nIdx} at slot ${slot} in scope "${scope.id}".` : 'i18n:count');
    }
    const rawCount: unknown = arguments[2 + nIdx];
    if (!Number.isSafeInteger(rawCount) || (rawCount as number) < 0) {
      fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Invalid i18n plural count at slot ${slot} arg ${nIdx} in scope "${scope.id}": expected nonnegative safe integer.` : 'i18n:count');
    }
    const count = rawCount as number;
    let selected = count === 0 ? prog.z : prog.e?.get(count);
    if (selected === undefined && prog.h) {
      selected = prog[pluralRules!.select(count) as PluralCategory];
    }
    branch = selected ?? prog.other;
  }

  if (typeof branch === 'string') return branch;
  let out = branch[0] as string;
  for (let i = 1; i < branch.length; i += 2) {
    const idx = branch[i] as number;
    if (idx >= argc) {
      fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Out-of-range i18n argument index ${idx} at slot ${slot} in scope "${scope.id}".` : 'i18n:arg');
    }
    out += formatScalar(arguments[2 + idx], scope.id, slot, idx) + (branch[i + 1] as string);
  }
  return out;
}

/** @internal Reset all module-level i18n state between unit tests. */
export function __resetI18nForTests(): void {
  for (const scope of scopes.values()) evictScopeHandle(scope);
  scopes.clear();
  loaded.clear();
  inFlight.clear();
  config = undefined;
  pluralRules = undefined;
  activeInitBox = undefined;
  setI18nLazyBridge(undefined);
}
