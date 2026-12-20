// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

export const DOM_OPS_REPORT_SCHEMA = "webui-framework.dom-ops.v1";

export const COMPATIBLE_REPORT_SCHEMAS = Object.freeze([
  DOM_OPS_REPORT_SCHEMA,
  "webui-benchmarks.dom-ops.v1",
]);

export const BUILTIN_FRAMEWORKS = Object.freeze([
  Object.freeze({
    id: "webui-light",
    label: "WebUI (Light DOM)",
    packageName: "@microsoft/webui-framework",
    defaultEnabled: true,
    concurrencyModel: "microtask-batched",
  }),
  Object.freeze({
    id: "vanilla",
    label: "Vanilla DOM",
    packageName: null,
    defaultEnabled: true,
    concurrencyModel: "direct-sync",
  }),
]);

export const DEFAULT_FRAMEWORK_IDS = Object.freeze(
  BUILTIN_FRAMEWORKS.filter((fw) => fw.defaultEnabled).map((fw) => fw.id),
);

export const DOM_OPS_CASES = Object.freeze([
  Object.freeze({
    id: "create10k",
    category: "10k-list",
    label: "Create 10,000 rows",
    warmup: 1,
    samples: 2,
    quickWarmup: 0,
    quickSamples: 1,
    jsBatchSize: 1,
  }),
  Object.freeze({
    id: "update1RowOf10k",
    category: "10k-list",
    label: "Update 1 row of 10,000",
    warmup: 2,
    samples: 4,
    quickWarmup: 1,
    quickSamples: 1,
    jsBatchSize: 1,
  }),
  Object.freeze({
    id: "updateAll10k",
    category: "10k-list",
    label: "Update all 10,000 rows",
    warmup: 1,
    samples: 2,
    quickWarmup: 0,
    quickSamples: 1,
    jsBatchSize: 1,
  }),
  Object.freeze({
    id: "updateParent10k",
    category: "10k-list",
    label: "Update parent above 10,000 rows",
    warmup: 3,
    samples: 5,
    quickWarmup: 1,
    quickSamples: 2,
    jsBatchSize: 1,
  }),
  Object.freeze({
    id: "clear10k",
    category: "10k-list",
    label: "Clear 10,000 rows",
    warmup: 1,
    samples: 2,
    quickWarmup: 0,
    quickSamples: 1,
    jsBatchSize: 1,
  }),
  Object.freeze({
    id: "clear1k",
    category: "1k-list",
    label: "Clear 1,000 rows",
    warmup: 2,
    samples: 4,
    quickWarmup: 1,
    quickSamples: 1,
    jsBatchSize: 1,
  }),
  Object.freeze({
    id: "swap1k",
    category: "1k-list",
    label: "Swap 2 rows in 1,000 (idx 1 & 998)",
    warmup: 2,
    samples: 5,
    quickWarmup: 1,
    quickSamples: 2,
    jsBatchSize: 1,
  }),
  Object.freeze({
    id: "replace1k",
    category: "1k-list",
    label: "Replace all 1,000 rows",
    warmup: 2,
    samples: 4,
    quickWarmup: 1,
    quickSamples: 1,
    jsBatchSize: 1,
  }),
  Object.freeze({
    id: "append1k",
    category: "1k-list",
    label: "Append 1,000 rows to 1,000",
    warmup: 2,
    samples: 4,
    quickWarmup: 1,
    quickSamples: 1,
    jsBatchSize: 1,
  }),
  Object.freeze({
    id: "prepend1k",
    category: "1k-list",
    label: "Prepend 1,000 rows before 1,000",
    warmup: 2,
    samples: 4,
    quickWarmup: 1,
    quickSamples: 1,
    jsBatchSize: 1,
  }),
  Object.freeze({
    id: "removeOne1k",
    category: "1k-list",
    label: "Remove 1 row from 1,000",
    warmup: 2,
    samples: 5,
    quickWarmup: 1,
    quickSamples: 2,
    jsBatchSize: 1,
  }),
  Object.freeze({
    id: "update10th1k",
    category: "1k-list",
    label: "Update every 10th row of 1,000",
    warmup: 2,
    samples: 5,
    quickWarmup: 1,
    quickSamples: 2,
    jsBatchSize: 1,
  }),
  Object.freeze({
    id: "select1k",
    category: "1k-list",
    label: "Select 1 row in 1,000",
    warmup: 2,
    samples: 5,
    quickWarmup: 1,
    quickSamples: 2,
    jsBatchSize: 1,
  }),
  Object.freeze({
    id: "deep200",
    category: "deep-tree",
    label: "Update leaf at depth 200",
    warmup: 5,
    samples: 5,
    quickWarmup: 2,
    quickSamples: 2,
    jsBatchSize: 20,
  }),
  Object.freeze({
    id: "small2",
    category: "small-list",
    label: "Update 2-row list",
    warmup: 5,
    samples: 5,
    quickWarmup: 2,
    quickSamples: 2,
    jsBatchSize: 25,
  }),
  Object.freeze({
    id: "small4",
    category: "small-list",
    label: "Update 4-row list",
    warmup: 5,
    samples: 5,
    quickWarmup: 2,
    quickSamples: 2,
    jsBatchSize: 25,
  }),
  Object.freeze({
    id: "small8",
    category: "small-list",
    label: "Update 8-row list",
    warmup: 5,
    samples: 5,
    quickWarmup: 2,
    quickSamples: 2,
    jsBatchSize: 25,
  }),
  Object.freeze({
    id: "small16",
    category: "small-list",
    label: "Update 16-row list",
    warmup: 5,
    samples: 5,
    quickWarmup: 2,
    quickSamples: 2,
    jsBatchSize: 25,
  }),
  Object.freeze({
    id: "interrupted8Times",
    category: "concurrent",
    label: "Open 2,000-row rich view (interrupted 8x)",
    warmup: 1,
    samples: 3,
    quickWarmup: 0,
    quickSamples: 1,
    jsBatchSize: 1,
  }),
]);

export const DOM_OPS_CASE_IDS = Object.freeze(
  DOM_OPS_CASES.map((item) => item.id),
);

export const MEMORY_METRIC_IDS = Object.freeze([
  "heapBaselineMB",
  "heapAfterUpdate10kMB",
  "heapUpdate10kDeltaMB",
  "heapAfterClear10kMB",
  "heapClear10kDeltaMB",
]);

export const DEEP_TREE_DEPTH = 200;
export const RICH_VIEW_ROW_COUNT = 2_000;
export const INTERRUPT_COUNT = 8;
