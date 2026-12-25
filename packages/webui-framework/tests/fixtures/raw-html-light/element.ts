// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { WebUIElement, observable } from '@microsoft/webui-framework';

startRuntime();

export class TestRawHtmlLight extends WebUIElement {
  @observable rawHtml = '';
  @observable rowsHtml = '';
  @observable showConditional = true;
}

TestRawHtmlLight.define('test-raw-html-light');
