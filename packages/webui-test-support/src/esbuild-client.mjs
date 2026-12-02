// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { realpathSync } from "node:fs";
import path from "node:path";
import { esbuildProjection } from "./esbuild-projection.mjs";
import { minifyClient } from "../../../examples/minify-client.mjs";

export async function buildExampleClient(esbuild, compileProjection, options, watch = false) {
  const {
    project, entries, outDir, manifestPath,
    format = "esm", development = watch, minify = !watch, sourcemap = watch ? "file" : "none",
    defines, aliases, loaders, entryNames, chunkNames, write = true, ...optionsForEsbuild
  } = options;
  const root = realpathSync(project);
  const output = path.resolve(outDir);
  const entryPoints = Object.fromEntries(Object.entries(entries).map(([key, file]) => [key, path.resolve(root, file)]));
  if (!write) throw new Error("Exact projection requires browser outputs on disk.");
  let proof;
  const buildOptions = {
    ...optionsForEsbuild,
    absWorkingDir: root,
    entryPoints,
    outdir: output,
    format,
    bundle: true,
    splitting: format === "esm",
    write: false,
    metafile: true,
    target: optionsForEsbuild.target ?? "es2022",
    supported: { "import-attributes": true },
    charset: "ascii",
    sourcemap: ({ none: false, file: "linked", hidden: "external" })[sourcemap] ?? sourcemap,
    define: { __WEBUI_DEV__: String(development), ...defines },
    alias: aliases,
    loader: loaders,
    entryNames: entryNames?.replace(/\.js$/, ""),
    chunkNames: chunkNames?.replace(/\.js$/, ""),
    plugins: [
      ...(minify ? [minifyClient()] : []),
      esbuildProjection({
        root, manifestPath: path.resolve(manifestPath ?? path.join(output, "webui-projection.json")),
        entries: Object.values(entryPoints), compileProjection, complete: result => { proof = result; },
      }),
    ],
  };
  if (watch) {
    const context = await esbuild.context(buildOptions);
    await context.watch();
    return context;
  }
  const result = await esbuild.build(buildOptions);
  if (!proof) throw new Error("esbuild completed without projection proof.");
  return { ...result, ...proof, files: result.outputFiles };
}
