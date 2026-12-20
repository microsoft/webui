// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { readFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import {
  buildMetricDelta,
  computeIqr,
  computeMedian,
  fmtMb,
  fmtMs,
  fmtOverhead,
  fmtPctChange,
  fmtSignedMb,
  fmtSignedMs,
  renderAsciiTable,
  safeOverhead,
  writeJsonReport,
} from "../lib/index.mjs";
import {
  COMPATIBLE_REPORT_SCHEMAS,
  MEMORY_METRIC_IDS,
} from "./shared/contract.mjs";

const here = dirname(fileURLToPath(import.meta.url));

export { computeIqr, computeMedian };

export function aggregateResults({ frameworks, caseIds, rawRounds }) {
  const summary = {};

  for (const fw of frameworks) {
    const fwRounds = rawRounds.filter((r) => r.frameworkId === fw.id);
    const cases = {};

    for (const caseId of caseIds) {
      const jsValues = [];
      const paintValues = [];
      const urgentMaxValues = [];
      const focusFlags = [];

      for (const round of fwRounds) {
        const entry = round.cases?.[caseId];
        if (!entry) continue;
        if (Number.isFinite(entry.jsMs)) jsValues.push(entry.jsMs);
        if (Number.isFinite(entry.paintMs)) paintValues.push(entry.paintMs);
        if (Number.isFinite(entry.urgentMaxDelayMs)) {
          urgentMaxValues.push(entry.urgentMaxDelayMs);
        }
        if (typeof entry.focusPreserved === "boolean") {
          focusFlags.push(entry.focusPreserved);
        }
      }

      cases[caseId] = {
        jsMs: computeMedian(jsValues),
        jsIqrMs: computeIqr(jsValues),
        paintMs: computeMedian(paintValues),
        paintIqrMs: computeIqr(paintValues),
        ...(urgentMaxValues.length > 0
          ? { urgentMaxDelayMs: computeMedian(urgentMaxValues) }
          : {}),
        ...(focusFlags.length > 0
          ? { focusPreserved: focusFlags.every(Boolean) }
          : {}),
        rounds: jsValues.length,
      };
    }

    const memMetric = (field) =>
      computeMedian(
        fwRounds
          .map((r) => r.memory?.[field])
          .filter((v) => typeof v === "number" && Number.isFinite(v)),
      );

    summary[fw.id] = {
      id: fw.id,
      label: fw.label,
      version: fw.version ?? null,
      bundleBytes: fw.bundleBytes ?? null,
      concurrencyModel: fw.concurrencyModel,
      cases,
      memory: {
        heapBaselineMB: memMetric("heapBaselineMB"),
        heapAfterUpdate10kMB: memMetric("heapAfterUpdate10kMB"),
        heapUpdate10kDeltaMB: memMetric("heapUpdate10kDeltaMB"),
        heapAfterClear10kMB: memMetric("heapAfterClear10kMB"),
        heapClear10kDeltaMB: memMetric("heapClear10kDeltaMB"),
      },
    };
  }

  return summary;
}

export async function loadBaselineReport(filePath) {
  const resolvedPath = resolve(filePath);
  let raw;
  try {
    raw = await readFile(resolvedPath, "utf8");
  } catch (error) {
    throw new Error(
      `Could not read baseline report '${resolvedPath}': ${
        error instanceof Error ? error.message : String(error)
      }`,
      { cause: error },
    );
  }

  let parsed;
  try {
    parsed = JSON.parse(raw);
  } catch (error) {
    throw new Error(
      `Baseline report '${resolvedPath}' is not valid JSON: ${
        error instanceof Error ? error.message : String(error)
      }`,
      { cause: error },
    );
  }

  if (
    !parsed
    || typeof parsed !== "object"
    || !parsed.summary
    || typeof parsed.summary !== "object"
    || !Array.isArray(parsed.caseIds)
  ) {
    throw new Error(
      `Baseline report '${resolvedPath}' is missing required 'summary' or 'caseIds' fields`,
    );
  }

  if (
    parsed.schema !== undefined
    && !COMPATIBLE_REPORT_SCHEMAS.includes(parsed.schema)
  ) {
    throw new Error(
      `Unsupported baseline report schema '${parsed.schema}' in '${resolvedPath}'`,
    );
  }

  return { baselinePath: resolvedPath, report: parsed };
}

