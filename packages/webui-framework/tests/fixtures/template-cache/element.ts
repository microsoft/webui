// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { staticHosts } from '@microsoft/webui-framework/static-hosts.js';
import { collectTemplates } from '@microsoft/webui-framework/template-cache.js';
import { getTemplate, observable, WebUIElement } from '@microsoft/webui-framework';
import type { TemplateMeta } from '@microsoft/webui-framework';

startRuntime({ staticHosts });

class CacheParent extends WebUIElement {
  @observable show = false;
  @observable message = 'Before collection';

  showChild(): void {
    this.message = 'Dependency survived collection';
    this.show = true;
  }
}

CacheParent.define('cache-parent');

function weakTemplate(tag: string): WeakRef<TemplateMeta> {
  const meta = getTemplate(tag);
  if (!meta) throw new Error(`Missing fixture template ${tag}`);
  return new WeakRef(meta);
}

export interface TemplateCacheFixture {
  unused: WeakRef<TemplateMeta>;
  collect(): number;
  initiallyReleased: number;
}

declare global {
  interface Window {
    __templateCacheFixture: TemplateCacheFixture;
  }
}

window.__templateCacheFixture = {
  unused: weakTemplate('cache-unused'),
  collect: collectTemplates,
  initiallyReleased: collectTemplates(),
};
