// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { cp, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import {
  REPO_ROOT,
  bundleBrowserEntry,
  loadWorkspaceWebui,
  readFrameworkVersion,
} from "../lib/index.mjs";
import { BUILTIN_FRAMEWORKS } from "./shared/contract.mjs";

const here = dirname(fileURLToPath(import.meta.url));

export const DEFAULT_DIST_DIR = resolve(here, ".dist");

const INITIAL_WEBUI_STATE = Object.freeze({
  headerText: "DOM Ops Benchmark",
  parentTick: 0,
  urgentInput: "",
  rows: [],
  deepNodes: [],
  richOpen: false,
  richItems: [],
});

function standardShellHtml(title) {
  return [
    "<!-- Copyright (c) Microsoft Corporation. -->",
    "<!-- Licensed under the MIT license. -->",
    "<!DOCTYPE html>",
    '<html lang="en">',
    "<head>",
    '  <meta charset="UTF-8">',
    '  <meta name="viewport" content="width=device-width, initial-scale=1.0">',
    `  <title>DOM Ops Benchmark - ${title}</title>`,
    '  <link rel="stylesheet" href="/styles.css">',
    "</head>",
    "<body>",
    '  <div id="bench-root"></div>',
    '  <script type="module" src="./app.js"></script>',
    "</body>",
    "</html>",
    "",
  ].join("\n");
}

async function buildWebuiLightApp({ distDir }) {
  const { Protocol, buildWebuiProtocol, createRuntimeDefines, addons } = await loadWorkspaceWebui();

  const id = "webui-light";
  const outDir = resolve(distDir, id);
  const stagingDir = resolve(distDir, `_staging_${id}`);
  await rm(stagingDir, { force: true, recursive: true });
  await rm(outDir, { force: true, recursive: true });
  await mkdir(outDir, { recursive: true });

  try {
    await cp(resolve(here, "apps", "webui-light", "src"), stagingDir, {
      recursive: true,
    });

    const built = buildWebuiProtocol({
      appDir: stagingDir,
      css: "style",
      dom: "light",
      entry: "index.html",
      minify: true,
      plugin: "webui",
    });

    const protocol = new Protocol(built.protocol, { plugin: "webui" });
    const renderedHtml = protocol
      .render(INITIAL_WEBUI_STATE, { requestPath: "/" })
      .toString("utf8");
    await writeFile(resolve(outDir, "index.html"), renderedHtml, "utf8");

    const { bundleBytes } = await bundleBrowserEntry({
      entryPoint: resolve(here, "apps", "webui-light", "entry.ts"),
      outfile: resolve(outDir, "app.js"),
      define: createRuntimeDefines(built),
      useWorkspaceSrc: true,
    });

    return {
      addons,
      bundleBytes,
      frameworkSource: "workspace-src",
      version: readFrameworkVersion(),
    };
  } finally {
    await rm(stagingDir, { force: true, recursive: true });
  }
}

