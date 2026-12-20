// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { WebUIElement, observable } from '@microsoft/webui-framework';

startRuntime();

export class TestLightDomStructural extends WebUIElement {
  @observable show = true;
  @observable conditionalText = 'client';
  @observable items = ['X'];
}

TestLightDomStructural.define('test-light-dom-structural');
