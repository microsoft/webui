// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { describe, test } from 'node:test';

/**
 * Node unit tests for opt-in `@microsoft/webui-framework/form.js` (`WebUIFormElement`).
 *
 * Installs minimal DOM / `ElementInternals` / `CustomStateSet` shims before
 * importing `form.js`, matching the pattern used by `element.test.ts`.
 */

interface RecordedFormValue {
  value: File | string | FormData | null;
  state: File | string | FormData | null | undefined;
  arity: number;
}

interface RecordedValidity {
  flags: ValidityStateFlags;
  message: string | undefined;
  anchor: HTMLElement | undefined;
  arity: number;
}

class FakeCustomStateSet {
  private readonly items = new Set<string>();
  add(value: string): this {
    this.items.add(value);
    return this;
  }
  delete(value: string): boolean {
    return this.items.delete(value);
  }
  has(value: string): boolean {
    return this.items.has(value);
  }
  get size(): number {
    return this.items.size;
  }
}

class FakeValidityState {
  private flags: ValidityStateFlags = {};

  update(flags: ValidityStateFlags): void {
    this.flags = { ...flags };
  }

  get valueMissing(): boolean { return Boolean(this.flags.valueMissing); }
  get typeMismatch(): boolean { return Boolean(this.flags.typeMismatch); }
  get patternMismatch(): boolean { return Boolean(this.flags.patternMismatch); }
  get tooLong(): boolean { return Boolean(this.flags.tooLong); }
  get tooShort(): boolean { return Boolean(this.flags.tooShort); }
  get rangeUnderflow(): boolean { return Boolean(this.flags.rangeUnderflow); }
  get rangeOverflow(): boolean { return Boolean(this.flags.rangeOverflow); }
  get stepMismatch(): boolean { return Boolean(this.flags.stepMismatch); }
  get badInput(): boolean { return Boolean(this.flags.badInput); }
  get customError(): boolean { return Boolean(this.flags.customError); }
  get valid(): boolean {
    return !(
      this.valueMissing ||
      this.typeMismatch ||
      this.patternMismatch ||
      this.tooLong ||
      this.tooShort ||
      this.rangeUnderflow ||
      this.rangeOverflow ||
      this.stepMismatch ||
      this.badInput ||
      this.customError
    );
  }
}

interface FakeEvent {
  type: string;
  target?: unknown;
  relatedTarget?: unknown;
  eventPhase?: number;
  defaultPrevented: boolean;
  immediatePropagationStopped?: boolean;
  preventDefault(): void;
  stopImmediatePropagation(): void;
}

function createFakeEvent(type: string, target?: unknown, relatedTarget?: unknown): FakeEvent {
  const event: FakeEvent = {
    type,
    target,
    relatedTarget,
    defaultPrevented: false,
    immediatePropagationStopped: false,
    preventDefault() {
      event.defaultPrevented = true;
    },
    stopImmediatePropagation() {
      event.immediatePropagationStopped = true;
    },
  };
  return event;
}

function isFakeShadowIncludingDescendant(host: FakeHTMLElement, candidate: unknown): boolean {
  if (candidate === host) return false;
  if (host.shadowRoot?.contains(candidate) || host.contains(candidate)) return true;
  let root = typeof (candidate as { getRootNode?(): unknown }).getRootNode === 'function'
    ? (candidate as { getRootNode(): unknown }).getRootNode()
    : null;
  while (root && root !== host && typeof root === 'object' && 'host' in root) {
    const shadowHost = (root as { host: unknown }).host;
    if (!shadowHost || shadowHost === root) return false;
    if (
      shadowHost === host ||
      host.shadowRoot?.contains(shadowHost) ||
      host.contains(shadowHost)
    ) {
      return true;
    }
    root = typeof (shadowHost as { getRootNode?(): unknown }).getRootNode === 'function'
      ? (shadowHost as { getRootNode(): unknown }).getRootNode()
      : null;
  }
  return false;
}

class FakeElementInternals {
  form: HTMLFormElement | null = null;
  labels: NodeList = ([] as unknown) as NodeList;
  readonly states = new FakeCustomStateSet();
  readonly validity = new FakeValidityState();
  validationMessage = '';
  willValidate = true;
  readonly formValueCalls: RecordedFormValue[] = [];
  readonly validityCalls: RecordedValidity[] = [];
  reportValidityCalls = 0;
  checkValidityCalls = 0;
  private readonly host: FakeHTMLElement;

  constructor(host: FakeHTMLElement) {
    this.host = host;
  }

  setFormValue(
    value: File | string | FormData | null,
    state?: File | string | FormData | null,
  ): void {
    this.formValueCalls.push({ value, state, arity: arguments.length });
  }

  setValidity(
    flags: ValidityStateFlags = {},
    message?: string,
    anchor?: HTMLElement,
  ): void {
    if (anchor !== undefined && !isFakeShadowIncludingDescendant(this.host, anchor)) {
      throw new Error('NotFoundError: anchor is not a shadow-including descendant');
    }
    this.validity.update(flags);
    if (!this.validity.valid && (!message || message.length === 0)) {
      throw new TypeError('validation message is required when invalid');
    }
    this.validationMessage = this.validity.valid ? '' : (message ?? '');
    this.validityCalls.push({ flags: { ...flags }, message, anchor, arity: arguments.length });
  }

  checkValidity(): boolean {
    this.checkValidityCalls++;
    if (!this.willValidate || this.validity.valid) return true;
    this.host.dispatchEvent(createFakeEvent('invalid', this.host));
    return false;
  }

  reportValidity(): boolean {
    this.reportValidityCalls++;
    if (!this.willValidate || this.validity.valid) return true;
    this.host.dispatchEvent(createFakeEvent('invalid', this.host));
    return false;
  }
}

class FakeShadowRoot {
  activeElement: unknown = null;
  host: unknown;
  private readonly nodes = new Set<unknown>();
  readonly captureListeners = new Map<string, Set<EventListener>>();

  constructor(host?: unknown) {
    this.host = host;
  }

  get childCount(): number {
    return this.nodes.size;
  }

  append(node: unknown): void {
    this.nodes.add(node);
    if (node && typeof node === 'object') {
      (node as { _root?: unknown; _parent?: unknown; isConnected?: boolean })._root = this;
      (node as { _parent?: unknown })._parent = this;
      (node as { isConnected?: boolean }).isConnected = true;
    }
  }

  appendChild(node: unknown): unknown {
    this.append(node);
    return node;
  }

  remove(node: unknown): void {
    this.nodes.delete(node);
    if (node && typeof node === 'object') {
      const target = node as { _root?: unknown; _parent?: unknown; isConnected?: boolean };
      if (target._root === this) target._root = undefined;
      if (target._parent === this) target._parent = undefined;
      target.isConnected = false;
    }
  }

  removeChild(node: unknown): unknown {
    this.remove(node);
    return node;
  }

  contains(node: unknown): boolean {
    return this.nodes.has(node);
  }

  addEventListener(type: string, listener: EventListener, options?: boolean | AddEventListenerOptions): void {
    const capture = typeof options === 'boolean' ? options : Boolean(options?.capture);
    if (!capture) return;
    let set = this.captureListeners.get(type);
    if (!set) {
      set = new Set();
      this.captureListeners.set(type, set);
    }
    set.add(listener);
  }

  removeEventListener(type: string, listener: EventListener, options?: boolean | AddEventListenerOptions): void {
    const capture = typeof options === 'boolean' ? options : Boolean(options?.capture);
    if (!capture) return;
    this.captureListeners.get(type)?.delete(listener);
  }

  dispatchCapture(event: FakeEvent): void {
    for (const listener of [...(this.captureListeners.get(event.type) ?? [])]) {
      if (event.immediatePropagationStopped) return;
      listener(event as unknown as Event);
    }
  }
}

function dispatchFakeFocusTransition(
  from: { _root?: FakeShadowRoot; _parent?: FakeHTMLElement | FakeShadowRoot; listeners?: Map<string, Set<EventListener>> } | null,
  to: { _root?: FakeShadowRoot; _parent?: FakeHTMLElement | FakeShadowRoot; listeners?: Map<string, Set<EventListener>> } | null,
  container: FakeShadowRoot | FakeHTMLElement,
): void {
  const dispatchOn = (
    target: { _root?: FakeShadowRoot; _parent?: FakeHTMLElement | FakeShadowRoot; listeners?: Map<string, Set<EventListener>> } | null,
    type: string,
    related: unknown,
    bubbles: boolean,
  ): void => {
    if (!target) return;
    const event = createFakeEvent(type, target, related);
    if (container instanceof FakeShadowRoot) {
      container.dispatchCapture(event);
    } else {
      for (const listener of [...(container.captureListeners.get(type) ?? [])]) {
        if (event.immediatePropagationStopped) return;
        listener(event);
      }
    }
    if (event.immediatePropagationStopped) return;
    for (const listener of [...(target.listeners?.get(type) ?? [])]) {
      if (event.immediatePropagationStopped) return;
      listener(event as unknown as Event);
    }
    if (bubbles && !event.immediatePropagationStopped && container instanceof FakeHTMLElement && container.contains(target)) {
      for (const listener of [...(container.listeners.get(type) ?? [])]) {
        if (event.immediatePropagationStopped) return;
        listener(event);
      }
    }
  };

  if (from && from !== to) {
    dispatchOn(from, 'blur', to, false);
    dispatchOn(from, 'focusout', to, true);
  }
  if (container instanceof FakeShadowRoot) {
    container.activeElement = to;
  } else {
    fakeRoot.activeElement = to;
  }
  if (to && to !== from) {
    dispatchOn(to, 'focus', from, false);
    dispatchOn(to, 'focusin', from, true);
  }
}

