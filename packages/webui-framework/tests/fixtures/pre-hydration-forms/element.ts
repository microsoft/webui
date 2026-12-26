// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { observable, WebUIElement } from '@microsoft/webui-framework';
import { aotRegistry } from '@microsoft/webui-framework/aot-runtime.js';
import { startRuntime } from '@microsoft/webui-framework/runtime.js';

(window as unknown as { __aotFc?: (tag: string) => number | undefined }).__aotFc = (tag: string) =>
  aotRegistry.get(tag)?.fc ? 1 : undefined;
import '@microsoft/webui-framework/lazy-hydration.js';
import { installInteractionHydration } from '@microsoft/webui-framework/interaction-hydration.js';

export class TestStaticCard extends WebUIElement {
  @observable title = '';
  pings = 0;
  ping(): void {
    this.pings++;
  }
}

export class TestInteractionForm extends WebUIElement {
  @observable query = '';
  @observable note = '';
  @observable commitText = '';
  lastQueryInput: { isInputEvent: boolean; data: string | null; inputType: string; isComposing: boolean } | null = null;

  onQueryInput(e: Event): void {
    this.query = (e.currentTarget as HTMLInputElement).value;
    const isInputEvent = typeof InputEvent !== 'undefined' && e instanceof InputEvent;
    this.lastQueryInput = {
      isInputEvent,
      data: isInputEvent ? e.data : null,
      inputType: isInputEvent ? e.inputType : '',
      isComposing: isInputEvent ? e.isComposing : false,
    };
  }

  onNoteInput(e: Event): void {
    this.note = (e.currentTarget as HTMLTextAreaElement).value;
  }

  onCommitChange(e: Event): void {
    this.commitText = (e.currentTarget as HTMLInputElement).value;
  }

  resetAll(): void {
    this.query = 'Reset query';
    this.note = 'Reset note';
  }
}

export class TestLazyForm extends WebUIElement {
  @observable query = '';
  @observable note = '';
  @observable agree = false;
  @observable plans: string[] = [];
  @observable plan = '';
  @observable untouchedPlan = '';
  @observable extPlan = '';
  @observable roles: Array<{ value: string; label: string }> = [];
  @observable role = '';
  @observable sizeTwoRole = '';
  @observable groupedRole = '';
  @observable disabledRole = '';
  @observable status = '';

  onQueryInput(e: Event): void {
    this.query = (e.currentTarget as HTMLInputElement).value;
  }

  onNoteInput(e: Event): void {
    this.note = (e.currentTarget as HTMLTextAreaElement).value;
  }

  onAgreeChange(e: Event): void {
    this.agree = (e.currentTarget as HTMLInputElement).checked;
  }

  onPlanChange(e: Event): void {
    this.plan = (e.currentTarget as HTMLInputElement).value;
  }

  onRoleChange(e: Event): void {
    this.role = (e.currentTarget as HTMLSelectElement).value;
  }

  applyReactive(): void {
    this.query = 'Updated query';
    this.note = 'Updated note';
    this.agree = true;
    this.plan = 'free';
    this.extPlan = 'free';
    this.role = 'viewer';
    this.status = 'reactive-applied';
  }
}

let releaseInteraction!: () => void;
const interactionGate = new Promise<void>((resolve) => {
  releaseInteraction = resolve;
});

declare global {
  interface Window {
    releaseFormInteraction(): void;
  }
}

window.releaseFormInteraction = releaseInteraction;

TestStaticCard.define('test-static-card');
TestLazyForm.define('test-lazy-form');
startRuntime();

const ixRoot = document.getElementById('interaction-form');
if (!ixRoot) throw new Error('interaction-form root is missing');

installInteractionHydration({
  root: ixRoot,
  load: async () => {
    await interactionGate;
    TestInteractionForm.define('test-interaction-form');
  },
});
