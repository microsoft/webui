// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { resolve } from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";
import { runDomOpsBenchmark } from "./runner.mjs";
import {
  BUILTIN_FRAMEWORKS,
  DEFAULT_FRAMEWORK_IDS,
  DOM_OPS_CASE_IDS,
} from "./shared/contract.mjs";

export function formatHelp() {
  return [
    "Usage: cargo xtask bench dom-ops [-- <options>]",
    "       pnpm --filter @microsoft/webui-framework bench:dom-ops -- [options]",
    "",
    "DOM-ops & reconciliation hill-climb harness (webui-light vs Vanilla DOM reference).",
    "Compiles webui-light directly against local workspace packages/webui-framework/src/.",
    "",
    "Options:",
    "  --frameworks <list>         Comma-separated framework IDs",
    `                              Default: ${DEFAULT_FRAMEWORK_IDS.join(",")}`,
    `                              Available: ${BUILTIN_FRAMEWORKS.map((f) => f.id).join(",")}`,
    "  --cases <list>              Comma-separated case IDs (default: all 19 cases)",
    "  --rounds <n>                Interleaved rounds (default: 3; quick/fast: 1)",
    "  --quick                     1 round with minimal warmups/samples (includes paint & heap)",
    "  --js-only                   Skip layout/paint rAF waits (5-10x faster for JS hill-climbing)",
    "  --reuse-browser             Reuse one Chromium process with fresh isolated contexts",
    "  --fast                      Shorthand for --quick --js-only --reuse-browser --no-memory",
    "  --headed                    Run Chromium in headed mode (default: headless)",
    "  --no-memory                 Skip 3x CDP GC heap measurement phases",
    "  --save-baseline <path>      Save JSON report as a reusable baseline for --compare",
    "  --compare <path>            Compare current run against a saved baseline JSON report",
    "  --baseline <path>           Alias for --compare <path>",
    "  --output <file>             Write JSON report to an explicit path",
    "  --no-write                  Do not write default JSON report file to disk",
    "  --json                      Print JSON report instead of terminal tables",
    "  --help, -h                  Show this help message",
    "",
    `Available cases (${DOM_OPS_CASE_IDS.length}):`,
    `  ${DOM_OPS_CASE_IDS.join(", ")}`,
  ].join("\n");
}

function parseList(value, flagName) {
  const parts = String(value ?? "")
    .split(/[\s,]+/u)
    .map((item) => item.trim())
    .filter((item) => item.length > 0);
  if (parts.length === 0) {
    throw new RangeError(`${flagName} requires at least one value`);
  }
  return parts;
}

function parseNonEmptyPath(value, flagName) {
  const trimmed = String(value ?? "").trim();
  if (trimmed.length === 0) {
    throw new RangeError(`${flagName} requires a non-empty file path`);
  }
  return trimmed;
}

