// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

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
fn cli_emits_lazy_static_import_defeat_in_human_and_json_formats_and_writes_chunk_groups_metafile()
{
    let temp = TempDir::new().expect("tempdir");
    let src = temp.path().join("src");
    let dist = temp.path().join("dist");
    write_files(
        &src,
        &[
            (
                "index.html",
                r#"<!doctype html><html><body><app-shell></app-shell><route path="/chats" component="chats-page" exact /><script type="module" src="/index.js"></script></body></html>"#,
            ),
            ("index.ts", "import './app-shell/app-shell.js';\n"),
            ("app-shell/app-shell.html", "<outlet />"),
            (
                "app-shell/app-shell.ts",
                "import { WebUIElement } from '@microsoft/webui-framework';\nclass AppShell extends WebUIElement {}\nAppShell.define('app-shell');\n",
            ),
            (
                "chats-page/chats-page.html",
                r#"<chat-row></chat-row><if condition="open" lazy><emoji-picker></emoji-picker></if>"#,
            ),
            (
                "chats-page/chats-page.ts",
                "import '../emoji-picker/emoji-picker';\nimport { WebUIElement, observable } from '@microsoft/webui-framework';\nclass ChatsPage extends WebUIElement { @observable open = false; }\nChatsPage.define('chats-page');\n",
            ),
            ("chat-row/chat-row.html", "<div>Row</div>"),
            (
                "chat-row/chat-row.ts",
                "import { WebUIElement } from '@microsoft/webui-framework';\nclass ChatRow extends WebUIElement {}\nChatRow.define('chat-row');\n",
            ),
            ("emoji-picker/emoji-picker.html", "<div>Emoji</div>"),
            (
                "emoji-picker/emoji-picker.ts",
                "import { WebUIElement } from '@microsoft/webui-framework';\nclass EmojiPicker extends WebUIElement {}\nEmojiPicker.define('emoji-picker');\n",
            ),
        ],
    );

    // 1. JSON mode emits structured warning on stdout without ANSI escapes,
    //    and --metafile writes bundler-agnostic chunkGroups.
    let metafile_path = dist.join("meta.json");
    let json_out = run_cli(
        temp.path(),
        &[
            "--format",
            "json",
            "build",
            "src",
            "--plugin=webui",
            "--out",
            "dist",
            "--metafile",
            metafile_path.to_str().expect("utf8 path"),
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
    let defeat = warnings
        .iter()
        .find(|w| w["code"] == "lazy-static-import-defeat")
        .unwrap_or_else(|| panic!("expected lazy-static-import-defeat in {warnings:#?}"));
    assert_eq!(defeat["severity"], "warning");
    assert_eq!(defeat["file"], "chats-page/chats-page.ts");
    assert_eq!(defeat["line"], 1);
    assert_eq!(defeat["column"], 1);
    assert_eq!(defeat["snippet"], "import '../emoji-picker/emoji-picker';");
    assert!(defeat["message"]
        .as_str()
        .is_some_and(|m| m.contains("<emoji-picker>") && m.contains("chats-page::lazy:@0")));
    assert!(defeat["help"]
        .as_str()
        .is_some_and(|h| h.contains("lazy.webui.js") && h.contains("import type")));

    let metafile: Value =
        serde_json::from_slice(&fs::read(&metafile_path).expect("read metafile")).expect("json");
    let groups = metafile["chunkGroups"].as_array().expect("chunkGroups");
    let names: Vec<&str> = groups.iter().filter_map(|g| g["name"].as_str()).collect();
    assert_eq!(names, ["entry", "route-chats", "lazy-chats-page-0"]);

    // 2. Human mode prints warning on stderr naming component, region, and importer.
    let human_out = run_cli(
        temp.path(),
        &["build", "src", "--plugin=webui", "--out", "dist"],
    );
    assert!(human_out.status.success());
    let stderr = String::from_utf8_lossy(&human_out.stderr);
    assert!(
        stderr.contains("lazy-static-import-defeat")
            && stderr.contains("<emoji-picker>")
            && stderr.contains("chats-page::lazy:@0")
            && stderr.contains("chats-page/chats-page.ts:1:1"),
        "unexpected human stderr:\n{stderr}"
    );
}
