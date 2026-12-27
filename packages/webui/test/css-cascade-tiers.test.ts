// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { test } from 'node:test';
import { build, prepareBuild } from '@microsoft/webui/build.js';

function createLayeredRoutedApp(): string {
  const dir = mkdtempSync(join(tmpdir(), 'webui-css-cascade-tiers-'));
  writeFileSync(
    join(dir, 'index.html'),
    [
      '<!DOCTYPE html><html><head></head><body>',
      '<app-shell></app-shell>',
      '<route path="/" component="home-view"></route>',
      '<route path="/settings" component="settings-view"></route>',
      '</body></html>',
    ].join(''),
  );
  writeFileSync(join(dir, 'app-shell.html'), '<ui-button></ui-button><ui-icon></ui-icon>');
  writeFileSync(join(dir, 'app-shell.css'), '.btn { color: black; }');
  writeFileSync(join(dir, 'ui-button.html'), '<button class="btn">ok</button>');
  writeFileSync(
    join(dir, 'ui-button.css'),
    [
      '@layer reset, atoms;',
      '@layer atoms { .btn.primary { background: blue; } .btn { background: gray; } }',
      '@layer reset { * { box-sizing: border-box; } }',
    ].join('\n'),
  );
  writeFileSync(join(dir, 'ui-icon.html'), '<span class="icon"></span>');
  writeFileSync(join(dir, 'ui-icon.css'), '@layer atoms { .icon::before { content: "*"; } }');
  writeFileSync(
    join(dir, 'home-view.html'),
    '<ui-button></ui-button><home-list></home-list><home-card></home-card>',
  );
  writeFileSync(join(dir, 'home-view.css'), '.home { display: grid; }');
  writeFileSync(join(dir, 'home-list.html'), '<ul></ul>');
  writeFileSync(join(dir, 'home-list.css'), '.list { margin: 0; }');
  writeFileSync(join(dir, 'home-card.html'), '<ui-icon></ui-icon><article></article>');
  writeFileSync(join(dir, 'home-card.css'), '.card { padding: 8px; }');
  writeFileSync(join(dir, 'settings-view.html'), '<ui-button></ui-button><settings-form></settings-form>');
  writeFileSync(join(dir, 'settings-view.css'), '.settings { padding: 12px; }');
  writeFileSync(join(dir, 'settings-form.html'), '<form></form>');
  writeFileSync(join(dir, 'settings-form.css'), '.form { gap: 8px; }');
  return dir;
}

test('cssOrder post-order + lowerCascadeLayers + cssBundle tiers + default pruning + cssManifest', () => {
  const dir = createLayeredRoutedApp();
  try {
    const prepared = prepareBuild({
      appDir: dir,
      plugin: 'webui',
      dom: 'light',
      css: 'link',
      minify: true,
      cssFileNameTemplate: '[name].[hash].webui.[ext]',
      cssOrder: 'post-order',
      lowerCascadeLayers: ['reset', 'atoms'],
      cssBundle: {
        tiers: [
          { name: 'shell', roots: ['index.html'] },
          { name: 'home-frame0', roots: ['home-view'] },
        ],
      },
    });

    assert.ok(prepared.cssManifest.chunks['_tier-shell']);
    assert.ok(prepared.cssManifest.chunks['_tier-home-frame0']);

    const built = prepared.finish();
    const cssByName = new Map<string, string>();
    for (let i = 0; i + 1 < built.cssFiles.length; i += 2) {
      cssByName.set(built.cssFiles[i], built.cssFiles[i + 1]);
    }

    const shellChunk = built.cssManifest.chunks['_tier-shell'];
    assert.equal(shellChunk.tier, 'shell');
    assert.deepEqual(shellChunk.members, ['ui-button', 'ui-icon', 'app-shell']);
    assert.ok(cssByName.has(shellChunk.href));

    const homeChunk = built.cssManifest.chunks['_tier-home-frame0'];
    assert.equal(homeChunk.tier, 'home-frame0');
    assert.deepEqual(homeChunk.members, ['home-list', 'home-card', 'home-view']);
    assert.ok(cssByName.has(homeChunk.href));

    // Superseded standalone files absorbed into tiers are pruned by default.
    for (const prefix of ['ui-button.', 'ui-icon.', 'app-shell.', 'home-list.', 'home-card.', 'home-view.']) {
      assert.equal(
        [...cssByName.keys()].some((name) => name.startsWith(prefix)),
        false,
        `expected absorbed standalone ${prefix}* to be pruned`,
      );
    }

    // Zero @layer rules remain in emitted CSS; rules are sorted by layer and specificity.
    const shellCss = cssByName.get(shellChunk.href)!;
    assert.equal(shellCss.includes('@layer'), false, shellCss);
    const resetIdx = shellCss.indexOf(':where(*)');
    const btnIdx = shellCss.indexOf(':where(.btn)');
    const primaryIdx = shellCss.indexOf(':where(.btn.primary)');
    assert.ok(resetIdx >= 0 && btnIdx > resetIdx && primaryIdx > btnIdx, shellCss);
    assert.ok(shellCss.includes(':where(.icon):before') || shellCss.includes(':where(.icon)::before'), shellCss);

    // Manifest accurately resolves logical names and route closures.
    assert.equal(built.cssManifest.logicalToHashed['ui-button'], shellChunk.href);
    assert.equal(built.cssManifest.logicalToHashed['home-card'], homeChunk.href);
    assert.deepEqual(built.cssManifest.routeClosures['index.html'], [shellChunk.href]);
    assert.deepEqual(built.cssManifest.routeClosures['home-view'], [shellChunk.href, homeChunk.href]);

    // Opting out of standalone pruning retains individual component CSS files.
    const kept = build({
      appDir: dir,
      plugin: 'webui',
      dom: 'light',
      css: 'link',
      cssFileNameTemplate: '[name].[hash].webui.[ext]',
      cssBundle: {
        tiers: [{ name: 'shell', roots: ['index.html'] }],
        pruneStandalone: false,
      },
    });
    const keptNames: string[] = [];
    for (let i = 0; i + 1 < kept.cssFiles.length; i += 2) {
      keptNames.push(kept.cssFiles[i]);
    }
    assert.ok(keptNames.some((n) => n.startsWith('ui-button.')), keptNames.join(', '));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
