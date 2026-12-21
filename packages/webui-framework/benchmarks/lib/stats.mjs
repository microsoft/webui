// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { mkdir, writeFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";

export function computeMedian(values) {
  const valid = values.filter((v) => typeof v === "number" && Number.isFinite(v));
  if (valid.length === 0) return null;
  const sorted = valid.slice().sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 === 1
    ? sorted[mid]
    : (sorted[mid - 1] + sorted[mid]) / 2;
}

export function computePercentile(values, p) {
  const valid = values.filter((v) => typeof v === "number" && Number.isFinite(v));
  if (valid.length === 0) return null;
  const sorted = valid.slice().sort((a, b) => a - b);
  const pos = (sorted.length - 1) * p;
  const base = Math.floor(pos);
  const rest = pos - base;
  if (sorted[base + 1] !== undefined) {
    return sorted[base] + rest * (sorted[base + 1] - sorted[base]);
  }
  return sorted[base];
}

export function computeIqr(values) {
  const valid = values.filter((v) => typeof v === "number" && Number.isFinite(v));
  if (valid.length < 2) return 0;
  return computePercentile(valid, 0.75) - computePercentile(valid, 0.25);
}

export function safeOverhead(targetVal, referenceVal) {
  if (
    typeof targetVal !== "number"
    || typeof referenceVal !== "number"
    || !Number.isFinite(targetVal)
    || !Number.isFinite(referenceVal)
    || targetVal < 0
    || referenceVal <= 0
  ) {
    return null;
  }
  return targetVal / referenceVal;
}

export function buildMetricDelta(baseline, current) {
  if (
    typeof baseline !== "number"
    || typeof current !== "number"
    || !Number.isFinite(baseline)
    || !Number.isFinite(current)
  ) {
    return null;
  }
  const delta = current - baseline;
  const pctChange = baseline !== 0 ? (delta / baseline) * 100 : null;
  const speedup = baseline > 0 && current > 0 ? baseline / current : null;
  return { baseline, current, delta, pctChange, speedup };
}

export function fmtMs(value) {
  if (typeof value !== "number" || !Number.isFinite(value)) return "—";
  if (Math.abs(value) < 0.1) return `${value.toFixed(4)}`;
  if (Math.abs(value) < 10) return `${value.toFixed(2)}`;
  return `${value.toFixed(1)}`;
}

export function fmtSignedMs(value) {
  if (typeof value !== "number" || !Number.isFinite(value)) return "—";
  const sign = value > 0 ? "+" : "";
  return `${sign}${fmtMs(value)}`;
}

export function fmtMb(value) {
  if (typeof value !== "number" || !Number.isFinite(value)) return "—";
  return `${value.toFixed(2)} MB`;
}

export function fmtSignedMb(value) {
  if (typeof value !== "number" || !Number.isFinite(value)) return "—";
  const sign = value > 0 ? "+" : "";
  return `${sign}${value.toFixed(2)} MB`;
}

export function fmtOverhead(targetVal, referenceVal) {
  const ratio = safeOverhead(targetVal, referenceVal);
  if (ratio === null) return "—";
  return `${ratio.toFixed(2)}x`;
}

export function fmtPctChange(pct) {
  if (typeof pct !== "number" || !Number.isFinite(pct)) return "—";
  const sign = pct > 0 ? "+" : "";
  return `${sign}${pct.toFixed(1)}%`;
}

export function renderAsciiTable(headers, rows, alignments = []) {
  const widths = headers.map((h, col) =>
    Math.max(
      h.length,
      ...rows.map((row) => String(row[col] ?? "").length),
    ),
  );
  const pad = (text, col) => {
    const str = String(text ?? "");
    return alignments[col] === "right"
      ? str.padStart(widths[col])
      : str.padEnd(widths[col]);
  };
  const sep = widths.map((w) => "-".repeat(w)).join("-+-");
  const lines = [
    headers.map((h, col) => pad(h, col)).join(" | "),
    sep,
    ...rows.map((row) => row.map((cell, col) => pad(cell, col)).join(" | ")),
  ];
  return lines.join("\n");
}

export async function writeJsonReport(report, outputPath) {
  const resolvedPath = resolve(outputPath);
  await mkdir(dirname(resolvedPath), { recursive: true });
  await writeFile(resolvedPath, `${JSON.stringify(report, null, 2)}\n`, "utf8");
  return resolvedPath;
}
