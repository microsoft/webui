// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use expand_tilde::expand_tilde;
use reqwest::header::HeaderMap;
use webui::{PreparedLocalePack, Protocol};
use webui_protocol::projection_manifest::sha256_bytes;

use super::{output_paths, ServeArgs, ServePaths};
use crate::commands::i18n::{read_bounded_json, I18nError, MAX_I18N_INPUT_BYTES};

const PACK_HEADER: &str = "x-webui-locale-pack";
const MISSING_SELECTOR: &str =
    "Multiple --locale-pack files: the API must return an X-WebUI-Locale-Pack header with the selected server.json SHA-256 digest";

pub(super) fn resolve_files(args: &ServeArgs, paths: &ServePaths) -> Result<Vec<PathBuf>> {
    if args.locale_packs.len() > 1 && args.api_port.is_none() {
        return Err(I18nError::ServerPacksRequireApi.into());
    }
    let mut files = Vec::with_capacity(args.locale_packs.len());
    for input in &args.locale_packs {
        let expanded = expand_tilde(input)
            .with_context(|| format!("Failed to expand locale pack path: {}", input.display()))?;
        let path = expanded
            .canonicalize()
            .map_err(|_| I18nError::ServerPackNotFound {
                path: input.clone(),
            })?;
        if !path.is_file() {
            return Err(invalid_pack(&path, "expected a regular file"));
        }
        if let Some(public) = &paths.serve_dir {
            if output_paths::path_contains(public, &path)? {
                return Err(invalid_pack(&path, "keep server packs outside --servedir"));
            }
        }
        if let Some(metafile) = &paths.metafile {
            if output_paths::paths_collide(metafile, &path)? {
                return Err(invalid_pack(&path, "choose a different --metafile path"));
            }
        }
        files.push(path);
    }
    Ok(files)
}

#[cold]
#[inline(never)]
fn invalid_pack(path: &Path, reason: impl ToString) -> anyhow::Error {
    I18nError::InvalidServerPack {
        path: path.to_path_buf(),
        reason: reason.to_string(),
    }
    .into()
}

#[derive(Default)]
pub(super) struct LocalePacks {
    pub(super) initial: Option<PreparedLocalePack>,
    by_digest: HashMap<String, PreparedLocalePack>,
}

impl LocalePacks {
    pub(super) fn prepare(protocol: &Protocol, files: &[PathBuf], required: bool) -> Result<Self> {
        if required && files.is_empty() {
            return Err(I18nError::MissingServerPack.into());
        }
        let mut initial = None;
        let mut by_digest = HashMap::with_capacity(files.len());
        for file in files {
            let json = read_bounded_json(file, "server pack", MAX_I18N_INPUT_BYTES)?;
            let pack = protocol
                .prepare_locale_pack(&json)
                .map_err(|error| invalid_pack(file, error))?;
            // The build ID alone cannot distinguish wording releases. Hash the
            // exact bytes prepared above, not a second sample of a watched file.
            let digest = sha256_bytes(json.as_bytes());
            initial.get_or_insert_with(|| pack.clone());
            if by_digest.insert(digest, pack).is_some() {
                return Err(invalid_pack(file, "duplicate server pack"));
            }
        }
        Ok(Self { initial, by_digest })
    }

    pub(super) fn implicit(&self) -> Result<Option<PreparedLocalePack>, &'static str> {
        if self.by_digest.len() > 1 {
            return Err(MISSING_SELECTOR);
        }
        Ok(self.initial.clone())
    }

    pub(super) fn select(
        &self,
        headers: &HeaderMap,
    ) -> Result<Option<PreparedLocalePack>, &'static str> {
        let mut values = headers.get_all(PACK_HEADER).iter();
        let Some(header) = values.next() else {
            return self.implicit();
        };
        if values.next().is_some() {
            return Err("The API must send only one X-WebUI-Locale-Pack header");
        }
        header
            .to_str()
            .ok()
            .and_then(|id| self.by_digest.get(id))
            .cloned()
            .map(Some)
            .ok_or("Unknown X-WebUI-Locale-Pack digest: use the same server.json release as --locale-pack")
    }
}
