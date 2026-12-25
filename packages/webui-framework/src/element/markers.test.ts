// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { describe, test } from 'node:test';
import {
  collectItemMarkers,
  findBlockEnd,
  findByOrdinal,
  MARKER_NEED_COND,
  MARKER_NEED_RAW,
  MARKER_NEED_REPEAT,
  rangeChildAt,
  skipBlockRange,
  buildSSRIndex,
} from './markers.js';
import { collectTemplateElements } from '../template-content.js';

// ── Mock helpers ────────────────────────────────────────────────
// markers.ts only reads nodeType, data, and nextSibling — lightweight
// mocks suffice without a full DOM.

interface MockNode {
  nodeType: number;
  data?: string;
  nextSibling: MockNode | null;
  hasAttribute?(name: string): boolean;
}

const ELEMENT = 1;
const TEXT = 3;
const COMMENT = 8;

// ── collectItemMarkers ──────────────────────────────────────────

describe('collectItemMarkers', () => {
  test('collects <!--wi--> markers and captures <!--/wr--> end marker', () => {
    // <!--wr--> <!--wi--> <elem/> <!--wi--> <elem/> <!--/wr-->
    const wrStart = { nodeType: COMMENT, data: 'wr', nextSibling: null } as MockNode;
    const wi1 = { nodeType: COMMENT, data: 'wi', nextSibling: null } as MockNode;
    const el1 = { nodeType: ELEMENT, nextSibling: null } as MockNode;
    const wi2 = { nodeType: COMMENT, data: 'wi', nextSibling: null } as MockNode;
    const el2 = { nodeType: ELEMENT, nextSibling: null } as MockNode;
    const wrEnd = { nodeType: COMMENT, data: '/wr', nextSibling: null } as MockNode;

    wrStart.nextSibling = wi1;
    wi1.nextSibling = el1;
    el1.nextSibling = wi2;
    wi2.nextSibling = el2;
    el2.nextSibling = wrEnd;

    const { items, end } = collectItemMarkers(wrStart as unknown as Comment);
    assert.equal(items.length, 2, 'should find 2 item markers');
    assert.strictEqual(items[0], wi1);
    assert.strictEqual(items[1], wi2);
    assert.strictEqual(end, wrEnd, 'should capture end marker');
  });

  test('returns empty items and null end for empty repeat', () => {
    // <!--wr--> <!--/wr-->
    const wrStart = { nodeType: COMMENT, data: 'wr', nextSibling: null } as MockNode;
    const wrEnd = { nodeType: COMMENT, data: '/wr', nextSibling: null } as MockNode;
    wrStart.nextSibling = wrEnd;

    const { items, end } = collectItemMarkers(wrStart as unknown as Comment);
    assert.equal(items.length, 0, 'should find no item markers');
    assert.strictEqual(end, wrEnd, 'should capture end marker');
  });

  test('returns null end when <!--/wr--> is missing', () => {
    // <!--wr--> <!--wi--> <elem/> (no end marker — walks off)
    const wrStart = { nodeType: COMMENT, data: 'wr', nextSibling: null } as MockNode;
    const wi = { nodeType: COMMENT, data: 'wi', nextSibling: null } as MockNode;
    const el = { nodeType: ELEMENT, nextSibling: null } as MockNode;

    wrStart.nextSibling = wi;
    wi.nextSibling = el;

    const { items, end } = collectItemMarkers(wrStart as unknown as Comment);
    assert.equal(items.length, 1);
    assert.strictEqual(end, null, 'end should be null when <!--/wr--> is missing');
  });

  test('ignores item and end markers from nested repeats', () => {
    const outerStart = { nodeType: COMMENT, data: 'wr', nextSibling: null } as MockNode;
    const outerItem1 = { nodeType: COMMENT, data: 'wi', nextSibling: null } as MockNode;
    const innerStart1 = { nodeType: COMMENT, data: 'wr', nextSibling: null } as MockNode;
    const innerItem1 = { nodeType: COMMENT, data: 'wi', nextSibling: null } as MockNode;
    const innerEnd1 = { nodeType: COMMENT, data: '/wr', nextSibling: null } as MockNode;
    const outerItem2 = { nodeType: COMMENT, data: 'wi', nextSibling: null } as MockNode;
    const innerStart2 = { nodeType: COMMENT, data: 'wr', nextSibling: null } as MockNode;
    const innerItem2 = { nodeType: COMMENT, data: 'wi', nextSibling: null } as MockNode;
    const innerEnd2 = { nodeType: COMMENT, data: '/wr', nextSibling: null } as MockNode;
    const outerEnd = { nodeType: COMMENT, data: '/wr', nextSibling: null } as MockNode;

    outerStart.nextSibling = outerItem1;
    outerItem1.nextSibling = innerStart1;
    innerStart1.nextSibling = innerItem1;
    innerItem1.nextSibling = innerEnd1;
    innerEnd1.nextSibling = outerItem2;
    outerItem2.nextSibling = innerStart2;
    innerStart2.nextSibling = innerItem2;
    innerItem2.nextSibling = innerEnd2;
    innerEnd2.nextSibling = outerEnd;

    const { items, end } = collectItemMarkers(outerStart as unknown as Comment);
    assert.deepEqual(items, [outerItem1, outerItem2]);
    assert.strictEqual(end, outerEnd);
  });

  test('skips non-comment siblings', () => {
    // <!--wr--> text elem <!--wi--> text <!--/wr-->
    const wrStart = { nodeType: COMMENT, data: 'wr', nextSibling: null } as MockNode;
    const t1 = { nodeType: TEXT, data: 'hello', nextSibling: null } as MockNode;
    const e1 = { nodeType: ELEMENT, nextSibling: null } as MockNode;
    const wi = { nodeType: COMMENT, data: 'wi', nextSibling: null } as MockNode;
    const t2 = { nodeType: TEXT, data: 'world', nextSibling: null } as MockNode;
    const wrEnd = { nodeType: COMMENT, data: '/wr', nextSibling: null } as MockNode;

    wrStart.nextSibling = t1;
    t1.nextSibling = e1;
    e1.nextSibling = wi;
    wi.nextSibling = t2;
    t2.nextSibling = wrEnd;

    const { items, end } = collectItemMarkers(wrStart as unknown as Comment);
    assert.equal(items.length, 1);
    assert.strictEqual(items[0], wi);
    assert.strictEqual(end, wrEnd);
  });

  test('ignores unrelated comment markers', () => {
    // <!--wr--> <!--wc--> <!--wi--> <!--/wc--> <!--/wr-->
    const wrStart = { nodeType: COMMENT, data: 'wr', nextSibling: null } as MockNode;
    const wc = { nodeType: COMMENT, data: 'wc', nextSibling: null } as MockNode;
    const wi = { nodeType: COMMENT, data: 'wi', nextSibling: null } as MockNode;
    const wcEnd = { nodeType: COMMENT, data: '/wc', nextSibling: null } as MockNode;
    const wrEnd = { nodeType: COMMENT, data: '/wr', nextSibling: null } as MockNode;

    wrStart.nextSibling = wc;
    wc.nextSibling = wi;
    wi.nextSibling = wcEnd;
    wcEnd.nextSibling = wrEnd;

    const { items, end } = collectItemMarkers(wrStart as unknown as Comment);
    assert.equal(items.length, 1, 'should find only <!--wi-->');
    assert.strictEqual(end, wrEnd);
  });
});

