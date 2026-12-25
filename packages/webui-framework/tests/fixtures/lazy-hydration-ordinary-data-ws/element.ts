// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import '@microsoft/webui-framework/lazy-hydration.js';
import { attr, WebUIElement } from '@microsoft/webui-framework';

startRuntime();

export class TestOrdinaryEagerItem extends WebUIElement {
  @attr label = 'Client default';

  protected override hydratedCallback(): void {
    this.setAttribute('data-hydrated', '');
  }
}
TestOrdinaryEagerItem.define('test-ordinary-eager-item');

export class TestOrdinaryLazyItem extends WebUIElement {
  @attr label = 'Client default';

  protected override hydratedCallback(): void {
    this.setAttribute('data-hydrated', '');
  }
}
TestOrdinaryLazyItem.define('test-ordinary-lazy-item');
