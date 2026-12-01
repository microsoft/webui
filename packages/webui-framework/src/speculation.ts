// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Templates that a speculative lazy load registers.
 *
 * Their stylesheets are first prepared while they register, on paths the
 * rendering core drives with only the template in hand. `lazy.js` marks the
 * templates so `styles.js` prepares those stylesheets at low fetch priority,
 * and not before the window has loaded; neither module imports the other.
 */
export const speculativeTemplates = new WeakSet<object>();

/** Defer `callback` until the window has loaded; returns whether it waited. */
export function waitForLoad(callback: () => void): boolean {
  if (document.readyState === 'complete') return false;
  window.addEventListener('load', callback, { once: true });
  return true;
}

/** Yield background template work to browser idle time. */
export function idle(callback: () => void): void {
  if (typeof requestIdleCallback === 'function') requestIdleCallback(callback, { timeout: 5000 });
  else setTimeout(callback, 200);
}

/** Run once the window has loaded and the browser is idle. */
export function afterLoad(callback: () => void): void {
  const run = (): void => idle(callback);
  if (!waitForLoad(run)) run();
}
