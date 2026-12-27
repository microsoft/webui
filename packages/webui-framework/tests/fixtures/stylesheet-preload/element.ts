// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { _clf, _cn, _reg, _vw } from '@microsoft/webui-framework/aot-runtime.js';
import { WebUIElement } from '@microsoft/webui-framework';
import {
  preloadComponentAssetStyles,
} from '../../../src/element/link-styles.js';

startRuntime({ styles: linkStyles });

const TAG_NAME = 'test-preloaded-stylesheet';
const STYLESHEET_HREF = '/stylesheet-preload/early.css';
const ATTRIBUTE_TAG_NAME = 'test-attribute-stylesheet';
const ATTRIBUTE_STYLESHEET_HREF = '/stylesheet-preload/attributes.css';

function makeLinkSpec(html: string) {
  const box = { h: html };
  const patch = (): void => {};
  return {
    r: {
      h: box,
      m(h: { ownerDocument: Document }, s: undefined, pr: undefined, ct: (ParentNode & Node) | null) {
        const frag = _clf(box, h.ownerDocument, ct, 1);
        const view = _vw(frag, s, pr, 0, 0, 0, patch);
        view.n = _cn(frag);
        return view;
      },
      y(_h: unknown, rt: Node) {
        return _vw(rt as ParentNode & Node, void 0, void 0, 0, 0, 0, patch);
      },
      p: patch,
    },
    sd: 1 as const,
    hl: 1 as const,
  };
}

preloadComponentAssetStyles([
  STYLESHEET_HREF,
  new URL(STYLESHEET_HREF, document.baseURI).href,
]);
preloadComponentAssetStyles([STYLESHEET_HREF]);

class TestPreloadedStylesheet extends WebUIElement {}
class TestAttributeStylesheet extends WebUIElement {}

declare global {
  interface Window {
    __preloadAttributeStylesheetFixture?: () => void;
    __preloadUnsupportedStylesheetFixture?: () => void;
    __registerAttributeStylesheetFixture?: () => void;
    __registerPreloadedStylesheetFixture?: () => void;
  }
}

window.__registerPreloadedStylesheetFixture = (): void => {
  _reg({
    [TAG_NAME]: makeLinkSpec(
      `<link rel="stylesheet" href="${STYLESHEET_HREF}">` +
      '<p class="early-label">Preloaded stylesheet</p>',
    ),
  });
  TestPreloadedStylesheet.define('test-preloaded-stylesheet');
  document.body.appendChild(document.createElement(TAG_NAME));
};

window.__preloadAttributeStylesheetFixture = (): void => {
  preloadComponentAssetStyles([ATTRIBUTE_STYLESHEET_HREF]);
};

window.__preloadUnsupportedStylesheetFixture = (): void => {
  preloadComponentAssetStyles(['/stylesheet-preload/unsupported.css']);
};

window.__registerAttributeStylesheetFixture = (): void => {
  _reg({
    [ATTRIBUTE_TAG_NAME]: makeLinkSpec(
      `<link rel="stylesheet" href="${ATTRIBUTE_STYLESHEET_HREF}" ` +
      'crossorigin="anonymous" referrerpolicy="no-referrer">' +
      '<p class="attribute-label">Attribute stylesheet</p>',
    ),
  });
  TestAttributeStylesheet.define('test-attribute-stylesheet');
  document.body.appendChild(document.createElement(ATTRIBUTE_TAG_NAME));
};
