// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { WebUIElement, attr, observable } from '@microsoft/webui-framework';
import { preloadComponentAssetStyles } from '../../.webui/aot/component-assets.client.mjs';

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
      const styles = preloadComponentAssetStyles(name, open ? undefined : 'low');
      const [panelMod, sharedMod, state] = await Promise.all([
        primary
          ? import('../../.webui/aot/components/lazy-panel.client.mjs')
          : import('../../.webui/aot/components/secondary-panel.client.mjs'),
        import('../../.webui/aot/components/shared-detail.client.mjs'),
        open && primary ? fetchPanelData() : undefined,
        open ? styles : undefined,
      ]);
      sharedMod.register();
      panelMod.register();
      if (!open) return;
      const panel = document.createElement(name);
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
