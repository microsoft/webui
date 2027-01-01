// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import assert from 'node:assert/strict';
import test from 'node:test';
import { createStateServer } from './api.mjs';

function startTestServer(loadRelease) {
  const server = createStateServer({ loadRelease });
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

test('selects a prepared pack outside SSR state and sends no translations', async () => {
  const metadata = {
    release: 'abcdef0123456789',
    packIds: { en: `sha256:${'a'.repeat(64)}`, es: `sha256:${'b'.repeat(64)}` },
    initialState: { ownerName: 'Ada' },
  };
  const { baseUrl, close } = await startTestServer(() => metadata);
  try {
    const health = await fetch(`${baseUrl}/health`);
    assert.equal(health.status, 200);
    assert.deepEqual(await health.json(), { ready: true });

    const enRes = await fetch(`${baseUrl}/`);
    assert.equal(enRes.status, 200);
    assert.equal(enRes.headers.get('X-WebUI-Locale-Pack'), metadata.packIds.en);
    const enBody = await enRes.json();
    assert.equal(enBody.state.ownerName, 'Ada');
    assert.equal(enBody.state.language, 'en');
    assert.equal(enBody.state.i18nRelease, 'abcdef0123456789');
    assert.equal('$webui' in enBody.state, false);
    assert.equal('strings' in enBody.state, false);
    assert.equal('messages' in enBody.state, false);
    assert.equal(JSON.stringify(enBody).includes('sha256:'), false);

    const esRes = await fetch(`${baseUrl}/?lang=es`);
    assert.equal(esRes.status, 200);
    assert.equal(esRes.headers.get('X-WebUI-Locale-Pack'), metadata.packIds.es);
    const esBody = await esRes.json();
    assert.equal(esBody.state.language, 'es');
    assert.equal(esBody.state.i18nRelease, 'abcdef0123456789');
    assert.deepEqual(esBody, { state: { ...enBody.state, language: 'es' } });

    const fallbackRes = await fetch(`${baseUrl}/?lang=unknown`);
    assert.equal(fallbackRes.status, 200);
    assert.equal(fallbackRes.headers.get('X-WebUI-Locale-Pack'), metadata.packIds.en);
    const fallbackBody = await fallbackRes.json();
    assert.equal(fallbackBody.state.language, 'en');

    const methodRes = await fetch(`${baseUrl}/`, { method: 'POST' });
    assert.equal(methodRes.status, 405);
  } finally {
    await close();
  }
});

test('a malformed request URL does not interrupt later localized renders', async () => {
  const packId = `sha256:${'a'.repeat(64)}`;
  const { baseUrl, close } = await startTestServer(() => ({
    release: 'abcdef0123456789', packIds: { es: packId },
  }));
  try {
    const invalid = await fetch(`${baseUrl}//`, { signal: AbortSignal.timeout(5000) });
    assert.equal(invalid.status, 400);
    assert.equal(invalid.headers.has('X-WebUI-Locale-Pack'), false);
    assert.equal(typeof (await invalid.json()).error, 'string');

    const next = await fetch(`${baseUrl}/?lang=es`);
    assert.equal(next.status, 200);
    assert.equal(next.headers.get('X-WebUI-Locale-Pack'), packId);
    assert.equal((await next.json()).state.language, 'es');
  } finally {
    await close();
  }
});

test('changes wording release and pack selector together, rejecting missing or malformed metadata', async () => {
  let metadata = { release: '0123456789abcdef', packIds: { es: `sha256:${'1'.repeat(64)}` } };
  const { baseUrl, close } = await startTestServer(() => metadata);
  try {
    const request = () => fetch(`${baseUrl}/index.html?lang=ES`);
    for (const release of ['0123456789abcdef', 'fedcba9876543210']) {
      metadata = { release, packIds: { es: `sha256:${release.repeat(4)}` } };
      const response = await request();
      assert.equal(response.status, 200);
      assert.equal(response.headers.get('X-WebUI-Locale-Pack'), metadata.packIds.es);
      assert.equal((await response.json()).state.i18nRelease, release);
    }
    for (const invalid of [
      { ...metadata, packIds: {} },
      { ...metadata, packIds: { es: '../server.json' } },
      { ...metadata, release: 'latest' },
    ]) {
      metadata = invalid;
      const response = await request();
      assert.equal(response.status, 500);
      assert.equal(response.headers.has('X-WebUI-Locale-Pack'), false);
      assert.equal('state' in await response.json(), false);
    }
  } finally {
    await close();
  }
});
