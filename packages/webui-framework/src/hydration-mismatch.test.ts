// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { describe, test } from 'node:test';
import type {
  CompiledAttrMeta,
  CompiledCondition,
  PathRef,
  PathSpec,
  TemplateBlockMeta,
  TemplateMeta,
} from './template.js';
import {
  ATTR_KIND_ATTRIBUTE,
  ATTR_KIND_BOOLEAN,
  ATTR_KIND_COMPLEX,
  ATTR_KIND_PROP_BOOL,
  ATTR_KIND_PROP_BOOL_PRIME,
  ATTR_KIND_PROP_STRING,
  ATTR_KIND_TEMPLATE,
  type CondSlot,
  type RepeatBinding,
  type TemplateInstance,
} from './element/types.js';
import {
  attrDiffersFromDom,
  condDiffersFromDom,
  formatHydrationMismatch,
  instanceDisagreesWithDom,
  type MismatchContext,
  repeatDiffersFromDom,
  reportHydrationMismatch,
  resetHydrationMismatchWarnings,
  textDiffersFromDom,
  warnHydrationMismatch,
} from './hydration-mismatch.js';

// ── Fakes ───────────────────────────────────────────────────────
// The comparators only read getAttribute/hasAttribute, Text.data,
// Element.innerHTML, and instance counts, so plain objects suffice — no DOM.

function fakeEl(
  attrs: Record<string, string> = {},
  innerHTML = '',
  localName = 'div',
  properties: Record<string, unknown> = {},
): Element {
  return {
    localName,
    ...properties,
    getAttribute: (n: string) => (n in attrs ? attrs[n] : null),
    hasAttribute: (n: string) => n in attrs,
    innerHTML,
  } as unknown as Element;
}

function pathKey(p: PathRef | PathSpec): string {
  return typeof p === 'string' ? p : Array.isArray(p) ? p.join('.') : String(p);
}

function makeCtx(
  values: Record<string, unknown> = {},
  parts = '',
  ownerMeta?: TemplateMeta,
): MismatchContext {
  return {
    resolveValue: (p) => values[pathKey(p)],
    resolveParts: () => parts,
    ownerMeta,
  };
}

function cond(fn: (resolve: (p: PathRef, s?: unknown) => unknown) => boolean): CompiledCondition {
  return [(resolve: (p: PathRef, s?: unknown) => unknown) => fn(resolve), []];
}

function makeInstance(
  meta: TemplateBlockMeta,
  targets: (Node | undefined)[] = [],
  conds: CondSlot[] = [],
  repeats: RepeatBinding[] = [],
): TemplateInstance {
  return { meta, container: null, nodes: [], targets, conds, repeats };
}

function captureWarn(fn: () => void): string[] {
  const original = console.warn;
  const calls: string[] = [];
  console.warn = (msg?: unknown) => { calls.push(String(msg)); };
  try {
    fn();
  } finally {
    console.warn = original;
  }
  return calls;
}

// ── textDiffersFromDom ──────────────────────────────────────────

describe('textDiffersFromDom', () => {
  test('parts binding matching the DOM does not differ', () => {
    const inst = makeInstance({ h: '', tx: [[[0, 0], [0]]] }, [{ data: '3' } as unknown as Text]);
    assert.equal(textDiffersFromDom(inst, 0, ['value'], makeCtx({}, '3')), false);
  });

  test('parts binding diverging from the DOM differs', () => {
    const inst = makeInstance({ h: '', tx: [[[0, 0], [0]]] }, [{ data: '' } as unknown as Text]);
    assert.equal(textDiffersFromDom(inst, 0, ['value'], makeCtx({}, '3')), true);
  });

  test('empty resolved text matches an empty text node', () => {
    const inst = makeInstance({ h: '', tx: [[[0, 0], [0]]] }, [{ data: '' } as unknown as Text]);
    assert.equal(textDiffersFromDom(inst, 0, ['value'], makeCtx({}, '')), false);
  });

  test('raw bindings are skipped because their owned range is not text data', () => {
    const inst = makeInstance({ h: '', tx: [[[0, 0], [0], 1]] }, [{ data: 'w0' } as unknown as Comment]);
    // Even with a divergent value, raw bindings never report a mismatch.
    assert.equal(textDiffersFromDom(inst, 0, ['html'], makeCtx({}, '<b>y</b>')), false);
  });

  test('missing target node never differs', () => {
    const inst = makeInstance({ h: '', tx: [[[0, 0], [0]]] }, []);
    assert.equal(textDiffersFromDom(inst, 0, ['value'], makeCtx({}, 'anything')), false);
  });
});

