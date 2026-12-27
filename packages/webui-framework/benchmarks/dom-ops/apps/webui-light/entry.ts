// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime, type ClientRegistrar } from "@microsoft/webui-framework/runtime.js";
import "./src/deep-leaf/deep-leaf.ts";
import "./src/bench-app/bench-app.ts";

export function startBenchRuntime(client: ClientRegistrar): void {
  startRuntime({ client });
}
