// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import path from "node:path";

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
   * later). Defaults to `false`, which selects `"application/json"` when the
   * client accepts JSON (including `ndjson()`'s `Accept: application/x-ndjson,
   * application/json`), so buffered partials are compressed automatically by
   * standard middleware.
   */
  readonly streaming?: boolean;
}

/** Options for matching content-addressed immutable static assets. */
export interface ImmutableAssetOptions {
  /**
   * Trusted build-emitted immutable asset paths or filenames (for example
   * hashed CSS filenames emitted with `cssFileNameTemplate: "[name]-[hash].[ext]"`).
   * Pass only content-hashed filenames produced by the build.
   */
  readonly immutableAssets?: Iterable<string>;
  /**
   * Optional static root directory (for example `"./dist/public"` when used
   * with `express.static`). When set, filesystem paths are resolved relative to
   * `root` before matching against `immutableAssets`, and paths outside `root`
   * do not match `immutableAssets`.
   */
  readonly root?: string;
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
 * For single-record buffered partials (`streaming: false`, the default), this
 * returns `"application/json"` only when the client explicitly accepts
 * `application/json` (`q > 0`) with weight at least as high as HTML — including
 * `webui-delivery`'s `ndjson()` header `application/x-ndjson, application/json`.
 * When `application/json` is omitted or forbidden (for example
 * `Accept: application/x-ndjson, application/json;q=0`), this returns `null`
 * instead of violating the client's `Accept` header.
 *
 * Reserve `{ streaming: true }` for genuine multi-record NDJSON streams. When
 * `streaming` is `true`, this returns `"application/x-ndjson"` when the client
 * accepts NDJSON with weight at least as high as both HTML and JSON, and falls
 * back to `"application/json"` when the client accepts JSON with weight at
 * least as high as HTML.
 */
export function partialContentType(
  accept: string | string[] | undefined,
  options?: PartialContentTypeOptions,
): typeof PARTIAL_JSON_CONTENT_TYPE | typeof PARTIAL_NDJSON_CONTENT_TYPE | null {
  const header = normalizeHeaderValue(accept);
  if (!header) return null;

  let textHtmlSeen = false;
  let textHtmlQ = 0;
  let xhtmlQ = 0;
  let textStarSeen = false;
  let textStarQ = 0;
  let anyStarSeen = false;
  let anyStarQ = 0;
  let jsonQ = 0;
  let xNdjsonQ = 0;

  const hasQuotes = header.indexOf('"') !== -1;
  let start = 0;
  while (start <= header.length) {
    const comma = hasQuotes
      ? findUnquotedChar(header, 44, start, header.length)
      : header.indexOf(",", start);
    const end = comma === -1 ? header.length : comma;
    const semi = hasQuotes
      ? findUnquotedChar(header, 59, start, end)
      : indexOfInRange(header, ";", start, end);
    const mediaEnd = semi === -1 ? end : semi;
    const q = semi === -1 ? 1 : parseAcceptQ(header, semi + 1, end, hasQuotes);

    const media = header.slice(start, mediaEnd).trim().toLowerCase();
    if (media === "text/html") {
      if (!textHtmlSeen || q > textHtmlQ) textHtmlQ = q;
      textHtmlSeen = true;
    } else if (media === "application/xhtml+xml") {
      if (q > xhtmlQ) xhtmlQ = q;
    } else if (media === "text/*") {
      if (!textStarSeen || q > textStarQ) textStarQ = q;
      textStarSeen = true;
    } else if (media === "*/*") {
      if (!anyStarSeen || q > anyStarQ) anyStarQ = q;
      anyStarSeen = true;
    } else if (media === "application/json") {
      if (q > jsonQ) jsonQ = q;
    } else if (media === "application/x-ndjson") {
      if (q > xNdjsonQ) xNdjsonQ = q;
    }

    if (comma === -1) break;
    start = comma + 1;
  }

  const effectiveTextHtmlQ = textHtmlSeen
    ? textHtmlQ
    : textStarSeen
      ? textStarQ
      : anyStarSeen
        ? anyStarQ
        : 0;
  const htmlQ = effectiveTextHtmlQ > xhtmlQ ? effectiveTextHtmlQ : xhtmlQ;

  if (options?.streaming) {
    if (xNdjsonQ > 0 && xNdjsonQ >= htmlQ && xNdjsonQ >= jsonQ) {
      return PARTIAL_NDJSON_CONTENT_TYPE;
    }
    if (jsonQ > 0 && jsonQ >= htmlQ) {
      return PARTIAL_JSON_CONTENT_TYPE;
    }
    return null;
  }

  if (jsonQ > 0 && jsonQ >= htmlQ) {
    return PARTIAL_JSON_CONTENT_TYPE;
  }
  return null;
}

/**
 * Return `true` when an HTTP `Accept` header accepts a partial-navigation
 * response over HTML for the selected delivery mode (buffered JSON by default,
 * or NDJSON/JSON when `{ streaming: true }`).
 */
export function acceptsPartial(
  accept: string | string[] | undefined,
  options?: PartialContentTypeOptions,
): boolean {
  return partialContentType(accept, options) !== null;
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
 * Always matches compiler-owned, unambiguously content-addressed WebUI paths:
 * - Lazy template packs under `_webui/packs/<name>.<16-hex>.json`
 * - Content-addressed component asset chunks under
 *   `components/<tag>.<16-hex>.webui.js`
 * - WebUI-namespaced hashed stylesheets `<name>.<8-hex>.webui.css` (from
 *   `cssFileNameTemplate: "[name].[hash].webui.[ext]"`)
 *
 * Generic `.css` filenames with hex-looking suffixes (such as
 * `app-20241101.css`) are intentionally NOT matched heuristically so mutable
 * date- or version-stamped files cannot receive a one-year immutable header.
 * For custom hashed CSS templates such as `"[name]-[hash].[ext]"`, pass the
 * build-emitted filenames in `options.immutableAssets` (and `options.root`
 * when matching filesystem paths from `express.static`), or pre-bind them once
 * with {@link createImmutableCacheHeaders}.
 *
 * Accepts both URL paths and filesystem paths (POSIX and Windows). Unhashed
 * files and paths containing `..` or NUL bytes return `false`.
 */
export function isImmutableAssetPath(
  assetPath: string,
  options?: ImmutableAssetOptions,
): boolean {
  const normalized = stripQueryAndValidate(assetPath);
  if (normalized === null) return false;

  if (isBuiltInImmutablePath(normalized)) return true;

  if (options?.immutableAssets) {
    const candidate = resolveTrustedCandidate(normalized, options.root);
    if (candidate !== null) {
      for (const entry of options.immutableAssets) {
        const normalizedEntry = normalizeTrustedAssetEntry(entry);
        if (normalizedEntry !== null && normalizedEntry === candidate) {
          return true;
        }
      }
    }
  }

  return false;
}

/**
 * Create a `setHeaders`-compatible callback that applies
 * `Cache-Control: public, max-age=31536000, immutable` to WebUI's
 * compiler-owned immutable assets (`_webui/packs/`, hashed `.webui.js` chunks,
 * `.webui.css` files) and any trusted build-emitted filenames in
 * `options.immutableAssets`.
 *
 * Pre-normalizes `immutableAssets` and `root` once at startup for O(1)
 * per-request lookups:
 *
 * ```js
 * import express from "express";
 * import path from "node:path";
 * import { createImmutableCacheHeaders } from "@microsoft/webui";
 *
 * const publicDir = path.resolve("./dist/public");
 * app.use(express.static(publicDir, {
 *   setHeaders: createImmutableCacheHeaders({
 *     root: publicDir,
 *     immutableAssets: hashedCssFiles,
 *   }),
 * }));
 * ```
 */
export function createImmutableCacheHeaders(
  options?: ImmutableAssetOptions,
): (res: HeaderWritableResponse, assetPath: string) => boolean {
  const resolvedRoot = options?.root ? path.resolve(options.root) : undefined;
  const normalizedRootPrefix = resolvedRoot !== undefined
    ? toRootPrefix(resolvedRoot)
    : undefined;
  let trusted: Set<string> | undefined;
  if (options?.immutableAssets) {
    trusted = new Set<string>();
    for (const entry of options.immutableAssets) {
      const normalizedEntry = normalizeTrustedAssetEntry(entry);
      if (normalizedEntry !== null) {
        trusted.add(normalizedEntry);
      }
    }
    if (trusted.size === 0) trusted = undefined;
  }

  return (res, assetPath) => {
    const normalized = stripQueryAndValidate(assetPath);
    if (normalized === null) return false;
    if (isBuiltInImmutablePath(normalized)) {
      res.setHeader("Cache-Control", IMMUTABLE_CACHE_CONTROL);
      return true;
    }
    if (trusted) {
      const candidate = resolveTrustedCandidate(
        normalized,
        resolvedRoot,
        normalizedRootPrefix,
      );
      if (candidate !== null && trusted.has(candidate)) {
        res.setHeader("Cache-Control", IMMUTABLE_CACHE_CONTROL);
        return true;
      }
    }
    return false;
  };
}

/**
 * Apply `Cache-Control: public, max-age=31536000, immutable` when `assetPath`
 * matches a compiler-owned immutable WebUI static asset
 * ({@link isImmutableAssetPath}).
 *
 * Plugs directly into `express.static` as `setHeaders`, or can be called from
 * a custom `node:http` static file handler. To also cache custom-template
 * hashed CSS files (such as `cssFileNameTemplate: "[name]-[hash].[ext]"`), use
 * {@link createImmutableCacheHeaders} with trusted build metadata.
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

function findUnquotedChar(
  text: string,
  targetCode: number,
  start: number,
  end: number,
): number {
  let inQuotes = false;
  let escaped = false;
  for (let i = start; i < end; i++) {
    const code = text.charCodeAt(i);
    if (inQuotes) {
      if (escaped) {
        escaped = false;
      } else if (code === 92) { // '\\'
        escaped = true;
      } else if (code === 34) { // '"'
        inQuotes = false;
      }
    } else if (code === 34) {
      inQuotes = true;
    } else if (code === targetCode) {
      return i;
    }
  }
  return -1;
}

function parseAcceptQ(
  header: string,
  start: number,
  end: number,
  hasQuotes: boolean,
): number {
  let cursor = start;
  while (cursor <= end) {
    const semi = hasQuotes
      ? findUnquotedChar(header, 59, cursor, end)
      : indexOfInRange(header, ";", cursor, end);
    const paramEnd = semi === -1 ? end : semi;
    const eq = hasQuotes
      ? findUnquotedChar(header, 61, cursor, paramEnd)
      : indexOfInRange(header, "=", cursor, paramEnd);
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

function stripQueryAndValidate(assetPath: string): string | null {
  if (!assetPath || assetPath.indexOf("\0") !== -1) return null;

  const queryIndex = assetPath.indexOf("?");
  const hashIndex = assetPath.indexOf("#");
  let end = assetPath.length;
  if (queryIndex !== -1 && queryIndex < end) end = queryIndex;
  if (hashIndex !== -1 && hashIndex < end) end = hashIndex;
  if (end === 0) return null;

  const sliced = end === assetPath.length ? assetPath : assetPath.slice(0, end);
  const clean = sliced.indexOf("\\") === -1 ? sliced : sliced.replaceAll("\\", "/");
  if (clean.indexOf("..") !== -1) {
    let start = 0;
    while (start <= clean.length) {
      const slash = clean.indexOf("/", start);
      const segEnd = slash === -1 ? clean.length : slash;
      if (segEnd - start === 2 && clean.charCodeAt(start) === 46 && clean.charCodeAt(start + 1) === 46) {
        return null;
      }
      if (slash === -1) break;
      start = slash + 1;
    }
  }
  return clean;
}

function isBuiltInImmutablePath(clean: string): boolean {
  const lastSlash = clean.lastIndexOf("/");
  const fileName = lastSlash === -1 ? clean : clean.slice(lastSlash + 1);
  if (!fileName) return false;

  // Lazy template pack: .../_webui/packs/<owner>.<16-hex>.json
  if (fileName.endsWith(".json") && lastSlash !== -1) {
    const parentSlash = clean.lastIndexOf("/", lastSlash - 1);
    const parentDir = clean.slice(parentSlash + 1, lastSlash);
    if (parentDir === "packs" && parentSlash !== -1) {
      const grandSlash = clean.lastIndexOf("/", parentSlash - 1);
      const grandDir = clean.slice(grandSlash + 1, parentSlash);
      if (grandDir === "_webui") {
        return isHashedDotFileName(fileName, ".json", 16);
      }
    }
    return false;
  }

  // Content-addressed component asset chunk: .../components/<tag>.<16-hex>.webui.js
  if (fileName.endsWith(".webui.js") && lastSlash !== -1) {
    const parentSlash = clean.lastIndexOf("/", lastSlash - 1);
    const parentDir = clean.slice(parentSlash + 1, lastSlash);
    if (parentDir === "components") {
      return isHashedDotFileName(fileName, ".webui.js", 16);
    }
    return false;
  }

  // WebUI-namespaced hashed stylesheet: <name>.<8-hex>.webui.css
  // (from cssFileNameTemplate: "[name].[hash].webui.[ext]")
  if (fileName.endsWith(".webui.css")) {
    return isHashedDotFileName(fileName, ".webui.css", 8);
  }

  return false;
}

function normalizeTrustedAssetEntry(entry: string): string | null {
  const clean = stripQueryAndValidate(entry);
  if (clean === null) return null;
  let start = 0;
  while (start < clean.length) {
    if (clean.charCodeAt(start) === 47) { // '/'
      start++;
    } else if (clean.startsWith("./", start)) {
      start += 2;
    } else {
      break;
    }
  }
  const trimmed = start === 0 ? clean : clean.slice(start);
  return trimmed.length > 0 ? trimmed : null;
}

function toRootPrefix(resolvedRoot: string): string {
  const normalized = resolvedRoot.indexOf("\\") === -1
    ? resolvedRoot
    : resolvedRoot.replaceAll("\\", "/");
  return normalized.endsWith("/") ? normalized : `${normalized}/`;
}

function resolveTrustedCandidate(
  clean: string,
  root: string | undefined,
  normalizedRootPrefix?: string,
): string | null {
  if (root !== undefined) {
    const resolvedRoot = normalizedRootPrefix !== undefined ? root : path.resolve(root);
    const prefix = normalizedRootPrefix ?? toRootPrefix(resolvedRoot);
    if (
      clean.startsWith(prefix) &&
      clean.indexOf("/./", prefix.length - 1) === -1 &&
      clean.indexOf("//", prefix.length - 1) === -1 &&
      !clean.endsWith("/.")
    ) {
      const rel = clean.slice(prefix.length);
      return rel.length > 0 ? rel : null;
    }
    const resolvedAsset = path.resolve(clean);
    const rel = path.relative(resolvedRoot, resolvedAsset);
    if (!rel || path.isAbsolute(rel)) return null;
    const normalizedRel = rel.indexOf("\\") === -1 ? rel : rel.replaceAll("\\", "/");
    if (normalizedRel === ".." || normalizedRel.startsWith("../")) return null;
    return normalizedRel;
  }
  return normalizeTrustedAssetEntry(clean);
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
