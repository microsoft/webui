// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { WebUIElement, observable } from '@microsoft/webui-framework';

startRuntime();

export class TestTrustedTypes extends WebUIElement {
  @observable rawHtml!: string;
  @observable count!: number;
  @observable show!: boolean;
  @observable items!: string[];
}

TestTrustedTypes.define('test-trusted-types');
