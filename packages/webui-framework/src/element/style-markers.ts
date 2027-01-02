// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/** Whether an element is a compiler-owned Link/Style resource marker. */
export function isComponentStyleMarker(element: Element): boolean {
  const tag = element.localName;
  const s = (tag === 'link' || tag === 'style') && element.getAttribute?.('data-webui-resource') != null
    ? element.getAttribute('data-webui-strategy')
    : '';
  return tag === 'link' ? s === 'link' : s === 'style' || s === 'module';
}

/** Whether an element is any compiler-owned style resource marker. */
export function isComponentStyleResourceMarker(element: Element): boolean {
  return element.localName === 'script'
    ? element.getAttribute?.('data-webui-resource') != null && element.getAttribute('type') === 'importmap'
    : isComponentStyleMarker(element);
}
