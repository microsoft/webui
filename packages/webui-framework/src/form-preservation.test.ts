// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import {
  enterFormHydration,
  isUserEditedControl,
  leaveFormHydration,
  shouldPreserveFormEdit,
} from './form-preservation.js';

interface FakeInput {
  localName: string;
  type?: string;
  name?: string;
  form?: unknown;
  isConnected: boolean;
  value: string;
  defaultValue: string;
  checked?: boolean;
  defaultChecked?: boolean;
  selectionStart: number | null;
  selectionEnd: number | null;
  selectionDirection: 'forward' | 'backward' | 'none' | null;
  focusCalls: Array<FocusOptions | undefined>;
  selectionCalls: Array<[number, number, string | undefined]>;
  focus(options?: FocusOptions): void;
  setSelectionRange(start: number, end: number, dir?: 'forward' | 'backward' | 'none'): void;
  getRootNode?: () => unknown;
}

function makeInput(overrides: Partial<FakeInput> = {}): FakeInput {
  const input: FakeInput = {
    localName: 'input',
    type: 'text',
    isConnected: true,
    value: 'hello world',
    defaultValue: 'hello world',
    selectionStart: 5,
    selectionEnd: 5,
    selectionDirection: 'none',
    focusCalls: [],
    selectionCalls: [],
    focus(options?: FocusOptions) {
      this.focusCalls.push(options);
    },
    setSelectionRange(start: number, end: number, dir?: 'forward' | 'backward' | 'none') {
      this.selectionStart = start;
      this.selectionEnd = end;
      this.selectionDirection = dir ?? 'none';
      this.selectionCalls.push([start, end, dir]);
    },
    ...overrides,
  };
  return input;
}

test('enterFormHydration and leaveFormHydration restore disturbed selection and direction in Shadow DOM', () => {
  const input = makeInput({
    selectionStart: 2,
    selectionEnd: 7,
    selectionDirection: 'backward',
  });
  const shadowRoot = { activeElement: input } as unknown as ShadowRoot;
  const host = { ownerDocument: { activeElement: null } } as unknown as HTMLElement;

  const state = enterFormHydration(shadowRoot, host, true);
  assert.ok(Array.isArray(state), 'focused selectable control allocates a snapshot tuple');

  // Simulate hydration mutation jumping caret to end and blurring.
  input.selectionStart = 11;
  input.selectionEnd = 11;
  input.selectionDirection = 'none';
  (shadowRoot as unknown as { activeElement: unknown }).activeElement = null;

  leaveFormHydration(shadowRoot, host, state, true);
  assert.deepEqual(input.focusCalls, [{ preventScroll: true }]);
  assert.deepEqual(input.selectionCalls, [[2, 7, 'backward']]);
  assert.equal(input.selectionStart, 2);
  assert.equal(input.selectionEnd, 7);
  assert.equal(input.selectionDirection, 'backward');
});

test('leaveFormHydration skips setSelectionRange when selection is undisturbed', () => {
  const textarea = makeInput({
    localName: 'textarea',
    selectionStart: 3,
    selectionEnd: 3,
    selectionDirection: 'forward',
  });
  const doc = { activeElement: textarea };
  const host = {
    ownerDocument: doc,
    getRootNode: () => doc,
    contains: (node: unknown) => node === textarea,
  } as unknown as HTMLElement;

  const state = enterFormHydration(host, host, true);
  leaveFormHydration(host, host, state, true);
  assert.deepEqual(textarea.focusCalls, []);
  assert.deepEqual(textarea.selectionCalls, []);
});

test('enterFormHydration avoids allocation when unfocused or on non-selectable input types', () => {
  const host = {
    ownerDocument: { activeElement: null },
    getRootNode: () => ({ activeElement: null }),
    contains: () => false,
  } as unknown as HTMLElement;

  const unfocused = enterFormHydration(host, host, true);
  assert.equal(unfocused, null);
  leaveFormHydration(host, host, unfocused, true);

  // Input type="email" / "number" / "checkbox" can return null or throw on selectionStart.
  const checkbox = makeInput({
    type: 'checkbox',
    selectionStart: null,
    selectionEnd: null,
  });
  const throwingEmail = makeInput({ type: 'email' });
  Object.defineProperty(throwingEmail, 'selectionStart', {
    get() {
      throw new DOMException('Selection not supported', 'InvalidStateError');
    },
  });

  for (const active of [checkbox, throwingEmail]) {
    const root = { activeElement: active } as unknown as ShadowRoot;
    const state = enterFormHydration(root, host, true);
    assert.equal(state, null, 'non-selectable input must not throw or allocate snapshot');
    leaveFormHydration(root, host, state, true);
  }
});

