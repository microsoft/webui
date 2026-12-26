// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { fail } from './fail.js';
import { streamingHooks } from './streaming-hooks.js';
import { aotRegistry } from './element/registry.js';

let generation = 0;
let installed = false;
let pending: Promise<void> | undefined;

function needsAotStaticHost(tag: string): boolean {
  const spec = aotRegistry.get(tag);
  return !!spec?.th && !(typeof window < 'u' && window.__webui?.templateHostExclusions?.has(tag));
}

/**
 * Opt-in installer for on-demand dormant custom-element host loading during
 * streaming hydration.
 */
export function streamingStaticHosts(
  loadHostRuntime: () => Promise<void> | void,
): () => void {
  return () => {
    const load = (): Promise<void> | undefined => {
      if (installed) return;
      const current = generation;
      return (pending ??= Promise.resolve().then(loadHostRuntime).then(() => {
        if (current !== generation) fail('abandoned');
        installed = true;
        pending = undefined;
      }));
    };
    streamingHooks.h = [
      (tag, onFailure) => {
        if (!needsAotStaticHost(tag)) return false;
        void load()?.catch(onFailure);
        return true;
      },
      (reset?: boolean) => {
        generation++;
        pending = undefined;
        if (reset) installed = false;
      },
    ];
  };
}
