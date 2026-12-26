// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Zero-import leaf contract linking the core AOT runtime (`aot/diff.ts`,
 * `aot/element.ts`) to the opt-in `@microsoft/webui-framework/aot-virtual.js`
 * virtualizer without pulling virtualization code into non-virtual bundles.
 */

import type { SSRRepeatRange } from './element/markers.js';
import type { VirtualScrollToOptions } from './template-types.js';
import type { AotHost, AotRepeat } from './element/aot-types.js';

export interface AotVirtualEngine {
  sync(host: AotHost, rep: AotRepeat, items: readonly unknown[], full?: boolean): void;
  hydrate(
    host: AotHost,
    rep: AotRepeat,
    marker: SSRRepeatRange | undefined,
    items: readonly unknown[],
    hasCol: boolean,
    stale: Node[],
  ): boolean;
  dispose(host: AotHost, rep: AotRepeat, remove: boolean | 2): void;
  scrollToIndex(host: AotHost, index: number, options?: VirtualScrollToOptions): Promise<boolean>;
  scrollToKey(host: AotHost, key: string | number, options?: VirtualScrollToOptions): Promise<boolean>;
  onConnect?(host: AotHost): void;
  onDisconnect?(host: AotHost): void;
}

export let aotVirtualEngine: AotVirtualEngine | undefined;

export function setAotVirtualEngine(engine: AotVirtualEngine): void {
  aotVirtualEngine = engine;
}