// ── attrDiffersFromDom ──────────────────────────────────────────

describe('attrDiffersFromDom', () => {
  test('complex :prop bindings are always trusted (never differ)', () => {
    // #286: a child may hydrate before the parent assigns the complex prop.
    const entry: CompiledAttrMeta = ['data', ATTR_KIND_COMPLEX, 0];
    assert.equal(attrDiffersFromDom(fakeEl(), entry, ['obj'], undefined, makeCtx({ obj: { a: 1 } })), false);
  });

  test('native live-property bindings never trigger hydration mismatch', () => {
    const cases: CompiledAttrMeta[] = [
      ['value', ATTR_KIND_PROP_STRING, 0],
      ['checked', ATTR_KIND_PROP_BOOL, cond(() => true)],
      ['indeterminate', ATTR_KIND_PROP_BOOL_PRIME, cond(() => true)],
    ];
    const el = fakeEl({}, '', 'input');
    for (const entry of cases) {
      assert.equal(attrDiffersFromDom(el, entry, ['text'], undefined, makeCtx({ text: 'x' })), false);
    }
  });

  test('boolean attribute compares presence against the condition', () => {
    const entry: CompiledAttrMeta = ['disabled', ATTR_KIND_BOOLEAN, cond(() => true)];
    assert.equal(attrDiffersFromDom(fakeEl({ disabled: '' }), entry, undefined, undefined, makeCtx()), false);
    assert.equal(attrDiffersFromDom(fakeEl({}), entry, undefined, undefined, makeCtx()), true);
  });

  test('template attribute compares the resolved parts string', () => {
    const entry: CompiledAttrMeta = ['data-x', ATTR_KIND_TEMPLATE, [0]];
    assert.equal(attrDiffersFromDom(fakeEl({ 'data-x': 'a-b' }), entry, ['x'], undefined, makeCtx({}, 'a-b')), false);
    assert.equal(attrDiffersFromDom(fakeEl({ 'data-x': 'a-b' }), entry, ['x'], undefined, makeCtx({}, 'a-c')), true);
  });

  test('plain attribute compares the stringified value', () => {
    const entry: CompiledAttrMeta = ['data-value', ATTR_KIND_ATTRIBUTE, 0];
    assert.equal(attrDiffersFromDom(fakeEl({ 'data-value': '3' }), entry, ['value'], undefined, makeCtx({ value: '3' })), false);
    assert.equal(attrDiffersFromDom(fakeEl({ 'data-value': '' }), entry, ['value'], undefined, makeCtx({ value: '3' })), true);
  });

  test('native form-control value/checked/selected properties are skipped', () => {
    const cases = [
      ['value', 'input', ''],
      ['checked', 'input', false],
      ['selected', 'option', false],
    ] as const;
    for (const [name, localName, property] of cases) {
      const entry: CompiledAttrMeta = [name, ATTR_KIND_ATTRIBUTE, 0];
      assert.equal(
        attrDiffersFromDom(fakeEl({}, '', localName, { [name]: property }), entry, ['v'], undefined, makeCtx({ v: 'x' })),
        false,
        name,
      );
    }
  });

  test('custom-element value attributes are compared even when a property exists', () => {
    const entry: CompiledAttrMeta = ['value', ATTR_KIND_ATTRIBUTE, 0];
    assert.equal(
      attrDiffersFromDom(fakeEl({ value: 'old' }, '', 'test-price', { value: 'new' }), entry, ['v'], undefined, makeCtx({ v: 'new' })),
      true,
    );
  });
});

