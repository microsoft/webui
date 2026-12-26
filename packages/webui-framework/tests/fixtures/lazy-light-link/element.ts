// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';
import { _glz } from '@microsoft/webui-framework/aot-runtime.js';
import { observable, WebUIElement } from '@microsoft/webui-framework';

startRuntime({ styles: linkStyles, staticHosts, renderCompletion });
(window as unknown as { __lazyLoaded(id: string): boolean }).__lazyLoaded =
  id => _glz(id) !== undefined;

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
