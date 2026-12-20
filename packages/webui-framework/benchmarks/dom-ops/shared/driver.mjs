// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import {
  DEEP_TREE_DEPTH,
  INTERRUPT_COUNT,
  RICH_VIEW_ROW_COUNT,
} from "./contract.mjs";
import { buildRichItems, buildRows } from "./data.mjs";

function median(values) {
  if (values.length === 0) return null;
  const sorted = values.slice().sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 === 1
    ? sorted[mid]
    : (sorted[mid - 1] + sorted[mid]) / 2;
}

function nextMacrotask() {
  return new Promise((resolve) => {
    const channel = new MessageChannel();
    channel.port1.onmessage = () => {
      channel.port1.close();
      channel.port2.close();
      resolve();
    };
    channel.port2.postMessage(null);
  });
}

// Waits for the browser to complete style, layout, and paint for the pending frame.
function afterPaint() {
  return new Promise((resolve) => {
    requestAnimationFrame(() => {
      const channel = new MessageChannel();
      channel.port1.onmessage = () => {
        channel.port1.close();
        channel.port2.close();
        resolve();
      };
      channel.port2.postMessage(null);
    });
  });
}

function assertCondition(condition, message) {
  if (!condition) {
    throw new Error(`DOM postcondition failed: ${message}`);
  }
}

function getSurface(app) {
  const root = app.getRoot();
  const surface = root.querySelector("[data-bench-surface]");
  assertCondition(surface !== null, "missing [data-bench-surface]");
  return { root, surface };
}

function getListRows(surface) {
  const tbody = surface.querySelector("[data-bench-list]");
  assertCondition(tbody !== null, "missing [data-bench-list]");
  return tbody.querySelectorAll("tr.bench-row[data-row-id]");
}

function assertRowAt(trElements, index, expectedRow, label) {
  const tr = trElements[index];
  assertCondition(tr !== undefined, `${label}: missing row at index ${index}`);
  const actualId = tr.getAttribute("data-row-id");
  assertCondition(
    actualId === String(expectedRow.id),
    `${label}: row[${index}] data-row-id expected ${expectedRow.id}, got ${actualId}`,
  );
  const link = tr.querySelector(".row-link");
  assertCondition(link !== null, `${label}: row[${index}] missing .row-link`);
  const actualText = link.textContent?.trim();
  assertCondition(
    actualText === expectedRow.label,
    `${label}: row[${index}] label expected "${expectedRow.label}", got "${actualText}"`,
  );
  const actualSelected = tr.hasAttribute("data-selected");
  assertCondition(
    actualSelected === Boolean(expectedRow.selected),
    `${label}: row[${index}] data-selected expected ${Boolean(expectedRow.selected)}, got ${actualSelected}`,
  );
}

function assertRowsSample(surface, expectedRows, label) {
  const trs = getListRows(surface);
  assertCondition(
    trs.length === expectedRows.length,
    `${label}: expected ${expectedRows.length} rows, got ${trs.length}`,
  );
  if (expectedRows.length === 0) return trs;
  const indices = new Set([
    0,
    Math.floor(expectedRows.length / 2),
    expectedRows.length - 1,
  ]);
  for (const idx of indices) {
    assertRowAt(trs, idx, expectedRows[idx], label);
  }
  return trs;
}

function measureDeepAncestorCount(surface) {
  const leaf = surface.querySelector("[data-bench-deep] [data-deep-leaf]");
  assertCondition(leaf !== null, "deep200: missing [data-deep-leaf]");
  let count = 0;
  let cursor = leaf.parentElement;
  while (cursor !== null && !cursor.hasAttribute("data-bench-deep")) {
    if (cursor.classList.contains("deep-node")) {
      count += 1;
    }
    cursor = cursor.parentElement;
  }
  return { count, leaf };
}

function activeElementInRoot(root) {
  if (root && root.nodeType === 11 && "host" in root) {
    return root.activeElement;
  }
  let active = document.activeElement;
  while (active?.shadowRoot?.activeElement) {
    active = active.shadowRoot.activeElement;
  }
  return active;
}

