// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { inlineStyles } from '@microsoft/webui-framework/styles/style.js';

startRuntime({ styles: inlineStyles, staticHosts });
