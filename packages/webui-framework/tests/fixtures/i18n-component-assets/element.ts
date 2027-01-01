// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { WebUIElement, observable } from '@microsoft/webui-framework';
import { collectI18n, prepareI18n } from '@microsoft/webui-framework/i18n.js';
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { inlineStyles } from '@microsoft/webui-framework/styles/style.js';

interface ComponentAssetModule {
  register(): void;
  i18nScopes?: readonly string[];
}

export class I18nCsrPanel extends WebUIElement {
  @observable user = 'Ada';
  @observable count = 1;
  @observable note = '<A & "B">';

  addItem(): void {
    this.count += 1;
  }
}

export class I18nAssetShell extends WebUIElement {
  @observable evicted = 0;

  panelSlot!: HTMLDivElement;
  private panelScopes: readonly string[] = [];

  override hydratedCallback(): void {
    this.setAttribute('data-hydrated', '');
  }

  private getEntryScopes(): string[] {
    const raw = document.documentElement.dataset.i18nEntryScopes;
    if (!raw) return [];
    try {
      const parsed = JSON.parse(raw);
      return Array.isArray(parsed) ? parsed.filter((id): id is string => typeof id === 'string') : [];
    } catch {
      return [];
    }
  }

  async openPanel(): Promise<void> {
    const moduleUrl = '/dist/i18n-component-assets/components/i18n-csr-panel.js';
    const panelMod = (await import(/* @vite-ignore */ moduleUrl)) as ComponentAssetModule;
    this.panelScopes = panelMod.i18nScopes ?? [];
    if (this.panelScopes.length > 0) {
      await prepareI18n(this.panelScopes);
    }
    panelMod.register();
    if (!customElements.get('i18n-csr-panel')) {
      I18nCsrPanel.define('i18n-csr-panel');
    }
    const panel = document.createElement('i18n-csr-panel') as I18nCsrPanel;
    panel.setState({ user: 'Ada', count: 1, note: '<A & "B">' });
    this.panelSlot.replaceChildren(panel);
  }

  closePanel(): void {
    this.panelSlot.replaceChildren();
  }

  collectUnused(): void {
    const live = new Set(this.getEntryScopes());
    if (this.panelSlot.childElementCount > 0) {
      for (const id of this.panelScopes) {
        live.add(id);
      }
    }
    this.evicted = collectI18n(live);
  }
}

I18nAssetShell.define('i18n-asset-shell');

startRuntime({ styles: inlineStyles });