class FakeProbeElement {
  readonly tagName: string;
  tabIndex = 0;
  isConnected = false;
  readonly style = { cssText: '' };
  readonly _attrs: Record<string, string> = {};
  readonly listeners = new Map<string, Set<EventListener>>();
  _root?: FakeShadowRoot | typeof fakeRoot;
  _parent?: FakeShadowRoot | FakeHTMLElement;

  constructor(tagName: string) {
    this.tagName = tagName.toUpperCase();
  }

  get parentNode(): FakeShadowRoot | FakeHTMLElement | null {
    return this._parent ?? null;
  }

  setAttribute(name: string, value: string): void {
    this._attrs[name] = String(value);
  }

  getAttribute(name: string): string | null {
    return Object.prototype.hasOwnProperty.call(this._attrs, name) ? this._attrs[name] : null;
  }

  getRootNode(): unknown {
    return this._root ?? this;
  }

  remove(): void {
    const parent = this._parent;
    if (!parent) return;
    if (parent instanceof FakeShadowRoot) parent.remove(this);
    else parent.removeChild(this);
  }

  focus(): void {
    const parent = this._parent;
    if (!parent) return;
    const prev = parent instanceof FakeShadowRoot ? parent.activeElement : fakeRoot.activeElement;
    dispatchFakeFocusTransition(
      prev as { _root?: FakeShadowRoot; _parent?: FakeHTMLElement | FakeShadowRoot; listeners?: Map<string, Set<EventListener>> } | null,
      this as unknown as { _root?: FakeShadowRoot; _parent?: FakeHTMLElement | FakeShadowRoot; listeners?: Map<string, Set<EventListener>> },
      parent,
    );
  }
}

class FakeNativeControl {
  isConnected = true;
  validationMessage = '';
  readonly validity = new FakeValidityState();
  customValidityHistory: string[] = [];
  reportValidityCalls = 0;
  focusCalls: Array<FocusOptions | undefined> = [];
  readonly listeners = new Map<string, Set<EventListener>>();
  _root?: FakeShadowRoot | typeof fakeRoot;
  _parent?: FakeShadowRoot | FakeHTMLElement;

  getRootNode(): unknown {
    return this._root ?? this;
  }

  setCustomValidity(message: string): void {
    this.customValidityHistory.push(message);
    this.validity.update(message ? { customError: true } : {});
    this.validationMessage = message;
  }

  reportValidity(): boolean {
    this.reportValidityCalls++;
    return this.validity.valid;
  }

  focus(options?: FocusOptions): void {
    this.focusCalls.push(options);
    const container = this._parent ?? (this._root instanceof FakeShadowRoot ? this._root : undefined);
    if (!container) return;
    const prev = container instanceof FakeShadowRoot ? container.activeElement : fakeRoot.activeElement;
    dispatchFakeFocusTransition(
      prev as { _root?: FakeShadowRoot; _parent?: FakeHTMLElement | FakeShadowRoot; listeners?: Map<string, Set<EventListener>> } | null,
      this as unknown as { _root?: FakeShadowRoot; _parent?: FakeHTMLElement | FakeShadowRoot; listeners?: Map<string, Set<EventListener>> },
      container,
    );
  }

  addEventListener(type: string, listener: EventListener): void {
    let set = this.listeners.get(type);
    if (!set) {
      set = new Set();
      this.listeners.set(type, set);
    }
    set.add(listener);
  }

  removeEventListener(type: string, listener: EventListener): void {
    this.listeners.get(type)?.delete(listener);
  }

  fire(type: string): void {
    const event = createFakeEvent(type, this);
    if (this._root instanceof FakeShadowRoot) {
      this._root.dispatchCapture(event);
    }
    if (event.immediatePropagationStopped) return;
    for (const listener of [...(this.listeners.get(type) ?? [])]) {
      if (event.immediatePropagationStopped) return;
      listener(event as unknown as Event);
    }
  }
}

const fakeRoot = { activeElement: null as unknown };

class FakeHTMLElement {
  tagName = 'TEST-FORM-EL';
  localName = 'test-form-el';
  isConnected = false;
  _defined = true;
  childNodes: unknown[] = [];
  shadowRoot: FakeShadowRoot | null = null;
  _attrs: Record<string, string> = {};
  _lightChildren = new Set<unknown>();
  readonly captureListeners = new Map<string, Set<(event: FakeEvent) => void>>();
  readonly listeners = new Map<string, Set<(event: FakeEvent) => void>>();
  _internals?: FakeElementInternals;

  attachInternals(): FakeElementInternals {
    if (this._internals) throw new Error('DOMException: ElementInternals already attached');
    this._internals = new FakeElementInternals(this);
    return this._internals;
  }

  matches(selector: string): boolean {
    if (selector === ':defined') return this._defined;
    return true;
  }

  getRootNode(): { activeElement: unknown } {
    return fakeRoot;
  }

  contains(node: unknown): boolean {
    return node === this || this._lightChildren.has(node);
  }

  appendChild(node: unknown): unknown {
    this._lightChildren.add(node);
    if (node && typeof node === 'object') {
      const target = node as { _root?: unknown; _parent?: unknown; isConnected?: boolean };
      target._root = fakeRoot;
      target._parent = this;
      target.isConnected = this.isConnected;
    }
    return node;
  }

  removeChild(node: unknown): unknown {
    this._lightChildren.delete(node);
    if (node && typeof node === 'object') {
      const target = node as { _root?: unknown; _parent?: unknown; isConnected?: boolean };
      if (target._parent === this) target._parent = undefined;
      if (target._root === fakeRoot) target._root = undefined;
      target.isConnected = false;
    }
    return node;
  }

  hasAttribute(name: string): boolean {
    return Object.prototype.hasOwnProperty.call(this._attrs, name);
  }

  getAttribute(name: string): string | null {
    return Object.prototype.hasOwnProperty.call(this._attrs, name) ? this._attrs[name] : null;
  }

  setAttribute(name: string, value: string): void {
    const oldVal = this.getAttribute(name);
    const next = String(value);
    this._attrs[name] = next;
    (this as unknown as {
      attributeChangedCallback?(n: string, o: string | null, v: string | null): void;
    }).attributeChangedCallback?.(name, oldVal, next);
  }

  removeAttribute(name: string): void {
    const oldVal = this.getAttribute(name);
    delete this._attrs[name];
    (this as unknown as {
      attributeChangedCallback?(n: string, o: string | null, v: string | null): void;
    }).attributeChangedCallback?.(name, oldVal, null);
  }

  addEventListener(
    type: string,
    listener: (event: FakeEvent) => void,
    options?: boolean | AddEventListenerOptions,
  ): void {
    const capture = typeof options === 'boolean' ? options : Boolean(options?.capture);
    const map = capture ? this.captureListeners : this.listeners;
    let set = map.get(type);
    if (!set) {
      set = new Set();
      map.set(type, set);
    }
    set.add(listener);
  }

  removeEventListener(
    type: string,
    listener: (event: FakeEvent) => void,
    options?: boolean | AddEventListenerOptions,
  ): void {
    const capture = typeof options === 'boolean' ? options : Boolean(options?.capture);
    const map = capture ? this.captureListeners : this.listeners;
    map.get(type)?.delete(listener);
  }

  dispatchEvent(event: FakeEvent): boolean {
    for (const listener of [...(this.captureListeners.get(event.type) ?? [])]) {
      if (event.immediatePropagationStopped) break;
      listener(event);
    }
    if (!event.immediatePropagationStopped) {
      for (const listener of [...(this.listeners.get(event.type) ?? [])]) {
        if (event.immediatePropagationStopped) break;
        listener(event);
      }
    }
    return !event.defaultPrevented;
  }
}

Object.defineProperty(globalThis, 'HTMLElement', {
  value: FakeHTMLElement,
  configurable: true,
});

Object.defineProperty(globalThis, 'document', {
  value: {
    readyState: 'complete',
    createElement(tag: string) {
      return new FakeProbeElement(tag);
    },
    querySelector() {
      return null;
    },
    getElementById() {
      return null;
    },
  },
  configurable: true,
});

Object.defineProperty(globalThis, 'window', {
  value: {
    __webui: {},
    dispatchEvent(): boolean {
      return true;
    },
  },
  configurable: true,
});

const { WebUIFormElement } = await import('./form.js');
const { attr, attributeNameForProperty, getObservableNames, isAttributeProperty } = await import('./decorators.js');

/** Simulate post-hydration readiness without running the full template engine. */
function markHydrated(el: object): void {
  const target = el as Record<string, unknown>;
  target['isConnected'] = true;
  target['$h'] = true;
  target['$ready'] = true;
  target['$r'] = {
    c: null,
    n: [],
    t: [],
    cd: [],
    rp: [],
    up: () => {},
  };
  (target['$ra'] as () => boolean)();
}

function getFakeInternals(el: object): FakeElementInternals {
  return (el as unknown as { _internals: FakeElementInternals })._internals;
}

