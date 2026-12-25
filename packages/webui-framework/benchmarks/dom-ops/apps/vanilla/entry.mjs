// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { installDriver } from "../../shared/driver.mjs";

const mount = document.getElementById("bench-root");

mount.innerHTML = `
  <div class="bench-surface" data-bench-surface>
    <header class="bench-header">
      <h1 class="bench-title" data-bench-title>DOM Ops Benchmark</h1>
      <span class="bench-tick" data-bench-tick>0</span>
      <span class="bench-urgent" data-bench-urgent></span>
    </header>
    <table class="bench-table">
      <tbody data-bench-list></tbody>
    </table>
    <section class="bench-deep" data-bench-deep></section>
    <section class="bench-rich" data-bench-rich></section>
  </div>
`;

const titleEl = mount.querySelector("[data-bench-title]");
const tickEl = mount.querySelector("[data-bench-tick]");
const urgentEl = mount.querySelector("[data-bench-urgent]");
const tbody = mount.querySelector("[data-bench-list]");
const deepSection = mount.querySelector("[data-bench-deep]");
const richSection = mount.querySelector("[data-bench-rich]");

const rowTemplate = document.createElement("template");
rowTemplate.innerHTML =
  '<tr class="bench-row"><td class="col-id"></td><td class="col-label"><a class="row-link" tabindex="0"></a></td><td class="col-action"><button type="button" class="row-remove">x</button></td></tr>';

const richTemplate = document.createElement("template");
richTemplate.innerHTML =
  '<article class="rich-card"><header class="rich-head"><h3 class="rich-title"></h3><span class="rich-badge"></span></header><p class="rich-summary"></p><footer class="rich-meta"><span></span><span></span><span></span></footer></article>';

const hasMoveBefore = typeof Element.prototype.moveBefore === "function";

function moveNode(parent, node, before) {
  if (hasMoveBefore && node.parentNode === parent) {
    parent.moveBefore(node, before);
  } else {
    parent.insertBefore(node, before);
  }
}

function createRowEntry(row) {
  const tr = rowTemplate.content.firstElementChild.cloneNode(true);
  const idCell = tr.firstChild;
  const link = idCell.nextSibling.firstChild;
  const button = tr.lastChild.firstChild;
  tr.setAttribute("data-row-id", String(row.id));
  idCell.textContent = String(row.id);
  const labelNode = document.createTextNode(row.label);
  link.appendChild(labelNode);
  button.setAttribute("data-remove-id", String(row.id));
  if (row.selected) {
    tr.setAttribute("data-selected", "");
  }
  return {
    tr,
    labelNode,
    row,
  };
}

function patchRowEntry(entry, nextRow) {
  if (entry.row === nextRow) return;
  if (entry.row.label !== nextRow.label) {
    entry.labelNode.data = nextRow.label;
  }
  if (entry.row.selected !== nextRow.selected) {
    if (nextRow.selected) {
      entry.tr.setAttribute("data-selected", "");
    } else {
      entry.tr.removeAttribute("data-selected");
    }
  }
  entry.row = nextRow;
}

// Compute Longest Increasing Subsequence indices over oldPositions (non-negative ints).
function computeLisSet(positions) {
  const n = positions.length;
  const tails = [];
  const prev = new Int32Array(n).fill(-1);
  for (let i = 0; i < n; i += 1) {
    const val = positions[i];
    if (val < 0) continue;
    let lo = 0;
    let hi = tails.length;
    while (lo < hi) {
      const mid = (lo + hi) >>> 1;
      if (positions[tails[mid]] < val) {
        lo = mid + 1;
      } else {
        hi = mid;
      }
    }
    if (lo > 0) prev[i] = tails[lo - 1];
    tails[lo] = i;
  }
  const keep = new Uint8Array(n);
  let k = tails.length > 0 ? tails[tails.length - 1] : -1;
  while (k >= 0) {
    keep[k] = 1;
    k = prev[k];
  }
  return keep;
}

let currentEntries = [];

