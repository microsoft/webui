// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

// Intentionally omits `@microsoft/webui-framework/virtual/*` to verify safe fallback.
import { startRuntime } from '../../../src/runtime.js';
import { linkStyles } from '../../../src/styles/link.js';
import { renderCompletion } from '../../../src/render-completion-entry.js';
import { WebUIElement, observable } from '../../../src/index.js';

startRuntime({ styles: linkStyles, renderCompletion });

export class TestVirtualFallback extends WebUIElement {
  @observable fallbackItems: Array<{ id: string; label: string }> = [];
  @observable ordinaryItems: Array<{ id: string; label: string }> = [];
  @observable tailItems: Array<{ id: string; label: string }> = [];
}
TestVirtualFallback.define('test-virtual-fallback');
