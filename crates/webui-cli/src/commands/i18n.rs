// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use anyhow::{Context, Result};
use clap::Args;
use expand_tilde::expand_tilde;
use serde_json::Value;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::commands::build::output_paths::paths_collide;
use crate::utils::output::{self, OutputFormat};

// Bound each manifest, catalog or server pack read, including concurrent writes.
pub(super) const MAX_I18N_INPUT_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub(crate) enum I18nError {
    #[error("invalid --locale: expected language[-Script][-REGION]")]
    InvalidLocale,

    #[error(
        "i18n {kind} '{}' exceeds maximum allowed size ({actual} bytes > {limit} bytes)",
        path.display()
    )]
    InputTooLarge {
        kind: &'static str,
        path: PathBuf,
        actual: u64,
        limit: u64,
    },

    #[error("failed to parse i18n manifest '{}': {source}", path.display())]
    InvalidManifest {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },

    #[error("failed to parse i18n catalog '{}': {source}", path.display())]
    InvalidCatalog {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },

    #[error("localized templates require a compiled server pack (--locale-pack <FILE>)")]
    MissingServerPack,

    #[error("multiple --locale-pack files require --api-port to select a pack per response")]
    ServerPacksRequireApi,

    #[error("server locale pack not found: '{}'", path.display())]
    ServerPackNotFound { path: PathBuf },

    #[error("invalid --locale-pack '{}': {reason}", path.display())]
    InvalidServerPack { path: PathBuf, reason: String },

    #[error("invalid client scope id '{id}': expected 'sha256:<64-lowercase-hex>'")]
    InvalidScopeId { id: String },

    #[error("compiled locale output is malformed: {detail}")]
    InvalidCompiledOutput { detail: &'static str },

    #[error(
        "i18n output '{}' collides with input {input_kind} '{}'",
        output.display(),
        input.display()
    )]
    OutputCollision {
        output: PathBuf,
        input_kind: &'static str,
        input: PathBuf,
    },
}

impl I18nError {
    #[must_use]
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::InvalidLocale => "i18n-invalid-locale",
            Self::InputTooLarge { .. } => "i18n-input-too-large",
            Self::InvalidManifest { .. } => "i18n-invalid-manifest",
            Self::InvalidCatalog { .. } => "i18n-invalid-catalog",
            Self::MissingServerPack => "i18n-missing-server-pack",
            Self::ServerPacksRequireApi => "i18n-server-packs-require-api",
            Self::ServerPackNotFound { .. } => "i18n-server-pack-not-found",
            Self::InvalidServerPack { .. } => "i18n-invalid-server-pack",
            Self::InvalidScopeId { .. } => "i18n-invalid-scope-id",
            Self::InvalidCompiledOutput { .. } => "i18n-invalid-compiled-output",
            Self::OutputCollision { .. } => "i18n-output-collision",
        }
    }

    #[must_use]
    pub(crate) fn help(&self) -> &'static str {
        match self {
            Self::InvalidLocale => {
                "Use language[-Script][-REGION], for example en, es-419 or zh-Hant-TW."
            }
            Self::InputTooLarge { .. } => {
                "Pass a valid i18n-manifest.json, flat JSON locale catalog or server pack under 64 MiB."
            }
            Self::InvalidManifest { .. } => {
                "Pass a valid JSON i18n-manifest.json emitted by `webui build`."
            }
            Self::InvalidCatalog { .. } => {
                "Pass a valid flat JSON object mapping message keys to translation strings or plural category objects."
            }
            Self::MissingServerPack | Self::ServerPackNotFound { .. } | Self::InvalidServerPack { .. } => {
                "Run `webui build` with the same options, compile the catalog with `webui i18n` and pass its server.json to `webui serve --locale-pack`."
            }
            Self::ServerPacksRequireApi => {
                "Pass one --locale-pack or configure an API that returns X-WebUI-Locale-Pack."
            }
            Self::InvalidScopeId { .. } => {
                "Regenerate i18n-manifest.json with `webui build`; client scope IDs must be sha256:<64-lowercase-hex>."
            }
            Self::InvalidCompiledOutput { .. } => {
                "Rebuild with a matching WebUI CLI version and retry `webui i18n`."
            }
            Self::OutputCollision { .. } => {
                "Choose a distinct --out directory so compiled packs do not overwrite --manifest or --catalog."
            }
        }
    }

    #[must_use]
    pub(crate) fn exit_code(&self) -> i32 {
        match self {
            Self::ServerPacksRequireApi => 2,
            Self::ServerPackNotFound { .. } => 66,
            _ => 65,
        }
    }
}

