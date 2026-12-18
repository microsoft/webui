// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { observable, WebUIElement } from '@microsoft/webui-framework';

export class TestLightShell extends WebUIElement {
  @observable appTitle = '';
  @observable footerText = '';
  @observable shellClicks = 0;

  bumpShell(): void {
    this.shellClicks += 1;
  }

  hydratedCallback(): void {
    const w = window as unknown as {
      __lightShellHydrateCount?: number;
      __lightTimeline?: Array<{ event: string; ms: number }>;
    };
    w.__lightShellHydrateCount = (w.__lightShellHydrateCount ?? 0) + 1;
    (w.__lightTimeline ??= []).push({ event: 'shell-hydrated', ms: performance.now() });
  }
}

TestLightShell.define('test-light-shell');
