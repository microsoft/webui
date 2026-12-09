// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/** `Content-Type` for single-record buffered partial-navigation responses. */
export const PARTIAL_JSON_CONTENT_TYPE = "application/json";

/** `Content-Type` reserved for multi-record streaming NDJSON partial responses. */
export const PARTIAL_NDJSON_CONTENT_TYPE = "application/x-ndjson";

/** `Cache-Control` header value for content-addressed WebUI static assets. */
export const IMMUTABLE_CACHE_CONTROL = "public, max-age=31536000, immutable";

/** Options for negotiating a partial-navigation response `Content-Type`. */
export interface PartialContentTypeOptions {
  /**
   * Set to `true` only when the response actually streams multiple
   * newline-delimited JSON records (for example metadata first, deferred state
   * later). Defaults to `false`, which returns `"application/json"` so
   * single-record buffered partials are compressed automatically by standard
   * middleware while remaining compatible with `ndjson()`.
   */
  readonly streaming?: boolean;
}

/** Minimal request shape accepted by {@link createCompressionFilter}. */
export interface HeaderReadableRequest {
  readonly headers?: Readonly<Record<string, string | string[] | undefined>>;
}

/** Minimal response shape accepted by {@link createCompressionFilter}. */
export interface HeaderReadableResponse {
  getHeader(name: string): number | string | string[] | undefined;
}

/** Minimal response shape accepted by {@link setImmutableCacheHeaders}. */
export interface HeaderWritableResponse {
  setHeader(name: string, value: string): unknown;
}

/**
 * Negotiate the `Content-Type` for a partial-navigation response from an HTTP
 * `Accept` header.
 *
 * Returns `null` when the request does not explicitly accept a partial response
 * (`application/json` or `application/x-ndjson`) or prefers HTML with a
 * strictly higher `q` weight.
 *
 * For single-record buffered partials (`streaming: false`, the default), this
 * always returns `"application/json"` — even when the client sent
 * `Accept: application/x-ndjson, application/json`. `webui-delivery`'s
 * `ndjson()` transport accepts `application/json` transparently, and standard
 * HTTP compression middleware (such as Express `compression()`) compresses
 * `application/json` by default.
 *
 * Reserve `{ streaming: true }` for genuine multi-record NDJSON streams. When
 * `streaming` is `true`, this returns `"application/x-ndjson"` only if the
 * client explicitly accepted NDJSON (`q > 0`), and falls back to
 * `"application/json"` for JSON-only clients.
 */
export function partialContentType(
  accept: string | string[] | undefined,
  options?: PartialContentTypeOptions,
): typeof PARTIAL_JSON_CONTENT_TYPE | typeof PARTIAL_NDJSON_CONTENT_TYPE | null {
  const header = normalizeHeaderValue(accept);
  if (!header) return null;

  let htmlQ = 0;
  let jsonQ = 0;
  let ndjsonQ = 0;

  let start = 0;
  while (start <= header.length) {
    const comma = header.indexOf(",", start);
    const end = comma === -1 ? header.length : comma;
    const semi = indexOfInRange(header, ";", start, end);
    const mediaEnd = semi === -1 ? end : semi;
    const q = semi === -1 ? 1 : parseAcceptQ(header, semi + 1, end);

    if (q > 0) {
      const media = header.slice(start, mediaEnd).trim().toLowerCase();
      if (media === "text/html" || media === "application/xhtml+xml") {
        if (q > htmlQ) htmlQ = q;
      } else if (media === "application/json") {
        if (q > jsonQ) jsonQ = q;
      } else if (media === "application/x-ndjson" || media === "application/ndjson") {
        if (q > ndjsonQ) ndjsonQ = q;
      }
    }

    if (comma === -1) break;
    start = comma + 1;
  }

  const partialQ = jsonQ > ndjsonQ ? jsonQ : ndjsonQ;
  if (partialQ <= 0 || htmlQ > partialQ) return null;
  if (options?.streaming && ndjsonQ > 0) return PARTIAL_NDJSON_CONTENT_TYPE;
  return PARTIAL_JSON_CONTENT_TYPE;
}

/**
 * Return `true` when an HTTP `Accept` header requests a partial-navigation
 * response (`application/json` or `application/x-ndjson`) over HTML.
 */
export function acceptsPartial(accept: string | string[] | undefined): boolean {
  return partialContentType(accept) !== null;
}

/**
 * Return `true` when `contentType` is a compressible text, JSON, NDJSON, JS,
 * CSS, SVG, XML, or WASM media type.
 *
 * Includes `application/x-ndjson` and `application/ndjson`, which `mime-db`
 * omits from its default compressible table.
 */
export function isCompressibleContentType(
  contentType: number | string | string[] | undefined,
): boolean {
  const media = extractMediaType(contentType);
  if (!media) return false;
  if (isNdjsonMediaType(media)) return true;
  if (media.startsWith("text/")) return true;
  if (
    media === "application/json" ||
    media === "application/javascript" ||
    media === "application/ecmascript" ||
    media === "application/xml" ||
    media === "application/wasm"
  ) {
    return true;
  }
  return media.endsWith("+json") || media.endsWith("+xml");
}

