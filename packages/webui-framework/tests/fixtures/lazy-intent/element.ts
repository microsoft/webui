// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import '@microsoft/webui-framework/lazy.js';
import { observable, WebUIElement } from '@microsoft/webui-framework';

startRuntime();

/** Renders a tile beside an intent owner in its shadow tree. */
export class IntentApp extends WebUIElement {}
IntentApp.define('test-intent-app');

/** Owns a lazy region that prefetches on intent. */
export class IntentOwner extends WebUIElement {
  @observable open = false;

  show(): void { this.open = true; }
}
IntentOwner.define('test-intent-owner');

/** Reveals a block holding a lazy intent region only after it has mounted. */
export class IntentLater extends WebUIElement {
  @observable shown = false;
  @observable open = false;
}
IntentLater.define('test-intent-later');
