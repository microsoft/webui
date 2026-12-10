// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![allow(clippy::disallowed_methods)]

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use tempfile::TempDir;

fn run_cli(cwd: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_webui"))
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("run webui cli")
}

fn write_files(root: &Path, files: &[(&str, &str)]) {
    for (rel, content) in files {
        let full = root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }
        fs::write(&full, content).expect("write");
    }
}

#[test]
fn cli_emits_native_control_attribute_warning_in_human_and_ansi_free_json_formats() {
    let temp = TempDir::new().expect("tempdir");
    let src = temp.path().join("src");
    write_files(
        &src,
        &[
            (
                "index.html",
                "<!doctype html><html><body><search-form></search-form></body></html>",
            ),
            (
                "search-form/search-form.html",
                concat!(
                    "<form>\n",
                    "  <input type=\"text\" value=\"{{query}}\" @input=\"{onInput(e)}\" />\n",
                    "  <textarea value=\"{{notes}}\"></textarea>\n",
                    "</form>\n",
                ),
            ),
            (
                "search-form/search-form.ts",
                concat!(
                    "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
                    "export class SearchForm extends WebUIElement {\n",
                    "  @observable query = '';\n",
                    "  @observable notes = '';\n",
                    "  onInput(e: Event): void { this.query = (e.currentTarget as HTMLInputElement).value; }\n",
                    "}\n",
                    "SearchForm.define('search-form');\n",
                ),
            ),
        ],
    );

    let json_out = run_cli(
        temp.path(),
        &[
            "--format",
            "json",
            "build",
            "src",
            "--plugin=webui",
            "--dom",
            "light",
            "--out",
            "dist",
        ],
    );
    assert!(
        json_out.status.success(),
        "cli failed: {}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    let stdout = String::from_utf8(json_out.stdout).expect("utf8 stdout");
    assert!(
        !stdout.contains('\u{1b}'),
        "JSON output must not contain ANSI escapes: {stdout:?}"
    );
    let warnings: Vec<Value> = stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("valid json line"))
        .collect();
    let native_warnings: Vec<&Value> = warnings
        .iter()
        .filter(|w| w["code"] == "native-control-attribute")
        .collect();
    assert_eq!(native_warnings.len(), 2, "warnings: {warnings:#?}");

    assert_eq!(native_warnings[0]["severity"], "warning");
    assert_eq!(native_warnings[0]["file"], "search-form");
    assert_eq!(native_warnings[0]["line"], 2);
    assert_eq!(native_warnings[0]["column"], 22);
    assert_eq!(native_warnings[0]["snippet"], r#"value="{{query}}""#);
    assert!(native_warnings[0]["help"]
        .as_str()
        .is_some_and(|h| h.contains(r#":value="{{query}}""#) && h.contains("FormData")));

    assert_eq!(native_warnings[1]["severity"], "warning");
    assert_eq!(native_warnings[1]["file"], "search-form");
    assert_eq!(native_warnings[1]["line"], 3);
    assert_eq!(native_warnings[1]["column"], 13);
    assert_eq!(native_warnings[1]["snippet"], r#"value="{{notes}}""#);
    assert!(native_warnings[1]["help"]
        .as_str()
        .is_some_and(|h| h.contains(r#"<textarea :value="{{notes}}"></textarea>"#)));

    let human_out = run_cli(
        temp.path(),
        &[
            "build",
            "src",
            "--plugin=webui",
            "--dom",
            "light",
            "--out",
            "dist",
        ],
    );
    assert!(human_out.status.success());
    let stderr = String::from_utf8_lossy(&human_out.stderr);
    assert!(
        stderr.contains("native-control-attribute")
            && stderr.contains("search-form:2:22")
            && stderr.contains("search-form:3:13"),
        "unexpected human stderr:\n{stderr}"
    );
}
