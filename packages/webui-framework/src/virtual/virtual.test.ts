// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { describe, test } from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  RAIL_CENTER_PX,
  RAIL_GUARD_HIGH_PX,
  RAIL_GUARD_LOW_PX,
  SAFE_NATIVE_EXTENT_PX,
  VIRTUAL_BASE_CSS,
} from './types.js';

// Provide a minimal HTMLElement base in Node before importing browser modules.
if (typeof (globalThis as { HTMLElement?: unknown }).HTMLElement === 'undefined') {
  (globalThis as { HTMLElement?: unknown }).HTMLElement = class {};
}

const [{ BoundedSparseDeviations, DeviationFenwickTree }, { SegmentedRail }, dom, { applyBoundaryBootstrap }] = await Promise.all([
  import('./measured.js'),
  import('./rail.js'),
  import('./dom.js'),
  import('./../streaming-bootstrap.js'),
]);

/** Deterministic xorshift32 PRNG for reproducible property-based oracles. */
function makeRng(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state ^= state << 13;
    state ^= state >>> 17;
    state ^= state << 5;
    return (state >>> 0) / 0x1_0000_0000;
  };
}

describe('Cross-language VIRTUAL_BASE_CSS parity', () => {
  test('TS VIRTUAL_BASE_CSS matches canonical Rust webui-protocol definition byte-for-byte', () => {
    const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..', '..', '..');
    const rustProtoSrc = readFileSync(resolve(repoRoot, 'crates', 'webui-protocol', 'src', 'lib.rs'), 'utf8');
    const match = rustProtoSrc.match(/pub const VIRTUAL_BASE_CSS: &str = concat!\(([\s\S]*?)\);/);
    assert.ok(match, 'expected VIRTUAL_BASE_CSS concat! definition in crates/webui-protocol/src/lib.rs');
    const rustCss = [...match[1].matchAll(/"((?:\\.|[^"\\])*)"/g)]
      .map((m) => JSON.parse(`"${m[1]}"`) as string)
      .join('');
    assert.equal(VIRTUAL_BASE_CSS, rustCss);
    assert.equal(VIRTUAL_BASE_CSS.includes(':has('), false, 'VIRTUAL_BASE_CSS must not inject :has() selectors');
    assert.ok(VIRTUAL_BASE_CSS.includes('[data-wv-list]{overflow-anchor:none}'));
    assert.ok(VIRTUAL_BASE_CSS.includes('table[data-wv-table]{table-layout:fixed}'));
  });
});

