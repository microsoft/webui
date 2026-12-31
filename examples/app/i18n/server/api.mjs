// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { createServer } from 'node:http';
import { readFileSync, statSync } from 'node:fs';

const SUPPORTED_LOCALES = new Set(['en', 'es']);
const initialState = JSON.parse(readFileSync(new URL('../data/state.json', import.meta.url), 'utf8'));
const releaseUrl = new URL('../.i18n-server/release.json', import.meta.url);

function loadServerRelease(previous) {
  const mtimeMs = statSync(releaseUrl).mtimeMs;
  if (previous && previous.mtimeMs === mtimeMs) {
    return previous;
  }
  const parsed = JSON.parse(readFileSync(releaseUrl, 'utf8'));
  return { mtimeMs, release: parsed.release, packs: parsed.packs };
}

function normalizeLocale(raw) {
  if (typeof raw !== 'string') return 'en';
  const lowered = raw.trim().toLowerCase();
  return SUPPORTED_LOCALES.has(lowered) ? lowered : 'en';
}

function json(response, status, value) {
  response.writeHead(status, {
    'Content-Type': 'application/json; charset=utf-8',
    'Cache-Control': 'no-store',
  });
  response.end(JSON.stringify(value));
}

/**
 * Serves domain state plus the reserved `$webui.i18n` server pack for SSR.
 * WebUI strips `$webui` before emitting `#webui-data`, so the server pack is
 * never serialized into the browser document.
 */
export function createStateServer({ serverPacks, release = '0000000000000000' } = {}) {
  // The dev launcher starts the API before the first client build.
  let cachedRelease = serverPacks ? { mtimeMs: -1, release, packs: serverPacks } : undefined;
  return createServer((request, response) => {
    const url = new URL(request.url ?? '/', 'http://127.0.0.1');
    if (request.method !== 'GET') {
      response.setHeader('Allow', 'GET');
      json(response, 405, { error: 'This sample API is read-only.' });
      return;
    }
    if (url.pathname === '/health') {
      json(response, 200, { ready: true });
      return;
    }
    if (url.pathname === '/' || url.pathname === '/index.html') {
      const locale = normalizeLocale(url.searchParams.get('lang'));
      if (!serverPacks) {
        try {
          cachedRelease = loadServerRelease(cachedRelease);
        } catch (error) {
          console.error('Cannot load compiled server translations:', error);
          json(response, 503, { error: 'Build the i18n example before requesting a page.' });
          return;
        }
      }
      const serverPack = cachedRelease?.packs?.[locale];
      if (!serverPack) {
        json(response, 500, { error: `Missing compiled server i18n pack for locale "${locale}".` });
        return;
      }
      const state = {
        ...initialState,
        language: locale,
        i18nRelease: cachedRelease.release,
        $webui: { i18n: serverPack },
      };
      json(response, 200, { state });
      return;
    }
    json(response, 404, { error: 'Unknown sample state endpoint.' });
  });
}
