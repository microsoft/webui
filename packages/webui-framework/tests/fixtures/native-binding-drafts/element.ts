// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { observable, WebUIElement } from '../../../src/index.js';
import { startRuntime } from '../../../src/runtime.js';

class TestNativeBindingDrafts extends WebUIElement {
  @observable selected = '';
  @observable revision = 0;
  @observable choices: {
    value: string; label: string; enabled: boolean; draft: string | null; submitValue: string;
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
      { ...this.choices[0], enabled: true, draft: 'Updated' },
      { ...this.choices[1], draft: null },
      { value: 'gamma', label: 'Gamma', enabled: true, draft: 'New', submitValue: '' },
    ];
    this.revision++;
  }
}

TestNativeBindingDrafts.define('test-native-binding-drafts');
startRuntime();
