// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { observable, WebUIElement } from '@microsoft/webui-framework';
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';

startRuntime({ renderCompletion });

export interface FcRow {
  id: string;
  label: string;
}

export class TestFcList extends WebUIElement {
  @observable rows: FcRow[] = [];
}

TestFcList.define('test-fc-list');
