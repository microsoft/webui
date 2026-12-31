// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import type { WebUIRouter } from '@microsoft/webui-delivery/router.js';
import type { I18nItems } from './i18n-items/i18n-items.js';

export interface I18nLoadCall {
  id: string;
  cacheHeader: string | null;
}

export interface I18nTestBridge {
  locale: string;
  entryScopes: readonly string[];
  getRouteI18nScopes(path: string): readonly string[];
  router: WebUIRouter;
  loadCalls: I18nLoadCall[];
  ready: Promise<void>;
  setLoadDelay(ms: number): void;
  resetLoadCalls(): void;
  prepareI18n(ids: readonly string[]): Promise<void>;
  collectI18n(liveIds: readonly string[]): number;
}

export interface CsrTestBridge {
  locale: string;
  loadCalls: I18nLoadCall[];
  ready: Promise<void>;
  prepareI18n(ids: readonly string[]): Promise<void>;
  collectI18n(liveIds: readonly string[]): number;
}

declare global {
  const __I18N_RELEASE__: string;

  interface Window {
    __i18nTest?: I18nTestBridge;
    __csrTest?: CsrTestBridge;
  }

  interface HTMLElementTagNameMap {
    'i18n-items': I18nItems;
  }
}