// ── findByOrdinal ───────────────────────────────────────────────

describe('findByOrdinal', () => {
  // Helper: build a linked list of children and attach to a mock parent.
  function makeParent(...children: MockNode[]): MockNode {
    for (let i = 0; i < children.length - 1; i++) {
      children[i].nextSibling = children[i + 1];
    }
    return {
      nodeType: ELEMENT,
      firstChild: children[0] ?? null,
    } as unknown as MockNode;
  }

  function el(tag = ''): MockNode {
    return { nodeType: ELEMENT, data: tag, nextSibling: null } as MockNode;
  }
  function text(data = ''): MockNode {
    return { nodeType: TEXT, data, nextSibling: null } as MockNode;
  }
  function comment(data: string): MockNode {
    return { nodeType: COMMENT, data, nextSibling: null } as MockNode;
  }

  test('finds element at ordinal 0 with no structural blocks', () => {
    //  <link> <div>
    const link = el('link');
    const div = el('div');
    const parent = makeParent(link, div);

    assert.strictEqual(findByOrdinal(parent as unknown as Node, ELEMENT, 0), link);
    assert.strictEqual(findByOrdinal(parent as unknown as Node, ELEMENT, 1), div);
  });

  test('skips compiler-emitted style fallbacks when counting elements', () => {
    const style = {
      nodeType: ELEMENT,
      nextSibling: null,
      localName: 'style',
      getAttribute: (name: string) =>
        name === 'data-webui-resource' ? 'card' :
          name === 'data-webui-strategy' ? 'style' : null,
    } as MockNode;
    const button = el('button');
    const parent = makeParent(style, button);

    assert.strictEqual(
      findByOrdinal(parent as unknown as Node, ELEMENT, 0),
      button,
    );
  });

  test('does not skip authored data-webui-resource attributes', () => {
    const authored = {
      nodeType: ELEMENT,
      nextSibling: null,
      localName: 'div',
      getAttribute: (name: string) => name === 'data-webui-resource' ? 'authored' : null,
    } as MockNode;
    const button = el('button');
    const parent = makeParent(authored, button);

    assert.strictEqual(
      findByOrdinal(parent as unknown as Node, ELEMENT, 0),
      authored,
    );
    assert.strictEqual(
      findByOrdinal(parent as unknown as Node, ELEMENT, 1),
      button,
    );
  });

  test('skips conditional block content when counting elements', () => {
    // Simulates:  <link> <!--wc--> <p>no results</p> <!--/wc--> <div.grid>
    // Template only has <link> and <div.grid>, so <div.grid> = element ordinal 1.
    const link = el('link');
    const wcStart = comment('wc');
    const p = el('p');
    const wcEnd = comment('/wc');
    const div = el('div');
    const parent = makeParent(link, wcStart, p, wcEnd, div);

    assert.strictEqual(
      findByOrdinal(parent as unknown as Node, ELEMENT, 0), link,
      'ordinal 0 = <link> (before conditional)',
    );
    assert.strictEqual(
      findByOrdinal(parent as unknown as Node, ELEMENT, 1), div,
      'ordinal 1 = <div> (after conditional, skipping <p>)',
    );
  });

  test('skips repeat block content when counting elements', () => {
    // Simulates:  <!--wr--> <card/> <card/> <!--/wr--> <button>
    // Template only has <button>, so <button> = element ordinal 0.
    const wrStart = comment('wr');
    const card1 = el('card');
    const card2 = el('card');
    const wrEnd = comment('/wr');
    const btn = el('button');
    const parent = makeParent(wrStart, card1, card2, wrEnd, btn);

    assert.strictEqual(
      findByOrdinal(parent as unknown as Node, ELEMENT, 0), btn,
      'ordinal 0 = <button> (repeat items skipped)',
    );
  });

  test('skips nested conditional blocks', () => {
    // <!--wc--> <!--wc--> <inner/> <!--/wc--> <outer/> <!--/wc--> <target>
    const wc1 = comment('wc');
    const wc2 = comment('wc');
    const inner = el('inner');
    const wcEnd2 = comment('/wc');
    const outer = el('outer');
    const wcEnd1 = comment('/wc');
    const target = el('target');
    const parent = makeParent(wc1, wc2, inner, wcEnd2, outer, wcEnd1, target);

    assert.strictEqual(
      findByOrdinal(parent as unknown as Node, ELEMENT, 0), target,
      'ordinal 0 = <target> (all nested conditional content skipped)',
    );
  });

  test('skips multiple sequential conditional blocks', () => {
    // <!--wc--> <a/> <!--/wc--> <!--wc--> <b/> <!--/wc--> <target>
    const wc1 = comment('wc');
    const a = el('a');
    const wcEnd1 = comment('/wc');
    const wc2 = comment('wc');
    const b = el('b');
    const wcEnd2 = comment('/wc');
    const target = el('target');
    const parent = makeParent(wc1, a, wcEnd1, wc2, b, wcEnd2, target);

    assert.strictEqual(
      findByOrdinal(parent as unknown as Node, ELEMENT, 0), target,
      'ordinal 0 = <target> (two conditional blocks skipped)',
    );
  });

  test('handles empty conditional blocks (false condition)', () => {
    // <!--wc--> <!--/wc--> <target>
    const wcStart = comment('wc');
    const wcEnd = comment('/wc');
    const target = el('target');
    const parent = makeParent(wcStart, wcEnd, target);

    assert.strictEqual(
      findByOrdinal(parent as unknown as Node, ELEMENT, 0), target,
      'ordinal 0 = <target> (empty conditional skipped)',
    );
  });

  test('skips conditional content for text ordinals too', () => {
    // "hello" <!--wc--> "inside" <!--/wc--> "world"
    const t1 = text('hello');
    const wcStart = comment('wc');
    const t2 = text('inside');
    const wcEnd = comment('/wc');
    const t3 = text('world');
    const parent = makeParent(t1, wcStart, t2, wcEnd, t3);

    assert.strictEqual(
      findByOrdinal(parent as unknown as Node, TEXT, 0), t1,
      'text ordinal 0 = "hello"',
    );
    assert.strictEqual(
      findByOrdinal(parent as unknown as Node, TEXT, 1), t3,
      'text ordinal 1 = "world" (skipping "inside" in conditional)',
    );
  });

  test('skips interleaved conditional and repeat blocks', () => {
    // <!--wc--> <p/> <!--/wc--> <!--wr--> <item/> <!--/wr--> <target>
    const wc = comment('wc');
    const p = el('p');
    const wcEnd = comment('/wc');
    const wr = comment('wr');
    const item = el('item');
    const wrEnd = comment('/wr');
    const target = el('target');
    const parent = makeParent(wc, p, wcEnd, wr, item, wrEnd, target);

    assert.strictEqual(
      findByOrdinal(parent as unknown as Node, ELEMENT, 0), target,
      'ordinal 0 = <target> (both conditional and repeat blocks skipped)',
    );
  });

  test('returns null when ordinal exceeds available children', () => {
    const a = el('a');
    const parent = makeParent(a);

    assert.strictEqual(
      findByOrdinal(parent as unknown as Node, ELEMENT, 5), null,
      'should return null for out-of-range ordinal',
    );
  });

  test('returns null for empty parent', () => {
    const parent = { nodeType: ELEMENT, firstChild: null } as unknown as MockNode;

    assert.strictEqual(
      findByOrdinal(parent as unknown as Node, ELEMENT, 0), null,
      'should return null for parent with no children',
    );
  });

  test('counts only the block range it is given', () => {
    // <!--wi--> text <b/> <!--wi--> text <b/>
    const firstItem = comment('wi');
    const firstText = text('Alpha');
    const firstB = el('b');
    const secondItem = comment('wi');
    const secondText = text('Beta');
    const secondB = el('b');
    const parent = makeParent(firstItem, firstText, firstB, secondItem, secondText, secondB);

    assert.strictEqual(
      findByOrdinal(
        parent as unknown as Node, ELEMENT, 0,
        secondText as unknown as ChildNode, null,
      ),
      secondB,
    );
    assert.strictEqual(
      findByOrdinal(
        parent as unknown as Node, ELEMENT, 1,
        firstText as unknown as ChildNode, secondItem as unknown as Node,
      ),
      null,
      'must not count the next item',
    );
  });
});

