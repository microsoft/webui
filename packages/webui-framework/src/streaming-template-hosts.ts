// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { streamingHooks } from './streaming-hooks.js';
import { installTemplateDefinitionPreparation } from './template-registry.js';
import { templateNeedsStaticHost } from './template-roots.js';
import type { TemplateMeta } from './template-types.js';

let generation = 0;
let installed = false;
let pending: Promise<void> | undefined;

function needsStaticHost(meta: TemplateMeta | undefined, tag: string): boolean {
  return !!meta && templateNeedsStaticHost(meta) && !window.__webui?.templateHostExclusions?.has(tag);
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
      if (!pending) {
        const current = generation;
        pending = Promise.resolve().then(loadHostRuntime).then(() => {
          if (current !== generation) throw new Error('[WebUI] Template-host activation was abandoned.');
          installed = true;
          pending = undefined;
        });
      }
      return pending;
    };
    installTemplateDefinitionPreparation((templates, names) => {
      for (const tag of names) {
        if (needsStaticHost(templates[tag], tag) && !customElements.get(tag)) return load();
      }
    });
    streamingHooks.staticHosts = [
      (tag, onFailure) => {
        if (!needsStaticHost(window.__webui?.templates?.[tag], tag)) return false;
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