const COMPARISON_MODE_DEFAULTS = Object.freeze([
  ["quick", false],
  ["jsOnly", false],
  ["reuseBrowser", false],
  ["headless", true],
]);

export function findModeMismatches(currentConfig = {}, baselineConfig = {}) {
  const mismatches = [];
  for (const [key, fallback] of COMPARISON_MODE_DEFAULTS) {
    const baseline = typeof baselineConfig?.[key] === "boolean"
      ? baselineConfig[key]
      : fallback;
    const current = typeof currentConfig?.[key] === "boolean"
      ? currentConfig[key]
      : fallback;
    if (baseline !== current) {
      mismatches.push({ key, baseline, current });
    }
  }
  return mismatches;
}

export function compareReports(currentReport, baselineReport, baselinePath = null) {
  const modeMismatches = findModeMismatches(
    currentReport.config,
    baselineReport.config,
  );
  const currentFwIds = currentReport.frameworks.map((fw) => fw.id);
  const sharedFwIds = currentFwIds.filter((id) =>
    Object.prototype.hasOwnProperty.call(baselineReport.summary ?? {}, id),
  );
  const sharedCaseIds = currentReport.caseIds.filter((id) =>
    (baselineReport.caseIds ?? []).includes(id),
  );

  const frameworks = {};
  for (const fwId of sharedFwIds) {
    const curFw = currentReport.summary[fwId];
    const baseFw = baselineReport.summary[fwId];
    const cases = {};

    for (const caseId of sharedCaseIds) {
      const curCase = curFw?.cases?.[caseId];
      const baseCase = baseFw?.cases?.[caseId];
      const js = buildMetricDelta(baseCase?.jsMs, curCase?.jsMs);
      const paint = buildMetricDelta(baseCase?.paintMs, curCase?.paintMs);
      cases[caseId] = { js, paint };
    }

    const memory = {};
    for (const metricId of MEMORY_METRIC_IDS) {
      memory[metricId] = buildMetricDelta(
        baseFw?.memory?.[metricId],
        curFw?.memory?.[metricId],
      );
    }

    frameworks[fwId] = {
      cases,
      memory,
      bundleBytes: buildMetricDelta(baseFw?.bundleBytes, curFw?.bundleBytes),
    };
  }

  // Track webui-light / vanilla overhead ratio shift when both exist in both reports.
  let vanillaGapShift = null;
  if (
    sharedFwIds.includes("webui-light")
    && sharedFwIds.includes("vanilla")
  ) {
    vanillaGapShift = {};
    for (const caseId of sharedCaseIds) {
      const baselineRatio = safeOverhead(
        baselineReport.summary["webui-light"]?.cases?.[caseId]?.jsMs,
        baselineReport.summary.vanilla?.cases?.[caseId]?.jsMs,
      );
      const currentRatio = safeOverhead(
        currentReport.summary["webui-light"]?.cases?.[caseId]?.jsMs,
        currentReport.summary.vanilla?.cases?.[caseId]?.jsMs,
      );
      vanillaGapShift[caseId] = { baselineRatio, currentRatio };
    }
  }

  return {
    baselinePath,
    baselineGeneratedAt: baselineReport.generatedAt ?? null,
    baselineGitSha: baselineReport.environment?.gitSha ?? null,
    modeMismatches,
    sharedFwIds,
    sharedCaseIds,
    frameworks,
    vanillaGapShift,
  };
}

export function computeHillClimbTargets(report) {
  const webuiCases = report.summary?.["webui-light"]?.cases;
  const vanillaCases = report.summary?.vanilla?.cases;
  if (!webuiCases || !vanillaCases) return [];

  const targets = [];
  for (const caseId of report.caseIds) {
    const webuiMs = webuiCases[caseId]?.jsMs;
    const vanillaMs = vanillaCases[caseId]?.jsMs;
    const overhead = safeOverhead(webuiMs, vanillaMs);
    if (overhead === null) continue;
    targets.push({
      caseId,
      webuiMs,
      vanillaMs,
      overhead,
      deltaMs: webuiMs - vanillaMs,
    });
  }

  targets.sort((a, b) => b.overhead - a.overhead || b.deltaMs - a.deltaMs);
  return targets;
}

