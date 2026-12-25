// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { describe, test } from 'node:test';

import {
  attributeNameForProperty,
  attr,
  getObservableNames,
  isAttributeProperty,
  observable,
  toKebabCase,
} from './decorators.js';
import {
  enqueueRender,
  finishRender,
  flush,
  RENDER,
  REQUEST_UPDATE,
  type RenderTarget,
} from './render-scheduler.js';

class FakeElement {
  $ready = true;
  isConnected = false;
  private readonly attrs = new Map<string, string>();

  $ce(): boolean {
    return this.$ready;
  }

  getAttribute(name: string): string | null {
    return this.attrs.get(name) ?? null;
  }

  hasAttribute(name: string): boolean {
    return this.attrs.has(name);
  }

  setAttribute(name: string, value: string): void {
    const oldValue = this.getAttribute(name);
    const newValue = String(value);
    this.attrs.set(name, newValue);
    this.attributeChangedCallback?.(name, oldValue, newValue);
  }

  removeAttribute(name: string): void {
    const oldValue = this.getAttribute(name);
    this.attrs.delete(name);
    this.attributeChangedCallback?.(name, oldValue, null);
  }

  attributeChangedCallback?(
    name: string,
    oldValue: string | null,
    newValue: string | null,
  ): void;
}

describe('toKebabCase', () => {
  test('converts multi-word ARIA properties to correct attribute names', () => {
    assert.equal(toKebabCase('ariaDescribedBy'), 'aria-describedby');
    assert.equal(toKebabCase('ariaLabelledBy'), 'aria-labelledby');
    assert.equal(toKebabCase('ariaActiveDescendant'), 'aria-activedescendant');
    assert.equal(toKebabCase('ariaAutoComplete'), 'aria-autocomplete');
    assert.equal(toKebabCase('ariaColCount'), 'aria-colcount');
    assert.equal(toKebabCase('ariaColIndex'), 'aria-colindex');
    assert.equal(toKebabCase('ariaColIndexText'), 'aria-colindextext');
    assert.equal(toKebabCase('ariaColSpan'), 'aria-colspan');
    assert.equal(toKebabCase('ariaDropEffect'), 'aria-dropeffect');
    assert.equal(toKebabCase('ariaErrorMessage'), 'aria-errormessage');
    assert.equal(toKebabCase('ariaFlowTo'), 'aria-flowto');
    assert.equal(toKebabCase('ariaHasPopup'), 'aria-haspopup');
    assert.equal(toKebabCase('ariaKeyShortcuts'), 'aria-keyshortcuts');
    assert.equal(toKebabCase('ariaMultiLine'), 'aria-multiline');
    assert.equal(toKebabCase('ariaMultiSelectable'), 'aria-multiselectable');
    assert.equal(toKebabCase('ariaPosInSet'), 'aria-posinset');
    assert.equal(toKebabCase('ariaReadOnly'), 'aria-readonly');
    assert.equal(toKebabCase('ariaRoleDescription'), 'aria-roledescription');
    assert.equal(toKebabCase('ariaRowCount'), 'aria-rowcount');
    assert.equal(toKebabCase('ariaRowIndex'), 'aria-rowindex');
    assert.equal(toKebabCase('ariaRowIndexText'), 'aria-rowindextext');
    assert.equal(toKebabCase('ariaRowSpan'), 'aria-rowspan');
    assert.equal(toKebabCase('ariaSetSize'), 'aria-setsize');
    assert.equal(toKebabCase('ariaValueMax'), 'aria-valuemax');
    assert.equal(toKebabCase('ariaValueMin'), 'aria-valuemin');
    assert.equal(toKebabCase('ariaValueNow'), 'aria-valuenow');
    assert.equal(toKebabCase('ariaValueText'), 'aria-valuetext');
    assert.equal(toKebabCase('ariaBrailleLabel'), 'aria-braillelabel');
    assert.equal(
      toKebabCase('ariaBrailleRoleDescription'),
      'aria-brailleroledescription',
    );
  });

  test('single-word ARIA properties use fallback conversion', () => {
    assert.equal(toKebabCase('ariaLabel'), 'aria-label');
    assert.equal(toKebabCase('ariaHidden'), 'aria-hidden');
    assert.equal(toKebabCase('ariaDisabled'), 'aria-disabled');
    assert.equal(toKebabCase('ariaChecked'), 'aria-checked');
  });

  test('converts HTML global/element properties to correct attribute names', () => {
    assert.equal(toKebabCase('readOnly'), 'readonly');
    assert.equal(toKebabCase('tabIndex'), 'tabindex');
    assert.equal(toKebabCase('accessKey'), 'accesskey');
    assert.equal(toKebabCase('contentEditable'), 'contenteditable');
    assert.equal(toKebabCase('crossOrigin'), 'crossorigin');
    assert.equal(toKebabCase('inputMode'), 'inputmode');
    assert.equal(toKebabCase('maxLength'), 'maxlength');
    assert.equal(toKebabCase('minLength'), 'minlength');
    assert.equal(toKebabCase('noValidate'), 'novalidate');
    assert.equal(toKebabCase('formAction'), 'formaction');
    assert.equal(toKebabCase('formEnctype'), 'formenctype');
    assert.equal(toKebabCase('formMethod'), 'formmethod');
    assert.equal(toKebabCase('formNoValidate'), 'formnovalidate');
    assert.equal(toKebabCase('formTarget'), 'formtarget');
    assert.equal(toKebabCase('isMap'), 'ismap');
    assert.equal(toKebabCase('useMap'), 'usemap');
    assert.equal(toKebabCase('noModule'), 'nomodule');
    assert.equal(toKebabCase('autoCapitalize'), 'autocapitalize');
    assert.equal(toKebabCase('dirName'), 'dirname');
    assert.equal(toKebabCase('fetchPriority'), 'fetchpriority');
    assert.equal(toKebabCase('referrerPolicy'), 'referrerpolicy');
  });

  test('non-ARIA properties use standard camelCase-to-kebab', () => {
    assert.equal(toKebabCase('myProp'), 'my-prop');
    assert.equal(toKebabCase('totalContacts'), 'total-contacts');
    assert.equal(toKebabCase('dataTitle'), 'data-title');
  });
});