describe('WebUIFormElement — static metadata & @attr inheritance', () => {
  test('declares static formAssociated = true and attaches ElementInternals', () => {
    assert.equal(WebUIFormElement.formAssociated, true);
    class BasicControl extends WebUIFormElement {}
    assert.equal(BasicControl.formAssociated, true);

    const el = new BasicControl();
    assert.ok(getFakeInternals(el) instanceof FakeElementInternals);
    assert.equal(el.disabled, false);
    assert.equal(el.isDisabled, false);
  });

  test('merges subclass @attr metadata cleanly without clobbering observedAttributes', () => {
    class SubControl extends WebUIFormElement {
      @attr value = '';
      @attr({ attribute: 'field-name' }) fieldName = '';
      @attr({ mode: 'boolean' }) required = false;
    }

    const baseObserved = (WebUIFormElement as unknown as { observedAttributes: string[] }).observedAttributes;
    const subObserved = (SubControl as unknown as { observedAttributes: string[] }).observedAttributes;

    assert.deepEqual(baseObserved, ['disabled']);
    assert.deepEqual(subObserved, ['disabled', 'value', 'field-name', 'required']);

    const names = getObservableNames(SubControl);
    assert.equal(names.has('disabled'), true);
    assert.equal(names.has('value'), true);
    assert.equal(names.has('fieldName'), true);
    assert.equal(names.has('required'), true);

    assert.equal(isAttributeProperty(SubControl, 'disabled'), true);
    assert.equal(isAttributeProperty(SubControl, 'value'), true);
    assert.equal(attributeNameForProperty(SubControl, 'disabled'), 'disabled');
    assert.equal(attributeNameForProperty(SubControl, 'fieldName'), 'field-name');

    const el = new SubControl();
    markHydrated(el);
    (el as unknown as FakeHTMLElement).setAttribute('disabled', '');
    (el as unknown as FakeHTMLElement).setAttribute('value', 'hello');
    (el as unknown as FakeHTMLElement).setAttribute('field-name', 'email');
    (el as unknown as FakeHTMLElement).setAttribute('required', '');

    assert.equal(el.disabled, true);
    assert.equal(el.value, 'hello');
    assert.equal(el.fieldName, 'email');
    assert.equal(el.required, true);

    el.disabled = false;
    el.value = 'world';
    assert.equal((el as unknown as FakeHTMLElement).hasAttribute('disabled'), false);
    assert.equal((el as unknown as FakeHTMLElement).getAttribute('value'), 'world');
  });
});

describe('WebUIFormElement — spec getters & methods', () => {
  test('delegates form, labels (zero-allocation identity), validity, validationMessage, willValidate, checkValidity, reportValidity', () => {
    class SpecControl extends WebUIFormElement {}
    const el = new SpecControl();
    const internals = getFakeInternals(el);
    const fakeForm = { id: 'signup' } as unknown as HTMLFormElement;
    const fakeLabels = [{ tagName: 'LABEL' }] as unknown as NodeList;
    internals.form = fakeForm;
    internals.labels = fakeLabels;

    assert.equal(el.form, fakeForm);
    assert.equal(el.labels, fakeLabels, 'labels getter must return internals.labels directly without copying');
    assert.equal(el.validity, internals.validity as unknown as ValidityState);
    assert.equal(el.validationMessage, '');
    assert.equal(el.willValidate, true);
    assert.equal(el.checkValidity(), true);
    assert.equal(el.reportValidity(), true);
    assert.equal(internals.checkValidityCalls, 1);
    assert.equal(internals.reportValidityCalls, 1);
  });
});

describe('WebUIFormElement — formDisabledCallback & pre-hydration deferral', () => {
  test('stores pre-hydration fieldset disabled state without mutating authored disabled and syncs once hydrated', () => {
    const syncCalls: boolean[] = [];

    class FieldControl extends WebUIFormElement {
      protected override $syncFormDisabled(disabled: boolean): void {
        syncCalls.push(disabled);
      }
    }

    const el = new FieldControl();
    // Simulate <fieldset disabled> firing before hydration/refs exist.
    el.formDisabledCallback(true);

    assert.equal(el.disabled, false, 'authored disabled property must not be mutated');
    assert.equal((el as unknown as FakeHTMLElement).hasAttribute('disabled'), false, 'authored disabled attribute must not be mutated');
    assert.equal(el.isDisabled, true);
    assert.deepEqual(syncCalls, [], '$syncFormDisabled must not run before hydration');

    // Hydrate: pre-hydration disabled state is now applied once refs exist.
    markHydrated(el);
    assert.deepEqual(syncCalls, [true]);

    // Post-hydration toggle off and on again.
    el.formDisabledCallback(false);
    assert.equal(el.isDisabled, false);
    assert.deepEqual(syncCalls, [true, false]);

    el.formDisabledCallback(true);
    assert.equal(el.isDisabled, true);
    assert.deepEqual(syncCalls, [true, false, true]);
  });

  test('skips $syncFormDisabled while disconnected and reconciles on reconnect', () => {
    const syncCalls: boolean[] = [];

    class ReconnectControl extends WebUIFormElement {
      protected override $syncFormDisabled(disabled: boolean): void {
        syncCalls.push(disabled);
      }
    }

    const el = new ReconnectControl();
    markHydrated(el);
    assert.deepEqual(syncCalls, []);

    (el as unknown as FakeHTMLElement).isConnected = false;
    el.disconnectedCallback();
    el.formDisabledCallback(true);
    assert.deepEqual(syncCalls, [], 'must not invoke $syncFormDisabled while disconnected');

    // Reconnect triggers $ra().
    (el as unknown as FakeHTMLElement).isConnected = true;
    (el as unknown as { $ra(): boolean }).$ra();
    assert.deepEqual(syncCalls, [true]);
  });

  test('preserves last synced disabled state across $destroy() so moving from disabled fieldset to enabled form syncs false', () => {
    const syncCalls: boolean[] = [];

    class DestroyReconnectControl extends WebUIFormElement {
      protected override $syncFormDisabled(disabled: boolean): void {
        syncCalls.push(disabled);
      }
    }

    const el = new DestroyReconnectControl();
    el.formDisabledCallback(true);
    markHydrated(el);
    assert.deepEqual(syncCalls, [true]);

    // Remove from disabled fieldset -> browser notifies false while disconnected -> $destroy runs.
    (el as unknown as FakeHTMLElement).isConnected = false;
    el.disconnectedCallback();
    el.formDisabledCallback(false);
    el.$destroy();
    assert.deepEqual(syncCalls, [true]);

    // Reinsert into an enabled form -> reconnect must deliver $syncFormDisabled(false).
    markHydrated(el);
    assert.deepEqual(syncCalls, [true, false]);
  });

  test('synchronizes disabled writes on connected unhydrated lazy fields without mutating constructor attributes', () => {
    class LazyDisabledControl extends WebUIFormElement {}

    // Constructor / upgrade: zero attribute mutations even before connection.
    const el = new LazyDisabledControl();
    const host = el as unknown as FakeHTMLElement;
    const internals = getFakeInternals(el);
    assert.deepEqual(Object.keys(host._attrs), []);

    // Connected, upgraded, unhydrated lazy control with a custom error.
    host.isConnected = true;
    el.setCustomValidity('Must fix');
    assert.equal(el.validity.valid, false);
    assert.equal(el.checkValidity(), false);

    // Setting disabled = true before hydration reflects attribute, clears validity, and submits null.
    el.disabled = true;
    assert.equal(host.hasAttribute('disabled'), true);
    assert.equal(el.isDisabled, true);
    assert.equal(el.validity.valid, true);
    assert.equal(el.checkValidity(), true);
    assert.equal(internals.formValueCalls.at(-1)?.value, null);

    // Setting disabled = false before hydration removes attribute and restores validity.
    el.disabled = false;
    assert.equal(host.hasAttribute('disabled'), false);
    assert.equal(el.isDisabled, false);
    assert.equal(el.validity.valid, false);
    assert.equal(el.validationMessage, 'Must fix');
  });
});

