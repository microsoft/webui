// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { WebUIElement, observable } from '@microsoft/webui-framework';

startRuntime();

export class TestItemList extends WebUIElement {
  @observable items: Array<{ name: string }> = [];
}

/** Child component with a conditional block driven by a complex :data property. */
export class TestCondChild extends WebUIElement {
  @observable data: { showHeader?: boolean; label?: string } = {};
}

export class TestItemHost extends WebUIElement {
  @observable sourceItems: Array<{ name: string }> = [
    { name: 'Alpha' },
    { name: 'Beta' },
    { name: 'Gamma' },
  ];

  @observable condData = { showHeader: true, label: 'Hello' };
  @observable delayedItems: Array<{ name: string }> = [
    { name: 'Alpha' },
    { name: 'Beta' },
    { name: 'Gamma' },
  ];

  replaceItems(): void {
    this.sourceItems = [{ name: 'One' }, { name: 'Two' }];
  }

  clearItems(): void {
    this.sourceItems = [];
  }

  hideCondHeader(): void {
    this.condData = { ...this.condData, showHeader: false };
  }
}

class TestDelayedPropChild extends WebUIElement {
  @observable items: Array<{ name: string }> = [];
}

const defineTestItemHost = (): void => TestItemHost.define('test-item-host');
const defineTestItemList = (): void => TestItemList.define('test-item-list');
const defineTestCondChild = (): void => TestCondChild.define('test-cond-child');

const hydratedHost = document.querySelector('#host') as TestItemHost | null;
if (!hydratedHost) {
  throw new Error('Complex-property test host is unavailable.');
}

const definitionOrder = new URL(window.location.href).searchParams.get(
  'definitionOrder',
);
if (definitionOrder === 'parent-first') {
  defineTestItemHost();
  defineTestItemList();
  defineTestCondChild();
} else if (definitionOrder === 'detached-defined-child') {
  // WebKit skips upgrading Declarative Shadow DOM descendants after
  // remove()/append() when no custom element has been defined in the document
  // yet. Prime the registry with an unrelated tag so test-item-host and its
  // children still exercise the defined-but-detached unupgraded path on WebKit.
  if (!customElements.get('test-registry-primer')) {
    customElements.define('test-registry-primer', class extends HTMLElement {});
  }
  hydratedHost.remove();
  defineTestItemList();
  defineTestCondChild();
  defineTestItemHost();
  document.body.append(hydratedHost);
} else {
  defineTestItemList();
  defineTestCondChild();
  defineTestItemHost();
}

hydratedHost.delayedItems = [
  { name: 'Late Alpha' },
  { name: 'Late Beta' },
];

queueMicrotask(() => {
  TestDelayedPropChild.define('test-delayed-prop-child');
});
