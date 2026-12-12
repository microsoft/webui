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
import { enableLinkStyleEngine } from './styles.js';
import { installTemplateResourcePreparation } from '../template-registry.js';

/** Install only the Link (Shadow + Light DOM) component stylesheet engine. */
export function installLinkStylesRuntime(): void {
  const runtime = enableLinkStyleEngine(
    prepareComponentStyleLinks,
    [isNativeOnlyComponentLink, isSettledNativeComponentLink, promotedComponentLinkSheet, installComponentLinkStyles],
    templateMayContainAuthorStyles,
  );
  runtime.prepareTemplate = prepareTemplateLinkStyles;
  runtime.prepareRegisteredLinks = prepareRegisteredLinkStyles;
  runtime.prepareStyleLinks = prepareComponentStyleLinks;
  runtime.hasTemplateLinks = templateMayContainLinkStyles;
  runtime.installTemplateLinks = installTemplateLinkStyles;
  runtime.cancelTemplateMount = cancelTemplateLinkStyleMount;
  runtime.observeLinkGuard = setLinkGuardHook;
  if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
    window.__webuiPrepareResources = prepareComponentStyleRoots;
    window.__webuiPreloadStyles = preloadComponentAssetStyles;
    window.__webuiDocumentLinks = documentLinks;
    installTemplateResourcePreparation(prepareRegisteredLinkStyles);
  }
}
