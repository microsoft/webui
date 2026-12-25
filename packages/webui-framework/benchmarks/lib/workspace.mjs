// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { execFileSync } from "node:child_process";
import { existsSync, statSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, relative, resolve } from "node:path";
import process from "node:process";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
export const BENCHMARKS_DIR = resolve(here, "..");
export const FRAMEWORK_PKG_DIR = resolve(BENCHMARKS_DIR, "..");
export const REPO_ROOT = resolve(FRAMEWORK_PKG_DIR, "..", "..");

const requireFromFramework = createRequire(
  resolve(FRAMEWORK_PKG_DIR, "package.json"),
);

export const LICENSE_BANNER = Object.freeze({
  js: "// Copyright (c) Microsoft Corporation.\n// Licensed under the MIT license.",
});

export function loadEsbuild() {
  const supportRequire = createRequire(
    resolve(FRAMEWORK_PKG_DIR, "..", "webui-test-support", "package.json"),
  );
  return supportRequire("esbuild");
}

export function loadChromium() {
  return requireFromFramework("@playwright/test").chromium;
}

export function readFrameworkVersion() {
  try {
    const pkg = requireFromFramework("./package.json");
    return typeof pkg.version === "string" ? pkg.version : null;
  } catch {
    return null;
  }
}

export function readGitShortSha(directory = REPO_ROOT) {
  try {
    const sha = execFileSync("git", ["--no-pager", "rev-parse", "--short=12", "HEAD"], {
      cwd: directory,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    }).trim();
    return sha.length > 0 ? sha : null;
  } catch {
    return null;
  }
}

function nativeAddonFilename() {
  if (process.platform === "win32") return "webui_node.dll";
  if (process.platform === "darwin") return "libwebui_node.dylib";
  return "libwebui_node.so";
}

/**
 * Resolve a freshly built local Cargo native addon so workspace Rust edits are
 * picked up immediately instead of falling back to a stale platform package.
 */
export function resolveLocalWorkspaceAddon(
  kind,
  rootDir = REPO_ROOT,
  env = process.env,
) {
  const envKey = kind === "build-addon" ? "WEBUI_BUILD_ADDON_PATH" : "WEBUI_ADDON_PATH";
  if (env[envKey]) {
    return env[envKey];
  }

  const targetRoot = env.CARGO_TARGET_DIR
    ? resolve(rootDir, env.CARGO_TARGET_DIR)
    : resolve(rootDir, "target");
  const addonBase = kind === "build-addon"
    ? resolve(targetRoot, "node-build")
    : targetRoot;
  const filename = nativeAddonFilename();

  const releasePath = resolve(addonBase, "release", filename);
  const debugPath = resolve(addonBase, "debug", filename);
  const hasRelease = existsSync(releasePath);
  const hasDebug = existsSync(debugPath);

  if (hasRelease && hasDebug) {
    const releaseMtime = statSync(releasePath).mtimeMs;
    const debugMtime = statSync(debugPath).mtimeMs;
    return debugMtime > releaseMtime ? debugPath : releasePath;
  }
  if (hasRelease) return releasePath;
  if (hasDebug) return debugPath;
  return null;
}

/**
 * Load the local workspace `@microsoft/webui` protocol compiler and renderer,
 * pinning `WEBUI_ADDON_PATH` / `WEBUI_BUILD_ADDON_PATH` to the newest local
 * Cargo addon outputs when not explicitly overridden.
 */