function settle(jsOnly) {
  return jsOnly ? nextMacrotask() : afterPaint();
}

function updateSmallCase(size) {
  return async (app, caseConfig) => {
    const jsOnly = Boolean(caseConfig.jsOnly);
    const { surface } = getSurface(app);
    let currentRows = buildRows(size, 1, 9000 + size);
    await app.setRows(currentRows);
    await settle(jsOnly);

    const warmup = caseConfig.warmup;
    const samples = caseConfig.samples;
    const batchSize = caseConfig.jsBatchSize;

    // Warmup
    for (let w = 0; w < warmup; w += 1) {
      currentRows = currentRows.map((row) => ({
        ...row,
        label: `${row.label} w${w}`,
      }));
      await app.setRows(currentRows);
    }
    await settle(jsOnly);

    // Pre-build batched JS sequences so fixture allocation is outside timing.
    const jsSamples = [];
    const paintSamples = [];

    for (let s = 0; s < samples; s += 1) {
      const batch = [];
      let base = buildRows(size, 1, 10_000 + s * 100 + size);
      await app.setRows(base);
      await settle(jsOnly);

      for (let b = 0; b < batchSize; b += 1) {
        base = base.map((row) => ({
          ...row,
          label: `${row.label} !`,
        }));
        batch.push(base);
      }

      const t0 = performance.now();
      for (let b = 0; b < batchSize; b += 1) {
        await app.setRows(batch[b]);
      }
      const jsTotalMs = performance.now() - t0;
      jsSamples.push(jsTotalMs / batchSize);

      const finalExpected = batch[batch.length - 1];
      assertRowsSample(surface, finalExpected, `small${size}`);

      if (!jsOnly) {
        // Single-op paint sample
        await afterPaint();
        const paintRows = finalExpected.map((row) => ({
          ...row,
          label: `${row.label} p`,
        }));
        const tp0 = performance.now();
        await app.setRows(paintRows);
        await afterPaint();
        paintSamples.push(performance.now() - tp0);
        assertRowsSample(surface, paintRows, `small${size}:paint`);
      }
    }

    await app.setRows([]);
    await settle(jsOnly);
    return {
      jsMs: median(jsSamples),
      paintMs: jsOnly ? null : median(paintSamples),
      jsSamples,
      paintSamples,
      verified: true,
    };
  };
}

async function runSimpleListCase(app, caseConfig, hooks) {
  const jsOnly = Boolean(caseConfig.jsOnly);
  const { surface } = getSurface(app);
  const totalRuns = caseConfig.warmup + caseConfig.samples;
  const jsSamples = [];
  const paintSamples = [];
  let extra = {};

  for (let run = 0; run < totalRuns; run += 1) {
    const isMeasured = run >= caseConfig.warmup;
    const context = await hooks.setup(run, surface);
    await settle(jsOnly);

    const t0 = performance.now();
    await hooks.execute(context);
    const jsMs = performance.now() - t0;
    let paintMs = null;
    if (!jsOnly) {
      await afterPaint();
      paintMs = performance.now() - t0;
    }

    const verifyExtra = hooks.verify(context, surface) ?? {};
    if (isMeasured) {
      jsSamples.push(jsMs);
      if (paintMs !== null) paintSamples.push(paintMs);
      extra = { ...extra, ...verifyExtra };
    }
  }

  await app.setRows([]);
  await settle(jsOnly);

  return {
    jsMs: median(jsSamples),
    paintMs: jsOnly ? null : median(paintSamples),
    jsSamples,
    paintSamples,
    verified: true,
    ...extra,
  };
}

