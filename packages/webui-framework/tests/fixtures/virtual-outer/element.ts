// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import '@microsoft/webui-framework/virtual.js';
import { WebUIElement, observable } from '@microsoft/webui-framework';
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';

export class TestOuterList extends WebUIElement {
  @observable rows: number[] = [];
  @observable large: number[] = [];
  @observable measured: number[] = [];
  @observable first: number[] = [];
  @observable second: number[] = [];
  @observable measuredRail: number[] = [];
}
TestOuterList.define('test-outer-list');
startRuntime({ styles: linkStyles, renderCompletion });