struct PreparedOutputs {
    server: String,
    client: Vec<(String, String)>,
}

#[derive(Args)]
pub struct I18nArgs {
    /// Path to `i18n-manifest.json` emitted by `webui build`
    #[arg(long, value_name = "PATH")]
    pub manifest: PathBuf,

    /// Locale to compile: `language[-Script][-REGION]` (for example `en`, `es-419`, `zh-Hant-TW`)
    #[arg(long, value_name = "LOCALE")]
    pub locale: String,

    /// Path to the flat JSON message catalog for this locale
    #[arg(long, value_name = "PATH")]
    pub catalog: PathBuf,

    /// Output directory where `server.json` and `client/<id-hex>.json` are written
    #[arg(long, value_name = "DIR")]
    pub out: PathBuf,
}

pub fn execute(args: &I18nArgs) -> Result<()> {
    run(args).inspect_err(|err| {
        output::error(err);
        if matches!(output::format(), OutputFormat::Human) {
            eprintln!();
        }
    })
}

/// Validate a client scope digest (`sha256:<64-lowercase-hex>`) and return its
/// hex suffix. Rejects any non-hex bytes or path separators so scope IDs can
/// never inject relative or absolute filesystem paths.
pub(crate) fn validate_scope_digest_hex(id: &str) -> Result<&str> {
    let hex = id
        .strip_prefix("sha256:")
        .ok_or_else(|| I18nError::InvalidScopeId { id: id.to_owned() })?;
    if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(I18nError::InvalidScopeId { id: id.to_owned() }.into());
    }
    Ok(hex)
}

pub(super) fn read_bounded_json(path: &Path, kind: &'static str, limit: u64) -> Result<String> {
    let file = fs::File::open(path)
        .with_context(|| format!("Failed to read i18n {kind} '{}'", path.display()))?;
    let metadata = file
        .metadata()
        .with_context(|| format!("Failed to inspect i18n {kind} '{}'", path.display()))?;
    if metadata.len() > limit {
        return Err(I18nError::InputTooLarge {
            kind,
            path: path.to_path_buf(),
            actual: metadata.len(),
            limit,
        }
        .into());
    }
    let mut text = String::new();
    file.take(limit.saturating_add(1))
        .read_to_string(&mut text)
        .with_context(|| format!("Failed to read i18n {kind} '{}'", path.display()))?;
    let actual = text.len() as u64;
    if actual > limit {
        return Err(I18nError::InputTooLarge {
            kind,
            path: path.to_path_buf(),
            actual,
            limit,
        }
        .into());
    }
    Ok(text)
}

fn prepare_outputs(compiled: &Value) -> Result<PreparedOutputs> {
    let server = compiled
        .get("server")
        .ok_or(I18nError::InvalidCompiledOutput {
            detail: "missing required 'server' pack",
        })?;
    let client = compiled.get("client").and_then(Value::as_object).ok_or(
        I18nError::InvalidCompiledOutput {
            detail: "missing required 'client' pack map",
        },
    )?;

    let server =
        serde_json::to_string(server).with_context(|| "Failed to serialize server locale pack")?;
    let mut client_files = Vec::with_capacity(client.len());
    for (scope_id, pack) in client {
        let hex = validate_scope_digest_hex(scope_id)?;
        let content = serde_json::to_string(pack)
            .with_context(|| format!("Failed to serialize client locale pack '{scope_id}'"))?;
        client_files.push((format!("client/{hex}.json"), content));
    }
    Ok(PreparedOutputs {
        server,
        client: client_files,
    })
}

fn validate_output_paths(
    out_dir: &Path,
    outputs: &PreparedOutputs,
    manifest_path: &Path,
    catalog_path: &Path,
) -> Result<()> {
    let inputs = [("manifest", manifest_path), ("catalog", catalog_path)];
    let server_path = out_dir.join("server.json");

    for dest in std::iter::once(server_path)
        .chain(outputs.client.iter().map(|(name, _)| out_dir.join(name)))
    {
        for (input_kind, input) in inputs {
            if paths_collide(&dest, input).with_context(|| {
                format!(
                    "Failed to check output collision between '{}' and '{}'",
                    dest.display(),
                    input.display()
                )
            })? {
                return Err(I18nError::OutputCollision {
                    output: dest,
                    input_kind,
                    input: input.to_path_buf(),
                }
                .into());
            }
        }
    }
    Ok(())
}

