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
  RUNTIME_FEATURE_HYDRATE,
  RUNTIME_FEATURE_LAZY,
  RUNTIME_FEATURE_RAW_HTML,
  RUNTIME_FEATURE_STREAMING,
  RUNTIME_FEATURE_WORK_POLICY,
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
  assert.equal(RUNTIME_FEATURE_HYDRATE, frameworkFeatures.FEATURE_HYDRATE);
  assert.equal(RUNTIME_FEATURE_LAZY, frameworkFeatures.FEATURE_LAZY);
  assert.equal(RUNTIME_FEATURE_WORK_POLICY, frameworkFeatures.FEATURE_WORK_POLICY);
  assert.equal(RUNTIME_FEATURE_ALL, frameworkFeatures.FEATURE_ALL);
});

test("createRuntimeDefines derives defines from PreparedBuild/metafile or standalone options", () => {
  assert.deepEqual(createRuntimeDefines(), {
    __WEBUI_DEV__: "false",
    __WEBUI_FEATURES__: String(RUNTIME_FEATURE_ALL),
  });

  const fromPrepared = createRuntimeDefines({
    runtimeFeatures: RUNTIME_FEATURE_FOR | RUNTIME_FEATURE_HYDRATE,
  });
  assert.deepEqual(fromPrepared, {
    __WEBUI_DEV__: "false",
    __WEBUI_FEATURES__: String(RUNTIME_FEATURE_FOR | RUNTIME_FEATURE_HYDRATE),
  });

  const overridden = createRuntimeDefines(
    { runtimeFeatures: RUNTIME_FEATURE_FOR | RUNTIME_FEATURE_STREAMING | RUNTIME_FEATURE_HYDRATE },
    { streaming: false, hydrate: false, development: true },
  );
  assert.deepEqual(overridden, {
    __WEBUI_DEV__: "true",
    __WEBUI_FEATURES__: String(RUNTIME_FEATURE_FOR),
  });

  const mergedTwoOptions = createRuntimeDefines({ hydrate: false }, { development: true });
  assert.deepEqual(mergedTwoOptions, {
    __WEBUI_DEV__: "true",
    __WEBUI_FEATURES__: String(RUNTIME_FEATURE_ALL & ~RUNTIME_FEATURE_HYDRATE),
  });

  const standalone = createRuntimeDefines({
    for: false,
    rawHtml: false,
    clientMount: false,
    streaming: false,
    conditions: false,
    forms: false,
    hydrate: false,
    lazy: false,
    workPolicy: false,
  });
  assert.deepEqual(standalone, {
    __WEBUI_DEV__: "false",
    __WEBUI_FEATURES__: "0",
  });
});

