// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { lightLinkStyles } from '@microsoft/webui-framework/styles/light-link.js';
import { WebUIRouter } from '@microsoft/webui-delivery/router.js';
import { ndjson } from '@microsoft/webui-delivery/resources.js';
import './src/test-light-shell/test-light-shell.js';
import './src/test-light-home/test-light-home.js';
import './src/test-light-widget/test-light-widget.js';
import './src/test-light-about/test-light-about.js';

startRuntime({ styles: lightLinkStyles });

const router = new WebUIRouter();
const aotRoutes = (window as unknown as { __lightAotRoutes?: (path: string) => Promise<unknown> }).__lightAotRoutes;
router.start({ transport: ndjson(), aotRoutes });
Object.assign(window, { __lightRouter: router });
