// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { lightLinkStyles } from '@microsoft/webui-framework/styles/light-link.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { _glz, _r1, _stb } from '@microsoft/webui-framework/aot-runtime.js';
import { observable, WebUIElement } from '@microsoft/webui-framework';

const lightOnly = new URLSearchParams(location.search).get('mode') === 'light-link';

startRuntime({
  styles: lightOnly ? lightLinkStyles : linkStyles,
  staticHosts,
  renderCompletion,
});
(window as unknown as { __lazyLoaded(id: string): boolean }).__lazyLoaded =
  id => _glz(id) !== undefined;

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
  const cardBox = { h: '<p class="dynamic-light-card">Styled card</p>' };
  const brokenBox = { h: '<p class="broken-light-card">Broken card</p>' };
  _r1('test-light-link-card', { r: _stb(cardBox), bs: [cardBox] });
  _r1('test-light-link-broken', { r: _stb(brokenBox), bs: [brokenBox] });
  class LightLinkCard extends WebUIElement {}
  LightLinkCard.define('test-light-link-card');
  class LightLinkBroken extends WebUIElement {}
  LightLinkBroken.define('test-light-link-broken');
}