export function formatTerminalReport(report) {
  const frameworks = report.frameworks;
  const fwIds = frameworks.map((fw) => fw.id);
  const hasWebui = fwIds.includes("webui-light");
  const hasVanilla = fwIds.includes("vanilla");
  const showVanillaGap = hasWebui && hasVanilla;

  const sections = [];
  const isolationLabel = report.config.reuseBrowser
    ? "shared-browser fresh-context"
    : "fresh-browser";
  const modeLabel = report.config.jsOnly ? " [js-only]" : "";
  sections.push(
    `WebUI DOM-Ops Hill-Climb Benchmark — ${report.config.rounds} interleaved ${isolationLabel} round(s)${modeLabel}`,
  );
  const metaParts = [
    `COOP/COEP crossOriginIsolated: ${report.environment.crossOriginIsolated ? "yes (~5us timer)" : "no"}`,
    `Chromium: ${report.environment.browserVersion ?? "unknown"}`,
  ];
  if (report.environment.gitSha) {
    metaParts.push(`git: ${report.environment.gitSha}`);
  }
  if (typeof report.durationMs === "number") {
    metaParts.push(`wall: ${(report.durationMs / 1000).toFixed(1)}s`);
  }
  sections.push(metaParts.join(" | "));
  sections.push("");

  // Section 1: JS Commit Time (ms, lower is better)
  const timingHeaders = [
    "Operation",
    ...fwIds,
    ...(showVanillaGap ? ["webui / vanilla", "delta (ms)"] : []),
  ];
  const timingAlign = [
    "left",
    ...fwIds.map(() => "right"),
    ...(showVanillaGap ? ["right", "right"] : []),
  ];
  const jsRows = report.caseIds.map((caseId) => {
    const row = [caseId];
    for (const fwId of fwIds) {
      row.push(fmtMs(report.summary[fwId]?.cases?.[caseId]?.jsMs));
    }
    if (showVanillaGap) {
      const w = report.summary["webui-light"]?.cases?.[caseId]?.jsMs;
      const v = report.summary.vanilla?.cases?.[caseId]?.jsMs;
      row.push(fmtOverhead(w, v));
      row.push(
        typeof w === "number" && typeof v === "number" ? fmtSignedMs(w - v) : "—",
      );
    }
    return row;
  });

  sections.push(
    "1) DOM Commit Time — jsMs (median ms, lower is better; 1.00x = vanilla parity):",
  );
  sections.push(renderAsciiTable(timingHeaders, jsRows, timingAlign));
  sections.push("");

  // Section 2: End-to-End Commit + Layout + Paint Time (ms, lower is better)
  if (!report.config.jsOnly) {
    const paintRows = report.caseIds.map((caseId) => {
      const row = [caseId];
      for (const fwId of fwIds) {
        row.push(fmtMs(report.summary[fwId]?.cases?.[caseId]?.paintMs));
      }
      if (showVanillaGap) {
        const w = report.summary["webui-light"]?.cases?.[caseId]?.paintMs;
        const v = report.summary.vanilla?.cases?.[caseId]?.paintMs;
        row.push(fmtOverhead(w, v));
        row.push(
          typeof w === "number" && typeof v === "number" ? fmtSignedMs(w - v) : "—",
        );
      }
      return row;
    });

    sections.push("2) End-to-End Commit + Paint — paintMs (median ms, lower is better):");
    sections.push(renderAsciiTable(timingHeaders, paintRows, timingAlign));
    sections.push("");
  }

  // Section 3: Concurrency & Swap Fidelity
  const extraRows = [];
  if (report.caseIds.includes("interrupted8Times")) {
    const row = [
      "interrupted8Times: urgentMaxDelayMs",
      ...fwIds.map((fwId) =>
        fmtMs(report.summary[fwId]?.cases?.interrupted8Times?.urgentMaxDelayMs),
      ),
    ];
    if (showVanillaGap) {
      const w = report.summary["webui-light"]?.cases?.interrupted8Times?.urgentMaxDelayMs;
      const v = report.summary.vanilla?.cases?.interrupted8Times?.urgentMaxDelayMs;
      row.push(fmtOverhead(w, v));
      row.push(
        typeof w === "number" && typeof v === "number" ? fmtSignedMs(w - v) : "—",
      );
    }
    extraRows.push(row);
  }
  if (report.caseIds.includes("swap1k")) {
    const row = [
      "swap1k: focusPreserved",
      ...fwIds.map((fwId) => {
        const flag = report.summary[fwId]?.cases?.swap1k?.focusPreserved;
        return flag === true ? "yes" : flag === false ? "no" : "—";
      }),
    ];
    if (showVanillaGap) {
      row.push("—", "—");
    }
    extraRows.push(row);
  }
  if (extraRows.length > 0) {
    sections.push("3) Responsiveness & Swap Fidelity:");
    sections.push(
      renderAsciiTable(
        ["Check", ...fwIds, ...(showVanillaGap ? ["webui / vanilla", "delta (ms)"] : [])],
        extraRows,
        timingAlign,
      ),
    );
    sections.push("");
  }

  // Section 4: Memory (3x forced CDP GC) & Bundle size
  if (report.config.includeMemory) {
    const memMetricSpecs = [
      ["heapBaselineMB (empty mount)", "heapBaselineMB"],
      ["heapAfterUpdate10kMB (retained)", "heapAfterUpdate10kMB"],
      ["heapUpdate10kDeltaMB (vs baseline)", "heapUpdate10kDeltaMB"],
      ["heapAfterClear10kMB (retained)", "heapAfterClear10kMB"],
      ["heapClear10kDeltaMB (leak check)", "heapClear10kDeltaMB"],
    ];
    const memRows = memMetricSpecs.map(([label, key]) => {
      const row = [
        label,
        ...fwIds.map((id) => fmtMb(report.summary[id]?.memory?.[key])),
      ];
      if (showVanillaGap) {
        const w = report.summary["webui-light"]?.memory?.[key];
        const v = report.summary.vanilla?.memory?.[key];
        row.push(fmtOverhead(w, v));
        row.push(
          typeof w === "number" && typeof v === "number" ? fmtSignedMb(w - v) : "—",
        );
      }
      return row;
    });

    const bundleRow = [
      "Production bundle (KB)",
      ...fwIds.map((id) => {
        const b = report.summary[id]?.bundleBytes;
        return typeof b === "number" ? `${(b / 1024).toFixed(1)} KB` : "—";
      }),
    ];
    if (showVanillaGap) {
      const w = report.summary["webui-light"]?.bundleBytes;
      const v = report.summary.vanilla?.bundleBytes;
      bundleRow.push(fmtOverhead(w, v));
      bundleRow.push(
        typeof w === "number" && typeof v === "number"
          ? `${w >= v ? "+" : ""}${((w - v) / 1024).toFixed(1)} KB`
          : "—",
      );
    }
    memRows.push(bundleRow);

    sections.push("4) V8 JS Heap (CDP 3x forced GC) & Bundle Size:");
    sections.push(
      renderAsciiTable(
        ["Metric", ...fwIds, ...(showVanillaGap ? ["webui / vanilla", "delta"] : [])],
        memRows,
        timingAlign,
      ),
    );
    sections.push("");
  }

  // Section 5: Ranked Hill-Climb Targets
  if (showVanillaGap) {
    const targets = computeHillClimbTargets(report).slice(0, 10);
    if (targets.length > 0) {
      const targetRows = targets.map((t, index) => [
        `#${index + 1}`,
        t.caseId,
        fmtMs(t.webuiMs),
        fmtMs(t.vanillaMs),
        `${t.overhead.toFixed(2)}x`,
        fmtSignedMs(t.deltaMs),
      ]);
      sections.push("5) Top Hill-Climb Targets (ranked by webui-light / vanilla jsMs overhead):");
      sections.push(
        renderAsciiTable(
          ["Rank", "Operation", "webui-light", "vanilla", "webui / vanilla", "delta (ms)"],
          targetRows,
          ["right", "left", "right", "right", "right", "right"],
        ),
      );
      sections.push("");
    }
  }

  // Section 6: Baseline Comparison (--compare / --baseline)
  if (report.comparison) {
    const cmp = report.comparison;
    const focusFw = cmp.sharedFwIds.includes("webui-light")
      ? "webui-light"
      : cmp.sharedFwIds[0];
    if (focusFw) {
      const fwCmp = cmp.frameworks[focusFw];
      const hasGapShift = cmp.vanillaGapShift !== null && focusFw === "webui-light";
      const cmpHeaders = [
        "Operation",
        "baseline jsMs",
        "current jsMs",
        "delta (ms)",
        "change",
        "paint change",
        ...(hasGapShift ? ["webui/vanilla (base -> cur)"] : []),
      ];
      const cmpAlign = [
        "left",
        "right",
        "right",
        "right",
        "right",
        "right",
        ...(hasGapShift ? ["right"] : []),
      ];
      const cmpRows = cmp.sharedCaseIds.map((caseId) => {
        const js = fwCmp.cases[caseId]?.js;
        const paint = fwCmp.cases[caseId]?.paint;
        const row = [
          caseId,
          fmtMs(js?.baseline),
          fmtMs(js?.current),
          fmtSignedMs(js?.delta),
          fmtPctChange(js?.pctChange),
          fmtPctChange(paint?.pctChange),
        ];
        if (hasGapShift) {
          const shift = cmp.vanillaGapShift[caseId];
          const bStr = shift?.baselineRatio != null ? `${shift.baselineRatio.toFixed(2)}x` : "—";
          const cStr = shift?.currentRatio != null ? `${shift.currentRatio.toFixed(2)}x` : "—";
          row.push(`${bStr} -> ${cStr}`);
        }
        return row;
      });

      const baseLabel = cmp.baselinePath ?? "baseline";
      sections.push(`6) Baseline Comparison for '${focusFw}' (vs ${baseLabel}):`);
      if (Array.isArray(cmp.modeMismatches) && cmp.modeMismatches.length > 0) {
        const diffSummary = cmp.modeMismatches
          .map((m) => `${m.key}: ${m.baseline} -> ${m.current}`)
          .join(", ");
        sections.push(
          `WARNING: Measurement mode mismatch vs baseline (${diffSummary}).`,
        );
        sections.push(
          "         Deltas are not apples-to-apples; save and compare baselines with identical mode flags.",
        );
      }
      sections.push(renderAsciiTable(cmpHeaders, cmpRows, cmpAlign));

      const heapDeltaCmp = fwCmp.memory?.heapUpdate10kDeltaMB;
      const bundleCmp = fwCmp.bundleBytes;
      const summaryLines = [];
      if (heapDeltaCmp) {
        summaryLines.push(
          `heapUpdate10kDeltaMB: ${fmtMb(heapDeltaCmp.baseline)} -> ${fmtMb(heapDeltaCmp.current)} (${fmtSignedMb(heapDeltaCmp.delta)}, ${fmtPctChange(heapDeltaCmp.pctChange)})`,
        );
      }
      if (bundleCmp) {
        summaryLines.push(
          `bundle: ${(bundleCmp.baseline / 1024).toFixed(1)} KB -> ${(bundleCmp.current / 1024).toFixed(1)} KB (${bundleCmp.delta >= 0 ? "+" : ""}${(bundleCmp.delta / 1024).toFixed(1)} KB)`,
        );
      }
      if (summaryLines.length > 0) {
        sections.push(summaryLines.join(" | "));
      }
      sections.push("");
    }
  }

  return sections.join("\n");
}

export function defaultDomOpsReportPath(quick = false) {
  const stamp = new Date().toISOString().replaceAll(":", "-").replace(/\..*$/u, "");
  const suffix = quick ? "quick" : "run";
  return resolve(here, "results", `dom-ops-${suffix}-${stamp}.json`);
}

export function writeDomOpsReport(report, outputPath) {
  return writeJsonReport(report, outputPath);
}
