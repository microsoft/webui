// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { inlineStyles } from '@microsoft/webui-framework/styles/style.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';
import { WebUIElement, observable } from '@microsoft/webui-framework';

startRuntime({ styles: inlineStyles, renderCompletion });

export class TestLightDom extends WebUIElement {
  @observable greeting = 'Hello';
  @observable name = 'World';

  spawnChild(): void {
    const container = this.querySelector('.client-children');
    if (container) {
      container.appendChild(document.createElement('test-light-child'));
    }
  }
}

export class TestLightChild extends WebUIElement {
  @observable afterText = 'After';
  @observable afterLabel = 'After fallback';
  @observable clicks = 0;

  bump(): void {
    this.clicks += 1;
  }
}

export class TestShadowOptIn extends WebUIElement {}

export class TestShadowLightChild extends WebUIElement {}

TestLightDom.define('test-light-dom');
TestLightChild.define('test-light-child');
TestShadowOptIn.define('test-shadow-opt-in');
TestShadowLightChild.define('test-shadow-light-child');
