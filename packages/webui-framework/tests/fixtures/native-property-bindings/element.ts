// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { observable, WebUIElement } from '../../../src/index.js';
import { startRuntime } from '../../../src/runtime.js';

export class TestNativePropertyBindings extends WebUIElement {
  @observable text: string | null | undefined = '';
  @observable note: string | null | undefined = '';
  @observable locked = false;
  @observable done = false;
  @observable mixed = false;
  @observable groups: string[] = [];
  @observable selectedGroup = '';
  @observable choices: { value: string; label: string }[] = [];
  @observable selected = '';
  @observable staticChoice = 'one';
  @observable staticIndex = 0;
  @observable revision = 0;

  onTextInput(e: Event): void {
    this.text = (e.currentTarget as HTMLInputElement).value;
  }

  onNoteInput(e: Event): void {
    this.note = (e.currentTarget as HTMLTextAreaElement).value;
  }

  onDoneChange(e: Event): void {
    this.done = (e.currentTarget as HTMLInputElement).checked;
  }

  applyModelUpdate(): void {
    this.text = 'Reset text';
    this.note = 'Reset note';
    this.locked = true;
    this.done = true;
    this.mixed = false;
    this.selectedGroup = 'Friends';
    this.choices = [
      ...this.choices,
      { value: 'gamma', label: 'Gamma' },
    ];
    this.selected = 'gamma';
    this.staticChoice = 'two';
    this.staticIndex = 0;
    this.revision++;
  }

  clearText(): void {
    this.text = null;
    this.note = undefined;
    this.done = false;
    this.revision++;
  }
}

TestNativePropertyBindings.define('test-native-property-bindings');
startRuntime();