const CASE_RUNNERS = Object.freeze({
  async create10k(app, cfg) {
    return runSimpleListCase(app, cfg, {
      async setup(run) {
        await app.setRows([]);
        return { rows: buildRows(10_000, run * 10_000 + 1, 1001) };
      },
      execute({ rows }) {
        return app.setRows(rows);
      },
      verify({ rows }, surface) {
        assertRowsSample(surface, rows, "create10k");
      },
    });
  },

  async update1RowOf10k(app, cfg) {
    const jsOnly = Boolean(cfg.jsOnly);
    const { surface } = getSurface(app);
    let rows = buildRows(10_000, 1, 2001);
    await app.setRows(rows);
    await settle(jsOnly);

    const totalRuns = cfg.warmup + cfg.samples;
    const jsSamples = [];
    const paintSamples = [];

    for (let run = 0; run < totalRuns; run += 1) {
      const beforeTrs = getListRows(surface);
      const beforeFirst = beforeTrs[0];
      const beforeTarget = beforeTrs[5000];
      const beforeLast = beforeTrs[9999];

      const nextRows = rows.slice();
      nextRows[5000] = {
        ...rows[5000],
        label: `${rows[5000].label} u${run}`,
      };

      const t0 = performance.now();
      await app.setRows(nextRows);
      const jsMs = performance.now() - t0;
      let paintMs = null;
      if (!jsOnly) {
        await afterPaint();
        paintMs = performance.now() - t0;
      }

      const afterTrs = assertRowsSample(surface, nextRows, "update1RowOf10k");
      assertCondition(
        afterTrs[0] === beforeFirst
          && afterTrs[5000] === beforeTarget
          && afterTrs[9999] === beforeLast,
        "update1RowOf10k: DOM node identity changed for keyed rows",
      );
      rows = nextRows;

      if (run >= cfg.warmup) {
        jsSamples.push(jsMs);
        if (paintMs !== null) paintSamples.push(paintMs);
      }
    }

    await app.setRows([]);
    await settle(jsOnly);
    return {
      jsMs: median(jsSamples),
      paintMs: jsOnly ? null : median(paintSamples),
      jsSamples,
      paintSamples,
      verified: true,
    };
  },

  async updateAll10k(app, cfg) {
    const jsOnly = Boolean(cfg.jsOnly);
    const { surface } = getSurface(app);
    let rows = buildRows(10_000, 1, 3001);
    await app.setRows(rows);
    await settle(jsOnly);

    const totalRuns = cfg.warmup + cfg.samples;
    const jsSamples = [];
    const paintSamples = [];

    for (let run = 0; run < totalRuns; run += 1) {
      const beforeTrs = getListRows(surface);
      const beforeFirst = beforeTrs[0];
      const beforeMid = beforeTrs[5000];
      const beforeLast = beforeTrs[9999];

      const nextRows = rows.map((row) => ({
        ...row,
        label: `${row.label} !!!`,
      }));

      const t0 = performance.now();
      await app.setRows(nextRows);
      const jsMs = performance.now() - t0;
      let paintMs = null;
      if (!jsOnly) {
        await afterPaint();
        paintMs = performance.now() - t0;
      }

      const afterTrs = assertRowsSample(surface, nextRows, "updateAll10k");
      assertCondition(
        afterTrs[0] === beforeFirst
          && afterTrs[5000] === beforeMid
          && afterTrs[9999] === beforeLast,
        "updateAll10k: DOM node identity changed for keyed rows",
      );
      rows = nextRows;

      if (run >= cfg.warmup) {
        jsSamples.push(jsMs);
        if (paintMs !== null) paintSamples.push(paintMs);
      }
    }

    await app.setRows([]);
    await settle(jsOnly);
    return {
      jsMs: median(jsSamples),
      paintMs: jsOnly ? null : median(paintSamples),
      jsSamples,
      paintSamples,
      verified: true,
    };
  },

  async updateParent10k(app, cfg) {
    const jsOnly = Boolean(cfg.jsOnly);
    const { surface } = getSurface(app);
    const rows = buildRows(10_000, 1, 4001);
    await app.setRows(rows);
    await settle(jsOnly);

    const totalRuns = cfg.warmup + cfg.samples;
    const jsSamples = [];
    const paintSamples = [];

    for (let run = 0; run < totalRuns; run += 1) {
      const beforeTrs = getListRows(surface);
      const beforeFirst = beforeTrs[0];
      const beforeLast = beforeTrs[9999];
      const nextTick = run + 1;
      const nextHeader = `DOM Ops Benchmark #${nextTick}`;

      const t0 = performance.now();
      await app.setParentTick(nextTick, nextHeader);
      const jsMs = performance.now() - t0;
      let paintMs = null;
      if (!jsOnly) {
        await afterPaint();
        paintMs = performance.now() - t0;
      }

      const tickEl = surface.querySelector("[data-bench-tick]");
      const titleEl = surface.querySelector("[data-bench-title]");
      assertCondition(
        tickEl?.textContent?.trim() === String(nextTick),
        `updateParent10k: tick expected ${nextTick}, got ${tickEl?.textContent}`,
      );
      assertCondition(
        titleEl?.textContent?.trim() === nextHeader,
        `updateParent10k: title expected "${nextHeader}", got "${titleEl?.textContent}"`,
      );
      const afterTrs = getListRows(surface);
      assertCondition(
        afterTrs.length === 10_000
          && afterTrs[0] === beforeFirst
          && afterTrs[9999] === beforeLast,
        "updateParent10k: 10,000 child rows were unexpectedly recreated",
      );

      if (run >= cfg.warmup) {
        jsSamples.push(jsMs);
        if (paintMs !== null) paintSamples.push(paintMs);
      }
    }

    await app.setRows([]);
    await settle(jsOnly);
    return {
      jsMs: median(jsSamples),
      paintMs: jsOnly ? null : median(paintSamples),
      jsSamples,
      paintSamples,
      verified: true,
    };
  },

  async clear10k(app, cfg) {
    return runSimpleListCase(app, cfg, {
      async setup(run) {
        const rows = buildRows(10_000, run * 10_000 + 1, 5001);
        await app.setRows(rows);
        return {};
      },
      execute() {
        return app.setRows([]);
      },
      verify(_, surface) {
        assertRowsSample(surface, [], "clear10k");
      },
    });
  },

  async clear1k(app, cfg) {
    return runSimpleListCase(app, cfg, {
      async setup(run) {
        const rows = buildRows(1_000, run * 1_000 + 1, 6001);
        await app.setRows(rows);
        return {};
      },
      execute() {
        return app.setRows([]);
      },
      verify(_, surface) {
        assertRowsSample(surface, [], "clear1k");
      },
    });
  },

  async swap1k(app, cfg) {
    const jsOnly = Boolean(cfg.jsOnly);
    const { root, surface } = getSurface(app);
    let rows = buildRows(1_000, 1, 7001);
    await app.setRows(rows);
    await settle(jsOnly);

    const totalRuns = cfg.warmup + cfg.samples;
    const jsSamples = [];
    const paintSamples = [];
    let focusPreservedCount = 0;

    for (let run = 0; run < totalRuns; run += 1) {
      const beforeTrs = getListRows(surface);
      const beforeRow1 = beforeTrs[1];
      const beforeRow998 = beforeTrs[998];
      const focusTarget = beforeRow1.querySelector(".row-link");
      assertCondition(focusTarget !== null, "swap1k: missing .row-link at index 1");
      focusTarget.focus();

      const nextRows = rows.slice();
      nextRows[1] = rows[998];
      nextRows[998] = rows[1];

      const t0 = performance.now();
      await app.setRows(nextRows);
      const jsMs = performance.now() - t0;
      let paintMs = null;
      if (!jsOnly) {
        await afterPaint();
        paintMs = performance.now() - t0;
      }

      const afterTrs = getListRows(surface);
      assertCondition(
        afterTrs.length === 1_000,
        `swap1k: expected 1000 rows, got ${afterTrs.length}`,
      );
      assertRowAt(afterTrs, 1, nextRows[1], "swap1k");
      assertRowAt(afterTrs, 998, nextRows[998], "swap1k");
      assertCondition(
        afterTrs[998] === beforeRow1 && afterTrs[1] === beforeRow998,
        "swap1k: DOM node identity was NOT preserved across keyed swap",
      );

      const focusPreserved = activeElementInRoot(root) === focusTarget;
      rows = nextRows;

      if (run >= cfg.warmup) {
        jsSamples.push(jsMs);
        if (paintMs !== null) paintSamples.push(paintMs);
        if (focusPreserved) focusPreservedCount += 1;
      }
    }

    await app.setRows([]);
    await settle(jsOnly);
    return {
      jsMs: median(jsSamples),
      paintMs: jsOnly ? null : median(paintSamples),
      jsSamples,
      paintSamples,
      verified: true,
      domIdentityPreserved: true,
      focusPreserved: focusPreservedCount === cfg.samples,
    };
  },

  async replace1k(app, cfg) {
    return runSimpleListCase(app, cfg, {
      async setup(run) {
        const initial = buildRows(1_000, run * 2_000 + 1, 8001);
        await app.setRows(initial);
        const replacement = buildRows(1_000, run * 2_000 + 1_001, 8002);
        return { replacement };
      },
      execute({ replacement }) {
        return app.setRows(replacement);
      },
      verify({ replacement }, surface) {
        assertRowsSample(surface, replacement, "replace1k");
      },
    });
  },

  async append1k(app, cfg) {
    return runSimpleListCase(app, cfg, {
      async setup(run, surface) {
        const base = buildRows(1_000, run * 2_000 + 1, 8101);
        await app.setRows(base);
        const trs = getListRows(surface);
        const tail = buildRows(1_000, run * 2_000 + 1_001, 8102);
        return {
          beforeFirst: trs[0],
          beforeLast: trs[999],
          combined: [...base, ...tail],
        };
      },
      execute({ combined }) {
        return app.setRows(combined);
      },
      verify({ beforeFirst, beforeLast, combined }, surface) {
        const afterTrs = assertRowsSample(surface, combined, "append1k");
        assertCondition(
          afterTrs[0] === beforeFirst && afterTrs[999] === beforeLast,
          "append1k: existing rows were recreated instead of preserved",
        );
      },
    });
  },

  async prepend1k(app, cfg) {
    return runSimpleListCase(app, cfg, {
      async setup(run, surface) {
        const base = buildRows(1_000, run * 2_000 + 1, 8201);
        await app.setRows(base);
        const trs = getListRows(surface);
        const head = buildRows(1_000, run * 2_000 + 1_001, 8202);
        return {
          beforeFirst: trs[0],
          beforeLast: trs[999],
          combined: [...head, ...base],
        };
      },
      execute({ combined }) {
        return app.setRows(combined);
      },
      verify({ beforeFirst, beforeLast, combined }, surface) {
        const afterTrs = assertRowsSample(surface, combined, "prepend1k");
        assertCondition(
          afterTrs[1000] === beforeFirst && afterTrs[1999] === beforeLast,
          "prepend1k: existing rows were not preserved after prepend",
        );
      },
    });
  },

  async removeOne1k(app, cfg) {
    return runSimpleListCase(app, cfg, {
      async setup(run, surface) {
        const base = buildRows(1_000, run * 1_000 + 1, 8301);
        await app.setRows(base);
        const trs = getListRows(surface);
        const removedId = base[500].id;
        const nextRows = [...base.slice(0, 500), ...base.slice(501)];
        return {
          beforeNeighborPrev: trs[499],
          beforeNeighborNext: trs[501],
          removedId,
          nextRows,
        };
      },
      execute({ nextRows }) {
        return app.setRows(nextRows);
      },
      verify(
        { beforeNeighborPrev, beforeNeighborNext, removedId, nextRows },
        surface,
      ) {
        const afterTrs = assertRowsSample(surface, nextRows, "removeOne1k");
        assertCondition(
          afterTrs[499] === beforeNeighborPrev
            && afterTrs[500] === beforeNeighborNext,
          "removeOne1k: neighboring row DOM nodes were not preserved",
        );
        assertCondition(
          surface.querySelector(`tr[data-row-id="${removedId}"]`) === null,
          `removeOne1k: removed row ${removedId} still present in DOM`,
        );
      },
    });
  },

  async update10th1k(app, cfg) {
    const jsOnly = Boolean(cfg.jsOnly);
    const { surface } = getSurface(app);
    let rows = buildRows(1_000, 1, 8401);
    await app.setRows(rows);
    await settle(jsOnly);

    const totalRuns = cfg.warmup + cfg.samples;
    const jsSamples = [];
    const paintSamples = [];

    for (let run = 0; run < totalRuns; run += 1) {
      const beforeTrs = getListRows(surface);
      const before0 = beforeTrs[0];
      const before1 = beforeTrs[1];

      const nextRows = rows.slice();
      for (let i = 0; i < nextRows.length; i += 10) {
        nextRows[i] = { ...nextRows[i], label: `${nextRows[i].label} !` };
      }

      const t0 = performance.now();
      await app.setRows(nextRows);
      const jsMs = performance.now() - t0;
      let paintMs = null;
      if (!jsOnly) {
        await afterPaint();
        paintMs = performance.now() - t0;
      }

      const afterTrs = getListRows(surface);
      assertCondition(afterTrs.length === 1_000, "update10th1k: wrong length");
      assertRowAt(afterTrs, 0, nextRows[0], "update10th1k");
      assertRowAt(afterTrs, 1, nextRows[1], "update10th1k");
      assertRowAt(afterTrs, 500, nextRows[500], "update10th1k");
      assertRowAt(afterTrs, 990, nextRows[990], "update10th1k");
      assertCondition(
        afterTrs[0] === before0 && afterTrs[1] === before1,
        "update10th1k: DOM node identity changed",
      );
      rows = nextRows;

      if (run >= cfg.warmup) {
        jsSamples.push(jsMs);
        if (paintMs !== null) paintSamples.push(paintMs);
      }
    }

    await app.setRows([]);
    await settle(jsOnly);
    return {
      jsMs: median(jsSamples),
      paintMs: jsOnly ? null : median(paintSamples),
      jsSamples,
      paintSamples,
      verified: true,
    };
  },

  async select1k(app, cfg) {
    const jsOnly = Boolean(cfg.jsOnly);
    const { surface } = getSurface(app);
    let rows = buildRows(1_000, 1, 8501);
    await app.setRows(rows);
    await settle(jsOnly);

    const totalRuns = cfg.warmup + cfg.samples;
    const jsSamples = [];
    const paintSamples = [];
    let selectedIndex = -1;

    for (let run = 0; run < totalRuns; run += 1) {
      const nextIndex = (500 + run * 17) % 1_000;
      const nextRows = rows.slice();
      if (selectedIndex >= 0) {
        nextRows[selectedIndex] = { ...nextRows[selectedIndex], selected: false };
      }
      nextRows[nextIndex] = { ...nextRows[nextIndex], selected: true };

      const t0 = performance.now();
      await app.setRows(nextRows);
      const jsMs = performance.now() - t0;
      let paintMs = null;
      if (!jsOnly) {
        await afterPaint();
        paintMs = performance.now() - t0;
      }

      const selectedNodes = surface.querySelectorAll(
        "tr.bench-row[data-selected]",
      );
      assertCondition(
        selectedNodes.length === 1,
        `select1k: expected 1 selected row, got ${selectedNodes.length}`,
      );
      assertCondition(
        selectedNodes[0].getAttribute("data-row-id")
          === String(nextRows[nextIndex].id),
        "select1k: wrong selected row id",
      );
      rows = nextRows;
      selectedIndex = nextIndex;

      if (run >= cfg.warmup) {
        jsSamples.push(jsMs);
        if (paintMs !== null) paintSamples.push(paintMs);
      }
    }

    await app.setRows([]);
    await settle(jsOnly);
    return {
      jsMs: median(jsSamples),
      paintMs: jsOnly ? null : median(paintSamples),
      jsSamples,
      paintSamples,
      verified: true,
    };
  },

  async deep200(app, cfg) {
    const jsOnly = Boolean(cfg.jsOnly);
    const { surface } = getSurface(app);
    await app.setRows([]);
    await app.mountDeepTree(DEEP_TREE_DEPTH);
    await settle(jsOnly);

    const { count, leaf } = measureDeepAncestorCount(surface);
    assertCondition(
      count === DEEP_TREE_DEPTH,
      `deep200: expected ${DEEP_TREE_DEPTH} nested .deep-node ancestors, got ${count}`,
    );

    let counter = 1;
    for (let w = 0; w < cfg.warmup; w += 1) {
      counter += 1;
      await app.updateDeepLeaf(counter);
    }
    await settle(jsOnly);

    const jsSamples = [];
    const paintSamples = [];
    const batchSize = cfg.jsBatchSize;

    for (let s = 0; s < cfg.samples; s += 1) {
      const t0 = performance.now();
      for (let b = 0; b < batchSize; b += 1) {
        counter += 1;
        await app.updateDeepLeaf(counter);
      }
      jsSamples.push((performance.now() - t0) / batchSize);
      assertCondition(
        leaf.textContent?.trim() === String(counter),
        `deep200: leaf expected ${counter}, got ${leaf.textContent}`,
      );

      if (!jsOnly) {
        await afterPaint();
        counter += 1;
        const tp0 = performance.now();
        await app.updateDeepLeaf(counter);
        await afterPaint();
        paintSamples.push(performance.now() - tp0);
        assertCondition(
          leaf.textContent?.trim() === String(counter),
          `deep200: paint leaf expected ${counter}, got ${leaf.textContent}`,
        );
      }
    }

    await app.unmountDeepTree();
    await settle(jsOnly);
    return {
      jsMs: median(jsSamples),
      paintMs: jsOnly ? null : median(paintSamples),
      jsSamples,
      paintSamples,
      verified: true,
      verifiedDepth: count,
    };
  },

  small2: updateSmallCase(2),
  small4: updateSmallCase(4),
  small8: updateSmallCase(8),
  small16: updateSmallCase(16),

  async interrupted8Times(app, cfg) {
    const jsOnly = Boolean(cfg.jsOnly);
    const { surface } = getSurface(app);
    await app.setRows([]);
    await app.closeRichView();
    await app.setUrgentInput("");
    await settle(jsOnly);

    const totalRuns = cfg.warmup + cfg.samples;
    const jsSamples = [];
    const paintSamples = [];
    const urgentMaxDelaySamples = [];
    const urgentMedianDelaySamples = [];

    for (let run = 0; run < totalRuns; run += 1) {
      const richItems = buildRichItems(
        RICH_VIEW_ROW_COUNT,
        run * RICH_VIEW_ROW_COUNT + 1,
        9901,
      );
      await app.closeRichView();
      await app.setUrgentInput("");
      await settle(jsOnly);

      const urgentDelays = [];
      let urgentDoneResolve;
      let urgentDoneReject;
      const urgentAllDone = new Promise((resolve, reject) => {
        urgentDoneResolve = resolve;
        urgentDoneReject = reject;
      });
      // Prevent unhandledRejection if an urgent tick fails before Promise.all awaits it.
      urgentAllDone.catch(() => {});

      const scheduleUrgentTick = (step, postedAtOverride = null) => {
        const postedAt = postedAtOverride ?? performance.now();
        const channel = new MessageChannel();
        channel.port1.onmessage = async () => {
          channel.port1.close();
          channel.port2.close();
          try {
            const expectedText = `urgent-${step}`;
            await app.setUrgentInput(expectedText);
            const committedAt = performance.now();
            urgentDelays.push(committedAt - postedAt);
            if (step < INTERRUPT_COUNT) {
              scheduleUrgentTick(step + 1);
            } else {
              urgentDoneResolve();
            }
          } catch (error) {
            urgentDoneReject(error);
          }
        };
        channel.port2.postMessage(null);
      };

      const t0 = performance.now();
      const richCommitPromise = app.openRichView(richItems);
      // Anchor urgent tick #1's arrival timestamp to t0 so synchronous frameworks
      // cannot hide their blocking mount before tick #1 is posted.
      scheduleUrgentTick(1, t0);

      const richDone = richCommitPromise.then((committedAt) => ({
        jsMs: committedAt - t0,
        paintPromise: jsOnly
          ? Promise.resolve(null)
          : afterPaint().then(() => performance.now() - t0),
      }));
      const [{ jsMs, paintPromise }] = await Promise.all([
        richDone,
        urgentAllDone,
      ]);
      const paintMs = await paintPromise;

      const cards = surface.querySelectorAll(
        "[data-bench-rich] article.rich-card[data-rich-id]",
      );
      assertCondition(
        cards.length === RICH_VIEW_ROW_COUNT,
        `interrupted8Times: expected ${RICH_VIEW_ROW_COUNT} rich cards, got ${cards.length}`,
      );
      assertCondition(
        cards[0].getAttribute("data-rich-id") === String(richItems[0].id)
          && cards[RICH_VIEW_ROW_COUNT - 1].getAttribute("data-rich-id")
            === String(richItems[RICH_VIEW_ROW_COUNT - 1].id),
        "interrupted8Times: first/last rich card IDs mismatch",
      );
      const urgentEl = surface.querySelector("[data-bench-urgent]");
      assertCondition(
        urgentEl?.textContent?.trim() === `urgent-${INTERRUPT_COUNT}`,
        `interrupted8Times: urgent input expected urgent-${INTERRUPT_COUNT}, got "${urgentEl?.textContent}"`,
      );

      if (run >= cfg.warmup) {
        jsSamples.push(jsMs);
        if (paintMs !== null) paintSamples.push(paintMs);
        urgentMaxDelaySamples.push(Math.max(...urgentDelays));
        urgentMedianDelaySamples.push(median(urgentDelays));
      }
    }

    await app.closeRichView();
    await app.setUrgentInput("");
    await settle(jsOnly);

    return {
      jsMs: median(jsSamples),
      paintMs: jsOnly ? null : median(paintSamples),
      urgentMaxDelayMs: median(urgentMaxDelaySamples),
      urgentMedianDelayMs: median(urgentMedianDelaySamples),
      jsSamples,
      paintSamples,
      urgentMaxDelaySamples,
      verified: true,
    };
  },
});

