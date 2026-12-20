// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import { resolve } from "node:path";
import test from "node:test";
import { runDomOpsBenchmark } from "../runner.mjs";
import { DOM_OPS_CASE_IDS } from "../shared/contract.mjs";

test("Chromium end-to-end parity verifies all 19 DOM cases, identity, CDP heap, and baseline comparison", async () => {
  const tmp = await mkdtemp(resolve(os.tmpdir(), "dom-ops-smoke-"));
  const baselinePath = resolve(tmp, "baseline.json");

  try {
    const first = await runDomOpsBenchmark({
      cases: [...DOM_OPS_CASE_IDS],
      comparePath: null,
      frameworks: ["webui-light", "vanilla"],
      headless: true,
      includeMemory: true,
      outputPath: null,
      quick: true,
      rounds: 1,
      saveBaselinePath: baselinePath,
      write: true,
    });

    const { report } = first;
    assert.equal(report.environment.crossOriginIsolated, true);
    assert.equal(report.frameworks.length, 2);
    assert.equal(first.savedBaselinePath, baselinePath);
    assert.equal(first.writtenPath, null);

    const webuiMeta = report.frameworks.find((fw) => fw.id === "webui-light");
    assert.equal(webuiMeta?.frameworkSource, "workspace-src");

    for (const fw of report.frameworks) {
      const entry = report.summary[fw.id];
      assert.ok(entry, `missing summary for ${fw.id}`);
      assert.ok(entry.bundleBytes > 0, `${fw.id} bundleBytes > 0`);

      for (const caseId of DOM_OPS_CASE_IDS) {
        const m = entry.cases[caseId];
        assert.ok(
          typeof m?.jsMs === "number" && m.jsMs > 0,
          `${fw.id}.${caseId}.jsMs should be > 0`,
        );
        assert.ok(
          typeof m?.paintMs === "number" && m.paintMs >= m.jsMs,
          `${fw.id}.${caseId}.paintMs should be >= jsMs`,
        );
      }

      assert.equal(
        entry.cases.swap1k.focusPreserved,
        true,
        `${fw.id}.swap1k should preserve focus via moveBefore`,
      );
      assert.ok(
        typeof entry.cases.interrupted8Times.urgentMaxDelayMs === "number"
          && entry.cases.interrupted8Times.urgentMaxDelayMs > 0,
        `${fw.id}.interrupted8Times.urgentMaxDelayMs should be > 0`,
      );
      assert.ok(
        entry.memory.heapAfterUpdate10kMB > entry.memory.heapBaselineMB,
        `${fw.id} heapAfterUpdate10kMB should exceed baseline`,
      );
      assert.ok(
        entry.memory.heapAfterClear10kMB < entry.memory.heapAfterUpdate10kMB,
        `${fw.id} heapAfterClear10kMB should drop after clearing 10k rows`,
      );
    }

    // Verify --compare round-trip in fast --js-only --reuse-browser mode
    const compared = await runDomOpsBenchmark({
      cases: ["swap1k", "small4"],
      comparePath: baselinePath,
      frameworks: ["webui-light", "vanilla"],
      headless: true,
      includeMemory: false,
      jsOnly: true,
      outputPath: null,
      quick: true,
      reuseBrowser: true,
      rounds: 1,
      saveBaselinePath: null,
      write: false,
    });
    assert.ok(compared.report.comparison, "comparison should be attached");
    assert.deepEqual(
      compared.report.comparison.modeMismatches.map((m) => m.key),
      ["jsOnly", "reuseBrowser"],
    );
    assert.equal(compared.report.summary["webui-light"].cases.swap1k.paintMs, null);
    assert.deepEqual(compared.report.comparison.sharedCaseIds, ["swap1k", "small4"]);
    assert.match(compared.terminalText, /Baseline Comparison for 'webui-light'/u);
    assert.match(compared.terminalText, /WARNING: Measurement mode mismatch vs baseline/u);
    assert.match(compared.terminalText, /Top Hill-Climb Targets/u);
    assert.doesNotMatch(compared.terminalText, /End-to-End Commit \+ Paint/u);
  } finally {
    await rm(tmp, { force: true, recursive: true });
  }
});
