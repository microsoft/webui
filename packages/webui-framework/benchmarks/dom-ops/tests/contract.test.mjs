// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import { resolve } from "node:path";
import test from "node:test";
import {
  aggregateResults,
  compareReports,
  computeHillClimbTargets,
  computeIqr,
  computeMedian,
  findModeMismatches,
  formatTerminalReport,
  loadBaselineReport,
  writeDomOpsReport,
} from "../report.mjs";
import { DOM_OPS_REPORT_SCHEMA } from "../shared/contract.mjs";
import { buildDeepChain, buildRichItems, buildRows } from "../shared/data.mjs";

test("data generators are deterministic and produce valid structures", () => {
  const a = buildRows(5, 1, 1337);
  const b = buildRows(5, 1, 1337);
  assert.deepEqual(a, b);
  assert.equal(a.length, 5);
  assert.equal(a[0].id, 1);
  assert.equal(a[4].id, 5);
  assert.equal(a[0].selected, false);

  const rich = buildRichItems(3, 100, 4242);
  assert.equal(rich.length, 3);
  assert.equal(rich[0].id, 100);
  assert.match(rich[0].title, /^Item #100:/u);

  const chain = buildDeepChain(5);
  let depth = 0;
  let cur = chain[0];
  while (cur) {
    depth += 1;
    if (cur.isLeaf) {
      assert.equal(cur.children.length, 0);
      break;
    }
    assert.equal(cur.children.length, 1);
    cur = cur.children[0];
  }
  assert.equal(depth, 5);
});

test("aggregateResults, hill-climb ranking, and baseline comparison render webui/vanilla gaps", async () => {
  assert.equal(computeMedian([30, 10, 20]), 20);
  assert.equal(computeMedian([10, 20, 30, 40]), 25);
  assert.equal(computeIqr([10, 20, 30, 40]), 15);

  const frameworks = [
    {
      id: "webui-light",
      label: "WebUI (Light DOM)",
      version: "3.6.1",
      bundleBytes: 42_000,
      concurrencyModel: "microtask-batched",
    },
    {
      id: "vanilla",
      label: "Vanilla DOM",
      version: null,
      bundleBytes: 4_200,
      concurrencyModel: "direct-sync",
    },
  ];
  const makeReport = (webuiClearMs, webuiSwapMs, webuiHeapDelta, jsOnly = false) => {
    const rawRounds = [
      {
        frameworkId: "webui-light",
        round: 1,
        cases: {
          clear10k: { jsMs: webuiClearMs, paintMs: jsOnly ? null : webuiClearMs + 5 },
          swap1k: { jsMs: webuiSwapMs, paintMs: jsOnly ? null : webuiSwapMs + 8, focusPreserved: true },
        },
        memory: {
          heapBaselineMB: 2,
          heapAfterUpdate10kMB: 2 + webuiHeapDelta,
          heapUpdate10kDeltaMB: webuiHeapDelta,
          heapAfterClear10kMB: 2.02,
          heapClear10kDeltaMB: 0.02,
        },
      },
      {
        frameworkId: "vanilla",
        round: 1,
        cases: {
          clear10k: { jsMs: 4, paintMs: jsOnly ? null : 10 },
          swap1k: { jsMs: 0.4, paintMs: jsOnly ? null : 8.4, focusPreserved: true },
        },
        memory: {
          heapBaselineMB: 1.5,
          heapAfterUpdate10kMB: 3.5,
          heapUpdate10kDeltaMB: 2.0,
          heapAfterClear10kMB: 1.51,
          heapClear10kDeltaMB: 0.01,
        },
      },
    ];
    const caseIds = ["clear10k", "swap1k"];
    return {
      schema: DOM_OPS_REPORT_SCHEMA,
      generatedAt: "2026-01-01T00:00:00.000Z",
      durationMs: 2_500,
      config: { rounds: 1, includeMemory: true, jsOnly, reuseBrowser: jsOnly },
      environment: { crossOriginIsolated: true, browserVersion: "160.0", gitSha: "abc123456789" },
      caseIds,
      frameworks,
      summary: aggregateResults({ frameworks, caseIds, rawRounds }),
      rawRounds,
    };
  };

  const baselineReport = makeReport(20, 0.8, 6.0);
  const currentReport = makeReport(10, 0.6, 4.0);

  const targets = computeHillClimbTargets(currentReport);
  assert.equal(targets[0].caseId, "clear10k");
  assert.equal(targets[0].overhead, 2.5);
  assert.equal(targets[1].caseId, "swap1k");
  assert.ok(Math.abs(targets[1].overhead - 1.5) < 1e-12);

  const tmp = await mkdtemp(resolve(os.tmpdir(), "dom-ops-baseline-"));
  try {
    const baseFile = resolve(tmp, "baseline.json");
    await writeDomOpsReport(baselineReport, baseFile);
    const loaded = await loadBaselineReport(baseFile);
    currentReport.comparison = compareReports(
      currentReport,
      loaded.report,
      loaded.baselinePath,
    );
    assert.deepEqual(currentReport.comparison.modeMismatches, []);
    assert.equal(currentReport.comparison.frameworks["webui-light"].cases.clear10k.js.delta, -10);
    assert.equal(currentReport.comparison.frameworks["webui-light"].cases.clear10k.js.pctChange, -50);
    assert.equal(currentReport.comparison.vanillaGapShift.clear10k.baselineRatio, 5);
    assert.equal(currentReport.comparison.vanillaGapShift.clear10k.currentRatio, 2.5);

    const text = formatTerminalReport(currentReport);
    assert.match(text, /webui \/ vanilla/u);
    assert.match(text, /2\.50x/u);
    assert.match(text, /End-to-End Commit \+ Paint/u);
    assert.match(text, /Top Hill-Climb Targets/u);
    assert.match(text, /Baseline Comparison for 'webui-light'/u);
    assert.match(text, /5\.00x -> 2\.50x/u);
    assert.match(text, /-50\.0%/u);
    assert.doesNotMatch(text, /WARNING: Measurement mode mismatch/u);

    const fastReport = makeReport(10, 0.6, 4.0, true);
    fastReport.config.quick = true;
    fastReport.config.headless = false;
    const mismatches = findModeMismatches(fastReport.config, baselineReport.config);
    assert.deepEqual(
      mismatches.map((m) => m.key),
      ["quick", "jsOnly", "reuseBrowser", "headless"],
    );
    fastReport.comparison = compareReports(fastReport, loaded.report, loaded.baselinePath);
    assert.deepEqual(fastReport.comparison.modeMismatches, mismatches);
    const jsOnlyText = formatTerminalReport(fastReport);
    assert.match(jsOnlyText, /\[js-only\]/u);
    assert.doesNotMatch(jsOnlyText, /End-to-End Commit \+ Paint/u);
    assert.match(jsOnlyText, /WARNING: Measurement mode mismatch vs baseline/u);
    assert.match(
      jsOnlyText,
      /quick: false -> true, jsOnly: false -> true, reuseBrowser: false -> true, headless: true -> false/u,
    );
  } finally {
    await rm(tmp, { force: true, recursive: true });
  }
});
