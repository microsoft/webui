// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/** Merge a compiler-emitted hexadecimal inventory delta without clearing existing bits. */
export function mergeInventoryBits(current: string, delta: string): string {
  if (!delta) return current;
  let merged = '';
  for (let i = 0; i < current.length || i < delta.length; i++) {
    merged += (parseInt(current[i] || '0', 16) | parseInt(delta[i] || '0', 16)).toString(16);
  }
  return merged;
}