// ── findBlockEnd / rangeChildAt ─────────────────────────────────

describe('findBlockEnd', () => {
  function chain(...nodes: MockNode[]): void {
    for (let i = 0; i < nodes.length - 1; i++) nodes[i].nextSibling = nodes[i + 1];
  }
  const comment = (data: string): MockNode =>
    ({ nodeType: COMMENT, data, nextSibling: null }) as MockNode;

  test('returns the closing marker that matches a nested range', () => {
    const start = comment('wc');
    const nestedStart = comment('wc');
    const nestedEnd = comment('/wc');
    const end = comment('/wc');
    chain(start, nestedStart, nestedEnd, end, comment('/wc'));

    assert.strictEqual(findBlockEnd(start as unknown as Comment, 'wc'), end);
  });

  test('matches raw ranges by their own index', () => {
    const start = comment('w2');
    const end = comment('/w2');
    chain(start, comment('/w1'), end);

    assert.strictEqual(findBlockEnd(start as unknown as Comment, 'w2'), end);
  });

  test('returns null when the range is unterminated', () => {
    const start = comment('wr');
    chain(start, comment('wi'));

    assert.strictEqual(findBlockEnd(start as unknown as Comment, 'wr'), null);
  });
});

describe('rangeChildAt', () => {
  const node = (): MockNode => ({ nodeType: ELEMENT, nextSibling: null }) as MockNode;

  test('returns the indexed node, or the range end when the range is shorter', () => {
    const a = node();
    const b = node();
    const end = node();
    const after = node();
    a.nextSibling = b;
    b.nextSibling = end;
    end.nextSibling = after;
    const first = a as unknown as ChildNode;

    assert.strictEqual(rangeChildAt(first, end as unknown as Node, 1), b);
    assert.strictEqual(rangeChildAt(first, end as unknown as Node, 5), end);
    assert.strictEqual(rangeChildAt(first, null, 10), null);
  });
});

