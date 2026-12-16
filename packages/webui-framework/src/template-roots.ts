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

declare const __WEBUI_DEV__: boolean;

function invalidRoots(): Error {
  return new Error(
    typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
      ? '[WebUI] Invalid compiled attribute roots. Rebuild matching artifacts.'
      : '[WebUI] Invalid compiled attribute roots.',
  );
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
  return !!(meta.dp && Object.hasOwn(meta.dp, root)) || (meta.tr?.includes(root) ?? false);
}

/** Return true when the compiler owns a dormant TemplateElement host. */
export function templateNeedsStaticHost(meta: TemplateMeta): boolean {
  return !meta.f && !!meta.th;
}

/** Return true when `tag` needs a dormant host and the page has not excluded it. */
export function needsStaticHost(meta: TemplateMeta | undefined, tag: string): boolean {
  return !!meta && templateNeedsStaticHost(meta) && !window.__webui?.templateHostExclusions?.has(tag);
}
