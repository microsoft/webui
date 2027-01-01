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

interface CompiledPlural {
  readonly n: number;
  readonly e: Map<number, CompiledBranch> | undefined;
  readonly c: Record<string, CompiledBranch> | undefined;
  readonly o: CompiledBranch;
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
  return typeof value === 'number'
    && Number.isInteger(value)
    && value >= 0
    && value < MAX_MESSAGE_ARGS;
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

function isCldrCategory(key: string): boolean {
  return key === 'zero'
    || key === 'one'
    || key === 'two'
    || key === 'few'
    || key === 'many';
}

function validateParts(raw: unknown[], scopeId: string, slot: number): readonly (string | number)[] {
  const len = raw.length;
  if ((len & 1) === 0 || len > 2 * MAX_MESSAGE_INSERTIONS + 1) {
    fail(`Invalid i18n parts program at slot ${slot} in scope "${scopeId}": expected an odd-length array with at most ${MAX_MESSAGE_INSERTIONS} insertions.`);
  }
  const copy = new Array<string | number>(len);
  for (let i = 0; i < len; i++) {
    const part = raw[i];
    if ((i & 1) === 0) {
      if (typeof part !== 'string') {
        fail(`Invalid i18n literal part at slot ${slot}[${i}] in scope "${scopeId}".`);
      }
      copy[i] = part;
    } else {
      if (!isArgIndex(part)) {
        fail(`Invalid i18n argument index at slot ${slot}[${i}] in scope "${scopeId}".`);
      }
      copy[i] = part;
    }
  }
  return Object.freeze(copy);
}

function validateBranch(raw: unknown, scopeId: string, slot: number): CompiledBranch {
  if (typeof raw === 'string') return raw;
  if (Array.isArray(raw)) return validateParts(raw, scopeId, slot);
  fail(`Invalid i18n branch program at slot ${slot} in scope "${scopeId}".`);
}

function validatePlural(
  raw: Record<string, unknown>,
  scopeId: string,
  slot: number,
): CompiledPlural {
  const n = Object.hasOwn(raw, 'n') ? raw.n : undefined;
  if (!isArgIndex(n)) {
    fail(`Invalid i18n plural selector "n" at slot ${slot} in scope "${scopeId}".`);
  }
  if (!Object.hasOwn(raw, 'other')) {
    fail(`Missing mandatory "other" plural branch at slot ${slot} in scope "${scopeId}".`);
  }
  let exact: Map<number, CompiledBranch> | undefined;
  let categories: Record<string, CompiledBranch> | undefined;
  let other: CompiledBranch | undefined;
  const keys = Object.getOwnPropertyNames(raw);
  if (keys.length > MAX_PLURAL_FORMS + 1) {
    fail(`Too many i18n plural forms at slot ${slot} in scope "${scopeId}": maximum ${MAX_PLURAL_FORMS}.`);
  }
  for (let i = 0; i < keys.length; i++) {
    const key = keys[i];
    if (key === 'n') continue;
    const branch = validateBranch(raw[key], scopeId, slot);
    if (key === 'other') {
      other = branch;
    } else if (key.charCodeAt(0) === 61) {
      const exactNum = parseExactKey(key);
      if (exactNum < 0) {
        fail(`Invalid exact plural key "${key}" at slot ${slot} in scope "${scopeId}".`);
      }
      (exact ??= new Map()).set(exactNum, branch);
    } else if (isCldrCategory(key)) {
      (categories ??= Object.create(null) as Record<string, CompiledBranch>)[key] = branch;
    } else {
      fail(`Unsupported plural key "${key}" at slot ${slot} in scope "${scopeId}".`);
    }
  }
  if (other === undefined) {
    fail(`Missing mandatory "other" plural branch at slot ${slot} in scope "${scopeId}".`);
  }
  if (categories) Object.freeze(categories);
  return Object.freeze({ n, e: exact, c: categories, o: other });
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function validateAndFreezePack(
  raw: unknown,
  expectedId: string,
  expectedLocale: string,
): readonly CompiledProgram[] {
  if (!isRecord(raw)) {
    fail(`Invalid i18n pack for scope "${expectedId}": expected an object.`);
  }
  if (typeof raw.id !== 'string' || !raw.id) {
    fail(`Invalid i18n pack for scope "${expectedId}": missing string "id".`);
  }
  if (raw.id !== expectedId) {
    fail(`Incompatible i18n pack id: expected "${expectedId}", got "${raw.id}".`);
  }
  if (typeof raw.locale !== 'string' || !raw.locale) {
    fail(`Invalid i18n pack for scope "${expectedId}": missing string "locale".`);
  }
  if (raw.locale !== expectedLocale) {
    fail(`Incompatible i18n pack locale for scope "${expectedId}": expected "${expectedLocale}", got "${raw.locale}".`);
  }
  if (!Array.isArray(raw.messages)) {
    fail(`Invalid i18n pack for scope "${expectedId}": expected "messages" array.`);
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
          fail(`No cardinal plural rules for "${expectedLocale}".`);
        }
        pluralRules = new Intl.PluralRules(expectedLocale);
      }
    } else {
      fail(`Invalid i18n program at slot ${i} in scope "${expectedId}".`);
    }
  }
  return Object.freeze(out);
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
    fail('i18n is already configured for this document.');
  }
  if (!isRecord(options)) {
    throw new TypeError('[WebUI] configureI18n() requires an options object.');
  }
  const { locale, load } = options;
  if (typeof locale !== 'string' || locale.trim().length === 0) {
    throw new TypeError('[WebUI] configureI18n() requires a non-empty locale string.');
  }
  if (typeof load !== 'function') {
    throw new TypeError('[WebUI] configureI18n() requires a load(id) function.');
  }
  Intl.getCanonicalLocales(locale);
  config = Object.freeze({ locale, load });
  setI18nLazyBridge(lazyBridge);
}