// ── skipBlockRange ──────────────────────────────────────────────

describe('skipBlockRange', () => {
  function chain(...nodes: MockNode[]): MockNode {
    for (let i = 0; i < nodes.length - 1; i++) nodes[i].nextSibling = nodes[i + 1];
    return nodes[0];
  }
  const el = (): MockNode => ({ nodeType: ELEMENT, nextSibling: null }) as MockNode;
  const comment = (data: string): MockNode =>
    ({ nodeType: COMMENT, data, nextSibling: null }) as MockNode;

  test('returns the node after a simple conditional range', () => {
    const start = comment('wc');
    const inner = el();
    const end = comment('/wc');
    const after = el();
    chain(start, inner, end, after);

    assert.strictEqual(skipBlockRange(start as unknown as Comment, 'wc'), after);
  });

  test('consumes nested ranges of the same type via depth tracking', () => {
    const start = comment('wc');
    const nestedStart = comment('wc');
    const nestedEnd = comment('/wc');
    const end = comment('/wc');
    const after = el();
    chain(start, nestedStart, nestedEnd, end, after);

    assert.strictEqual(skipBlockRange(start as unknown as Comment, 'wc'), after);
  });

  test('ignores a different block type inside the range', () => {
    const start = comment('wc');
    const repeatStart = comment('wr');
    const repeatEnd = comment('/wr');
    const end = comment('/wc');
    const after = el();
    chain(start, repeatStart, repeatEnd, end, after);

    assert.strictEqual(skipBlockRange(start as unknown as Comment, 'wc'), after);
  });

  test('skips a repeat range and returns the following sibling', () => {
    const start = comment('wr');
    const item = comment('wi');
    const node = el();
    const end = comment('/wr');
    const after = el();
    chain(start, item, node, end, after);

    assert.strictEqual(skipBlockRange(start as unknown as Comment, 'wr'), after);
  });

  test('returns null when the range is unterminated', () => {
    const start = comment('wc');
    const inner = el();
    chain(start, inner);

    assert.strictEqual(skipBlockRange(start as unknown as Comment, 'wc'), null);
  });
});

