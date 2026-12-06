// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * DOM Download + Paint time benchmark fixture.
 *
 * Renders repeated Shadow DOM custom elements (`test-paint-card`), each with
 * an external stylesheet link and an in-DOM lightweight marker element
 * (`perf-paint-mark`). Each marker stays connected (`display: none`, never
 * removed so SSR hydration element ordinals remain intact), waits for any
 * pending shadow-root stylesheet links, and stamps a `performance.mark` inside
 * `requestAnimationFrame(() => setTimeout(..., 0))`.
 *
 * Once all expected component marks fire, overall "DOM Download + Paint time"
 * is recorded from navigation start through the final rAF + setTimeout paint
 * mark, floored by First Contentful Paint when available.
 */

import { startRuntime } from '../../../src/runtime.js';
import '../../../src/styles-entry.js';
import { WebUIElement, attr, observable } from '../../../src/index.js';

const MARK_PREFIX = 'dom-download-paint:';
const INITIAL_CARD_COUNT = 40;

interface CardItem {
  cid: string;
  heading: string;
  summary: string;
}

interface DomDownloadPaintSummary {
  expectedCount: number;
  markedCount: number;
  responseEndMs: number;
  firstContentfulPaintMs: number;
  firstComponentMarkMs: number;
  lastComponentMarkMs: number;
  domDownloadPaintMs: number;
  paintAfterDownloadMs: number;
  marks: Record<string, number>;
}

interface CsrBatchSummary {
  count: number;
  startMs: number;
  lastMarkMs: number;
  paintMs: number;
}

interface BenchWindow extends Window {
  __domDownloadPaintMarks?: Record<string, number>;
  __domDownloadPaintSummary?: DomDownloadPaintSummary;
  __domDownloadPaintCsrBatch?: CsrBatchSummary;
  __runCsrPaintBatch?: (count: number) => void;
}

const benchWindow = window as BenchWindow;
const marks: Record<string, number> = (benchWindow.__domDownloadPaintMarks = {});

let csrPendingIds: Set<string> | null = null;
let csrStartMs = 0;
let observedFcpMs = 0;

function readNavigationResponseEnd(): number {
  const nav = performance.getEntriesByType('navigation')[0] as
    | PerformanceNavigationTiming
    | undefined;
  return nav ? nav.responseEnd : 0;
}

function readFirstContentfulPaint(): number {
  if (observedFcpMs > 0) return observedFcpMs;
  const fcp = performance.getEntriesByName('first-contentful-paint', 'paint')[0];
  return fcp ? fcp.startTime : 0;
}

function applyFcpFloor(summary: DomDownloadPaintSummary): void {
  const fcp = readFirstContentfulPaint();
  if (fcp > summary.firstContentfulPaintMs) {
    summary.firstContentfulPaintMs = fcp;
    summary.domDownloadPaintMs = Math.max(summary.lastComponentMarkMs, fcp);
    summary.paintAfterDownloadMs = Math.max(0, summary.domDownloadPaintMs - summary.responseEndMs);
  }
}

if (typeof PerformanceObserver !== 'undefined') {
  try {
    const paintObserver = new PerformanceObserver(list => {
      for (const entry of list.getEntries()) {
        if (entry.name === 'first-contentful-paint') {
          observedFcpMs = entry.startTime;
          if (benchWindow.__domDownloadPaintSummary) {
            applyFcpFloor(benchWindow.__domDownloadPaintSummary);
          }
        }
      }
    });
    paintObserver.observe({ type: 'paint', buffered: true });
  } catch {
    // Paint timing is unavailable in this environment.
  }
}

