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
export let pendingCatalogStyles: Array<readonly [unknown, Document | undefined]> | undefined;

export function installStyleCatalogBridge(next: StyleCatalogBridge): void {
  if (styleCatalogBridge === next) return;
  styleCatalogBridge = next;
  const queued = pendingCatalogStyles;
  if (!queued) return;
  pendingCatalogStyles = undefined;
  for (let i = 0; i < queued.length; i++) next[3](queued[i][0], queued[i][1]);
}

export function isPlainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

export function isStyleCatalogStrategy(value: unknown): value is 'link' | 'style' | 'module' {
  return value === 'link' || value === 'style' || value === 'module';
}

const isEmptyObj = (v: unknown): boolean => isPlainObject(v) && !Object.keys(v).length;

export function queueCatalogStyles(
  value: unknown,
  document: Document | undefined = globalThis.document,
): void {
  if (
    isPlainObject(value) && value.version === 1 && isStyleCatalogStrategy(value.strategy)
    && isEmptyObj(value.resources) && isEmptyObj(value.closures)
  ) {
    return;
  }
  (pendingCatalogStyles ??= []).push([value, document]);
}
