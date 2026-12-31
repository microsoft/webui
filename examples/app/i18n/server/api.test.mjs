// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import assert from 'node:assert/strict';
import test from 'node:test';
import { createStateServer } from './api.mjs';

function startTestServer(serverPacks, release = '0123456789abcdef') {
  const server = createStateServer({ serverPacks, release });
  return new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const address = server.address();
      if (!address || typeof address === 'string') {
        reject(new Error('Expected TCP port.'));
        return;
      }
      resolve({
        baseUrl: `http://127.0.0.1:${address.port}`,
        close: () => new Promise(done => server.close(() => done())),
      });
    });
  });
}

test('serves locale-selected SSR state with reserved $webui.i18n server pack and no client dictionary', async () => {
  const fakePacks = {
    en: { id: 'build-test', locale: 'en', messages: ['Release Queue'] },
    es: { id: 'build-test', locale: 'es', messages: ['Cola de lanzamientos'] },
  };
  const { baseUrl, close } = await startTestServer(fakePacks, 'abcdef0123456789');
  try {
    const health = await fetch(`${baseUrl}/health`);
    assert.equal(health.status, 200);
    assert.deepEqual(await health.json(), { ready: true });

    const enRes = await fetch(`${baseUrl}/`);
    assert.equal(enRes.status, 200);
    const enBody = await enRes.json();
    assert.equal(enBody.state.language, 'en');
    assert.equal(enBody.state.i18nRelease, 'abcdef0123456789');
    assert.deepEqual(enBody.state.$webui, { i18n: fakePacks.en });
    assert.equal('strings' in enBody.state, false);
    assert.equal('messages' in enBody.state, false);

    const esRes = await fetch(`${baseUrl}/?lang=es`);
    assert.equal(esRes.status, 200);
    const esBody = await esRes.json();
    assert.equal(esBody.state.language, 'es');
    assert.equal(esBody.state.i18nRelease, 'abcdef0123456789');
    assert.deepEqual(esBody.state.$webui, { i18n: fakePacks.es });

    const fallbackRes = await fetch(`${baseUrl}/?lang=unknown`);
    assert.equal(fallbackRes.status, 200);
    const fallbackBody = await fallbackRes.json();
    assert.equal(fallbackBody.state.language, 'en');

    const methodRes = await fetch(`${baseUrl}/`, { method: 'POST' });
    assert.equal(methodRes.status, 405);
  } finally {
    await close();
  }
});
