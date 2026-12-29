// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from '@microsoft/webui-framework/runtime.js';
import { _r1 } from '@microsoft/webui-framework/aot-runtime.js';
import { lightLinkStyles } from '@microsoft/webui-framework/styles/light-link.js';
import {
  componentStyles,
  register,
  tag,
  template,
} from '../.webui/aot/components/metric-card.client.mjs';
import './metric-card/metric-card.js';

// `/bench` dynamically compiles synthetic N-slot protocols at request time while
// reusing this prebuilt client bundle, so skip `index.html`'s buildId check there.
const registerClient = location.pathname === '/bench'
  ? () => _r1(tag, template, componentStyles)
  : register;

startRuntime({ client: registerClient, styles: lightLinkStyles });

// Populate the browser-capability pill and live commit timeline from
// performance marks recorded unconditionally by the streaming coordinator.
const engineEl = document.getElementById('dpu-engine');
const timelineEl = document.getElementById('dpu-timeline');
const nativeDpu =
  typeof HTMLTemplateElement !== 'undefined' &&
  'htmlFor' in HTMLTemplateElement.prototype;

if (engineEl) {
  engineEl.textContent = nativeDpu
    ? 'Native HTML DPU (htmlFor = true · 0 B fallback JS)'
    : 'Automatic JS Fallback (htmlFor = false · ~1.5 KB brotli)';
  engineEl.dataset.mode = nativeDpu ? 'native' : 'fallback';
}

function renderTimeline(): void {
  if (!timelineEl) return;
  const marks = performance
    .getEntriesByType('mark')
    .filter((m) => m.name.startsWith('webui:boundary:') || m.name === 'webui:streaming:terminal')
    .sort((a, b) => a.startTime - b.startTime);
  if (marks.length === 0) return;
  timelineEl.textContent = marks
    .map((m) => `${m.name.replace('webui:', '')} @ ${Math.round(m.startTime)}ms`)
    .join('  →  ');
}

renderTimeline();
window.addEventListener('webui:hydration-complete', renderTimeline, { once: true });
setTimeout(renderTimeline, 120);
setTimeout(renderTimeline, 600);
