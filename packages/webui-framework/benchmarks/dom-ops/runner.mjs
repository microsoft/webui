// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import os from "node:os";
import process from "node:process";
import {
  CHROMIUM_BENCH_ARGS,
  collectForcedGcHeapMB,
  loadChromium,
  readGitShortSha,
  roundOrder,
  startStaticServer,
  withIsolatedBenchPage,
} from "../lib/index.mjs";
import {
  buildDomOpsApps,
  resolveFrameworkSpecs,
} from "./build.mjs";
import {
  aggregateResults,
  compareReports,
  defaultDomOpsReportPath,
  formatTerminalReport,
  loadBaselineReport,
  writeDomOpsReport,
} from "./report.mjs";
import {
  DOM_OPS_CASES,
  DOM_OPS_REPORT_SCHEMA,
} from "./shared/contract.mjs";

async function runFrameworkRound({
  chromium,
  sharedBrowser,
  framework,
  cases,
  serverUrl,
  headless,
  quick,
  jsOnly,
  includeMemory,
  roundIndex,
  orderIndex,
}) {
  return withIsolatedBenchPage(
    { chromium, headless, sharedBrowser },
    async ({ browserVersion, cdpSession, page, pageErrors }) => {
      await page.goto(`${serverUrl}/${framework.id}/index.html`, {
        waitUntil: "load",
        timeout: 30_000,
      });

      await page.waitForFunction(
        () => globalThis.__DOM_OPS_READY__ === true
          && typeof globalThis.__DOM_OPS_DRIVER__?.runCaseInPage === "function",
        undefined,
        { timeout: 30_000 },
      );

      const crossOriginIsolated = await page.evaluate(
        () => globalThis.crossOriginIsolated === true,
      );
      if (!crossOriginIsolated) {
        throw new Error(
          `Page for '${framework.id}' is not crossOriginIsolated (COOP/COEP headers missing)`,
        );
      }

      if (!headless) {
        await page.bringToFront();
      }

      const caseResults = {};
      for (const caseDef of cases) {
        const effectiveConfig = {
          jsOnly,
          warmup: quick ? caseDef.quickWarmup : caseDef.warmup,
          samples: quick ? caseDef.quickSamples : caseDef.samples,
          jsBatchSize: quick
            ? Math.min(10, caseDef.jsBatchSize)
            : caseDef.jsBatchSize,
        };
        const result = await page.evaluate(
          ({ caseId, cfg }) =>
            globalThis.__DOM_OPS_DRIVER__.runCaseInPage(caseId, cfg),
          { caseId: caseDef.id, cfg: effectiveConfig },
        );
        caseResults[caseDef.id] = result;
      }

      let memory = null;
      if (includeMemory) {
        await page.evaluate(() =>
          globalThis.__DOM_OPS_DRIVER__.prepareMemoryPhaseInPage("baseline"),
        );
        const heapBaselineMB = await collectForcedGcHeapMB(cdpSession, 3);

        await page.evaluate(() =>
          globalThis.__DOM_OPS_DRIVER__.prepareMemoryPhaseInPage("afterUpdate10k"),
        );
        const heapAfterUpdate10kMB = await collectForcedGcHeapMB(cdpSession, 3);

        await page.evaluate(() =>
          globalThis.__DOM_OPS_DRIVER__.prepareMemoryPhaseInPage("afterClear10k"),
        );
        const heapAfterClear10kMB = await collectForcedGcHeapMB(cdpSession, 3);

        memory = {
          heapBaselineMB,
          heapAfterUpdate10kMB,
          heapUpdate10kDeltaMB: heapAfterUpdate10kMB - heapBaselineMB,
          heapAfterClear10kMB,
          heapClear10kDeltaMB: heapAfterClear10kMB - heapBaselineMB,
        };
      }

      if (pageErrors.length > 0) {
        throw new Error(
          `Page errors during '${framework.id}' round ${roundIndex + 1}: ${pageErrors.join("; ")}`,
        );
      }

      return {
        browserVersion,
        crossOriginIsolated,
        roundResult: {
          frameworkId: framework.id,
          round: roundIndex + 1,
          order: orderIndex + 1,
          cases: caseResults,
          memory,
        },
      };
    },
  );
}