/**
 * Create a filter callback for Node/Express `compression()` middleware that
 * compresses WebUI streaming partial responses (`application/x-ndjson` and
 * `application/ndjson`) in addition to standard compressible types.
 *
 * Pass `compression.filter` as `fallback` to preserve `compression`'s full
 * `mime-db` rules for all other content types:
 *
 * ```js
 * import compression from "compression";
 * import { createCompressionFilter } from "@microsoft/webui";
 *
 * app.use(compression({
 *   filter: createCompressionFilter(compression.filter),
 * }));
 * ```
 *
 * When `fallback` is omitted, falls back to {@link isCompressibleContentType}.
 */
export function createCompressionFilter<
  TReq extends HeaderReadableRequest = HeaderReadableRequest,
  TRes extends HeaderReadableResponse = HeaderReadableResponse,
>(
  fallback?: (req: TReq, res: TRes) => boolean,
): (req: TReq, res: TRes) => boolean {
  if (fallback !== undefined && typeof fallback !== "function") {
    throw new TypeError("[webui] createCompressionFilter fallback must be a function.");
  }
  return (req, res) => {
    const noCompression = req?.headers?.["x-no-compression"];
    if (noCompression !== undefined && noCompression !== "") {
      return false;
    }
    if (hasNoTransformCacheControl(res.getHeader("cache-control"))) {
      return false;
    }
    if (hasNonIdentityEncoding(res.getHeader("content-encoding"))) {
      return false;
    }
    const contentType = res.getHeader("content-type");
    const media = extractMediaType(contentType);
    if (media && isNdjsonMediaType(media)) {
      return true;
    }
    return fallback ? fallback(req, res) : isCompressibleContentType(contentType);
  };
}

/**
 * Return `true` when `assetPath` names a content-addressed WebUI static asset
 * that is safe to serve with `Cache-Control: public, max-age=31536000, immutable`.
 *
 * Matches:
 * - Lazy template packs under `_webui/packs/<name>.<16-hex>.json`
 * - Content-hashed stylesheets (`<name>-<hash>.css`, `<name>.<hash>.css`,
 *   `<name>_<hash>.css`, or `<hash>.css` with an 8-64 lowercase hex hash, such
 *   as `cssFileNameTemplate: "[name]-[hash].[ext]"`)
 * - Content-addressed component asset chunks under
 *   `components/<tag>.<16-hex>.webui.js`
 *
 * Accepts both URL paths and filesystem paths (such as the `filePath` argument
 * passed to `express.static`'s `setHeaders` callback on POSIX and Windows).
 * Unhashed files (for example `my-card.css`, `index.js`, or stable root
 * `<tag>.webui.js` entries) and paths containing `..` return `false`.
 */
export function isImmutableAssetPath(assetPath: string): boolean {
  if (!assetPath || assetPath.includes("\0")) return false;

  const queryIndex = assetPath.indexOf("?");
  const hashIndex = assetPath.indexOf("#");
  let end = assetPath.length;
  if (queryIndex !== -1 && queryIndex < end) end = queryIndex;
  if (hashIndex !== -1 && hashIndex < end) end = hashIndex;
  if (end === 0) return false;

  const clean = assetPath.slice(0, end).replaceAll("\\", "/");
  const segments = clean.split("/");
  for (let i = 0; i < segments.length; i++) {
    if (segments[i] === "..") return false;
  }

  const fileName = segments[segments.length - 1];
  if (!fileName) return false;

  // Lazy template pack: .../_webui/packs/<owner>.<16-hex>.json
  if (
    segments.length >= 3 &&
    segments[segments.length - 2] === "packs" &&
    segments[segments.length - 3] === "_webui"
  ) {
    return isHashedPackFileName(fileName);
  }

  // Content-addressed component asset chunk: .../components/<tag>.<16-hex>.webui.js
  if (
    segments.length >= 2 &&
    segments[segments.length - 2] === "components" &&
    fileName.endsWith(".webui.js")
  ) {
    return isHashedDotFileName(fileName, ".webui.js", 16);
  }

  // Content-hashed CSS file from cssFileNameTemplate with [hash] (8 lowercase hex)
  // or longer bundler hex hashes (up to 64 lowercase hex).
  if (fileName.endsWith(".css")) {
    return isHashedCssFileName(fileName);
  }

  return false;
}

/**
 * Apply `Cache-Control: public, max-age=31536000, immutable` when `assetPath`
 * matches a content-addressed WebUI static asset ({@link isImmutableAssetPath}).
 *
 * Plugs directly into `express.static` as `setHeaders`, or can be called from
 * a custom `node:http` static file handler:
 *
 * ```js
 * import express from "express";
 * import { setImmutableCacheHeaders } from "@microsoft/webui";
 *
 * app.use(express.static("dist/public", {
 *   setHeaders: setImmutableCacheHeaders,
 * }));
 * ```
 *
 * Returns `true` when the immutable header was applied, or `false` when the
 * response headers were left unchanged.
 */
