// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '../../../src/runtime.js';
import { linkStyles } from '../../../src/styles/link.js';
import { staticHosts } from '../../../src/static-hosts.js';
import {
  installInteractionHydration,
  isInteractionReplay,
} from '../../../src/interaction-hydration.js';
import { WebUIElement } from '../../../src/index.js';

startRuntime({ styles: linkStyles, staticHosts });

class TestInteraction extends WebUIElement {}

const root = document.querySelector('[data-webui-interaction]');
if (!root) throw new Error('interaction hydration fixture root is missing');

let releaseHydration!: () => void;
const hydrationPending = new Promise<void>((resolve) => {
  releaseHydration = resolve;
});
const state = {
  appClicks: 0,
  documentCaptureReplays: [] as boolean[],
  loadCount: 0,
  replayed: false,
  targetId: '',
};

declare global {
  interface Window {
    interactionFixture: typeof state;
    releaseInteractionHydration(): void;
  }
}

window.interactionFixture = state;
window.releaseInteractionHydration = releaseHydration;

document.addEventListener('click', (event) => {
  const target = event.composedPath()[0];
  const replay = isInteractionReplay(event);
  if (
    target instanceof Element
    && target.id === 'blocked-link'
    && !replay
  ) {
    event.preventDefault();
  }
  state.documentCaptureReplays.push(replay);
}, true);

installInteractionHydration({
  load: async () => {
    state.loadCount++;
    await hydrationPending;
    root.addEventListener('click', (event) => {
      const target = event.composedPath()[0];
      state.appClicks++;
      state.replayed = isInteractionReplay(event);
      state.targetId = target instanceof Element ? target.id : '';
    });
    TestInteraction.define('test-interaction');
  },
});
