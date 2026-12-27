// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime, trustedTypesPolicy, type TrustedTypesInstaller } from '@microsoft/webui-framework/runtime.js';
import { WebUIElement, observable } from '@microsoft/webui-framework';

const mode = new URLSearchParams(location.search).get('ttPolicy');
let trustedTypes: TrustedTypesInstaller | undefined;
if (mode === 'custom-host') {
  trustedTypes = trustedTypesPolicy('custom-host');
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
    trustedTypes = trustedTypesPolicy(tt.createPolicy('precreated-host', {
      createHTML: input => input,
      createScript: input => input,
    }));
  }
}

startRuntime({ trustedTypes });

export class TestTrustedTypes extends WebUIElement {
  @observable rawHtml!: string;
  @observable count!: number;
  @observable show!: boolean;
  @observable items!: string[];
}

TestTrustedTypes.define('test-trusted-types');
