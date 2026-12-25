// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import assert from "node:assert/strict";
import test from "node:test";
import { resolveFrameworkSpecs } from "../build.mjs";
import { formatHelp, parseDomOpsArgs } from "../cli.mjs";
import {
  DEFAULT_FRAMEWORK_IDS,
  DOM_OPS_CASE_IDS,
} from "../shared/contract.mjs";

test("parseDomOpsArgs returns defaults with 3 rounds, webui-light+vanilla, and all 19 cases", () => {
  const opts = parseDomOpsArgs([]);
  assert.equal(opts.rounds, 3);
  assert.equal(opts.quick, false);
  assert.equal(opts.jsOnly, false);
  assert.equal(opts.reuseBrowser, false);
  assert.equal(opts.headless, true);
  assert.equal(opts.includeMemory, true);
  assert.equal(opts.write, true);
  assert.equal(opts.json, false);
  assert.equal(opts.saveBaselinePath, null);
  assert.equal(opts.comparePath, null);
  assert.equal(opts.outputPath, null);
  assert.deepEqual(opts.frameworks, DEFAULT_FRAMEWORK_IDS);
  assert.deepEqual(opts.frameworks, ["webui-light", "vanilla"]);
  assert.deepEqual(opts.cases, DOM_OPS_CASE_IDS);
  assert.equal(opts.cases.length, 19);
});

test("parseDomOpsArgs supports quick mode, filters, baseline flags, and output flags", () => {
  const opts = parseDomOpsArgs([
    "--",
    "--quick",
    "--headed",
    "--no-memory",
    "--json",
    "--frameworks",
    "webui-light",
    "--cases=create10k,swap1k,deep200",
    "--save-baseline",
    "results/base.json",
    "--compare=results/prev.json",
    "--output",
    "results/custom.json",
  ]);
  assert.equal(opts.rounds, 1);
  assert.equal(opts.quick, true);
  assert.equal(opts.headless, false);
  assert.equal(opts.includeMemory, false);
  assert.equal(opts.write, true);
  assert.equal(opts.json, true);
  assert.equal(opts.saveBaselinePath, "results/base.json");
  assert.equal(opts.comparePath, "results/prev.json");
  assert.equal(opts.outputPath, "results/custom.json");
  assert.deepEqual(opts.frameworks, ["webui-light"]);
  assert.deepEqual(opts.cases, ["create10k", "swap1k", "deep200"]);
});

test("parseDomOpsArgs supports --fast, --js-only, and --reuse-browser modes", () => {
  const fast = parseDomOpsArgs(["--fast"]);
  assert.equal(fast.quick, true);
  assert.equal(fast.jsOnly, true);
  assert.equal(fast.reuseBrowser, true);
  assert.equal(fast.includeMemory, false);
  assert.equal(fast.rounds, 1);

  const custom = parseDomOpsArgs(["--js-only", "--reuse-browser", "--rounds", "2"]);
  assert.equal(custom.quick, false);
  assert.equal(custom.jsOnly, true);
  assert.equal(custom.reuseBrowser, true);
  assert.equal(custom.includeMemory, true);
  assert.equal(custom.rounds, 2);
});

test("parseDomOpsArgs accepts --baseline as an alias for --compare", () => {
  const optsA = parseDomOpsArgs(["--baseline", "results/ref.json", "--no-write"]);
  assert.equal(optsA.comparePath, "results/ref.json");
  assert.equal(optsA.write, false);

  const optsB = parseDomOpsArgs(["--baseline=results/ref2.json"]);
  assert.equal(optsB.comparePath, "results/ref2.json");
});

test("parseDomOpsArgs rejects invalid flags, rounds, and conflicting options", () => {
  assert.throws(() => parseDomOpsArgs(["--unknown-flag"]), /Unknown option/u);
  assert.throws(() => parseDomOpsArgs(["--rounds", "0"]), /positive integer/u);
  assert.throws(() => parseDomOpsArgs(["--rounds", "abc"]), /positive integer/u);
  assert.throws(
    () => parseDomOpsArgs(["--save-baseline", "a.json", "--no-write"]),
    /cannot be combined/u,
  );
  assert.throws(
    () => parseDomOpsArgs(["--output", "a.json", "--no-write"]),
    /cannot be combined/u,
  );
  assert.throws(
    () => parseDomOpsArgs(["--compare", "a.json", "--baseline", "b.json"]),
    /at most one/u,
  );
  assert.throws(
    () => parseDomOpsArgs(["--compare"]),
    /Missing value/u,
  );
});

test("resolveFrameworkSpecs deduplicates built-ins and rejects unknown frameworks", () => {
  const specs = resolveFrameworkSpecs(["webui-light", "vanilla", "webui-light"]);
  assert.deepEqual(
    specs.map((fw) => fw.id),
    ["webui-light", "vanilla"],
  );
  assert.throws(
    () => resolveFrameworkSpecs(["react"]),
    /Unknown framework/u,
  );
});

test("formatHelp lists CLI options and all 19 benchmark cases", () => {
  const help = formatHelp();
  assert.match(help, /--save-baseline/u);
  assert.match(help, /--compare/u);
  assert.match(help, /--baseline/u);
  for (const caseId of DOM_OPS_CASE_IDS) {
    assert.ok(help.includes(caseId), `help should mention ${caseId}`);
  }
});
