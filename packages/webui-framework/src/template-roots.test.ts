// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { describe, test } from 'node:test';

import type { TemplateMeta } from './template.js';
import {
  templateHasRoot,
  templateNeedsStaticHost,
  templateRootForAttribute,
  validateTemplateAttributeRoots,
} from './template-roots.js';
import { deriveTemplateAttributes } from './attribute-name.js';

describe('template root metadata helpers', () => {
  test('use compiler-emitted roots and attributes without scanning bindings', () => {
    const meta: TemplateMeta = {
      v: 5,
      h: '<p></p>',
      tr: ['displayValue', 'readOnly'],
      ta: ['display-value', 'readonly'],
      tx: [[
        [0, 0],
        [['ignoredByHelpers']],
      ]      ],
    };

    assert.equal(templateHasRoot(meta, 'displayValue'), true);
    assert.equal(templateRootForAttribute(meta, 'readonly'), 'readOnly');
  });

  test('uses the compiler-owned dormant host flag directly', () => {
    assert.equal(templateNeedsStaticHost({ v: 5, h: '<p></p>', th: 1 }), true);
    assert.equal(templateNeedsStaticHost({ v: 5, h: '<p></p>' }), false);
  });

  test('derives regular names without changing the serialized identity', () => {
    const meta: TemplateMeta = {
      v: 5,
      h: '<p></p>',
      tr: ['title', 'displayValue', 'dataURL', 'UpperCase'],
    };
    const wire = JSON.stringify(meta);
    deriveTemplateAttributes(meta);
    assert.deepEqual(meta.ta, ['title', 'display-value', 'data-u-r-l', 'Upper-case']);
    assert.equal(templateRootForAttribute(meta, 'data-u-r-l'), 'dataURL');
    assert.equal(JSON.stringify(meta), wire);
  });

  test('rejects malformed roots and implicit host attributes on a fragment', () => {
    for (const meta of [
      { v: 5, h: '', tr: [] },
      { v: 5, h: '', tr: ['näme'] },
      { v: 5, h: '', tr: ['title'], f: 'x-parent::lazy:@0' },
    ] satisfies TemplateMeta[]) {
      assert.throws(() => validateTemplateAttributeRoots(meta), /Invalid compiled attribute roots/);
    }
  });
});