function admit(id: string, raw: unknown, locale: string): void {
  const compiled = validateAndFreezePack(raw, id, locale);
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
    const entry: InFlightEntry = { p: Promise.resolve(), evicted: false };
    entry.p = Promise.resolve(raw).then(
      (resolved) => {
        if (inFlight.get(id) === entry) inFlight.delete(id);
        if (config !== cfg || entry.evicted) {
          fail(`Preparation of i18n scope "${id}" was cancelled by collection.`);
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
    return Promise.reject(new TypeError('[WebUI] prepareI18n() requires an array of scope IDs.'));
  }
  const len = ids.length;
  if (len === 0) return Promise.resolve();
  const cfg = config;
  if (!cfg) {
    return Promise.reject(new Error('[WebUI] i18n is not configured. Call configureI18n() before prepareI18n().'));
  }
  // Reject a malformed batch before any loader can start an unobserved promise.
  for (let i = 0; i < len; i++) {
    if (typeof ids[i] !== 'string' || ids[i].length === 0) {
      return Promise.reject(new TypeError('[WebUI] prepareI18n() scope IDs must be non-empty strings.'));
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
    if (!lazyBridge.r(ids)) fail('Preparation of i18n scopes was cancelled by collection.');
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
    throw new TypeError('[WebUI] collectI18n() requires a Set of live scope IDs.');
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
  fail(`Missing i18n pack for scope "${id}". Call prepareI18n() before rendering.`);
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

/** @internal Fast static message accessor (`_ix`). */
export function getStaticMessage(scope: I18nScope, slot: number): string {
  const msgs = scope.m;
  if (!msgs) missingPackError(scope.id);
  if (typeof slot !== 'number' || !Number.isInteger(slot) || slot < 0 || slot >= msgs.length) {
    fail(`Out-of-range i18n slot ${String(slot)} for scope "${scope.id}".`);
  }
  if (activeInitBox) (scope.b ??= new Set()).add(activeInitBox);
  const prog = msgs[slot];
  if (typeof prog !== 'string') {
    fail(`Expected static string program at i18n slot ${slot} for scope "${scope.id}".`);
  }
  return prog;
}

function formatScalar(value: unknown, scopeId: string, slot: number, idx: number): string {
  if (typeof value === 'string') return value;
  if (value === undefined || value === null) return '';
  if (typeof value === 'number') {
    if (Number.isFinite(value)) return '' + value;
    fail(`Invalid non-finite i18n argument at slot ${slot} arg ${idx} in scope "${scopeId}".`);
  }
  if (typeof value === 'boolean' || typeof value === 'bigint') return '' + value;
  fail(`Non-scalar i18n argument at slot ${slot} arg ${idx} in scope "${scopeId}".`);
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
  const msgs = scope.m;
  if (!msgs) missingPackError(scope.id);
  if (typeof slot !== 'number' || !Number.isInteger(slot) || slot < 0 || slot >= msgs.length) {
    fail(`Out-of-range i18n slot ${String(slot)} for scope "${scope.id}".`);
  }
  if (activeInitBox) (scope.b ??= new Set()).add(activeInitBox);
  const prog = msgs[slot];
  if (typeof prog === 'string') return prog;

  const argc = arguments.length - 2;
  let branch: CompiledBranch;
  if (isParts(prog)) {
    branch = prog;
  } else {
    const nIdx = prog.n;
    if (nIdx >= argc) {
      fail(`Missing i18n plural selector arg ${nIdx} at slot ${slot} in scope "${scope.id}".`);
    }
    const rawCount: unknown = arguments[2 + nIdx];
    if (typeof rawCount !== 'number' || !Number.isSafeInteger(rawCount) || rawCount < 0) {
      fail(`Invalid i18n plural count at slot ${slot} arg ${nIdx} in scope "${scope.id}": expected nonnegative safe integer.`);
    }
    let selected = prog.e?.get(rawCount);
    if (selected === undefined && prog.c) {
      if (!pluralRules) fail('i18n Intl.PluralRules is not initialized.');
      selected = prog.c[pluralRules.select(rawCount)];
    }
    branch = selected ?? prog.o;
  }

  if (typeof branch === 'string') return branch;
  let out = branch[0] as string;
  for (let i = 1; i < branch.length; i += 2) {
    const idx = branch[i] as number;
    if (idx >= argc) {
      fail(`Out-of-range i18n argument index ${idx} at slot ${slot} in scope "${scope.id}".`);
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
