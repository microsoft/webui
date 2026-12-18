// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { observable, WebUIElement } from '@microsoft/webui-framework';

export class TestLightAbout extends WebUIElement {
  @observable aboutTitle = '';
  @observable clicks = 0;

  bump(): void {
    this.clicks += 1;
  }
}

TestLightAbout.define('test-light-about');
