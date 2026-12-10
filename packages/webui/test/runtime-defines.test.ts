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
  RUNTIME_FEATURE_CSS_LIGHT_LINK,
  RUNTIME_FEATURE_CSS_MODULE,
  RUNTIME_FEATURE_CSS_SHADOW_LINK,
  RUNTIME_FEATURE_CSS_STYLE,
  RUNTIME_FEATURE_FOR,
  RUNTIME_FEATURE_RAW_HTML,
  RUNTIME_FEATURE_RENDER_COMPLETION,
  RUNTIME_FEATURE_STATIC_HOSTS,
  RUNTIME_FEATURE_STREAMING,
} from "@microsoft/webui/chunks.js";

test("RUNTIME_FEATURE_* constants match @microsoft/webui-framework/features.js bit-for-bit", async () => {
  const pkgRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..");
  const featuresUrl = pathToFileURL(
    path.resolve(pkgRoot, "..", "webui-framework", "dist", "features.js"),
  ).href;
  const frameworkFeatures = (await import(featuresUrl)) as Record<string, number>;
  assert.equal(RUNTIME_FEATURE_CSS_LIGHT_LINK, frameworkFeatures.FEATURE_CSS_LIGHT_LINK);
  assert.equal(RUNTIME_FEATURE_CSS_SHADOW_LINK, frameworkFeatures.FEATURE_CSS_SHADOW_LINK);
  assert.equal(RUNTIME_FEATURE_CSS_STYLE, frameworkFeatures.FEATURE_CSS_STYLE);
  assert.equal(RUNTIME_FEATURE_CSS_MODULE, frameworkFeatures.FEATURE_CSS_MODULE);
  assert.equal(RUNTIME_FEATURE_RENDER_COMPLETION, frameworkFeatures.FEATURE_RENDER_COMPLETION);
  assert.equal(RUNTIME_FEATURE_FOR, frameworkFeatures.FEATURE_FOR);
  assert.equal(RUNTIME_FEATURE_RAW_HTML, frameworkFeatures.FEATURE_RAW_HTML);
  assert.equal(RUNTIME_FEATURE_CLIENT_MOUNT, frameworkFeatures.FEATURE_CLIENT_MOUNT);
  assert.equal(RUNTIME_FEATURE_STREAMING, frameworkFeatures.FEATURE_STREAMING);
  assert.equal(RUNTIME_FEATURE_STATIC_HOSTS, frameworkFeatures.FEATURE_STATIC_HOSTS);
  assert.equal(RUNTIME_FEATURE_CONDITIONS, frameworkFeatures.FEATURE_CONDITIONS);
  assert.equal(RUNTIME_FEATURE_ALL, frameworkFeatures.FEATURE_ALL);
});

test("createRuntimeDefines derives defines from PreparedBuild/metafile or standalone options", () => {
  assert.deepEqual(createRuntimeDefines(), {
    __WEBUI_DEV__: "false",
    __WEBUI_FEATURES__: String(RUNTIME_FEATURE_ALL),
  });

  const fromPrepared = createRuntimeDefines({ runtimeFeatures: RUNTIME_FEATURE_CSS_LIGHT_LINK });
  assert.deepEqual(fromPrepared, {
    __WEBUI_DEV__: "false",
    __WEBUI_FEATURES__: String(RUNTIME_FEATURE_CSS_LIGHT_LINK),
  });

  const overridden = createRuntimeDefines(
    { runtimeFeatures: RUNTIME_FEATURE_CSS_LIGHT_LINK | RUNTIME_FEATURE_RENDER_COMPLETION },
    { renderCompletion: false, development: true },
  );
  assert.deepEqual(overridden, {
    __WEBUI_DEV__: "true",
    __WEBUI_FEATURES__: String(RUNTIME_FEATURE_CSS_LIGHT_LINK),
  });

  const standalone = createRuntimeDefines({
    css: "light-link",
    renderCompletion: false,
    for: false,
    rawHtml: false,
    clientMount: false,
    streaming: false,
    staticHosts: false,
    conditions: false,
  });
  assert.deepEqual(standalone, {
    __WEBUI_DEV__: "false",
    __WEBUI_FEATURES__: String(RUNTIME_FEATURE_CSS_LIGHT_LINK),
  });

  const none = createRuntimeDefines({ css: "none" });
  const noneMask = Number(none.__WEBUI_FEATURES__);
  assert.equal(
    noneMask & (
      RUNTIME_FEATURE_CSS_LIGHT_LINK
      | RUNTIME_FEATURE_CSS_SHADOW_LINK
      | RUNTIME_FEATURE_CSS_STYLE
      | RUNTIME_FEATURE_CSS_MODULE
    ),
    0,
  );
});
