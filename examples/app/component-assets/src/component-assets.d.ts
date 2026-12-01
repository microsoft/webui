// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

declare module '*.webui.js' {
  import type { defineComponentAsset } from '@microsoft/webui-framework/component-asset-runtime.js';

  const asset: Parameters<typeof defineComponentAsset>[0];
  export default asset;
}
