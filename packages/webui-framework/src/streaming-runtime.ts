// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { installHydrationLifecycle } from './lifecycle.js';
import { installStreamingCoordinator } from './streaming-install.js';
import type { TrustedTypesInstaller } from './trusted-types-policy.js';
export {
  trustedTypesPolicy,
  type TrustedTypesInstaller,
  type WebUITrustedTypesPolicy,
} from './trusted-types-policy.js';

/** A single optional streaming subsystem installer. */
export type StreamingFeatureInstaller = () => void;

/** Composable opt-in capabilities for {@link startStreaming}. */
export interface StreamingOptions {
  /**
   * Component-local boundary span support (`streamingSpans` from
   * `@microsoft/webui-framework/streaming/spans.js`).
   *
   * Omit for entry-document streaming (including out-of-order Declarative
   * Partial Updates), where boundaries never sit inside enclosing component
   * spans.
   */
  spans?: StreamingFeatureInstaller;
  /**
   * Inline `<style data-ws-style>` resolution and eager style-catalog bridge
   * (`streamingStyles` from `@microsoft/webui-framework/streaming/styles.js`).
   *
   * Omit for Light DOM / `--css link` apps whose stylesheets are owned by
   * `<head>` and hoisted `<link rel="preload" as="style">` hints.
   */
  styles?: StreamingFeatureInstaller;
  /**
   * On-demand dormant custom-element host loader for scriptless components
   * (`streamingStaticHosts` from
   * `@microsoft/webui-framework/streaming/static-hosts.js`).
   *
   * Omit when every streamed interactive element is an authored component.
   */
  staticHosts?: StreamingFeatureInstaller;
  /**
   * Custom Trusted Types policy installer (`trustedTypesPolicy('name')` or
   * `trustedTypesPolicy(hostPolicy)`). Omit to use WebUI's default private
   * `'webui'` policy with zero extra bundle cost.
   */
  trustedTypes?: TrustedTypesInstaller;
}

/**
 * Start WebUI progressive streaming hydration with only the capabilities your
 * application uses.
 *
 * Mirrors {@link startRuntime}: omitted capabilities (`spans`, `styles`,
 * `staticHosts`, `trustedTypes`) are tree-shaken by standard ES module
 * bundlers with zero extra configuration. Out-of-order Declarative Partial
 * Updates work natively in Chrome/Edge 150+ with zero fallback JS downloaded,
 * and automatically lazy-load the non-DPU fallback on Firefox/Safari only when
 * a deferred `<template for="wb...">` patch arrives.
 */
export function startStreaming(options?: StreamingOptions): void {
  options?.trustedTypes?.();
  options?.spans?.();
  options?.styles?.();
  options?.staticHosts?.();
  installHydrationLifecycle();
  installStreamingCoordinator();
}
