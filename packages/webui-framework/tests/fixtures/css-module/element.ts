// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { moduleStyles } from '@microsoft/webui-framework/styles/module.js';
import { WebUIElement } from '@microsoft/webui-framework';

startRuntime({ styles: moduleStyles });

export class TestModuleHost extends WebUIElement {
  spawnChild(): void {
    const slot = (this.shadowRoot ?? this).querySelector('.slot');
    if (!(slot instanceof HTMLDivElement)) {
      throw new Error('Missing .slot container');
    }
    if (!slot.querySelector('test-module-child')) {
      slot.appendChild(document.createElement('test-module-child'));
    }
  }
}

export class TestModuleChild extends WebUIElement {}

TestModuleHost.define('test-module-host');
TestModuleChild.define('test-module-child');
