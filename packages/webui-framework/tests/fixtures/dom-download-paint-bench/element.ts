// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * DOM Download + Paint time benchmark fixture.
 *
 * Renders repeated custom elements (`test-paint-card`) across both SSR and
 * pure-CSR modes, and across DOM (`shadow` / `light`) and CSS (`link` / `style`)
 * modes. Each card includes an in-DOM lightweight marker element
 * (`perf-paint-mark`) that stays connected (`display: none`, never removed so
 * SSR hydration element ordinals remain intact), waits for any pending
 * stylesheet links, and stamps a `performance.mark` inside
 * `requestAnimationFrame(() => setTimeout(..., 0))`.
 *
 * Once all expected component marks fire, overall "DOM Download + Paint time"
 * is recorded from navigation start through the final rAF + setTimeout paint
 * mark, floored by First Contentful Paint when available.
 */

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { inlineStyles } from '@microsoft/webui-framework/styles/style.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';
import { WebUIElement, attr, observable } from '@microsoft/webui-framework';

const MARK_PREFIX = 'dom-download-paint:';
const CARD_COUNT = 40;

interface CardItem {
  cid: string;
  heading: string;
  summary: string;
}

interface DomDownloadPaintSummary {
  mode: 'ssr' | 'csr';
  ssrInitialElementCount: number;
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

interface BenchWindow extends Window {
  __domDownloadPaintMarks?: Record<string, number>;
  __domDownloadPaintSummary?: DomDownloadPaintSummary;
}

const benchWindow = window as BenchWindow;
const marks: Record<string, number> = (benchWindow.__domDownloadPaintMarks = {});

const ssrInitialElementCount = document.querySelectorAll('test-paint-feed, test-paint-card').length;
const renderMode: 'ssr' | 'csr' = ssrInitialElementCount > 0 ? 'ssr' : 'csr';
let observedFcpMs = 0;

function buildCards(count: number): CardItem[] {
  const items: CardItem[] = new Array(count);
  for (let i = 0; i < count; i++) {
    const n = i + 1;
    items[i] = {
      cid: `card-${String(n).padStart(2, '0')}`,
      heading: `Card ${n}`,
      summary: `Client-rendered item ${n}`,
    };
  }
  return items;
}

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
    let marked = 0;
    let firstMark = Number.POSITIVE_INFINITY;
    let lastMark = 0;
    for (const [id, ts] of Object.entries(marks)) {
      if (!id.startsWith('card-')) continue;
      marked += 1;
      if (ts < firstMark) firstMark = ts;
      if (ts > lastMark) lastMark = ts;
    }
    if (marked >= CARD_COUNT) {
      const responseEndMs = readNavigationResponseEnd();
      const firstContentfulPaintMs = readFirstContentfulPaint();
      const domDownloadPaintMs = Math.max(lastMark, firstContentfulPaintMs);
      performance.mark('dom-download-paint:complete');
      benchWindow.__domDownloadPaintSummary = {
        mode: renderMode,
        ssrInitialElementCount,
        expectedCount: CARD_COUNT,
        markedCount: marked,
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
}

function waitForRootStylesheets(root: Node, done: () => void): void {
  // Support both ShadowRoot (11) and Document (9) across Shadow DOM and Light DOM modes.
  if (root.nodeType !== 11 && root.nodeType !== 9) {
    done();
    return;
  }
  const links = (root as ParentNode).querySelectorAll<HTMLLinkElement>('link[rel="stylesheet"]');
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
 * custom element. Stays in the DOM with `display: none` so SSR hydration
 * element ordinals are never shifted.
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
    waitForRootStylesheets(this.getRootNode(), () => {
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

startRuntime({
  styles: location.pathname.includes('-style/') ? inlineStyles : linkStyles,
  renderCompletion,
});

export class TestPaintCard extends WebUIElement {
  @attr cid = '';
  @attr heading = '';
  @attr summary = '';
}

TestPaintCard.define('test-paint-card');

export class TestPaintFeed extends WebUIElement {
  @observable cards: CardItem[] = [];
}

TestPaintFeed.define('test-paint-feed');

if (renderMode === 'csr') {
  const feed = document.createElement('test-paint-feed') as TestPaintFeed;
  feed.cards = buildCards(CARD_COUNT);
  document.body.appendChild(feed);
}
