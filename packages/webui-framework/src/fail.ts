// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/** Throw a prefixed framework error without pulling in stylesheet modules. */
export function fail(message: string): never {
  throw new Error(`[WebUI] ${message}`);
}
