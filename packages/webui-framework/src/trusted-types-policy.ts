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
}

declare const __WEBUI_DEV__: boolean;

const compilerCapability = {};
let documentPolicies: WeakMap<Window, BrowserPolicy> | undefined;
let templateHTML: WeakMap<TemplateBlockMeta, string> | undefined;

function authorize(input: string, token: object): string {
  if (token !== compilerCapability) {
    throw new TypeError(
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? '[WebUI] Only the compiled-template runtime may use this policy.'
        : '[WebUI] Trusted Types.',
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
        : '[WebUI] Cannot create Trusted Types policy "webui" (allow in CSP / share one module).',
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
