// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import type { RouterConfig } from '@microsoft/webui-delivery/router.js';
import { loadRouteAotClient } from '../.webui/aot/routes.client.mjs';

export const routerConfig: RouterConfig = {
  aotRoutes: loadRouteAotClient,
  loaders: {
    'page-alpha': () => Promise.resolve(),
    'page-beta': () => Promise.resolve(),
    'page-live': () => Promise.resolve(),
    'page-live-hydrated': () => Promise.resolve(),
    'route-dashboard': () => Promise.resolve(),
    'page-detail': () => Promise.resolve(),
    'page-compose': () => Promise.resolve(),
    'page-keepalive': () => Promise.resolve(),
    'page-loader': () => Promise.resolve(),
    'page-slow': () => Promise.resolve(),
    'page-failing': () => Promise.resolve(),
    'loading-skeleton': () => Promise.resolve(),
    'error-display': () => Promise.resolve(),
  },
};
