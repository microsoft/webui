// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { installTemplateRegistry } from './template-registry.js';
import { installStylesRuntime } from './style-installation.js';

installTemplateRegistry();
installStylesRuntime();

export {
  installComponentStyles,
} from './element/styles.js';
export {
  prepareComponentStyles,
  registerComponentStyles,
} from './element/style-catalog.js';
export type {
  ComponentStyleResource,
  ComponentStyles,
} from './element/style-catalog.js';
