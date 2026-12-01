// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import type { CompiledProjection, ProjectionInput } from "@microsoft/webui/build.js";
import type { BuildContext, BuildOptions, BuildResult, Metafile, OutputFile } from "esbuild";

export interface ExampleClientOptions {
  project: string;
  entries: Record<string, string>;
  outDir: string;
  format?: "esm" | "iife";
  development?: boolean;
  minify?: boolean;
  sourcemap?: "none" | "file" | "inline" | "hidden";
  target?: string;
  defines?: Record<string, string>;
  aliases?: Record<string, string>;
  external?: string[];
  entryNames?: string;
  chunkNames?: string;
  publicPath?: string;
  loaders?: BuildOptions["loader"];
  tsconfig?: string;
  manifestPath?: string;
}

export type ExampleClientBuild = BuildResult & CompiledProjection & {
  metafile: Metafile;
  files: OutputFile[];
};

export function buildExampleClient(
  esbuild: typeof import("esbuild"),
  compileProjection: (input: ProjectionInput) => Promise<CompiledProjection>,
  options: ExampleClientOptions,
): Promise<ExampleClientBuild>;

export function buildExampleClient(
  esbuild: typeof import("esbuild"),
  compileProjection: (input: ProjectionInput) => Promise<CompiledProjection>,
  options: ExampleClientOptions,
  watch: true,
): Promise<BuildContext>;