describe('Virtual DOM helpers (ARIA, seeds, ShadowRoot leases)', () => {
  test('setRowAriaPosition uses aria-rowindex for <tr> and role="row", never aria-posinset', () => {
    const attrs = new Map<string, string>();
    const makeEl = (localName: string, role?: string) => ({
      localName,
      getAttribute: (k: string) => (k === 'role' ? (role ?? null) : (attrs.get(k) ?? null)),
      setAttribute: (k: string, v: string) => { attrs.set(k, v); },
    }) as unknown as Element;

    // Native <tr> with 1 <thead> header row -> row 0 gets aria-rowindex="2".
    dom.setRowAriaPosition(makeEl('tr'), 0, 500, false, 0, 1);
    assert.equal(attrs.get('aria-rowindex'), '2');
    assert.equal(attrs.has('aria-posinset'), false);
    assert.equal(attrs.has('aria-setsize'), false);

    // Authored aria-rowindex (mask bit 8) is never overwritten.
    attrs.clear();
    dom.setRowAriaPosition(makeEl('tr'), 5, 500, false, 8, 1);
    assert.equal(attrs.has('aria-rowindex'), false);

    // Explicit role="row" uses aria-rowindex, not aria-posinset/setsize.
    attrs.clear();
    dom.setRowAriaPosition(makeEl('div', 'row'), 4, 50, false, 0, -1);
    assert.equal(attrs.get('aria-rowindex'), '5');
    assert.equal(attrs.has('aria-posinset'), false);
  });

  test('detectAuthoredAriaPosMask inspects only the root element and ignores text, comments, attribute values, and descendants', () => {
    // Minimal <template> root-attribute parser stub for Node (real Blink HTML5
    // parsing is additionally exercised end-to-end in virtualization.spec.ts).
    const prevDocument = (globalThis as { document?: unknown }).document;
    const prevWindow = (globalThis as { window?: unknown }).window;
    let templateParses = 0;
    const parseRootAttrs = (html: string): Set<string> | null => {
      let i = 0;
      while ((i = html.indexOf('<', i)) >= 0) {
        if (html.startsWith('<!--', i)) {
          const end = html.indexOf('-->', i + 4);
          if (end < 0) return null;
          i = end + 3;
          continue;
        }
        const c = html[i + 1];
        if (!c || c === '!' || c === '/' || c === '?') {
          const gt = html.indexOf('>', i + 1);
          if (gt < 0) return null;
          i = gt + 1;
          continue;
        }
        for (i += 2; i < html.length && html[i] > ' ' && html[i] !== '>' && html[i] !== '/'; i++);
        const names = new Set<string>();
        while (i < html.length) {
          while (i < html.length && (html[i] <= ' ' || html[i] === '/')) i++;
          if (i >= html.length || html[i] === '>') return names;
          const start = i;
          while (i < html.length && html[i] > ' ' && html[i] !== '=' && html[i] !== '/' && html[i] !== '>') i++;
          if (i > start) names.add(html.slice(start, i).toLowerCase());
          while (i < html.length && html[i] <= ' ') i++;
          if (html[i] === '=') {
            for (i++; i < html.length && html[i] <= ' '; i++);
            const q = html[i];
            if (q === '"' || q === "'") {
              const close = html.indexOf(q, i + 1);
              if (close < 0) return names;
              i = close + 1;
            } else {
              while (i < html.length && html[i] > ' ' && html[i] !== '>') i++;
            }
          }
        }
        return names;
      }
      return null;
    };
    (globalThis as { window?: unknown }).window = {};
    (globalThis as { document?: unknown }).document = {
      createElement: () => {
        const content: { firstElementChild: Element | null } = { firstElementChild: null };
        return {
          content,
          set innerHTML(html: string) {
            templateParses++;
            const names = parseRootAttrs(html);
            content.firstElementChild = names
              ? ({ hasAttribute: (k: string) => names.has(k.toLowerCase()) } as unknown as Element)
              : null;
          },
        };
      },
    };
    try {
      // Fast path: templates without positional ARIA names never parse HTML.
      assert.equal(dom.detectAuthoredAriaPosMask({ h: '<li aria-label="row">plain</li>' }), 0);
      assert.equal(templateParses, 0);

      // Controls that must NOT set any mask bits:
      // 1. Plain text content mentioning positional ARIA names.
      assert.equal(
        dom.detectAuthoredAriaPosMask({
          h: '<li class="row">Documenting aria-posinset="1" aria-setsize="9" aria-colindex="2" aria-rowindex="3"</li>',
        }),
        0,
      );
      // 2. Static positional ARIA attributes on a nested descendant.
      assert.equal(
        dom.detectAuthoredAriaPosMask({
          h: '<li class="row"><span role="option" aria-posinset="1" aria-setsize="9" aria-colindex="2" aria-rowindex="3">x</span></li>',
        }),
        0,
      );
      // 3. Dynamic positional ARIA bindings targeting a descendant (targetIndex >= 2).
      assert.equal(
        dom.detectAuthoredAriaPosMask({
          h: '<li class="row"><span></span></li>',
          a: [
            ['aria-setsize', 0, 0],
            ['aria-posinset', 0, 1],
            ['aria-colindex', 0, 2],
            ['aria-rowindex', 0, 3],
          ],
          ag: [[2, 0, 4]],
        }),
        0,
      );
      // 4. Root attribute values and leading HTML comments containing ARIA names.
      assert.equal(
        dom.detectAuthoredAriaPosMask({
          h: '<!-- aria-posinset="1" --><li title="aria-posinset=\'1\' aria-setsize" data-note=\'aria-colindex aria-rowindex\'></li>',
        }),
        0,
      );

      // Static root attributes (including mixed case and unquoted values).
      assert.equal(
        dom.detectAuthoredAriaPosMask({
          h: '<li ARIA-POSINSET="4" aria-setsize=10><span>text</span></li>',
        }),
        1 | 2,
      );
      assert.equal(
        dom.detectAuthoredAriaPosMask({
          h: '<div role="gridcell" aria-colindex="3"/>',
        }),
        4,
      );
      assert.equal(
        dom.detectAuthoredAriaPosMask({
          h: '<tr aria-rowindex="7"><td></td></tr>',
        }),
        8,
      );

      // Mixed root + nested dynamic bindings: only target === 1 contributes to the mask.
      const mixedMask = dom.detectAuthoredAriaPosMask({
        h: '<li class="row"><span></span></li>',
        a: [
          ['aria-setsize', 0, 0],
          ['aria-posinset', 0, 1],
          ['aria-colindex', 0, 2],
        ],
        ag: [
          [1, 0, 1],
          [2, 1, 2],
        ],
      });
      assert.equal(mixedMask, 1);

      // Property bindings (`kind: 1` / `kind: 4`) on root `target === 1` are detected.
      assert.equal(
        dom.detectAuthoredAriaPosMask({
          h: '<div role="gridcell"></div>',
          a: [['ariaColIndex', 1, 0]],
          ag: [[1, 0, 1]],
        }),
        4,
      );

      // End-to-end with setRowAriaPosition: nested/text controls must NOT suppress generated root positions.
      const attrs = new Map<string, string>();
      const rowEl = {
        localName: 'li',
        getAttribute: (k: string) => attrs.get(k) ?? null,
        setAttribute: (k: string, v: string) => { attrs.set(k, v); },
      } as unknown as Element;
      const nestedMask = dom.detectAuthoredAriaPosMask({
        h: '<li class="row">aria-posinset <span aria-setsize="3" aria-posinset="1"></span></li>',
        a: [['aria-posinset', 0, 0]],
        ag: [[2, 0, 1]],
      });
      dom.setRowAriaPosition(rowEl, 9, 100, true, nestedMask);
      assert.equal(attrs.get('aria-setsize'), '100');
      assert.equal(attrs.get('aria-posinset'), '10');

      // Mixed mask preserves authored root aria-setsize while still generating root aria-posinset.
      attrs.clear();
      dom.setRowAriaPosition(rowEl, 9, 100, true, mixedMask);
      assert.equal(attrs.has('aria-setsize'), false);
      assert.equal(attrs.get('aria-posinset'), '10');

      // Top-level `<if>` branching repeat body resolves the active branch's root mask per instance.
      const branchMeta = {
        h: '',
        c: [
          [[[0], [0]], 10, [0, 0]],
          [[[0], [1]], 11, [0, 0, 1]],
        ] as unknown as NonNullable<import('../template-types.js').TemplateBlockMeta['c']>,
      };
      const blockMask = dom.detectAuthoredAriaPosMask(branchMeta, true);
      assert.equal(blockMask, -1);

      const blocks = new Map<number, import('../template-types.js').TemplateBlockMeta>([
        [10, { h: '<li class="custom"></li>', a: [['aria-posinset', 0, 2]], ag: [[1, 0, 1]] }],
        [11, { h: '<li class="plain">aria-posinset <span aria-posinset="1"></span></li>' }],
      ]);
      const fakeHost = {
        $block: (idx: number) => blocks.get(idx),
      } as unknown as import('./types.js').VirtualHostElement;

      const customInst = {
        meta: branchMeta,
        conds: [{ meta: blocks.get(10)! }, {}],
      } as unknown as import('../element/types.js').TemplateInstance;
      const plainInst = {
        meta: branchMeta,
        conds: [{}, { meta: blocks.get(11)! }],
      } as unknown as import('../element/types.js').TemplateInstance;

      assert.equal(dom.resolveInstanceAriaPosMask(fakeHost, customInst, blockMask), 2);
      assert.equal(dom.resolveInstanceAriaPosMask(fakeHost, plainInst, blockMask), 0);
    } finally {
      (globalThis as { document?: unknown }).document = prevDocument;
      (globalThis as { window?: unknown }).window = prevWindow;
    }
  });

  test('consumeSeedById matches out-of-order hydration seeds without consuming other lists', () => {
    const prevWindow = (globalThis as { window?: unknown }).window;
    const seeds = [
      { v: 1 as const, id: 0, start: 0, count: 40, total: 500, topPx: 0, bottomPx: 18400 },
      { v: 1 as const, id: 1, start: 60, count: 40, total: 100, topPx: 2400, bottomPx: 0 },
    ];
    (globalThis as { window?: unknown }).window = { __webui: { virtualSeeds: seeds } };
    try {
      const second = dom.consumeSeedById(1);
      assert.equal(second?.id, 1);
      assert.equal(second?.start, 60);
      assert.equal(dom.consumeSeedById(99), undefined);
      const first = dom.consumeSeedById(0);
      assert.equal(first?.id, 0);
      assert.equal(first?.total, 500);
      assert.equal(((globalThis as { window: { __webui: { virtualSeeds?: unknown } } }).window.__webui).virtualSeeds, undefined);
    } finally {
      (globalThis as { window?: unknown }).window = prevWindow;
    }
  });

  test('snapshotSeeds preserves deferred SSR seeds (including nested shadow roots) across global virtualSeeds deletion and releases on consume', () => {
    const prevWindow = (globalThis as { window?: unknown }).window;
    const seed = { v: 1 as const, id: 7, start: 80, count: 40, total: 120, topPx: 3200, bottomPx: 0 };
    const nestedSeed = { v: 1 as const, id: 8, start: 60, count: 40, total: 100, topPx: 2400, bottomPx: 0 };
    (globalThis as { window?: unknown }).window = { __webui: { virtualSeeds: [seed, nestedSeed] } };
    try {
      const spacerEl = {
        nodeType: 1,
        nextSibling: null,
        hasAttribute: (name: string) => name === 'data-wv-seed',
        getAttribute: (name: string) => (name === 'data-wv-seed' ? '7' : null),
      } as unknown as Element;
      const nestedSpacerEl = {
        nodeType: 1,
        nextSibling: null,
        hasAttribute: (name: string) => name === 'data-wv-seed',
        getAttribute: (name: string) => (name === 'data-wv-seed' ? '8' : null),
      } as unknown as Element;
      const nestedShadow = {
        querySelectorAll: () => [nestedSpacerEl],
      } as unknown as ShadowRoot;
      const childHost = { getAttribute: () => null, shadowRoot: nestedShadow } as unknown as Element;
      const root = {
        querySelectorAll: () => [spacerEl, childHost],
      } as unknown as ParentNode;
      const anchor = { nextSibling: spacerEl } as unknown as Comment;
      const nestedAnchor = { nextSibling: nestedSpacerEl } as unknown as Comment;

      // Snapshot during $primeSSRStateForDeferral / $hydrate; idempotent on repeated calls.
      dom.snapshotSeeds(root);
      dom.snapshotSeeds(root);
      assert.equal(((globalThis as { window: { __webui: { virtualSeeds?: unknown } } }).window.__webui).virtualSeeds, undefined);

      // Even after router clears global virtualSeeds, deferred activation recovers exact seeds once.
      assert.deepEqual(dom.consumeRepeatSeed(anchor, null), seed);
      assert.equal(dom.consumeRepeatSeed(anchor, null), undefined);
      assert.deepEqual(dom.consumeRepeatSeed(nestedAnchor, null), nestedSeed);
      assert.equal(dom.consumeRepeatSeed(nestedAnchor, null), undefined);
    } finally {
      (globalThis as { window?: unknown }).window = prevWindow;
    }
  });

  test('hasOpenPopoverOrDialog inspects open descendant shadow roots iteratively', () => {
    const innerPop = {
      localName: 'div',
      matches: (sel: string) => sel === ':popover-open',
      getAttribute: () => null,
      shadowRoot: null,
      firstElementChild: null,
      nextElementSibling: null,
    };
    const childHost = {
      localName: 'x-menu',
      matches: () => false,
      getAttribute: () => null,
      shadowRoot: { firstElementChild: innerPop },
      firstElementChild: null,
      nextElementSibling: null,
    };
    const rowEl = {
      localName: 'div',
      matches: () => false,
      getAttribute: () => null,
      shadowRoot: null,
      firstElementChild: childHost,
      nextElementSibling: null,
    } as unknown as Element;

    assert.equal(dom.hasOpenPopoverOrDialog(rowEl), true);
  });

  test('findEnclosingById traverses across ShadowRoot.host boundaries', () => {
    const outerScroller = { nodeType: 1, id: 'outer-scroll', parentNode: null };
    const shadowHost = { nodeType: 1, id: 'inner-host', parentNode: outerScroller };
    const shadowRoot = { nodeType: 11, parentNode: null, host: shadowHost };
    const wrapper = { nodeType: 1, id: 'wrap', parentNode: shadowRoot };
    const listEl = { nodeType: 1, id: 'list', parentNode: wrapper } as unknown as HTMLElement;

    assert.equal(dom.findEnclosingById(listEl, 'outer-scroll'), outerScroller as unknown as HTMLElement);
    assert.equal(dom.findEnclosingById(listEl, 'inner-host'), shadowHost as unknown as HTMLElement);
    assert.equal(dom.findEnclosingById(listEl, 'missing'), null);
  });

  test('applyBoundaryBootstrap replaces unconsumed virtualSeeds with matching id instead of duplicating', () => {
    const prevWindow = (globalThis as { window?: unknown }).window;
    const prevDocument = (globalThis as { document?: unknown }).document;
    (globalThis as { document?: unknown }).document = {};
    (globalThis as { window?: unknown }).window = {
      __webui: {
        virtualSeeds: [
          { v: 1, id: 0, start: 0, count: 10, total: 100, topPx: 0, bottomPx: 3600 },
          { v: 1, id: 1, start: 0, count: 10, total: 50, topPx: 0, bottomPx: 1600 },
        ],
      },
    };
    try {
      applyBoundaryBootstrap({
        componentStyles: { version: 1, strategy: 'link', resources: {}, closures: {} },
        virtualSeeds: [
          { v: 1, id: 0, start: 20, count: 10, total: 200, topPx: 800, bottomPx: 6800 },
          { v: 1, id: 2, start: 0, count: 5, total: 25, topPx: 0, bottomPx: 800 },
        ],
      } as unknown as import('../streaming-protocol.js').BoundaryBootstrap);
      const seeds = (globalThis as unknown as { window: { __webui: { virtualSeeds: Array<{ id: number; total: number; start: number }> } } }).window.__webui.virtualSeeds;
      assert.equal(seeds.length, 3);
      assert.deepEqual(seeds.map((s) => [s.id, s.start, s.total]), [
        [0, 20, 200],
        [1, 0, 50],
        [2, 0, 25],
      ]);
    } finally {
      (globalThis as { window?: unknown }).window = prevWindow;
      (globalThis as { document?: unknown }).document = prevDocument;
    }
  });
});

