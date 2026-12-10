// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Full Link component stylesheet strategy (Shadow DOM + Light DOM `--css link`).
 *
 * Includes Shadow DOM link promotion, FOUC guards, and template link staging
 * while excluding inline `<style>` harvesting and CSS Module loaders.
 */

import {
  COMPONENT_LAZY_OWNER,
  COMPONENT_LINKS_EAGER,
  COMPONENT_ROOT_FRESH,
} from './sheet-adopt.js';
import {
  cancelTemplateLinkStyleMount,
  installComponentLinkStyles,
  installTemplateLinkStyles,
  isNativeOnlyComponentLink,
  isSettledNativeComponentLink,
  preloadComponentAssetStyles,
  prepareComponentStyleLinks,
  prepareComponentStyleRoots,
  prepareRegisteredLinkStyles,
  prepareTemplateLinkStyles,
  promotedComponentLinkSheet,
  setLinkGuardHook,
  templateMayContainAuthorStyles,
  templateMayContainLinkStyles,
} from './link-styles.js';
import { documentLinks } from './style-common.js';
import { registerComponentStyleCatalog } from './style-catalog.js';
import { installComponentStyleRuntime, type ComponentStyleRuntime } from './style-runtime.js';
import { installConfiguredMountedStyles, setActiveStyleOps } from './styles.js';
import { installTemplateResourcePreparation } from '../template-registry.js';

const linkOnlyStyleRuntime: ComponentStyleRuntime = {
  install: (tag, target, host, freshShadow, meta) => installConfiguredMountedStyles(
    tag,
    target,
    host,
    (meta.lp ? COMPONENT_LAZY_OWNER : 0) | (!freshShadow
      ? COMPONENT_LINKS_EAGER
      : templateMayContainAuthorStyles(meta)
        ? COMPONENT_ROOT_FRESH | COMPONENT_LINKS_EAGER
        : COMPONENT_ROOT_FRESH),
  ),
  prepareTemplate: prepareTemplateLinkStyles,
  hasTemplateLinks: templateMayContainLinkStyles,
  installTemplateLinks: installTemplateLinkStyles,
  cancelTemplateMount: cancelTemplateLinkStyleMount,
  observeLinkGuard: setLinkGuardHook,
};

function registerLinkStyles(
  value: unknown,
  resident?: () => ReadonlyMap<string, HTMLLinkElement> | undefined,
): Promise<void> | undefined {
  return prepareComponentStyleLinks(registerComponentStyleCatalog(value), resident);
}

/** Install only the Link (Shadow + Light DOM) component stylesheet engine. */
export function installLinkStylesRuntime(): void {
  setActiveStyleOps(
    true,
    [isNativeOnlyComponentLink, isSettledNativeComponentLink, promotedComponentLinkSheet, installComponentLinkStyles],
  );
  installComponentStyleRuntime(linkOnlyStyleRuntime);
  if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
    window.__webuiPrepareResources = prepareComponentStyleRoots;
    window.__webuiPreloadStyles = preloadComponentAssetStyles;
    window.__webuiDocumentLinks = documentLinks;
    installTemplateResourcePreparation(prepareRegisteredLinkStyles);
    window.__webuiRegisterComponentStyles = registerLinkStyles;
  }
}
