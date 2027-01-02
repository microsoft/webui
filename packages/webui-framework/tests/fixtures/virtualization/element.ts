// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import '@microsoft/webui-framework/virtual.js';
import '@microsoft/webui-framework/lazy-hydration.js';
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';
import { WebUIElement, observable } from '@microsoft/webui-framework';
import type { VirtualFocusRecoveredDetail, VirtualRangeDetail } from '@microsoft/webui-framework/virtual.js';

startRuntime({ styles: linkStyles, renderCompletion });

export class TestVirtualFixed extends WebUIElement {
  @observable fixedItems: Array<{ id: string; idx: number; label: string }> = [];
  @observable pureItems: Array<{ id: string; idx: number; label: string }> = [];
  recoveredEvents: VirtualFocusRecoveredDetail[] = [];

  override connectedCallback(): void {
    super.connectedCallback();
    this.addEventListener('virtualfocusrecovered', (e) => {
      this.recoveredEvents.push((e as CustomEvent<VirtualFocusRecoveredDetail>).detail);
    });
  }

  deleteByIndex(index: number): void {
    this.fixedItems = this.fixedItems.filter((_, i) => i !== index);
  }
}
TestVirtualFixed.define('test-virtual-fixed');

export class TestVirtualMeasured extends WebUIElement {
  @observable measuredItems: Array<{ id: string; idx: number; size: string; label: string }> = [];
  @observable compactRows: Array<{ id: string; idx: number; size: string; label: string }> = [];

  growIndex(index: number, nextSize: string): void {
    const copy = this.measuredItems.slice();
    copy[index] = { ...copy[index], size: nextSize };
    this.measuredItems = copy;
  }

  setCompactSize(index: number, nextSize: string): void {
    const copy = this.compactRows.slice();
    copy[index] = { ...copy[index], size: nextSize };
    this.compactRows = copy;
  }
}
TestVirtualMeasured.define('test-virtual-measured');

export class TestVirtualChat extends WebUIElement {
  @observable chatMessages: Array<{ id: string; idx: number; text: string }> = [];
  @observable shortChatMessages: Array<{ id: string; idx: number; text: string }> = [];
  @observable fixedChatMessages: Array<{ id: string; idx: number; text: string }> = [];
  private nextId = 1000;

  appendMessage(text: string): void {
    const idx = this.chatMessages.length;
    this.chatMessages = [...this.chatMessages, { id: `m-${this.nextId++}`, idx, text }];
  }

  appendShortMessage(text: string): void {
    const idx = this.shortChatMessages.length;
    this.shortChatMessages = [...this.shortChatMessages, { id: `sm-${this.nextId++}`, idx, text }];
  }

  appendFixedBatch(count: number): void {
    const base = this.fixedChatMessages.length;
    const added = Array.from({ length: count }, (_, i) => ({
      id: `fm-${this.nextId++}`,
      idx: base + i,
      text: `Fixed ${base + i}`,
    }));
    this.fixedChatMessages = [...this.fixedChatMessages, ...added];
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
  @observable measuredSparseTotal = 0;
  @observable measuredSparseStart = 0;
  @observable measuredSparseRows: Array<{ id: string; idx: number; label: string }> = [];
  @observable measuredMode = 'short';
  rangeCalls: VirtualRangeDetail[] = [];
  measuredRangeCalls: VirtualRangeDetail[] = [];
  deferRange = false;
  asyncMeasuredSlice = false;
  keyJumpTarget = -1;
  lastKeyJumpPromise?: Promise<boolean>;

  onMeasuredKey(e: KeyboardEvent): void {
    if (e.key === 'Enter' && this.keyJumpTarget >= 0) {
      this.lastKeyJumpPromise = this.$scrollToIndex(this.keyJumpTarget, {
        align: 'end',
        behavior: 'instant',
        focus: true,
        target: 1,
      });
    }
  }

  loadSlice(start: number, count: number): void {
    const slice = new Array<{ id: string; idx: number; label: string }>(count);
    for (let i = 0; i < count; i++) {
      const idx = start + i;
      slice[i] = { id: `s-${idx}`, idx, label: `Sparse ${idx}` };
    }
    this.sparseStart = start;
    this.sparseRows = slice;
  }

  loadMeasuredSlice(start: number, count: number): void {
    const slice = new Array<{ id: string; idx: number; label: string }>(count);
    for (let i = 0; i < count; i++) {
      const idx = start + i;
      slice[i] = { id: `ms-${idx}`, idx, label: `Row ${idx + 1}` };
    }
    this.measuredSparseStart = start;
    this.measuredSparseRows = slice;
  }

  onRange(e: CustomEvent<VirtualRangeDetail>): void {
    const d = e.detail;
    this.rangeCalls.push(d);
    if (this.deferRange) return;
    const start = Math.max(0, d.overscanStart);
    const end = Math.min(this.sparseTotal, Math.max(d.overscanEnd, start + 30));
    this.loadSlice(start, end - start);
  }

  onMeasuredRange(e: CustomEvent<VirtualRangeDetail>): void {
    const d = e.detail;
    this.measuredRangeCalls.push(d);
    if (!this.asyncMeasuredSlice) return;
    const start = Math.max(0, d.overscanStart - 5);
    const end = Math.min(this.measuredSparseTotal, Math.max(d.overscanEnd + 5, start + 40));
    if (start === this.measuredSparseStart && this.measuredSparseRows.length === end - start) return;
    setTimeout(() => {
      this.loadMeasuredSlice(start, end - start);
    }, 10);
  }
}
TestVirtualSparse.define('test-virtual-sparse');

export class TestVirtualGrid extends WebUIElement {
  @observable gridCells: Array<{ id: string; idx: number; label: string }> = [];
  @observable flatSparseTotal = 4000;
  @observable flatSparseStart = 200;
  @observable flatSparseCells: Array<{ id: string; idx: number; label: string }> = [];
  @observable showCondGrid = false;
  @observable showCond1D = false;
  @observable cond1dItems: Array<{ id: string; label: string }> = [{ id: 'c1d-0', label: 'C1D 0' }];
  @observable showCondAriaGrid = false;

