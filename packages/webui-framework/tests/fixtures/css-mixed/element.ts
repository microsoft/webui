// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { inlineStyles } from '@microsoft/webui-framework/styles/style.js';
import { moduleStyles } from '@microsoft/webui-framework/styles/module.js';
import { registerGeneratedLazyScripts } from '@microsoft/webui-framework/lazy.js';
import { WebUIElement, observable } from '@microsoft/webui-framework';

registerGeneratedLazyScripts({
  'mix-controller::lazy:@0': [],
  'mix-shadow-host::lazy:@0': [],
  'mix-shadow-host::lazy:@1': [],
}, {});
startRuntime({ styles: [linkStyles, inlineStyles, moduleStyles] });

export class MixController extends WebUIElement {
  @observable showLateStyle = false;

  mountLateStyle(): void {
    this.showLateStyle = true;
  }
}

export class MixShadowHost extends WebUIElement {
  @observable showEarlyLink = false;
  @observable showLaterStyle = false;

  mountEarlyLink(): void {
    this.showEarlyLink = true;
  }

  mountLaterStyle(): void {
    this.showLaterStyle = true;
  }
}

export class MixModFirst extends WebUIElement {}
export class MixLinkSecond extends WebUIElement {}
export class MixModTrail extends WebUIElement {}
export class MixLateStyle extends WebUIElement {}
export class MixEarlyLink extends WebUIElement {}
export class MixLaterStyle extends WebUIElement {}

MixModFirst.define('mix-mod-first');
MixLinkSecond.define('mix-link-second');
MixModTrail.define('mix-mod-trail');
MixLateStyle.define('mix-late-style');
MixEarlyLink.define('mix-early-link');
MixLaterStyle.define('mix-later-style');
MixController.define('mix-controller');
MixShadowHost.define('mix-shadow-host');
