// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { WebUIElement, observable, setTrustedTypesPolicy } from '@microsoft/webui-framework';

const mode = new URLSearchParams(location.search).get('ttPolicy');
if (mode === 'custom-host') {
  setTrustedTypesPolicy('custom-host');
} else if (mode === 'precreated') {
  const tt = (window as Window & {
    trustedTypes?: {
      createPolicy(name: string, rules: {
        createHTML(input: string): string;
        createScript(input: string): string;
      }): { createHTML(input: string): unknown; createScript(input: string): unknown };
    };
  }).trustedTypes;
  if (tt) {
    setTrustedTypesPolicy(tt.createPolicy('precreated-host', {
      createHTML: input => input,
      createScript: input => input,
    }));
  }
}

startRuntime();

export class TestTrustedTypes extends WebUIElement {
  @observable rawHtml!: string;
  @observable count!: number;
  @observable show!: boolean;
  @observable items!: string[];
}

TestTrustedTypes.define('test-trusted-types');
