// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { WebUIElement, observable } from '@microsoft/webui-framework';

startRuntime();

interface Option {
  title: string;
  active: boolean;
}

export class TestTextOnlyRepeat extends WebUIElement {
  @observable options: Option[] = [];

  onUpdate(): void {
    // Shift active from first to second option
    this.options = this.options.map((opt, i) => ({
      ...opt,
      active: i === 1,
    }));
  }

  clearOptions(): void {
    this.options = [];
  }
}

TestTextOnlyRepeat.define('test-text-only-repeat');