describe('observable decorators', () => {
  test('@observable registers reactive property names', () => {
    class TestElement {}
    observable(TestElement.prototype, 'count');

    assert.equal(getObservableNames(TestElement).has('count'), true);
  });

  test('@observable names inherit through subclasses', () => {
    class BaseElement {}
    observable(BaseElement.prototype, 'baseCount');
    class TestElement extends BaseElement {}
    observable(TestElement.prototype, 'count');

    const names = getObservableNames(TestElement);
    assert.equal(names.has('baseCount'), true);
    assert.equal(names.has('count'), true);
  });

  test('@attr registers reactive property names', () => {
    class TestElement {}
    attr(TestElement.prototype, 'label');

    assert.equal(getObservableNames(TestElement).has('label'), true);
    assert.equal(attributeNameForProperty(TestElement, 'label'), 'label');
  });

  test('@attr exposes custom reflected attribute names', () => {
    class TestElement {}
    attr({ attribute: 'display-value' })(
      TestElement.prototype,
      'displayValue',
    );

    assert.equal(
      attributeNameForProperty(TestElement, 'displayValue'),
      'display-value',
    );
    assert.equal(
      attributeNameForProperty(TestElement, 'missing'),
      undefined,
    );
  });

  test('@attr reflects property values without stringifying backing state', () => {
    class TestElement extends FakeElement {}
    attr(TestElement.prototype, 'count');

    const element = new TestElement() as TestElement & { count: number };
    element.count = 5;

    assert.equal(element.getAttribute('count'), '5');
    assert.equal(element.count, 5);
  });

  test('@attr reacts to string attribute changes', () => {
    class TestElement extends FakeElement {}
    attr({ attribute: 'display-value' })(TestElement.prototype, 'displayValue');

    const element = new TestElement() as TestElement & { displayValue: string | null };
    element.setAttribute('display-value', 'Ready');

    assert.equal(element.displayValue, 'Ready');
  });

  test('@attr boolean mode reflects presence and removal', () => {
    class TestElement extends FakeElement {}
    attr({ mode: 'boolean', attribute: 'is-active' })(TestElement.prototype, 'isActive');

    const element = new TestElement() as TestElement & { isActive: boolean };
    element.isActive = true;
    assert.equal(element.hasAttribute('is-active'), true);

    element.isActive = false;
    assert.equal(element.hasAttribute('is-active'), false);

    element.setAttribute('is-active', '');
    assert.equal(element.isActive, true);

    element.removeAttribute('is-active');
    assert.equal(element.isActive, false);
  });

  test('@attr metadata inherits through subclasses', () => {
    class BaseElement extends FakeElement {}
    attr(BaseElement.prototype, 'baseLabel');
    class TestElement extends BaseElement {}
    attr(TestElement.prototype, 'label');

    const names = getObservableNames(TestElement);
    assert.equal(names.has('baseLabel'), true);
    assert.equal(names.has('label'), true);
    assert.equal(isAttributeProperty(TestElement, 'baseLabel'), true);
    assert.equal(isAttributeProperty(TestElement, 'label'), true);
    assert.equal(isAttributeProperty(TestElement, 'missing'), false);

    const element = new TestElement() as TestElement & {
      baseLabel: string;
      label: string;
    };
    element.setAttribute('base-label', 'Base');
    element.setAttribute('label', 'Child');

    assert.equal(element.baseLabel, 'Base');
    assert.equal(element.label, 'Child');

    element.baseLabel = 'Updated Base';
    element.label = 'Updated Child';
    assert.equal(element.getAttribute('base-label'), 'Updated Base');
    assert.equal(element.getAttribute('label'), 'Updated Child');
  });

  test('lookupRegistry memoizes negative and inherited lookups on leaf constructors without mutating parents', () => {
    class PlainBase extends FakeElement {}
    class PlainLeaf extends PlainBase {}

    class DecoratedBase extends FakeElement {}
    observable(DecoratedBase.prototype, 'count');
    class InheritedLeaf extends DecoratedBase {}

    // First calls warm the leaf cache (negative and inherited).
    assert.equal(getObservableNames(PlainLeaf).size, 0);
    assert.equal(isAttributeProperty(PlainLeaf, 'count'), false);
    assert.equal(getObservableNames(InheritedLeaf).has('count'), true);

    // Subsequent calls must hit the leaf WeakMap directly without walking prototypes.
    const origGetProto = Object.getPrototypeOf;
    let protoWalks = 0;
    Object.getPrototypeOf = ((obj: unknown) => {
      if (obj === PlainLeaf || obj === InheritedLeaf) protoWalks++;
      return origGetProto(obj);
    }) as typeof Object.getPrototypeOf;
    try {
      for (let i = 0; i < 5; i++) {
        assert.equal(getObservableNames(PlainLeaf).size, 0);
        assert.equal(isAttributeProperty(PlainLeaf, 'count'), false);
        assert.equal(getObservableNames(InheritedLeaf).has('count'), true);
      }
    } finally {
      Object.getPrototypeOf = origGetProto;
    }
    assert.equal(protoWalks, 0, 'cached leaf lookups must not walk the prototype chain');

    // Late decorator registration on a subclass whose leaf cached the parent's Set must copy-on-write.
    observable(InheritedLeaf.prototype, 'extra');
    assert.equal(getObservableNames(InheritedLeaf).has('extra'), true);
    assert.equal(getObservableNames(DecoratedBase).has('extra'), false, 'parent metadata must remain unmodified');
  });

  test('@attr reflection with re-entrant $flush() in attributeChangedCallback preserves nested external setAttribute() writes', () => {
    const seen: string[] = [];

    let triggeredX = false;
    class ReentrantAttrElement extends FakeElement {
      [RENDER](): void {
        finishRender(this as unknown as RenderTarget);
        // Descendant callback re-entrantly writes the same attribute externally during reflection's flush.
        if (this.getAttribute('label') === 'A') {
          this.setAttribute('label', 'B');
        } else if (this.getAttribute('label') === 'X' && !triggeredX) {
          triggeredX = true;
          this.setAttribute('label', 'Y');
          this.setAttribute('label', 'X');
        }
      }
      override attributeChangedCallback(name: string, _old: string | null, next: string | null): void {
        if (name === 'label' && next !== null) {
          seen.push(next);
          if (next === 'A' || next === 'X') flush();
        }
      }
      [REQUEST_UPDATE](_path?: string): void {
        enqueueRender(this as unknown as RenderTarget);
      }
    }
    attr(ReentrantAttrElement.prototype, 'label');

    const el = new ReentrantAttrElement() as ReentrantAttrElement & { label: string };
    el.isConnected = true;
    el.$ready = true;

    // Case 1: A -> reflection -> origACB -> flush() -> external setAttribute('label', 'B').
    el.label = 'A';
    assert.equal(el.getAttribute('label'), 'B', 'attribute holds external nested write');
    assert.equal(el.label, 'B', 'property must not ignore external nested setAttribute during reflection');

    // Case 2: X -> reflection -> origACB -> flush() -> external setAttribute('Y') then back to 'X'.
    el.label = 'X';
    assert.equal(el.getAttribute('label'), 'X');
    assert.equal(el.label, 'X', 'external write back to reflected value after intermediate write must still apply');
    assert.deepEqual(seen, ['A', 'B', 'X', 'Y', 'X']);
  });

  test('@attr reflection never revives obsolete tokens after nested property writes or other @attr reflections', () => {
    class MultiAttrElement extends FakeElement {
      mode: 'same' | 'other' | null = null;
      override attributeChangedCallback(name: string, _old: string | null, next: string | null): void {
        if (name !== 'label' || next !== 'A') return;
        const mode = this.mode;
        this.mode = null;
        const self = this as unknown as MultiAttrElement & { label: string; other: string };
        if (mode === 'same') {
          // Callback sets label = 'B' (nested reflection) then externally writes setAttribute('label', 'A').
          self.label = 'B';
          this.setAttribute('label', 'A');
        } else if (mode === 'other') {
          // Callback invalidates label=A via setAttribute('label', 'B'), reflects another @attr, then writes 'A'.
          this.setAttribute('label', 'B');
          self.other = 'Z';
          this.setAttribute('label', 'A');
        }
      }
    }
    attr(MultiAttrElement.prototype, 'label');
    attr(MultiAttrElement.prototype, 'other');

    const el = new MultiAttrElement() as MultiAttrElement & { label: string; other: string };
    el.isConnected = true;
    el.$ready = true;

    el.mode = 'same';
    el.label = 'A';
    assert.equal(el.getAttribute('label'), 'A');
    assert.equal(el.label, 'A', 'nested label = B must not restore obsolete label=A token');

    el.label = 'init';
    el.mode = 'other';
    el.label = 'A';
    assert.equal(el.getAttribute('other'), 'Z');
    assert.equal(el.other, 'Z');
    assert.equal(el.getAttribute('label'), 'A');
    assert.equal(el.label, 'A', 'nested reflection of another @attr must not revive invalidated label=A token');
  });

  test('stale attributeChangedCallback reaction behind a newer live attribute does not ping-pong or overflow', () => {
    let calls = 0;
    class StaleReactionElement extends FakeElement {
      override setAttribute(name: string, value: string): void {
        // Override to only mutate the backing attribute without firing ACB synchronously,
        // so we can deliver an older queued reaction ahead of a newer live attribute.
        if (++calls > 20) throw new Error('infinite reflection loop');
        super.setAttribute(name, value);
      }
    }
    attr(StaleReactionElement.prototype, 'value');

    const el = new StaleReactionElement() as StaleReactionElement & { value: string };
    el.isConnected = true;
    el.$ready = true;
    el.value = 'C';
    assert.equal(el.getAttribute('value'), 'C');

    // Deliver a stale earlier reaction ('0' -> 'P') while live attribute is already 'C'.
    el.attributeChangedCallback?.('value', '0', 'P');
    assert.equal(el.value, 'C', 'stale reaction must be ignored when live attribute differs');
    assert.equal(el.getAttribute('value'), 'C');
    assert.ok(calls < 5, `expected no reflection ping-pong, saw ${calls} setAttribute calls`);
  });
});