describe('DeviationFenwickTree (resident measured geometry)', () => {
  test('allocates exactly one Float64Array(N + 1) and matches prefix-sum oracle across DPRs', () => {
    const estimate = 48;
    const n = 250;
    const tree = new DeviationFenwickTree(n, estimate);
    assert.equal(tree.byteLength, 8 * (n + 1), 'backing store must be exactly 8*(N+1) bytes');

    const exact = new Float64Array(n).fill(estimate);
    const rng = makeRng(0xC0FFEE42);
    const dprs = [1, 1.25, 1.5, 2];

    for (let step = 0; step < 3000; step++) {
      const idx = Math.floor(rng() * n);
      const dpr = dprs[step % dprs.length];
      // Simulate realistic fractional CSS heights quantized to device pixels.
      const height = Math.round((20 + rng() * 180) * dpr) / dpr;
      const expectedDiff = height - exact[idx];
      const reportedDiff = tree.setHeight(idx, height);
      if (Math.abs(expectedDiff) >= 0.01) {
        assert.ok(
          Math.abs(reportedDiff - expectedDiff) < 1e-6,
          `step ${step}: diff ${reportedDiff} != ${expectedDiff}`,
        );
        exact[idx] = height;
      }

      if (step % 150 === 0) {
        let running = 0;
        for (let i = 0; i < n; i++) {
          assert.ok(Math.abs(tree.offsetOf(i) - running) < 1e-5, `offsetOf(${i}) drift`);
          assert.ok(Math.abs(tree.sizeOf(i) - exact[i]) < 1e-5, `sizeOf(${i}) drift`);
          // Verify binary lifting for start, midpoint, and just before end of every row.
          assert.equal(tree.indexAtOffset(running + 0.001), i);
          assert.equal(tree.indexAtOffset(running + exact[i] * 0.5), i);
          running += exact[i];
        }
        assert.ok(Math.abs(tree.totalSize() - running) < 1e-5, 'totalSize drift');
        assert.equal(tree.indexAtOffset(running + 100), n - 1);
      }
    }
  });

  test('scales to N = 100,000 with exact 8*(N+1) ArrayBuffer byte length', () => {
    const n = 100_000;
    const tree = new DeviationFenwickTree(n, 40);
    assert.equal(tree.byteLength, 8 * (n + 1));
    assert.equal(tree.totalSize(), 4_000_000);
    tree.setHeight(50_000, 120);
    assert.equal(tree.totalSize(), 4_000_080);
    assert.equal(tree.offsetOf(50_000), 2_000_000);
    assert.equal(tree.offsetOf(50_001), 2_000_120);
    assert.equal(tree.indexAtOffset(2_000_050), 50_000);
    assert.equal(tree.indexAtOffset(2_000_120), 50_001);
  });

  test('supports 0px collapsed rows (display: none) and subsequent expansion in both resident Fenwick and sparse stores', () => {
    const tree = new DeviationFenwickTree(10, 48);
    assert.equal(tree.byteLength, 8 * 11, '0px support must keep exact single Float64Array(N+1)');
    const sparse = new BoundedSparseDeviations(10, 48);

    // Collapse index 3 from 48px -> 0px.
    assert.equal(tree.setHeight(3, 0), -48);
    assert.equal(sparse.setHeight(3, 0), -48);
    assert.equal(tree.sizeOf(3), 0);
    assert.equal(sparse.sizeOf(3), 0);
    assert.equal(tree.offsetOf(3), 144);
    assert.equal(tree.offsetOf(4), 144);
    assert.equal(sparse.offsetOf(3), 144);
    assert.equal(sparse.offsetOf(4), 144);
    assert.equal(tree.totalSize(), 432);
    assert.equal(sparse.totalSize(), 432);
    // Offset 144 skips the 0px row 3 directly to row 4 in both engines.
    assert.equal(tree.indexAtOffset(144), 4);
    assert.equal(sparse.indexAtOffset(144), 4);
    // Re-recording 0px is a no-op; negative heights are ignored.
    assert.equal(tree.setHeight(3, 0), 0);
    assert.equal(tree.setHeight(3, -10), 0);
    assert.equal(sparse.setHeight(3, 0), 0);
    assert.equal(sparse.setHeight(3, -10), 0);

    // Expand index 3 back from 0px -> 96px.
    assert.equal(tree.setHeight(3, 96), 96);
    assert.equal(sparse.setHeight(3, 96), 96);
    assert.equal(tree.sizeOf(3), 96);
    assert.equal(sparse.sizeOf(3), 96);
    assert.equal(tree.offsetOf(4), 240);
    assert.equal(sparse.offsetOf(4), 240);
    assert.equal(tree.totalSize(), 528);
    assert.equal(sparse.totalSize(), 528);
    assert.equal(tree.indexAtOffset(180), 3);
    assert.equal(sparse.indexAtOffset(180), 3);
  });
});

