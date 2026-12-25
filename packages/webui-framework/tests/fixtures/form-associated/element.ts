// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import '@microsoft/webui-framework/lazy-hydration.js';
import { attr } from '@microsoft/webui-framework';
import { WebUIFormElement } from '@microsoft/webui-framework/form.js';

startRuntime({ styles: linkStyles });

export interface DisabledSyncEntry {
  disabled: boolean;
  refReady: boolean;
}

export class FormTextField extends WebUIFormElement {
  @attr name = '';
  @attr value = '';
  @attr({ mode: 'boolean' }) required = false;
  @attr({ attribute: 'min-length' }) minLength = '';

  inputEl!: HTMLInputElement;
  syncLog: DisabledSyncEntry[] = [];
  private defaultValue = '';
  private hydrated = false;
  private pendingReset = false;

  protected override hydratedCallback(): void {
    this.hydrated = true;
    this.defaultValue = this.value;
    this.$delegateNativeValidation(this.inputEl);
    if (this.pendingReset) {
      this.pendingReset = false;
      this.applyReset();
    } else {
      this.$setFormValue(this.value);
      this.$setState('empty', this.value === '');
      this.syncValidity();
    }
    this.setAttribute('data-hydrated', '');
  }

  protected override $syncFormDisabled(disabled: boolean): void {
    const refReady = this.inputEl instanceof HTMLInputElement;
    this.syncLog.push({ disabled, refReady });
    if (refReady) {
      this.inputEl.disabled = disabled;
    }
    this.$setFormValue(this.value);
  }

  valueChanged(): void {
    if (!this.hydrated) return;
    if (this.inputEl && this.inputEl.value !== this.value) {
      this.inputEl.value = this.value;
    }
    this.$setFormValue(this.value);
    this.$setState('empty', this.value === '');
    this.syncValidity();
  }

  requiredChanged(): void {
    if (!this.hydrated) return;
    this.syncValidity();
  }

  minLengthChanged(): void {
    if (!this.hydrated) return;
    this.syncValidity();
  }

  onInput(e: Event): void {
    const target = e.target as HTMLInputElement;
    this.value = target.value;
    this.$setState('dirty', true);
  }

  formResetCallback(): void {
    if (!this.hydrated) {
      this.pendingReset = true;
      return;
    }
    this.applyReset();
  }

  private applyReset(): void {
    this.value = this.defaultValue;
    this.inputEl.value = this.defaultValue;
    this.$setState('dirty', false);
    this.$setState('empty', this.value === '');
    this.$setFormValue(this.value);
    this.syncValidity();
  }

  syncValidity(): void {
    if (this.required && this.value.trim() === '') {
      this.$setValidity(
        { valueMissing: true },
        'Please fill out this field.',
        this.inputEl,
      );
      return;
    }
    const min = Number(this.minLength);
    if (min > 0 && this.value.length > 0 && this.value.length < min) {
      this.$setValidity(
        { tooShort: true },
        `Must be at least ${min} characters.`,
        this.inputEl,
      );
      return;
    }
    this.$setValidity({});
  }
}

FormTextField.define('form-text-field');

export class FormLazyField extends WebUIFormElement {
  @attr name = '';
  @attr value = '';

  inputEl!: HTMLInputElement;
  syncLog: DisabledSyncEntry[] = [];
  resetAppliedCount = 0;
  private defaultValue = '';
  private hydrated = false;
  private pendingReset = false;

  protected override hydratedCallback(): void {
    this.hydrated = true;
    this.defaultValue = this.value;
    if (this.pendingReset) {
      this.pendingReset = false;
      this.applyReset();
    } else {
      this.$setFormValue(this.value);
    }
    this.setAttribute('data-hydrated', '');
  }

  protected override $syncFormDisabled(disabled: boolean): void {
    const refReady = this.inputEl instanceof HTMLInputElement;
    this.syncLog.push({ disabled, refReady });
    if (refReady) {
      this.inputEl.disabled = disabled;
    }
    this.$setFormValue(this.value);
  }

  formResetCallback(): void {
    if (!this.hydrated) {
      this.pendingReset = true;
      return;
    }
    this.applyReset();
  }

  private applyReset(): void {
    this.resetAppliedCount++;
    this.value = this.defaultValue;
    this.inputEl.value = this.defaultValue;
    this.$setState('dirty', false);
    this.$setFormValue(this.value);
  }

  onInput(e: Event): void {
    this.value = (e.target as HTMLInputElement).value;
    this.$setFormValue(this.value);
  }
}

FormLazyField.define('form-lazy-field');
