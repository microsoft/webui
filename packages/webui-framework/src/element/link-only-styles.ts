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
  installComponentLinkStyles,
  installTemplateLinkStyles,
  preloadComponentAssetStyles,
  prepareComponentStyleLinks,
  prepareComponentStyleRoots,
  prepareRegisteredLinkStyles,
  prepareTemplateLinkStyles,
  promotedComponentLinkSheet,
  setLinkGuardHook,
  templateMayContainAuthorStyles,
  templateMayContainLinkStyles,
  tryAppendNativeComponentLink,
} from './link-styles.js';
import { performanceNow } from './sheet-adopt.js';
import { adoptClosure, commitFreshShadow } from './shadow-adopt.js';
import { documentLinks, enableLinkCommon } from './style-common.js';
import { enableLinkStyleEngine } from './styles.js';
import { installTemplateResourcePreparation } from '../template-registry.js';

/** Install only the Link (Shadow + Light DOM) component stylesheet engine. */
export function installLinkStylesRuntime(): void {
  const runtime = enableLinkStyleEngine(
    enableLinkCommon(),
    prepareComponentStyleLinks,
    [
      (rootId, target, host, flags, catalog, id) => {
        const r = catalog.resources.get(id);
        if (r?.kind !== 'link' || r.members) return false;
        const link = tryAppendNativeComponentLink(target, id, r);
        if (link === false) return false;
        commitFreshShadow(rootId, target, id, r, link);
        if (link) installComponentLinkStyles(host, target, [link], flags);
        return true;
      },
      (target, catalog, closure, state, flags) =>
        adoptClosure(target, catalog, closure, state, flags, (_id, r, owner) =>
          promotedComponentLinkSheet(owner, r as { href: string; base?: string })),
      installComponentLinkStyles,
      setLinkGuardHook,
      cancelTemplateLinkStyleMount,
      performanceNow,
    ],
    templateMayContainAuthorStyles,
  );
  runtime.pt = prepareTemplateLinkStyles;
  runtime.pr = prepareRegisteredLinkStyles;
  runtime.ps = prepareComponentStyleLinks;
  runtime.hl = templateMayContainLinkStyles;
  runtime.il = installTemplateLinkStyles;
  if (typeof window < 'u' && typeof window.addEventListener === 'function') {
    window.__webuiPrepareResources = prepareComponentStyleRoots;
    window.__webuiPreloadStyles = preloadComponentAssetStyles;
    window.__webuiDocumentLinks = documentLinks;
    installTemplateResourcePreparation(prepareRegisteredLinkStyles);
  }
}
