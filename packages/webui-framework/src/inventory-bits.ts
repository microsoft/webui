// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/** Merge a compiler-emitted hexadecimal inventory delta without clearing existing bits. */
export function mergeInventoryBits(current = '', delta = ''): string {
  let merged = '';
  for (let i = 0; delta && (i < current.length || i < delta.length); i++) {
    merged += (+('0x' + (current[i] || 0)) | +('0x' + (delta[i] || 0))).toString(16);
  }
  return delta ? merged : current;
}
