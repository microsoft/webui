// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import * as aotRuntime from '@microsoft/webui-framework/aot-runtime.js';
import { observable, WebUIElement } from '@microsoft/webui-framework';

// Register the region's deferred script chunk so tests can hold it independently
// and verify speculative deferral vs parallel activation with stylesheets.
(aotRuntime as {
  _rls?: (scripts: Readonly<Record<string, readonly (() => Promise<unknown>)[]>>) => void;
})._rls?.({
  'test-link-owner::lazy:@0': [() => import(new URL('chip.js', document.baseURI).href)],
});

(window as unknown as { __lazyLoaded(id: string): boolean }).__lazyLoaded =
  id => aotRuntime._glz(id) !== undefined;

startRuntime({ styles: linkStyles, staticHosts });

/** Owns a lazy region whose body introduces a scriptless, link-styled component. */
export class LinkOwner extends WebUIElement {
  @observable open = false;

  show(): void { this.open = true; }
}
LinkOwner.define('test-link-owner');
