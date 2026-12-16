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

test("prepareBuild() + compileProjection() inlines #762 Light leaves, expands w-inline fragments, and unwraps Light root @event", async t => {
  const project = await realpath(await mkdtemp(path.join(tmpdir(), "webui-prepare-inline-")));
  t.after(() => rm(project, { recursive: true, force: true }));

  await mkdir(path.join(project, "src/row-list"), { recursive: true });
  await mkdir(path.join(project, "src/status-leaf"), { recursive: true });
  await mkdir(path.join(project, "src/ui-btn"), { recursive: true });
  await mkdir(path.join(project, "dist"), { recursive: true });

  await writeFile(
    path.join(project, "src/index.html"),
    '<!doctype html><html><head></head><body><row-list></row-list><script type="module" src="/index.js"></script></body></html>',
  );
  await writeFile(
    path.join(project, "src/row-list/row-list.html"),
    '<template @click="{onRowClick($event)}"><div class="bar"><ui-btn variant="primary" class="extra">Run</ui-btn></div><status-leaf label="{{status}}"></status-leaf></template>',
  );
  const rowListTs = `import { WebUIElement, observable } from '${framework}';
export class RowList extends WebUIElement {
  @observable status = '';
  onRowClick(_e: Event): void {}
}
RowList.define('row-list');`;
  const entryTs = "import './row-list/row-list.js';\n";
  await writeFile(path.join(project, "src/row-list/row-list.ts"), rowListTs);
  await writeFile(path.join(project, "src/index.ts"), entryTs);
  await writeFile(
    path.join(project, "src/status-leaf/status-leaf.html"),
    '<span class="status-text">{{label}}</span>',
  );
  await writeFile(
    path.join(project, "src/status-leaf/status-leaf.css"),
    "status-leaf .status-text { font-weight: 600; }",
  );
  await writeFile(
    path.join(project, "src/ui-btn/ui-btn.html"),
    '<template w-inline><button type="button" class="btn btn--{{variant}}"><slot>Default</slot></button></template>',
  );

  const prepared = prepareBuild({
    appDir: path.join(project, "src"),
    dom: "light",
    css: "style",
    plugin: "webui",
  });

  const captured = new Map<string, string>();
  const builtBundle = await bundle({
    absWorkingDir: project,
    entryPoints: ["src/index.ts"],
    outdir: "dist",
    bundle: true,
    format: "esm",
    metafile: true,
    write: false,
    external: [framework],
    tsconfigRaw: { compilerOptions: { experimentalDecorators: true, useDefineForClassFields: false } },
    plugins: [{
      name: "capture",
      setup(b) {
        b.onLoad({ filter: /\.ts$/ }, async ({ path: file }) => {
          const contents = await readFile(file);
          const rel = path.relative(project, await realpath(file)).replaceAll("\\", "/");
          captured.set(rel, hash(contents));
          return { loader: "ts", contents };
        });
      },
    }],
  });

  const outputs = await Promise.all(
    Object.entries(builtBundle.metafile.outputs).map(async ([outKey, outMeta]) => {
      const file = builtBundle.outputFiles.find(f => path.basename(f.path) === path.basename(outKey))!;
      await writeFile(file.path, file.contents);
      return {
        path: outKey.replaceAll("\\", "/"),
        hash: hash(file.contents),
        modules: Object.keys(outMeta.inputs).map(k => k.replaceAll("\\", "/")),
      };
    }),
  );

  const proof = await compileProjection({
    schema: "webui.projection-input/v1",
    project,
    manifestPath: "dist/projection.json",
    adapter: { name: "esbuild", bundler: `esbuild@${version}` },
    entries: ["src/index.ts"],
    modules: Object.entries(builtBundle.metafile.inputs).map(([rawId, mod]) => {
      const id = rawId.replaceAll("\\", "/");
      return {
        id,
        hash: captured.get(id),
        imports: mod.imports.map(edge => ({
          specifier: edge.original ?? edge.path,
          resolved: edge.external ? undefined : edge.path.replaceAll("\\", "/"),
          dynamic: edge.kind === "dynamic-import",
          external: edge.external,
          packageName: edge.external && edge.path === framework ? framework : undefined,
        })),
      };
    }),
    outputs,
  });

  const result = prepared.finish({
    projectionManifestObjects: [{ path: proof.manifestPath, manifest: proof.manifest }],
  });

  const html = new Protocol(result.protocol, { plugin: "webui" })
    .render({ status: "Ready", ignored: "secret" })
    .toString();
  const dataMatch = html.match(/id="webui-data"[^>]*>(.*?)<\/script>/s);
  assert.ok(dataMatch);
  const data = JSON.parse(dataMatch[1]!);

  // 1. Exact state projection preserved
  assert.deepEqual(data.state, { status: "Ready" });
  // 2. Both `#762` `status-leaf` AND `<template w-inline>` `ui-btn` omitted from client templates!
  assert.equal(data.templates["status-leaf"], undefined);
  assert.equal(data.templates["ui-btn"], undefined);
  // 3. Root `<template @click>` unwrapped into `re` on `row-list`!
  assert.deepEqual(data.templates["row-list"].re, [["click", "onRowClick", [["e"]]]]);
  assert.ok(!html.replace(dataMatch[0], "").includes("<template"));
  assert.ok(!html.includes("<ui-btn"));
  assert.match(html, /<button type="button" class="btn btn--primary extra">Run<\/button>/);
  assert.match(html, /<status-leaf[^>]*><span class="status-text">Ready<\/span><\/status-leaf>/);
});
