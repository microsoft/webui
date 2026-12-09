// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { describe, test } from 'node:test';
import assert from 'node:assert/strict';

import { getTemplate } from './template.js';
import { resolveInlineStyleSources } from './template-registry.js';

// `loadWebUIDataBlock` latches after its first run, and that latch is module
// state. This lives in its own file so the latch starts clean; `node --test`
// gives every test file its own process.
describe('SSR data block loading', () => {
  test('publishes parsed data even when componentStyles are rejected', () => {
    const previousWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
    const previousDocument = Object.getOwnPropertyDescriptor(globalThis, 'document');
    let parses = 0;
    let removed = 0;

    try {
      Object.defineProperty(globalThis, 'window', {
        value: {},
        configurable: true,
        writable: true,
      });
      Object.defineProperty(globalThis, 'document', {
        value: {
          getElementById(id: string) {
            if (id !== 'webui-data') return null;
            return {
              get textContent(): string {
                parses++;
                // `componentStyles` is version 2, which registration rejects.
                return '{"state":{"title":"Hello"},"componentStyles":{"version":2},"templates":{"greeting":{"v":7,"h":"<p></p>"}}}';
              },
              remove() { removed++; },
            };
          },
        },
        configurable: true,
        writable: true,
      });

      assert.throws(() => getTemplate('greeting'), /componentStyles must use version 1/);

      assert.deepEqual(
        window.__webui!.state,
        { title: 'Hello' },
        'state that parsed correctly must survive a style registration failure',
      );
      assert.ok(
        window.__webui!.templates!.greeting,
        'templates that parsed correctly must survive a style registration failure',
      );

      assert.equal(getTemplate('greeting')?.h, '<p></p>');
      assert.equal(parses, 1, 'a failed style registration must not re-parse the data block');
      assert.equal(removed, 1);
    } finally {
      if (previousWindow) {
        Object.defineProperty(globalThis, 'window', previousWindow);
      } else {
        Reflect.deleteProperty(globalThis, 'window');
      }
      if (previousDocument) {
        Object.defineProperty(globalThis, 'document', previousDocument);
      } else {
        Reflect.deleteProperty(globalThis, 'document');
      }
    }
  });

  test('resolves buffered css:null entries from head, shadow roots, and slotted descendants', () => {
    interface FakeNode {
      nodeType: number;
      nodeName: string;
      parentNode: FakeNode | null;
      firstChild: FakeNode | null;
      nextSibling: FakeNode | null;
      shadowRoot?: FakeNode;
      host?: FakeNode;
      textContent?: string;
      attrs?: Map<string, string>;
      hasAttribute?(name: string): boolean;
      getAttribute?(name: string): string | null;
      removeAttribute?(name: string): void;
    }

    const makeStyle = (resource: string, css: string): FakeNode => {
      const attrs = new Map([
        ['data-webui-resource', resource],
        ['data-ws-style', ''],
      ]);
      return {
        nodeType: 1,
        nodeName: 'STYLE',
        parentNode: null,
        firstChild: null,
        nextSibling: null,
        textContent: css,
        attrs,
        hasAttribute: name => attrs.has(name),
        getAttribute: name => attrs.get(name) ?? null,
        removeAttribute: name => { attrs.delete(name); },
      };
    };

    const headStyle = makeStyle('light-card', '.light{color:red}');
    const shadowStyle = makeStyle('shadow-card', ':host{display:block}');
    const slottedStyle = makeStyle('slotted-card', ':host{color:blue}');

    const head: FakeNode = {
      nodeType: 1,
      nodeName: 'HEAD',
      parentNode: null,
      firstChild: headStyle,
      nextSibling: null,
    };
    headStyle.parentNode = head;

    const body: FakeNode = {
      nodeType: 1,
      nodeName: 'BODY',
      parentNode: null,
      firstChild: null,
      nextSibling: null,
    };
    const host: FakeNode = {
      nodeType: 1,
      nodeName: 'SHADOW-CARD',
      parentNode: body,
      firstChild: null,
      nextSibling: null,
    };
    body.firstChild = host;

    const shadowRoot: FakeNode = {
      nodeType: 11,
      nodeName: '#document-fragment',
      parentNode: null,
      firstChild: shadowStyle,
      nextSibling: null,
      host,
    };
    shadowStyle.parentNode = shadowRoot;
    host.shadowRoot = shadowRoot;

    const slottedHost: FakeNode = {
      nodeType: 1,
      nodeName: 'SLOTTED-CARD',
      parentNode: host,
      firstChild: null,
      nextSibling: null,
    };
    host.firstChild = slottedHost;

    const slottedShadowRoot: FakeNode = {
      nodeType: 11,
      nodeName: '#document-fragment',
      parentNode: null,
      firstChild: slottedStyle,
      nextSibling: null,
      host: slottedHost,
    };
    slottedStyle.parentNode = slottedShadowRoot;
    slottedHost.shadowRoot = slottedShadowRoot;

    const previousDocument = Object.getOwnPropertyDescriptor(globalThis, 'document');
    try {
      Object.defineProperty(globalThis, 'document', {
        value: { head, body },
        configurable: true,
        writable: true,
      });

      const resources: Record<string, { kind: 'style'; css: string | null }> = {
        'light-card': { kind: 'style', css: null },
        'shadow-card': { kind: 'style', css: null },
        'slotted-card': { kind: 'style', css: null },
        'hidden-card': { kind: 'style', css: ':host{color:green}' },
      };

      resolveInlineStyleSources(resources);

      assert.equal(resources['light-card'].css, '.light{color:red}');
      assert.equal(resources['shadow-card'].css, ':host{display:block}');
      assert.equal(resources['slotted-card'].css, ':host{color:blue}');
      assert.equal(resources['hidden-card'].css, ':host{color:green}');
      assert.equal(headStyle.hasAttribute!('data-ws-style'), false);
      assert.equal(shadowStyle.hasAttribute!('data-ws-style'), false);
      assert.equal(slottedStyle.hasAttribute!('data-ws-style'), false);

      assert.throws(
        () => resolveInlineStyleSources({ missing: { kind: 'style', css: null } }),
        /Missing inline component stylesheet: missing/,
      );
    } finally {
      if (previousDocument) {
        Object.defineProperty(globalThis, 'document', previousDocument);
      } else {
        Reflect.deleteProperty(globalThis, 'document');
      }
    }
  });
});
