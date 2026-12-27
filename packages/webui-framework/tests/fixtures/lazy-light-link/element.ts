// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { lightLinkStyles } from '@microsoft/webui-framework/styles/light-link.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { registerGeneratedLazyScripts } from '@microsoft/webui-framework/lazy.js';
import { observable, registerTemplateData, WebUIElement } from '@microsoft/webui-framework';

const lightOnly = new URLSearchParams(location.search).get('mode') === 'light-link';

registerGeneratedLazyScripts({
  'test-light-link-owner::lazy:@0': [],
  'test-light-link-owner::lazy:@1': [],
  'test-shadow-link-owner::lazy:@0': [],
}, {});
startRuntime({
  styles: lightOnly ? lightLinkStyles : linkStyles,
  staticHosts,
  renderCompletion,
});

export class LightLinkOwner extends WebUIElement {
  @observable open = false;
  @observable extra = 1;
  @observable showShadow = false;
}
LightLinkOwner.define('test-light-link-owner');

export class ShadowLinkOwner extends WebUIElement {
  @observable open = false;
}
ShadowLinkOwner.define('test-shadow-link-owner');

if (lightOnly) {
  registerTemplateData({
    'test-light-link-card': {
      v: 8,
      h: '<p class="dynamic-light-card">Styled card</p>',
    },
    'test-light-link-broken': {
      v: 8,
      h: '<p class="broken-light-card">Broken card</p>',
    },
  });
  class LightLinkCard extends WebUIElement {}
  LightLinkCard.define('test-light-link-card');
  class LightLinkBroken extends WebUIElement {}
  LightLinkBroken.define('test-light-link-broken');
}
