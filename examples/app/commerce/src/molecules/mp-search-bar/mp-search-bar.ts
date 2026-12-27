// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { WebUIElement, attr } from '@microsoft/webui-framework';
import { router } from '../../router.js';

export class MpSearchBar extends WebUIElement {
  @attr action = './search';
  @attr query = '';
  @attr placeholder = 'Search for products...';
  @attr variant = 'desktop';
  @attr label = 'Search for products';

  onInput(event: Event): void {
    const target = event.target;
    if (target instanceof HTMLInputElement) {
      this.query = target.value;
    }
  }

  onSubmit(event: SubmitEvent): void {
    event.preventDefault();

    const form = event.currentTarget instanceof HTMLFormElement ? event.currentTarget : null;
    const input = form?.querySelector<HTMLInputElement>('input[name="q"]');
    const query = (input ? input.value : this.query).trim();
    this.query = query;

    const url = new URL(this.action, window.location.origin);
    if (query) {
      url.searchParams.set('q', query);
    }

    router.navigate(`${url.pathname}${url.search}`);
  }
}

MpSearchBar.define('mp-search-bar');
