// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';
import { observable, WebUIElement } from '@microsoft/webui-framework';

startRuntime({ staticHosts, renderCompletion });

export class DetailsFixture extends WebUIElement {
  @observable showClient = false;
}

export class DetailsPanel extends WebUIElement {
  @observable details: string | number | boolean | null | undefined = '';
  @observable nonemptyDetails = '';
  @observable first = '';
  @observable middle = '';
  @observable last = '';
  @observable showMiddle = true;
  @observable items: { id?: number; value: string }[] = [];
}

DetailsFixture.define('details-fixture');
DetailsPanel.define('details-panel');
