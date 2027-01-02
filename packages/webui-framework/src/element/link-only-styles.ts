// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Full Link component stylesheet strategy (Shadow DOM + Light DOM `--css link`).
 *
 * Includes Shadow DOM link promotion, FOUC guards, and template link staging
 * while excluding inline `<style>` harvesting and CSS Module loaders.
 */

import {
  cancelTemplateLinkStyleMount,
  installAotTemplateLinkStyles,
  installComponentLinkStyles,
  preloadComponentAssetStyles,
  prepareComponentStyleLinks,
  prepareComponentStyleRoots,
  prepareTemplateLinkStyles,
  promotedComponentLinkSheet,
  reconcileTemplateLinkStyles,
  setLinkGuardHook,
  templateMayContainAuthorStyles,
  templateMayContainLinkStyles,
  tryAppendNativeComponentLink,
} from './link-styles.js';
import { aotRegistry } from './dom.js';
import { adoptClosure, commitFreshShadow } from './shadow-adopt.js';
import { documentLinks, enableLinkCommon } from './style-common.js';
import { enableLinkStyleEngine } from './styles.js';

/** Install only the Link (Shadow + Light DOM) component stylesheet engine. */
export function installLinkStylesRuntime(): void {
  const runtime = enableLinkStyleEngine(
    enableLinkCommon(),
    prepareComponentStyleLinks,
    [
      (rootId, target, host, flags, r, id) => {
        if (r.kind !== 'link' || r.members) return false;
        const link = tryAppendNativeComponentLink(target, id, r);
        if (link === false) return false;
        commitFreshShadow(rootId, target, id, r, link);
        if (link) installComponentLinkStyles(host, target, [link], flags);
        return true;
      },
      (target, catalog, closure, state, flags) =>
        adoptClosure(
          target,
          catalog,
          closure,
          state,
          flags,
          promotedComponentLinkSheet as (owner: Document, r: unknown) => CSSStyleSheet | undefined,
        ),
      installComponentLinkStyles,
      setLinkGuardHook,
      cancelTemplateLinkStyleMount,
    ],
    templateMayContainAuthorStyles,
  );
  Object.assign(runtime, {
    pt: prepareTemplateLinkStyles,
    ps: prepareComponentStyleLinks,
    hl: templateMayContainLinkStyles,
    il: installAotTemplateLinkStyles,
    rl: reconcileTemplateLinkStyles,
  });
  if (typeof window < 'u' && typeof window.addEventListener === 'function') {
    Object.assign(window, {
      __webuiPrepareResources: prepareComponentStyleRoots,
      __webuiPreloadStyles: preloadComponentAssetStyles,
      __webuiDocumentLinks: documentLinks,
      __webuiHasShadow: (tag: string) => !!aotRegistry.get(tag)?.sd,
    });
  }
}
