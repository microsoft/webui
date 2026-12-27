// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { inlineStyles } from '@microsoft/webui-framework/styles/style.js';
import * as aotRuntime from '@microsoft/webui-framework/aot-runtime.js';
import { attr, observable, WebUIElement } from '@microsoft/webui-framework';
import { renderCompletion, whenRendered } from '@microsoft/webui-framework/render-completion.js';
import { whenHydrated } from '@microsoft/webui-framework/hydration.js';

/** The document readiness each time the search region's script loader ran. */
const imports: DocumentReadyState[] = [];
// Records the loader's timing and declares the fixture's lazy component.
(aotRuntime as {
  _rls?: (scripts: Readonly<Record<string, readonly (() => Promise<unknown>)[]>>) => void;
})._rls?.({
  'test-lazy-search::lazy:@0': [() => {
    imports.push(document.readyState);
    if (!customElements.get('test-lazy-search-chip')) {
      customElements.define('test-lazy-search-chip', class extends HTMLElement {});
    }
    return Promise.resolve();
  }],
});

startRuntime({ styles: inlineStyles, renderCompletion });

export class LazyOwner extends WebUIElement {
  @attr label = '';
  @attr({ mode: 'boolean' }) opened = false;
  @observable message = '';
  @observable count = 0;
  @observable items: { id: string; label: string }[] = [];
  @observable expanded = false;
  @observable advanced = false;
  @observable single = false;
  @observable loading = false;
  @observable error = '';
  @observable chosen = '';
  inputEl!: HTMLInputElement;
  singleEl?: HTMLInputElement;
  private generation = 0;
  private request: AbortController | undefined;

  constructor() {
    super();
    // `open()` shows load failures in `.error`, so the runtime does not report them.
    this.addEventListener('lazyerror', event => event.preventDefault());
  }

  /** Fetch application state and activate the body; the framework loads its pack. */
  async open(): Promise<void> {
    const generation = ++this.generation;
    this.request?.abort();
    const controller = new AbortController();
    this.request = controller;
    this.loading = true;
    this.error = '';
    const query = new URLSearchParams(window.location.search);
    query.set('owner', this.localName);
    try {
      const response = await fetch(`/lazy-ui/state?${query}`, { signal: controller.signal });
      if (!response.ok) throw new Error(`could not load lazy state (${response.status})`);
      const state = await response.json() as Record<string, unknown>;
      if (generation !== this.generation || controller.signal.aborted) return;
      this.setState(state);
      this.opened = true;
      await this.$whenRendered();
    } catch (error) {
      if (generation === this.generation && !controller.signal.aborted) {
        this.opened = false;
        this.error = String(error);
      }
    } finally {
      if (generation === this.generation) this.loading = false;
    }
  }

  close(): void {
    this.generation++;
    this.request?.abort();
    this.request = undefined;
    this.opened = false;
    this.loading = false;
    this.message = '';
    this.items = [];
    this.chosen = '';
  }

  increment(): void { this.count++; }
  pick(id: string): void { this.chosen = id; }
}

export class LazyShadow extends LazyOwner {}
export class LazyLight extends LazyOwner {}
export class LazyDialog extends LazyOwner {
  dialogEl!: HTMLDialogElement;

  override hydratedCallback(): void {
    if (this.opened && !this.dialogEl.open) this.dialogEl.showModal();
  }

  override async open(): Promise<void> {
    if (!this.dialogEl.open) this.dialogEl.showModal();
    await super.open();
  }

  override close(): void {
    super.close();
    this.dialogEl.close();
  }

  onNativeClosed(): void {
    if (this.opened || this.loading) super.close();
  }
}
LazyShadow.define('test-lazy-shadow');
LazyLight.define('test-lazy-light');
LazyDialog.define('test-lazy-dialog');

export class LazySearch extends WebUIElement {
  @observable suggesting = false;

  suggest(): void { this.suggesting = true; }
}
LazySearch.define('test-lazy-search');

declare global {
  interface Window {
    __lazyFixture: {
      collect(): number;
      registered(owner: string, ordinal?: number): boolean;
      packUrl(owner: string, ordinal?: number): string;
      inventory(): string;
      track(owner: string): void;
      retained(): boolean;
      imports(): DocumentReadyState[];
      whenRendered(element: Element): Promise<void>;
      whenHydrated<T = void>(element: Element, cb?: () => T): Promise<Awaited<T> | undefined | void>;
      registerLazyScripts(map: Readonly<Record<string, readonly (() => Promise<unknown>)[]>>): void;
    };
  }
}
let observed: WeakRef<object> | undefined;
window.__lazyFixture = {
  collect: () => 0,
  registered: (owner, ordinal = 0) => aotRuntime._glz(`${owner}::lazy:@${ordinal}`) !== undefined,
  packUrl: () => '',
  inventory: () => window.__webui?.styleInventory ?? '',
  track(owner) {
    const host = document.querySelector(owner);
    const body = (host?.shadowRoot ?? host)?.querySelector('.lazy-body');
    if (!body) throw new Error('The observed lazy body must be mounted.');
    observed = new WeakRef(body);
  },
  retained: () => observed?.deref() !== undefined,
  imports: () => [...imports],
  whenRendered: element => whenRendered(element),
  whenHydrated: (element, cb) => whenHydrated(element, cb),
  registerLazyScripts: map => { aotRuntime._rls(map); },
};
