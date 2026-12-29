// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/** Convert regular ASCII capitals, optionally preserving the initial character. */
export function kebabCase(str: string, start: number): string {
  let out = '';
  let from = 0;
  for (let i = start; i < str.length; i++) {
    const code = str.charCodeAt(i);
    if (code >= 65 && code <= 90) {
      out += str.slice(from, i) + '-' + String.fromCharCode(code + 32);
      from = i + 1;
    }
  }
  return from === 0 ? str : out + str.slice(from);
}