// ── buildSSRIndex ───────────────────────────────────────────────

describe('buildSSRIndex', () => {
  interface TreeNode {
    nodeType: number;
    data?: string;
    tagName?: string;
    firstChild: TreeNode | null;
    nextSibling: TreeNode | null;
  }

  function el(tagName: string, ...children: TreeNode[]): TreeNode {
    for (let i = 0; i < children.length - 1; i++) children[i].nextSibling = children[i + 1];
    return { nodeType: ELEMENT, tagName, firstChild: children[0] ?? null, nextSibling: null };
  }
  function txt(): TreeNode {
    return { nodeType: TEXT, firstChild: null, nextSibling: null };
  }
  function cmt(data: string): TreeNode {
    return { nodeType: COMMENT, data, firstChild: null, nextSibling: null };
  }
  function build(
    t: TreeNode,
    s: TreeNode,
    markers: number | boolean = 7,
    first?: TreeNode,
    end?: TreeNode,
  ) {
    const elements = collectTemplateElements(t as unknown as Node);
    const shape = elements.map(element => {
      let count = 0;
      let child = element?.firstChild;
      while (child) {
        if (child.nodeType === ELEMENT) count++;
        child = child.nextSibling;
      }
      const ownsChildren = element?.firstChild != null
        || element?.nodeType !== ELEMENT
        || (element as Element).tagName.indexOf('-') < 0;
      return count * 2 + (ownsChildren ? 1 : 0);
    });
    return buildSSRIndex(
      shape,
      s as unknown as Node,
      typeof markers === 'boolean' ? (markers ? 7 : 0) : markers,
      first as unknown as ChildNode | undefined,
      end as unknown as Node | undefined,
    );
  }

  test('pairs elements while ignoring whitespace the server dropped', () => {
    // The compiled template keeps authored whitespace; SSR does not.
    const tplA = el('A');
    const tplB = el('B');
    const tpl = el('ROOT', txt(), tplA, txt(), tplB, txt());
    const ssrA = el('A');
    const ssrB = el('B');
    const ssr = el('ROOT', ssrA, ssrB);

    const index = build(tpl, ssr);

    assert.strictEqual(index.elements[1], ssrA);
    assert.strictEqual(index.elements[2], ssrB);
  });

  test('a text-only section needs no sibling traversal to index its root', () => {
    const root = el('ROOT');
    const first = txt();
    Object.defineProperty(first, 'nextSibling', {
      get() { throw new Error('Text slot indexing must not scan siblings'); },
    });
    const index = buildSSRIndex([1], root as unknown as Node, 0, first as unknown as ChildNode);
    assert.deepEqual(index, { elements: [root], conds: [], repeats: [], raws: [] });
  });

  test('pairs flat repeated wrappers without crossing an outlet or the next row', () => {
    const template = el('ROOT', el('LI', el('SPAN'), el('SPAN')));
    const label = el('SPAN');
    const value = el('SPAN');
    const first = el('LI', label, txt(), value);
    const nextItem = cmt('wi');
    const root = el('ROOT', first, nextItem, el('LI', el('SPAN'), el('SPAN')));
    assert.deepEqual(build(template, root, false, first, nextItem).elements, [root, first, label, value]);

    const tail = el('SPAN');
    const item = el('LI', cmt('wo'), el('ROUTED-ITEM'), cmt('/wo'), tail);
    const routed = el('ROOT', item);
    const fallback = build(template, routed, false);
    assert.equal(fallback.elements[2], undefined);
    assert.equal(fallback.elements[3], tail);
  });

  test('skips a compiler-emitted style fallback the template never contained', () => {
    // Inline-CSS components render a `<style data-webui-resource>` into the
    // render root that `meta.h` has no counterpart for. Counting it shifts
    // every binding onto the previous element's node.
    const tplA = el('A');
    const tplB = el('B');
    const tpl = el('ROOT', tplA, tplB);
    const style = {
      nodeType: ELEMENT,
      tagName: 'STYLE',
      localName: 'style',
      firstChild: null,
      nextSibling: null,
      getAttribute: (name: string) =>
        name === 'data-webui-resource' ? 'card' :
          name === 'data-webui-strategy' ? 'style' : null,
    } as unknown as TreeNode;
    const ssrA = el('A');
    const ssrB = el('B');
    const ssr = el('ROOT', style, ssrA, ssrB);

    const index = build(tpl, ssr);

    assert.strictEqual(index.elements[1], ssrA);
    assert.strictEqual(index.elements[2], ssrB);
  });

  test('skips a compiler-emitted CSS import map the template never contained', () => {
    const tplA = el('A');
    const tplB = el('B');
    const tpl = el('ROOT', tplA, tplB);
    const importMap = {
      nodeType: ELEMENT,
      tagName: 'SCRIPT',
      localName: 'script',
      firstChild: null,
      nextSibling: null,
      getAttribute: (name: string) =>
        name === 'type' ? 'importmap' :
          name === 'data-webui-resource' ? 'card' : null,
    } as unknown as TreeNode;
    const ssrA = el('A');
    const ssrB = el('B');
    const ssr = el('ROOT', importMap, ssrA, ssrB);

    const index = build(tpl, ssr);

    assert.strictEqual(index.elements[1], ssrA);
    assert.strictEqual(index.elements[2], ssrB);
  });

  test('indexes authored elements that use data-webui-resource', () => {
    const tplAuthored = el('DIV');
    const tplButton = el('BUTTON');
    const tpl = el('ROOT', tplAuthored, tplButton);
    const ssrAuthored = {
      ...el('DIV'),
      localName: 'div',
      getAttribute: (name: string) => name === 'data-webui-resource' ? 'authored' : null,
    } as unknown as TreeNode;
    const ssrButton = el('BUTTON');
    const ssr = el('ROOT', ssrAuthored, ssrButton);

    const index = build(tpl, ssr);

    assert.strictEqual(index.elements[1], ssrAuthored);
    assert.strictEqual(index.elements[2], ssrButton);
  });

  test('collects block markers in document order across depths', () => {
    // <!--wc-->A  <section><!--wc-->C</section>  <!--wc-->B
    // A and B sit at the root, C inside a static element; the compiled
    // `c` table lists all three in that same source order.
    const tplSection = el('SECTION', el('INNER'));
    const tpl = el('ROOT', tplSection);

    const markerA = cmt('wc');
    const endA = cmt('/wc');
    const markerC = cmt('wc');
    const endC = cmt('/wc');
    const markerB = cmt('wc');
    const endB = cmt('/wc');
    const ssrSection = el('SECTION', markerC, endC, el('INNER'));
    const ssr = el('ROOT', markerA, endA, ssrSection, markerB, endB);

    const index = build(tpl, ssr);

    assert.deepStrictEqual(index.conds, [markerA, endA, markerC, endC, markerB, endB]);
  });

  test('retains the item boundaries from the same pass that skips a repeat range', () => {
    const start = cmt('wr');
    const first = cmt('wi');
    const second = cmt('wi');
    const nestedItem = cmt('wi');
    const end = cmt('/wr');
    const after = el('A');
    const ssr = el(
      'ROOT', start, first, txt(), second,
      cmt('wr'), nestedItem, txt(), cmt('/wr'), end, after,
    );
    const index = build(el('ROOT', el('A')), ssr);
    assert.deepEqual(index.repeats, [{ start, items: [first, second], end }]);
    assert.equal(index.elements[1], after);
  });

  test('collects raw ranges and excludes their elements from static pairing', () => {
    const tplStatic = el('SPAN');
    const tpl = el('ROOT', tplStatic);
    const rawStart = cmt('w0');
    const rawEnd = cmt('/w0');
    const ssrStatic = el('SPAN');
    const ssr = el('ROOT', rawStart, el('B'), el('I'), rawEnd, ssrStatic);

    const index = build(tpl, ssr);

    assert.deepStrictEqual(index.raws, [[rawStart, rawEnd]]);
    assert.strictEqual(index.elements[1], ssrStatic);
  });

  test('ignores legacy-looking comments inside an indexed raw range', () => {
    const tplStatic = el('SPAN');
    const tpl = el('ROOT', tplStatic);
    const rawStart = cmt('w0');
    const contentComment = cmt('/wh');
    const rawEnd = cmt('/w0');
    const ssrStatic = el('SPAN');
    const ssr = el('ROOT', rawStart, el('B'), contentComment, el('I'), rawEnd, ssrStatic);

    const index = build(tpl, ssr);

    assert.deepStrictEqual(index.raws, [[rawStart, rawEnd]]);
    assert.strictEqual(index.elements[1], ssrStatic);
  });

  test('raw pairing shares indexed-depth matching and rejects unterminated ranges', () => {
    const template = el('ROOT', el('SPAN'));
    const start = cmt('w2');
    const nestedStart = cmt('w2');
    const nestedEnd = cmt('/w2');
    const otherEnd = cmt('/w3');
    const end = cmt('/w2');
    const after = el('SPAN');
    const ssr = el('ROOT', start, el('B'), nestedStart, nestedEnd, otherEnd, end, after);
    const index = build(template, ssr);
    assert.deepStrictEqual(index.raws, [[start, end]]);
    assert.strictEqual(index.elements[1], after);
    assert.strictEqual(findBlockEnd(start as unknown as Comment, 'w2'), end);

    const incomplete = build(template, el('ROOT', cmt('w2'), el('SPAN'), cmt('/w3')));
    assert.deepStrictEqual(incomplete.raws, []);
    assert.strictEqual(incomplete.elements[1], undefined);
  });

  test('does not pair elements inside a structural range', () => {
    // The <p> rendered inside the conditional belongs to the block's own
    // metadata, so the template's first element must pair with <div>.
    const tplDiv = el('DIV');
    const tpl = el('ROOT', tplDiv);
    const ssrDiv = el('DIV');
    const ssr = el('ROOT', cmt('wc'), el('P'), cmt('/wc'), ssrDiv);

    const index = build(tpl, ssr);

    assert.strictEqual(index.elements[1], ssrDiv);
  });

  test('descends into a template-empty element to find its block marker', () => {
    // <ul><for …></ul> compiles to an empty <ul>.
    const tplUl = el('UL');
    const tpl = el('ROOT', tplUl);
    const marker = cmt('wr');
    const end = cmt('/wr');
    const ssr = el('ROOT', el('UL', marker, end));

    assert.deepStrictEqual(build(tpl, ssr).repeats, [{ start: marker, end, items: [] }]);
    // Sections without blocks skip that descent entirely.
    assert.deepStrictEqual(build(tpl, ssr, false).repeats, []);
  });

  test('stops at a child component that contributes no template children', () => {
    // Whatever the server rendered inside <my-child> belongs to that
    // component, so its markers must not be collected here.
    const tpl = el('ROOT', el('MY-CHILD'));
    const ssr = el('ROOT', el('MY-CHILD', cmt('wc'), cmt('/wc')));

    assert.deepStrictEqual(build(tpl, ssr).conds, []);
  });

  test('pairs slotted children the parent template owns', () => {
    const tplSpan = el('SPAN');
    const tpl = el('ROOT', el('MY-CHILD', tplSpan));
    const ssrSpan = el('SPAN');
    const ssr = el('ROOT', el('MY-CHILD', ssrSpan));

    assert.strictEqual(build(tpl, ssr).elements[2], ssrSpan);
  });

  test('bounds an in-place block range at its closing boundary', () => {
    // <for><if/><a/></for>: each item renders <!--wc--><!--/wc--><a>.
    const tpl = el('ROOT', el('A'));
    const firstItem = cmt('wi');
    const firstCond = cmt('wc');
    const firstEnd = cmt('/wc');
    const firstA = el('A');
    const secondItem = cmt('wi');
    const secondCond = cmt('wc');
    const ssr = el(
      'ROOT', firstItem, firstCond, firstEnd, firstA,
      secondItem, secondCond, cmt('/wc'), el('A'), cmt('/wr'),
    );

    const index = build(tpl, ssr, true, firstCond, secondItem);

    // The section root is the live parent the range belongs to.
    assert.strictEqual(index.elements[0], ssr);
    assert.strictEqual(index.elements[1], firstA);
    assert.deepStrictEqual(index.conds, [firstCond, firstEnd], 'must not claim the next item marker');
  });

  test('3-bit needMarkers mask reuses shared empty arrays and skips stray marker kinds safely', () => {
    const tpl = el('ROOT', el('DIV'));
    const condStart = cmt('wc');
    const condEnd = cmt('/wc');
    const strayRepStart = cmt('wr');
    const strayRepItem = cmt('wi');
    const strayRepEnd = cmt('/wr');
    const strayRawStart = cmt('w0');
    const strayRawEnd = cmt('/w0');
    const div = el('DIV');
    const ssr = el(
      'ROOT',
      condStart, condEnd,
      strayRepStart, strayRepItem, el('LI'), strayRepEnd,
      strayRawStart, el('B'), strayRawEnd,
      div,
    );

    const condOnly1 = build(tpl, ssr, MARKER_NEED_COND);
    const condOnly2 = build(tpl, ssr, MARKER_NEED_COND);
    assert.strictEqual(condOnly1.elements[1], div);
    assert.deepStrictEqual(condOnly1.conds, [condStart, condEnd]);
    assert.strictEqual(condOnly1.repeats, condOnly2.repeats, 'unused repeats array must reuse shared EMPTY');
    assert.strictEqual(condOnly1.raws, condOnly2.raws, 'unused raws array must reuse shared EMPTY');
    assert.deepStrictEqual(condOnly1.repeats, [], 'stray repeat marker must not mutate shared EMPTY');
    assert.deepStrictEqual(condOnly1.raws, [], 'stray raw marker must not mutate shared EMPTY');

    const rawOnly = build(tpl, ssr, MARKER_NEED_RAW);
    assert.strictEqual(rawOnly.conds, condOnly1.repeats, 'unused conds reuses shared EMPTY');
    assert.strictEqual(rawOnly.repeats, condOnly1.repeats);
    assert.deepStrictEqual(rawOnly.raws, [[strayRawStart, strayRawEnd]]);

    const repOnly = build(tpl, ssr, MARKER_NEED_REPEAT);
    assert.strictEqual(repOnly.conds, condOnly1.repeats);
    assert.strictEqual(repOnly.raws, condOnly1.raws);
    assert.deepStrictEqual(repOnly.repeats, [{ start: strayRepStart, items: [strayRepItem], end: strayRepEnd }]);
  });

  test('scratch-stack traversal is re-entrant safe and unwinds cleanly on throw', () => {
    const innerTpl = el('ROOT', el('P', el('EM')));
    const innerEm = el('EM');
    const innerP = el('P', innerEm);
    const innerSsr = el('ROOT', innerP);

    const outerTpl = el('ROOT', el('SECTION', el('SPAN')), el('FOOTER'));
    const outerSpan = el('SPAN');
    const outerSection = el('SECTION', outerSpan);
    const outerFooter = el('FOOTER');
    let innerResult: ReturnType<typeof build> | undefined;
    // Trigger a nested buildSSRIndex while the outer walk is mid-descent.
    const origFirstChild = outerSection.firstChild;
    let reentered = false;
    Object.defineProperty(outerSection, 'firstChild', {
      get() {
        if (!reentered) {
          reentered = true;
          innerResult = build(innerTpl, innerSsr, MARKER_NEED_COND);
        }
        return origFirstChild;
      },
    });
    const outerSsr = el('ROOT', outerSection, outerFooter);

    const outerResult = build(outerTpl, outerSsr, MARKER_NEED_COND);
    assert.ok(innerResult, 'nested buildSSRIndex must have run');
    assert.strictEqual(innerResult.elements[1], innerP);
    assert.strictEqual(innerResult.elements[2], innerEm);
    assert.strictEqual(outerResult.elements[1], outerSection);
    assert.strictEqual(outerResult.elements[2], outerSpan);
    assert.strictEqual(outerResult.elements[3], outerFooter);

    // An exception mid-walk must unwind the shared stack so subsequent walks stay clean.
    const badNode = el('SECTION');
    Object.defineProperty(badNode, 'firstChild', {
      get() { throw new Error('boom'); },
    });
    assert.throws(() => build(outerTpl, el('ROOT', badNode), MARKER_NEED_COND), /boom/);

    const afterThrow = build(innerTpl, innerSsr, MARKER_NEED_COND);
    assert.strictEqual(afterThrow.elements[1], innerP);
    assert.strictEqual(afterThrow.elements[2], innerEm);
  });
});