describe('SegmentedRail (10M+ row scroll rail oracle)', () => {
  test('transparent 1:1 passthrough below SAFE_NATIVE_EXTENT_PX', () => {
    const rail = new SegmentedRail();
    const frame = rail.beginFrame(1200, 600, 500_000);
    assert.equal(frame.rebased, false);
    assert.equal(frame.logicalScrollTop, 1200);
    assert.equal(frame.physicalScrollTop, 1200);
    assert.equal(rail.toPhysicalOffset(1000), 1000);
    assert.equal(rail.toPhysicalOffset(2000), 2000);
  });

  test('gradual small-step scrollbar thumb drag maps proportionally across 440M px without mid-drag rebase', () => {
    const totalLogicalPx = 10_000_000 * 44; // 440,000,000 CSS px
    const vpH = 800;
    const maxPhys = SAFE_NATIVE_EXTENT_PX - vpH;
    const maxLogical = totalLogicalPx - vpH;
    const rail = new SegmentedRail();

    rail.setThumbDragging(true);
    // Gradual 400px (< 2*vpH) thumb drags from 0% toward 100% must map proportionally
    // and never rewrite physicalScrollTop while the user holds the thumb.
    for (let step = 1; step <= 20; step++) {
      const phys = step * 400_000;
      const clamped = Math.min(maxPhys, phys);
      const frame = rail.beginFrame(clamped, vpH, totalLogicalPx);
      assert.equal(frame.rebased, false, 'must not rebase physical scrollTop during thumb drag');
      assert.equal(frame.physicalScrollTop, clamped);
      const expectedLogical = (clamped / maxPhys) * maxLogical;
      assert.ok(
        Math.abs(frame.logicalScrollTop - expectedLogical) <= 1,
        `step ${step}: proportional logical mismatch (${frame.logicalScrollTop} vs ${expectedLogical})`,
      );
      assert.ok(
        Math.abs(rail.toPhysicalOffset(frame.logicalScrollTop) - clamped) <= 1,
        'viewport content must align with thumb position',
      );
    }
    rail.setThumbDragging(false);
  });

  test('randomized wheel scrolls, guard-band rebases, and thumb jumps across 440M px maintain <= 1px anchor error', () => {
    const totalLogicalPx = 10_000_000 * 44; // 440,000,000 CSS px
    const vpH = 800;
    const rail = new SegmentedRail();
    const rng = makeRng(0xDEADBEEF);

    let physScroll = 0;
    let rebaseCount = 0;

    // 1. Continuous wheel scrolling forward across upper guard band triggers atomic rebase.
    for (let i = 0; i < 120; i++) {
      rail.lastInputKind = 0;
      physScroll += 100_000;
      const prevLogical = rail.logicalOriginPx + physScroll;
      const frame = rail.beginFrame(physScroll, vpH, totalLogicalPx);
      assert.ok(
        Math.abs(frame.logicalScrollTop - Math.min(totalLogicalPx - vpH, prevLogical)) <= 1,
        `continuous scroll logical mismatch at step ${i}`,
      );
      // Anchor screen invariant: logicalOriginPx + physicalScrollTop === logicalScrollTop.
      assert.ok(
        Math.abs((rail.logicalOriginPx + frame.physicalScrollTop) - frame.logicalScrollTop) <= 1,
        `rebase anchor error > 1px at step ${i}`,
      );
      if (frame.rebased) {
        rebaseCount++;
        assert.ok(
          Math.abs(frame.physicalScrollTop - RAIL_CENTER_PX) <= 1,
          'rebase should re-center near RAIL_CENTER_PX',
        );
      }
      physScroll = frame.physicalScrollTop;
    }
    assert.ok(rebaseCount >= 1, 'expected at least one high guard-band rebase');

    // 2. Continuous wheel scrolling backward across lower guard band triggers atomic rebase.
    let lowRebases = 0;
    for (let i = 0; i < 60; i++) {
      rail.lastInputKind = 0;
      physScroll = Math.max(0, physScroll - 100_000);
      const frame = rail.beginFrame(physScroll, vpH, totalLogicalPx);
      assert.ok(
        Math.abs((rail.logicalOriginPx + frame.physicalScrollTop) - frame.logicalScrollTop) <= 1,
        `low rebase anchor error > 1px`,
      );
      if (frame.rebased) lowRebases++;
      physScroll = frame.physicalScrollTop;
    }
    assert.ok(lowRebases >= 1, 'expected at least one low guard-band rebase');

    // 3. Discontinuous scrollbar thumb jumps across 0%..100%.
    const maxPhys = SAFE_NATIVE_EXTENT_PX - vpH;
    const maxLogical = totalLogicalPx - vpH;
    for (let trial = 0; trial < 50; trial++) {
      const ratio = rng();
      const targetPhys = Math.floor(ratio * maxPhys);
      rail.lastInputKind = 1;
      rail.lastPhysicalScrollTop = targetPhys > maxPhys / 2 ? 0 : maxPhys;
      const frame = rail.beginFrame(targetPhys, vpH, totalLogicalPx);
      const expectedLogical = ratio * maxLogical;
      assert.ok(
        Math.abs(frame.logicalScrollTop - expectedLogical) <= Math.max(2, maxLogical / maxPhys * 2),
        `thumb jump ratio ${ratio} mismatch`,
      );
      assert.ok(
        Math.abs((rail.logicalOriginPx + frame.physicalScrollTop) - frame.logicalScrollTop) <= 1,
        'thumb jump anchor invariant violated',
      );
    }

    // 4. Programmatic scrollToLogical to last row and first row.
    const toEnd = rail.scrollToLogical(maxLogical, vpH, totalLogicalPx, maxLogical - 440, totalLogicalPx);
    assert.equal(toEnd.logicalScrollTop, maxLogical);
    assert.ok(Math.abs((rail.logicalOriginPx + toEnd.physicalScrollTop) - maxLogical) <= 1);
    assert.equal(toEnd.physicalTotalPx, SAFE_NATIVE_EXTENT_PX);

    const toStart = rail.scrollToLogical(0, vpH, totalLogicalPx, 0, 880);
    assert.equal(toStart.logicalScrollTop, 0);
    assert.equal(toStart.physicalScrollTop, 0);
    assert.equal(rail.logicalOriginPx, 0);
    assert.ok(RAIL_GUARD_LOW_PX < RAIL_CENTER_PX && RAIL_CENTER_PX < RAIL_GUARD_HIGH_PX);
  });
});

