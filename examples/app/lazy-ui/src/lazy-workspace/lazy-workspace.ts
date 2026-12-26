// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { observable, WebUIElement } from '@microsoft/webui-framework';
import type { ViewPreferences } from '../lazy-dialog/lazy-dialog.js';

export class LazyWorkspace extends WebUIElement {
  @observable compactMode = false;
  @observable highlightPinned = true;
  @observable slowData = false;
  @observable announcement = '';

  changeDelay(event: Event): void {
    const input = event.currentTarget;
    if (input instanceof HTMLInputElement) this.slowData = input.checked;
  }

  applyPreferences(event: CustomEvent<ViewPreferences>): void {
    this.compactMode = event.detail.compactMode;
    this.highlightPinned = event.detail.highlightPinned;
    this.announcement = 'View preferences applied to this page.';
  }

  clearTemplateCache(): void {
    this.announcement = 'AOT templates are compiled ES modules; no runtime template cache to clear.';
  }
}

LazyWorkspace.define('lazy-workspace');
