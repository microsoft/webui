// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { WebUIElement, attr, observable } from '@microsoft/webui-framework';

export class MetricCard extends WebUIElement {
  @attr panel = '';
  @attr heading = '';
  @attr metric = '';
  @attr note = '';
  @attr badge = '';
  @observable acks = 0;

  acknowledge(): void {
    this.acks += 1;
  }
}

MetricCard.define('metric-card');
