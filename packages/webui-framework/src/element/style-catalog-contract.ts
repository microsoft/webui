// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Dependency-free contract for optional component stylesheet catalog operations.
 *
 * Uses a compact tuple bridge so bundlers eliminate property names and keep the
 * early streaming bootstrap under its 11 KB gzip budget.
 */

import type { ComponentStyles } from './style-catalog.js';

export type StyleCatalogBridge = readonly [
  prepare: (value: unknown) => ComponentStyles | undefined,
  validate: (styles: ComponentStyles | undefined, document?: Document) => void,
  registerPrepared: (styles: ComponentStyles, document?: Document) => void,
  registerCatalog: (value: ComponentStyles | unknown, document?: Document) => ComponentStyles,
  hasWork: (rootId: string, document?: Document) => boolean,
];

let bridge: StyleCatalogBridge | undefined;

export function installStyleCatalogBridge(next: StyleCatalogBridge): void {
  bridge = next;
}

export function prepareCatalogStyles(value: unknown): ComponentStyles | undefined {
  return bridge ? bridge[0](value) : value as ComponentStyles | undefined;
}

export function validateCatalogStyles(
  styles: ComponentStyles | undefined,
  document?: Document,
): void {
  bridge?.[1](styles, document);
}

export function registerPreparedCatalogStyles(
  styles: ComponentStyles,
  document?: Document,
): void {
  bridge?.[2](styles, document);
}

export function registerCatalogStyles(
  value: ComponentStyles | unknown,
  document?: Document,
): ComponentStyles {
  return bridge ? bridge[3](value, document) : value as ComponentStyles;
}

export function hasCatalogStyleWork(
  rootId: string,
  document: Document = globalThis.document,
): boolean {
  if (bridge) return bridge[4](rootId, document);
  const bag = (document?.defaultView ?? globalThis.window)?.__webui;
  return (bag?.componentStyles?.closures?.[rootId]?.length ?? 0) > 0;
}
