// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

function hasResourceAttr(element: Element): boolean {
  return typeof element.getAttribute === 'function' &&
    element.getAttribute('data-webui-resource') !== null;
}

/** Whether an element is a compiler-owned Link/Style resource marker. */
export function isComponentStyleMarker(element: Element): boolean {
  const tag = element.localName;
  if ((tag !== 'link' && tag !== 'style') || !hasResourceAttr(element)) return false;
  const strategy = element.getAttribute('data-webui-strategy');
  return tag === 'link' ? strategy === 'link' : strategy === 'style' || strategy === 'module';
}

/** Whether an element is any compiler-owned style resource marker. */
export function isComponentStyleResourceMarker(element: Element): boolean {
  return element.localName === 'script'
    ? hasResourceAttr(element) && element.getAttribute('type') === 'importmap'
    : isComponentStyleMarker(element);
}
