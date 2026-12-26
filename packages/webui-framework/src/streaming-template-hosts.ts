// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { fail } from './fail.js';
import { streamingHooks } from './streaming-hooks.js';
import { aotRegistry } from './element/registry.js';

let generation = 0;
let installed = false;
let pending: Promise<void> | undefined;

function needsAotStaticHost(tag: string, map?: Record<string, { th?: unknown }>): boolean {
  if (typeof window < 'u' && window.__webui?.templateHostExclusions?.has(tag)) return false;
  const spec = aotRegistry.get(tag);
  return spec ? !!spec.th : !!(map?.[tag]?.th ?? (typeof window < 'u' && window.__webui?.templates?.[tag]?.th));
}

export function streamingStaticHosts(
  loadHostRuntime: () => Promise<void> | void,
): () => void {
  return () => {
    const load = (): Promise<void> | undefined => {
      if (installed) return;
      const current = generation;
      return (pending ??= Promise.resolve().then(loadHostRuntime).then(
        () => new Promise<void>(r => setTimeout(r, 0)),
      ).then(() => {
        if (current !== generation) fail('abandoned');
        installed = true;
        pending = undefined;
      }));
    };
    const onReg = (ev: Event): void => {
      const d = (ev as CustomEvent<{ templates?: Record<string, { th?: unknown }>; waitUntil?: (p: PromiseLike<unknown>) => void }>).detail;
      for (const k in d?.templates) if (needsAotStaticHost(k, d.templates) && !customElements.get(k)) {
        const w = load();
        if (w) d.waitUntil?.(w);
        return;
      }
    };
    const evName = 'webui:templates-registered';
    globalThis.addEventListener?.(evName, onReg);
    streamingHooks.h = [
      (tag, onFailure) => {
        if (!needsAotStaticHost(tag)) return false;
        void load()?.catch(onFailure);
        return true;
      },
      (reset?: boolean) => {
        generation++;
        pending = undefined;
        if (reset) {
          installed = false;
          globalThis.removeEventListener?.(evName, onReg);
        }
      },
    ];
  };
}