async function buildWebuiLightAotApp({ distDir }) {
  const { Protocol, buildWebuiProtocol, createRuntimeDefines, addons } = await loadWorkspaceWebui();

  const id = "webui-light-aot";
  const outDir = resolve(distDir, id);
  const stagingDir = resolve(distDir, `_staging_${id}`);
  await rm(stagingDir, { force: true, recursive: true });
  await rm(outDir, { force: true, recursive: true });
  await mkdir(outDir, { recursive: true });

  try {
    await cp(resolve(here, "apps", "webui-light", "src"), stagingDir, {
      recursive: true,
    });

    const built = buildWebuiProtocol({
      appDir: stagingDir,
      css: "style",
      dom: "light",
      entry: "index.html",
      minify: true,
      plugin: "webui",
      emitJsClient: true,
    });
    if (!built.jsClientFiles || !built.jsClientEntry) {
      throw new Error("buildWebuiProtocol({ emitJsClient: true }) did not return split jsClientFiles");
    }
    for (const [relPath, content] of Object.entries(built.jsClientFiles)) {
      const dest = resolve(stagingDir, relPath);
      await mkdir(dirname(dest), { recursive: true });
      await writeFile(dest, content, "utf8");
    }
    const clientModulePath = resolve(stagingDir, built.jsClientEntry);

    const protocol = new Protocol(built.protocol, { plugin: "webui" });
    const renderedHtml = protocol
      .render(INITIAL_WEBUI_STATE, { requestPath: "/" })
      .toString("utf8");
    await writeFile(resolve(outDir, "index.html"), renderedHtml, "utf8");

    const aotEntryPath = resolve(here, "..", "..", "src", "aot", "index.ts");
    const aotRuntimePath = resolve(here, "..", "..", "src", "aot", "runtime.ts");
    const aotAliasPlugin = {
      name: "webui-aot-alias",
      setup(build) {
        build.onResolve(
          { filter: /^@microsoft\/webui-framework(\/runtime\.js)?$/ },
          () => ({ path: aotEntryPath }),
        );
        build.onResolve(
          { filter: /^@microsoft\/webui-framework\/aot-runtime\.js$/ },
          () => ({ path: aotRuntimePath }),
        );
      },
    };

    const deepLeafPath = resolve(here, "apps", "webui-light", "src", "deep-leaf", "deep-leaf.ts")
      .replaceAll("\\", "/");
    const benchAppPath = resolve(here, "apps", "webui-light", "src", "bench-app", "bench-app.ts")
      .replaceAll("\\", "/");
    const clientPath = clientModulePath.replaceAll("\\", "/");

    const { bundleBytes } = await bundleBrowserEntry({
      stdin: {
        contents: [
          `import { startRuntime } from "@microsoft/webui-framework/aot.js";`,
          `import { registerAotClient } from "${clientPath}";`,
          `import "${deepLeafPath}";`,
          `import "${benchAppPath}";`,
          `registerAotClient();`,
          `startRuntime();`,
        ].join("\n"),
        resolveDir: resolve(here, "apps", "webui-light"),
        sourcefile: "entry-aot.ts",
        loader: "ts",
      },
      outfile: resolve(outDir, "app.js"),
      define: createRuntimeDefines(built),
      plugins: [aotAliasPlugin],
      useWorkspaceSrc: true,
    });

    return {
      addons,
      bundleBytes,
      frameworkSource: "workspace-src-aot",
      version: readFrameworkVersion(),
    };
  } finally {
    await rm(stagingDir, { force: true, recursive: true });
  }
}

async function buildVanillaApp({ distDir, framework }) {
  const outDir = resolve(distDir, framework.id);
  await rm(outDir, { force: true, recursive: true });
  await mkdir(outDir, { recursive: true });
  await writeFile(
    resolve(outDir, "index.html"),
    standardShellHtml(framework.label),
    "utf8",
  );

  const { bundleBytes } = await bundleBrowserEntry({
    entryPoint: resolve(here, "apps", "vanilla", "entry.mjs"),
    outfile: resolve(outDir, "app.js"),
    useWorkspaceSrc: false,
  });

  return {
    bundleBytes,
    frameworkSource: "reference",
    version: null,
  };
}

export function resolveFrameworkSpecs(frameworkIds) {
  const builtinById = new Map(BUILTIN_FRAMEWORKS.map((fw) => [fw.id, fw]));
  const specs = [];
  const seen = new Set();

  for (const id of frameworkIds) {
    if (seen.has(id)) continue;
    const spec = builtinById.get(id);
    if (!spec) {
      throw new RangeError(
        `Unknown framework '${id}'. Available frameworks: ${
          BUILTIN_FRAMEWORKS.map((fw) => fw.id).join(", ")
        }`,
      );
    }
    seen.add(id);
    specs.push(spec);
  }

  return Object.freeze(specs);
}

export async function buildDomOpsApps(
  frameworkSpecs,
  { distDir = DEFAULT_DIST_DIR } = {},
) {
  await mkdir(distDir, { recursive: true });
  const stylesCss = await readFile(resolve(here, "shared", "styles.css"), "utf8");
  await writeFile(resolve(distDir, "styles.css"), stylesCss, "utf8");

  const artifacts = {};
  for (const framework of frameworkSpecs) {
    if (framework.id === "webui-light") {
      artifacts[framework.id] = await buildWebuiLightApp({ distDir });
    } else if (framework.id === "webui-light-aot") {
      artifacts[framework.id] = await buildWebuiLightAotApp({ distDir });
    } else if (framework.id === "vanilla") {
      artifacts[framework.id] = await buildVanillaApp({ distDir, framework });
    } else {
      throw new Error(`Unsupported framework '${framework.id}'`);
    }
  }

  return Object.freeze({
    artifacts,
    distDir,
    repoRoot: REPO_ROOT,
  });
}
