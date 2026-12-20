// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { WebUIElement, observable } from "@microsoft/webui-framework";

let activeDeepLeaf: DeepLeaf | null = null;

export function getActiveDeepLeaf(): DeepLeaf | null {
  return activeDeepLeaf;
}

export class DeepLeaf extends WebUIElement {
  @observable value = 0;

  protected override hydratedCallback(): void {
    activeDeepLeaf = this;
  }

  override disconnectedCallback(): void {
    super.disconnectedCallback();
    if (activeDeepLeaf === this) {
      activeDeepLeaf = null;
    }
  }
}

DeepLeaf.define("deep-leaf");
