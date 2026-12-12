// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { lightLinkStyles } from '../../../src/styles/light-link.js';
import { inlineStyles } from '../../../src/styles/style.js';
import { staticHosts } from '../../../src/static-hosts.js';
import { registerGeneratedLazyScripts } from '@microsoft/webui-framework/lazy.js';
import { observable, WebUIElement } from '@microsoft/webui-framework';

registerGeneratedLazyScripts({
  'test-css-owner::lazy:@0': [],
  'test-css-owner::lazy:@1': [],
}, {});
startRuntime({ styles: [lightLinkStyles, inlineStyles], staticHosts });

export class CssOwner extends WebUIElement {
  @observable open = false;
  @observable nested = false;
  @observable visible = true;

  show(): void { this.open = true; }
}
CssOwner.define('test-css-owner');
