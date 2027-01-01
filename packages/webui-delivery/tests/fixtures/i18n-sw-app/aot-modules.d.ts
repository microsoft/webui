// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

declare module '#aot/entry' {
  export function registerAotClient(): void;
  export const i18nScopes: readonly string[] | undefined;
}

declare module '#aot/routes' {
  export function getRouteI18nScopes(path: string): readonly string[];
  export function loadRouteAotClient(path: string): Promise<unknown>;
}