describe('WebUIFormElement — $setFormValue, $setValidity, setCustomValidity, $setState', () => {
  test('$setFormValue submits null when disabled and preserves value/state arity when enabled', () => {
    class ValueControl extends WebUIFormElement {
      submit(v: File | string | FormData | null, s?: File | string | FormData | null): void {
        if (arguments.length >= 2) this.$setFormValue(v, s);
        else this.$setFormValue(v);
      }
    }

    const el = new ValueControl();
    const internals = getFakeInternals(el);

    el.submit('hello');
    assert.deepEqual(internals.formValueCalls[0], { value: 'hello', state: undefined, arity: 1 });

    el.submit('hello', 'draft-state');
    assert.deepEqual(internals.formValueCalls[1], { value: 'hello', state: 'draft-state', arity: 2 });

    el.formDisabledCallback(true);
    el.submit('should-be-suppressed', 'draft-state');
    assert.deepEqual(internals.formValueCalls[2], { value: null, state: undefined, arity: 1 });

    el.formDisabledCallback(false);
    el.disabled = true;
    el.submit('still-disabled');
    assert.deepEqual(internals.formValueCalls[3], { value: null, state: undefined, arity: 1 });
  });

  test('setCustomValidity persists across $setValidity updates and immediately supersedes stale messages', () => {
    class ValidatedControl extends WebUIFormElement {
      updateValidity(flags?: ValidityStateFlags, message?: string, anchor?: HTMLElement): void {
        this.$setValidity(flags, message, anchor);
      }
    }

    const el = new ValidatedControl();
    el.setCustomValidity('First error');
    assert.equal(el.validity.customError, true);
    assert.equal(el.validity.valid, false);
    assert.equal(el.validationMessage, 'First error');

    // Updating custom validity immediately replaces stale validationMessage.
    el.setCustomValidity('Second error');
    assert.equal(el.validationMessage, 'Second error');

    // Constraint validity updates must NOT wipe out active custom validity.
    el.updateValidity({ valueMissing: true }, 'Required');
    assert.equal(el.validity.valueMissing, true);
    assert.equal(el.validity.customError, true);
    assert.equal(el.validationMessage, 'Second error');

    // Clearing constraint errors still preserves custom validity.
    el.updateValidity({});
    assert.equal(el.validity.valueMissing, false);
    assert.equal(el.validity.customError, true);
    assert.equal(el.validationMessage, 'Second error');

    // Re-adding constraint error then clearing custom validity restores constraint error.
    el.updateValidity({ valueMissing: true }, 'Required');
    el.setCustomValidity('');
    assert.equal(el.validity.customError, false);
    assert.equal(el.validity.valueMissing, true);
    assert.equal(el.validationMessage, 'Required');

    // Clearing all constraints yields valid state and empty validationMessage.
    el.updateValidity({});
    assert.equal(el.validity.valid, true);
    assert.equal(el.validationMessage, '');
  });

  test('setCustomValidity("") preserves subclass $setValidity({ customError: true }) errors', () => {
    class ServerValidatedControl extends WebUIFormElement {
      updateValidity(flags?: ValidityStateFlags, message?: string): void {
        this.$setValidity(flags, message);
      }
    }

    const el = new ServerValidatedControl();
    el.updateValidity({ customError: true }, 'Server says no');
    assert.equal(el.validity.customError, true);
    assert.equal(el.validity.valid, false);
    assert.equal(el.validationMessage, 'Server says no');

    // Clearing external custom validity must NOT clear subclass $setValidity flags.
    el.setCustomValidity('');
    assert.equal(el.validity.customError, true);
    assert.equal(el.validity.valid, false);
    assert.equal(el.validationMessage, 'Server says no');

    // External setCustomValidity overrides while active, then restores subclass message when cleared.
    el.setCustomValidity('External override');
    assert.equal(el.validationMessage, 'External override');
    el.setCustomValidity('');
    assert.equal(el.validity.customError, true);
    assert.equal(el.validity.valid, false);
    assert.equal(el.validationMessage, 'Server says no');

    // Only the subclass clearing via $setValidity({}) clears its condition.
    el.updateValidity({});
    assert.equal(el.validity.valid, true);
    assert.equal(el.validationMessage, '');
  });

  test('$setValidity rejects non-empty flags without a message before mutating state', () => {
    class StrictValidityControl extends WebUIFormElement {
      updateValidity(flags?: ValidityStateFlags, message?: string, anchor?: HTMLElement): void {
        this.$setValidity(flags, message, anchor);
      }
    }

    const el = new StrictValidityControl();
    el.updateValidity({ tooShort: true }, 'Too short');

    // Missing or empty message throws TypeError and preserves prior state cleanly.
    assert.throws(() => el.updateValidity({ valueMissing: true }), TypeError);
    assert.throws(() => el.updateValidity({ valueMissing: true }, ''), TypeError);
    assert.equal(el.validity.tooShort, true);
    assert.equal(el.validity.valueMissing, false);
    assert.equal(el.validationMessage, 'Too short');

    // Also throws before mutating when disabled or when setCustomValidity is active,
    // so re-enabling or clearing custom validity later cannot re-throw.
    el.formDisabledCallback(true);
    assert.throws(() => el.updateValidity({ valueMissing: true }), TypeError);
    el.formDisabledCallback(false);
    assert.equal(el.validity.tooShort, true);
    assert.equal(el.validationMessage, 'Too short');

    el.setCustomValidity('External error');
    assert.throws(() => el.updateValidity({ valueMissing: true }, ''), TypeError);
    el.setCustomValidity('');
    assert.equal(el.validity.tooShort, true);
    assert.equal(el.validationMessage, 'Too short');

    // Valid flags (empty or all false) still allow omitted or empty message.
    el.updateValidity({});
    assert.equal(el.validity.valid, true);
    assert.equal(el.validationMessage, '');
  });

  test('$setValidity snapshots live ValidityState prototype getters and clears/restores across disabled toggles', () => {
    class NativeMirrorControl extends WebUIFormElement {
      mirror(state: ValidityStateFlags, message: string): void {
        this.$setValidity(state, message);
      }
    }

    const el = new NativeMirrorControl();
    const liveState = new FakeValidityState();
    liveState.update({ tooShort: true, patternMismatch: true });

    el.mirror(liveState as unknown as ValidityState, 'Too short');
    assert.equal(el.validity.tooShort, true);
    assert.equal(el.validity.patternMismatch, true);
    assert.equal(el.validationMessage, 'Too short');

    // Mutating the source ValidityState afterwards does not corrupt stored flags.
    liveState.update({});
    el.formDisabledCallback(true);
    assert.equal(el.validity.valid, true);
    assert.equal(el.validationMessage, '');

    // Re-enabling restores the snapshotted constraint error.
    el.formDisabledCallback(false);
    assert.equal(el.validity.tooShort, true);
    assert.equal(el.validity.patternMismatch, true);
    assert.equal(el.validationMessage, 'Too short');
  });

  test('$setValidity safely omits detached or self anchors instead of throwing NotFoundError', () => {
    class AnchorControl extends WebUIFormElement {
      setWithAnchor(anchor?: HTMLElement): void {
        this.$setValidity({ valueMissing: true }, 'Missing', anchor);
      }
    }

    const el = new AnchorControl();
    const shadow = new FakeShadowRoot();
    const inside = { id: 'inner' } as unknown as HTMLElement;
    const detached = { id: 'detached' } as unknown as HTMLElement;
    (el as unknown as FakeHTMLElement).shadowRoot = shadow;
    shadow.append(inside);

    // Detached anchor is omitted safely.
    el.setWithAnchor(detached);
    const internals = getFakeInternals(el);
    assert.equal(internals.validityCalls.at(-1)?.anchor, undefined);
    assert.equal(el.validationMessage, 'Missing');

    // Self anchor is omitted safely.
    el.setWithAnchor(el as unknown as HTMLElement);
    assert.equal(internals.validityCalls.at(-1)?.anchor, undefined);

    // Shadow descendant anchor is passed through.
    el.setWithAnchor(inside);
    assert.equal(internals.validityCalls.at(-1)?.anchor, inside);

    // If the previously stored anchor is later removed from shadow DOM,
    // subsequent setCustomValidity omits it instead of throwing NotFoundError.
    shadow.remove(inside);
    el.setCustomValidity('Still safe');
    assert.equal(internals.validityCalls.at(-1)?.anchor, undefined);
    assert.equal(el.validationMessage, 'Still safe');
  });

  test('$setState toggles CustomStateSet entries without mutating DOM attributes', () => {
    class StatefulControl extends WebUIFormElement {
      toggle(name: string, active: boolean): void {
        this.$setState(name, active);
      }
    }

    const el = new StatefulControl();
    const internals = getFakeInternals(el);

    el.toggle('dirty', true);
    el.toggle('checked', true);
    assert.equal(internals.states.has('dirty'), true);
    assert.equal(internals.states.has('checked'), true);
    assert.deepEqual(Object.keys((el as unknown as FakeHTMLElement)._attrs), []);

    el.toggle('dirty', false);
    assert.equal(internals.states.has('dirty'), false);
    assert.equal(internals.states.has('checked'), true);
  });
});

