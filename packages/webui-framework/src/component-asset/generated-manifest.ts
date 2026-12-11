// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

type GeneratedComponentAssetStyleManifest = Record<string, readonly string[]>;

const COMPONENT_ASSET_MANIFEST_ID = 'webui-component-assets';
let manifestLoaded = false;

/** Consume compiler-owned component asset styles emitted in the document head. */
export function takeGeneratedComponentAssetStyles(
  tag: string,
): readonly string[] | undefined {
  if (typeof window !== 'object' || typeof document !== 'object') return undefined;
  let manifest = window.__webui?.componentAssetStyles;
  if (!manifest) {
    if (manifestLoaded) return undefined;
    manifestLoaded = true;
    const element = document.getElementById(COMPONENT_ASSET_MANIFEST_ID);
    if (!element) return undefined;
    const text = element.textContent;
    element.remove();
    manifest = text ? JSON.parse(text) as GeneratedComponentAssetStyleManifest : {};
    (window.__webui ??= {}).componentAssetStyles = manifest;
  }
  const styles = manifest[tag];
  if (styles) delete manifest[tag];
  return styles;
}
