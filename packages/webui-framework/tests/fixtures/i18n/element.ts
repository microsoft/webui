// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { WebUIElement, observable } from '@microsoft/webui-framework';
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { inlineStyles } from '@microsoft/webui-framework/styles/style.js';

export interface DemoItem {
  id: string;
  name: string;
  count: number;
}

export class I18nDemo extends WebUIElement {
  @observable count = 0;
  @observable query = 'alpha';
  @observable selectedName = 'archive.zip';
  @observable specialValue = '<b>A & B</b>';
  @observable showDetails = false;
  @observable lazyOpen = false;
  @observable lazyCount = 1;
  @observable items: DemoItem[] = [];
  @observable rows: { value: number }[] = [];
  @observable showNote = true;
  @observable note = '';

  override hydratedCallback(): void {
    this.setAttribute('data-hydrated', '');
  }

  increment(): void {
    this.count += 1;
  }

  resetCount(): void {
    this.count = 0;
  }

  selectNext(): void {
    this.selectedName = this.selectedName === 'archive.zip' ? 'backup.tar' : 'archive.zip';
  }

  applySpecial(): void {
    this.query = 'c++ & <rust>';
    this.specialValue = '<script>x</script> "y" \'z\' &';
  }

  toggleDetails(): void {
    this.showDetails = !this.showDetails;
  }

  addItem(): void {
    this.items = [
      ...this.items,
      { id: 'c', name: 'video & "clip".mp4', count: 0 },
    ];
  }

  mutateFirst(): void {
    if (this.items.length === 0) return;
    const [first, ...rest] = this.items;
    this.items = [
      { ...first, name: 'updated.txt', count: first.count + 1 },
      ...rest,
    ];
  }

  clearItems(): void {
    this.items = [];
  }

  toggleRows(): void {
    this.rows = this.rows.length ? [] : Array.from({ length: 10_000 }, (_, value) => ({ value }));
  }

  editNote(): void {
    this.note = 'Updated';
  }

  toggleLazy(): void {
    this.lazyOpen = !this.lazyOpen;
  }

  incrementLazy(): void {
    this.lazyCount += 1;
  }
}

I18nDemo.define('i18n-demo');

class I18nAdopt extends WebUIElement {
  @observable snippet = '';
  @observable edits = 0;

  replaceSnippet(): void {
    this.snippet = this.edits ? '' : '<em>Second</em>';
    this.edits++;
  }
}

I18nAdopt.define('i18n-adopt');

startRuntime({ styles: inlineStyles });
