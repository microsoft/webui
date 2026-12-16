// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import '../../../src/virtual/fixed.js';
import '../../../src/virtual/grid.js';
import { startRuntime } from '../../../src/runtime.js';
import { WebUIElement, observable } from '../../../src/index.js';
import { FLUSH_UPDATES, REQUEST_UPDATE } from '../../../src/render-scheduler.js';
import { createStreamText, type StreamText } from '../../../src/stream-text.js';

interface Turn {
  id: string;
  author: { name: string };
  content: string;
}

interface Pair {
  id: string;
  term: string;
  def: string;
}

interface MutableRow {
  meta: { label: string };
}

declare global {
  interface Window {
    __connectOrder?: string[];
    __cardSetCounts?: Record<string, number>;
    __streamCtrl?: StreamText;
    __ssrTextNode?: Node | null;
  }
}

window.__connectOrder = [];
window.__cardSetCounts = {};

class TestConnectProbe extends HTMLElement {
  connectedCallback(): void {
    const id = this.getAttribute('data-id');
    if (id !== null) window.__connectOrder!.push(id);
  }
}
customElements.define('test-connect-probe', TestConnectProbe);

export class TestTurnCard extends WebUIElement {
  @observable turn: Turn = { id: '', author: { name: '' }, content: '' };

  turnChanged(_old: Turn, value: Turn): void {
    if (value?.id) {
      window.__cardSetCounts![value.id] = (window.__cardSetCounts![value.id] ?? 0) + 1;
    }
  }
}

export class TestForImmutableStream extends WebUIElement {
  @observable turns: Turn[] = [];
  @observable activeId = '';
  @observable pairs: Pair[] = [];
  @observable mutableRows: MutableRow[] = [];
  @observable vTheme = 'light';
  @observable vrows: Array<{ id: string; meta: { label: string } }> = [];
  @observable vcells: Array<{ id: string; meta: { label: string } }> = [];
  streamTarget!: HTMLParagraphElement;
  private stream?: StreamText;
  private savedTranscript = '';

  protected override hydratedCallback(): void {
    window.__ssrTextNode = this.streamTarget.firstChild;
    this.ensureStream();
  }

  override connectedCallback(): void {
    super.connectedCallback();
    if (this.streamTarget) this.ensureStream();
  }

  pushStreamChunk(delta: string): void {
    this.ensureStream().append(delta);
  }

  flushNow(): void {
    this[FLUSH_UPDATES]();
  }

  forceFullRefresh(): void {
    this[REQUEST_UPDATE]();
  }

  private ensureStream(): StreamText {
    const stream = (this.stream ??= createStreamText());
    if (this.isConnected && this.streamTarget && stream.node?.parentNode !== this.streamTarget) {
      const pending = stream.pending;
      stream.attach(this.streamTarget);
      if (this.savedTranscript && stream.node && !stream.node.data) {
        stream.reset(this.savedTranscript);
        if (pending) stream.append(pending);
      }
    }
    window.__streamCtrl = stream;
    return stream;
  }

  override disconnectedCallback(): void {
    if (this.stream) {
      this.savedTranscript = this.stream.finalize();
      this.stream.dispose();
    }
    super.disconnectedCallback();
  }
}

TestTurnCard.define('test-turn-card');
TestForImmutableStream.define('test-for-immutable-stream');
startRuntime();
