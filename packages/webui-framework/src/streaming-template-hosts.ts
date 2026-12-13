// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { streamingHooks } from './streaming-hooks.js';
import { installTemplateDefinitionPreparation } from './template-registry.js';
import { templateNeedsStaticHost } from './template-roots.js';
import type { TemplateMeta } from './template-types.js';

let generation = 0;
let installed = false;
let pending: Promise<void> | undefined;

function loadTemplateHostRuntime(): Promise<void> | undefined {
  if (installed) return;
  if (!pending) {
    const current = generation;
    pending = import('./streaming-host-runtime.js').then(({ installStreamedTemplateHostRuntime }) => {
      if (current !== generation) {
        throw new Error('[WebUI] Template-host activation was abandoned.');
      }
      installStreamedTemplateHostRuntime();
      installed = true;
      pending = undefined;
    });
  }
  return pending;
}

function needsStaticHost(meta: TemplateMeta | undefined, tag: string): boolean {
  return !!meta && templateNeedsStaticHost(meta) && !window.__webui?.templateHostExclusions?.has(tag);
}

function prepareTemplateDefinitions(
  templates: Record<string, TemplateMeta>,
  names: readonly string[],
): Promise<void> | undefined {
  for (const tag of names) {
    if (needsStaticHost(templates[tag], tag) && !customElements.get(tag)) {
      return loadTemplateHostRuntime();
    }
  }
}

/**
 * Opt-in installer for on-demand dormant custom-element host loading during
 * streaming hydration.
 *
 * Pass to `startStreaming({ staticHosts: streamingStaticHosts })` when
 * streamed boundaries contain scriptless components that need compiler-owned
 * dormant hosts.
 */
export function streamingStaticHosts(): void {
  installTemplateDefinitionPreparation(prepareTemplateDefinitions);
  streamingHooks.staticHosts = [
    (tag, onFailure) => {
      if (!needsStaticHost(window.__webui?.templates?.[tag], tag)) return false;
      void loadTemplateHostRuntime()?.catch(onFailure);
      return true;
    },
    (reset?: boolean) => {
      generation++;
      pending = undefined;
      if (reset) installed = false;
    },
  ];
}
