// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

const PACK_CACHE = 'webui-i18n-packs-v1';
const ASSET_CACHE = 'webui-i18n-assets-v1';
const ROUTE_CACHE = 'webui-i18n-routes-v1';

function withCacheHeader(response, status) {
  const headers = new Headers(response.headers);
  headers.set('X-SW-Cache', status);
  return new Response(response.body, {
    status: response.status,
    statusText: response.statusText,
    headers,
  });
}

async function cacheFirst(cacheName, request) {
  const cache = await caches.open(cacheName);
  const cached = await cache.match(request);
  if (cached) {
    return withCacheHeader(cached, 'hit');
  }
  const response = await fetch(request);
  if (response.ok) {
    await cache.put(request, response.clone());
  }
  return withCacheHeader(response, 'miss');
}

async function networkFirstRoute(request, url) {
  const isJson = (request.headers.get('accept') ?? '').includes('application/json');
  const cacheKey = new Request(
    `${url.origin}${url.pathname}?__sw_kind=${isJson ? 'json' : 'html'}`,
    { method: 'GET' },
  );
  const cache = await caches.open(ROUTE_CACHE);
  try {
    const response = await fetch(request);
    if (response.ok) {
      await cache.put(cacheKey, response.clone());
    }
    return withCacheHeader(response, 'miss');
  } catch {
    const cached = await cache.match(cacheKey);
    if (cached) {
      return withCacheHeader(cached, 'hit');
    }
    return new Response('Offline and not cached', { status: 503 });
  }
}

self.addEventListener('install', event => {
  event.waitUntil(self.skipWaiting());
});

self.addEventListener('activate', event => {
  event.waitUntil(self.clients.claim());
});

self.addEventListener('fetch', event => {
  const { request } = event;
  if (request.method !== 'GET') return;

  const url = new URL(request.url);
  if (url.origin !== self.location.origin || url.pathname === '/sw.js') return;

  if (url.pathname.startsWith('/i18n/') && url.pathname.endsWith('.json')) {
    event.respondWith(cacheFirst(PACK_CACHE, request));
    return;
  }

  if (url.pathname.endsWith('.js') || url.pathname.endsWith('.css') || url.pathname.endsWith('.map')) {
    event.respondWith(cacheFirst(ASSET_CACHE, request));
    return;
  }

  event.respondWith(networkFirstRoute(request, url));
});