test('enterFormHydration ignores focused inputs outside the Light DOM host', () => {
  const outsideInput = makeInput({ selectionStart: 1, selectionEnd: 4 });
  const doc = { activeElement: outsideInput };
  const host = {
    ownerDocument: doc,
    getRootNode: () => doc,
    contains: () => false,
  } as unknown as HTMLElement;

  const state = enterFormHydration(host, host, true);
  assert.equal(state, null);
  leaveFormHydration(host, host, state, true);
});

test('isUserEditedControl detects dirty input, textarea, checkbox, 2/3-way radio, and single/multi select', () => {
  // Text input & textarea
  const dirtyText = makeInput({ value: 'typed', defaultValue: 'initial' }) as unknown as Element;
  const cleanText = makeInput({ value: 'initial', defaultValue: 'initial' }) as unknown as Element;
  assert.equal(isUserEditedControl(dirtyText, 'value'), true);
  assert.equal(isUserEditedControl(cleanText, 'value'), false);
  assert.equal(isUserEditedControl(dirtyText, 'class'), false);

  const dirtyArea = makeInput({
    localName: 'textarea',
    value: 'draft note',
    defaultValue: 'ssr note',
  }) as unknown as Element;
  assert.equal(isUserEditedControl(dirtyArea, 'value'), true);

  // Checkbox & client-only indeterminate
  const dirtyBox = makeInput({
    type: 'checkbox',
    checked: true,
    defaultChecked: false,
  }) as unknown as Element;
  assert.equal(isUserEditedControl(dirtyBox, 'checked'), true);
  assert.equal(isUserEditedControl(dirtyBox, 'indeterminate'), false);

  // 3-way radio group without a form owner: user switched from free -> pro; setting team=true must not clobber pro.
  const radioFree = makeInput({ type: 'radio', name: 'plan', form: null, checked: false, defaultChecked: true });
  const radioPro = makeInput({ type: 'radio', name: 'plan', form: null, checked: true, defaultChecked: false });
  const radioTeam = makeInput({ type: 'radio', name: 'plan', form: null, checked: false, defaultChecked: false });
  const scope = { querySelectorAll: () => [radioFree, radioPro, radioTeam] };
  radioFree.getRootNode = () => scope;
  radioPro.getRootNode = () => scope;
  radioTeam.getRootNode = () => scope;
  assert.equal(isUserEditedControl(radioFree as unknown as Element, 'checked'), true);
  assert.equal(isUserEditedControl(radioPro as unknown as Element, 'checked'), true);
  assert.equal(isUserEditedControl(radioTeam as unknown as Element, 'checked'), true);

  // Form-owned radio group with an external `form="id"` radio outside the <form> subtree:
  // form.querySelectorAll misses the external radio, so form.elements must be scanned.
  const extForm: { elements: unknown[]; querySelectorAll: () => unknown[] } = {
    elements: [],
    querySelectorAll: () => [formRadioFree, formRadioTeam],
  };
  const formRadioFree = makeInput({ type: 'radio', name: 'ext-plan', form: extForm, checked: false, defaultChecked: true });
  const formRadioTeam = makeInput({ type: 'radio', name: 'ext-plan', form: extForm, checked: false, defaultChecked: false });
  const extRadioPro = makeInput({ type: 'radio', name: 'ext-plan', form: extForm, checked: true, defaultChecked: false });
  const unrelatedText = makeInput({ type: 'text', name: 'ext-plan', form: extForm, value: 'x', defaultValue: 'y' });
  extForm.elements = [formRadioFree, formRadioTeam, unrelatedText, extRadioPro];
  assert.equal(isUserEditedControl(formRadioTeam as unknown as Element, 'checked'), true);
  // Untouched form-owned group returns false.
  extRadioPro.checked = false;
  formRadioFree.checked = true;
  assert.equal(isUserEditedControl(formRadioTeam as unknown as Element, 'checked'), false);

  // Single-select with explicit defaultSelected
  type FakeParent = { localName: string; disabled?: boolean; parentElement?: FakeParent | null };
  const makeOption = (
    selected: boolean,
    defaultSelected: boolean,
    disabled = false,
    parentElement?: FakeParent | null,
  ) => ({
    localName: 'option',
    selected,
    defaultSelected,
    disabled,
    parentElement: parentElement ?? null,
    closest: () => select,
  });
  let select: { localName: string; multiple: boolean; size: number; disabled?: boolean; options: ReturnType<typeof makeOption>[] };
  const optA = makeOption(false, true);
  const optB = makeOption(true, false);
  const optC = makeOption(false, false);
  select = { localName: 'select', multiple: false, size: 0, options: [optA, optB, optC] };
  assert.equal(isUserEditedControl(optA as unknown as Element, 'selected'), true);
  assert.equal(isUserEditedControl(optB as unknown as Element, 'selected'), true);
  assert.equal(isUserEditedControl(optC as unknown as Element, 'selected'), true);

  // Single-select with NO defaultSelected: first non-disabled option is browser default (untouched).
  const implA = makeOption(true, false);
  const implB = makeOption(false, false);
  select = { localName: 'select', multiple: false, size: 0, options: [implA, implB] };
  assert.equal(isUserEditedControl(implA as unknown as Element, 'selected'), false);
  assert.equal(isUserEditedControl(implB as unknown as Element, 'selected'), false);

  // Disabled <optgroup> makes its descendant options effectively disabled for implicit default,
  // even when wrapped in an intermediate container, while explicit defaultSelected still wins.
  select = { localName: 'select', multiple: false, size: 0, options: [] };
  const disabledGroup: FakeParent = { localName: 'optgroup', disabled: true, parentElement: select };
  const wrappedInDisabledGroup: FakeParent = { localName: 'div', parentElement: disabledGroup };
  const enabledGroup: FakeParent = { localName: 'optgroup', disabled: false, parentElement: select };
  const grpOptDisabled = makeOption(false, false, false, disabledGroup);
  const grpOptWrapped = makeOption(false, false, false, wrappedInDisabledGroup);
  const grpOptFirstEnabled = makeOption(true, false, false, enabledGroup);
  const grpOptTarget = makeOption(false, false, false, enabledGroup);
  select.options = [grpOptDisabled, grpOptWrapped, grpOptFirstEnabled, grpOptTarget];
  assert.equal(
    isUserEditedControl(grpOptTarget as unknown as Element, 'selected'),
    false,
    'untouched select with disabled first optgroup must not suppress queued selection update',
  );
  // Once user selects another enabled option, it is detected as edited.
  grpOptFirstEnabled.selected = false;
  grpOptTarget.selected = true;
  assert.equal(isUserEditedControl(grpOptFirstEnabled as unknown as Element, 'selected'), true);

  // Explicit defaultSelected inside disabled <optgroup> remains the default (untouched).
  const grpExplicit = makeOption(true, true, false, disabledGroup);
  const grpOther = makeOption(false, false, false, enabledGroup);
  select.options = [grpExplicit, grpOther];
  assert.equal(isUserEditedControl(grpOther as unknown as Element, 'selected'), false);

  // Disabled <select> itself still implicitly selects its first non-disabled option (untouched).
  select = { localName: 'select', multiple: false, size: 0, disabled: true, options: [] };
  const disSelA = makeOption(true, false, false, select);
  const disSelB = makeOption(false, false, false, select);
  select.options = [disSelA, disSelB];
  assert.equal(isUserEditedControl(disSelB as unknown as Element, 'selected'), false);

  // Multi-select checks each option independently.
  const mulA = makeOption(true, true);
  const mulB = makeOption(true, false);
  select = { localName: 'select', multiple: true, size: 4, options: [mulA, mulB] };
  assert.equal(isUserEditedControl(mulA as unknown as Element, 'selected'), false);
  assert.equal(isUserEditedControl(mulB as unknown as Element, 'selected'), true);
});

