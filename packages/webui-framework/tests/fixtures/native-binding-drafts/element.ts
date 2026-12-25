// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { observable, WebUIElement } from '@microsoft/webui-framework';
import { startRuntime } from '@microsoft/webui-framework/runtime.js';

class TestNativeBindingDrafts extends WebUIElement {
  @observable selected = '';
  @observable revision = 0;
  @observable note = '';
  @observable normalized = '';
  @observable choices: {
    value: string; label: string; enabled: boolean; draft: string | null; submitValue: string; plain: string | null;
  }[] = [];

  updateUnrelated(): void {
    this.revision++;
  }

  refreshChoices(): void {
    this.choices = [...this.choices];
    this.revision++;
  }

  relabelChoices(): void {
    this.choices = this.choices.map(choice =>
      choice.value === 'beta' ? { ...choice, label: 'New Beta label' } : choice);
    this.revision++;
  }

  changeModel(): void {
    this.selected = 'gamma';
    this.choices = [
      { ...this.choices[0], enabled: true, draft: 'Updated', plain: 'true' },
      { ...this.choices[1], draft: null, plain: null },
      { value: 'gamma', label: 'Gamma', enabled: true, draft: 'New', submitValue: '', plain: null },
    ];
    this.revision++;
  }
}

TestNativeBindingDrafts.define('test-native-binding-drafts');

export class TestReconnectedDraft extends WebUIElement {
  @observable note = '';
}

TestReconnectedDraft.define('test-reconnected-draft');
startRuntime();
