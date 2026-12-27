// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';
import {
  _clf,
  _cn,
  _forG,
  _hs,
  _reg,
  _rg,
  _rs,
  _s,
  _sa,
  _vw,
} from '@microsoft/webui-framework/aot-runtime.js';
import type { AotBlockSpec, AotComponentSpec, AotHost, AotScope, AotView } from '@microsoft/webui-framework/aot-runtime.js';
import type { AotGeneralRepeat } from '@microsoft/webui-framework/aot-runtime.js';
import {
  registerComponentStyles,
  type ComponentStyles,
} from '../../../src/element/styles.js';
import { observable, WebUIElement } from '@microsoft/webui-framework';

startRuntime({ styles: linkStyles, renderCompletion });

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

const noopPatch = (): void => {};

function makeCardSpec(html: string): AotComponentSpec {
  const box = { h: html };
  return {
    r: {
      h: box,
      m(h: AotHost, s: AotScope | undefined, pr: AotView | undefined, ct: (ParentNode & Node) | null) {
        const frag = _clf(box, h.ownerDocument, ct, 1);
        const view = _vw(frag, s, pr, 0, 0, 0, noopPatch);
        view.n = _cn(frag);
        return view;
      },
      y(_h: AotHost, rt: Node) {
        return _vw(rt as ParentNode & Node, void 0, void 0, 0, 0, 0, noopPatch);
      },
      p: noopPatch,
    },
    sd: 1,
  };
}

function makeItemBlock(tag: string): AotBlockSpec {
  const box = { h: `<${tag} tabindex="0"></${tag}>` };
  const patch = (h: AotHost, v: AotView, s: AotScope | undefined, k: string | undefined, rk: boolean): void => {
    if (k === void 0 || k === 'item') {
      if (!rk || _hs(h, s, ['item', 'id'])) {
        const item = _rs(h, s, 'item') as { id?: unknown } | undefined;
        _sa(v.t[0] as Element, 'data-id', _s(item?.id));
      }
    }
  };
  return {
    h: box,
    m(h: AotHost, s: AotScope | undefined, pr: AotView | undefined, ct: (ParentNode & Node) | null) {
      const frag = _clf(box, h.ownerDocument, ct, 1);
      const view = _vw(frag, s, pr, 1, 0, 0, patch);
      view.t[0] = frag.firstElementChild ?? undefined;
      view.n = _cn(frag);
      patch(h, view, s, void 0, false);
      return view;
    },
    y(_h: AotHost, rt: Node) {
      return _vw(rt as ParentNode & Node, void 0, void 0, 1, 0, 0, patch);
    },
    p: patch,
  };
}

const coldBlock = makeItemBlock('test-cold-link-card');
const importBlock = makeItemBlock('test-import-link-card');
const sharedBlock = makeItemBlock('test-shared-link-card');
const menuBox = { h: '<div class="cold"></div><div class="import"></div><div class="shared"></div>' };
const keyId = (item: unknown): unknown => (item as { id?: unknown } | null)?.id;
const patchMenu = (h: AotHost, v: AotView, s: AotScope | undefined, k: string | undefined, rk: boolean): void => {
  if ((k === void 0 || k === 'coldItems') && (!rk || _hs(h, s, 'coldItems'))) {
    _forG(h, v.rp[0] as AotGeneralRepeat, _rs(h, s, 'coldItems'));
  }
  if ((k === void 0 || k === 'importItems') && (!rk || _hs(h, s, 'importItems'))) {
    _forG(h, v.rp[1] as AotGeneralRepeat, _rs(h, s, 'importItems'));
  }
  if ((k === void 0 || k === 'sharedItems') && (!rk || _hs(h, s, 'sharedItems'))) {
    _forG(h, v.rp[2] as AotGeneralRepeat, _rs(h, s, 'sharedItems'));
  }
};

_reg({
  'test-shared-link-card': makeCardSpec('<p class="label">Shared</p>'),
  'test-cold-link-card': makeCardSpec('<p class="label">Cold</p>'),
  'test-import-link-card': makeCardSpec('<p class="label">Import</p>'),
  'test-styled-link-card': makeCardSpec('<style>.label { font-weight: 700; }</style><p class="label">Styled</p>'),
  'test-link-menu': {
    r: {
      h: menuBox,
      m(h: AotHost, s: AotScope | undefined, pr: AotView | undefined, ct: (ParentNode & Node) | null) {
        const doc = h.ownerDocument;
        const frag = _clf(menuBox, doc, ct, 1);
        const view = _vw(frag, s, pr, 0, 0, 3, patchMenu);
        const cold = frag.firstElementChild as Element;
        const imp = cold.nextElementSibling as Element;
        const shared = imp.nextElementSibling as Element;
        const a0 = doc.createComment('');
        const a1 = doc.createComment('');
        const a2 = doc.createComment('');
        cold.appendChild(a0);
        imp.appendChild(a1);
        shared.appendChild(a2);
        view.rp[0] = _rg(coldBlock, 'item', keyId, cold, a0, s, view, 'coldItems');
        view.rp[1] = _rg(importBlock, 'item', keyId, imp, a1, s, view, 'importItems');
        view.rp[2] = _rg(sharedBlock, 'item', keyId, shared, a2, s, view, 'sharedItems');
        view.n = _cn(frag);
        patchMenu(h, view, s, void 0, false);
        return view;
      },
      y(_h: AotHost, rt: Node) {
        return _vw(rt as ParentNode & Node, void 0, void 0, 0, 0, 0, patchMenu);
      },
      p: patchMenu,
    },
    sd: 1,
    dk: ['coldItems', 'importItems', 'sharedItems'],
    bs: [menuBox, coldBlock.h, importBlock.h, sharedBlock.h],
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
