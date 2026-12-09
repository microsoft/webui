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
  defaultPrevented: boolean;
  preventDefault(): void;
}

function createFakeEvent(type: string, target?: unknown): FakeEvent {
  const event: FakeEvent = {
    type,
    target,
    defaultPrevented: false,
    preventDefault() {
      event.defaultPrevented = true;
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

  append(node: unknown): void {
    this.nodes.add(node);
    if (node && typeof node === 'object') {
      (node as { _root?: unknown })._root = this;
    }
  }

  remove(node: unknown): void {
    this.nodes.delete(node);
    if (node && typeof node === 'object' && (node as { _root?: unknown })._root === this) {
      (node as { _root?: unknown })._root = undefined;
    }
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
}

class FakeNativeControl {
  isConnected = true;
  validationMessage = '';
  readonly validity = new FakeValidityState();
  customValidityHistory: string[] = [];
  reportValidityCalls = 0;
  readonly listeners = new Map<string, Set<EventListener>>();
  _root?: FakeShadowRoot;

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
    const event = createFakeEvent(type, this) as unknown as Event;
    for (const listener of [...(this._root?.captureListeners.get(type) ?? [])]) {
      listener(event);
    }
    for (const listener of [...(this.listeners.get(type) ?? [])]) {
      listener(event);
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
      listener(event);
    }
    for (const listener of [...(this.listeners.get(event.type) ?? [])]) {
      listener(event);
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
    __webui: { templates: {} },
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
  target['$hydrated'] = true;
  target['$ready'] = true;
  target['$root'] = {
    meta: { h: '' },
    targets: [],
    conds: [],
    repeats: [],
    nodes: [],
    container: null,
  };
  (target['$reconcileAuthoredState'] as () => boolean)();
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

    // Reconnect triggers $reconcileAuthoredState().
    (el as unknown as FakeHTMLElement).isConnected = true;
    (el as unknown as { $reconcileAuthoredState(): boolean }).$reconcileAuthoredState();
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
});
