// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * On-demand dormant-host and stylesheet bootstrap for streaming checkpoints
 * that commit scriptless components before the application entry loads.
 */

import { installTemplateElementRuntime } from './static-host.js';
import { installLinkStylesRuntime } from './element/link-only-styles.js';
import { installInlineStylesRuntime } from './element/inline-styles.js';
import { installModuleStylesRuntime } from './element/module-styles.js';

export function installStreamedTemplateHostRuntime(): void {
  if (typeof window !== 'undefined' && !window.__webuiRegisterComponentStyles) {
    installLinkStylesRuntime();
    installInlineStylesRuntime();
    installModuleStylesRuntime();
  }
  installTemplateElementRuntime();
}
