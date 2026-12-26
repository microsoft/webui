// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';
import { registerAotClient } from '../.webui/aot/entry.client.mjs';
import './lazy-popover/lazy-popover.js';
import './lazy-dialog/lazy-dialog.js';
import './lazy-workspace/lazy-workspace.js';

startRuntime({ client: registerAotClient, styles: linkStyles, renderCompletion });
