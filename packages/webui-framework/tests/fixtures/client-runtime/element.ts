// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { inlineStyles } from '@microsoft/webui-framework/styles/style.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';
import { _clf, _cn, _ft, _hs, _pt, _reg, _rs, _s, _ssi, _vw } from '@microsoft/webui-framework/aot-runtime.js';
import type { AotComponentSpec, AotHost, AotScope, AotView } from '@microsoft/webui-framework/aot-runtime.js';
import { registerComponentStyles } from '../../../src/element/style-catalog.js';
import { WebUIElement, attr, observable } from '@microsoft/webui-framework';

startRuntime({ styles: inlineStyles, renderCompletion });

const noopPatch = (): void => {};

function makeSpanSpec(html: string, options: { th?: 1; sd?: 1; label?: boolean } = {}): AotComponentSpec {
  const box = { h: html };
  const layout = [3, 1];
  const patch = options.label
    ? (h: AotHost, v: AotView, s: AotScope | undefined, k: string | undefined, rk: boolean): void => {
        if (k === void 0 || k === 'label') {
          if (!rk || _hs(h, s, 'label')) _pt(v.t[0] as Text, _s(_rs(h, s, 'label')));
        }
      }
    : noopPatch;
  return {
    r: {
      h: box,
      m(h: AotHost, s: AotScope | undefined, pr: AotView | undefined, ct: (ParentNode & Node) | null) {
        const frag = _clf(box, h.ownerDocument, ct, 1);
        const view = _vw(frag, s, pr, options.label ? 1 : 0, 0, 0, patch);
        if (options.label) {
          const span = frag.firstElementChild;
          if (span) span.insertBefore(view.t[0] = h.ownerDocument.createTextNode(''), span.firstChild);
        }
        view.n = _cn(frag);
        patch(h, view, s, void 0, false);
        return view;
      },
      y(h: AotHost, rt: Node, s: AotScope | undefined) {
        const view = _vw(rt as ParentNode & Node, s, void 0, options.label ? 1 : 0, 0, 0, patch);
        if (options.label) {
          const si = _ssi(layout, rt, 1, rt.firstChild, null);
          if (si.e[1]) view.t[0] = _ft(si.e[1]);
        }
        return view;
      },
      p: patch,
    },
    ...(options.sd ? { sd: 1 as const } : {}),
    ...(options.th ? { th: 1 as const } : {}),
    ...(options.label ? { tr: ['label'], ta: ['label'], dk: ['label'] } : {}),
  };
}

const templates: Record<string, AotComponentSpec> = {
  'test-runtime-life': makeSpanSpec('<span></span>', { th: 1, label: true }),
  'test-runtime-effects': makeSpanSpec('<span></span>', { th: 1 }),
  'test-runtime-throw': makeSpanSpec('<span></span>', { th: 1 }),
  'test-runtime-immediate': makeSpanSpec('<span></span>'),
  'test-runtime-static-shadow': makeSpanSpec('<span>Ready</span>', { sd: 1 }),
  'test-runtime-custom-finalizer': makeSpanSpec('<span>Ready</span>', { sd: 1 }),
  'test-runtime-symmetric': makeSpanSpec('<span>Sym</span>'),
  'test-runtime-symmetric-sub': makeSpanSpec('<span>SymSub</span>'),
};

export class TestRuntimeLife extends WebUIElement {
  @observable count = 0;
  hydratedCalls = 0;
  propertyCalls: { oldValue: unknown; value: number; connected: boolean }[] = [];
  attributeChanges: string[] = [];

  countChanged(oldValue: unknown, value: number): void {
    this.propertyCalls.push({ oldValue, value, connected: this.isConnected });
  }

  protected override hydratedCallback(): void {
    this.hydratedCalls++;
  }

  override attributeChangedCallback(
    name: string,
    oldValue: string | null,
    newValue: string | null,
  ): void {
    super.attributeChangedCallback(name, oldValue, newValue);
    this.attributeChanges.push(name);
  }
}

export class TestRuntimeEffects extends WebUIElement {
  @observable a = 0;
  @observable b = 0;
  @attr label = 'default';
  calls: (
    | { name: 'a' | 'b'; oldValue: number | undefined; value: number; connected: boolean }
    | { name: 'hydrated'; connected: boolean }
  )[] = [];
  onAChange?: (oldValue: number | undefined, value: number) => void;

  aChanged(oldValue: number | undefined, value: number): void {
    this.calls.push({ name: 'a', oldValue, value, connected: this.isConnected });
    this.onAChange?.(oldValue, value);
  }

  bChanged(oldValue: number | undefined, value: number): void {
    this.calls.push({ name: 'b', oldValue, value, connected: this.isConnected });
  }

  protected override hydratedCallback(): void {
    this.calls.push({ name: 'hydrated', connected: this.isConnected });
  }
}

export class TestRuntimeThrow extends WebUIElement {
  hydratedCalls = 0;

