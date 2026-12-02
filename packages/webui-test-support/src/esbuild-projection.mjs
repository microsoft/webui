// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { createHash } from 'node:crypto';
import { existsSync, lstatSync, mkdirSync, readFileSync, realpathSync, renameSync, rmSync, writeFileSync } from 'node:fs';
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

function isInsideDir(file, dir) {
  const rel = path.relative(dir, file);
  return rel !== '' && rel !== '..' && !rel.startsWith(`..${path.sep}`) && !path.isAbsolute(rel);
}

function resolveFrameworkModules(root, aliases, metafile, keys) {
  const aliasDirs = new Map();
  for (const [specifier, target] of Object.entries(aliases ?? {})) {
    if (specifier !== framework && !specifier.startsWith(`${framework}/`)) continue;
    const candidate = path.resolve(root, target);
    if (!existsSync(candidate)) continue;
    const resolved = realpathSync(candidate);
    aliasDirs.set(resolved, path.dirname(resolved));
  }
  const frameworkModules = new Set();
  if (aliasDirs.size === 0) return frameworkModules;
  const metaById = new Map();
  for (const [name, meta] of Object.entries(metafile.inputs)) {
    const entry = keys.get(name);
    if (entry) metaById.set(entry.id, { file: entry.file, meta });
  }
  const queue = [];
  for (const [id, { file }] of metaById) {
    const dir = aliasDirs.get(file);
    if (dir) {
      frameworkModules.add(id);
      queue.push({ id, dir });
    }
  }
  while (queue.length > 0) {
    const { id, dir } = queue.pop();
    const record = metaById.get(id);
    if (!record) continue;
    for (const edge of record.meta.imports) {
      if (edge.external) continue;
      const target = keys.get(edge.path);
      if (!target || frameworkModules.has(target.id)) continue;
      if (target.file === dir || isInsideDir(target.file, dir)) {
        frameworkModules.add(target.id);
        queue.push({ id: target.id, dir });
      }
    }
  }
  return frameworkModules;
}

function protectExistingManifest(root, manifestPath) {
  const previous = lstatSync(manifestPath, { throwIfNoEntry: false });
  if (!previous) return;
  if (!previous.isFile()) {
    throw new Error(`Projection manifest path must be a regular file: ${manifestPath}`);
  }
  let parsed;
  try {
    parsed = JSON.parse(readFileSync(manifestPath, 'utf8'));
  } catch {
    throw new Error(`Refusing to overwrite an existing non-manifest file: ${manifestPath}`);
  }
  if (parsed?.schema !== 'webui.state-projection/v1' || typeof parsed.root !== 'string') {
    throw new Error(`Refusing to overwrite an existing non-manifest file: ${manifestPath}`);
  }
  let existingRoot;
  try {
    existingRoot = realpathSync(path.resolve(path.dirname(manifestPath), parsed.root));
  } catch {
    throw new Error(`Refusing to overwrite a projection manifest with an invalid root: ${manifestPath}`);
  }
  if (existingRoot !== root) {
    throw new Error(`Refusing to overwrite a projection manifest belonging to another project: ${manifestPath}`);
  }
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
        const frameworkModules = resolveFrameworkModules(root, build.initialOptions.alias, metafile, keys);
        const modules = Object.entries(metafile.inputs).map(([name, meta]) => {
          const { id, file } = keys.get(name);
          const input = captured.get(id);
          if (!input) throw new Error(`esbuild did not capture original input bytes for ${id}`);
          return {
            ...input,
            packageName: frameworkModules.has(id) ? framework : packageName(file, root, caches),
            imports: meta.imports.map(edge => {
              const target = keys.get(edge.path);
              if (!edge.external && (!target || !edge.original)) {
                throw new Error(`esbuild did not report original and resolved imports for ${id}: ${edge.path}`);
              }
              const specifier = edge.original ?? edge.path;
              const isFramework = specifier === framework || specifier.startsWith(`${framework}/`);
              return {
                specifier,
                resolved: edge.external ? undefined : target.id,
                external: edge.external,
                dynamic: edge.kind === 'dynamic-import',
                packageName: isFramework || (!edge.external && frameworkModules.has(target.id))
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
        protectExistingManifest(root, manifestPath);
        const manifestParent = path.dirname(manifestPath);
        mkdirSync(manifestParent, { recursive: true });
        if (realpathSync(manifestParent) !== manifestParent) {
          throw new Error(`Projection manifest must use a canonical directory: ${manifestPath}`);
        }
        const snapshots = files.map(file => {
          mkdirSync(path.dirname(file.path), { recursive: true });
          const parent = path.dirname(file.path);
          const previous = lstatSync(file.path, { throwIfNoEntry: false });
          if (realpathSync(parent) !== parent || (previous && !previous.isFile())) {
            throw new Error(`Projection output must use a canonical path: ${file.path}`);
          }
          return {
            path: file.path,
            contents: file.contents,
            previous: previous ? readFileSync(file.path) : undefined,
          };
        });
        const written = [];
        const staged = `${manifestPath}.${process.pid}.tmp`;
        try {
          for (const snapshot of snapshots) {
            writeFileSync(snapshot.path, snapshot.contents);
            written.push(snapshot);
          }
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
          writeFileSync(staged, JSON.stringify(proof.manifest));
          renameSync(staged, manifestPath);
          complete(proof);
        } catch (error) {
          rmSync(staged, { force: true });
          for (let index = written.length - 1; index >= 0; index--) {
            const snapshot = written[index];
            if (snapshot.previous !== undefined) {
              writeFileSync(snapshot.path, snapshot.previous);
            } else {
              rmSync(snapshot.path, { force: true });
            }
          }
          throw error;
        }
      });
    },
  };
}
