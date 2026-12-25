// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/** Zero-allocation dotted path walker shared by bindings and repeat reconciliation. */

import type { PathSpec } from '../template-types.js';

/** Walk a dotted path string or pre-split segment array without allocating. When `own` is true, returns whether every segment is an own property (or string `.length`). */
export function dotWalk(cursor: unknown, path: PathSpec, from: number, own?: boolean): unknown {
  const isStr = typeof path === 'string';
  if (!own && cursor && typeof cursor === 'object' && (isStr ? !from && path.indexOf('.') < 0 : from === path.length - 1)) {
    return (cursor as Record<string, unknown>)[isStr ? path : path[from]];
  }
  for (const len = path.length; from <= len;) {
    const dot = isStr ? path.indexOf('.', from) : -1;
    const segment = isStr ? path.slice(from, dot < 0 ? undefined : dot) : path[from++];
    const last = isStr ? dot < 0 : from >= len;
    if (cursor == null || typeof cursor !== 'object') {
      return typeof cursor === 'string' && last && segment === 'length'
        ? (own || utf8Length(cursor))
        : (own ? false : undefined);
    }
    if (own && !Object.hasOwn(cursor, segment)) return false;
    cursor = (cursor as Record<string, unknown>)[segment];
    if (last) break;
    if (isStr) from = dot + 1;
  }
  return own || cursor;
}

export function utf8Length(value: string): number {
  let bytes = value.length;
  let point: number | undefined;
  for (let i = 0; (point = value.codePointAt(i)) !== undefined; i++) {
    if (point >= 0x80) bytes += point < 0x800 ? 1 : 2;
    if (point >= 0x10000) i++;
  }
  return bytes;
}

export function pathString(path: PathSpec): string {
  return typeof path === 'string' ? path : path.join('.');
}
