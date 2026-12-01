// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { WebUIElement, attr, observable } from '@microsoft/webui-framework';
import {
  defineComponentAsset,
  preloadComponentAssetStyles,
} from '@microsoft/webui-framework/component-asset-runtime.js';

async function fetchPanelData() {
  const response = await fetch('./lazy-panel-data.json');
  if (!response.ok) throw new Error(`Panel data request failed: HTTP ${response.status}`);
  return response.json();
}

export class AppShell extends WebUIElement {
  @attr title = '';
  @observable loadError = '';

  panelSlot!: HTMLDivElement;
  secondaryPanelSlot!: HTMLDivElement;

  async loadPanel(name: 'lazy-panel' | 'secondary-panel', open = false): Promise<void> {
    const primary = name === 'lazy-panel';
    try {
      preloadComponentAssetStyles(name);
      const root = primary
        ? import('../../.webui/lazy-panel.webui.js')
        : import('../../.webui/secondary-panel.webui.js');
      const loaded = root.then<HTMLElement | void>(({ default: payload }) => {
        const asset = defineComponentAsset(payload);
        return open ? asset.create() : asset.preload();
      });
      const [panel, state] = await Promise.all([loaded, open && primary ? fetchPanelData() : undefined]);
      if (!panel) return;
      if (primary) (panel as HTMLElement & { setState(value: unknown): void }).setState(state);
      const slot = primary ? this.panelSlot : this.secondaryPanelSlot;
      slot.replaceChildren(panel);
      this.loadError = '';
    } catch (error) {
      if (!open) return;
      console.error(error);
      this.loadError = 'The panel could not load. Reload the page to try again.';
    }
  }

  reloadPage(): void {
    location.reload();
  }
}

AppShell.define('app-shell');