test('shouldPreserveFormEdit scopes preservation and caches radio/select untouched status across clearing writes', () => {
  const hostA = { ownerDocument: { activeElement: null } } as unknown as HTMLElement;
  const hostB = { ownerDocument: { activeElement: null } } as unknown as HTMLElement;
  const dirtyInput = makeInput({ value: 'user', defaultValue: 'ssr' }) as unknown as Element;

  assert.equal(shouldPreserveFormEdit(hostA, dirtyInput, 'value'), false);

  const state = enterFormHydration(hostA, hostA, true);
  assert.equal(shouldPreserveFormEdit(hostA, dirtyInput, 'value'), true);
  assert.equal(shouldPreserveFormEdit(hostB, dirtyInput, 'value'), false);

  // Untouched radio group: clearing SSR-checked radio A before checking radio B must not treat B as user-edited.
  const rA = makeInput({ type: 'radio', name: 'tier', form: null, checked: true, defaultChecked: true });
  const rB = makeInput({ type: 'radio', name: 'tier', form: null, checked: false, defaultChecked: false });
  const rScope = { querySelectorAll: () => [rA, rB] };
  rA.getRootNode = () => rScope;
  rB.getRootNode = () => rScope;
  assert.equal(shouldPreserveFormEdit(hostA, rA as unknown as Element, 'checked'), false);
  rA.checked = false; // hydration clears SSR default first
  assert.equal(
    shouldPreserveFormEdit(hostA, rB as unknown as Element, 'checked'),
    false,
    'follow-up write to untouched radio group must reuse cached untouched status',
  );

  // Untouched size="2" select: clearing SSR-selected option A before selecting option B must not suppress B.
  const selSize2 = { localName: 'select', multiple: false, size: 2, options: [] as Array<{ localName: string; selected: boolean; defaultSelected: boolean; disabled: boolean; parentElement: unknown; closest: () => unknown }> };
  const sOptA = { localName: 'option', selected: true, defaultSelected: true, disabled: false, parentElement: selSize2, closest: () => selSize2 };
  const sOptB = { localName: 'option', selected: false, defaultSelected: false, disabled: false, parentElement: selSize2, closest: () => selSize2 };
  selSize2.options = [sOptA, sOptB];
  assert.equal(shouldPreserveFormEdit(hostA, sOptA as unknown as Element, 'selected'), false);
  sOptA.selected = false; // hydration clears SSR default first
  assert.equal(
    shouldPreserveFormEdit(hostA, sOptB as unknown as Element, 'selected'),
    false,
    'follow-up write to untouched select must reuse cached untouched status',
  );

  leaveFormHydration(hostA, hostA, state, true);
  assert.equal(shouldPreserveFormEdit(hostA, dirtyInput, 'value'), false);
});

