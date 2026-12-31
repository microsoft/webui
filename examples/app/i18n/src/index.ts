// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { configureI18n, prepareI18n, type LocalePack } from '@microsoft/webui-framework/i18n.js';
import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { linkStyles } from '@microsoft/webui-framework/styles/link.js';
import { renderCompletion } from '@microsoft/webui-framework/render-completion.js';
import { i18nScopes, registerAotClient } from '../.webui/aot/entry.client.mjs';
import './release-queue/release-queue.js';

const locale = document.documentElement.lang || 'en';
const release = document.documentElement.dataset['i18nRelease'] ?? '';
if (!/^[0-9a-f]{16}$/.test(release)) {
  throw new Error(`Missing or invalid i18n release "${release}" on document element.`);
}

function scopeDigestHex(id: string): string {
  if (!id.startsWith('sha256:')) {
    throw new Error(`Invalid i18n scope id "${id}": expected "sha256:<64-lowercase-hex>".`);
  }
  const hex = id.slice('sha256:'.length);
  if (!/^[0-9a-f]{64}$/.test(hex)) {
    throw new Error(`Invalid i18n scope id "${id}": expected 64 lowercase hex digits after "sha256:".`);
  }
  return hex;
}

configureI18n({
  locale,
  async load(id: string): Promise<LocalePack> {
    const hex = scopeDigestHex(id);
    const url = new URL(
      `i18n/${release}/${encodeURIComponent(locale)}/${hex}.json`,
      document.baseURI,
    );
    const response = await fetch(url);
    if (!response.ok) {
      throw new Error(`Failed to load i18n scope "${id}" for locale "${locale}" (${response.status})`);
    }
    return (await response.json()) as LocalePack;
  },
});

await prepareI18n(i18nScopes);
startRuntime({ client: registerAotClient, styles: linkStyles, renderCompletion });
