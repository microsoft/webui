// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Mechanical spec-drift guards ensuring cross-layer contracts stay synchronized
//! with source definitions as WebUI evolves.

#![allow(clippy::disallowed_methods)]

use std::fs;
use std::path::PathBuf;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

#[test]
fn every_parser_diagnostic_code_is_documented_in_spec() {
    let root = workspace_root();
    let diag_src = fs::read_to_string(root.join("crates/webui-parser/src/diagnostic.rs"))
        .expect("read diagnostic.rs");
    let spec_src = fs::read_to_string(root.join("specs/template-syntax-and-diagnostics.md"))
        .expect("read specs/template-syntax-and-diagnostics.md");

    let mut codes = Vec::new();
    for line in diag_src.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("pub const ") {
            if let Some((_, rhs)) = rest.split_once(": &str = \"") {
                if let Some((code, _)) = rhs.split_once('"') {
                    codes.push(code.to_string());
                }
            }
        }
    }

    assert!(
        codes.len() >= 90,
        "expected >= 90 diagnostic codes in diagnostic.rs, parsed {}",
        codes.len()
    );

    let missing: Vec<String> = codes
        .into_iter()
        .filter(|code| !spec_src.contains(&format!("`{code}`")))
        .collect();

    assert!(
        missing.is_empty(),
        "Parser diagnostic codes missing from specs/template-syntax-and-diagnostics.md: {missing:?}"
    );
}
