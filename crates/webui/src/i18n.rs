// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Release-time catalog linking. The protocol and client modules only depend
//! on the slots, never on a particular language or catalog transport.

mod message;

use crate::{JsClientOutput, WebUIError};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::Path;
use webui_protocol::i18n::{MessageScope, MessageUse, MAX_MESSAGE_ARGS};
use webui_protocol::projection_manifest::is_sha256;

/// Output name of the translation contract next to `protocol.bin`.
pub const I18N_MANIFEST_FILE: &str = "i18n-manifest.json";

/// Ordered server and browser message contracts for one application build.
/// Products can use this at release time without exposing the manifest to the page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct I18nManifest {
    /// The server's slot order, tied to the final protocol identity.
    pub server: MessageScope,
    /// Browser contracts keyed by content identity, including lazy and asset scopes.
    pub client: BTreeMap<String, MessageScope>,
}

impl I18nManifest {
    pub(crate) fn from_build(
        build_id: &str,
        mut server: MessageScope,
        client: Option<&mut JsClientOutput>,
    ) -> Option<Self> {
        let client = client
            .map(|output| std::mem::take(&mut output.i18n_scopes))
            .unwrap_or_default();
        if client.is_empty() && server.messages.is_empty() {
            return None;
        }
        server.id = build_id.to_owned();
        Some(Self { server, client })
    }

    /// Write the release contract into an existing build output directory.
    pub fn write_to(&self, directory: &Path) -> Result<(), WebUIError> {
        let bytes =
            serde_json::to_vec(self).map_err(|err| WebUIError::Serialization(err.to_string()))?;
        let path = directory.join(I18N_MANIFEST_FILE);
        std::fs::write(&path, bytes).map_err(|source| WebUIError::Io {
            context: format!("Failed to write {}", path.display()),
            source,
        })
    }
}

/// Compile just the messages consumed by a build into immutable locale data.
///
/// `catalog` maps literal keys to text with `{name}` placeholders or an object
/// of cardinal plural forms with a required `other` arm. Supply the returned
/// `server` pack at `$webui.i18n`; serve individual `client` packs by scope ID.
/// Use the same release and locale for the lifetime of a document.
///
/// # Errors
///
/// Reports missing messages, invalid locale tags, incompatible signatures and
/// malformed plural forms before publication.
pub fn compile_locale(
    manifest: &I18nManifest,
    locale: &str,
    catalog: &Value,
) -> Result<Value, WebUIError> {
    if !valid_locale(locale) {
        return Err(catalog_error(
            locale,
            "",
            "use a language with optional script and region, e.g. en-US, es-419 or zh-Hant-TW",
        ));
    }
    let catalog = catalog
        .as_object()
        .ok_or_else(|| catalog_error(locale, "", "provide a JSON object keyed by message name"))?;
    let server = compile_scope(&manifest.server, locale, catalog)?;
    let mut client = Map::new();
    for (id, scope) in &manifest.client {
        if scope.id != *id || !scope.has_valid_id()? {
            return Err(invalid_manifest());
        }
        client.insert(id.clone(), compile_scope(scope, locale, catalog)?);
    }
    Ok(Value::Object(Map::from_iter([
        ("server".into(), server),
        ("client".into(), Value::Object(client)),
    ])))
}

/// Whether a locale tag matches the portable `language[-Script][-REGION]` profile.
#[must_use]
pub fn valid_locale(locale: &str) -> bool {
    let alpha = |part: &str| part.bytes().all(|b| b.is_ascii_alphabetic());
    let mut parts = locale.split('-');
    if !parts
        .next()
        .is_some_and(|s| (2..=3).contains(&s.len()) && alpha(s))
    {
        return false;
    }
    let mut region = parts.next();
    if region.is_some_and(|s| s.len() == 4 && alpha(s)) {
        region = parts.next();
    }
    region.is_none_or(|s| {
        s.len() == 2 && alpha(s) || s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit())
    }) && parts.next().is_none()
}

fn compile_scope(
    scope: &MessageScope,
    locale: &str,
    catalog: &Map<String, Value>,
) -> Result<Value, WebUIError> {
    if !is_sha256(&scope.id) {
        return Err(invalid_manifest());
    }
    let mut messages = Vec::with_capacity(scope.messages.len());
    for (index, site) in scope.messages.iter().enumerate() {
        if site.slot as usize != index || !valid_signature(site) {
            return Err(invalid_manifest());
        }
        let value = catalog.get(&site.key).ok_or_else(|| {
            catalog_error(
                locale,
                &site.key,
                "add the missing translation to the catalog",
            )
        })?;
        messages.push(message::compile(site, locale, value)?);
    }
    Ok(Value::Object(Map::from_iter([
        ("id".into(), Value::String(scope.id.clone())),
        ("locale".into(), Value::String(locale.to_owned())),
        ("messages".into(), Value::Array(messages)),
    ])))
}

fn valid_signature(site: &MessageUse) -> bool {
    !site.key.is_empty()
        && site.args.len() <= MAX_MESSAGE_ARGS
        && site
            .args
            .windows(2)
            .all(|pair| !pair[0].name.is_empty() && pair[0].name < pair[1].name)
}

#[cold]
#[inline(never)]
fn invalid_manifest() -> WebUIError {
    WebUIError::Parse {
        context: "Failed to validate the localization manifest".into(),
        source: webui_parser::Diagnostic::error("incompatible i18n manifest")
            .code(webui_parser::codes::INVALID_I18N_MANIFEST)
            .help("Regenerate i18n-manifest.json with the matching `webui build`.")
            .into(),
    }
}

#[cold]
#[inline(never)]
fn catalog_error(locale: &str, key: &str, help: &str) -> WebUIError {
    let diagnostic = webui_parser::Diagnostic::error("invalid translation catalog")
        .code(webui_parser::codes::INVALID_I18N_CATALOG)
        .component(locale)
        .snippet(key)
        .help(help);
    WebUIError::Parse {
        context: format!("Failed to compile locale `{locale}` message `{key}`"),
        source: diagnostic.into(),
    }
}
