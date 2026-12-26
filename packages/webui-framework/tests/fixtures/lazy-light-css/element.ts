// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { inlineStyles } from '@microsoft/webui-framework/styles/style.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';
import { _glz } from '@microsoft/webui-framework/aot-runtime.js';
import { observable, WebUIElement } from '@microsoft/webui-framework';

startRuntime({ styles: inlineStyles, staticHosts, renderCompletion });
(window as unknown as { __lazyLoaded(id: string): boolean }).__lazyLoaded =
  id => _glz(id) !== undefined;

export class CssOwner extends WebUIElement {
  @observable open = false;
  @observable nested = false;
  @observable visible = true;

  show(): void { this.open = true; }
}
CssOwner.define('test-css-owner');
