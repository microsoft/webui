// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import {
  collectI18n,
  configureI18n,
  prepareI18n,
  type LocalePack,
} from '@microsoft/webui-framework/i18n.js';
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import * as entryAot from '#aot/entry';
import { loadRouteAotClient } from '#aot/routes';
import type { I18nLoadCall } from './types.js';
import { I18nItems } from './i18n-items/i18n-items.js';

const locale = 'en';
const loadCalls: I18nLoadCall[] = [];
const entryScopes: readonly string[] = Array.isArray(entryAot.i18nScopes)
  ? entryAot.i18nScopes
  : [];

configureI18n({
  locale,
  async load(id: string): Promise<LocalePack> {
    const response = await fetch(`/i18n/${__I18N_RELEASE__}/${locale}/${encodeURIComponent(id)}.json`);
    if (!response.ok) {
      throw new Error(`CSR failed to fetch locale pack ${id}: HTTP ${response.status}`);
    }
    const pack: LocalePack = await response.json();
    loadCalls.push({ id, cacheHeader: response.headers.get('x-sw-cache') });
    return pack;
  },
});

const ready = (async () => {
  if (entryScopes.length > 0) {
    await prepareI18n(entryScopes);
  }
  await loadRouteAotClient('/items');

  startRuntime({ client: entryAot.registerAotClient, styles: linkStyles });
  I18nItems.define('i18n-items');

  const root = document.getElementById('csr-root');
  if (!root) {
    throw new Error('Missing #csr-root container');
  }
  const widget = document.createElement('i18n-items');
  widget.itemCount = 0;
  widget.filterQuery = 'offline';
  root.appendChild(widget);
})();

window.__csrTest = {
  locale,
  loadCalls,
  ready,
  prepareI18n,
  collectI18n(liveIds: readonly string[]) {
    return collectI18n(new Set(liveIds));
  },
};
