// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtemp, mkdir, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { test } from "node:test";
import { build as bundle, version } from "esbuild";
import { Protocol } from "@microsoft/webui";
import { compileProjection, prepareBuild, type ProjectionInput } from "@microsoft/webui/build.js";

const hash = (bytes: Uint8Array) => `sha256:${createHash("sha256").update(bytes).digest("hex")}`;
const framework = "@microsoft/webui-framework";

test("native producer proves an esbuild graph and binds final browser bytes", async t => {
  const project = await mkdtemp(path.join(tmpdir(), "webui-external-projection-"));
  t.after(() => rm(project, { recursive: true, force: true }));
  const sources = {
    "index.ts": "import './counter.js'; import('./feature.js');",
    "counter.ts": `import { WebUIElement, observable } from '${framework}';
      class Counter extends WebUIElement { @observable count = 0; }
      Counter.define('app-counter');`,
    "feature.ts": "console.log('lazy feature');",
  };
  await Promise.all(Object.entries(sources).map(([file, source]) => writeFile(path.join(project, file), source)));
  await writeFile(path.join(project, "app-counter.html"), "<p>{{count}}</p>");
  await writeFile(path.join(project, "app-counter.ts"), "export {};");
  await writeFile(path.join(project, "index.html"),
    '<html><head></head><body><app-counter></app-counter><script type="module" src="/index.js"></script></body></html>');
  await mkdir(path.join(project, "dist"));

  const captured = new Map<string, string>();
  const actual = await bundle({
    absWorkingDir: project, entryPoints: ["index.ts"], outdir: "dist", bundle: true,
    format: "esm", splitting: true, metafile: true, write: false, external: [framework],
    tsconfigRaw: { compilerOptions: { experimentalDecorators: true, useDefineForClassFields: false } },
    plugins: [{
      name: "capture-original-input",
      setup(build) {
        build.onLoad({ filter: /\.ts$/ }, async ({ path: file }) => {
          const contents = await readFile(file);
          captured.set(path.basename(file), hash(contents));
          return { loader: "ts", contents };
        });
      },
    }],
  });
  const input: ProjectionInput = {
    schema: "webui.projection-input/v1",
    project,
    manifestPath: "dist/proof.json",
    adapter: { name: "esbuild", bundler: `esbuild@${version}` },
    entries: ["index.ts"],
    modules: Object.entries(actual.metafile.inputs).map(([id, module]) => ({
      id,
      hash: captured.get(id),
      imports: module.imports.map(edge => ({
        specifier: edge.original ?? edge.path,
        resolved: edge.external ? undefined : edge.path,
        dynamic: edge.kind === "dynamic-import",
        external: edge.external,
        packageName: edge.external && edge.path === framework ? framework : undefined,
      })),
    })),
    outputs: await Promise.all(Object.entries(actual.metafile.outputs).map(async ([key, output]) => {
      const file = actual.outputFiles.find(file => path.basename(file.path) === path.basename(key));
      assert.ok(file);
      await writeFile(file.path, file.contents);
      return { path: key, hash: hash(file.contents), modules: Object.keys(output.inputs) };
    })),
  };
  const proof = await compileProjection(input);
  assert.ok(!(await readdir(path.join(project, "dist"))).includes("proof.json"));
  assert.deepEqual(proof.manifest.components["app-counter"], {
    module: "counter.ts", outputs: ["dist/index.js"], hydrationKeys: ["count"], navigationKeys: ["count"],
  });
  const options = { appDir: project, plugin: "webui" };
  const prepared = prepareBuild(options);
  const result = prepared.finish({
    projectionManifestObjects: [{ path: proof.manifestPath, manifest: proof.manifest }],
  });
  const html = new Protocol(result.protocol, { plugin: "webui" }).render({
    count: 7, unrelated: "do not hydrate",
  }).toString();
  const payload = html.match(/id="webui-data"[^>]*>(.*?)<\/script>/s);
  assert.ok(payload);
  assert.deepEqual(JSON.parse(payload[1]!).state, { count: 7 });

  const reversed = await compileProjection({
    ...input, modules: [...input.modules].reverse().map(module => ({ ...module, imports: [...(module.imports ?? [])].reverse() })),
    outputs: [...input.outputs].reverse(),
  });
  assert.equal(reversed.manifest.buildId, proof.manifest.buildId);
  await assert.rejects(compileProjection({ ...input, entries: ["missing.ts"] }), /PROJ-C013/);
  await assert.rejects(compileProjection({ ...input, manifestPath: "../proof.json" }), /PROJ-E001/);
  await assert.rejects(compileProjection({
    ...input, outputs: input.outputs.map(output => ({ ...output, modules: [] })),
  }).then(manifest => prepareBuild(options).finish({
    projectionManifestObjects: [{ path: manifest.manifestPath, manifest: manifest.manifest }],
  })), /PROJ-B001/);

  await writeFile(path.join(project, "counter.ts"), "// modified");
  await assert.rejects(compileProjection(input), /PROJ-M003.*counter.ts/);
  await writeFile(path.join(project, "counter.ts"), sources["counter.ts"]);
  await writeFile(path.join(project, "dist/index.js"), "// modified");
  await assert.rejects(compileProjection(input), /PROJ-M004.*index.js/);
  assert.throws(() => prepareBuild(options).finish({
    projectionManifestObjects: [{ path: proof.manifestPath, manifest: proof.manifest }],
  }), /PROJ-M004/);
});
