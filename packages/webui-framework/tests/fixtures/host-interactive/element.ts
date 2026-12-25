// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { inlineStyles } from '@microsoft/webui-framework/styles/style.js';
import { WebUIElement, observable } from '@microsoft/webui-framework';

startRuntime({ styles: inlineStyles });

/**
 * A host-interactive component: the host element *is* the control. The shadow
 * tree holds only a `pointer-events: none` indicator, so real clicks and
 * keystrokes target the host and never enter the shadow tree.
 */
export class TestHostToggle extends WebUIElement {
  @observable checked = false;
  @observable activations = 0;
  @observable label = 'off';

  lastTarget = '';
  lastOrigin = '';

  private readonly internals = this.attachInternals();

  override connectedCallback(): void {
    super.connectedCallback();
    if (!this.hasAttribute('tabindex')) this.setAttribute('tabindex', '0');
    this.internals.role = 'checkbox';
    this.internals.ariaChecked = String(this.checked);
  }

  onActivate(e: MouseEvent): void {
    this.record(e);
  }

  onKeydown(e: KeyboardEvent): void {
    if (e.key !== 'Enter' && e.key !== ' ') return;
    e.preventDefault();
    this.record(e);
  }

  private record(e: Event): void {
    this.lastTarget = (e.target as HTMLElement)?.tagName ?? '';
    // Unlike `target`, `composedPath()[0]` is never retargeted, so it reports
    // where the event really originated.
    this.lastOrigin = (e.composedPath()[0] as HTMLElement)?.tagName ?? '';
    this.checked = !this.checked;
    this.activations += 1;
    this.label = this.checked ? 'on' : 'off';
    this.internals.ariaChecked = String(this.checked);
  }
}

TestHostToggle.define('test-host-toggle');
