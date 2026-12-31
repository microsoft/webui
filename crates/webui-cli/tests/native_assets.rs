// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use serde_json::Value;

struct Fixture {
    root: tempfile::TempDir,
    cli: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let cli = root.path().join("crates/webui-cli");
        fs::create_dir_all(&cli)?;
        let fixture = Self { root, cli };
        for (path, contents) in [
            (
                "Cargo.toml",
                "[package]\nname = \"resource-fixture\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\
                 [build-dependencies]\nserde_json = \"1\"\n",
            ),
            ("src/lib.rs", ""),
            ("src/commands/init/templates/starter.txt", ""),
            ("build.rs", include_str!("../build.rs")),
            (
                "resources/build_support.rs",
                include_str!("../resources/build_support.rs"),
            ),
        ] {
            write(&fixture.cli.join(path), contents)?;
        }
        Ok(fixture)
    }

    fn build(&self) -> Result<(PathBuf, bool)> {
        // Run from the isolated fixture directory and allow workspace-cached crates
        // published inside the repository's global-min-publish-age cooldown window.
        let output = Command::new(env!("CARGO"))
            .args([
                "build",
                "--offline",
                "--message-format=json",
                "--manifest-path",
            ])
            .arg(self.cli.join("Cargo.toml"))
            .arg("--target-dir")
            .arg(self.root.path().join("target"))
            .current_dir(&self.cli)
            .env("CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE", "allow")
            .output()?;
        anyhow::ensure!(
            output.status.success(),
            "fixture build failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let messages: Vec<Value> = String::from_utf8(output.stdout)?
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        let artifact = messages
            .iter()
            .find(|message| {
                message["reason"] == "compiler-artifact"
                    && message["target"]["name"] == "resource_fixture"
            })
            .context("fixture Cargo artifact")?;
        let fresh = artifact["fresh"]
            .as_bool()
            .context("fixture build freshness")?;
        let out = messages
            .iter()
            .find(|message| {
                message["reason"] == "build-script-executed"
                    && message["package_id"] == artifact["package_id"]
            })
            .and_then(|message| message["out_dir"].as_str())
            .context("fixture build script's output directory")?;
        Ok((Path::new(out).join("native-assets"), fresh))
    }

    fn verify_invalidation(&self, additions: &[(PathBuf, &str)]) -> Result<()> {
        let (assets, fresh) = self.build()?;
        assert!(!fresh);
        write(&self.root.path().join("unrelated.txt"), "not a resource")?;
        assert!(self.build()?.1, "an unrelated edit invalidated the build");
        for (source, target) in additions {
            write(source, "new resource")?;
            assert!(!self.build()?.1, "adding {source:?} did not rerun Cargo");
            assert_eq!(fs::read_to_string(assets.join(target))?, "new resource");
            remove_without_changing_directory_mtime(source)?;
            assert!(!self.build()?.1, "removing {source:?} did not rerun Cargo");
            assert!(!assets.join(target).exists(), "stale staged {target}");
        }
        Ok(())
    }
}

// Directory timestamps do not always advance on deletion. Preserve the
// timestamp deliberately so this regression does not depend on the filesystem.
fn remove_without_changing_directory_mtime(path: &Path) -> Result<()> {
    let parent = path.parent().context("resource parent")?;
    let mut options = fs::OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES,
        };
        options
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    }
    let modified = fs::metadata(parent)?.modified()?;
    let directory = options.read(true).open(parent)?;
    fs::remove_file(path)?;
    directory.set_modified(modified)?;
    Ok(())
}

fn write(path: &Path, contents: &str) -> Result<()> {
    fs::create_dir_all(path.parent().context("resource parent")?)?;
    fs::write(path, contents)?;
    Ok(())
}

const FRAMEWORK: &str = r#"{"name":"@microsoft/webui-framework","version":"1.0.0","exports":{}}"#;

#[test]
fn cargo_restages_checkout_tree_additions_and_removals() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root.path();
    for (path, contents) in [
        ("packages/webui-framework/package.json", FRAMEWORK),
        ("packages/webui-framework/src/index.ts", ""),
        ("docs/ai.md", ""),
        ("ai/SKILL.md", ""),
        ("LICENSE", ""),
    ] {
        write(&root.join(path), contents)?;
    }
    fixture.verify_invalidation(&[
        (
            root.join("packages/webui-framework/src/browser/new.ts"),
            "framework/src/browser/new.ts",
        ),
        (
            root.join("docs/reference/new.md"),
            "reference/docs/reference/new.md",
        ),
    ])
}

#[test]
fn cargo_stages_optional_i18n_framework_subpath_export() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root.path();
    let framework_with_i18n = r#"{
        "name": "@microsoft/webui-framework",
        "version": "1.0.0",
        "exports": {
            ".": { "import": { "types": "./dist/index.d.ts", "default": "./dist/index.js" } },
            "./i18n.js": { "import": { "types": "./dist/i18n.d.ts", "default": "./dist/i18n.js" } }
        }
    }"#;
    for (path, contents) in [
        ("packages/webui-framework/package.json", framework_with_i18n),
        ("packages/webui-framework/src/index.ts", "export {};\n"),
        (
            "packages/webui-framework/src/i18n.ts",
            "export function configureI18n() {}\n",
        ),
        ("docs/ai.md", ""),
        ("ai/SKILL.md", ""),
        ("LICENSE", ""),
    ] {
        write(&root.join(path), contents)?;
    }
    let (assets, _) = fixture.build()?;
    let staged_pkg: Value =
        serde_json::from_str(&fs::read_to_string(assets.join("framework/package.json"))?)?;
    assert_eq!(
        staged_pkg["exports"]["./i18n.js"]["import"]["default"],
        "./src/i18n.ts"
    );
    assert_eq!(
        staged_pkg["exports"]["./i18n.js"]["import"]["types"],
        "./src/i18n.ts"
    );
    assert!(assets.join("framework/src/i18n.ts").is_file());
    Ok(())
}

#[test]
fn cargo_restages_packaged_asset_additions_and_removals() -> Result<()> {
    let fixture = Fixture::new()?;
    let assets = fixture.cli.join("assets");
    write(&assets.join("framework/package.json"), FRAMEWORK)?;
    fixture.verify_invalidation(&[(assets.join("reference/new.md"), "reference/new.md")])
}
