// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { observable, WebUIElement } from '@microsoft/webui-framework';

interface FilterItem {
  readonly label: string;
  readonly active: boolean;
}

export class TestStreamFilterHost extends WebUIElement {
  @observable filter: 'all' | 'active' = 'all';
  @observable banner = '';
  @observable allItems: readonly FilterItem[] = [];
  @observable visibleItems: readonly FilterItem[] = [];
  @observable summary: { readonly count: number; readonly mode: string } = { count: 0, mode: 'all' };

  setFilter(mode: 'all' | 'active'): void {
    this.filter = mode;
    const next = mode === 'active'
      ? this.allItems.filter((item) => item.active)
      : [...this.allItems];
    this.visibleItems = next;
    this.summary = { count: next.length, mode };
  }
}

TestStreamFilterHost.define('test-stream-filter-host');