  onFlatSparseRange(e: CustomEvent<VirtualRangeDetail>): void {
    const start = Math.max(0, e.detail.overscanStart);
    const end = Math.min(this.flatSparseTotal, Math.max(e.detail.overscanEnd, start + 40));
    const slice = new Array<{ id: string; idx: number; label: string }>(end - start);
    for (let i = start; i < end; i++) {
      slice[i - start] = { id: `fs-${i}`, idx: i, label: `FS ${i}` };
    }
    this.flatSparseStart = start;
    this.flatSparseCells = slice;
  }
}
TestVirtualGrid.define('test-virtual-grid');

export class TestVirtualSticky extends WebUIElement {
  @observable groupedRows: Array<{ id: string; idx: number; isHeader: boolean; label: string }> = [];
  @observable activeStickyKind = 'primary';
  @observable depRows: Array<{ id: string; idx: number; kind: string; label: string }> = [];
}
TestVirtualSticky.define('test-virtual-sticky');

export interface FavoriteTreeNode {
  id: string;
  title: string;
  children?: FavoriteTreeNode[];
}

export interface FlatFavoriteRow {
  id: string;
  title: string;
  level: number;
  siblingCount: number;
  siblingPos: number;
  isFolder: boolean;
  expandedAttr: 'true' | 'false' | null;
  twist: string;
}

/** Iterative pre-order DFS projecting expanded nodes of a nested tree to flat rows. */
export function flattenVisibleFavorites(
  roots: readonly FavoriteTreeNode[],
  expanded: ReadonlySet<string>,
): FlatFavoriteRow[] {
  const out: FlatFavoriteRow[] = [];
  const stack: Array<{
    nodes: readonly FavoriteTreeNode[];
    index: number;
    level: number;
  }> = [{ nodes: roots, index: 0, level: 1 }];

  while (stack.length > 0) {
    const frame = stack[stack.length - 1];
    if (frame.index >= frame.nodes.length) {
      stack.pop();
      continue;
    }
    const pos = frame.index;
    const node = frame.nodes[pos];
    frame.index = pos + 1;
    const hasChildren = Array.isArray(node.children);
    const isExpanded = hasChildren && expanded.has(node.id);
    out.push({
      id: node.id,
      title: node.title,
      level: frame.level,
      siblingCount: frame.nodes.length,
      siblingPos: pos + 1,
      isFolder: hasChildren,
      expandedAttr: hasChildren ? (isExpanded ? 'true' : 'false') : null,
      twist: hasChildren ? (isExpanded ? '▾' : '▸') : '•',
    });
    if (isExpanded && node.children && node.children.length > 0) {
      stack.push({ nodes: node.children, index: 0, level: frame.level + 1 });
    }
  }
  return out;
}

function buildFavoritesTree(): FavoriteTreeNode[] {
  const workChildren: FavoriteTreeNode[] = [];
  for (let i = 0; i < 1500; i++) {
    workChildren.push({ id: `fav-work-${i}`, title: `Work Bookmark ${i}` });
  }
  const deepLeafChildren: FavoriteTreeNode[] = [
    { id: 'fav-deep-0', title: 'Deep Spec 0' },
    { id: 'fav-deep-1', title: 'Deep Spec 1' },
    { id: 'fav-deep-2', title: 'Deep Spec 2' },
  ];
  return [
    {
      id: 'folder-bar',
      title: 'Favorites bar',
      children: [
        { id: 'fav-home', title: 'Microsoft' },
        {
          id: 'folder-eng',
          title: 'Engineering',
          children: [
            { id: 'folder-work', title: 'Work Links (1500)', children: workChildren },
            { id: 'folder-deep', title: 'Specs', children: deepLeafChildren },
          ],
        },
        { id: 'fav-news', title: 'News' },
      ],
    },
    {
      id: 'folder-other',
      title: 'Other favorites',
      children: [
        { id: 'fav-other-0', title: 'Archive 0' },
        { id: 'fav-other-1', title: 'Archive 1' },
      ],
    },
  ];
}

export class TestVirtualTree extends WebUIElement {
  @observable favoriteRows: FlatFavoriteRow[] = [];
  recoveredEvents: VirtualFocusRecoveredDetail[] = [];
  private readonly tree: FavoriteTreeNode[] = buildFavoritesTree();
  private readonly expanded = new Set<string>(['folder-bar', 'folder-eng', 'folder-deep']);

  override connectedCallback(): void {
    super.connectedCallback();
    this.addEventListener('virtualfocusrecovered', (e) => {
      this.recoveredEvents.push((e as CustomEvent<VirtualFocusRecoveredDetail>).detail);
    });
  }

  toggleFolder(folderId: string): void {
    if (this.expanded.has(folderId)) this.expanded.delete(folderId);
    else this.expanded.add(folderId);
    this.favoriteRows = flattenVisibleFavorites(this.tree, this.expanded);
  }

  onRowClick(id: string): void {
    const row = this.favoriteRows.find(r => r.id === id);
    if (row?.isFolder) this.toggleFolder(id);
  }
}
TestVirtualTree.define('test-virtual-tree');

export class TestVirtualDeferredChat extends WebUIElement {
  @observable chatMessages: Array<{ id: string; idx: number; text: string }> = [];
}
TestVirtualDeferredChat.define('test-virtual-deferred-chat');