export async function runDomOpsBenchmark(options) {
  const startedAt = Date.now();
  const jsOnly = Boolean(options.jsOnly);
  const reuseBrowser = Boolean(options.reuseBrowser);
  const caseById = new Map(DOM_OPS_CASES.map((item) => [item.id, item]));
  const selectedCases = options.cases.map((id) => {
    const def = caseById.get(id);
    if (!def) {
      throw new RangeError(
        `Unknown case '${id}'. Available cases: ${DOM_OPS_CASES.map((c) => c.id).join(", ")}`,
      );
    }
    return def;
  });

  const frameworkSpecs = resolveFrameworkSpecs(options.frameworks);

  // Fail fast if --compare / --baseline points to an invalid or missing file.
  let loadedBaseline = null;
  if (options.comparePath) {
    loadedBaseline = await loadBaselineReport(options.comparePath);
  }

  const progress = options.progress ?? (() => {});
  const chromium = loadChromium();

  progress(
    `Building ${frameworkSpecs.length} local production bundle(s): ${
      frameworkSpecs.map((fw) => fw.id).join(", ")
    }...`,
  );
  const built = await buildDomOpsApps(frameworkSpecs);

  const enrichedFrameworks = frameworkSpecs.map((fw) => ({
    ...fw,
    bundleBytes: built.artifacts[fw.id]?.bundleBytes ?? null,
    frameworkSource: built.artifacts[fw.id]?.frameworkSource ?? null,
    version: built.artifacts[fw.id]?.version ?? null,
  }));

  const server = await startStaticServer(built.distDir);
  let sharedBrowser = null;
  const rawRounds = [];
  let browserVersion = null;
  let crossOriginIsolated = false;

  try {
    if (reuseBrowser) {
      sharedBrowser = await chromium.launch({
        args: CHROMIUM_BENCH_ARGS,
        headless: options.headless,
      });
    }
    for (let round = 0; round < options.rounds; round += 1) {
      const order = roundOrder(enrichedFrameworks, round);
      progress(
        `Round ${round + 1}/${options.rounds} order: ${
          order.map((fw) => fw.id).join(" -> ")
        }`,
      );
      for (let orderIdx = 0; orderIdx < order.length; orderIdx += 1) {
        const fw = order[orderIdx];
        const modeTags = [
          `${selectedCases.length} cases`,
          ...(jsOnly ? ["js-only"] : []),
          ...(options.includeMemory ? ["CDP heap"] : []),
        ].join(" + ");
        progress(
          `  [round ${round + 1}/${options.rounds}] running ${fw.id} (${modeTags})...`,
        );
        const outcome = await runFrameworkRound({
          chromium,
          sharedBrowser,
          framework: fw,
          cases: selectedCases,
          serverUrl: server.url,
          headless: options.headless,
          quick: options.quick,
          jsOnly,
          includeMemory: options.includeMemory,
          roundIndex: round,
          orderIndex: orderIdx,
        });
        browserVersion ??= outcome.browserVersion;
        crossOriginIsolated = outcome.crossOriginIsolated;
        rawRounds.push(outcome.roundResult);
      }
    }
  } finally {
    if (sharedBrowser) {
      await sharedBrowser.close();
    }
    await server.stop();
  }

  const caseIds = selectedCases.map((c) => c.id);
  const summary = aggregateResults({
    frameworks: enrichedFrameworks,
    caseIds,
    rawRounds,
  });

  const report = {
    schema: DOM_OPS_REPORT_SCHEMA,
    generatedAt: new Date().toISOString(),
    durationMs: Date.now() - startedAt,
    config: {
      rounds: options.rounds,
      quick: options.quick,
      jsOnly,
      reuseBrowser,
      headless: options.headless,
      includeMemory: options.includeMemory,
      caseCount: caseIds.length,
    },
    environment: {
      browserVersion,
      crossOriginIsolated,
      gitSha: readGitShortSha(),
      nodeVersion: process.version,
      platform: process.platform,
      arch: process.arch,
      cpuModel: os.cpus()[0]?.model ?? "unknown",
      cpuCount: os.cpus().length,
    },
    caseIds,
    frameworks: enrichedFrameworks,
    summary,
    rawRounds,
  };

  if (loadedBaseline) {
    report.comparison = compareReports(
      report,
      loadedBaseline.report,
      loadedBaseline.baselinePath,
    );
  }

  let savedBaselinePath = null;
  if (options.saveBaselinePath) {
    savedBaselinePath = await writeDomOpsReport(report, options.saveBaselinePath);
  }

  let writtenPath = null;
  if (options.outputPath) {
    writtenPath = await writeDomOpsReport(report, options.outputPath);
  } else if (options.write !== false && !options.saveBaselinePath) {
    const outPath = defaultDomOpsReportPath(options.quick);
    writtenPath = await writeDomOpsReport(report, outPath);
  }

  return {
    report,
    savedBaselinePath,
    terminalText: formatTerminalReport(report),
    writtenPath,
  };
}
