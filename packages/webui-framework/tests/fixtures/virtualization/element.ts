// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import '../../../src/virtual/fixed.js';
import '../../../src/virtual/measured.js';
import '../../../src/virtual/grid.js';
import '../../../src/virtual/rail.js';
import { startRuntime } from '../../../src/runtime.js';
import '../../../src/styles-entry.js';
import { WebUIElement, observable } from '../../../src/index.js';
import type { VirtualFocusRecoveredDetail, VirtualRangeDetail } from '../../../src/template-types.js';

startRuntime();

export class TestVirtualFixed extends WebUIElement {
  @observable fixedItems: Array<{ id: string; idx: number; label: string }> = [];
  @observable pureItems: Array<{ id: string; idx: number; label: string }> = [];
  recoveredEvents: VirtualFocusRecoveredDetail[] = [];

  override connectedCallback(): void {
    super.connectedCallback();
    this.addEventListener('virtualfocusrecovered', (e) => {
      this.recoveredEvents.push(e.detail);
    });
  }

  deleteByIndex(index: number): void {
    this.fixedItems = this.fixedItems.filter((_, i) => i !== index);
  }
}
TestVirtualFixed.define('test-virtual-fixed');

export class TestVirtualMeasured extends WebUIElement {
  @observable measuredItems: Array<{ id: string; idx: number; size: string; label: string }> = [];

  growIndex(index: number, nextSize: string): void {
    const copy = this.measuredItems.slice();
    copy[index] = { ...copy[index], size: nextSize };
    this.measuredItems = copy;
  }
}
TestVirtualMeasured.define('test-virtual-measured');

export class TestVirtualChat extends WebUIElement {
  @observable chatMessages: Array<{ id: string; idx: number; text: string }> = [];
  private nextId = 1000;

  appendMessage(text: string): void {
    const idx = this.chatMessages.length;
    this.chatMessages = [...this.chatMessages, { id: `m-${this.nextId++}`, idx, text }];
  }

  prependOlder(count: number): void {
    const older: Array<{ id: string; idx: number; text: string }> = [];
    for (let i = 0; i < count; i++) {
      older.push({ id: `old-${this.nextId++}`, idx: -(count - i), text: `Older ${i}` });
    }
    this.chatMessages = [...older, ...this.chatMessages];
  }
}
TestVirtualChat.define('test-virtual-chat');

export class TestVirtualTable extends WebUIElement {
  @observable tableRows: Array<{ id: string; idx: number; name: string; role: string }> = [];
}
TestVirtualTable.define('test-virtual-table');

export class TestVirtualSparse extends WebUIElement {
  @observable sparseTotal = 10_000_000;
  @observable sparseStart = 0;
  @observable sparseRows: Array<{ id: string; idx: number; label: string }> = [];
  rangeCalls: VirtualRangeDetail[] = [];

  onRange(e: CustomEvent<VirtualRangeDetail>): void {
    const d = e.detail;
    this.rangeCalls.push(d);
    const start = Math.max(0, d.overscanStart);
    const end = Math.min(this.sparseTotal, Math.max(d.overscanEnd, start + 30));
    const slice = new Array<{ id: string; idx: number; label: string }>(end - start);
    for (let i = start; i < end; i++) {
      slice[i - start] = { id: `s-${i}`, idx: i, label: `Sparse ${i}` };
    }
    this.sparseStart = start;
    this.sparseRows = slice;
  }
}
TestVirtualSparse.define('test-virtual-sparse');

export class TestVirtualGrid extends WebUIElement {
  @observable gridCells: Array<{ id: string; idx: number; label: string }> = [];
}
TestVirtualGrid.define('test-virtual-grid');

export class TestVirtualSticky extends WebUIElement {
  @observable groupedRows: Array<{ id: string; idx: number; isHeader: boolean; label: string }> = [];
}
TestVirtualSticky.define('test-virtual-sticky');