export function parseDomOpsArgs(argv) {
  let frameworks = null;
  let cases = null;
  let rounds = null;
  let quick = false;
  let jsOnly = false;
  let reuseBrowser = false;
  let headless = true;
  let includeMemory = true;
  let saveBaselinePath = null;
  let comparePath = null;
  let outputPath = null;
  let write = true;
  let json = false;
  let help = false;

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--") continue;
    const nextValue = () => {
      if (i + 1 >= argv.length) {
        throw new RangeError(`Missing value for ${arg}`);
      }
      i += 1;
      return argv[i];
    };

    if (arg === "--help" || arg === "-h") {
      help = true;
    } else if (arg === "--frameworks") {
      frameworks = parseList(nextValue(), "--frameworks");
    } else if (arg.startsWith("--frameworks=")) {
      frameworks = parseList(arg.slice("--frameworks=".length), "--frameworks");
    } else if (arg === "--cases") {
      cases = parseList(nextValue(), "--cases");
    } else if (arg.startsWith("--cases=")) {
      cases = parseList(arg.slice("--cases=".length), "--cases");
    } else if (arg === "--rounds") {
      rounds = Number(nextValue());
    } else if (arg.startsWith("--rounds=")) {
      rounds = Number(arg.slice("--rounds=".length));
    } else if (arg === "--quick") {
      quick = true;
    } else if (arg === "--js-only") {
      jsOnly = true;
    } else if (arg === "--reuse-browser") {
      reuseBrowser = true;
    } else if (arg === "--fast") {
      quick = true;
      jsOnly = true;
      reuseBrowser = true;
      includeMemory = false;
    } else if (arg === "--headed") {
      headless = false;
    } else if (arg === "--headless") {
      headless = true;
    } else if (arg === "--no-memory") {
      includeMemory = false;
    } else if (arg === "--save-baseline") {
      saveBaselinePath = parseNonEmptyPath(nextValue(), "--save-baseline");
    } else if (arg.startsWith("--save-baseline=")) {
      saveBaselinePath = parseNonEmptyPath(
        arg.slice("--save-baseline=".length),
        "--save-baseline",
      );
    } else if (arg === "--compare" || arg === "--baseline") {
      if (comparePath !== null) {
        throw new RangeError("Specify at most one of --compare or --baseline");
      }
      comparePath = parseNonEmptyPath(nextValue(), arg);
    } else if (arg.startsWith("--compare=")) {
      if (comparePath !== null) {
        throw new RangeError("Specify at most one of --compare or --baseline");
      }
      comparePath = parseNonEmptyPath(arg.slice("--compare=".length), "--compare");
    } else if (arg.startsWith("--baseline=")) {
      if (comparePath !== null) {
        throw new RangeError("Specify at most one of --compare or --baseline");
      }
      comparePath = parseNonEmptyPath(arg.slice("--baseline=".length), "--baseline");
    } else if (arg === "--output") {
      outputPath = parseNonEmptyPath(nextValue(), "--output");
    } else if (arg.startsWith("--output=")) {
      outputPath = parseNonEmptyPath(arg.slice("--output=".length), "--output");
    } else if (arg === "--no-write") {
      write = false;
    } else if (arg === "--json") {
      json = true;
    } else {
      throw new RangeError(`Unknown option '${arg}'. Run with --help for usage.`);
    }
  }

  const effectiveRounds = rounds ?? (quick ? 1 : 3);
  if (!Number.isInteger(effectiveRounds) || effectiveRounds <= 0) {
    throw new RangeError("--rounds must be a positive integer");
  }

  if (!write && (saveBaselinePath !== null || outputPath !== null)) {
    throw new RangeError(
      "--no-write cannot be combined with --save-baseline or --output",
    );
  }

  return Object.freeze({
    cases: Object.freeze(cases ?? [...DOM_OPS_CASE_IDS]),
    comparePath,
    frameworks: Object.freeze(frameworks ?? [...DEFAULT_FRAMEWORK_IDS]),
    headless,
    help,
    includeMemory,
    jsOnly,
    json,
    outputPath,
    quick,
    reuseBrowser,
    rounds: effectiveRounds,
    saveBaselinePath,
    write,
  });
}

function isDirectEntry() {
  if (!process.argv[1]) return false;
  const self = resolve(fileURLToPath(import.meta.url));
  const entry = resolve(process.argv[1]);
  return process.platform === "win32"
    ? self.toLowerCase() === entry.toLowerCase()
    : self === entry;
}

async function main() {
  const options = parseDomOpsArgs(process.argv.slice(2));
  if (options.help) {
    process.stdout.write(`${formatHelp()}\n`);
    return;
  }

  const { report, savedBaselinePath, terminalText, writtenPath } = await runDomOpsBenchmark({
    ...options,
    progress: options.json
      ? () => {}
      : (line) => process.stderr.write(`${line}\n`),
  });

  if (options.json) {
    process.stdout.write(`${JSON.stringify(report, null, 2)}\n`);
  } else {
    process.stdout.write(`\n${terminalText}\n`);
    if (savedBaselinePath) {
      process.stdout.write(`Baseline saved to: ${savedBaselinePath}\n`);
    }
    if (writtenPath) {
      process.stdout.write(`JSON report written to: ${writtenPath}\n`);
    }
  }
}

if (isDirectEntry()) {
  main().catch((error) => {
    process.stderr.write(
      `dom-ops benchmark failed: ${error instanceof Error ? error.stack ?? error.message : String(error)}\n`,
    );
    process.exitCode = 1;
  });
}
