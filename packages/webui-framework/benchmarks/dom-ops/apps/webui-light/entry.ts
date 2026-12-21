// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { startRuntime } from "@microsoft/webui-framework/runtime.js";
import { renderCompletion } from "@microsoft/webui-framework/render-completion.js";
import "./src/deep-leaf/deep-leaf.ts";
import "./src/bench-app/bench-app.ts";

startRuntime({ renderCompletion });
