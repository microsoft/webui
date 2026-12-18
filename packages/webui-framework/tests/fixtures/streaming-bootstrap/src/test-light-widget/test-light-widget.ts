// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { attr, observable, WebUIElement } from '@microsoft/webui-framework';

export class TestLightWidget extends WebUIElement {
  @attr({ attribute: 'slot-id' }) slotId = '';
  @attr label = '';
  @observable clicks = 0;

  bump(): void {
    this.clicks += 1;
  }

  hydratedCallback(): void {
    const w = window as unknown as {
      __lightTimeline?: Array<{ event: string; ms: number }>;
    };
    (w.__lightTimeline ??= []).push({
      event: `widget-${this.slotId}-hydrated`,
      ms: performance.now(),
    });
  }
}

TestLightWidget.define('test-light-widget');
