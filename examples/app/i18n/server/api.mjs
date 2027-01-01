// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { createServer } from 'node:http';
import { readFileSync, statSync } from 'node:fs';

const SUPPORTED_LOCALES = new Set(['en', 'es']);
const stateUrl = new URL('../data/state.json', import.meta.url);
const releaseUrl = new URL('../.i18n-server/release.json', import.meta.url);

function loadServerRelease(previous) {
  const { mtimeNs, ino } = statSync(releaseUrl, { bigint: true });
  if (previous && previous.mtimeNs === mtimeNs && previous.ino === ino) {
    return previous;
  }
  const { release, packIds } = JSON.parse(readFileSync(releaseUrl, 'utf8'));
  const initialState = JSON.parse(readFileSync(stateUrl, 'utf8'));
  return { mtimeNs, ino, release, packIds, initialState };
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

// The product owns language selection. Only a content digest crosses to the
// CLI, which already has the prepared server packs for this build.
export function createStateServer({ loadRelease = loadServerRelease } = {}) {
  // The dev launcher starts the API before the first client build.
  let cachedRelease;
  return createServer((request, response) => {
    let url;
    try {
      url = new URL(request.url ?? '/', 'http://127.0.0.1');
    } catch (error) {
      if (error.code !== 'ERR_INVALID_URL') throw error;
      json(response, 400, { error: 'Invalid request URL.' });
      return;
    }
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
      try {
        cachedRelease = loadRelease(cachedRelease);
      } catch (error) {
        console.error('Cannot load the i18n release:', error);
        json(response, 503, { error: 'Build the i18n example before requesting a page.' });
        return;
      }
      const packId = cachedRelease?.packIds?.[locale];
      if (typeof cachedRelease?.release !== 'string' || !/^[0-9a-f]{16}$/.test(cachedRelease.release)
        || typeof packId !== 'string' || !/^sha256:[0-9a-f]{64}$/.test(packId)) {
        json(response, 500, { error: `Missing or invalid release metadata for locale "${locale}".` });
        return;
      }
      const state = {
        ...cachedRelease.initialState,
        language: locale,
        i18nRelease: cachedRelease.release,
      };
      response.setHeader('X-WebUI-Locale-Pack', packId);
      json(response, 200, { state });
      return;
    }
    json(response, 404, { error: 'Unknown sample state endpoint.' });
  });
}