// ── condDiffersFromDom ──────────────────────────────────────────

describe('condDiffersFromDom', () => {
  test('compiled conditions receive the shared collection coercion helper', () => {
    const condition: CompiledCondition = [
      (resolve, scope, truthy) => truthy(resolve(0, scope)),
      [0],
    ];
    assert.equal(condDiffersFromDom(condition, false, undefined, ['items'], makeCtx({ items: [] })), false);
    assert.equal(condDiffersFromDom(condition, false, undefined, ['items'], makeCtx({ items: [0] })), true);
    const attr: CompiledAttrMeta = ['disabled', ATTR_KIND_BOOLEAN, condition];
    assert.equal(attrDiffersFromDom(fakeEl(), attr, ['items'], undefined, makeCtx({ items: [] })), false);
    assert.equal(attrDiffersFromDom(fakeEl(), attr, ['items'], undefined, makeCtx({ items: [0] })), true);
  });

  test('rendered block with a true condition does not differ', () => {
    assert.equal(condDiffersFromDom(cond(() => true), true, undefined, undefined, makeCtx()), false);
  });

  test('absent block with a false condition does not differ', () => {
    assert.equal(condDiffersFromDom(cond(() => false), false, undefined, undefined, makeCtx()), false);
  });

  test('absent block with a true condition differs (server dropped it)', () => {
    assert.equal(condDiffersFromDom(cond(() => true), false, undefined, undefined, makeCtx()), true);
  });

  test('rendered block with a false condition differs', () => {
    assert.equal(condDiffersFromDom(cond(() => false), true, undefined, undefined, makeCtx()), true);
  });

  test('render-invariant value change does not differ', () => {
    // count 5 -> 3 both satisfy `count > 0`; the block stays rendered, so a
    // value-only comparison would false-positive but a presence check must not.
    const gtZero = cond((r) => (r(0) as number) > 0);
    assert.equal(condDiffersFromDom(gtZero, true, undefined, ['count'], makeCtx({ count: 3 })), false);
  });
});

// ── repeatDiffersFromDom ────────────────────────────────────────

function repeat(collection: string, instanceCount: number): RepeatBinding {
  return {
    collection, itemVar: 'item', blockIndex: 0,
    container: null, start: null,
    owner: makeInstance({ h: '' }),
    instances: Array.from({ length: instanceCount }, () => makeInstance({ h: '' })),
  };
}

describe('repeatDiffersFromDom', () => {
  test('matching lengths do not differ', () => {
    assert.equal(repeatDiffersFromDom(repeat('items', 2), makeCtx({ items: [1, 2] })), false);
  });

  test('length mismatch differs', () => {
    assert.equal(repeatDiffersFromDom(repeat('items', 2), makeCtx({ items: [1, 2, 3] })), true);
  });

  test('non-array collection is treated as length zero', () => {
    assert.equal(repeatDiffersFromDom(repeat('items', 0), makeCtx({ items: undefined })), false);
    assert.equal(repeatDiffersFromDom(repeat('items', 1), makeCtx({ items: undefined })), true);
  });
});

// ── instanceDisagreesWithDom ────────────────────────────────────

