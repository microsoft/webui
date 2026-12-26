// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';
import { _glz } from '@microsoft/webui-framework/aot-runtime.js';
import { observable, WebUIElement } from '@microsoft/webui-framework';

class PagesShell extends WebUIElement {
  @observable pageA = false;
  @observable pageB = false;
  async first(): Promise<void> {
    await import('./src/preview-page.ts');
    this.pageA = true;
    this.pageB = false;
  }
  async second(): Promise<void> {
    await import('./src/unrelated-page.ts');
    this.pageB = true;
    this.pageA = false;
  }
}
PagesShell.define('pages-shell');
(window as unknown as { __lazyLoaded(id: string): boolean }).__lazyLoaded =
  id => _glz(id) !== undefined;
startRuntime({ styles: linkStyles, staticHosts, renderCompletion });
