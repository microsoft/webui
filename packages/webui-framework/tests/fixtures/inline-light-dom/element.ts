// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { inlineStyles } from '@microsoft/webui-framework/styles/style.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';
import { WebUIElement, observable } from '@microsoft/webui-framework';

interface RowItem {
  id: string;
  title: string;
  done: boolean;
  status: string;
  url?: string;
}

export class InlineLightHost extends WebUIElement {
  @observable rows: RowItem[] = [];

  onClick(event: MouseEvent): void {
    const target = event.composedPath().find(
      (node): node is HTMLElement => node instanceof HTMLElement && node.dataset.action === 'toggle',
    );
    if (!target) return;
    const id = target.dataset.rowId;
    if (id) this.flipRow(id);
  }

  flipRow(id: string): void {
    this.rows = this.rows.map((row) =>
      row.id === id
        ? {
            ...row,
            done: !row.done,
            status: !row.done ? 'Done' : 'Open',
            title: !row.done ? `${row.title} (checked)` : row.title,
          }
        : row,
    );
  }

  addRow(): void {
    const nextNum = this.rows.length + 1;
    this.rows = [
      ...this.rows,
      {
        id: `r${nextNum}`,
        title: `Row ${nextNum}`,
        done: true,
        status: 'Done',
        url: `https://example.com/${nextNum}`,
      },
    ];
  }
}

InlineLightHost.define('inline-light-host');
startRuntime({ styles: inlineStyles, staticHosts, renderCompletion });