function recordComponentMark(markId: string): void {
  const markName = `${MARK_PREFIX}${markId}`;
  performance.mark(markName);
  const entries = performance.getEntriesByName(markName, 'mark');
  const markTime = entries.length > 0 ? entries[entries.length - 1].startTime : performance.now();
  marks[markId] = markTime;

  if (!benchWindow.__domDownloadPaintSummary) {
    let initialMarked = 0;
    let firstMark = Number.POSITIVE_INFINITY;
    let lastMark = 0;
    for (const [id, ts] of Object.entries(marks)) {
      if (!id.startsWith('card-')) continue;
      initialMarked += 1;
      if (ts < firstMark) firstMark = ts;
      if (ts > lastMark) lastMark = ts;
    }
    if (initialMarked >= INITIAL_CARD_COUNT) {
      const responseEndMs = readNavigationResponseEnd();
      const firstContentfulPaintMs = readFirstContentfulPaint();
      const domDownloadPaintMs = Math.max(lastMark, firstContentfulPaintMs);
      performance.mark('dom-download-paint:complete');
      benchWindow.__domDownloadPaintSummary = {
        expectedCount: INITIAL_CARD_COUNT,
        markedCount: initialMarked,
        responseEndMs,
        firstContentfulPaintMs,
        firstComponentMarkMs: firstMark,
        lastComponentMarkMs: lastMark,
        domDownloadPaintMs,
        paintAfterDownloadMs: Math.max(0, domDownloadPaintMs - responseEndMs),
        marks: { ...marks },
      };
    }
  }

  if (csrPendingIds && csrPendingIds.delete(markId) && csrPendingIds.size === 0) {
    let lastCsrMark = 0;
    let csrCount = 0;
    for (const [id, ts] of Object.entries(marks)) {
      if (!id.startsWith('csr-')) continue;
      csrCount += 1;
      if (ts > lastCsrMark) lastCsrMark = ts;
    }
    benchWindow.__domDownloadPaintCsrBatch = {
      count: csrCount,
      startMs: csrStartMs,
      lastMarkMs: lastCsrMark,
      paintMs: Math.max(0, lastCsrMark - csrStartMs),
    };
    csrPendingIds = null;
  }
}

function waitForShadowStylesheets(root: Node, done: () => void): void {
  if (!(root instanceof ShadowRoot)) {
    done();
    return;
  }
  const links = root.querySelectorAll<HTMLLinkElement>('link[rel="stylesheet"]');
  const pending: HTMLLinkElement[] = [];
  for (let i = 0; i < links.length; i++) {
    const link = links[i];
    if (!link.disabled && !link.sheet) {
      pending.push(link);
    }
  }
  if (pending.length === 0) {
    done();
    return;
  }
  let remaining = pending.length;
  const onSettled = (): void => {
    remaining -= 1;
    if (remaining === 0) done();
  };
  for (let i = 0; i < pending.length; i++) {
    const link = pending[i];
    link.addEventListener('load', onSettled, { once: true });
    link.addEventListener('error', onSettled, { once: true });
  }
}

/**
 * Lightweight paint-completion marker element placed inside each repeated
 * custom element's shadow root. Stays in the DOM with `display: none` so SSR
 * hydration element ordinals are never shifted.
 */
class PerfPaintMark extends HTMLElement {
  static observedAttributes = ['mark-id'];
  private scheduled = false;

  connectedCallback(): void {
    // Hide without removing from the DOM to preserve SSR hydration ordinals.
    this.style.display = 'none';
    this.tryScheduleMark();
  }

  attributeChangedCallback(): void {
    if (this.isConnected) {
      this.tryScheduleMark();
    }
  }

  private tryScheduleMark(): void {
    if (this.scheduled) return;
    const markId = this.getAttribute('mark-id');
    if (!markId) return;
    this.scheduled = true;
    waitForShadowStylesheets(this.getRootNode(), () => {
      requestAnimationFrame(() => {
        setTimeout(() => {
          recordComponentMark(markId);
        }, 0);
      });
    });
  }
}

if (!customElements.get('perf-paint-mark')) {
  customElements.define('perf-paint-mark', PerfPaintMark);
}

startRuntime();

export class TestPaintCard extends WebUIElement {
  @attr cid = '';
  @attr heading = '';
  @attr summary = '';
}

TestPaintCard.define('test-paint-card');

export class TestPaintFeed extends WebUIElement {
  @observable cards: CardItem[] = [];

  appendBatch(count: number): void {
    const added: CardItem[] = [];
    const nextIds = new Set<string>();
    for (let i = 1; i <= count; i++) {
      const cid = `csr-${String(i).padStart(2, '0')}`;
      nextIds.add(cid);
      added.push({
        cid,
        heading: `Client Card ${i}`,
        summary: `Dynamically appended item ${i}`,
      });
    }
    benchWindow.__domDownloadPaintCsrBatch = undefined;
    csrPendingIds = nextIds;
    csrStartMs = performance.now();
    this.cards = [...this.cards, ...added];
  }
}

TestPaintFeed.define('test-paint-feed');

benchWindow.__runCsrPaintBatch = (count: number): void => {
  const feed = document.querySelector('test-paint-feed') as TestPaintFeed | null;
  if (!feed) throw new Error('test-paint-feed not found');
  feed.appendBatch(count);
};