describe('ensureVirtualBaseCss CSP nonce resolution', () => {
  function makeDoc(opts: { globalNonce?: string; metaNonce?: string }) {
    const appended: Array<{ attrs: Map<string, string>; textContent: string }> = [];
    const doc = {
      nodeType: 9,
      parentNode: null,
      defaultView: opts.globalNonce ? { __webui: { nonce: opts.globalNonce } } : {},
      head: {
        appendChild(el: { attrs: Map<string, string>; textContent: string }) {
          appended.push(el);
          return el;
        },
      },
      querySelector(sel: string) {
        if (sel === 'meta[name="webui-nonce"]' && opts.metaNonce) {
          return { content: opts.metaNonce };
        }
        return null;
      },
      createElement(_tag: string) {
        const attrs = new Map<string, string>();
        return {
          attrs,
          textContent: '',
          setAttribute(k: string, v: string) { attrs.set(k, v); },
        };
      },
    };
    const hostNode = { ownerDocument: doc, parentNode: doc };
    return { doc, hostNode, appended };
  }

  test('falls back to <meta name="webui-nonce"> when window.__webui.nonce is absent', () => {
    const { hostNode, appended } = makeDoc({ metaNonce: 'virtual-meta-nonce' });
    dom.ensureVirtualBaseCss(hostNode as unknown as Node);
    assert.equal(appended.length, 1);
    assert.equal(appended[0].attrs.get('nonce'), 'virtual-meta-nonce');
    assert.equal(appended[0].attrs.get('data-webui-resource'), 'webui-virtual-ssr');
    assert.equal(appended[0].textContent, VIRTUAL_BASE_CSS);
  });

  test('prefers window.__webui.nonce over <meta name="webui-nonce"> when both exist', () => {
    const { hostNode, appended } = makeDoc({
      globalNonce: 'virtual-global-nonce',
      metaNonce: 'virtual-meta-nonce',
    });
    dom.ensureVirtualBaseCss(hostNode as unknown as Node);
    assert.equal(appended.length, 1);
    assert.equal(appended[0].attrs.get('nonce'), 'virtual-global-nonce');
  });
});
