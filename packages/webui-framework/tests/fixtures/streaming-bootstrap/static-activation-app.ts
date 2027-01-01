// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { inlineStyles } from '@microsoft/webui-framework/styles/style.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';
import './src/test-stream-filter-host/test-stream-filter-host.js';

startRuntime({ styles: inlineStyles, staticHosts, renderCompletion });
