// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { WebUIElement, observable } from '@microsoft/webui-framework';

startRuntime();

interface RowItem {
  id: string;
  label: string;
  open: boolean;
}

export class TestGlobalLight extends WebUIElement {
  @observable open = false;
  @observable trackBlur = true;
  @observable trackText = true;
  @observable statusText = '';
  @observable items: RowItem[] = [];
  @observable resizeCount = 0;
  @observable visCount = 0;
  @observable blurCount = 0;
  @observable focusCount = 0;
  @observable cartCount = 0;
  @observable escapeCount = 0;
  @observable outsideCount = 0;
  @observable lastRowKey = '';

  lastResizePassive = false;
  lastKeyPhase = 0;

  toggleMenu(): void {
    this.open = !this.open;
  }

  onWinResize(e: Event): void {
    this.resizeCount += 1;
    // Calling preventDefault() on a cancelable event inside a passive listener has no effect.
    e.preventDefault();
    this.lastResizePassive = !e.defaultPrevented;
  }

  onDocVis(): void {
    this.visCount += 1;
  }

  onWinBlur(): void {
    this.blurCount += 1;
  }

  onTextFocus(): void {
    this.focusCount += 1;
  }

  onCartUpdated(_e: Event): void {
    this.cartCount += 1;
  }

  onMenuKeydown(e: KeyboardEvent): void {
    this.lastKeyPhase = e.eventPhase;
    if (e.key === 'Escape') {
      this.escapeCount += 1;
      this.open = false;
    }
  }

  onMenuOutsideClick(e: MouseEvent): void {
    if (!this.contains(e.target as Node | null)) {
      this.outsideCount += 1;
      this.open = false;
    }
  }

  onRowKey(id: string, e: KeyboardEvent): void {
    this.lastRowKey = `${id}:${e.key}`;
  }
}

export class TestGlobalShadow extends WebUIElement {
  @observable winLog = '';
  @observable docLog = '';
  winCount = 0;
  docCount = 0;
  lastWinPhase = 0;
  lastDocPassive = false;

  onCustomWin(e: CustomEvent): void {
    this.winCount += 1;
    this.lastWinPhase = e.eventPhase;
    this.winLog = `${this.winCount}:${String(e.detail ?? '')}`;
  }

  onCustomDoc(e: CustomEvent): void {
    this.docCount += 1;
    e.preventDefault();
    this.lastDocPassive = !e.defaultPrevented;
    this.docLog = `${this.docCount}:${String(e.detail ?? '')}`;
  }
}

TestGlobalLight.define('test-global-light');
TestGlobalShadow.define('test-global-shadow');
