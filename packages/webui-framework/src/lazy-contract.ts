// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import type { TemplateBlockMeta, TemplateMeta } from './template-types.js';
import type { TemplateInstance } from './element/types.js';
import { fail } from './fail.js';

// The rendering core only knows that a string block reference names a hostless
// template resolved here. `lazy.js` installs the resolver and extends the
// element with pack and script loading, triggers, and release, so pages without
// lazy regions ship no lazy code.
let resolveFragment: ((id: string, owner: string) => TemplateMeta | undefined) | undefined;
let ownerOfBlock: ((meta: TemplateBlockMeta, instance?: TemplateInstance) => TemplateMeta | undefined) | undefined;

export function installLazyResolver(
  resolve: NonNullable<typeof resolveFragment>,
  owner: NonNullable<typeof ownerOfBlock>,
): void {
  resolveFragment = resolve;
  ownerOfBlock = owner;
}

export function lazyBlockOwner(meta: TemplateBlockMeta, instance?: TemplateInstance): TemplateMeta | undefined {
  return ownerOfBlock?.(meta, instance);
}

export function findLazyFragment(id: string, owner: string): TemplateMeta | undefined {
  return resolveFragment?.(id, owner);
}

declare const __WEBUI_DEV__: boolean;

export function requireLazyFragment(id: string, owner: string): TemplateMeta {
  if (!resolveFragment) {
    fail(
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? 'Import lazy.webui.js before activating lazy UI.'
        : 'Missing.',
    );
  }
  const template = resolveFragment(id, owner);
  if (!template) {
    fail(
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? `Fragment "${id}" is missing. Reload matching resources.`
        : 'Missing.',
    );
  }
  return template;
}
