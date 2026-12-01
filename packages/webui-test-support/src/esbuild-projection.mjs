// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { createHash } from 'node:crypto';
import { existsSync, lstatSync, mkdirSync, readFileSync, realpathSync, renameSync, writeFileSync } from 'node:fs';
import path from 'node:path';

const framework = '@microsoft/webui-framework';
const extensions = {
  '.js': 'js', '.cjs': 'js', '.mjs': 'js', '.jsx': 'jsx',
  '.ts': 'ts', '.cts': 'ts', '.mts': 'ts', '.tsx': 'tsx',
  '.css': 'css', '.json': 'json', '.txt': 'text', '.wasm': 'file',
};
const script = new Set(['js', 'jsx', 'ts', 'tsx']);

export function sha256(bytes) {
  return `sha256:${createHash('sha256').update(bytes).digest('hex')}`;
}

function projectKey(root, file) {
  const key = path.relative(root, file);
  if (!key || key === '..' || key.startsWith(`..${path.sep}`) || path.isAbsolute(key)) {
    throw new Error(`Projection artifact is not inside the application build root: ${file}`);
  }
  return key.split(path.sep).join('/');
}

function packageName(file, root, cache) {
  let dir = path.dirname(file);
  const visited = [];
  let name;
  for (;;) {
    if (cache.has(dir)) {
      name = cache.get(dir);
      break;
    }
    visited.push(dir);
    const metadata = path.join(dir, 'package.json');
    if (existsSync(metadata)) {
      name = JSON.parse(readFileSync(metadata, 'utf8')).name;
      break;
    }
    if (dir === root) break;
    dir = path.dirname(dir);
  }
  for (const dir of visited) cache.set(dir, name);
  return name;
}

