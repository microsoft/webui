// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '../../../src/runtime.js';
import { lightLinkStyles } from '../../../src/styles/light-link.js';
import { renderCompletion } from '../../../src/render-completion-entry.js';
import { WebUIElement, observable } from '../../../src/index.js';

startRuntime({ styles: lightLinkStyles, renderCompletion });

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
