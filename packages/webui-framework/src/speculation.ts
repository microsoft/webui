// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Templates that a speculative lazy load registers.
 *
 * Their stylesheets are first prepared while they register, on paths the
 * rendering core drives with only the template in hand. Speculative loaders
 * mark the templates so `styles.js` prepares those stylesheets at low fetch
 * priority, and not before the window has loaded; neither module imports the other.
 */
export const speculativeTemplates = new WeakSet<object>();

/** Defer `callback` until the window has loaded; returns whether it waited. */
export const waitForLoad = (callback: () => void): boolean =>
  document.readyState !== 'complete' && (window.addEventListener('load', callback, { once: true }), true);
