# microsoft-webui-protocol

Compact binary protocol (`WUP2`) definitions and serialization for the [WebUI](https://github.com/microsoft/webui) framework. Defines the binary format that carries compiled template data from the build step to the renderer.

## Overview

`microsoft-webui-protocol` provides:

- **`CompactProtocol` (`WUP2`, magic `\x00WUPR002`)** and **`CompactShard` (`WUSHD02`, magic `\x00WUSHD02`)** — zero-dependency, section-tagged binary codecs backed by a flat runtime arena (single UTF-8 `StringPool`, dense `FragId`/`CompId` tables, 12-byte `CompactOp` ops, and single-register short-circuiting condition bytecode).
- **`WebUIProtocol`** *(gated behind `compiler-ir`, enabled by default)* — plain build-time authoring IR used by the parser, codegen crates, and `webui inspect`. Use `WebUIProtocol::to_protobuf` / `WebUIProtocol::from_protobuf` (or `CompactProtocol::from_ir` / `CompactProtocol::from_bytes`) for validated encoding and decoding.

## Features

- `compiler-ir` *(enabled by default)* - Enables build-time `WebUIProtocol` IR types, IR validation, `from_ir` / `to_ir`, and `WUP2` encoding. Runtime-only hosts (`webui-wasm` `handler`/`handler-lite`, `webui-ffi`) disable default features so build-time IR is stripped from shipped binaries.
- `serde` *(enabled by default)* - Enables `serde::Serialize`/`Deserialize` derives and `WebUIProtocol::to_json_pretty()`.
- `content-identity` - Enables build-time SHA-256 artifact content identity computation (`assign_build_id`).
- `projection-manifest` - Enables the build-time state-projection manifest schema and validation APIs. Disabled by default so handler-only consumers do not compile SHA-256.

## Wire Specification

[`specs/protocol-wire.md`](../../specs/protocol-wire.md) and `src/compact/` define the canonical `WUP2` binary layout and validation invariants.

## Documentation

See the [WebUI repository](https://github.com/microsoft/webui) for full usage guides and examples.

## License

MIT — Copyright (c) Microsoft Corporation.
