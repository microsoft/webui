// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Pure-ESM client build demonstrating minimal JS tiers for Hybrid DPU streaming:
 *
 * 1. `streaming.js` — bare `startStreaming()` (~8 KB gzip, zero defines).
 *    Drops component spans, inline-style resolution, and the 69 KB dormant
 *    static-host runtime. On Chrome/Edge 150+ it downloads 0 B of DPU fallback;
 *    on Firefox/Safari it lazily loads the 1.5 KB brotli fallback chunk only
 *    when a deferred `<template for="wb...">` patch arrives.
 * 2. `app.js` — `startRuntime({ styles: lightLinkStyles })` + `<metric-card>`.
 * 3. `dpu-fallback.js` — standalone zero-import leaf (~1.5 KB brotli) used by
 *    `/pure-html` and `/bench?mode=pure`. Chrome/Edge 150+ downloads 0 B JS!
 */
import { build as esbuild } from "esbuild";
import { runWebUIClientBuild } from "../../build-client.mjs";
import { fileURLToPath } from "node:url";

await runWebUIClientBuild({
  prepare: {
    plugin: "webui",
    dom: "light",
    css: "link",
    theme: "@microsoft/webui-examples-theme",
    minify: true,
  },
  entries: {
    streaming: fileURLToPath(new URL("src/streaming.ts", import.meta.url)),
    app: fileURLToPath(new URL("src/app.ts", import.meta.url)),
  },
});

// Bundle the standalone pure-HTML fallback as a single zero-chunk file (~1.5 KB brotli)
// so non-DPU browsers need only 1 request on /pure-html and /bench?mode=pure.
await esbuild({
  entryPoints: [fileURLToPath(new URL("src/dpu-fallback.ts", import.meta.url))],
  outfile: fileURLToPath(new URL("dist/dpu-fallback.js", import.meta.url)),
  bundle: true,
  format: "esm",
  minify: true,
  treeShaking: true,
  target: "es2022",
});
