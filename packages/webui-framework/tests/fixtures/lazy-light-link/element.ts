// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { registerGeneratedLazyScripts } from '@microsoft/webui-framework/lazy.js';
import { observable, WebUIElement } from '@microsoft/webui-framework';

registerGeneratedLazyScripts({
  'test-light-link-owner::lazy:@0': [],
  'test-light-link-owner::lazy:@1': [],
  'test-shadow-link-owner::lazy:@0': [],
}, {});
startRuntime({ styles: linkStyles, staticHosts });

export class LightLinkOwner extends WebUIElement {
  @observable open = false;
  @observable extra = 1;
  @observable showShadow = false;
}
LightLinkOwner.define('test-light-link-owner');

export class ShadowLinkOwner extends WebUIElement {
  @observable open = false;
}
ShadowLinkOwner.define('test-shadow-link-owner');
