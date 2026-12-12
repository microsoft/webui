// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '../../../src/runtime.js';
import { linkStyles } from '../../../src/styles/link.js';
import { inlineStyles } from '../../../src/styles/style.js';
import { renderCompletion } from '../../../src/render-completion-entry.js';
import {
  registerComponentStyles,
  type ComponentStyles,
} from '../../../src/element/styles.js';
import { observable, registerTemplateData, WebUIElement } from '../../../src/index.js';

startRuntime({ styles: [linkStyles, inlineStyles], renderCompletion });

const STYLESHEETS: Record<string, string> = {
  'test-shared-link-card': '/component-link-sharing/shared.css',
  'test-cold-link-card': '/component-link-sharing/cold.css',
  'test-import-link-card': '/component-link-sharing/import.css',
  'test-styled-link-card': '/component-link-sharing/styled.css',
};

interface LinkCardReport {
  readonly activeLinks: number;
  readonly adopted: number;
  readonly cards: number;
  readonly colors: string[];
  readonly distinctSheets: number;
  readonly guards: number;
  readonly hidden: number;
  readonly links: number;
  readonly sameSheetAsFirstBatch: boolean;
}

declare global {
  interface Window {
    __inspectLinkCards?: (tag: string) => LinkCardReport;
    __mountLinkCards?: (tag: string, count: number) => void;
    __registerLinkCards?: (tag: string, prepare: boolean) => Promise<void> | undefined;
    __removeLinkCards?: (tag: string) => void;
    __removedLinkCard?: WeakRef<Element>;
  }
}

class TestSharedLinkCard extends WebUIElement {}
class TestColdLinkCard extends WebUIElement {}
class TestImportLinkCard extends WebUIElement {}
class TestStyledLinkCard extends WebUIElement {}
class TestLinkMenu extends WebUIElement {
  @observable coldItems: Array<{ id: string }> = [];
  @observable importItems: Array<{ id: string }> = [];
  @observable sharedItems: Array<{ id: string }> = [];
}

registerTemplateData({
  'test-shared-link-card': { v: 8, h: '<p class="label">Shared</p>', sd: 1 },
  'test-cold-link-card': { v: 8, h: '<p class="label">Cold</p>', sd: 1 },
  'test-import-link-card': { v: 8, h: '<p class="label">Import</p>', sd: 1 },
  'test-styled-link-card': {
    v: 8,
    h: '<style>.label { font-weight: 700; }</style><p class="label">Styled</p>',
    sd: 1,
  },
  'test-link-menu': {
    v: 8,
    h: '<div class="cold"></div><div class="import"></div><div class="shared"></div>',
    sd: 1,
    r: [
      [0, 'item', 0, [1, 0], 3],
      [1, 'item', 1, [2, 0], 3],
      [2, 'item', 2, [3, 0], 3],
    ],
    dp: { coldItems: [0], importItems: [1], sharedItems: [2] },
    p: ['coldItems', 'importItems', 'sharedItems', 'id', ['item', 'id']],
    b: [
      { h: '<test-cold-link-card tabindex="0"></test-cold-link-card>', a: [['data-id', 0, 4]], ag: [[1, 0, 1]] },
      { h: '<test-import-link-card tabindex="0"></test-import-link-card>', a: [['data-id', 0, 4]], ag: [[1, 0, 1]] },
      { h: '<test-shared-link-card tabindex="0"></test-shared-link-card>', a: [['data-id', 0, 4]], ag: [[1, 0, 1]] },
    ],
  },
});
TestSharedLinkCard.define('test-shared-link-card');
TestColdLinkCard.define('test-cold-link-card');
TestImportLinkCard.define('test-import-link-card');
TestStyledLinkCard.define('test-styled-link-card');
TestLinkMenu.define('test-link-menu');

function linkCatalog(tag: string): ComponentStyles {
  return {
    version: 1,
    strategy: 'link',
    resources: { [tag]: { kind: 'link', href: STYLESHEETS[tag] } },
    closures: { [tag]: [tag] },
  };
}

const firstSheets = new Map<string, CSSStyleSheet>();

window.__registerLinkCards = (tag, prepare) => {
  // The router and component assets register through this hook, which also
  // warms the stylesheet. Plain registration models a cold client mount.
  if (prepare) return window.__webuiRegisterComponentStyles?.(linkCatalog(tag));
  registerComponentStyles(linkCatalog(tag));
  return undefined;
};

window.__mountLinkCards = (tag, count) => {
  const container = document.getElementById('cards');
  if (!container) throw new Error('Missing #cards container');
  const fragment = document.createDocumentFragment();
  for (let i = 0; i < count; i++) fragment.append(document.createElement(tag));
  container.append(fragment);
};

window.__removeLinkCards = (tag) => {
  for (const card of document.querySelectorAll(tag)) card.remove();
};

window.__inspectLinkCards = (tag) => {
  const sheets = new Set<CSSStyleSheet>();
  const colors = new Set<string>();
  let activeLinks = 0;
  let adopted = 0;
  let guards = 0;
  let hidden = 0;
  let links = 0;
  let sameSheetAsFirstBatch = true;
  const cards = document.querySelectorAll(tag);
  for (const card of cards) {
    const root = card.shadowRoot;
    if (!root) throw new Error(`Missing shadow root for <${tag}>`);
    for (const link of root.querySelectorAll('link')) {
      links += 1;
      if (!link.disabled) activeLinks += 1;
    }
    for (const style of root.querySelectorAll('style')) {
      if (style.textContent?.includes(':host')) guards += 1;
    }
    adopted += root.adoptedStyleSheets.length;
    for (const sheet of root.adoptedStyleSheets) {
      sheets.add(sheet);
      const first = firstSheets.get(tag);
      if (!first) firstSheets.set(tag, sheet);
      else if (first !== sheet) sameSheetAsFirstBatch = false;
    }
    if (!card.checkVisibility({ visibilityProperty: true })) hidden += 1;
    const label = root.querySelector('.label');
    colors.add(label ? getComputedStyle(label).color : 'missing');
  }
  return {
    activeLinks,
    adopted,
    cards: cards.length,
    colors: [...colors],
    distinctSheets: sheets.size,
    guards,
    hidden,
    links,
    sameSheetAsFirstBatch,
  };
};
