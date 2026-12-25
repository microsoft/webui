// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Shared comment-marker constants used by both SSR hydration
 * (`element/markers.ts`) and client-side mounting (`template-element.ts`),
 * kept free of SSR DOM-walking code so pure client-mount bundles
 * (`FEATURE_HYDRATE = 0`) still drop `element/markers.ts`.
 */

export const MARKER_COND_START = 'wc';
export const MARKER_RAW_START_PREFIX = 'w';
export const MARKER_RAW_END_PREFIX = '/w';