  protected override hydratedCallback(): void {
    this.hydratedCalls++;
    throw new Error('expected hydratedCallback failure');
  }
}

export class TestRuntimeImmediate extends WebUIElement {
}

export class TestRuntimeStaticShadow extends WebUIElement {
  @attr label = 'initial';
  styleDuringReflection = '';
  hydratedCalls = 0;
  reflectedContent: string | null | undefined;

  override attributeChangedCallback(name: string, before: string | null, after: string | null): void {
    super.attributeChangedCallback(name, before, after);
    if (name === 'label' && this.hydratedCalls === 0 && this.shadowRoot) {
      const sheet = this.shadowRoot.adoptedStyleSheets[0];
      this.styleDuringReflection = sheet
        ? Array.from(sheet.cssRules, rule => rule.cssText).join('')
        : this.shadowRoot.querySelector('style')?.textContent ?? '';
      this.reflectedContent = this.shadowRoot.querySelector('span')?.textContent;
    }
  }

  protected override hydratedCallback(): void {
    this.hydratedCalls++;
    this.shadowRoot!.querySelector('span')!.setAttribute('data-hydrated', '');
  }
}

class TestRuntimeCustomFinalizer extends WebUIElement {
  protected override hydratedCallback(): void {
    this.shadowRoot!.querySelector('span')!.setAttribute('data-finalized', '');
  }
}

export class TestRuntimeSymmetric extends WebUIElement {
  log: string[] = [];
  pings = 0;
  signals: AbortSignal[] = [];
  removeOnUnmount = false;

  protected override hydratedCallback(): void {
    this.log.push('hydrated');
  }

  protected override mountedCallback(): () => void {
    const id = this.signals.length + 1;
    const sig = this.$signal;
    this.signals.push(sig);
    sig.addEventListener('abort', () => this.log.push(`abort:${id}`));
    window.addEventListener('webui-sym-ping', () => { this.pings++; }, { signal: sig });
    this.log.push(`mount:${id}`);
    return () => { this.log.push(`cleanup:${id}`); };
  }

  protected override unmountedCallback(): void {
    this.log.push(`unmount:sigAborted=${this.$signal.aborted}`);
    if (this.removeOnUnmount) {
      this.removeOnUnmount = false;
      this.remove();
    }
  }

  override connectedMoveCallback(): void {
    this.log.push(`move:sigAborted=${this.$signal.aborted}`);
    super.connectedMoveCallback();
  }
}

export class TestRuntimeSymmetricSub extends TestRuntimeSymmetric {
  protected override mountedCallback(): () => void {
    this.log.push('sub:mount:before');
    const baseCleanup = super.mountedCallback();
    this.log.push('sub:mount:after');
    return () => {
      this.log.push('sub:cleanup');
      baseCleanup();
    };
  }

  protected override unmountedCallback(): void {
    this.log.push('sub:unmount');
    super.unmountedCallback();
  }

  override connectedMoveCallback(): void {
    this.log.push('sub:move');
    super.connectedMoveCallback();
  }
}

function registerTemplates(): void {
  _reg(templates);
}

const streaming = !!document.querySelector('meta[name="webui-streaming"][content="1"]');
const routerLate = !!document.querySelector('meta[name="webui-delivery-late"][content="1"]');
// Ordinary pages publish metadata synchronously; streaming and Router-late
// pages hold definitions until that same metadata registration arrives.
TestRuntimeImmediate.define('test-runtime-immediate');
if (!streaming && !routerLate) {
  registerTemplates();
}

TestRuntimeLife.define('test-runtime-life');
TestRuntimeEffects.define('test-runtime-effects');
TestRuntimeThrow.define('test-runtime-throw');

if (!streaming && !routerLate) {
  registerComponentStyles({
    version: 1,
    strategy: 'style',
    resources: { 'test-runtime-static-shadow': { kind: 'style', css: 'span{color:red}' } },
    closures: { 'test-runtime-static-shadow': ['test-runtime-static-shadow'] },
  });
  TestRuntimeStaticShadow.define('test-runtime-static-shadow');
  TestRuntimeCustomFinalizer.define('test-runtime-custom-finalizer');
  TestRuntimeSymmetric.define('test-runtime-symmetric');
  TestRuntimeSymmetricSub.define('test-runtime-symmetric-sub');
}

window.TestRuntimeLife = TestRuntimeLife;
window.TestRuntimeThrow = TestRuntimeThrow;
window.TestRuntimeImmediate = TestRuntimeImmediate;
window.registerClientRuntimeTemplates = registerTemplates;

declare global {
  interface Window {
    TestRuntimeLife: typeof TestRuntimeLife;
    TestRuntimeThrow: typeof TestRuntimeThrow;
    TestRuntimeImmediate: typeof TestRuntimeImmediate;
    registerClientRuntimeTemplates(): void;
  }
}
