// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Use the target, not the build host: release aggregation must copy an
    // already-relocatable dylib without modifying its bytes or code signature.
    // Reserve full Mach-O load-command padding so downstream bundlers (such as
    // Dart's Native Assets hook runner) can rewrite `LC_ID_DYLIB` on staged
    // copies with `install_name_tool -id <path>`.
    if std::env::var("CARGO_CFG_TARGET_OS")? == "macos" {
        println!("cargo:rustc-cdylib-link-arg=-Wl,-install_name,@rpath/libwebui_ffi.dylib");
        println!("cargo:rustc-cdylib-link-arg=-Wl,-headerpad_max_install_names");
    }

    #[cfg(feature = "regenerate-header")]
    {
        extern crate cbindgen;

        use std::env;
        use std::io::{Error, ErrorKind};
        use std::path::PathBuf;

        // Get the crate directory with proper error handling
        let crate_dir = env::var("CARGO_MANIFEST_DIR")
            .map_err(|_| Error::new(ErrorKind::NotFound, "CARGO_MANIFEST_DIR not found"))?;

        // Set the output directory
        let out_dir = PathBuf::from(crate_dir.clone()).join("include");

        // Create the output directory with proper error handling
        std::fs::create_dir_all(&out_dir)
            .map_err(|e| Error::new(e.kind(), format!("Failed to create directory: {}", e)))?;

        // C header
        let config = cbindgen::Config {
            language: cbindgen::Language::C,
            cpp_compat: true,
            ..cbindgen::Config::default()
        };
        let bindings = cbindgen::Builder::new()
            .with_crate(crate_dir)
            .with_config(config)
            .generate()
            .map_err(Error::other)?;
        bindings.write_to_file(out_dir.join("webui_ffi.h"));
    }

    Ok(())
}