export async function loadWorkspaceWebui() {
  const webuiDistDir = resolve(REPO_ROOT, "packages", "webui", "dist");
  const indexPath = resolve(webuiDistDir, "index.js");
  const buildPath = resolve(webuiDistDir, "build.js");

  if (!existsSync(indexPath) || !existsSync(buildPath)) {
    throw new Error(
      `Local @microsoft/webui build output not found at '${webuiDistDir}'. `
        + "Run 'cargo xtask bench dom-ops --rebuild' or 'cargo xtask build-node-addons --release && pnpm --filter @microsoft/webui build'.",
    );
  }

  const runtimeAddon = resolveLocalWorkspaceAddon("addon");
  const buildAddon = resolveLocalWorkspaceAddon("build-addon");
  if (runtimeAddon && !process.env.WEBUI_ADDON_PATH) {
    process.env.WEBUI_ADDON_PATH = runtimeAddon;
  }
  if (buildAddon && !process.env.WEBUI_BUILD_ADDON_PATH) {
    process.env.WEBUI_BUILD_ADDON_PATH = buildAddon;
  }

  try {
    const [{ Protocol }, { build: buildWebuiProtocol, createRuntimeDefines }] = await Promise.all([
      import(pathToFileURL(indexPath).href),
      import(pathToFileURL(buildPath).href),
    ]);
    return {
      Protocol,
      buildWebuiProtocol,
      createRuntimeDefines,
      addons: {
        runtime: process.env.WEBUI_ADDON_PATH ?? null,
        build: process.env.WEBUI_BUILD_ADDON_PATH ?? null,
      },
    };
  } catch (error) {
    const detail = error instanceof Error ? error.message : String(error);
    throw new Error(
      `Failed to load local workspace @microsoft/webui (${detail}). `
        + "Run 'cargo xtask build-node-addons --release && pnpm --filter @microsoft/webui build'.",
      { cause: error },
    );
  }
}

/**
 * Bundle a browser benchmark entry point with esbuild. When `useWorkspaceSrc`
 * is true, maps `@microsoft/webui-framework/*` directly to `src/*.ts` via
 * `tsconfig.test.json` so local edits take effect without rebuilding `dist/`.
 */
export async function bundleBrowserEntry({
  entryPoint,
  stdin,
  outfile,
  define = {},
  plugins = [],
  useWorkspaceSrc = false,
  gitRef = null,
  minify = true,
  target = "chrome120",
  banner = LICENSE_BANNER,
}) {
  const { build: buildEsbuild } = loadEsbuild();
  const effectivePlugins = [...plugins];

  if (gitRef) {
    effectivePlugins.push({
      name: "webui-bench-git-snapshot",
      setup(build) {
        build.onLoad({ filter: /[\\/]webui-framework[\\/]src[\\/].*\.ts$/ }, ({ path }) => ({
          contents: execFileSync(
            "git",
            ["--no-pager", "show", `${gitRef}:${relative(REPO_ROOT, path).replaceAll("\\", "/")}`],
            { cwd: REPO_ROOT, encoding: "utf8" },
          ),
          loader: "ts",
        }));
      },
    });
  }

  const write = Boolean(outfile);
  const options = {
    absWorkingDir: FRAMEWORK_PKG_DIR,
    banner,
    bundle: true,
    conditions: ["browser"],
    define: {
      __WEBUI_DEV__: "false",
      "process.env.NODE_ENV": '"production"',
      ...define,
    },
    format: "esm",
    legalComments: "none",
    metafile: true,
    minify,
    platform: "browser",
    plugins: effectivePlugins,
    target,
    write,
    ...(entryPoint ? { entryPoints: [entryPoint] } : {}),
    ...(stdin ? { stdin } : {}),
    ...(outfile ? { outfile } : {}),
    ...(useWorkspaceSrc ? { tsconfig: resolve(FRAMEWORK_PKG_DIR, "tsconfig.test.json") } : {}),
  };

  const result = await buildEsbuild(options);

  if (useWorkspaceSrc) {
    const inputKeys = Object.keys(result.metafile.inputs).map((key) =>
      key.replaceAll("\\", "/"),
    );
    const resolvedFromSrc = inputKeys.some(
      (key) => key.startsWith("src/") || key.includes("/webui-framework/src/"),
    );
    if (!resolvedFromSrc) {
      throw new Error(
        "Benchmark bundle did not resolve @microsoft/webui-framework from local workspace src/",
      );
    }
  }

  const bundleBytes = Object.values(result.metafile.outputs).reduce(
    (sum, output) => sum + output.bytes,
    0,
  );
  return {
    bundleBytes,
    metafile: result.metafile,
    outputText: write ? null : result.outputFiles?.[0]?.text ?? null,
  };
}
