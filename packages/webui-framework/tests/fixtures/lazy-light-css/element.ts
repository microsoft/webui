// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { inlineStyles } from '@microsoft/webui-framework/styles/style.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { registerGeneratedLazyScripts } from '@microsoft/webui-framework/lazy.js';
import { observable, WebUIElement } from '@microsoft/webui-framework';

registerGeneratedLazyScripts({
  'test-css-owner::lazy:@0': [],
  'test-css-owner::lazy:@1': [],
}, {});
startRuntime({ styles: inlineStyles, staticHosts });

export class CssOwner extends WebUIElement {
  @observable open = false;
  @observable nested = false;
  @observable visible = true;

  show(): void { this.open = true; }
}
CssOwner.define('test-css-owner');
