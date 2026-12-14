# microsoft-webui-codegen-rust

Build-time AOT Rust SSR code generator for WebUI.

Compiles a `protocol.bin` artifact inside a Rust project's `build.rs` into
monomorphic Rust render functions included via `include!(concat!(env!("OUT_DIR"), "/webui_aot.rs"))`.

## Tradeoff

- **AOT generated Rust (`build.rs`)**: Eliminates runtime IR dispatch, dynamic
  path splitting, and scope-map allocations while preserving zero-copy
  `StateSource` support (`#[derive(WebUIState)]`, `JsonTape`, `serde_json::Value`).
  Requires rebuilding the Rust binary when templates change.
- **Runtime `WebUIHandler` + `Protocol`**: Supports loading or hot-reloading
  `protocol.bin` at runtime without recompiling the server binary.

## Usage

Add to `Cargo.toml`:

```toml
[dependencies]
microsoft-webui = "*"

[build-dependencies]
microsoft-webui-codegen-rust = "*"
```

In `build.rs`:

```rust
fn main() -> Result<(), Box<dyn std::error::Error>> {
    webui_codegen_rust::Codegen::from_protocol_file("dist/protocol.bin")?
        .with_runtime_crate("::webui")
        .generate_to_out_dir("webui_aot.rs")?;
    Ok(())
}
```

In `src/main.rs`:

```rust
mod webui_aot {
    include!(concat!(env!("OUT_DIR"), "/webui_aot.rs"));
}

let html = webui_aot::render_to_string(&state, &webui::RenderOptions::new("index.html", "/"))?;
```

See the [WebUI Rust integration guide](https://microsoft.github.io/webui/build/integrations/rust)
for full documentation.
