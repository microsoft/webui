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
  prepareRegisteredLinkStyles,
  prepareTemplateLinkStyles,
  promotedComponentLinkSheet,
  setLinkGuardHook,
  templateMayContainAuthorStyles,
  templateMayContainLinkStyles,
  tryAppendNativeComponentLink,
} from './link-styles.js';
import { aotRegistry } from './dom.js';
import { documentLinks, enableLinkCommon } from './style-common.js';
import { enableLinkStyleEngine } from './styles.js';

/** Install only the Link (Shadow + Light DOM) component stylesheet engine. */
export function installLinkStylesRuntime(): void {
  const runtime = enableLinkStyleEngine(
    enableLinkCommon(),
    prepareComponentStyleLinks,
    [
      tryAppendNativeComponentLink,
      promotedComponentLinkSheet,
      installComponentLinkStyles,
    ],
    templateMayContainAuthorStyles,
  );
  runtime.pt = prepareTemplateLinkStyles;
  runtime.pr = prepareRegisteredLinkStyles;
  runtime.ps = prepareComponentStyleLinks;
  runtime.hl = templateMayContainLinkStyles;
  runtime.il = installAotTemplateLinkStyles;
  runtime.cm = cancelTemplateLinkStyleMount;
  runtime.og = setLinkGuardHook;
  if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
    window.__webuiPrepareResources = prepareComponentStyleRoots;
    window.__webuiPreloadStyles = preloadComponentAssetStyles;
    window.__webuiDocumentLinks = documentLinks;
    (window as { __webuiHasShadow?: (tag: string) => boolean }).__webuiHasShadow = (tag: string) => Boolean(aotRegistry.get(tag)?.sd);
  }
}
