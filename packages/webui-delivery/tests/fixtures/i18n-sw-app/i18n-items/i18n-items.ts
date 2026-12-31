// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { WebUIElement, observable } from '@microsoft/webui-framework';

export class I18nItems extends WebUIElement {
  @observable itemCount = 1;
  @observable filterQuery = 'reports';

  onAdd = (): void => {
    this.itemCount += 1;
  };

  onReset = (): void => {
    this.itemCount = 0;
  };
}
