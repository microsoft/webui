// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { WebUIElement, observable } from '@microsoft/webui-framework';

export class I18nSettings extends WebUIElement {
  @observable workspaceName = 'Core';
  @observable planName = 'Enterprise';
  @observable showDetails = false;

  onToggleDetails = (): void => {
    this.showDetails = !this.showDetails;
  };
}
