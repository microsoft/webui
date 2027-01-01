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
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { routeBoundaries, WebUIRouter } from '@microsoft/webui-delivery/router.js';
import * as entryAot from '#aot/entry';
import { getRouteI18nScopes, loadRouteAotClient } from '#aot/routes';
import type { I18nLoadCall } from './types.js';
import { I18nShell } from './i18n-shell/i18n-shell.js';
import { I18nHome } from './i18n-home/i18n-home.js';
import { I18nItems } from './i18n-items/i18n-items.js';
import { I18nSettings } from './i18n-settings/i18n-settings.js';

const locale = 'en';
let loadDelayMs = 0;
const loadCalls: I18nLoadCall[] = [];
const entryScopes: readonly string[] = Array.isArray(entryAot.i18nScopes)
  ? entryAot.i18nScopes
  : [];

configureI18n({
  locale,
  async load(id: string): Promise<LocalePack> {
    if (loadDelayMs > 0) {
      await new Promise(resolve => setTimeout(resolve, loadDelayMs));
    }
    const response = await fetch(`/i18n/${__I18N_RELEASE__}/${locale}/${encodeURIComponent(id)}.json`);
    if (!response.ok) {
      throw new Error(`Failed to fetch locale pack ${id}: HTTP ${response.status}`);
    }
    const pack: LocalePack = await response.json();
    loadCalls.push({ id, cacheHeader: response.headers.get('x-sw-cache') });
    return pack;
  },
});

const router = new WebUIRouter();

const ready = (async () => {
  if (entryScopes.length > 0) {
    await prepareI18n(entryScopes);
  }
  await loadRouteAotClient(location.pathname);

  startRuntime({
    client: entryAot.registerAotClient,
    styles: linkStyles,
    staticHosts,
  });

  I18nShell.define('i18n-shell');
  I18nHome.define('i18n-home');
  I18nItems.define('i18n-items');
  I18nSettings.define('i18n-settings');

  const startRouter = () =>
    router.start({
      aotRoutes: loadRouteAotClient,
      boundaries: routeBoundaries,
      loaders: {
        'i18n-shell': () => Promise.resolve(),
        'i18n-home': () => Promise.resolve(),
        'i18n-items': () => Promise.resolve(),
        'i18n-settings': () => Promise.resolve(),
      },
    });

  if (performance.getEntriesByName('webui:hydrate:total', 'measure').length > 0) {
    startRouter();
  } else {
    await new Promise<void>(resolve => {
      window.addEventListener(
        'webui:hydration-complete',
        () => {
          startRouter();
          resolve();
        },
        { once: true },
      );
    });
  }
})();

window.__i18nTest = {
  locale,
  entryScopes,
  getRouteI18nScopes,
  router,
  loadCalls,
  ready,
  setLoadDelay(ms: number) {
    loadDelayMs = ms;
  },
  resetLoadCalls() {
    loadCalls.length = 0;
  },
  prepareI18n,
  collectI18n(liveIds: readonly string[]) {
    return collectI18n(new Set(liveIds));
  },
};
