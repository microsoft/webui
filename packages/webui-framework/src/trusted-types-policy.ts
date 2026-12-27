// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import type { TemplateBlockMeta } from './template-types.js';

// lib.dom does not yet describe Trusted Types. These local opaque types preserve
// the browser objects at the sink; they are never coerced back to strings.
interface TrustedValue {
  toString(): string;
}

interface BrowserPolicy {
  createHTML(input: string, capability: object): TrustedValue;
  createScript(input: string, capability: object): TrustedValue;
}

interface BrowserTrustedTypes {
  createPolicy(name: string, rules: {
    createHTML(input: string, capability: object): string;
    createScript(input: string, capability: object): string;
  }): BrowserPolicy;
}

interface BrowserWindow extends Window {
  readonly trustedTypes?: BrowserTrustedTypes;
  readonly __webui?: { nonce?: string };
}

/**
 * Host-supplied Trusted Types policy accepted by {@link trustedTypesPolicy}.
 *
 * WebUI still enforces immutable compiler-template registration and
 * `script.type === 'importmap'` validation before invoking the policy.
 */
export interface WebUITrustedTypesPolicy {
  createHTML(input: string, ...args: unknown[]): unknown;
  createScript?(input: string, ...args: unknown[]): unknown;
}

interface PolicyLookup {
  get(view: Window): BrowserPolicy | undefined;
  set(view: Window, policy: BrowserPolicy): unknown;
}

declare const __WEBUI_DEV__: boolean;

const compilerCapability = {};
let documentPolicies: PolicyLookup | undefined;
let templateHTML: WeakMap<TemplateBlockMeta, string> | undefined;

function authorize(input: string, token: object): string {
  if (token !== compilerCapability) {
    throw new TypeError(
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? '[WebUI] Only the compiled-template runtime may use this policy.'
        : '[WebUI] Invalid.',
    );
  }
  return input;
}

function getDocumentPolicy(view: BrowserWindow | null): BrowserPolicy | undefined {
  if (!view?.trustedTypes) return undefined;
  const existing = documentPolicies?.get(view);
  if (existing) return existing;

  let policy: BrowserPolicy;
  try {
    policy = view.trustedTypes.createPolicy('webui', {
      createHTML: authorize,
      createScript: authorize,
    });
  } catch (cause) {
    throw new Error(
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? '[WebUI] Could not create Trusted Types policy "webui". Allow "webui" in CSP and share one framework module.'
        : '[WebUI] Policy "webui" CSP/module error.',
      { cause },
    );
  }
  (documentPolicies ??= new WeakMap()).set(view, policy);
  return policy;
}

/** Record immutable compiler HTML during template normalization, never state updates. */
export function registerTrustedTemplateBlock(meta: TemplateBlockMeta): void {
  const view: BrowserWindow = window;
  if (!view.trustedTypes) return;
  templateHTML ??= new WeakMap();
  if (!templateHTML.has(meta)) templateHTML.set(meta, meta.h);
}

/** @internal Parse registered compiler HTML without exposing a trusted value. */
export function setTemplateContent(target: Element, meta: TemplateBlockMeta): void {
  const policy = getTemplatePolicy(meta);
  target.innerHTML = policy?.createHTML(meta.h, compilerCapability) as string & TrustedValue ?? meta.h;
}

/** Preserve compiler registration and CSP policy checks without an HTML sink. */
export function validateTrustedTemplateBlock(meta: TemplateBlockMeta): void {
  getTemplatePolicy(meta);
}

function getTemplatePolicy(meta: TemplateBlockMeta): BrowserPolicy | undefined {
  const policy = getDocumentPolicy(window);
  if (!policy) return;
  const html = templateHTML?.get(meta);
  if (html === undefined || html !== meta.h) {
    throw new Error(
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? '[WebUI] Unregistered or modified template. Register immutable compiler output.'
        : '[WebUI] Invalid.',
    );
  }
  return policy;
}

/** @internal Serialize CSS data into an inert import map, never executable source. */
export function setImportMapContent(
  script: HTMLScriptElement,
  specifier: string,
  css: string,
  view: Window | null,
): void {
  setScriptContent(script, JSON.stringify({
    imports: { [specifier]: `data:text/css,${encodeURIComponent(css)}` },
  }), view);
}

/** @internal Copy validated JSON into an inert import map script under Trusted Types. */
export function setImportMapJson(
  script: HTMLScriptElement,
  json: string,
  view: Window | null,
): void {
  if (script.type === 'importmap') JSON.parse(json);
  setScriptContent(script, json, view);
}