test("createViteConfig, createEsbuildOptions, and createRolldownOptions auto-wire defines with safe opt-out and overrides", async () => {
  const {
    createEsbuildOptions,
    createRolldownOptions,
    createViteConfig,
  } = await import("@microsoft/webui/chunks.js");

  const built = {
    runtimeFeatures: RUNTIME_FEATURE_FOR | RUNTIME_FEATURE_CLIENT_MOUNT,
    chunkGroups: [],
  };

  assert.deepEqual(createEsbuildOptions(built), {
    define: {
      __WEBUI_DEV__: "false",
      __WEBUI_FEATURES__: String(RUNTIME_FEATURE_FOR | RUNTIME_FEATURE_CLIENT_MOUNT),
    },
  });
  assert.deepEqual(createEsbuildOptions(built, { defines: false }), {});
  assert.deepEqual(
    createEsbuildOptions(built, {
      defines: { hydrate: true, development: true },
      define: { "process.env.NODE_ENV": '"development"' },
    }),
    {
      define: {
        __WEBUI_DEV__: "true",
        __WEBUI_FEATURES__: String(
          RUNTIME_FEATURE_FOR | RUNTIME_FEATURE_CLIENT_MOUNT | RUNTIME_FEATURE_HYDRATE,
        ),
        "process.env.NODE_ENV": '"development"',
      },
    },
  );

  const viteRollup = createViteConfig(built);
  assert.deepEqual(viteRollup.define, {
    __WEBUI_DEV__: "false",
    __WEBUI_FEATURES__: String(RUNTIME_FEATURE_FOR | RUNTIME_FEATURE_CLIENT_MOUNT),
  });
  assert.equal(viteRollup.plugins?.length, 1);
  assert.deepEqual(
    viteRollup.plugins![0].config({ define: viteRollup.define }, { command: "serve" }),
    { define: { __WEBUI_DEV__: "true", __WEBUI_FEATURES__: String(RUNTIME_FEATURE_ALL) } },
  );
  // Composing `{ ...viteRollup.define, APP_FLAG: '"true"' }` still enables dev + all features during `vite serve`.
  assert.deepEqual(
    viteRollup.plugins![0].config(
      { define: { ...viteRollup.define, APP_FLAG: '"true"' } },
      { command: "serve" },
    ),
    { define: { __WEBUI_DEV__: "true", __WEBUI_FEATURES__: String(RUNTIME_FEATURE_ALL) } },
  );
  assert.equal(
    viteRollup.plugins![0].config({ define: viteRollup.define }, { command: "build" }),
    undefined,
  );
  assert.equal(
    viteRollup.plugins![0].config(
      { define: { __WEBUI_DEV__: "globalThis.__CUSTOM_DEV__", __WEBUI_FEATURES__: "4" } },
      { command: "serve" },
    ),
    undefined,
  );
  assert.equal(viteRollup.build.rollupOptions?.output.onlyExplicitManualChunks, true);
  assert.equal(typeof viteRollup.build.rollupOptions?.output.manualChunks, "function");

  const viteExplicitDev = createViteConfig(built, {
    define: { __WEBUI_DEV__: "false", __WEBUI_FEATURES__: "4" },
  });
  assert.deepEqual(viteExplicitDev.define, {
    __WEBUI_DEV__: "false",
    __WEBUI_FEATURES__: "4",
  });
  assert.equal(viteExplicitDev.plugins, undefined);

  // Partial override keeps `{ hydrate: false }` while still enabling all other features in `vite serve`.
  const viteExplicitFeature = createViteConfig(built, { defines: { hydrate: false } });
  assert.deepEqual(
    viteExplicitFeature.plugins![0].config(
      { define: viteExplicitFeature.define },
      { command: "serve" },
    ),
    {
      define: {
        __WEBUI_DEV__: "true",
        __WEBUI_FEATURES__: String(RUNTIME_FEATURE_ALL & ~RUNTIME_FEATURE_HYDRATE),
      },
    },
  );

  // Partial override with explicit `development: false` preserves `__WEBUI_DEV__: "false"` while
  // still widening non-overridden features during `vite serve`.
  const vitePartialWithExplicitDev = createViteConfig(built, {
    defines: { hydrate: false, development: false },
  });
  assert.deepEqual(
    vitePartialWithExplicitDev.plugins![0].config(
      { define: vitePartialWithExplicitDev.define },
      { command: "serve" },
    ),
    {
      define: {
        __WEBUI_FEATURES__: String(RUNTIME_FEATURE_ALL & ~RUNTIME_FEATURE_HYDRATE),
      },
    },
  );

  const viteRolldown = createViteConfig(built, { bundler: "rolldown", defines: false });
  assert.equal(viteRolldown.define, undefined);
  assert.equal(viteRolldown.plugins, undefined);
  assert.deepEqual(viteRolldown.build.rolldownOptions?.output.codeSplitting, { groups: [] });

  // Input omitting runtimeFeatures must still apply overrides (never discard defines!).
  const withoutFeatures = createViteConfig(
    { chunkGroups: [] },
    { defines: { hydrate: false, development: true } },
  );
  assert.deepEqual(withoutFeatures.define, {
    __WEBUI_DEV__: "true",
    __WEBUI_FEATURES__: String(RUNTIME_FEATURE_ALL & ~RUNTIME_FEATURE_HYDRATE),
  });
  assert.equal(
    withoutFeatures.plugins?.[0].config({ define: withoutFeatures.define }, { command: "serve" }),
    undefined,
  );

  const rolldown = createRolldownOptions(built, { defines: { hydrate: true } });
  assert.deepEqual(rolldown.transform?.define, {
    __WEBUI_DEV__: "false",
    __WEBUI_FEATURES__: String(
      RUNTIME_FEATURE_FOR | RUNTIME_FEATURE_CLIENT_MOUNT | RUNTIME_FEATURE_HYDRATE,
    ),
  });
  assert.deepEqual(rolldown.output.codeSplitting, { groups: [] });

  const rolldownOptOut = createRolldownOptions(built, { defines: false });
  assert.equal(rolldownOptOut.transform, undefined);
  assert.deepEqual(rolldownOptOut.output.codeSplitting, { groups: [] });
});

test("verifyRuntimeCapabilities / assertClientCapabilities fail loudly when FEATURE_HYDRATE is stripped from an SSR build", async () => {
  const { assertClientCapabilities, verifyRuntimeCapabilities } = await import("@microsoft/webui/build.js");
  const ssrTarget = {
    runtimeFeatures: RUNTIME_FEATURE_HYDRATE,
    requiredCapabilities: {
      styles: null,
      styleStrategies: [],
      staticHosts: false,
      streaming: false,
      streamingSpans: false,
      streamingStyles: false,
      streamingStaticHosts: false,
    },
  };
  const strippedMeta = {
    outputs: {
      "dist/index.js": {
        inputs: {
          "packages/webui-framework/dist/runtime.js": { bytesInOutput: 500 },
          "packages/webui-framework/dist/template-element.js": { bytesInOutput: 12000 },
          "packages/webui-framework/dist/template-layout.js": { bytesInOutput: 0 },
        },
      },
    },
  };
  const check = verifyRuntimeCapabilities(
    {
      runtimeFeatures: RUNTIME_FEATURE_HYDRATE,
      requiredCapabilities: ssrTarget.requiredCapabilities,
    },
    { metafile: strippedMeta },
  );
  assert.equal(check.ok, false);
  assert.deepEqual(check.missing.map((m) => m.capability), ["hydrate"]);
  assert.throws(
    () => assertClientCapabilities(ssrTarget, { metafile: strippedMeta }),
    /FEATURE_HYDRATE.*createRuntimeDefines.*checkHydrate: false/,
  );

  // Explicit { checkHydrate: false } acknowledges an intentional { hydrate: false } opt-out
  // without disabling style/staticHosts verification.
  assert.doesNotThrow(() =>
    assertClientCapabilities(ssrTarget, { metafile: strippedMeta, checkHydrate: false }),
  );

  // When template-layout.js is retained, verification succeeds.
  const validMeta = {
    outputs: {
      "dist/index.js": {
        inputs: {
          "packages/webui-framework/dist/runtime.js": { bytesInOutput: 500 },
          "packages/webui-framework/dist/template-element.js": { bytesInOutput: 12000 },
          "packages/webui-framework/dist/template-layout.js": { bytesInOutput: 368 },
        },
      },
    },
  };
  assert.doesNotThrow(() => assertClientCapabilities(ssrTarget, { metafile: validMeta }));
});
