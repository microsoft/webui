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
    let fast_diag_src =
        fs::read_to_string(root.join("crates/webui-parser/src/plugin/fast/diagnostic.rs"))
            .expect("read plugin/fast/diagnostic.rs");
    let spec_src = fs::read_to_string(root.join("specs/template-syntax-and-diagnostics.md"))
        .expect("read specs/template-syntax-and-diagnostics.md");

    let mut fast_consts = std::collections::HashMap::new();
    for stmt in fast_diag_src.split(';') {
        let normalized: String = stmt.split_whitespace().collect::<Vec<_>>().join(" ");
        if let Some(idx) = normalized.find("const ") {
            let rest = &normalized[idx + "const ".len()..];
            if let Some((name, rhs)) = rest.split_once(": &str = \"") {
                if let Some((code, _)) = rhs.split_once('"') {
                    fast_consts.insert(name.trim().to_string(), code.to_string());
                }
            }
        }
    }

    let mut codes = Vec::new();
    let mut unparsed = Vec::new();
    for stmt in diag_src.split(';') {
        let normalized: String = stmt.split_whitespace().collect::<Vec<_>>().join(" ");
        let Some(idx) = normalized.find("pub const ") else {
            continue;
        };
        let rest = &normalized[idx + "pub const ".len()..];
        let Some((name, rhs)) = rest.split_once(": &str = ") else {
            continue;
        };
        if let Some(after_quote) = rhs.strip_prefix('"') {
            if let Some((code, _)) = after_quote.split_once('"') {
                codes.push(code.to_string());
                continue;
            }
        }
        if let Some(ident) = rhs.strip_prefix("crate::plugin::fast::diagnostic::") {
            if let Some(code) = fast_consts.get(ident.trim()) {
                codes.push(code.clone());
                continue;
            }
        }
        unparsed.push(format!("{name} = {rhs}"));
    }

    assert!(
        unparsed.is_empty(),
        "Failed to parse pub const diagnostic code declarations in diagnostic.rs: {unparsed:?}"
    );
    assert!(
        !codes.is_empty(),
        "expected diagnostic codes in diagnostic.rs"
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
