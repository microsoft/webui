// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import type { CompiledSSRLayout, TemplateBlockMeta } from './template-types.js';
import { fail } from './fail.js';
import { validateTrustedTemplateBlock } from './trusted-types-policy.js';

declare const __WEBUI_DEV__: boolean;

const validatedLayouts = new WeakSet<TemplateBlockMeta>();

/** Require compiler-owned topology before adopting an SSR subtree. */
export function getTemplateSSRLayout(meta: TemplateBlockMeta): CompiledSSRLayout {
  const layout = meta.l;
  if (layout === undefined) invalidLayout();
  if (!validatedLayouts.has(meta)) {
    validateLayout(meta);
    validateTrustedTemplateBlock(meta);
    validatedLayouts.add(meta);
  }
  return layout;
}

function validateLayout(meta: TemplateBlockMeta): void {
  const layout = meta.l;
  if (!Array.isArray(layout) || !layout.length) invalidLayout();
  // Every shape claims its element children; the root is the one unclaimed shape.
  let remaining = 1;
  for (const shape of layout) {
    if (!validInteger(shape) || !remaining) invalidLayout();
    remaining += (shape >> 1) - 1;
  }
  if (remaining) invalidLayout();
  if (meta.tx) {
    for (const tx of meta.tx) {
      const ref = tx[3];
      if (ref !== undefined && (!validInteger(ref) || !(ref & 3))) invalidLayout();
    }
  }
}

function validInteger(value: number): boolean {
  return (value | 0) === value && value >= 0;
}

function invalidLayout(): never {
  fail(
    typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
      ? 'Invalid compiled SSR layout. Rebuild templates with a compatible WebUI compiler.'
      : 'Invalid.',
  );
}
