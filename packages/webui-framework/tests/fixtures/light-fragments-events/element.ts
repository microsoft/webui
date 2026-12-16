// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '../../../src/runtime.js';
import { inlineStyles } from '../../../src/styles/style.js';
import { renderCompletion } from '../../../src/render-completion-entry.js';
import { WebUIElement, observable } from '../../../src/index.js';

export class RowList extends WebUIElement {
  @observable actionLabel = 'Save Changes';
  @observable selectedId = 'none';
  @observable focusedId = 'none';
  @observable submittedCount = 0;
  @observable items: Array<{ id: string; label: string }> = [];

  submitBtn!: HTMLButtonElement;

  handleRowClick(e: Event): void {
    const row = (e.target as Element | null)?.closest('[data-row-id]');
    if (row) {
      this.selectedId = row.getAttribute('data-row-id') ?? 'none';
    }
  }

  handleFocusCapture(e: Event): void {
    const row = (e.target as Element | null)?.closest('[data-row-id]');
    if (row) {
      this.focusedId = row.getAttribute('data-row-id') ?? 'none';
    }
  }

  handleSubmit(e: Event): void {
    e.preventDefault();
    this.submittedCount += 1;
  }
}

RowList.define('row-list');
startRuntime({ styles: inlineStyles, renderCompletion });
