// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { observable, WebUIElement } from '@microsoft/webui-framework';

export interface QueueItem {
  id: string;
  name: string;
  author: string;
  version: string;
}

const CHANNELS = ['Canary', 'Beta', 'LTS'] as const;

/**
 * Interactive release queue with domain state only — zero translation
 * dictionaries or localized string observables live on this element.
 */
export class ReleaseQueue extends WebUIElement {
  @observable language = 'en';
  @observable ownerName = 'Ada';
  @observable activeChannel = 'Canary';
  @observable itemCount = 2;
  @observable items: QueueItem[] = [];
  @observable detailsOpen = false;
  @observable retentionDays = 1;
  @observable untrustedSample = '<img src=x onerror=alert(1)>';

  nameInput!: HTMLInputElement;
  private nextId = 3;

  addItem(event: Event): void {
    event.preventDefault();
    const raw = this.nameInput?.value.trim() ?? '';
    const name = raw || `webui-pkg-${this.nextId}`;
    const item: QueueItem = {
      id: `pkg-${this.nextId++}`,
      name,
      author: this.ownerName,
      version: `3.7.${this.nextId}`,
    };
    this.items = [...this.items, item];
    this.itemCount = this.items.length;
    if (this.nameInput) {
      this.nameInput.value = '';
    }
  }

  removeItem(event: Event): void {
    const target = event.currentTarget;
    if (!(target instanceof HTMLElement)) return;
    const id = target.dataset['id'];
    if (!id) return;
    this.items = this.items.filter(item => item.id !== id);
    this.itemCount = this.items.length;
  }

  clearQueue(): void {
    this.items = [];
    this.itemCount = 0;
  }

  switchChannel(): void {
    const index = CHANNELS.indexOf(this.activeChannel as (typeof CHANNELS)[number]);
    this.activeChannel = CHANNELS[(index + 1) % CHANNELS.length];
  }

  toggleDetails(): void {
    this.detailsOpen = !this.detailsOpen;
  }

  extendRetention(): void {
    this.retentionDays += 1;
  }
}

ReleaseQueue.define('release-queue');
