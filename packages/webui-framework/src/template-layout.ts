// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import type { CompiledSSRLayout, TemplateBlockMeta } from './template-types.js';
import { validateTrustedTemplateBlock } from './trusted-types-policy.js';

declare const __WEBUI_DEV__: boolean;

const validatedLayouts = new WeakSet<TemplateBlockMeta>();

/** Require compiler-owned topology before adopting an SSR subtree. */
export function getTemplateSSRLayout(meta: TemplateBlockMeta): CompiledSSRLayout {
  const layout = meta.l;
  if (layout === undefined) throw invalidLayout();
  if (!validatedLayouts.has(meta)) {
    validateLayout(meta);
    validateTrustedTemplateBlock(meta);
    validatedLayouts.add(meta);
  }
  return layout;
}

function validateLayout(meta: TemplateBlockMeta): void {
  const layout = meta.l;
  if (!Array.isArray(layout) || layout.length === 0) throw invalidLayout();
  // Every shape claims its element children; the root is the one unclaimed shape.
  let remaining = 1;
  for (let i = 0; i < layout.length; i++) {
    const shape = layout[i];
    if (!validInteger(shape) || remaining === 0) throw invalidLayout();
    remaining += (shape >> 1) - 1;
  }
  if (remaining !== 0) throw invalidLayout();
  if (meta.tx) {
    for (let i = 0; i < meta.tx.length; i++) {
      const ref = meta.tx[i][3];
      if (ref !== undefined && (!validInteger(ref) || (ref & 3) === 0)) throw invalidLayout();
    }
  }
}

function validInteger(value: number): boolean {
  return Number.isInteger(value) && value >= 0 && value <= 0x7fffffff;
}

function invalidLayout(): Error {
  return new Error(
    typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
      ? '[WebUI] Invalid compiled SSR layout. Rebuild templates with a compatible WebUI compiler.'
      : '[WebUI] Invalid compiled SSR layout.',
  );
}
