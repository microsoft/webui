// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from "node:assert";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import {
  createRuntimeDefines,
  RUNTIME_FEATURE_ALL,
  RUNTIME_FEATURE_CLIENT_MOUNT,
  RUNTIME_FEATURE_CONDITIONS,
  RUNTIME_FEATURE_FOR,
  RUNTIME_FEATURE_FORMS,
  RUNTIME_FEATURE_RAW_HTML,
  RUNTIME_FEATURE_STREAMING,
} from "@microsoft/webui/chunks.js";

test("RUNTIME_FEATURE_* constants match @microsoft/webui-framework/features.js bit-for-bit", async () => {
  const pkgRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..");
  const featuresUrl = pathToFileURL(
    path.resolve(pkgRoot, "..", "webui-framework", "dist", "features.js"),
  ).href;
  const frameworkFeatures = (await import(featuresUrl)) as Record<string, number>;
  assert.equal(RUNTIME_FEATURE_FOR, frameworkFeatures.FEATURE_FOR);
  assert.equal(RUNTIME_FEATURE_RAW_HTML, frameworkFeatures.FEATURE_RAW_HTML);
  assert.equal(RUNTIME_FEATURE_CLIENT_MOUNT, frameworkFeatures.FEATURE_CLIENT_MOUNT);
  assert.equal(RUNTIME_FEATURE_STREAMING, frameworkFeatures.FEATURE_STREAMING);
  assert.equal(RUNTIME_FEATURE_CONDITIONS, frameworkFeatures.FEATURE_CONDITIONS);
  assert.equal(RUNTIME_FEATURE_FORMS, frameworkFeatures.FEATURE_FORMS);
  assert.equal(RUNTIME_FEATURE_ALL, frameworkFeatures.FEATURE_ALL);
});

test("createRuntimeDefines derives defines from PreparedBuild/metafile or standalone options", () => {
  assert.deepEqual(createRuntimeDefines(), {
    __WEBUI_DEV__: "false",
    __WEBUI_FEATURES__: String(RUNTIME_FEATURE_ALL),
  });

  const fromPrepared = createRuntimeDefines({ runtimeFeatures: RUNTIME_FEATURE_FOR });
  assert.deepEqual(fromPrepared, {
    __WEBUI_DEV__: "false",
    __WEBUI_FEATURES__: String(RUNTIME_FEATURE_FOR),
  });

  const overridden = createRuntimeDefines(
    { runtimeFeatures: RUNTIME_FEATURE_FOR | RUNTIME_FEATURE_STREAMING },
    { streaming: false, development: true },
  );
  assert.deepEqual(overridden, {
    __WEBUI_DEV__: "true",
    __WEBUI_FEATURES__: String(RUNTIME_FEATURE_FOR),
  });

  const standalone = createRuntimeDefines({
    for: false,
    rawHtml: false,
    clientMount: false,
    streaming: false,
    conditions: false,
    forms: false,
  });
  assert.deepEqual(standalone, {
    __WEBUI_DEV__: "false",
    __WEBUI_FEATURES__: "0",
  });
});
