// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtemp, mkdir, readFile, readdir, realpath, rm, writeFile } from "node:fs/promises";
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

test("documented esbuild workflow proves nested sources, generated lazy modules, and entryClosures", async t => {
  const project = await realpath(await mkdtemp(path.join(tmpdir(), "webui-external-docs-")));
  t.after(() => rm(project, { recursive: true, force: true }));
  const keyOf = async (file: string) =>
    path.relative(project, await realpath(file)).replaceAll("\\", "/");

  await mkdir(path.join(project, "src/counter"), { recursive: true });
  await writeFile(
    path.join(project, "src/index.html"),
    '<html><head></head><body><app-counter></app-counter><script type="module" src="/index.js"></script></body></html>',
  );
  await writeFile(
    path.join(project, "src/counter/app-counter.html"),
    '<p>{{count}}</p><if condition="open" lazy><span>{{serverOnly}}</span></if>',
  );
  await writeFile(path.join(project, "src/shared.ts"), "export const label = 'shared';");
  await writeFile(
    path.join(project, "src/counter/app-counter.ts"),
    `import { WebUIElement, observable } from '${framework}';
     import { label } from '../shared.js';
     export class Counter extends WebUIElement {
       @observable count = 0;
       @observable open = false;
       label = label;
     }
     Counter.define('app-counter');`,
  );
  await writeFile(
    path.join(project, "src/index.ts"),
    "import '../.webui/lazy.webui.js'; import './counter/app-counter.js';",
  );
  await writeFile(
    path.join(project, "src/island.ts"),
    "import { label } from './shared.js'; console.log(label);",
  );

  const prepared = prepareBuild({
    appDir: path.join(project, "src"),
    plugin: "webui",
    modulesOut: path.join(project, ".webui"),
  });
  prepared.writeModules();

  const inputHashes = new Map<string, string>();
  const client = await bundle({
    absWorkingDir: project,
    entryPoints: { index: "src/index.ts", island: "src/island.ts" },
    outdir: "dist",
    bundle: true,
    format: "esm",
    splitting: true,
    metafile: true,
    write: false,
    external: [framework],
    tsconfigRaw: { compilerOptions: { experimentalDecorators: true, useDefineForClassFields: false } },
    plugins: [{
      name: "capture-original-inputs",
      setup(build) {
        build.onLoad({ filter: /\.(?:[cm]?[jt]sx?)$/ }, async ({ path: file }) => {
          const contents = await readFile(file);
          const loader = file.endsWith("tsx") ? "tsx"
            : file.endsWith("ts") ? "ts"
            : file.endsWith("jsx") ? "jsx" : "js";
          inputHashes.set(await keyOf(file), hash(contents));
          return { contents, loader };
        });
      },
    }],
  });

  const inputKeys = new Map<string, string>();
  for (const name of Object.keys(client.metafile.inputs)) {
    inputKeys.set(name, await keyOf(path.resolve(project, name)));
  }
  const outputs = await Promise.all(
    client.outputFiles.map(async (file) => {
      await mkdir(path.dirname(file.path), { recursive: true });
      await writeFile(file.path, file.contents);
      const key = await keyOf(file.path);
      const meta = client.metafile.outputs[key];
      const modules = Object.entries(meta?.inputs ?? {})
        .filter(([, info]) => info.bytesInOutput > 0)
        .map(([name]) => inputKeys.get(name)!);
      return { path: key, hash: hash(file.contents), modules };
    }),
  );
  const sharedChunks = (client.metafile.outputs["dist/index.js"]?.imports ?? [])
    .filter(edge => !edge.external && edge.kind === "import-statement")
    .map(edge => edge.path);
  assert.ok(sharedChunks.length > 0, "expected shared chunk between split entries");

  const input: ProjectionInput = {
    schema: "webui.projection-input/v1",
    project,
    manifestPath: "dist/webui-projection.json",
    adapter: { name: "esbuild", bundler: `esbuild@${version}` },
    entries: ["src/index.ts", "src/island.ts"],
    modules: Object.entries(client.metafile.inputs).map(([name, meta]) => {
      const id = inputKeys.get(name)!;
      return {
        id,
        hash: inputHashes.get(id),
        imports: meta.imports.map((edge) => ({
          specifier: edge.original ?? edge.path,
          resolved: edge.external ? undefined : inputKeys.get(edge.path),
          dynamic: edge.kind === "dynamic-import",
          external: edge.external,
          packageName: edge.external && (edge.path === framework || edge.path.startsWith(`${framework}/`))
            ? framework : undefined,
        })),
      };
    }),
    outputs,
    entryClosures: { "dist/index.js": sharedChunks },
  };

  const proof = await compileProjection(input);
  assert.deepEqual(proof.manifest.components["app-counter"]?.hydrationKeys, ["count", "open"]);
  const result = prepared.finish({
    projectionManifestObjects: [{ path: proof.manifestPath, manifest: proof.manifest }],
  });
  const html = new Protocol(result.protocol, { plugin: "webui" }).render({
    count: 7, open: false, serverOnly: "server-only", unrelated: "dropped",
  }).toString();
  const payload = html.match(/id="webui-data"[^>]*>(.*?)<\/script>/s);
  assert.ok(payload);
  assert.deepEqual(JSON.parse(payload[1]!).state, { count: 7, open: false });
  assert.match(html, /<link rel="modulepreload" href="\/chunk-[^"]+\.js">/);
});
