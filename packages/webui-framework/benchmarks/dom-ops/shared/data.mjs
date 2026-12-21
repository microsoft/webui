// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

const ADJECTIVES = Object.freeze([
  "pretty",
  "large",
  "big",
  "small",
  "tall",
  "short",
  "long",
  "handsome",
  "plain",
  "quaint",
  "clean",
  "elegant",
  "easy",
  "angry",
  "crazy",
  "helpful",
  "mushy",
  "odd",
  "unsightly",
  "adorable",
  "important",
  "inexpensive",
  "cheap",
  "expensive",
  "fancy",
]);

const COLORS = Object.freeze([
  "red",
  "yellow",
  "blue",
  "green",
  "pink",
  "brown",
  "purple",
  "white",
  "black",
  "orange",
]);

const NOUNS = Object.freeze([
  "table",
  "chair",
  "house",
  "bbq",
  "desk",
  "car",
  "pony",
  "cookie",
  "sandwich",
  "burger",
  "pizza",
  "mouse",
  "keyboard",
]);

const CATEGORIES = Object.freeze([
  "Runtime",
  "Layout",
  "Memory",
  "Network",
  "Compiler",
  "Scheduler",
]);

// Deterministic PRNG (Mulberry32) so every framework sees identical labels and string lengths.
function createRng(seed) {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) | 0;
    let t = Math.imul(state ^ (state >>> 15), 1 | state);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

export function buildRows(count, startId = 1, seed = 1337) {
  const next = createRng(seed + startId);
  const rows = new Array(count);
  for (let i = 0; i < count; i += 1) {
    const id = startId + i;
    const adj = ADJECTIVES[Math.floor(next() * ADJECTIVES.length)];
    const col = COLORS[Math.floor(next() * COLORS.length)];
    const noun = NOUNS[Math.floor(next() * NOUNS.length)];
    rows[i] = {
      id,
      label: `${adj} ${col} ${noun}`,
      selected: false,
    };
  }
  return rows;
}

export function buildRichItems(count, startId = 1, seed = 4242) {
  const next = createRng(seed + startId);
  const items = new Array(count);
  for (let i = 0; i < count; i += 1) {
    const id = startId + i;
    const adj = ADJECTIVES[Math.floor(next() * ADJECTIVES.length)];
    const col = COLORS[Math.floor(next() * COLORS.length)];
    const noun = NOUNS[Math.floor(next() * NOUNS.length)];
    const category = CATEGORIES[i % CATEGORIES.length];
    items[i] = {
      id,
      title: `Item #${id}: ${adj} ${col} ${noun}`,
      category,
      summary: `Deterministic rich benchmark card ${id} for ${category.toLowerCase()} reconciliation timing.`,
      metricA: `p50 ${(1 + (i % 40) * 0.25).toFixed(2)}ms`,
      metricB: `nodes ${(i % 16) + 8}`,
      metricC: `rev ${100 + (i % 900)}`,
    };
  }
  return items;
}

export function buildDeepChain(depth) {
  let node = {
    id: depth,
    isLeaf: true,
    children: [],
  };
  for (let level = depth - 1; level >= 1; level -= 1) {
    node = {
      id: level,
      isLeaf: false,
      children: [node],
    };
  }
  return [node];
}
