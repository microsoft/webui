// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Dependency-free contract for optional component stylesheet catalog operations.
 *
 * Pre-bridge registrations (e.g. `registerTemplateData(templates, componentStyles)`
 * called before `startRuntime({ styles })`) are queued and flushed automatically
 * when a style strategy installs the bridge.
 */

import type { ComponentStyles } from './style-catalog.js';

export type StyleCatalogBridge = readonly [
  prepare: (value: unknown) => ComponentStyles | undefined,
  validate: (styles: ComponentStyles | undefined, document?: Document) => void,
  registerPrepared: (styles: ComponentStyles, document?: Document) => void,
  registerCatalog: (value: ComponentStyles | unknown, document?: Document) => ComponentStyles,
  hasWork: (rootId: string, document?: Document, onlyModule?: boolean) => boolean,
  resourceKind: (id: string, document: Document) => string | undefined,
];

export let styleCatalogBridge: StyleCatalogBridge | undefined;
export let pendingCatalogStyles: Array<readonly [unknown, Document | undefined]> | undefined;
/** Bitmask of installed CSS engines: 1=light-link, 2=shadow-link, 4=style, 8=module. */
export let installedStyleCaps = 0;
export let staticHostsInstalled = false;

export function noteStyleCap(bits: number): void {
  installedStyleCaps |= bits;
}

export function noteStaticHosts(): void {
  staticHostsInstalled = true;
}

/** Whether a catalog resource is inline CSS still waiting for its streamed `<style>`. */
export function isPendingInline(
  r: { kind: string; css?: string | null } | undefined,
): r is { kind: 'style'; css: null; p?: string } {
  return r?.kind === 'style' && r.css === null;
}

export function installStyleCatalogBridge(next: StyleCatalogBridge): void {
  if (styleCatalogBridge === next) return;
  styleCatalogBridge = next;
  const queued = pendingCatalogStyles;
  if (!queued) return;
  pendingCatalogStyles = undefined;
  for (const e of queued) next[3](e[0], e[1]);
}

export function styleBags(
  doc: Document | undefined,
  pending: typeof pendingCatalogStyles = pendingCatalogStyles,
): Array<ComponentStyles | undefined> {
  const bags: Array<ComponentStyles | undefined> = [(doc?.defaultView ?? globalThis.window)?.__webui?.componentStyles as ComponentStyles | undefined];
  if (pending) for (const e of pending) if (!e[1] || e[1] === doc) bags.push(e[0] as ComponentStyles);
  return bags;
}

export function queueCatalogStyles(
  value: unknown,
  document: Document | undefined = globalThis.document,
): void {
  if (value) (pendingCatalogStyles ??= []).push([value, document]);
}
