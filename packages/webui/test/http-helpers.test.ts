// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { describe, test } from "node:test";
import { strict as assert } from "node:assert";
import { createServer, get } from "node:http";
import type { IncomingMessage, ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";
import { once } from "node:events";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { brotliCompressSync, gunzipSync, gzipSync } from "node:zlib";
import { build } from "@microsoft/webui/build.js";
import {
  IMMUTABLE_CACHE_CONTROL,
  PARTIAL_JSON_CONTENT_TYPE,
  PARTIAL_NDJSON_CONTENT_TYPE,
  Protocol,
  acceptsPartial,
  createCompressionFilter,
  createImmutableCacheHeaders,
  isCompressibleContentType,
  isImmutableAssetPath,
  partialContentType,
  setImmutableCacheHeaders,
} from "@microsoft/webui";

function ensureWorkspaceAddon(): void {
  const addonName = process.platform === "win32"
    ? "webui_node.dll"
    : process.platform === "darwin"
      ? "libwebui_node.dylib"
      : "libwebui_node.so";
  const workspaceAddon = join(process.cwd(), "..", "..", "target", "debug", addonName);
  if (!process.env.WEBUI_ADDON_PATH && existsSync(workspaceAddon)) {
    process.env.WEBUI_ADDON_PATH = workspaceAddon;
  }
}

/**
 * Simulates Express `compression.filter` backed by `mime-db`: `application/json`
 * and `text/*` are compressible, whereas `application/x-ndjson` is NOT in
 * `mime-db`'s default compressible list.
 */
function simulatedMimeDbFilter(
  req: { headers?: Readonly<Record<string, string | string[] | undefined>> },
  res: { getHeader(name: string): number | string | string[] | undefined },
): boolean {
  if (req.headers?.["x-no-compression"]) return false;
  const raw = res.getHeader("content-type");
  const header = Array.isArray(raw) ? raw.join(", ") : typeof raw === "string" ? raw : "";
  const media = header.split(";")[0]?.trim().toLowerCase() ?? "";
  return (
    media === "application/json" ||
    media === "application/javascript" ||
    media.startsWith("text/") ||
    media === "image/svg+xml"
  );
}

interface RawHttpResult {
  status: number;
  contentType: string;
  contentEncoding: string;
  vary: string;
  rawWireBytes: Buffer;
  decodedText: string;
}

async function fetchRaw(
  port: number,
  path: string,
  headers: Record<string, string>,
): Promise<RawHttpResult> {
  return new Promise((resolve, reject) => {
    const req = get({ hostname: "127.0.0.1", port, path, headers }, (res) => {
      const chunks: Buffer[] = [];
      res.on("data", (chunk: Buffer) => chunks.push(chunk));
      res.on("end", () => {
        const rawWireBytes = Buffer.concat(chunks);
        const contentEncoding = String(res.headers["content-encoding"] ?? "");
        const decoded = contentEncoding === "gzip"
          ? gunzipSync(rawWireBytes)
          : rawWireBytes;
        resolve({
          status: res.statusCode ?? 0,
          contentType: String(res.headers["content-type"] ?? ""),
          contentEncoding,
          vary: String(res.headers["vary"] ?? ""),
          rawWireBytes,
          decodedText: decoded.toString("utf8"),
        });
      });
      res.on("error", reject);
    });
    req.on("error", reject);
  });
}

describe("partialContentType and acceptsPartial", () => {
  test("buffered partials default to application/json when JSON is acceptable and never violate application/json;q=0", () => {
    const ndjsonAndJson = "application/x-ndjson, application/json";
    assert.equal(partialContentType(ndjsonAndJson), PARTIAL_JSON_CONTENT_TYPE);
    assert.equal(partialContentType(ndjsonAndJson, { streaming: false }), PARTIAL_JSON_CONTENT_TYPE);
    assert.equal(partialContentType("application/json"), PARTIAL_JSON_CONTENT_TYPE);
    assert.equal(acceptsPartial(ndjsonAndJson), true);
    assert.equal(acceptsPartial("application/json"), true);

    // Explicit q=0 or omitted application/json must never return application/json for buffered partials
    assert.equal(partialContentType("application/x-ndjson, application/json;q=0"), null);
    assert.equal(partialContentType("application/x-ndjson, application/json;q=0.000"), null);
    assert.equal(partialContentType("application/x-ndjson"), null);
    assert.equal(acceptsPartial("application/x-ndjson, application/json;q=0"), false);
    assert.equal(acceptsPartial("application/x-ndjson"), false);
    assert.equal(acceptsPartial("application/x-ndjson, application/json;q=0", { streaming: true }), true);
  });

  test("streaming partials return application/x-ndjson when accepted with highest partial weight", () => {
    assert.equal(
      partialContentType("application/x-ndjson, application/json", { streaming: true }),
      PARTIAL_NDJSON_CONTENT_TYPE,
    );
    assert.equal(
      partialContentType("application/x-ndjson, application/json;q=0", { streaming: true }),
      PARTIAL_NDJSON_CONTENT_TYPE,
    );
    assert.equal(
      partialContentType("application/x-ndjson", { streaming: true }),
      PARTIAL_NDJSON_CONTENT_TYPE,
    );
    assert.equal(
      partialContentType("APPLICATION/X-NDJSON ; Q=0.5", { streaming: true }),
      PARTIAL_NDJSON_CONTENT_TYPE,
    );
    // Client prefers JSON over NDJSON -> honor q-weight
    assert.equal(
      partialContentType("application/x-ndjson;q=0.5, application/json;q=0.9", { streaming: true }),
      PARTIAL_JSON_CONTENT_TYPE,
    );
    // JSON-only client (default jsonTransport) must stay on application/json
    assert.equal(
      partialContentType("application/json", { streaming: true }),
      PARTIAL_JSON_CONTENT_TYPE,
    );
    assert.equal(
      partialContentType("application/x-ndjson;q=0, application/json", { streaming: true }),
      PARTIAL_JSON_CONTENT_TYPE,
    );
  });

  test("honors RFC 9110 q-weights, HTML precedence, array headers, and rejects non-partial Accept", () => {
    assert.equal(
      partialContentType("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"),
      null,
    );
    assert.equal(partialContentType("text/html;q=0.9, application/x-ndjson;q=0.8", { streaming: true }), null);
    assert.equal(
      partialContentType("text/html;q=0.8, application/x-ndjson;q=0.9, application/json;q=0.9"),
      PARTIAL_JSON_CONTENT_TYPE,
    );
    assert.equal(
      partialContentType("text/html;q=0.8, application/x-ndjson;q=0.9, application/json;q=0.5"),
      null,
    );
    assert.equal(
      partialContentType("text/html;q=0.8, application/x-ndjson;q=0.9", { streaming: true }),
      PARTIAL_NDJSON_CONTENT_TYPE,
    );
    assert.equal(
      partialContentType("text/html;q=1, application/json;q=1"),
      PARTIAL_JSON_CONTENT_TYPE,
    );
    assert.equal(
      partialContentType(["application/x-ndjson", "application/json"], { streaming: true }),
      PARTIAL_NDJSON_CONTENT_TYPE,
    );
    assert.equal(partialContentType("*/*"), null);
    assert.equal(partialContentType("application/x-ndjson;q=0", { streaming: true }), null);
    assert.equal(partialContentType("application/json;q=0"), null);
    assert.equal(partialContentType(undefined), null);
    assert.equal(partialContentType(""), null);
    assert.equal(acceptsPartial("text/html"), false);
  });

  test("handles quoted parameters, wildcard HTML specificity, and canonical x-ndjson q=0", () => {
    // Quoted commas, semicolons, and escaped quotes must not split media ranges or parameters
    assert.equal(
      partialContentType('application/json;profile="a,b";q=0, text/html'),
      null,
    );
    assert.equal(
      partialContentType('application/json;profile="a\\"b;q=0";q=0.9, text/html;q=0.8'),
      PARTIAL_JSON_CONTENT_TYPE,
    );

    // Wildcard HTML quality (`text/*`, `*/*`) outranks lower-q JSON, while more-specific
    // overrides (`text/html;q=0`, `text/html;q=0.2`, `text/*;q=0`) take precedence
    assert.equal(partialContentType("text/*;q=1, application/json;q=0.5"), null);
    assert.equal(partialContentType("*/*;q=1, application/json;q=0.5"), null);
    assert.equal(
      partialContentType("text/html;q=0, text/*;q=1, application/json;q=0.5"),
      PARTIAL_JSON_CONTENT_TYPE,
    );
    assert.equal(
      partialContentType("text/html;q=0, */*;q=1, application/json;q=0.5"),
      PARTIAL_JSON_CONTENT_TYPE,
    );
    assert.equal(
      partialContentType("text/*;q=0, */*;q=1, application/json;q=0.5"),
      PARTIAL_JSON_CONTENT_TYPE,
    );
    assert.equal(
      partialContentType("text/html;q=0.2, text/*;q=1, application/json;q=0.5"),
      PARTIAL_JSON_CONTENT_TYPE,
    );
    assert.equal(
      partialContentType("*/*, application/json"),
      PARTIAL_JSON_CONTENT_TYPE,
    );
    assert.equal(partialContentType("text/*"), null);

    // Canonical application/x-ndjson q=0 must not be overridden by application/ndjson alias
    assert.equal(
      partialContentType(
        "application/x-ndjson;q=0, application/ndjson;q=1, application/json;q=0.5",
        { streaming: true },
      ),
      PARTIAL_JSON_CONTENT_TYPE,
    );
    assert.equal(
      partialContentType("application/ndjson", { streaming: true }),
      null,
    );
  });
});

describe("createCompressionFilter and isCompressibleContentType", () => {
  test("compresses application/x-ndjson while preserving fallback filter behavior", () => {
    const filter = createCompressionFilter(simulatedMimeDbFilter);
    const makeRes = (headers: Record<string, string | undefined>) => ({
      getHeader: (name: string) => headers[name.toLowerCase()],
    });

    // Baseline mime-db filter fails on application/x-ndjson (the compression trap)
    assert.equal(
      simulatedMimeDbFilter({}, makeRes({ "content-type": "application/x-ndjson" })),
      false,
    );
    // Wrapped filter compresses application/x-ndjson and application/ndjson
    assert.equal(filter({}, makeRes({ "content-type": "application/x-ndjson" })), true);
    assert.equal(filter({}, makeRes({ "content-type": "application/x-ndjson; charset=utf-8" })), true);
    assert.equal(filter({}, makeRes({ "content-type": "APPLICATION/NDJSON" })), true);
    // Delegates standard types to fallback
    assert.equal(filter({}, makeRes({ "content-type": "application/json" })), true);
    assert.equal(filter({}, makeRes({ "content-type": "text/html; charset=utf-8" })), true);
    assert.equal(filter({}, makeRes({ "content-type": "image/png" })), false);
    // Respects opt-out headers
    assert.equal(
      filter(
        { headers: { "x-no-compression": "1" } },
        makeRes({ "content-type": "application/x-ndjson" }),
      ),
      false,
    );
    assert.equal(
      filter(
        {},
        makeRes({
          "content-type": "application/x-ndjson",
          "cache-control": "public, no-transform",
        }),
      ),
      false,
    );
    assert.equal(
      filter(
        {},
        makeRes({
          "content-type": "application/x-ndjson",
          "content-encoding": "br",
        }),
      ),
      false,
    );
  });

  test("standalone filter without fallback still compresses standard web types and validates fallback", () => {
    const standalone = createCompressionFilter();
    const res = (ct: string) => ({ getHeader: (name: string) => (name === "content-type" ? ct : undefined) });
    assert.equal(standalone({}, res("application/x-ndjson")), true);
    assert.equal(standalone({}, res("application/json")), true);
    assert.equal(standalone({}, res("text/html; charset=utf-8")), true);
    assert.equal(standalone({}, res("text/css")), true);
    assert.equal(standalone({}, res("image/svg+xml")), true);
    assert.equal(standalone({}, res("application/problem+json")), true);
    assert.equal(standalone({}, res("image/png")), false);
    assert.equal(standalone({}, res("font/woff2")), false);
    assert.equal(isCompressibleContentType("application/x-ndjson"), true);
    assert.equal(isCompressibleContentType("image/webp"), false);
    assert.throws(
      () => createCompressionFilter("not-a-fn" as unknown as () => boolean),
      TypeError,
    );
  });
});

describe("isImmutableAssetPath, createImmutableCacheHeaders, and setImmutableCacheHeaders", () => {
  test("matches compiler-owned immutable paths and rejects generic date/hex-looking CSS without trusted metadata", () => {
    const immutablePaths = [
      "/_webui/packs/app-shell.0123456789abcdef.json",
      "_webui/packs/app-shell.0123456789abcdef.json",
      "/static/_webui/packs/settings-drawer.fedcba9876543210.json",
      "D:\\srv\\dist\\public\\_webui\\packs\\app-shell.0123456789abcdef.json",
      "/my-card.a1b2c3d4.webui.css",
      "/assets/bundle-0.9f8e7d6c.webui.css",
      "D:\\srv\\dist\\public\\my-card.a1b2c3d4.webui.css",
      "/my-card.a1b2c3d4.webui.css?v=1",
      "/components/lazy-panel.0123456789abcdef.webui.js",
      "D:\\srv\\dist\\components\\lazy-panel.0123456789abcdef.webui.js",
    ];
    for (const candidate of immutablePaths) {
      assert.equal(isImmutableAssetPath(candidate), true, `expected immutable: ${candidate}`);
    }

    const mutablePaths = [
      "/",
      "/index.html",
      "/index.js",
      "/my-card.css",
      "/bundle-0.css",
      "/app-shell.css",
      // Mutable date- or hex-looking CSS filenames must NOT be guessed as immutable
      "/app-20241101.css",
      "/release-20261209.css",
      "/theme_deadbeef.css",
      "/my-card-a1b2c3d4.css",
      "/a1b2c3d4.css",
      "/my-card.webui.css",
      "/.a1b2c3d4.webui.css",
      "/lazy-panel.webui.js",
      "/_webui/packs/app-shell.json",
      "/_webui/packs/app-shell.nothex1234567890.json",
      "/_webui/packs/.0123456789abcdef.json",
      "/_webui/packs/../app-shell.0123456789abcdef.json",
      "/assets/../my-card.a1b2c3d4.webui.css",
      "",
      "/my-card.a1b2c3d4.webui.css\0.png",
    ];
    for (const candidate of mutablePaths) {
      assert.equal(isImmutableAssetPath(candidate), false, `expected non-immutable: ${candidate}`);
    }
  });

  test("applies immutable Cache-Control to real build() _webui/packs, .webui.css, and trusted hashed cssFiles only", () => {
    const dir = mkdtempSync(join(tmpdir(), "webui-http-assets-"));
    try {
      writeFileSync(join(dir, "index.html"), "<!doctype html><html><body><app-shell></app-shell></body></html>");
      writeFileSync(
        join(dir, "app-shell.html"),
        '<section><h1>{{title}}</h1><if condition="open" lazy><lazy-card></lazy-card></if></section>',
      );
      writeFileSync(join(dir, "app-shell.css"), ":host { display: block; padding: 1rem; }");
      writeFileSync(join(dir, "lazy-card.html"), "<article><p>{{body}}</p></article>");
      writeFileSync(join(dir, "lazy-card.css"), ":host { border: 1px solid #ccc; }");

      // 1. Namespaced WebUI template works out-of-the-box with setImmutableCacheHeaders
      const namespacedBuild = build({
        appDir: dir,
        plugin: "webui",
        css: "link",
        cssFileNameTemplate: "[name].[hash].webui.[ext]",
      });
      assert.ok(namespacedBuild.lazyPackFiles.length > 0);
      assert.ok(namespacedBuild.cssFiles.length >= 2);

      for (const pack of namespacedBuild.lazyPackFiles) {
        const headers = new Map<string, string>();
        const applied = setImmutableCacheHeaders(
          { setHeader: (k, v) => headers.set(k, v) },
          `/${pack.path}`,
        );
        assert.equal(applied, true, `pack should be immutable: ${pack.path}`);
        assert.equal(headers.get("Cache-Control"), IMMUTABLE_CACHE_CONTROL);
      }

      for (let i = 0; i < namespacedBuild.cssFiles.length; i += 2) {
        const cssFileName = namespacedBuild.cssFiles[i]!;
        const headers = new Map<string, string>();
        const applied = setImmutableCacheHeaders(
          { setHeader: (k, v) => headers.set(k, v) },
          join(dir, "dist", cssFileName),
        );
        assert.equal(applied, true, `namespaced hashed CSS should be immutable: ${cssFileName}`);
        assert.equal(headers.get("Cache-Control"), IMMUTABLE_CACHE_CONTROL);
      }

      // 2. Custom [name]-[hash].[ext] requires trusted build metadata (immutableAssets + root)
      const customHashedBuild = build({
        appDir: dir,
        plugin: "webui",
        css: "link",
        cssFileNameTemplate: "[name]-[hash].[ext]",
      });
      const distDir = join(dir, "dist");
      const trustedCssNames = customHashedBuild.cssFiles.filter((_, index) => index % 2 === 0);
      assert.ok(trustedCssNames.length > 0);
      const setHeadersWithMetadata = createImmutableCacheHeaders({
        root: distDir,
        immutableAssets: trustedCssNames,
      });

      for (const cssFileName of trustedCssNames) {
        // Without trusted metadata, generic -<hash>.css is NOT guessed
        assert.equal(isImmutableAssetPath(`/${cssFileName}`), false);
        // With trusted URL metadata, exact match succeeds
        assert.equal(
          isImmutableAssetPath(`/${cssFileName}`, { immutableAssets: trustedCssNames }),
          true,
        );
        // With root + express.static filePath, exact in-root match succeeds
        const headers = new Map<string, string>();
        assert.equal(
          setHeadersWithMetadata(
            { setHeader: (k, v) => headers.set(k, v) },
            join(distDir, cssFileName),
          ),
          true,
        );
        assert.equal(headers.get("Cache-Control"), IMMUTABLE_CACHE_CONTROL);
        // Same filename outside root or in a different subdir does NOT match
        const outsideHeaders = new Map<string, string>();
        assert.equal(
          setHeadersWithMetadata(
            { setHeader: (k, v) => outsideHeaders.set(k, v) },
            join(dir, "other", cssFileName),
          ),
          false,
        );
        assert.equal(
          setHeadersWithMetadata(
            { setHeader: (k, v) => outsideHeaders.set(k, v) },
            join(distDir, "vendor", cssFileName),
          ),
          false,
        );
      }

      // Date-stamped mutable CSS file in the same root is never marked immutable
      const mutableHeaders = new Map<string, string>();
      assert.equal(
        setHeadersWithMetadata(
          { setHeader: (k, v) => mutableHeaders.set(k, v) },
          join(distDir, "app-20241101.css"),
        ),
        false,
      );
      assert.equal(mutableHeaders.has("Cache-Control"), false);

      // 3. Unhashed build CSS stays mutable
      const unhashedBuild = build({
        appDir: dir,
        plugin: "webui",
        css: "link",
      });
      for (let i = 0; i < unhashedBuild.cssFiles.length; i += 2) {
        const cssFileName = unhashedBuild.cssFiles[i]!;
        const headers = new Map<string, string>();
        const applied = setImmutableCacheHeaders(
          { setHeader: (k, v) => headers.set(k, v) },
          `/${cssFileName}`,
        );
        assert.equal(applied, false, `unhashed CSS must NOT be immutable: ${cssFileName}`);
        assert.equal(headers.has("Cache-Control"), false);
      }
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("end-to-end HTTP compression wire-byte verification", () => {
  test("buffered partial JSON default and compression filter cut soft-nav wire bytes automatically", async (t) => {
    ensureWorkspaceAddon();
    const dir = mkdtempSync(join(tmpdir(), "webui-partial-wire-"));
    t.after(() => rmSync(dir, { recursive: true, force: true }));

    writeFileSync(
      join(dir, "index.html"),
      `<!doctype html><html><head><base href="/"></head><body>
        <route path="/" component="app-shell">
          <route path="" component="home-page" exact />
          <route path="catalog/:category" component="catalog-page" exact />
        </route>
      </body></html>`,
    );
    writeFileSync(join(dir, "app-shell.html"), "<header>{{siteName}}</header><main><outlet /></main>");
    writeFileSync(join(dir, "app-shell.css"), ":host { display: block; }");
    writeFileSync(join(dir, "home-page.html"), "<section><h1>{{heading}}</h1></section>");
    writeFileSync(
      join(dir, "catalog-page.html"),
      `<section class="catalog">
        <h1>{{categoryTitle}}</h1>
        <p>{{summary}}</p>
        <for each="item in items">
          <article class="card" data-sku="{{item.sku}}">
            <h2>{{item.name}}</h2>
            <p>{{item.description}}</p>
            <span class="price">{{item.price}}</span>
            <span class="badge">{{item.badge}}</span>
          </article>
        </for>
      </section>`,
    );
    writeFileSync(
      join(dir, "catalog-page.css"),
      ".catalog { display: grid; gap: 1rem; } .card { border: 1px solid #ddd; padding: 1rem; }",
    );

    const built = build({
      appDir: dir,
      plugin: "webui",
      css: "link",
      cssFileNameTemplate: "[name]-[hash].[ext]",
    });
    const protocol = new Protocol(built.protocol, { plugin: "webui" });

    const routeState = {
      siteName: "Contoso Store",
      categoryTitle: "Mechanical Keyboards & Accessories",
      summary: "Curated tactile and linear keyboards with hot-swappable switches and PBT keycaps.",
      items: Array.from({ length: 24 }, (_, idx) => ({
        sku: `KB-${1000 + idx}`,
        name: `Contoso Pro 75% Keyboard Edition ${idx + 1}`,
        description: "CNC aluminum chassis, gasket mount, south-facing per-key RGB, wired USB-C and Bluetooth.",
        price: `$${149 + (idx % 6) * 20}.00`,
        badge: idx % 3 === 0 ? "Best Seller" : "In Stock",
      })),
    };

    const wrappedFilter = createCompressionFilter(simulatedMimeDbFilter);

    function sendWithCompression(
      req: IncomingMessage,
      res: ServerResponse,
      contentType: string,
      payload: string,
      filter: (req: IncomingMessage, res: ServerResponse) => boolean,
    ): void {
      res.setHeader("Content-Type", contentType);
      res.setHeader("Cache-Control", "no-store");
      res.setHeader("Vary", "Accept, X-WebUI-Style-Inventory, Accept-Encoding");
      const raw = Buffer.from(payload, "utf8");
      const acceptsGzip = String(req.headers["accept-encoding"] ?? "").includes("gzip");
      if (acceptsGzip && filter(req, res)) {
        const compressed = gzipSync(raw);
        res.setHeader("Content-Encoding", "gzip");
        res.setHeader("Content-Length", String(compressed.byteLength));
        res.end(compressed);
        return;
      }
      res.setHeader("Content-Length", String(raw.byteLength));
      res.end(raw);
    }

    const server = createServer((req, res) => {
      const url = new URL(req.url ?? "/", "http://127.0.0.1");
      const inv = String(req.headers["x-webui-style-inventory"] ?? "");
      const partial = protocol.renderPartial(routeState, "index.html", "/catalog/keyboards", inv);

      if (url.pathname === "/before-trap") {
        // Reproduces the trap: buffered partial served as application/x-ndjson
        // behind default mime-db compression filter -> silently UNCOMPRESSED!
        sendWithCompression(req, res, PARTIAL_NDJSON_CONTENT_TYPE, partial, simulatedMimeDbFilter);
        return;
      }

      if (url.pathname === "/after-buffered-json") {
        // Fix 1: buffered partial uses partialContentType(req.headers.accept) -> application/json.
        // Standard mime-db compression filter compresses it automatically!
        const ct = partialContentType(req.headers.accept);
        assert.equal(ct, PARTIAL_JSON_CONTENT_TYPE);
        sendWithCompression(req, res, ct, partial, simulatedMimeDbFilter);
        return;
      }

      if (url.pathname === "/after-streaming-ndjson") {
        // Fix 2: genuine multi-record streaming NDJSON uses { streaming: true } + createCompressionFilter.
        const ct = partialContentType(req.headers.accept, { streaming: true });
        assert.ok(ct);
        const body = ct === PARTIAL_NDJSON_CONTENT_TYPE
          ? `${partial}\n${JSON.stringify({ states: [null, { items: routeState.items }] })}\n`
          : partial;
        sendWithCompression(req, res, ct, body, wrappedFilter);
        return;
      }

      res.statusCode = 404;
      res.end("Not Found");
    });

    server.listen(0, "127.0.0.1");
    await once(server, "listening");
    t.after(() => server.close());
    const { port } = server.address() as AddressInfo;

    const ndjsonHeaders = {
      Accept: "application/x-ndjson, application/json",
      "Accept-Encoding": "gzip",
    };

    // 1. Before: uncompressed trap
    const before = await fetchRaw(port, "/before-trap", ndjsonHeaders);
    assert.equal(before.status, 200);
    assert.equal(before.contentType, PARTIAL_NDJSON_CONTENT_TYPE);
    assert.equal(before.contentEncoding, "");

    // 2. After (Fix 1): buffered partial defaults to application/json -> automatically gzip-compressed!
    const afterBuffered = await fetchRaw(port, "/after-buffered-json", ndjsonHeaders);
    assert.equal(afterBuffered.status, 200);
    assert.equal(afterBuffered.contentType, PARTIAL_JSON_CONTENT_TYPE);
    assert.equal(afterBuffered.contentEncoding, "gzip");
    assert.equal(afterBuffered.decodedText, before.decodedText);
    const bufferedReductionPct =
      ((before.rawWireBytes.byteLength - afterBuffered.rawWireBytes.byteLength) /
        before.rawWireBytes.byteLength) * 100;
    assert.ok(
      bufferedReductionPct >= 60,
      `expected >= 60% wire-byte reduction, got ${bufferedReductionPct.toFixed(1)}% ` +
      `(${before.rawWireBytes.byteLength} -> ${afterBuffered.rawWireBytes.byteLength})`,
    );

    // 3. After (Fix 2): multi-record streaming NDJSON + createCompressionFilter -> gzip-compressed!
    const afterStreaming = await fetchRaw(port, "/after-streaming-ndjson", ndjsonHeaders);
    assert.equal(afterStreaming.status, 200);
    assert.equal(afterStreaming.contentType, PARTIAL_NDJSON_CONTENT_TYPE);
    assert.equal(afterStreaming.contentEncoding, "gzip");
    const lines = afterStreaming.decodedText.trim().split("\n");
    assert.equal(lines.length, 2);
    assert.deepEqual(JSON.parse(lines[0]!), JSON.parse(before.decodedText));

    // 4. JSON-only client hitting streaming endpoint gets compressed application/json fallback
    const jsonOnlyClient = await fetchRaw(port, "/after-streaming-ndjson", {
      Accept: "application/json",
      "Accept-Encoding": "gzip",
    });
    assert.equal(jsonOnlyClient.status, 200);
    assert.equal(jsonOnlyClient.contentType, PARTIAL_JSON_CONTENT_TYPE);
    assert.equal(jsonOnlyClient.contentEncoding, "gzip");
    assert.deepEqual(JSON.parse(jsonOnlyClient.decodedText), JSON.parse(before.decodedText));

    // Sanity check brotli too
    const brotliBytes = brotliCompressSync(Buffer.from(before.decodedText, "utf8")).byteLength;
    assert.ok(brotliBytes < afterBuffered.rawWireBytes.byteLength);
  });
});