describe('instanceDisagreesWithDom', () => {
  const attrMeta: TemplateMeta = {
    v: 8, h: '', a: [['data-value', ATTR_KIND_ATTRIBUTE, 0]], dp: { value: [0] }, p: ['value'],
  };

  test('returns false when every binding agrees', () => {
    const root = makeInstance(attrMeta, [fakeEl({ 'data-value': '3' })]);
    assert.equal(instanceDisagreesWithDom(root, 'value', makeCtx({ value: '3' }, '', attrMeta)), false);
  });

  test('returns true when any binding disagrees', () => {
    const root = makeInstance(attrMeta, [fakeEl({ 'data-value': '' })]);
    assert.equal(instanceDisagreesWithDom(root, 'value', makeCtx({ value: '3' }, '', attrMeta)), true);
  });

  test('empty dp never disagrees', () => {
    const root = makeInstance({ h: '' });
    assert.equal(instanceDisagreesWithDom(root, 'value', makeCtx()), false);
  });

  test('descends into single-root dp-less conditional children and nested dp-less blocks', () => {
    const innerMeta: TemplateBlockMeta = {
      h: '',
      tx: [[[0, 0], [0]]],
    };
    const outerMeta: TemplateBlockMeta = {
      h: '',
      tx: [[[0, 0], [0]]],
      a: [['data-secret', ATTR_KIND_ATTRIBUTE, 0]],
      c: [[cond((r) => Boolean(r(0))), 1, [0, 0]]],
    };
    const rootMeta: TemplateMeta = {
      v: 8,
      h: '',
      c: [[cond((r) => Boolean(r(1))), 0, [0, 0]]],
      dp: { show: [0], secret: [-1] },
      p: ['secret', 'show'],
      b: [outerMeta, innerMeta],
    };

    const innerText = { data: 'ssr' } as unknown as CharacterData;
    const outerText = { data: 'ssr' } as unknown as CharacterData;
    const outerAttrs: Record<string, string> = { 'data-secret': 'ssr' };
    const outerEl = fakeEl(outerAttrs);
    const inner = makeInstance(innerMeta, [innerText]);
    const outer = makeInstance(outerMeta, [outerText, outerEl], [inner]);
    const root = makeInstance(rootMeta, [], [outer]);

    // Matching SSR DOM does not warn.
    assert.equal(
      instanceDisagreesWithDom(root, 'secret', makeCtx({ show: true, secret: 'ssr' }, 'ssr', rootMeta)),
      false,
    );
    // Diverged text in a dp-less child warns.
    assert.equal(
      instanceDisagreesWithDom(root, 'secret', makeCtx({ show: true, secret: 'changed' }, 'changed', rootMeta)),
      true,
    );
    // Diverged attr in a dp-less child warns even when text agrees.
    outerText.data = 'changed';
    innerText.data = 'changed';
    assert.equal(
      instanceDisagreesWithDom(root, 'secret', makeCtx({ show: true, secret: 'changed' }, 'changed', rootMeta)),
      true,
    );
    // Diverged nested dp-less conditional child warns even when outer text & attr agree.
    outerAttrs['data-secret'] = 'changed';
    innerText.data = 'ssr';
    assert.equal(
      instanceDisagreesWithDom(root, 'secret', makeCtx({ show: true, secret: 'changed' }, 'changed', rootMeta)),
      true,
    );
    // When inner text also matches, no mismatch is reported.
    innerText.data = 'changed';
    assert.equal(
      instanceDisagreesWithDom(root, 'secret', makeCtx({ show: true, secret: 'changed' }, 'changed', rootMeta)),
      false,
    );
  });
});

// ── formatHydrationMismatch ─────────────────────────────────────

describe('formatHydrationMismatch', () => {
  test('names the tag, quotes each path, and gives the two fixes', () => {
    const msg = formatHydrationMismatch('x-widget', ['show', 'value']);
    assert.match(msg, /<x-widget>/);
    assert.match(msg, /"show", "value"/);
    assert.match(msg, /super\.connectedCallback\(\)/);
    assert.match(msg, /SSR state/);
  });
});

// ── warnHydrationMismatch (per-tag dedup) ───────────────────────

