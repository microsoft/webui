// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import type { TemplateMeta } from './template-types.js';

/** Convert regular ASCII capitals, optionally preserving the initial character. */
export function kebabCase(str: string, start: number): string {
  let out = '';
  let from = 0;
  for (let i = start; i < str.length; i++) {
    const code = str.charCodeAt(i);
    if (code >= 65 && code <= 90) {
      out += str.slice(from, i) + '-' + String.fromCharCode(code + 32);
      from = i + 1;
    }
  }
  return from === 0 ? str : out + str.slice(from);
}

/** Read or materialize compiler-proven observed attribute names. */
export function templateAttributes(meta: TemplateMeta): string[] | undefined {
  if (meta.ta) return meta.ta;
  const roots = meta.tr;
  if (!roots) return;
  let attributes: string[] | undefined;
  for (let i = 0; i < roots.length; i++) {
    const name = kebabCase(roots[i], 1);
    if (name !== roots[i]) (attributes ??= roots.slice())[i] = name;
  }
  // Keep the derived names outside the template's wire identity.
  attributes ??= roots;
  Object.defineProperty(meta, 'ta', { value: attributes });
  return attributes;
}

/** Return the template state root observed by one host attribute. */
export function templateRootForAttribute(meta: TemplateMeta, attrName: string): string | undefined {
  const index = templateAttributes(meta)?.indexOf(attrName) ?? -1;
  return index < 0 ? undefined : meta.tr?.[index];
}
