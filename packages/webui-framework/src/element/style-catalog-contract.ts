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
];

export let styleCatalogBridge: StyleCatalogBridge | undefined;

export const pendingCatalogStyles = new WeakMap<Document, unknown[]>();

export function installStyleCatalogBridge(
  next: StyleCatalogBridge,
  doc: Document | undefined = globalThis.document,
): void {
  if (styleCatalogBridge === next) return;
  styleCatalogBridge = next;
  const queued = doc && pendingCatalogStyles.get(doc);
  if (!queued) return;
  pendingCatalogStyles.delete(doc);
  for (const item of queued) next[3](item, doc);
}

export function isPlainObject(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === 'object' && !Array.isArray(value);
}

export function queueCatalogStyles(
  value: unknown,
  doc: Document | undefined = globalThis.document,
): void {
  if (!doc) return;
  const list = pendingCatalogStyles.get(doc);
  if (list) list.push(value);
  else pendingCatalogStyles.set(doc, [value]);
}
