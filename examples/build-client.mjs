// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Run the examples' application-owned esbuild and finalize WebUI separately.
 */
import { createRequire } from "node:module";
import { existsSync, mkdirSync, readFileSync, realpathSync, renameSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { buildExampleClient } from "../packages/webui-test-support/src/esbuild-client.mjs";

const workspaceRoot = realpathSync(fileURLToPath(new URL("../", import.meta.url)));

let buildTools;

function resolveImportEntry(require, packageName, subpath) {
  const packageSegments = packageName.split("/");
  for (const searchPath of require.resolve.paths(packageName) ?? []) {
    const packageRoot = path.join(searchPath, ...packageSegments);
    const packageJsonPath = path.join(packageRoot, "package.json");
    if (!existsSync(packageJsonPath)) continue;
    const packageJson = JSON.parse(readFileSync(packageJsonPath, "utf8"));
    const target = packageJson.exports?.[subpath]?.import?.default;
    if (typeof target === "string") {
      return pathToFileURL(path.resolve(packageRoot, target)).href;
    }
  }
  throw new Error(
    `Cannot resolve ${packageName}${subpath.slice(1)} from ${process.cwd()}`,
  );
}

async function loadBuildTools() {
  if (buildTools) return buildTools;
  const require = createRequire(
    pathToFileURL(path.join(process.cwd(), "package.json")),
  );
  const { compileProjection, createRuntimeDefines, prepareBuild } = await import(
    resolveImportEntry(require, "@microsoft/webui", "./build.js")
  );
  buildTools = { esbuild: require("esbuild"), compileProjection, createRuntimeDefines, prepareBuild };
  return buildTools;
}

/** Compile templates once, bundle their generated inputs, then finalize projection. */
export async function runWebUIBuild({
  outDir = "dist",
  metafilePath,
  clientOptions = {},
  ...options
} = {}) {
  if (process.argv.includes("--watch")) {
    throw new Error("runWebUIBuild is a production build; use the existing client/server watchers for development.");
  }
  const { prepareBuild, createRuntimeDefines } = await loadBuildTools();
  const prepared = prepareBuild({
    appDir: "src",
    modulesOut: ".webui",
    ...options,
    metafile: Boolean(metafilePath),
  });
  prepared.writeModules();
  const client = await runWebUIClientBuild({
    outDir,
    ...clientOptions,
    defines: {
      ...createRuntimeDefines(prepared),
      ...clientOptions.defines,
    },
  });
  const result = prepared.finish({ projectionManifests: [client.manifestPath] });
  mkdirSync(outDir, { recursive: true });
  for (let i = 0; i < result.cssFiles.length; i += 2) {
    writeFileSync(path.join(outDir, result.cssFiles[i]), result.cssFiles[i + 1]);
  }
  for (const pack of result.lazyPackFiles ?? []) {
    const file = path.join(outDir, pack.path);
    mkdirSync(path.dirname(file), { recursive: true });
    if (!existsSync(file) || readFileSync(file, "utf8") !== pack.content) {
      writeFileSync(file, pack.content);
    }
  }
  if (metafilePath) writeFileSync(metafilePath, result.metafile);
  for (const warning of result.warnings) console.warn(warning);
  const protocol = path.join(outDir, "protocol.bin");
  const staged = `${protocol}.${process.pid}.tmp`;
  writeFileSync(staged, result.protocol);
  renameSync(staged, protocol);
  return { result, client };
}

function defaultPrepareOptions() {
  const pkgPath = path.resolve("package.json");
  const pkg = existsSync(pkgPath) ? JSON.parse(readFileSync(pkgPath, "utf8")) : {};
  const deps = { ...pkg.dependencies, ...pkg.devDependencies };
  const theme = deps["@microsoft/webui-examples-theme"]
    ? "@microsoft/webui-examples-theme"
    : undefined;
  return {
    appDir: "src",
    modulesOut: ".webui",
    plugin: "webui",
    minify: true,
    ...(theme ? { theme } : {}),
  };
}

export async function runWebUIClientBuild(options = {}) {
  const { esbuild, compileProjection, createRuntimeDefines, prepareBuild } = await loadBuildTools();
  const watch = process.argv.includes("--watch");
  const { runtimeFeatures, defines, prepare, ...rest } = options;
  const development = rest.development ?? watch;
  let prepared;
  if (prepare) {
    prepared = prepareBuild({
      ...defaultPrepareOptions(),
      ...(typeof prepare === "object" ? prepare : {}),
    });
    prepared.writeModules();
  }
  const baseDefines = runtimeFeatures !== undefined
    ? createRuntimeDefines(runtimeFeatures, { development })
    : prepared
      ? createRuntimeDefines(prepared, { development })
      : undefined;
  const mergedDefines = baseDefines ? { ...baseDefines, ...defines } : defines;
  return buildExampleClient(esbuild, compileProjection, {
    project: workspaceRoot,
    entries: { index: path.resolve("src/index.ts") },
    outDir: path.resolve("dist"),
    color: process.argv.includes("--color=true") ? true : undefined,
    ...rest,
    ...(mergedDefines ? { defines: mergedDefines } : {}),
  }, watch);
}

const invokedPath = process.argv[1];
if (
  invokedPath &&
  import.meta.url === pathToFileURL(path.resolve(invokedPath)).href
) {
  await runWebUIClientBuild({ prepare: existsSync(path.resolve("src/index.html")) });
}
