// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { WebUIElement, observable } from '@microsoft/webui-framework';

startRuntime();

interface MultiRepeatItem {
  title: string;
  href: string;
  active: string;
}

export class TestMultiRepeat extends WebUIElement {
  @observable items: MultiRepeatItem[] = [
    { title: 'Alpha', href: '/alpha', active: 'true' },
    { title: 'Beta', href: '/beta', active: 'false' },
  ];
}

TestMultiRepeat.define('test-multi-repeat');
