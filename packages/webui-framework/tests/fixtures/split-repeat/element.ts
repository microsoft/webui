// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { WebUIElement, observable } from '@microsoft/webui-framework';

startRuntime();

interface SplitRepeatItem {
  label: string;
}

export class TestSplitRepeat extends WebUIElement {
  @observable primaryItems: SplitRepeatItem[] = [{ label: 'Seed Alpha' }, { label: 'Seed Beta' }];
  @observable secondaryItems: SplitRepeatItem[] = [{ label: 'Seed One' }, { label: 'Seed Two' }];

  loadItems(): void {
    this.primaryItems = [{ label: 'Alpha' }, { label: 'Beta' }];
    this.secondaryItems = [{ label: 'One' }, { label: 'Two' }, { label: 'Three' }];
  }
}

TestSplitRepeat.define('test-split-repeat');

