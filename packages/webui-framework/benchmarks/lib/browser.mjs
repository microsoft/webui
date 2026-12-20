// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { readFile } from "node:fs/promises";
import { createServer } from "node:http";
import { extname, resolve, sep } from "node:path";

const MIME_TYPES = Object.freeze({
  ".css": "text/css; charset=utf-8",
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
});

export const CHROMIUM_BENCH_ARGS = Object.freeze([
  "--js-flags=--expose-gc",
  "--disable-backgrounding-occluded-windows",
  "--disable-background-timer-throttling",
  "--disable-renderer-backgrounding",
  "--disable-features=CalculateNativeWinOcclusion",
  "--enable-precise-memory-info",
]);

export const DEFAULT_VIEWPORT = Object.freeze({ width: 1_440, height: 900 });

// COOP + COEP enable crossOriginIsolated so Chromium exposes high-resolution
// performance.now() (~5us) and performance.measureUserAgentSpecificMemory().
export const SECURITY_HEADERS = Object.freeze({
  "Cache-Control": "no-store",
  "Cross-Origin-Embedder-Policy": "require-corp",
  "Cross-Origin-Opener-Policy": "same-origin",
  "Cross-Origin-Resource-Policy": "same-origin",
});

const BYTES_PER_MB = 1024 * 1024;

// Deterministic Fisher-Yates shuffle per round to eliminate order bias.
export function roundOrder(items, roundIndex) {
  const list = items.slice();
  let state = (0x9e3779b9 ^ ((roundIndex + 1) * 2654435761)) >>> 0;
  for (let i = list.length - 1; i > 0; i -= 1) {
    state = (state + 0x6d2b79f5) | 0;
    let t = Math.imul(state ^ (state >>> 15), 1 | state);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    const j = ((t ^ (t >>> 14)) >>> 0) % (i + 1);
    const tmp = list[i];
    list[i] = list[j];
    list[j] = tmp;
  }
  return list;
}

export async function startStaticServer(distRoot) {
  const root = resolve(distRoot);

  const server = createServer(async (req, res) => {
    try {
      const requestUrl = new URL(req.url ?? "/", "http://127.0.0.1");
      let pathname;
      try {
        pathname = decodeURIComponent(requestUrl.pathname);
      } catch {
        res.writeHead(400, SECURITY_HEADERS);
        res.end("Bad Request");
        return;
      }
      if (pathname.endsWith("/")) {
        pathname += "index.html";
      }
      const relativePath = pathname.replace(/^\/+/u, "");
      const targetPath = resolve(root, relativePath);
      if (!targetPath.startsWith(root + sep) && targetPath !== root) {
        res.writeHead(403, SECURITY_HEADERS);
        res.end("Forbidden");
        return;
      }
      const body = await readFile(targetPath);
      const mime = MIME_TYPES[extname(targetPath)] ?? "application/octet-stream";
      res.writeHead(200, {
        ...SECURITY_HEADERS,
        "Content-Type": mime,
      });
      res.end(body);
    } catch (error) {
      if (error && typeof error === "object" && error.code === "ENOENT") {
        res.writeHead(404, SECURITY_HEADERS);
        res.end("Not Found");
        return;
      }
      res.writeHead(500, SECURITY_HEADERS);
      res.end(error instanceof Error ? error.message : String(error));
    }
  });

  await new Promise((resolveListen, rejectListen) => {
    server.once("error", rejectListen);
    server.listen(0, "127.0.0.1", resolveListen);
  });

  const address = server.address();
  const url = `http://127.0.0.1:${address.port}`;

  return Object.freeze({
    url,
    async stop() {
      await new Promise((resolveClose) => {
        server.close(resolveClose);
        if (typeof server.closeAllConnections === "function") {
          server.closeAllConnections();
        }
      });
    },
  });
}

export async function collectForcedGcHeapMB(cdpSession, passes = 3) {
  await cdpSession.send("HeapProfiler.enable");
  for (let i = 0; i < passes; i += 1) {
    await cdpSession.send("HeapProfiler.collectGarbage");
  }
  try {
    const usage = await cdpSession.send("Runtime.getHeapUsage");
    return usage.usedSize / BYTES_PER_MB;
  } catch {
    const perf = await cdpSession.send("Performance.getMetrics");
    const entry = perf.metrics.find((m) => m.name === "JSHeapUsedSize");
    if (!entry || !Number.isFinite(entry.value)) {
      throw new Error("CDP did not report JSHeapUsedSize");
    }
    return entry.value / BYTES_PER_MB;
  }
}

/**
 * Run `fn({ browserVersion, context, page, cdpSession, pageErrors })` in an
 * isolated BrowserContext. When `sharedBrowser` is null, launches and closes
 * a fresh Chromium process for maximum process-level isolation.
 */
export async function withIsolatedBenchPage(
  {
    chromium,
    sharedBrowser = null,
    headless = true,
    viewport = DEFAULT_VIEWPORT,
    args = CHROMIUM_BENCH_ARGS,
  },
  fn,
) {
  const ownsBrowser = sharedBrowser === null;
  const browser = sharedBrowser ?? await chromium.launch({ args, headless });
  const browserVersion = browser.version();
  try {
    const context = await browser.newContext({ viewport });
    try {
      const page = await context.newPage();
      const pageErrors = [];
      page.on("pageerror", (error) => {
        pageErrors.push(error instanceof Error ? error.message : String(error));
      });
      page.on("console", (msg) => {
        if (msg.type() === "error") {
          pageErrors.push(`console.error: ${msg.text()}`);
        }
      });
      const cdpSession = await context.newCDPSession(page);
      return await fn({
        browserVersion,
        cdpSession,
        context,
        page,
        pageErrors,
      });
    } finally {
      await context.close();
    }
  } finally {
    if (ownsBrowser) {
      await browser.close();
    }
  }
}
