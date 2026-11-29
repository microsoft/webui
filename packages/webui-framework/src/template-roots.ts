// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Template root metadata helpers.
 *
 * The compiler emits component-level template roots (`tr`) and dormant host
 * ownership (`th`). The observed attributes (`ta`) are index-aligned with
 * `tr`, either sent explicitly or derived for regular ASCII roots.
 */

import type { TemplateMeta } from './template-types.js';

function invalidRoots(): Error {
  return new Error('[WebUI] Invalid compiled attribute roots. Rebuild matching artifacts.');
}

/** Reject malformed implicit attribute metadata before registration. */
export function validateTemplateAttributeRoots(meta: TemplateMeta): void {
  const roots = meta.tr;
  if (!Array.isArray(roots) || roots.length === 0 || meta.f) {
    throw invalidRoots();
  }
  for (const root of roots) {
    if (typeof root !== 'string' || !root) throw invalidRoots();
    for (let i = 0; i < root.length; i++) {
      if (root.charCodeAt(i) > 127) throw invalidRoots();
    }
  }
}

/** Return true when a compiler-emitted root list contains `root`. */
export function templateHasRoot(meta: TemplateMeta, root: string): boolean {
  return meta.tr?.includes(root) ?? false;
}

/** Return the template state root observed by one host attribute. */
export function templateRootForAttribute(meta: TemplateMeta, attrName: string): string | undefined {
  const index = meta.ta?.indexOf(attrName) ?? -1;
  return index < 0 ? undefined : meta.tr?.[index];
}

/** Return true when the compiler owns a dormant TemplateElement host. */
export function templateNeedsStaticHost(meta: TemplateMeta): boolean {
  return !meta.f && !!meta.th;
}