export function setImmutableCacheHeaders(
  res: HeaderWritableResponse,
  assetPath: string,
): boolean {
  if (!isImmutableAssetPath(assetPath)) return false;
  res.setHeader("Cache-Control", IMMUTABLE_CACHE_CONTROL);
  return true;
}

// ── Internal helpers ─────────────────────────────────────────────────

function normalizeHeaderValue(
  value: number | string | string[] | undefined,
): string | null {
  if (typeof value === "string") return value;
  if (Array.isArray(value)) return value.join(", ");
  if (typeof value === "number") return String(value);
  return null;
}

function indexOfInRange(
  text: string,
  needle: string,
  start: number,
  end: number,
): number {
  const index = text.indexOf(needle, start);
  return index === -1 || index >= end ? -1 : index;
}

function parseAcceptQ(header: string, start: number, end: number): number {
  let cursor = start;
  while (cursor <= end) {
    const semi = indexOfInRange(header, ";", cursor, end);
    const paramEnd = semi === -1 ? end : semi;
    const eq = indexOfInRange(header, "=", cursor, paramEnd);
    if (eq !== -1) {
      const key = header.slice(cursor, eq).trim().toLowerCase();
      if (key === "q") {
        const raw = header.slice(eq + 1, paramEnd).trim();
        if (raw.length > 0) {
          const parsed = Number(raw);
          if (Number.isFinite(parsed) && parsed >= 0 && parsed <= 1) {
            return parsed;
          }
        }
        return 1;
      }
    }
    if (semi === -1) break;
    cursor = semi + 1;
  }
  return 1;
}

function extractMediaType(
  contentType: number | string | string[] | undefined,
): string | null {
  const raw = normalizeHeaderValue(contentType);
  if (!raw) return null;
  const semi = raw.indexOf(";");
  const media = (semi === -1 ? raw : raw.slice(0, semi)).trim().toLowerCase();
  return media.length > 0 ? media : null;
}

function isNdjsonMediaType(media: string): boolean {
  return media === "application/x-ndjson" || media === "application/ndjson";
}

function hasNoTransformCacheControl(
  value: number | string | string[] | undefined,
): boolean {
  const raw = normalizeHeaderValue(value);
  if (!raw) return false;
  let start = 0;
  while (start <= raw.length) {
    const comma = raw.indexOf(",", start);
    const end = comma === -1 ? raw.length : comma;
    const directive = raw.slice(start, end).trim().toLowerCase();
    if (directive === "no-transform") return true;
    if (comma === -1) break;
    start = comma + 1;
  }
  return false;
}

function hasNonIdentityEncoding(
  value: number | string | string[] | undefined,
): boolean {
  const raw = normalizeHeaderValue(value);
  if (!raw) return false;
  const normalized = raw.trim().toLowerCase();
  return normalized.length > 0 && normalized !== "identity";
}

function isLowerHex(text: string, start: number, end: number): boolean {
  if (end <= start) return false;
  for (let i = start; i < end; i++) {
    const code = text.charCodeAt(i);
    const isDigit = code >= 48 && code <= 57;
    const isLowerAF = code >= 97 && code <= 102;
    if (!isDigit && !isLowerAF) return false;
  }
  return true;
}

function isHashedDotFileName(
  fileName: string,
  suffix: string,
  hashLength: number,
): boolean {
  const stemEnd = fileName.length - suffix.length;
  const hashStart = stemEnd - hashLength;
  // Require at least one character before the separating dot.
  if (hashStart < 2 || fileName.charCodeAt(hashStart - 1) !== 46) return false;
  return isLowerHex(fileName, hashStart, stemEnd);
}

function isHashedPackFileName(fileName: string): boolean {
  if (!fileName.endsWith(".json")) return false;
  return isHashedDotFileName(fileName, ".json", 16);
}

function isHashedCssFileName(fileName: string): boolean {
  const stemEnd = fileName.length - 4; // ".css"
  if (stemEnd < 8) return false;
  // Pure [hash].[ext] filename (e.g. a1b2c3d4.css)
  if (stemEnd <= 64 && isLowerHex(fileName, 0, stemEnd)) return true;

  // Separator-delimited hash suffix: [name]-[hash].css, [name].[hash].css, [name]_[hash].css
  let sepIndex = -1;
  for (let i = stemEnd - 1; i >= 1; i--) {
    const ch = fileName.charCodeAt(i);
    if (ch === 45 || ch === 46 || ch === 95) { // '-', '.', '_'
      sepIndex = i;
      break;
    }
  }
  if (sepIndex < 1) return false;
  const hashLen = stemEnd - (sepIndex + 1);
  if (hashLen < 8 || hashLen > 64) return false;
  return isLowerHex(fileName, sepIndex + 1, stemEnd);
}
