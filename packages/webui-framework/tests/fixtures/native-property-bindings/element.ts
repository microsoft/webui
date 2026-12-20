// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { observable, WebUIElement } from '@microsoft/webui-framework';
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';

export class ExtDemoBox extends HTMLElement {
  payload: unknown;
}
customElements.define('ext-demo-box', ExtDemoBox);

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
  @observable payload: Record<string, unknown> | null = null;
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

  applySelectedFirst(): void {
    this.text = 'Reset text';
    this.note = '\nReset note';
    this.locked = true;
    this.done = true;
    this.mixed = false;
    this.selectedGroup = 'Friends';
    this.selected = 'gamma';
    this.choices = [
      ...this.choices,
      { value: 'gamma', label: 'Gamma' },
    ];
    this.payload = { source: 'updated' };
    this.revision++;
  }

  applyChoicesFirst(): void {
    this.choices = [
      ...this.choices,
      { value: 'delta', label: 'Delta' },
    ];
    this.selected = 'delta';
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
startRuntime({ renderCompletion });
