// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';
import { WebUIRouter } from '@microsoft/webui-delivery/router.js';

const router = new WebUIRouter();
Object.assign(window, { lazyRouteRouter: router });
startRuntime({ styles: linkStyles, staticHosts, renderCompletion });
const aotRoutes = (window as unknown as { __lazyAotRoutes?: (path: string) => Promise<unknown> }).__lazyAotRoutes;
router.start({
  aotRoutes,
  templateEndpoint: '/lazy-routes/templates',
  loaders: {
    'preview-page': () => import('../../../../webui-framework/tests/fixtures/lazy-pages/src/preview-page.ts'),
    'unrelated-page': () => import('../../../../webui-framework/tests/fixtures/lazy-pages/src/unrelated-page.ts'),
  },
});