function setRows(nextRows) {
  const nextLen = nextRows.length;
  const prevLen = currentEntries.length;

  if (nextLen === 0) {
    if (prevLen > 0) {
      tbody.textContent = "";
      currentEntries = [];
    }
    return;
  }

  if (prevLen === 0) {
    const frag = document.createDocumentFragment();
    const nextEntries = new Array(nextLen);
    for (let i = 0; i < nextLen; i += 1) {
      const row = nextRows[i];
      const entry = createRowEntry(row);
      nextEntries[i] = entry;
      frag.appendChild(entry.tr);
    }
    tbody.appendChild(frag);
    currentEntries = nextEntries;
    return;
  }

  // Fast prefix/suffix match (handles append, prepend, single delete, in-place updates, 2-endpoint swap)
  let start = 0;
  let prevEnd = prevLen - 1;
  let nextEnd = nextLen - 1;
  const nextEntries = new Array(nextLen);

  while (
    start <= prevEnd
    && start <= nextEnd
    && currentEntries[start].row.id === nextRows[start].id
  ) {
    const entry = currentEntries[start];
    patchRowEntry(entry, nextRows[start]);
    nextEntries[start] = entry;
    start += 1;
  }

  while (
    prevEnd >= start
    && nextEnd >= start
    && currentEntries[prevEnd].row.id === nextRows[nextEnd].id
  ) {
    const entry = currentEntries[prevEnd];
    patchRowEntry(entry, nextRows[nextEnd]);
    nextEntries[nextEnd] = entry;
    prevEnd -= 1;
    nextEnd -= 1;
  }

  // All keys matched in place via prefix/suffix loops
  if (start > prevEnd && start > nextEnd) {
    currentEntries = nextEntries;
    return;
  }

  // Pure insertion (append / prepend / middle insert)
  if (start > prevEnd && start <= nextEnd) {
    const anchor = nextEnd + 1 < nextLen ? nextEntries[nextEnd + 1].tr : null;
    const frag = document.createDocumentFragment();
    for (let i = start; i <= nextEnd; i += 1) {
      const entry = createRowEntry(nextRows[i]);
      nextEntries[i] = entry;
      frag.appendChild(entry.tr);
    }
    tbody.insertBefore(frag, anchor);
    currentEntries = nextEntries;
    return;
  }

  // Pure removal
  if (start > nextEnd && start <= prevEnd) {
    for (let i = start; i <= prevEnd; i += 1) {
      const entry = currentEntries[i];
      entry.tr.remove();
    }
    currentEntries = nextEntries;
    return;
  }

  // General keyed diff on [start..prevEnd] -> [start..nextEnd] using LIS
  const oldIndexById = new Map();
  for (let i = start; i <= prevEnd; i += 1) {
    oldIndexById.set(currentEntries[i].row.id, i);
  }

  const sliceLen = nextEnd - start + 1;
  const oldPositions = new Int32Array(sliceLen).fill(-1);
  const reused = new Set();

  for (let i = 0; i < sliceLen; i += 1) {
    const row = nextRows[start + i];
    const oldIdx = oldIndexById.get(row.id);
    if (oldIdx !== undefined) {
      const entry = currentEntries[oldIdx];
      patchRowEntry(entry, row);
      nextEntries[start + i] = entry;
      oldPositions[i] = oldIdx;
      reused.add(row.id);
    } else {
      const entry = createRowEntry(row);
      nextEntries[start + i] = entry;
    }
  }

  // Remove unused old entries
  for (let i = start; i <= prevEnd; i += 1) {
    const entry = currentEntries[i];
    if (!reused.has(entry.row.id)) {
      entry.tr.remove();
    }
  }

  // Move only non-LIS entries backwards using moveBefore
  const keep = computeLisSet(oldPositions);
  let anchor = nextEnd + 1 < nextLen ? nextEntries[nextEnd + 1].tr : null;
  for (let i = sliceLen - 1; i >= 0; i -= 1) {
    const entry = nextEntries[start + i];
    if (oldPositions[i] === -1 || keep[i] === 0) {
      moveNode(tbody, entry.tr, anchor);
    }
    anchor = entry.tr;
  }

  currentEntries = nextEntries;
}

let deepLeafText = null;

function mountDeepTree(depth) {
  deepSection.textContent = "";
  let parent = deepSection;
  for (let i = 0; i < depth; i += 1) {
    const div = document.createElement("div");
    div.className = "deep-node";
    parent.appendChild(div);
    parent = div;
  }
  const span = document.createElement("span");
  span.setAttribute("data-deep-leaf", "");
  const textNode = document.createTextNode("0");
  span.appendChild(textNode);
  parent.appendChild(span);
  deepLeafText = textNode;
}

function updateDeepLeaf(value) {
  if (deepLeafText !== null) {
    deepLeafText.data = String(value);
  }
}

function unmountDeepTree() {
  deepSection.textContent = "";
  deepLeafText = null;
}

function openRichView(items) {
  richSection.textContent = "";
  const frag = document.createDocumentFragment();
  for (let i = 0; i < items.length; i += 1) {
    const item = items[i];
    const card = richTemplate.content.firstElementChild.cloneNode(true);
    card.setAttribute("data-rich-id", String(item.id));
    const head = card.firstChild;
    head.firstChild.textContent = item.title;
    head.lastChild.textContent = item.category;
    const summary = head.nextSibling;
    summary.textContent = item.summary;
    const meta = card.lastChild;
    meta.childNodes[0].textContent = item.metricA;
    meta.childNodes[1].textContent = item.metricB;
    meta.childNodes[2].textContent = item.metricC;
    frag.appendChild(card);
  }
  richSection.appendChild(frag);
  return Promise.resolve(performance.now());
}

function closeRichView() {
  richSection.textContent = "";
}

globalThis.__DOM_OPS_APP__ = Object.freeze({
  framework: "vanilla",
  getRoot: () => document,
  setRows,
  setParentTick(tick, headerText) {
    tickEl.textContent = String(tick);
    titleEl.textContent = headerText;
  },
  setUrgentInput(text) {
    urgentEl.textContent = text;
  },
  mountDeepTree,
  updateDeepLeaf,
  unmountDeepTree,
  openRichView,
  closeRichView,
});

installDriver();
globalThis.__DOM_OPS_READY__ = true;
