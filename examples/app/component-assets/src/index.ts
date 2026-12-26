// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { registerAotClient } from '../.webui/aot/entry.client.mjs';
/**
 * Static component asset example.
 *
 * The initial bundle registers <app-shell>. Lazy component AOT modules are
 * loaded dynamically only when requested.
 */

import './app-shell/app-shell.js';

startRuntime({ client: registerAotClient, styles: linkStyles, staticHosts });
