// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import '@microsoft/webui-framework/virtual/fixed.js';
import '@microsoft/webui-framework/virtual/measured.js';
import '@microsoft/webui-framework/virtual/rail.js';
import { WebUIElement, observable } from '@microsoft/webui-framework';
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';

export class TestOuterList extends WebUIElement {
  @observable rows: number[] = [];
  @observable large: number[] = [];
  @observable measured: number[] = [];
  @observable first: number[] = [];
  @observable second: number[] = [];
  @observable measuredRail: number[] = [];
}
TestOuterList.define('test-outer-list');
startRuntime({ styles: linkStyles });
