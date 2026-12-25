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
        this.$flush();
      },
      setParentTick: (tick: number, headerText: string) => {
        this.parentTick = tick;
        this.headerText = headerText;
        this.$flush();
      },
      setUrgentInput: (text: string) => {
        this.urgentInput = text;
        this.$flush();
      },
      mountDeepTree: (depth: number) => {
        this.deepNodes = buildDeepChain(depth) as DeepNode[];
        this.$flush();
      },
      updateDeepLeaf: (value: number) => {
        const leaf = getActiveDeepLeaf();
        if (leaf === null) {
          throw new Error("WebUI deep-leaf is not mounted");
        }
        leaf.value = value;
        leaf.$flush();
      },
      unmountDeepTree: () => {
        this.deepNodes = [];
        this.$flush();
      },
      openRichView: (items: RichItem[]) => {
        this.richItems = items;
        this.richOpen = true;
        this.$flush();
        return Promise.resolve(performance.now());
      },
      closeRichView: () => {
        this.richOpen = false;
        this.richItems = [];
        this.$flush();
      },
    });

    installDriver();
    (globalThis as Record<string, unknown>).__DOM_OPS_READY__ = true;
  }
}

BenchApp.define("bench-app");