test('TemplateElement skips activeElement inspection entirely when TemplateMeta.fc is absent', async () => {
  const savedWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
  const savedDocument = Object.getOwnPropertyDescriptor(globalThis, 'document');
  const savedHtml = Object.getOwnPropertyDescriptor(globalThis, 'HTMLElement');
  const savedCustom = Object.getOwnPropertyDescriptor(globalThis, 'customElements');

  let activeElementReads = 0;
  const mockDoc = {
    readyState: 'complete',
    getElementById: () => null,
    querySelector: () => null,
    get activeElement() {
      activeElementReads++;
      return null;
    },
    createTextNode: (data: string) => ({ nodeType: 3, data, parentNode: null, previousSibling: null, nextSibling: null }),
  };

  class FakeBase {
    localName = 'non-form-card';
    isConnected = true;
    ownerDocument = mockDoc;
    shadowRoot: ShadowRoot | null = null;
    firstChild: Node | null = null;
    lastChild: Node | null = null;
    childNodes: Node[] = [];
    getRootNode() { return mockDoc; }
    contains() { return false; }
    hasAttribute() { return false; }
    getAttribute() { return null; }
  }

  Object.defineProperties(globalThis, {
    HTMLElement: { configurable: true, value: FakeBase },
    window: {
      configurable: true,
      value: Object.assign(new EventTarget(), {
        __webui: {
          state: { title: 'Hello' },
        },
      }),
    },
    document: { configurable: true, value: mockDoc },
    customElements: {
      configurable: true,
      value: { get: () => undefined, define() {}, upgrade() {} },
    },
  });

  try {
    const { AotElement, registerAotTemplates, startRuntime } = await import('./element.js');
    const { _fh, _vw } = await import('./element/dom.js');
    const noop = (): void => {};
    const makeSpec = (withForm: boolean) => ({
      r: {
        h: { h: '' },
        m: 0 as const,
        y: (_h: unknown, root: Node) => _vw(root as ParentNode & Node, undefined, undefined, 0, 0, 0, noop),
        p: noop,
      },
      ...(withForm ? { fc: _fh } : {}),
    });
    registerAotTemplates({
      'plain-card': makeSpec(false),
      'form-card': makeSpec(true),
    });
    startRuntime();
    const el = new AotElement() as unknown as FakeBase & { connectedCallback(): void };
    const text = { nodeType: 3, data: 'Hello', parentNode: null as unknown, previousSibling: null, nextSibling: null };
    const h1 = {
      nodeType: 1,
      localName: 'h1',
      firstChild: text,
      lastChild: text,
      nextSibling: null,
      previousSibling: null,
      parentNode: el,
      insertBefore(node: Node) { return node; },
    };
    text.parentNode = h1;
    el.firstChild = h1 as unknown as Node;
    el.lastChild = h1 as unknown as Node;
    el.connectedCallback();

    assert.equal(activeElementReads, 0, 'non-form template without fc must never read activeElement');

    // Contrast: flagged form template (`fc: _fh`) inspects activeElement once at SSR mount.
    const formEl = new AotElement() as unknown as FakeBase & { connectedCallback(): void };
    formEl.localName = 'form-card';
    const inp = { nodeType: 1, localName: 'input', firstChild: null, lastChild: null, nextSibling: null, previousSibling: null, parentNode: formEl };
    formEl.firstChild = inp as unknown as Node;
    formEl.lastChild = inp as unknown as Node;
    formEl.connectedCallback();
    assert.equal(activeElementReads, 1, 'flagged form template inspects activeElement once');

    // enterFormHydration() returned null (no focused control), so leaveFormHydration()
    // must still have unwound preservingHost instead of leaking it past SSR mount.
    const editedInput = {
      localName: 'input',
      type: 'text',
      value: 'typed',
      defaultValue: 'initial',
    } as unknown as Element;
    assert.equal(
      shouldPreserveFormEdit(formEl as unknown as HTMLElement, editedInput, 'value'),
      false,
      'preservingHost must unwind after SSR hydration even when enterFormHydration() returns null',
    );
  } finally {
    for (const [name, desc] of [
      ['window', savedWindow],
      ['document', savedDocument],
      ['HTMLElement', savedHtml],
      ['customElements', savedCustom],
    ] as const) {
      if (desc) Object.defineProperty(globalThis, name, desc);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});

test('_sp skips assigning value on <input type="file"> and writes value for non-file types', async () => {
  const { _sp } = await import('./element/dom.js');
  const host = { ownerDocument: { activeElement: null } } as unknown as Parameters<typeof _sp>[0];
  let writes = 0;
  let currentValue = '';
  const dynamicInput = {
    localName: 'input',
    type: 'file',
    get value() { return currentValue; },
    set value(v: string) {
      if (this.type === 'file' && v !== '') {
        throw new Error('InvalidStateError: cannot set non-empty value on file input');
      }
      writes++;
      currentValue = v;
    },
  };

  _sp(host, dynamicInput as unknown as Node, 'value', 'C:\\fakepath\\secret.txt');
  assert.equal(writes, 0, '_sp must never write .value while input.type === "file"');
  assert.equal(currentValue, '');

  dynamicInput.type = 'text';
  _sp(host, dynamicInput as unknown as Node, 'value', 'hello');
  assert.equal(writes, 1, '_sp writes .value once dynamic input switches to non-file type');
  assert.equal(currentValue, 'hello');
});
