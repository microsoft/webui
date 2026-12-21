// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import assert from "node:assert/strict";
import { mkdtemp, mkdir, rm, utimes, writeFile } from "node:fs/promises";
import os from "node:os";
import { resolve } from "node:path";
import process from "node:process";
import test from "node:test";
import {
  buildMetricDelta,
  computeIqr,
  computeMedian,
  computePercentile,
  fmtOverhead,
  renderAsciiTable,
  resolveLocalWorkspaceAddon,
  roundOrder,
  startStaticServer,
} from "./index.mjs";

test("stats helpers compute median, percentiles, IQR, deltas, and ASCII tables", () => {
  assert.equal(computeMedian([30, 10, 20]), 20);
  assert.equal(computeMedian([10, 20, 30, 40]), 25);
  assert.equal(computePercentile([10, 20, 30, 40], 0.75), 32.5);
  assert.equal(computeIqr([10, 20, 30, 40]), 15);
  assert.equal(fmtOverhead(20, 10), "2.00x");
  assert.equal(fmtOverhead(10, 0), "—");

  const delta = buildMetricDelta(20, 10);
  assert.equal(delta.delta, -10);
  assert.equal(delta.pctChange, -50);
  assert.equal(delta.speedup, 2);

  const table = renderAsciiTable(["Op", "ms"], [["a", "1.0"]], ["left", "right"]);
  assert.match(table, /Op \|  ms/u);
});

test("roundOrder produces deterministic permutations", () => {
  const items = ["a", "b", "c", "d"];
  const r0a = roundOrder(items, 0);
  const r0b = roundOrder(items, 0);
  assert.deepEqual(r0a, r0b);
  assert.deepEqual(r0a.slice().sort(), items);
});

test("resolveLocalWorkspaceAddon prefers env override, else newest local release/debug addon", async () => {
  const tmp = await mkdtemp(resolve(os.tmpdir(), "bench-lib-addon-"));
  const filename = process.platform === "win32"
    ? "webui_node.dll"
    : process.platform === "darwin"
      ? "libwebui_node.dylib"
      : "libwebui_node.so";
  try {
    assert.equal(resolveLocalWorkspaceAddon("addon", tmp, {}), null);

    const envOverride = resolve(tmp, "custom.node");
    assert.equal(
      resolveLocalWorkspaceAddon("addon", tmp, { WEBUI_ADDON_PATH: envOverride }),
      envOverride,
    );

    const releaseDir = resolve(tmp, "target", "release");
    const debugDir = resolve(tmp, "target", "debug");
    await mkdir(releaseDir, { recursive: true });
    await mkdir(debugDir, { recursive: true });
    const releaseFile = resolve(releaseDir, filename);
    const debugFile = resolve(debugDir, filename);
    await writeFile(releaseFile, "rel");
    await writeFile(debugFile, "dbg");

    const older = new Date(1_700_000_000_000);
    const newer = new Date(1_700_000_100_000);
    await utimes(releaseFile, older, older);
    await utimes(debugFile, newer, newer);
    assert.equal(resolveLocalWorkspaceAddon("addon", tmp, {}), debugFile);

    await utimes(releaseFile, newer, newer);
    await utimes(debugFile, older, older);
    assert.equal(resolveLocalWorkspaceAddon("addon", tmp, {}), releaseFile);

    const buildReleaseDir = resolve(tmp, "target", "node-build", "release");
    await mkdir(buildReleaseDir, { recursive: true });
    const buildReleaseFile = resolve(buildReleaseDir, filename);
    await writeFile(buildReleaseFile, "build-rel");
    assert.equal(
      resolveLocalWorkspaceAddon("build-addon", tmp, {}),
      buildReleaseFile,
    );
  } finally {
    await rm(tmp, { force: true, recursive: true });
  }
});

test("startStaticServer serves COOP/COEP headers, rejects bad encoding, and blocks path traversal", async () => {
  const tmp = await mkdtemp(resolve(os.tmpdir(), "bench-lib-server-"));
  try {
    await writeFile(resolve(tmp, "index.html"), "<!doctype html><h1>ok</h1>");
    const server = await startStaticServer(tmp);
    try {
      const ok = await fetch(`${server.url}/index.html`);
      assert.equal(ok.status, 200);
      assert.equal(ok.headers.get("cross-origin-opener-policy"), "same-origin");
      assert.equal(ok.headers.get("cross-origin-embedder-policy"), "require-corp");
      assert.equal(ok.headers.get("cache-control"), "no-store");

      const traversal = await fetch(`${server.url}/..%2f..%2fpackage.json`);
      assert.equal(traversal.status, 403);

      const badEncoding = await fetch(`${server.url}/%E0%A4%A`);
      assert.equal(badEncoding.status, 400);

      await mkdir(resolve(tmp, "subdir"), { recursive: true });
      const dirErr = await fetch(`${server.url}/subdir`);
      assert.equal(dirErr.status, 500);
      assert.equal(await dirErr.text(), "Internal Server Error");
    } finally {
      await server.stop();
    }
  } finally {
    await rm(tmp, { force: true, recursive: true });
  }
});