function setScriptContent(script: HTMLScriptElement, source: string, view: Window | null): void {
  if (script.type !== 'importmap') {
    throw new TypeError('[WebUI] CSS data requires a script with type="importmap".');
  }
  const policy = getDocumentPolicy(view);
  script.textContent = policy?.createScript(source, compilerCapability) as string & TrustedValue ?? source;
}

let policyCaches: Map<string, WeakMap<Window, BrowserPolicy>> | undefined;

function createNamedPolicy(view: BrowserWindow, name: string): BrowserPolicy {
  try {
    return view.trustedTypes!.createPolicy(name, {
      createHTML: authorize,
      createScript: authorize,
    });
  } catch (cause) {
    throw new Error(
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? `[WebUI] Could not create Trusted Types policy "${name}". Allow "${name}" in CSP and share one framework module.`
        : `[WebUI] Policy "${name}" CSP/module error.`,
      { cause },
    );
  }
}

function preserveDefaultCache(): void {
  if (documentPolicies instanceof WeakMap) {
    (policyCaches ??= new Map()).set('webui', documentPolicies);
  }
}

/**
 * Composable Trusted Types installer accepted by `startRuntime({ trustedTypes })`
 * and `startStreaming({ trustedTypes })`.
 */
export type TrustedTypesInstaller = () => void;

/**
 * Create a composable Trusted Types policy installer for `startRuntime({ trustedTypes })`
 * or `startStreaming({ trustedTypes })`.
 *
 * Pass a non-empty policy name string to have WebUI lazily call
 * `trustedTypes.createPolicy(name, ...)` (cached per window and policy name),
 * a pre-created policy object implementing `createHTML()` (and `createScript()`
 * for CSS Module import maps), or `undefined` to restore the default `'webui'`
 * policy behavior.
 */
export function trustedTypesPolicy(
  policyOrName: string | WebUITrustedTypesPolicy | undefined,
): TrustedTypesInstaller {
  if (policyOrName === undefined || policyOrName === 'webui') {
    return () => {
      preserveDefaultCache();
      documentPolicies = policyCaches?.get('webui');
    };
  }
  if (typeof policyOrName === 'string' && policyOrName) {
    const name = policyOrName;
    return () => {
      preserveDefaultCache();
      let cache = policyCaches?.get(name);
      if (!cache) (policyCaches ??= new Map()).set(name, cache = new WeakMap());
      const namedCache = cache;
      documentPolicies = {
        get(view) {
          let policy = namedCache.get(view);
          if (!policy) namedCache.set(view, policy = createNamedPolicy(view as BrowserWindow, name));
          return policy;
        },
        set() {},
      };
    };
  }
  if (typeof policyOrName === 'object' && policyOrName !== null && typeof policyOrName.createHTML === 'function') {
    const hostPolicy = policyOrName;
    const wrapped: BrowserPolicy = {
      createHTML: (input, token) => hostPolicy.createHTML(authorize(input, token)) as TrustedValue,
      createScript(input, token) {
        authorize(input, token);
        if (typeof hostPolicy.createScript !== 'function') {
          throw new Error(
            typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
              ? '[WebUI] Configured Trusted Types policy must implement createScript() for CSS Module import maps.'
              : '[WebUI] Missing createScript.',
          );
        }
        return hostPolicy.createScript(input) as TrustedValue;
      },
    };
    return () => {
      preserveDefaultCache();
      documentPolicies = { get: () => wrapped, set() {} };
    };
  }
  throw new TypeError(
    typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
      ? '[WebUI] Trusted Types policy must be a non-empty name or an object with createHTML().'
      : '[WebUI] Invalid.',
  );
}

/**
 * Resolve the document's CSP nonce from `window.__webui.nonce` or a
 * `<meta name="webui-nonce" content="...">` fallback.
 */
export function resolveCspNonce(
  owner: Document | null | undefined = typeof document < 'u' ? document : undefined,
): string {
  if (!owner) return '';
  const n = ((owner.defaultView ?? (owner === globalThis.document ? globalThis.window : undefined)) as BrowserWindow | undefined)?.__webui?.nonce;
  if (n) return n;
  const m = owner.querySelector?.<HTMLMetaElement>('meta[name="webui-nonce"]');
  return m?.content || m?.getAttribute?.('content') || '';
}
