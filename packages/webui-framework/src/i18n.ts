// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Pure public localization entry (`@microsoft/webui-framework/i18n.js`).
 *
 * Safe to import in both browser and Node/SSR environments: does not access
 * `window` or `document` and performs no work at import time.
 */

export {
  collectI18n,
  configureI18n,
  prepareI18n,
  type I18nConfig,
  type LocalePack,
  type MessageParts,
  type MessageProgram,
  type PluralProgram,
} from './i18n-core.js';
