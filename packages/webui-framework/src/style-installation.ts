// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { installTemplateResourcePreparation } from './template-registry.js';
import { installComponentStyleRuntime, type ComponentStyleRuntime } from './element/style-runtime.js';
import {
  activateRouteStyles,
  COMPONENT_LAZY_OWNER,
  installMountedComponentStyles,
  prepareRouteStyles,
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
import { registerComponentStyleCatalog } from './element/style-catalog.js';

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
};

function registerStyles(value: unknown): Promise<void> | undefined {
  return prepareComponentStyleLinks(registerComponentStyleCatalog(value));
}

export function installStylesRuntime(): void {
  installComponentStyleRuntime(runtime);
  if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
    window.__webuiPrepareResources = prepareComponentStyleRoots;
    window.__webuiPreloadStyles = preloadComponentAssetStyles;
    window.__webuiPrepareRouteStyles = prepareRouteStyles;
    window.__webuiActivateRouteStyles = activateRouteStyles;
    installTemplateResourcePreparation(prepareRegisteredLinkStyles);
    window.__webuiRegisterComponentStyles = registerStyles;
  }
}
