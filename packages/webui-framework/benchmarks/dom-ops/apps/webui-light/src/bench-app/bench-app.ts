// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { WebUIElement, observable } from "@microsoft/webui-framework";
import { buildDeepChain } from "../../../../shared/data.mjs";
import { installDriver } from "../../../../shared/driver.mjs";
import { getActiveDeepLeaf } from "../deep-leaf/deep-leaf.js";

interface BenchRow {
  id: number;
  label: string;
  selected: boolean;
}

interface DeepNode {
  id: number;
  isLeaf: boolean;
  children: DeepNode[];
}

interface RichItem {
  id: number;
  title: string;
  category: string;
  summary: string;
  metricA: string;
  metricB: string;
  metricC: string;
}

export class BenchApp extends WebUIElement {
  @observable headerText = "DOM Ops Benchmark";
  @observable parentTick = 0;
  @observable urgentInput = "";
  @observable rows: BenchRow[] = [];
  @observable deepNodes: DeepNode[] = [];
  @observable richOpen = false;
  @observable richItems: RichItem[] = [];

  protected override hydratedCallback(): void {
    (globalThis as Record<string, unknown>).__DOM_OPS_APP__ = Object.freeze({
      framework: "webui-light",
      getRoot: () => this.shadowRoot ?? document,
      setRows: (nextRows: BenchRow[]) => {
        this.rows = nextRows;
        return this.$whenRendered();
      },
      setParentTick: (tick: number, headerText: string) => {
        this.parentTick = tick;
        this.headerText = headerText;
        return this.$whenRendered();
      },
      setUrgentInput: (text: string) => {
        this.urgentInput = text;
        return this.$whenRendered();
      },
      mountDeepTree: (depth: number) => {
        this.deepNodes = buildDeepChain(depth) as DeepNode[];
        return this.$whenRendered();
      },
      updateDeepLeaf: (value: number) => {
        const leaf = getActiveDeepLeaf();
        if (leaf === null) {
          throw new Error("WebUI deep-leaf is not mounted");
        }
        leaf.value = value;
        return leaf.$whenRendered();
      },
      unmountDeepTree: () => {
        this.deepNodes = [];
        return this.$whenRendered();
      },
      openRichView: async (items: RichItem[]) => {
        this.richItems = items;
        this.richOpen = true;
        await this.$whenRendered();
        return performance.now();
      },
      closeRichView: () => {
        this.richOpen = false;
        this.richItems = [];
        return this.$whenRendered();
      },
    });

    installDriver();
    (globalThis as Record<string, unknown>).__DOM_OPS_READY__ = true;
  }
}

BenchApp.define("bench-app");
