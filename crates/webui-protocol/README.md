# microsoft-webui-protocol

Protobuf protocol definitions and serialization for the [WebUI](https://github.com/microsoft/webui) framework. Defines the binary format that carries compiled template data from the build step to the renderer.

## Overview

`microsoft-webui-protocol` defines the `WebUIProtocol` message and all fragment types that flow between the parser and handler, using an internal zero-dependency Protobuf 3 wire codec compatible with `proto/webui.proto`.

Use `WebUIProtocol::to_protobuf` / `WebUIProtocol::from_protobuf` for validated protocol encoding/decoding, or the [`ProtobufMessage`] trait (`encode_to_vec` / `decode_from_slice`) to serialize individual protocol messages and submessages directly (replacing `prost::Message`).

## Features

- `serde` *(enabled by default)* - Enables `serde::Serialize`/`Deserialize` derives and `WebUIProtocol::to_json_pretty()`. Disable default features (`default-features = false`) in runtime-only or WASM hosts that do not need JSON serialization of protocol definitions.
- `content-identity` - Enables build-time SHA-256 artifact content identity computation (`assign_build_id`).
- `projection-manifest` - Enables the build-time state-projection manifest schema and validation APIs. Disabled by default so handler-only consumers do not compile SHA-256.

## Schema maintenance

`proto/webui.proto` is the canonical wire schema. `src/gen_webui.rs` mirrors its messages, oneofs, enums, field tags, and wire types directly and is verified automatically against `proto/webui.proto` by `cargo test -p microsoft-webui-protocol`.

## Documentation

See the [WebUI repository](https://github.com/microsoft/webui) for full usage guides and examples.

## License

MIT — Copyright (c) Microsoft Corporation.