/** Capture esbuild's own evidence; WebUI only proves the captured result. */
export function esbuildProjection({ root, manifestPath, entries, compileProjection, complete }) {
  const captured = new Map();
  return {
    name: 'example-state-projection',
    setup(build) {
      const loaders = build.initialOptions.loader ?? {};
      build.onLoad({ filter: /./, namespace: 'file' }, ({ path: file, suffix, with: attributes }) => {
        if (suffix) throw new Error(`Projection does not support a queried physical input: ${file}${suffix}`);
        const ext = path.extname(file);
        const loader = loaders[ext] ?? extensions[ext];
        if (!loader) return;
        const id = projectKey(root, realpathSync(file));
        const contents = readFileSync(file);
        const syntax = script.has(loader) ? loader : undefined;
        const hash = sha256(contents);
        const previous = captured.get(id);
        if (previous && (previous.syntax !== syntax || previous.hash !== hash)) {
          throw new Error(`esbuild loaded conflicting representations of ${id}`);
        }
        captured.set(id, { id, hash, syntax, opaque: syntax === undefined });
        if (loader === 'css' && attributes.type === 'css') {
          return {
            contents: `const sheet = new CSSStyleSheet(); sheet.replaceSync(${JSON.stringify(contents.toString('utf8'))}); export default sheet;`,
            loader: 'js', watchFiles: [file],
          };
        }
        return { contents, loader, watchFiles: [file] };
      });
      build.onStart(() => captured.clear());
      build.onEnd(async result => {
        if (result.errors.length) return;
        const metafile = result.metafile;
        const files = result.outputFiles;
        if (!metafile || !files) throw new Error('Expected esbuild metafile and exact output buffers.');
        const caches = new Map();
        const keys = new Map(Object.keys(metafile.inputs).map(name => {
          const file = realpathSync(path.resolve(root, name));
          return [name, { file, id: projectKey(root, file) }];
        }));
        const modules = Object.entries(metafile.inputs).map(([name, meta]) => {
          const { id, file } = keys.get(name);
          const input = captured.get(id);
          if (!input) throw new Error(`esbuild did not capture original input bytes for ${id}`);
          return {
            ...input,
            packageName: packageName(file, root, caches),
            imports: meta.imports.map(edge => {
              const target = keys.get(edge.path);
              if (!edge.external && (!target || !edge.original)) {
                throw new Error(`esbuild did not report original and resolved imports for ${id}: ${edge.path}`);
              }
              const specifier = edge.original ?? edge.path;
              return {
                specifier,
                resolved: edge.external ? undefined : target.id,
                external: edge.external,
                dynamic: edge.kind === 'dynamic-import',
                packageName: edge.external && (specifier === framework || specifier.startsWith(`${framework}/`))
                  ? framework : undefined,
              };
            }),
          };
        });
        const outDir = build.initialOptions.outdir;
        const publicPath = build.initialOptions.publicPath;
        const entryClosures = Object.create(null);
        const outputKeys = new Set(Object.keys(metafile.outputs));
        const authoredEntries = new Set(entries.map(file => projectKey(root, realpathSync(file))));
        for (const [file, info] of Object.entries(metafile.outputs)) {
          for (const edge of info.imports) {
            if (!edge.external && !outputKeys.has(edge.path) && publicPath && edge.path.startsWith(publicPath)) {
              edge.path = projectKey(root, path.resolve(outDir, edge.path.slice(publicPath.length).replace(/^[/\\]/, '')));
            }
          }
          if (info.entryPoint && !authoredEntries.has(keys.get(info.entryPoint)?.id)) {
            // Dynamic targets have an entryPoint in esbuild's metafile too.
            continue;
          }
          if (info.entryPoint) entryClosures[file] = [];
        }
        for (const entry of Object.keys(entryClosures)) {
          const seen = new Set([entry]);
          for (const file of seen) {
            for (const edge of metafile.outputs[file].imports) {
              if (!edge.external && edge.kind === 'import-statement') {
                if (!outputKeys.has(edge.path)) throw new Error(`Unknown static esbuild output: ${edge.path}`);
                seen.add(edge.path);
              }
            }
          }
          seen.delete(entry);
          entryClosures[entry] = [...seen].sort((a, b) =>
            metafile.outputs[b].bytes - metafile.outputs[a].bytes || Buffer.compare(Buffer.from(a), Buffer.from(b)));
        }
        const membershipByPath = new Map(Object.entries(metafile.outputs).map(([file, info]) => [
          path.resolve(root, file),
          Object.entries(info.inputs).filter(([, info]) => info.bytesInOutput > 0).map(([name]) => keys.get(name).id),
        ]));
        const manifestKey = projectKey(root, manifestPath);
        const artifactKeys = new Set(modules.map(module => module.id));
        if (artifactKeys.has(manifestKey)) throw new Error('Projection manifest conflicts with a source input.');
        artifactKeys.add(manifestKey);
        const outputs = files.map(file => {
          const key = projectKey(root, file.path);
          if (artifactKeys.has(key)) throw new Error(`Projection artifact path collides: ${key}`);
          artifactKeys.add(key);
          return { path: key, hash: sha256(file.contents), modules: membershipByPath.get(file.path) ?? [] };
        });
        for (const file of files) {
          mkdirSync(path.dirname(file.path), { recursive: true });
          const parent = path.dirname(file.path);
          const previous = lstatSync(file.path, { throwIfNoEntry: false });
          if (realpathSync(parent) !== parent || (previous && !previous.isFile())) {
            throw new Error(`Projection output must use a canonical path: ${file.path}`);
          }
        }
        for (const file of files) writeFileSync(file.path, file.contents);
        const proof = await compileProjection({
          schema: 'webui.projection-input/v1',
          project: root,
          manifestPath: manifestKey,
          adapter: { name: 'esbuild', bundler: `esbuild@${build.esbuild.version}` },
          entries: entries.map(file => projectKey(root, realpathSync(file))),
          modules,
          outputs,
          entryClosures,
        });
        const staged = `${manifestPath}.${process.pid}.tmp`;
        writeFileSync(staged, JSON.stringify(proof.manifest));
        renameSync(staged, manifestPath);
        complete(proof);
      });
    },
  };
}