describe('warnHydrationMismatch', () => {
  test('warns once per (tag, path-set) even when called repeatedly', () => {
    resetHydrationMismatchWarnings();
    const calls = captureWarn(() => {
      warnHydrationMismatch('x-dedup', ['show']);
      warnHydrationMismatch('x-dedup', ['show']);
    });
    assert.equal(calls.length, 1);
  });

  test('path-set order does not affect dedup', () => {
    resetHydrationMismatchWarnings();
    const calls = captureWarn(() => {
      warnHydrationMismatch('x-order', ['show', 'value']);
      warnHydrationMismatch('x-order', ['value', 'show']);
    });
    assert.equal(calls.length, 1);
  });

  test('a genuinely different mismatch on the same tag still warns', () => {
    resetHydrationMismatchWarnings();
    const calls = captureWarn(() => {
      warnHydrationMismatch('x-diff', ['show']);
      warnHydrationMismatch('x-diff', ['value']);
    });
    assert.equal(calls.length, 2);
  });

  test('warns separately for distinct tags', () => {
    resetHydrationMismatchWarnings();
    const calls = captureWarn(() => {
      warnHydrationMismatch('x-tag-a', ['show']);
      warnHydrationMismatch('x-tag-b', ['show']);
    });
    assert.equal(calls.length, 2);
  });
});

// ── reportHydrationMismatch (dynamic-import entry point) ─────────

describe('reportHydrationMismatch', () => {
  const attrMeta: TemplateMeta = {
    v: 8, h: '', a: [['data-value', ATTR_KIND_ATTRIBUTE, 0]], dp: { value: [0] }, p: ['value'],
  };

  function disagreeingRoot(): TemplateInstance {
    return makeInstance(attrMeta, [fakeEl({ 'data-value': '' })]);
  }

  function agreeingRoot(): TemplateInstance {
    return makeInstance(attrMeta, [fakeEl({ 'data-value': '3' })]);
  }

  test('warns once naming the diverged path when an entry disagrees', () => {
    resetHydrationMismatchWarnings();
    const calls = captureWarn(() => {
      reportHydrationMismatch('x-report', new Set(['value']), disagreeingRoot(), makeCtx({ value: '3' }, '', attrMeta));
    });
    assert.equal(calls.length, 1);
    assert.match(calls[0], /<x-report>/);
    assert.match(calls[0], /"value"/);
  });

  test('stays silent when every recorded write agrees with the DOM', () => {
    resetHydrationMismatchWarnings();
    const calls = captureWarn(() => {
      reportHydrationMismatch('x-agree', new Set(['value']), agreeingRoot(), makeCtx({ value: '3' }, '', attrMeta));
    });
    assert.equal(calls.length, 0);
  });

  test('flat dp plans report only their own real binding mismatches', () => {
    resetHydrationMismatchWarnings();
    const root = disagreeingRoot();
    const ctx = makeCtx({ value: '3' }, '', attrMeta);
    const unrelated = captureWarn(() => {
      reportHydrationMismatch('x-compact', new Set(['other']), root, ctx);
    });
    assert.deepEqual(unrelated, []);
    const mismatch = captureWarn(() => {
      reportHydrationMismatch('x-compact', new Set(['value']), root, ctx);
    });
    assert.equal(mismatch.length, 1);
    assert.match(mismatch[0], /"value"/);
    root.targets[0] = fakeEl({ 'data-value': '3' });
    const matching = captureWarn(() => {
      reportHydrationMismatch('x-compact-agree', new Set(['value']), root, ctx);
    });
    assert.deepEqual(matching, []);
  });

  test('stays silent when there are no recorded writes', () => {
    resetHydrationMismatchWarnings();
    const calls = captureWarn(() => {
      reportHydrationMismatch('x-empty', new Set(), disagreeingRoot(), makeCtx({ value: '3' }, '', attrMeta));
    });
    assert.equal(calls.length, 0);
  });

  test('skips write paths absent from dp and reports only real divergences', () => {
    resetHydrationMismatchWarnings();
    const calls = captureWarn(() => {
      reportHydrationMismatch('x-mixed', new Set(['missing', 'value']), disagreeingRoot(), makeCtx({ value: '3' }, '', attrMeta));
    });
    assert.equal(calls.length, 1);
    assert.match(calls[0], /"value"/);
    assert.doesNotMatch(calls[0], /missing/);
  });
});
