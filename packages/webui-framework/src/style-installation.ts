// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { installTemplateResourcePreparation } from './template-registry.js';
import { installComponentStyleRuntime, type ComponentStyleRuntime } from './element/style-runtime.js';
import {
  COMPONENT_LAZY_OWNER,
  COMPONENT_LINKS_EAGER,
  COMPONENT_ROOT_FRESH,
} from './element/sheet-adopt.js';
import {
  appendStyleResource,
  captureInlineStylesBeforeRemove,
  harvestInlineStyles,
  promoteInlineStyle,
} from './element/inline-styles.js';
import { finishModuleLoads, loadModule } from './element/module-styles.js';
import { documentLinks } from './element/style-common.js';
import {
  installConfiguredMountedStyles,
  setActiveStyleOps,
  type InlineStyleOps,
  type ModuleStyleOps,
  type ShadowLinkOps,
} from './element/styles.js';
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
} from './element/link-styles.js';
import {
  registerComponentStyleCatalog,
  setInlineStyleHarvester,
} from './element/style-catalog.js';

declare const __WEBUI_FEATURES__: number | undefined;

let installedRuntime: ComponentStyleRuntime | undefined;

export function installStylesRuntime(): void {
  if (installedRuntime) {
    installComponentStyleRuntime(installedRuntime);
    return;
  }
  const hasWin = typeof window !== 'undefined' && typeof window.addEventListener === 'function';
  let link = false;
  let shadowLink: ShadowLinkOps | undefined;
  let style: InlineStyleOps | undefined;
  let moduleOps: ModuleStyleOps | undefined;
  let checkAuthor: typeof templateMayContainAuthorStyles | undefined;
  let prepareLinks: typeof prepareComponentStyleLinks | undefined;

  const runtime: { -readonly [K in keyof ComponentStyleRuntime]: ComponentStyleRuntime[K] } = {
    install: (tag, target, host, freshShadow, meta) => installConfiguredMountedStyles(
      tag,
      target,
      host,
      (meta.lp ? COMPONENT_LAZY_OWNER : 0) | (!freshShadow
        ? COMPONENT_LINKS_EAGER
        : checkAuthor?.(meta)
          ? COMPONENT_ROOT_FRESH | COMPONENT_LINKS_EAGER
          : COMPONENT_ROOT_FRESH),
    ),
  };

  if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 2)) {
    link = true;
    shadowLink = [isNativeOnlyComponentLink, isSettledNativeComponentLink, promotedComponentLinkSheet, installComponentLinkStyles];
    checkAuthor = templateMayContainAuthorStyles;
    prepareLinks = prepareComponentStyleLinks;
    runtime.prepareTemplate = prepareTemplateLinkStyles;
    runtime.hasTemplateLinks = templateMayContainLinkStyles;
    runtime.installTemplateLinks = installTemplateLinkStyles;
    runtime.cancelTemplateMount = cancelTemplateLinkStyleMount;
    runtime.observeLinkGuard = setLinkGuardHook;
    if (hasWin) {
      window.__webuiPrepareResources = prepareComponentStyleRoots;
      window.__webuiPreloadStyles = preloadComponentAssetStyles;
      window.__webuiDocumentLinks = documentLinks;
      installTemplateResourcePreparation(prepareRegisteredLinkStyles);
    }
  } else if (__WEBUI_FEATURES__ & 1) {
    link = true;
    if (hasWin) window.__webuiDocumentLinks = documentLinks;
  }
  if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 4)) {
    style = [appendStyleResource, promoteInlineStyle];
    runtime.captureBeforeRemove = captureInlineStylesBeforeRemove;
    if (hasWin) window.__webuiCaptureStyles = captureInlineStylesBeforeRemove;
    setInlineStyleHarvester(harvestInlineStyles);
  }
  if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 8)) {
    moduleOps = [loadModule, finishModuleLoads];
  }
  setActiveStyleOps(link, shadowLink, style, moduleOps);
  installComponentStyleRuntime(installedRuntime = runtime);
  if (hasWin) {
    window.__webuiRegisterComponentStyles = (value, resident) =>
      prepareLinks?.(registerComponentStyleCatalog(value), resident);
  }
}