describe('WebUIFormElement — delegated native validation popup reporting', () => {
  test('delegates reportValidity to inner control, suppresses silent checks, and cleans up on disconnect', async () => {
    class DelegatedControl extends WebUIFormElement {
      inputEl!: HTMLInputElement;
      delegate(control: HTMLInputElement | null): void {
        this.$delegateNativeValidation(control);
      }
      invalidate(): void {
        this.$setValidity({ valueMissing: true }, 'Please enter a value');
      }
    }

    const el = new DelegatedControl();
    const host = el as unknown as FakeHTMLElement;
    const shadow = new FakeShadowRoot(host);
    const inner = new FakeNativeControl();
    host.shadowRoot = shadow;
    shadow.append(inner);
    el.inputEl = inner as unknown as HTMLInputElement;
    markHydrated(el);

    el.delegate(el.inputEl);
    el.invalidate();

    // Direct reportValidity() delegates to inner.reportValidity() and syncs message.
    assert.equal(el.reportValidity(), false);
    assert.equal(inner.reportValidityCalls, 1);
    assert.equal(inner.validationMessage, 'Please enter a value');

    // User typing clears temporary custom validity on the inner control.
    inner.fire('input');
    assert.equal(inner.validationMessage, '');

    // Silent field.checkValidity() and form.checkValidity() while already focused MUST NOT show popup.
    fakeRoot.activeElement = host;
    assert.equal(el.checkValidity(), false);
    host.dispatchEvent(createFakeEvent('invalid', host));
    await new Promise(resolve => setTimeout(resolve, 20));
    assert.equal(inner.reportValidityCalls, 1, 'silent checkValidity must never display native popup');

    // Interactive form validation: unfocused at `invalid`, then browser focuses host.
    // Disconnecting before the timer fires cancels it cleanly without leaking.
    fakeRoot.activeElement = null;
    host.dispatchEvent(createFakeEvent('invalid', host));
    fakeRoot.activeElement = host;
    host.isConnected = false;
    el.disconnectedCallback();

    assert.equal(host.listeners.get('invalid')?.size ?? 0, 0, 'invalid listener must be removed on disconnect');

    // Synchronous DOM move (reconnected before microtask teardown): timer stays cancelled,
    // invalid listener re-attaches, and subsequent interactive form validation delegates cleanly.
    host.isConnected = true;
    el.connectedCallback();
    assert.equal(host.listeners.get('invalid')?.size, 1);
    await new Promise(resolve => setTimeout(resolve, 20));
    assert.equal(inner.reportValidityCalls, 1, 'cancelled timer from before move must not fire');

    fakeRoot.activeElement = null;
    host.dispatchEvent(createFakeEvent('invalid', host));
    fakeRoot.activeElement = host;
    await new Promise(resolve => setTimeout(resolve, 20));
    assert.equal(inner.reportValidityCalls, 2);

    // Full teardown removes all listeners and clears native validity,
    // AND reconnecting after $destroy() rebinds a recreated w-ref input cleanly.
    host.isConnected = false;
    el.disconnectedCallback();
    await new Promise(resolve => queueMicrotask(() => resolve(undefined)));
    assert.equal(host.listeners.get('invalid')?.size ?? 0, 0);
    assert.equal(shadow.captureListeners.get('input')?.size ?? 0, 0);
    assert.equal(inner.validationMessage, '');

    // Simulate structural remount replacing inputEl with a new control node.
    shadow.remove(inner);
    const remounted = new FakeNativeControl();
    shadow.append(remounted);
    el.inputEl = remounted as unknown as HTMLInputElement;
    markHydrated(el);

    assert.equal(host.listeners.get('invalid')?.size, 1, 'invalid listener must be restored after remount');
    assert.equal(el.reportValidity(), false);
    assert.equal(remounted.reportValidityCalls, 1, 'remounted w-ref control must receive delegated popup');
    assert.equal(inner.reportValidityCalls, 2, 'destroyed old control must not be reused');
  });

  test('honors canceled invalid events in both reportValidity() and queued form validation timers', async () => {
    class CanceledControl extends WebUIFormElement {
      delegate(control: HTMLInputElement | null): void {
        this.$delegateNativeValidation(control);
      }
      invalidate(): void {
        this.$setValidity({ valueMissing: true }, 'Required');
      }
    }

    const el = new CanceledControl();
    const host = el as unknown as FakeHTMLElement;
    const shadow = new FakeShadowRoot(host);
    const inner = new FakeNativeControl();
    host.shadowRoot = shadow;
    shadow.append(inner);
    markHydrated(el);

    // Register delegation FIRST, then add an application invalid listener AFTER it.
    el.delegate(inner as unknown as HTMLInputElement);
    el.invalidate();
    host.addEventListener('invalid', (event) => {
      event.preventDefault();
    });

    // Direct reportValidity() returns false but must NOT show popup when invalid was canceled.
    assert.equal(el.reportValidity(), false);
    assert.equal(inner.reportValidityCalls, 0);

    // Queued form-level invalid event must also recheck defaultPrevented when timer fires.
    fakeRoot.activeElement = null;
    host.dispatchEvent(createFakeEvent('invalid', host));
    fakeRoot.activeElement = host;
    await new Promise(resolve => setTimeout(resolve, 20));
    assert.equal(inner.reportValidityCalls, 0);
  });

  test('follows nested shadow hosts for anchors and popup delegation targets', () => {
    class NestedShadowControl extends WebUIFormElement {
      setupNested(control: HTMLInputElement): void {
        this.$delegateNativeValidation(control);
        this.$setValidity({ valueMissing: true }, 'Nested required', control);
      }
    }

    const el = new NestedShadowControl();
    const host = el as unknown as FakeHTMLElement;
    const outerShadow = new FakeShadowRoot(host);
    host.shadowRoot = outerShadow;

    const childComponent = new FakeHTMLElement();
    const innerShadow = new FakeShadowRoot(childComponent);
    childComponent.shadowRoot = innerShadow;
    outerShadow.append(childComponent);

    const nestedInput = new FakeNativeControl();
    innerShadow.append(nestedInput);
    markHydrated(el);

    el.setupNested(nestedInput as unknown as HTMLInputElement);
    const internals = getFakeInternals(el);
    assert.equal(internals.validityCalls.at(-1)?.anchor, nestedInput as unknown as HTMLElement);
    assert.equal(el.reportValidity(), false);
    assert.equal(nestedInput.reportValidityCalls, 1);
  });

  test('popup cleanup restores prior native custom error in capture phase before authored input handlers run', () => {
    class PreserveCustomControl extends WebUIFormElement {
      delegate(control: HTMLInputElement): void {
        this.$delegateNativeValidation(control);
      }
      invalidate(message: string): void {
        this.$setValidity({ valueMissing: true }, message);
      }
    }

    const el = new PreserveCustomControl();
    const host = el as unknown as FakeHTMLElement;
    const shadow = new FakeShadowRoot(host);
    const inner = new FakeNativeControl();
    host.shadowRoot = shadow;
    shadow.append(inner);
    markHydrated(el);

    // Authored @input handler is registered BEFORE popup delegation runs.
    const observedInInputHandler: Array<{ customError: boolean; message: string }> = [];
    inner.addEventListener('input', () => {
      observedInInputHandler.push({
        customError: inner.validity.customError,
        message: inner.validationMessage,
      });
    });

    el.delegate(inner as unknown as HTMLInputElement);

    // Case 1: Inner control has its own custom validity rule before host reports a different message.
    inner.setCustomValidity('Native custom rule');
    el.invalidate('Host override message');
    assert.equal(el.reportValidity(), false);
    assert.equal(inner.validationMessage, 'Host override message');

    // Firing input runs capture cleanup first, restoring 'Native custom rule' BEFORE the authored handler runs.
    inner.fire('input');
    assert.deepEqual(observedInInputHandler, [
      { customError: true, message: 'Native custom rule' },
    ]);

    // Case 2: Inner control has no prior custom error -> authored handler sees clean customError: false.
    inner.setCustomValidity('');
    el.invalidate('Temporary host error');
    assert.equal(el.reportValidity(), false);
    assert.equal(inner.validationMessage, 'Temporary host error');

    inner.fire('input');
    assert.deepEqual(observedInInputHandler[1], {
      customError: false,
      message: '',
    });
  });

  test('focused interactive form validation delegates via transient probe without leaking events or DOM', async () => {
    class FocusedControl extends WebUIFormElement {
      inputEl!: HTMLInputElement;
      setup(): void {
        this.$delegateNativeValidation(this.inputEl);
        this.$setValidity({ valueMissing: true }, 'Please fill out this field.', this.inputEl);
      }
    }

    const el = new FocusedControl();
    const host = el as unknown as FakeHTMLElement;
    const shadow = new FakeShadowRoot(host);
    const inner = new FakeNativeControl();
    host.shadowRoot = shadow;
    shadow.append(inner);
    el.inputEl = inner as unknown as HTMLInputElement;
    markHydrated(el);
    el.setup();

    const hostFocusEvents: string[] = [];
    const innerFocusEvents: string[] = [];
    for (const type of ['blur', 'focusout', 'focus', 'focusin']) {
      host.addEventListener(type, () => hostFocusEvents.push(type));
      inner.addEventListener(type, () => innerFocusEvents.push(type));
    }

    // Inner control is already focused when form.reportValidity() / form.requestSubmit() runs.
    fakeRoot.activeElement = host;
    shadow.activeElement = inner;
    const internals = getFakeInternals(el);

    host.dispatchEvent(createFakeEvent('invalid', host));

    // Probe anchor is temporarily installed inside shadowRoot.
    const probe = internals.validityCalls.at(-1)?.anchor as unknown as FakeProbeElement;
    assert.ok(probe instanceof FakeProbeElement, 'focused invalid must temporarily anchor to a probe element');
    assert.equal(probe.tabIndex, -1);
    assert.equal(probe.getAttribute('aria-hidden'), 'true');
    assert.equal(shadow.contains(probe), true);

    // Simulate Blink's ValidateInteractively() focusing the validation anchor (probe).
    probe.focus();

    // Probe is removed synchronously, focus is restored to inner control, and anchor is restored.
    assert.equal(shadow.contains(probe), false, 'probe must be removed synchronously after focus');
    assert.equal(shadow.childCount, 1);
    assert.equal(shadow.activeElement, inner);
    assert.deepEqual(inner.focusCalls, [{ preventScroll: true }]);
    assert.equal(internals.validityCalls.at(-1)?.anchor, inner as unknown as HTMLElement);
    assert.deepEqual(hostFocusEvents, [], 'host must not receive blur/focusout/focus/focusin');
    assert.deepEqual(innerFocusEvents, [], 'inner control must not receive probe bounce events');
    for (const type of ['blur', 'focusout', 'focus', 'focusin']) {
      assert.equal(shadow.captureListeners.get(type)?.size ?? 0, 0, `${type} capture listener must be removed`);
    }

    await new Promise(resolve => setTimeout(resolve, 20));
    assert.equal(inner.reportValidityCalls, 1, 'focused interactive validation must call inner.reportValidity()');
    assert.equal(inner.validationMessage, 'Please fill out this field.');

    // Silent form.checkValidity() while already focused: Blink does NOT focus probe.
    host.dispatchEvent(createFakeEvent('invalid', host));
    const silentProbe = internals.validityCalls.at(-1)?.anchor as unknown as FakeProbeElement;
    assert.ok(silentProbe instanceof FakeProbeElement);
    assert.equal(shadow.contains(silentProbe), true);

    await new Promise(resolve => setTimeout(resolve, 20));
    assert.equal(shadow.contains(silentProbe), false, 'unfocused probe must disarm on timeout');
    assert.equal(shadow.childCount, 1);
    assert.equal(internals.validityCalls.at(-1)?.anchor, inner as unknown as HTMLElement);
    assert.equal(inner.reportValidityCalls, 1, 'silent checkValidity while focused must not show popup');
    assert.deepEqual(hostFocusEvents, []);
    assert.deepEqual(innerFocusEvents, []);
  });

  test('focused probe respects preventDefault, multi-field real blur, synchronous re-validation, direct internals validity, and cleanup', async () => {
    class EdgeControl extends WebUIFormElement {
      inputEl!: HTMLInputElement;
      delegate(target: HTMLInputElement | null): void {
        this.$delegateNativeValidation(target);
      }
      setDirectInvalid(msg: string): void {
        this.internals.setValidity({ patternMismatch: true }, msg, this.inputEl);
      }
    }

    const el = new EdgeControl();
    const host = el as unknown as FakeHTMLElement;
    const shadow = new FakeShadowRoot(host);
    const inner = new FakeNativeControl();
    host.shadowRoot = shadow;
    shadow.append(inner);
    el.inputEl = inner as unknown as HTMLInputElement;
    markHydrated(el);
    el.delegate(el.inputEl);

    // 1. Direct internals.setValidity (bypassing $setValidity) preserves flags/message across probe.
    el.setDirectInvalid('Digits only');
    fakeRoot.activeElement = host;
    shadow.activeElement = inner;
    const internals = getFakeInternals(el);

    host.dispatchEvent(createFakeEvent('invalid', host));
    const directProbe = internals.validityCalls.at(-1)?.anchor as unknown as FakeProbeElement;
    assert.ok(directProbe instanceof FakeProbeElement);
    assert.equal(el.validationMessage, 'Digits only');
    assert.equal(el.validity.patternMismatch, true);
    directProbe.focus();
    assert.equal(internals.validityCalls.at(-1)?.anchor, inner as unknown as HTMLElement);
    assert.equal(el.validationMessage, 'Digits only');
    assert.equal(el.validity.patternMismatch, true);
    await new Promise(resolve => setTimeout(resolve, 20));
    assert.equal(inner.reportValidityCalls, 1);

    // 2. Synchronous form.checkValidity() immediately followed by form.reportValidity() while focused.
    host.dispatchEvent(createFakeEvent('invalid', host));
    const staleProbe = internals.validityCalls.at(-1)?.anchor as unknown as FakeProbeElement;
    assert.equal(shadow.contains(staleProbe), true);
    host.dispatchEvent(createFakeEvent('invalid', host));
    const freshProbe = internals.validityCalls.at(-1)?.anchor as unknown as FakeProbeElement;
    assert.equal(shadow.contains(staleProbe), false, 'stale probe must be removed when re-armed');
    assert.notEqual(freshProbe, staleProbe);
    freshProbe.focus();
    // Synchronous form.checkValidity() right after reportValidity() must NOT disturb the queued popup.
    host.dispatchEvent(createFakeEvent('invalid', host));
    assert.equal(shadow.childCount, 1, 'confirmed queued popup must not arm a redundant probe');
    await new Promise(resolve => setTimeout(resolve, 20));
    assert.equal(inner.reportValidityCalls, 2);

    // 3. Canceled invalid listener registered AFTER delegation prevents popup even if focused.
    const cancel = (e: FakeEvent) => e.preventDefault();
    host.addEventListener('invalid', cancel);
    host.dispatchEvent(createFakeEvent('invalid', host));
    await new Promise(resolve => setTimeout(resolve, 20));
    assert.equal(inner.reportValidityCalls, 2);
    assert.equal(shadow.childCount, 1);
    host.removeEventListener('invalid', cancel);

    // 4. Multi-field ordering: focused control loses focus to an earlier invalid field (relatedTarget !== probe).
    // Real blur must NOT be swallowed and probe must disarm immediately.
    let realBlurSeen = 0;
    const onBlur = () => { realBlurSeen++; };
    inner.addEventListener('blur', onBlur);
    host.dispatchEvent(createFakeEvent('invalid', host));
    const multiProbe = internals.validityCalls.at(-1)?.anchor as unknown as FakeProbeElement;
    assert.equal(shadow.contains(multiProbe), true);
    const earlierField = new FakeNativeControl();
    dispatchFakeFocusTransition(
      inner as unknown as { _root?: FakeShadowRoot; listeners?: Map<string, Set<EventListener>> },
      earlierField as unknown as { _root?: FakeShadowRoot; listeners?: Map<string, Set<EventListener>> },
      shadow,
    );
    assert.equal(realBlurSeen, 1, 'real blur to another element must not be swallowed');
    assert.equal(shadow.contains(multiProbe), false, 'probe must disarm immediately on real blur');
    assert.equal(internals.validityCalls.at(-1)?.anchor, inner as unknown as HTMLElement);
    await new Promise(resolve => setTimeout(resolve, 20));
    assert.equal(inner.reportValidityCalls, 2);
    inner.removeEventListener('blur', onBlur);

    // 5. Sibling focusable element inside shadowRoot focused (activeElement !== control) uses unfocused path.
    const clearBtn = { id: 'clear-btn' };
    shadow.activeElement = clearBtn;
    fakeRoot.activeElement = host;
    host.dispatchEvent(createFakeEvent('invalid', host));
    assert.equal(shadow.childCount, 1, 'non-control sibling focus must not arm probe');
    shadow.activeElement = inner;
    await new Promise(resolve => setTimeout(resolve, 20));
    assert.equal(inner.reportValidityCalls, 3, 'moving focus from sibling button to control must delegate popup');

    // 6. Detaching delegation via $delegateNativeValidation(null) while probe is armed cleans up and restores anchor.
    shadow.activeElement = inner;
    host.dispatchEvent(createFakeEvent('invalid', host));
    const detachProbe = internals.validityCalls.at(-1)?.anchor as unknown as FakeProbeElement;
    assert.equal(shadow.contains(detachProbe), true);
    el.delegate(null);
    assert.equal(shadow.contains(detachProbe), false, 'probe must be removed on detach');
    for (const type of ['blur', 'focusout', 'focus', 'focusin']) {
      assert.equal(shadow.captureListeners.get(type)?.size ?? 0, 0);
    }
    assert.equal(internals.validityCalls.at(-1)?.anchor, inner as unknown as HTMLElement);
  });

  test('focused validation works in Light DOM and nested Shadow DOM without host blur/focusout', async () => {
    class TreeControl extends WebUIFormElement {
      setup(control: HTMLInputElement): void {
        this.$delegateNativeValidation(control);
        this.$setValidity({ valueMissing: true }, 'Required here', control);
      }
    }

    // Light DOM (no shadowRoot): probe attaches to host and capture suppresses host focusout/focusin.
    const lightEl = new TreeControl();
    const lightHost = lightEl as unknown as FakeHTMLElement;
    const lightInput = new FakeNativeControl();
    markHydrated(lightEl);
    lightHost.appendChild(lightInput);
    lightEl.setup(lightInput as unknown as HTMLInputElement);

    const lightHostEvents: string[] = [];
    for (const type of ['blur', 'focusout', 'focus', 'focusin']) {
      lightHost.addEventListener(type, () => lightHostEvents.push(type));
    }
    fakeRoot.activeElement = lightInput;
    const lightInternals = getFakeInternals(lightEl);

    lightHost.dispatchEvent(createFakeEvent('invalid', lightHost));
    const lightProbe = lightInternals.validityCalls.at(-1)?.anchor as unknown as FakeProbeElement;
    assert.ok(lightProbe instanceof FakeProbeElement);
    assert.equal(lightHost.contains(lightProbe), true);
    lightProbe.focus();
    assert.equal(lightHost.contains(lightProbe), false);
    assert.equal(fakeRoot.activeElement, lightInput);
    assert.deepEqual(lightHostEvents, []);
    await new Promise(resolve => setTimeout(resolve, 20));
    assert.equal(lightInput.reportValidityCalls, 1);

    // Nested Shadow DOM: probe attaches inside the inner shadowRoot containing control.
    const outerEl = new TreeControl();
    const outerHost = outerEl as unknown as FakeHTMLElement;
    const outerShadow = new FakeShadowRoot(outerHost);
    outerHost.shadowRoot = outerShadow;
    const childHost = new FakeHTMLElement();
    const innerShadow = new FakeShadowRoot(childHost);
    childHost.shadowRoot = innerShadow;
    outerShadow.append(childHost);
    const nestedInput = new FakeNativeControl();
    innerShadow.append(nestedInput);
    markHydrated(outerEl);
    outerEl.setup(nestedInput as unknown as HTMLInputElement);

    fakeRoot.activeElement = outerHost;
    outerShadow.activeElement = childHost;
    innerShadow.activeElement = nestedInput;
    const outerInternals = getFakeInternals(outerEl);

    outerHost.dispatchEvent(createFakeEvent('invalid', outerHost));
    const nestedProbe = outerInternals.validityCalls.at(-1)?.anchor as unknown as FakeProbeElement;
    assert.ok(nestedProbe instanceof FakeProbeElement);
    assert.equal(innerShadow.contains(nestedProbe), true, 'probe must live in inner shadowRoot containing control');
    assert.equal(outerShadow.contains(nestedProbe), false);
    nestedProbe.focus();
    assert.equal(innerShadow.contains(nestedProbe), false);
    assert.equal(innerShadow.activeElement, nestedInput);
    await new Promise(resolve => setTimeout(resolve, 20));
    assert.equal(nestedInput.reportValidityCalls, 1);
  });

  test('#showNativePopup toggles FACE validity before control.reportValidity() without leaving the host valid during inner invalid listeners', () => {
    class DismissRestoreControl extends WebUIFormElement {
      inputEl!: HTMLInputElement;
      setup(control: HTMLInputElement): void {
        this.inputEl = control;
        this.$delegateNativeValidation(control);
      }
      setConstraint(flags: ValidityStateFlags, message?: string): void {
        this.$setValidity(flags, message, this.inputEl);
      }
      setDirectInvalid(flags: ValidityStateFlags, message: string): void {
        this.internals.setValidity(flags, message, this.inputEl);
      }
      clearDirect(): void {
        this.internals.setValidity({});
      }
      reportDirect(control: HTMLInputElement): boolean {
        return this.$reportNativeValidity(control);
      }
    }

    const el = new DismissRestoreControl();
    const host = el as unknown as FakeHTMLElement;
    const shadow = new FakeShadowRoot(host);
    const inner = new FakeNativeControl();
    host.shadowRoot = shadow;
    shadow.append(inner);
    markHydrated(el);
    el.setup(inner as unknown as HTMLInputElement);
    const internals = getFakeInternals(el);

    const observedDuringReport: Array<{
      internalsValid: boolean;
      internalsMessage: string;
      innerMessage: string;
      precededByClearAndRestore: boolean;
    }> = [];
    const origReport = inner.reportValidity.bind(inner);
    inner.reportValidity = () => {
      const prevTwo = internals.validityCalls.slice(-2);
      const clearedFirst =
        prevTwo.length === 2 &&
        Object.keys(prevTwo[0].flags).length === 0 &&
        prevTwo[0].message === undefined;
      const restoredSecond =
        prevTwo.length === 2 &&
        Object.keys(prevTwo[1].flags).length > 0 &&
        prevTwo[1].message === internals.validationMessage;
      observedDuringReport.push({
        internalsValid: internals.validity.valid,
        internalsMessage: internals.validationMessage,
        innerMessage: inner.validationMessage,
        precededByClearAndRestore: clearedFirst && restoredSecond,
      });
      return origReport();
    };

    // 1. Native constraint validity where control already has matching validationMessage.
    inner.validity.update({ valueMissing: true });
    inner.validationMessage = 'Please fill out this field.';
    el.setConstraint({ valueMissing: true }, 'Please fill out this field.');
    assert.equal(el.reportValidity(), false);
    assert.deepEqual(observedDuringReport.at(-1), {
      internalsValid: false,
      internalsMessage: 'Please fill out this field.',
      innerMessage: 'Please fill out this field.',
      precededByClearAndRestore: true,
    });
    assert.equal(el.validity.valueMissing, true);
    assert.equal(el.validity.valid, false);
    assert.equal(el.validationMessage, 'Please fill out this field.');
    assert.equal(internals.validityCalls.at(-1)?.anchor, inner as unknown as HTMLElement);
    assert.deepEqual(inner.customValidityHistory, [], 'matching native message must not call setCustomValidity');

    // 2. Host custom validity preserves temporary control.setCustomValidity() across FACE toggle.
    inner.validity.update({});
    inner.validationMessage = '';
    el.setConstraint({});
    el.setCustomValidity('Username is taken.');
    assert.equal(el.reportValidity(), false);
    assert.deepEqual(observedDuringReport.at(-1), {
      internalsValid: false,
      internalsMessage: 'Username is taken.',
      innerMessage: 'Username is taken.',
      precededByClearAndRestore: true,
    });
    assert.equal(el.validity.customError, true);
    assert.equal(el.validationMessage, 'Username is taken.');
    assert.equal(internals.validityCalls.at(-1)?.anchor, inner as unknown as HTMLElement);
    assert.equal(inner.validationMessage, 'Username is taken.', 'restoring FACE validity must not clear inner popup validity');
    inner.fire('input');
    assert.equal(inner.validationMessage, '', 'typing still clears temporary native custom validity');

    // 2b. Host custom validity overriding an already-natively-invalid inner control restores cleanly.
    inner.validity.update({ valueMissing: true });
    inner.validationMessage = 'Please fill out this field.';
    el.setConstraint({ valueMissing: true }, 'Please fill out this field.');
    el.setCustomValidity('Custom required override.');
    assert.equal(el.reportValidity(), false);
    assert.deepEqual(observedDuringReport.at(-1), {
      internalsValid: false,
      internalsMessage: 'Custom required override.',
      innerMessage: 'Custom required override.',
      precededByClearAndRestore: true,
    });
    assert.equal(el.validity.valueMissing, true);
    assert.equal(el.validity.customError, true);
    assert.equal(el.validationMessage, 'Custom required override.');
    assert.equal(inner.validationMessage, 'Custom required override.');
    el.setCustomValidity('');
    assert.equal(el.validity.valueMissing, true);
    assert.equal(el.validity.customError, false);
    assert.equal(el.validationMessage, 'Please fill out this field.');
    assert.equal(inner.validity.customError, false);

    // 3. Direct internals.setValidity() overriding an earlier $setValidity() preserves live flags and message.
    el.setConstraint({ valueMissing: true }, 'Stale cached required');
    el.setDirectInvalid({ patternMismatch: true }, 'Digits only');
    assert.equal(el.reportValidity(), false);
    assert.deepEqual(observedDuringReport.at(-1), {
      internalsValid: false,
      internalsMessage: 'Digits only',
      innerMessage: 'Digits only',
      precededByClearAndRestore: true,
    });
    assert.equal(el.validity.patternMismatch, true);
    assert.equal(el.validity.valueMissing, false);
    assert.equal(el.validationMessage, 'Digits only');
    assert.equal(internals.validityCalls.at(-1)?.anchor, inner as unknown as HTMLElement);
    inner.fire('input');

    // 4. Explicit $reportNativeValidity(control) without $delegateNativeValidation preserves control as anchor.
    const standalone = new DismissRestoreControl();
    const standaloneHost = standalone as unknown as FakeHTMLElement;
    const standaloneShadow = new FakeShadowRoot(standaloneHost);
    const standaloneInner = new FakeNativeControl();
    standaloneHost.shadowRoot = standaloneShadow;
    standaloneShadow.append(standaloneInner);
    standalone.inputEl = standaloneInner as unknown as HTMLInputElement;
    markHydrated(standalone);
    standalone.setDirectInvalid({ valueMissing: true }, 'Direct without delegation');
    assert.equal(standalone.reportDirect(standaloneInner as unknown as HTMLInputElement), false);
    assert.equal(
      getFakeInternals(standalone).validityCalls.at(-1)?.anchor,
      standaloneInner as unknown as HTMLElement,
      'restoration must fall back to the reported control anchor when no delegation or $setValidity anchor is stored',
    );

    // 5. Exception thrown inside control.reportValidity() leaves host invalid with flags, message, and anchor intact.
    el.setConstraint({ valueMissing: true }, 'Required field');
    inner.reportValidity = () => {
      assert.equal(internals.validity.valid, false, 'host must remain invalid during control.reportValidity()');
      throw new Error('synthetic invalid listener failure');
    };
    assert.throws(() => el.reportValidity(), /synthetic invalid listener failure/);
    assert.equal(el.validity.valueMissing, true);
    assert.equal(el.validationMessage, 'Required field');
    assert.equal(internals.validityCalls.at(-1)?.anchor, inner as unknown as HTMLElement);

    // 6. Re-entrant validity clears inside control.reportValidity() (both $setValidity({}) and direct internals.setValidity({})) stay cleared.
    inner.reportValidity = () => {
      el.setConstraint({});
      return origReport();
    };
    assert.equal(el.reportValidity(), false);
    assert.equal(el.validity.valid, true, 'clearing via $setValidity({}) during reportValidity must not be overwritten');
    assert.equal(el.validationMessage, '');

    el.setDirectInvalid({ patternMismatch: true }, 'Direct error');
    inner.reportValidity = () => {
      el.clearDirect();
      return origReport();
    };
    assert.equal(el.reportValidity(), false);
    assert.equal(el.validity.valid, true, 'clearing via internals.setValidity({}) during reportValidity must not be overwritten');
    assert.equal(el.validationMessage, '');
  });

  test('schedules popup reporting via queueMicrotask before macrotasks and guards watcher cleanup, cancellation, remounts, and fallbacks', async () => {
    class MicrotaskControl extends WebUIFormElement {
      inputEl!: HTMLInputElement;
      setup(control: HTMLInputElement): void {
        this.inputEl = control;
        this.$delegateNativeValidation(control);
        this.$setValidity({ valueMissing: true }, 'Required', control);
      }
      clearValidity(): void {
        this.$setValidity({});
      }
      setInvalid(msg: string): void {
        this.$setValidity({ valueMissing: true }, msg, this.inputEl);
      }
    }

    const el = new MicrotaskControl();
    const host = el as unknown as FakeHTMLElement;
    const shadow = new FakeShadowRoot(host);
    const inner = new FakeNativeControl();
    host.shadowRoot = shadow;
    shadow.append(inner);
    markHydrated(el);
    el.setup(inner as unknown as HTMLInputElement);
    const internals = getFakeInternals(el);

    const flushMicrotasks = async (): Promise<void> => {
      await Promise.resolve();
      await Promise.resolve();
    };

    // 1. Unfocused interactive validation runs in a microtask BEFORE any macrotask.
    fakeRoot.activeElement = null;
    shadow.activeElement = null;
    host.dispatchEvent(createFakeEvent('invalid', host));
    fakeRoot.activeElement = host;
    shadow.activeElement = inner;
    assert.equal(inner.reportValidityCalls, 0, 'must not run synchronously inside invalid');
    await flushMicrotasks();
    assert.equal(inner.reportValidityCalls, 1, 'unfocused validation must run in microtask without waiting for setTimeout');
    assert.equal(shadow.captureListeners.get('focus')?.size ?? 0, 0, 'focus watcher must disarm on microtask report');

    // 2. Focused interactive probe validation runs in a microtask BEFORE any macrotask.
    host.dispatchEvent(createFakeEvent('invalid', host));
    const probe = internals.validityCalls.at(-1)?.anchor as unknown as FakeProbeElement;
    assert.ok(probe instanceof FakeProbeElement);
    probe.focus();
    assert.equal(inner.reportValidityCalls, 1, 'probe focus defers reportValidity to microtask');
    await flushMicrotasks();
    assert.equal(inner.reportValidityCalls, 2, 'focused validation must run in microtask without waiting for setTimeout');

    // 3. Empty-JS-stack native submit click: initial unfocused microtask drains BEFORE focus lands,
    // then Blink focuses inner control, and the focus watcher triggers reportValidity in the next microtask.
    fakeRoot.activeElement = null;
    shadow.activeElement = null;
    host.dispatchEvent(createFakeEvent('invalid', host));
    await flushMicrotasks();
    assert.equal(inner.reportValidityCalls, 2, 'must not report while control is still unfocused');
    assert.equal(shadow.captureListeners.get('focus')?.size, 1, 'focus watcher remains armed for native submit focus');
    inner.focus();
    await flushMicrotasks();
    assert.equal(inner.reportValidityCalls, 3, 'focus landing on control triggers microtask popup report');
    assert.equal(shadow.captureListeners.get('focus')?.size ?? 0, 0, 'focus watcher cleans up immediately');

    // 4. Generation guard cancels stale microtask when validity is cleared and re-invalidated synchronously.
    fakeRoot.activeElement = null;
    shadow.activeElement = null;
    host.dispatchEvent(createFakeEvent('invalid', host));
    fakeRoot.activeElement = host;
    shadow.activeElement = inner;
    el.clearValidity();
    el.setInvalid('Fresh error');
    await flushMicrotasks();
    assert.equal(inner.reportValidityCalls, 3, 'clearing validity cancels pending popup microtask');

    // 5. Generation guard cancels stale microtask across synchronous disconnect + reconnect.
    fakeRoot.activeElement = null;
    shadow.activeElement = null;
    host.dispatchEvent(createFakeEvent('invalid', host));
    fakeRoot.activeElement = host;
    shadow.activeElement = inner;
    host.isConnected = false;
    el.disconnectedCallback();
    host.isConnected = true;
    el.connectedCallback();
    await flushMicrotasks();
    assert.equal(inner.reportValidityCalls, 3, 'disconnected microtask must no-op even after synchronous reconnect');

    // 6. Unfocused invalid with no subsequent focus releases its capture focus listener on the fallback timer.
    fakeRoot.activeElement = null;
    shadow.activeElement = null;
    host.dispatchEvent(createFakeEvent('invalid', host));
    await flushMicrotasks();
    assert.equal(shadow.captureListeners.get('focus')?.size, 1);
    await new Promise(resolve => setTimeout(resolve, 20));
    assert.equal(shadow.captureListeners.get('focus')?.size ?? 0, 0, 'fallback timer must release unused focus watcher');
    assert.equal(inner.reportValidityCalls, 3, 'silent unfocused invalid must not report popup');

    // 7. Canceling invalid BEFORE the queued microtask releases the focus watcher immediately and blocks late focus.
    fakeRoot.activeElement = null;
    shadow.activeElement = null;
    const cancelBefore = createFakeEvent('invalid', host);
    host.dispatchEvent(cancelBefore);
    cancelBefore.preventDefault();
    await flushMicrotasks();
    assert.equal(shadow.captureListeners.get('focus')?.size ?? 0, 0, 'prevented invalid must release focus watcher in microtask');
    inner.focus();
    await flushMicrotasks();
    assert.equal(inner.reportValidityCalls, 3, 'late focus after canceled invalid must not report popup');

    // 8. Canceling invalid AFTER the first microtask (native submit between listeners) suppresses late focus and cleans up.
    fakeRoot.activeElement = null;
    shadow.activeElement = null;
    const cancelAfter = createFakeEvent('invalid', host);
    host.dispatchEvent(cancelAfter);
    await flushMicrotasks();
    assert.equal(shadow.captureListeners.get('focus')?.size, 1);
    cancelAfter.preventDefault();
    inner.focus();
    await flushMicrotasks();
    assert.equal(shadow.captureListeners.get('focus')?.size ?? 0, 0, 'focus watcher must clean up on canceled late focus');
    assert.equal(inner.reportValidityCalls, 3, 'canceled invalid must suppress focus-triggered popup');

    // 9. Mid-dispatch focus (event.eventPhase === 2) defers until dispatch finishes so a later listener can still cancel.
    fakeRoot.activeElement = null;
    shadow.activeElement = null;
    const midDispatchCanceled = createFakeEvent('invalid', host);
    midDispatchCanceled.eventPhase = 2;
    host.dispatchEvent(midDispatchCanceled);
    inner.focus();
    await flushMicrotasks();
    assert.equal(inner.reportValidityCalls, 3, 'must not report while invalid event is still mid-dispatch');
    // Later listener cancels the event and dispatch completes.
    midDispatchCanceled.preventDefault();
    midDispatchCanceled.eventPhase = 0;
    await new Promise(resolve => setTimeout(resolve, 20));
    assert.equal(inner.reportValidityCalls, 3, 'later preventDefault() must cancel deferred mid-dispatch report');

    // 9b. Uncanceled mid-dispatch focus reports cleanly once dispatch completes.
    fakeRoot.activeElement = null;
    shadow.activeElement = null;
    const midDispatchAllowed = createFakeEvent('invalid', host);
    midDispatchAllowed.eventPhase = 2;
    host.dispatchEvent(midDispatchAllowed);
    inner.focus();
    await flushMicrotasks();
    assert.equal(inner.reportValidityCalls, 3, 'still waits while eventPhase !== 0');
    midDispatchAllowed.eventPhase = 0;
    await new Promise(resolve => setTimeout(resolve, 20));
    assert.equal(inner.reportValidityCalls, 4, 'uncanceled mid-dispatch focus reports once dispatch completes');

    // 9c. Confirmed mid-dispatch focus that moves away before dispatch ends still releases FLAG_POPUP_QUEUED
    // (leaving unconfirmed focus watchers intact when unfocused), so later native submits keep delegating.
    fakeRoot.activeElement = null;
    shadow.activeElement = null;
    const midDispatchBounce = createFakeEvent('invalid', host);
    midDispatchBounce.eventPhase = 2;
    host.dispatchEvent(midDispatchBounce);
    // Initial unconfirmed microtask drains while still unfocused and mid-dispatch -> focus watcher stays armed.
    await flushMicrotasks();
    assert.equal(shadow.captureListeners.get('focus')?.size, 1, 'unconfirmed focus watcher must stay armed');
    // Later invalid listener focuses inner control (arming confirmed report) then moves focus back away.
    inner.focus();
    fakeRoot.activeElement = { id: 'submit-btn' };
    shadow.activeElement = null;
    await flushMicrotasks();
    midDispatchBounce.eventPhase = 0;
    await new Promise(resolve => setTimeout(resolve, 20));
    assert.equal(inner.reportValidityCalls, 4, 'unfocused control after bounce must not show popup');
    // Subsequent native submit of the still-invalid field must not be blocked by a leaked FLAG_POPUP_QUEUED.
    fakeRoot.activeElement = null;
    shadow.activeElement = null;
    host.dispatchEvent(createFakeEvent('invalid', host));
    await flushMicrotasks();
    inner.focus();
    await flushMicrotasks();
    assert.equal(inner.reportValidityCalls, 5, 'subsequent native submit must still delegate after mid-dispatch focus bounce');

    // 10. Stopped focus propagation fallback: after initial microtask drains unfocused,
    // focus moves to inner without delivering a capture focus event to shadowRoot.
    fakeRoot.activeElement = null;
    shadow.activeElement = null;
    host.dispatchEvent(createFakeEvent('invalid', host));
    await flushMicrotasks();
    assert.equal(inner.reportValidityCalls, 5);
    fakeRoot.activeElement = host;
    shadow.activeElement = inner;
    await new Promise(resolve => setTimeout(resolve, 20));
    assert.equal(inner.reportValidityCalls, 6, 'guarded fallback timeout must report when focus propagation was stopped');
    assert.equal(shadow.captureListeners.get('focus')?.size ?? 0, 0);

    // 11. Focus watcher recognizes replacement w-ref control mounted during invalid dispatch.
    fakeRoot.activeElement = null;
    shadow.activeElement = null;
    host.dispatchEvent(createFakeEvent('invalid', host));
    await flushMicrotasks();
    shadow.remove(inner);
    const replacement = new FakeNativeControl();
    shadow.append(replacement);
    el.inputEl = replacement as unknown as HTMLInputElement;
    replacement.focus();
    await flushMicrotasks();
    assert.equal(replacement.reportValidityCalls, 1, 'focus watcher must recognize replacement w-ref control');
    assert.equal(shadow.captureListeners.get('focus')?.size ?? 0, 0);
  });

  test('direct insertBefore() reparenting (isConnected === true) restores single invalid listener cleanly', async () => {
    class ReparentControl extends WebUIFormElement {
      inputEl!: HTMLInputElement;
      delegate(control: HTMLInputElement | null): void {
        this.$delegateNativeValidation(control);
      }
      invalidate(): void {
        this.$setValidity({ valueMissing: true }, 'Required during reparent');
      }
    }

    const el = new ReparentControl();
    const host = el as unknown as FakeHTMLElement;
    const shadow = new FakeShadowRoot(host);
    const inner = new FakeNativeControl();
    host.shadowRoot = shadow;
    shadow.append(inner);
    el.inputEl = inner as unknown as HTMLInputElement;
    markHydrated(el);
    el.delegate(el.inputEl);
    el.invalidate();
    assert.equal(host.listeners.get('invalid')?.size, 1);

    // Direct insertBefore() reparenting fires disconnectedCallback -> connectedCallback with isConnected === true.
    host.isConnected = true;
    el.disconnectedCallback();
    el.connectedCallback();
    assert.equal(host.listeners.get('invalid')?.size, 1, 'connected reparent must preserve a single invalid listener');

    // Subsequent invalid event delegates cleanly after reparenting.
    fakeRoot.activeElement = null;
    shadow.activeElement = null;
    host.dispatchEvent(createFakeEvent('invalid', host));
    fakeRoot.activeElement = host;
    shadow.activeElement = inner;
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(inner.reportValidityCalls, 1, 'delegated validation must still report after connected reparent');
    assert.equal(inner.validationMessage, 'Required during reparent');
  });
});
