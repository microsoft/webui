// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { WebUIElement, observable } from '@microsoft/webui-framework';

export class I18nHome extends WebUIElement {
  @observable userName = 'Ada';
  @observable unreadCount = 0;

  onBump = (): void => {
    this.unreadCount += 1;
  };
}