fn run(args: &I18nArgs) -> Result<()> {
    if !webui::is_valid_i18n_locale(&args.locale) {
        return Err(I18nError::InvalidLocale.into());
    }

    let manifest_path = expand_tilde(&args.manifest)
        .with_context(|| {
            format!(
                "Failed to expand manifest path: {}",
                args.manifest.display()
            )
        })?
        .into_owned();
    let catalog_path = expand_tilde(&args.catalog)
        .with_context(|| format!("Failed to expand catalog path: {}", args.catalog.display()))?
        .into_owned();
    let out_dir = expand_tilde(&args.out)
        .with_context(|| format!("Failed to expand output path: {}", args.out.display()))?
        .into_owned();

    let manifest_text = read_bounded_json(&manifest_path, "manifest", MAX_I18N_INPUT_BYTES)?;
    let manifest: webui::I18nManifest =
        serde_json::from_str(&manifest_text).map_err(|source| I18nError::InvalidManifest {
            path: manifest_path.clone(),
            source,
        })?;

    let catalog_text = read_bounded_json(&catalog_path, "catalog", MAX_I18N_INPUT_BYTES)?;
    let catalog: Value =
        serde_json::from_str(&catalog_text).map_err(|source| I18nError::InvalidCatalog {
            path: catalog_path.clone(),
            source,
        })?;

    let compiled = webui::compile_locale(&manifest, &args.locale, &catalog)
        .with_context(|| format!("Failed to compile locale '{}'", args.locale))?;
    let outputs = prepare_outputs(&compiled)?;
    validate_output_paths(&out_dir, &outputs, &manifest_path, &catalog_path)?;

    webui::component_asset_output::publish_locale_packs(
        &out_dir,
        &outputs.server,
        &outputs.client,
    )?;

    let files_written = 1 + outputs.client.len();
    output::success(&format!(
        "Compiled locale {} (server.json + {} client pack{})",
        console::style(&args.locale).bold(),
        console::style(outputs.client.len()).bold(),
        if outputs.client.len() == 1 { "" } else { "s" }
    ));
    output::finish(&format!(
        "Wrote {} file{} to {}",
        console::style(files_written).bold(),
        if files_written == 1 { "" } else { "s" },
        console::style(out_dir.display()).bold()
    ));

    Ok(())
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use tempfile::TempDir;
    use webui_protocol::i18n::{MessageArg, MessageScope, MessageUse, MessageValue};

    #[test]
    fn scope_digest_validator_accepts_sha256_and_blocks_path_injection() {
        let hex = "0123456789abcdef".repeat(4);
        let valid = format!("sha256:{hex}");
        assert_eq!(validate_scope_digest_hex(&valid).unwrap(), hex);

        for invalid in [
            "",
            &hex,
            "sha256:",
            "sha256:0123456789abcdef",
            &format!("sha256:{}", "0123456789ABCDEF".repeat(4)),
            "sha256:../escape",
            "../escape",
            &format!("sha256:../{}", "a".repeat(61)),
            &format!("sha256:{}/x", "a".repeat(62)),
            &format!("sha256:{}\\x", "a".repeat(62)),
            &format!("md5:{}", "a".repeat(64)),
        ] {
            assert!(
                validate_scope_digest_hex(invalid).is_err(),
                "expected '{invalid}' to be rejected"
            );
        }
    }

    #[test]
    fn prepare_outputs_rejects_malicious_client_scope_id_before_writing() {
        let bad = serde_json::json!({
            "server": { "id": "sha256:0000", "locale": "en", "messages": [] },
            "client": {
                "sha256:../evil": { "id": "sha256:../evil", "locale": "en", "messages": [] }
            }
        });
        assert!(prepare_outputs(&bad).is_err());
    }

    #[test]
    fn i18n_command_writes_server_and_stripped_client_packs() {
        let dir = TempDir::new().unwrap();
        let mut server_uses = vec![MessageUse {
            key: "greeting".into(),
            args: vec![MessageArg {
                name: "name".into(),
                value: MessageValue::Path("user.name".into()),
            }],
            slot: 0,
        }];
        let mut server_scope = MessageScope::assign(server_uses.iter_mut()).unwrap();
        server_scope.id = format!("sha256:{}", "a".repeat(64));

        let mut client_uses = vec![MessageUse {
            key: "close".into(),
            args: vec![],
            slot: 0,
        }];
        let client_scope = MessageScope::assign(client_uses.iter_mut()).unwrap();
        let expected_hex = client_scope.id.strip_prefix("sha256:").unwrap().to_string();

        let manifest = webui::I18nManifest {
            server: server_scope,
            client: BTreeMap::from([(client_scope.id.clone(), client_scope)]),
        };
        let manifest_path = dir.path().join("i18n-manifest.json");
        let catalog_path = dir.path().join("en.json");
        let out_dir = dir.path().join("dist-i18n");
        fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        fs::write(
            &catalog_path,
            r#"{"greeting":"Hello {name}","close":"Close"}"#,
        )
        .unwrap();

        run(&I18nArgs {
            manifest: manifest_path,
            locale: "en".into(),
            catalog: catalog_path,
            out: out_dir.clone(),
        })
        .unwrap();

        let server_pack: Value =
            serde_json::from_str(&fs::read_to_string(out_dir.join("server.json")).unwrap())
                .unwrap();
        assert_eq!(server_pack["locale"], "en");
        assert_eq!(server_pack["id"], format!("sha256:{}", "a".repeat(64)));

        let client_file = out_dir.join("client").join(format!("{expected_hex}.json"));
        assert!(client_file.is_file());
        let client_pack: Value =
            serde_json::from_str(&fs::read_to_string(client_file).unwrap()).unwrap();
        assert_eq!(client_pack["locale"], "en");
        assert_eq!(client_pack["id"], format!("sha256:{expected_hex}"));
    }

    #[test]
    fn i18n_data_errors_have_stable_codes_help_and_exit_65() {
        let dir = TempDir::new().unwrap();
        let manifest_path = dir.path().join("i18n-manifest.json");
        let catalog_path = dir.path().join("en.json");
        let out_dir = dir.path().join("out");

        let mut server_uses = vec![MessageUse {
            key: "greeting".into(),
            args: vec![],
            slot: 0,
        }];
        let mut server_scope = MessageScope::assign(server_uses.iter_mut()).unwrap();
        server_scope.id = format!("sha256:{}", "b".repeat(64));
        let manifest = webui::I18nManifest {
            server: server_scope,
            client: BTreeMap::new(),
        };
        fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        // 1. Empty locale -> exit 65 + stable code + help
        fs::write(&catalog_path, r#"{"greeting":"Hello"}"#).unwrap();
        let err = run(&I18nArgs {
            manifest: manifest_path.clone(),
            locale: "   ".into(),
            catalog: catalog_path.clone(),
            out: out_dir.clone(),
        })
        .unwrap_err();
        assert_eq!(crate::utils::error::exit_code(&err), 65);
        let typed = err.downcast_ref::<I18nError>().unwrap();
        assert_eq!(typed.code(), "i18n-invalid-locale");
        assert!(!typed.help().is_empty());

        // 2. Malformed catalog JSON -> exit 65 + stable code + help
        fs::write(&catalog_path, "{not-json").unwrap();
        let err = run(&I18nArgs {
            manifest: manifest_path.clone(),
            locale: "en".into(),
            catalog: catalog_path.clone(),
            out: out_dir.clone(),
        })
        .unwrap_err();
        assert_eq!(crate::utils::error::exit_code(&err), 65);
        let typed = err.downcast_ref::<I18nError>().unwrap();
        assert_eq!(typed.code(), "i18n-invalid-catalog");
        assert!(!typed.help().is_empty());

        // 3. Missing key in catalog -> WebUIError::Parse diagnostic -> exit 65
        fs::write(&catalog_path, r#"{}"#).unwrap();
        let err = run(&I18nArgs {
            manifest: manifest_path.clone(),
            locale: "en".into(),
            catalog: catalog_path.clone(),
            out: out_dir,
        })
        .unwrap_err();
        assert_eq!(crate::utils::error::exit_code(&err), 65);

        // 4. Bounded file read rejects oversized input -> exit 65 + stable code
        let oversized = dir.path().join("big.json");
        fs::write(&oversized, "0123456789abcdef").unwrap();
        let err = read_bounded_json(&oversized, "catalog", 8).unwrap_err();
        assert_eq!(crate::utils::error::exit_code(&err), 65);
        let typed = err.downcast_ref::<I18nError>().unwrap();
        assert_eq!(typed.code(), "i18n-input-too-large");
        assert!(!typed.help().is_empty());
    }

    #[test]
    fn i18n_preflight_blocks_server_and_client_input_collisions_without_partial_writes() {
        let dir = TempDir::new().unwrap();
        let mut server_uses = vec![MessageUse {
            key: "greeting".into(),
            args: vec![],
            slot: 0,
        }];
        let mut server_scope = MessageScope::assign(server_uses.iter_mut()).unwrap();
        server_scope.id = format!("sha256:{}", "c".repeat(64));

        let mut client_uses = vec![MessageUse {
            key: "close".into(),
            args: vec![],
            slot: 0,
        }];
        let client_scope = MessageScope::assign(client_uses.iter_mut()).unwrap();
        let client_hex = client_scope.id.strip_prefix("sha256:").unwrap().to_string();

        let manifest = webui::I18nManifest {
            server: server_scope,
            client: BTreeMap::from([(client_scope.id.clone(), client_scope)]),
        };
        let manifest_json = serde_json::to_string_pretty(&manifest).unwrap();
        let catalog_json = r#"{"greeting":"Hello","close":"Close"}"#;

        // 1. Server output collides with --catalog (via `en/server.json` + `--out en`)
        let en_dir = dir.path().join("en");
        fs::create_dir_all(&en_dir).unwrap();
        let manifest_path = dir.path().join("i18n-manifest.json");
        let server_catalog = en_dir.join("server.json");
        fs::write(&manifest_path, &manifest_json).unwrap();
        fs::write(&server_catalog, catalog_json).unwrap();

        let err = run(&I18nArgs {
            manifest: manifest_path.clone(),
            locale: "en".into(),
            catalog: server_catalog.clone(),
            out: en_dir.clone(),
        })
        .unwrap_err();
        assert_eq!(crate::utils::error::exit_code(&err), 65);
        let typed = err.downcast_ref::<I18nError>().unwrap();
        assert_eq!(typed.code(), "i18n-output-collision");
        assert!(!typed.help().is_empty());
        assert_eq!(fs::read_to_string(&server_catalog).unwrap(), catalog_json);
        assert!(!en_dir.join("client").exists());

        // 2. Server output collides with --manifest
        let manifest_as_server = dir.path().join("m-out").join("server.json");
        fs::create_dir_all(manifest_as_server.parent().unwrap()).unwrap();
        fs::write(&manifest_as_server, &manifest_json).unwrap();
        let err = run(&I18nArgs {
            manifest: manifest_as_server.clone(),
            locale: "en".into(),
            catalog: server_catalog.clone(),
            out: dir.path().join("m-out"),
        })
        .unwrap_err();
        assert_eq!(crate::utils::error::exit_code(&err), 65);
        assert_eq!(
            err.downcast_ref::<I18nError>().unwrap().code(),
            "i18n-output-collision"
        );
        assert_eq!(
            fs::read_to_string(&manifest_as_server).unwrap(),
            manifest_json
        );

        // 3. Late client output collides with --catalog -> existing earlier `server.json` must NOT be overwritten
        let client_out = dir.path().join("late-collision");
        let client_dir = client_out.join("client");
        fs::create_dir_all(&client_dir).unwrap();
        let existing_server = client_out.join("server.json");
        fs::write(&existing_server, "preserve-existing-server").unwrap();
        let client_catalog = client_dir.join(format!("{client_hex}.json"));
        fs::write(&client_catalog, catalog_json).unwrap();

        let err = run(&I18nArgs {
            manifest: manifest_path,
            locale: "en".into(),
            catalog: client_catalog.clone(),
            out: client_out,
        })
        .unwrap_err();
        assert_eq!(crate::utils::error::exit_code(&err), 65);
        let typed = err.downcast_ref::<I18nError>().unwrap();
        assert_eq!(typed.code(), "i18n-output-collision");
        assert!(!typed.help().is_empty());
        assert_eq!(
            fs::read_to_string(&existing_server).unwrap(),
            "preserve-existing-server"
        );
        assert_eq!(fs::read_to_string(&client_catalog).unwrap(), catalog_json);
    }
}
