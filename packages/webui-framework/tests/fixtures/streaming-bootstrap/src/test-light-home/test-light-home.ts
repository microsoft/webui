// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { observable, WebUIElement } from '@microsoft/webui-framework';

export class TestLightHome extends WebUIElement {
  @observable heading = '';
  @observable labelA = 'Widget A';
  @observable labelB = 'Widget B';
  @observable noteText = '';
  @observable tailText = '';
  @observable pageClicks = 0;
  @observable noteClicks = 0;

  bumpPage(): void {
    this.pageClicks += 1;
  }

  bumpNote(): void {
    this.noteClicks += 1;
  }

  hydratedCallback(): void {
    const w = window as unknown as {
      __lightHomeHydrateCount?: number;
      __lightTimeline?: Array<{ event: string; ms: number }>;
    };
    w.__lightHomeHydrateCount = (w.__lightHomeHydrateCount ?? 0) + 1;
    (w.__lightTimeline ??= []).push({ event: 'home-hydrated', ms: performance.now() });
  }
}

TestLightHome.define('test-light-home');
