// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { WebUIElement, observable } from '@microsoft/webui-framework';

startRuntime();

export class TestBindingIndex extends WebUIElement {
  @observable record = { first: 'Ada', last: 'Lovelace', active: true, allowed: true };
  @observable suffix = 'initial';
  @observable marker = 'Visible';
  @observable items = [{ label: 'one' }, { label: 'two' }];
  @observable locals = [{ first: 'Local', last: 'record' }];
  private externalRaw = { first: 'External', last: 'initial' };
  external = { first: 'External', last: 'initial' };
  private extraRaw = 'outside';
  reads: Record<string, number> = {};
  callbacks: string[] = [];
  reenter = false;
  private recordRaw = { first: 'Ada', last: 'Lovelace', active: true, allowed: true };
  private tracking = false;

  private bump(key: string): void {
    if (this.tracking) this.reads[key] = (this.reads[key] ?? 0) + 1;
  }

  private wrapObj<T extends Record<string, unknown>>(prefix: string, raw: T): T {
    const out = {} as T;
    for (const k of Object.keys(raw)) {
      Object.defineProperty(out, k, {
        enumerable: true,
        get: () => {
          this.bump(`${prefix}.${k}`);
          return raw[k];
        },
        set: (v: unknown) => {
          (raw as Record<string, unknown>)[k] = v;
        },
      });
    }
    return out;
  }

  get extra(): string {
    this.bump('extra');
    return this.extraRaw;
  }

  set extra(v: string) {
    this.extraRaw = v;
  }

  protected override hydratedCallback(): void {
    const proto = TestBindingIndex.prototype;
    for (const name of ['suffix', 'marker', 'locals'] as const) {
      const desc = Object.getOwnPropertyDescriptor(proto, name);
      if (!desc?.get || !desc.set) continue;
      Object.defineProperty(this, name, {
        configurable: true,
        get: () => {
          this.bump(name);
          return desc.get!.call(this);
        },
        set: (v: unknown) => {
          desc.set!.call(this, v);
        },
      });
    }
    const self = this as unknown as Record<string, unknown>;
    this.recordRaw = { ...(self['_record'] as typeof this.recordRaw) };
    self['_record'] = this.wrapObj('record', this.recordRaw);
    this.externalRaw = { ...this.external };
    this.external = this.wrapObj('external', this.externalRaw);
    const wrappedItems = (self['_items'] as Array<{ label: string }>).map(it => this.wrapObj('item', { ...it }));
    self['_locals'] = (self['_locals'] as Array<{ first: string; last: string }>).map(it => this.wrapObj('record', { ...it }));
    this.items = wrappedItems;
    this.$flush();
    this.reads = {};
    this.tracking = true;
  }

  recordChanged(): void {
    this.callbacks.push('record');
    if (this.reenter) this.suffix = 'reviewed';
  }

  suffixChanged(): void {
    this.callbacks.push('suffix');
    this.externalRaw.last = (this as unknown as { _suffix: string })._suffix;
  }

  rename(): void {
    this.reads = {};
    this.callbacks = [];
    this.externalRaw.last = 'updated';
    this.recordRaw = { ...this.recordRaw, first: 'Grace', last: 'Hopper' };
    this.record = this.wrapObj('record', this.recordRaw);
  }

  changeSuffix(): void {
    this.reads = {};
    this.callbacks = [];
    this.suffix = 'updated';
  }

  renameReentrant(): void {
    this.reenter = true;
    this.rename();
  }

  changeLocals(): void {
    this.reads = {};
    this.callbacks = [];
    this.locals = [this.wrapObj('record', { first: 'Changed', last: 'local' })];
  }
}

TestBindingIndex.define('test-binding-index');