export async function runCaseInPage(caseId, caseConfig) {
  const app = globalThis.__DOM_OPS_APP__;
  if (!app) {
    throw new Error("window.__DOM_OPS_APP__ is not registered");
  }
  const runner = CASE_RUNNERS[caseId];
  if (!runner) {
    throw new Error(`Unknown benchmark case '${caseId}'`);
  }
  await nextMacrotask();
  return runner(app, caseConfig);
}

export async function prepareMemoryPhaseInPage(phase) {
  const app = globalThis.__DOM_OPS_APP__;
  if (!app) {
    throw new Error("window.__DOM_OPS_APP__ is not registered");
  }
  const { surface } = getSurface(app);
  if (phase === "baseline") {
    await app.setRows([]);
    await app.closeRichView();
    await app.unmountDeepTree();
    await afterPaint();
    return { rowCount: getListRows(surface).length };
  }
  if (phase === "afterUpdate10k") {
    const initial = buildRows(10_000, 1, 77_001);
    await app.setRows(initial);
    await afterPaint();
    const updated = initial.map((row) => ({
      ...row,
      label: `${row.label} !!!`,
    }));
    await app.setRows(updated);
    await afterPaint();
    assertRowsSample(surface, updated, "memory:afterUpdate10k");
    return { rowCount: getListRows(surface).length };
  }
  if (phase === "afterClear10k") {
    await app.setRows([]);
    await afterPaint();
    assertRowsSample(surface, [], "memory:afterClear10k");
    return { rowCount: getListRows(surface).length };
  }
  throw new Error(`Unknown memory phase '${phase}'`);
}

export function installDriver() {
  globalThis.__DOM_OPS_DRIVER__ = Object.freeze({
    prepareMemoryPhaseInPage,
    runCaseInPage,
  });
}
