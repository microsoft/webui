// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

// Intentionally omits `@microsoft/webui-framework/virtual/*` to verify safe fallback.
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';
import { WebUIElement, observable } from '@microsoft/webui-framework';

startRuntime({ styles: linkStyles, renderCompletion });

export class TestVirtualFallback extends WebUIElement {
  @observable fallbackItems: Array<{ id: string; label: string }> = [];
  @observable ordinaryItems: Array<{ id: string; label: string }> = [];
  @observable tailItems: Array<{ id: string; label: string }> = [];
}
TestVirtualFallback.define('test-virtual-fallback');
