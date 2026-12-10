// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { installTemplateResourcePreparation } from './template-registry.js';
import { installComponentStyleRuntime, type ComponentStyleRuntime } from './element/style-runtime.js';
import {
  captureInlineStylesBeforeRemove,
  COMPONENT_LAZY_OWNER,
  documentLinks,
  harvestInlineStyles,
  installMountedComponentStyles,
} from './element/styles.js';
import {
  cancelTemplateLinkStyleMount,
  COMPONENT_LINKS_EAGER,
  COMPONENT_ROOT_FRESH,
  installTemplateLinkStyles,
  preloadComponentAssetStyles,
  prepareComponentStyleLinks,
  prepareComponentStyleRoots,
  prepareRegisteredLinkStyles,
  prepareTemplateLinkStyles,
  setLinkGuardHook,
  templateMayContainAuthorStyles,
  templateMayContainLinkStyles,
} from './element/link-styles.js';
import {
  registerComponentStyleCatalog,
  setInlineStyleHarvester,
} from './element/style-catalog.js';

const runtime: ComponentStyleRuntime = {
  // Fresh roots keep their first native link; roots with other author styles
  // promote eagerly so every instance keeps the same cascade.
  install: (tag, target, host, freshShadow, meta) => installMountedComponentStyles(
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
  captureBeforeRemove: captureInlineStylesBeforeRemove,
};

function registerStyles(value: unknown, resident?: () => ReadonlyMap<string, HTMLLinkElement> | undefined): Promise<void> | undefined {
  return prepareComponentStyleLinks(registerComponentStyleCatalog(value), resident);
}

export function installStylesRuntime(): void {
  installComponentStyleRuntime(runtime);
  if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
    window.__webuiPrepareResources = prepareComponentStyleRoots;
    window.__webuiPreloadStyles = preloadComponentAssetStyles;
    window.__webuiDocumentLinks = documentLinks;
    window.__webuiCaptureStyles = captureInlineStylesBeforeRemove;
    installTemplateResourcePreparation(prepareRegisteredLinkStyles);
    window.__webuiRegisterComponentStyles = registerStyles;
  }
  setInlineStyleHarvester(harvestInlineStyles);
}
