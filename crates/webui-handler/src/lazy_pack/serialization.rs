// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use super::Pack;
use crate::{HandlerError, Result};
use serde::Serialize;
use std::collections::HashMap;

/// Serialize a pack without reparsing compiled template metadata.
pub(super) fn write(pack: &Pack<'_>, template_jsons: &HashMap<String, String>) -> Result<String> {
    let document = pack.protocol.protocol();
    let components = pack.protocol.component_index();
    let bytes: usize = pack
        .needed
        .iter()
        .filter_map(|id| {
            let meta_len = template_jsons.get(*id).map_or(0, String::len);
            document
                .client_template(id)
                .map(|data| meta_len + data.legacy_html.len())
        })
        .sum();
    let mut output = Vec::with_capacity(256 + bytes);
    output.extend_from_slice(b"{\"type\":\"webui-pack\",\"version\":1,\"fragment\":");
    json(&mut output, pack.root)?;
    if !pack.shared.is_empty() {
        output.extend_from_slice(b",\"shared\":");
        json(&mut output, pack.shared)?;
    }
    output.extend_from_slice(b",\"inventory\":");
    json(&mut output, &pack.inventory)?;
    output.extend_from_slice(b",\"styleInventory\":");
    json(&mut output, &pack.style_inventory)?;
    output.extend_from_slice(b",\"required\":");
    json(&mut output, &pack.required)?;
    output.extend_from_slice(b",\"bits\":{");
    let mut wrote = false;
    for id in &pack.needed {
        let Some(index) = components.get(*id) else {
            continue;
        };
        if wrote {
            output.push(b',');
        }
        wrote = true;
        json(&mut output, *id)?;
        output.push(b':');
        json(&mut output, index)?;
    }
    output.push(b'}');
    // A missing catalog means "no styles"; keeping it out keeps unstyled packs
    // independent of the CSS strategy.
    if !pack.styles.is_empty() {
        output.extend_from_slice(b",\"componentStyles\":");
        json(&mut output, &pack.styles)?;
    }
    if !pack.needed.is_empty() {
        output.extend_from_slice(b",\"templates\":{");
        for (position, id) in pack.needed.iter().enumerate() {
            if position != 0 {
                output.push(b',');
            }
            json(&mut output, *id)?;
            output.push(b':');
            let payload = document
                .client_template(id)
                .ok_or_else(|| HandlerError::MissingFragment((*id).into()))?;
            let meta = template_jsons.get(*id).map_or("", String::as_str);
            if meta.is_empty() {
                json(&mut output, payload.legacy_html)?;
            } else {
                output.extend_from_slice(meta.as_bytes());
            }
        }
        output.push(b'}');
    }
    output.push(b'}');
    String::from_utf8(output).map_err(|error| HandlerError::Rendering(error.to_string()))
}

fn json(output: &mut Vec<u8>, value: &(impl Serialize + ?Sized)) -> Result<()> {
    serde_json::to_writer(output, value).map_err(|error| HandlerError::Rendering(error.to_string()))
}

/// Serialize a content-addressed shared component pack chunk in one pass.
#[cfg(feature = "packs")]
#[allow(clippy::too_many_arguments)]
pub(super) fn write_shared(
    protocol: &crate::Protocol,
    component_ids: &[&str],
    styles: &crate::route_handler::BorrowedComponentStyleDelta<'_>,
    inventory: &str,
    style_inventory: &str,
    dir_prefix: &str,
    template_jsons: &HashMap<String, String>,
) -> Result<(String, String)> {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;

    let document = protocol.protocol();
    let components = protocol.component_index();
    let est: usize = component_ids
        .iter()
        .filter_map(|id| {
            let meta_len = template_jsons.get(*id).map_or(0, String::len);
            document
                .client_template(id)
                .map(|data| meta_len + data.legacy_html.len())
        })
        .sum();
    let mut body = Vec::with_capacity(256 + est);
    body.extend_from_slice(b",\"inventory\":");
    json(&mut body, inventory)?;
    body.extend_from_slice(b",\"styleInventory\":");
    json(&mut body, style_inventory)?;
    body.extend_from_slice(b",\"required\":");
    json(&mut body, component_ids)?;
    body.extend_from_slice(b",\"bits\":{");
    let mut wrote = false;
    for id in component_ids {
        let Some(index) = components.get(*id) else {
            continue;
        };
        if wrote {
            body.push(b',');
        }
        wrote = true;
        json(&mut body, *id)?;
        body.push(b':');
        json(&mut body, index)?;
    }
    body.push(b'}');
    if !styles.is_empty() {
        body.extend_from_slice(b",\"componentStyles\":");
        json(&mut body, styles)?;
    }

    let mut templates_tail = Vec::with_capacity(64 + est);
    for id in component_ids {
        templates_tail.push(b',');
        json(&mut templates_tail, *id)?;
        templates_tail.push(b':');
        let payload = document
            .client_template(id)
            .ok_or_else(|| HandlerError::MissingFragment((*id).into()))?;
        let meta = template_jsons.get(*id).map_or("", String::as_str);
        if meta.is_empty() {
            json(&mut templates_tail, payload.legacy_html)?;
        } else {
            templates_tail.extend_from_slice(meta.as_bytes());
        }
    }

    let mut hasher = Sha256::new();
    hasher.update(&body);
    hasher.update(&templates_tail);
    let digest = hasher.finalize();
    let mut file_name = String::with_capacity(28);
    file_name.push_str("shared.");
    for byte in &digest[..8] {
        let _ = write!(file_name, "{byte:02x}");
    }
    file_name.push_str(".json");
    let chunk_path = format!("{dir_prefix}{file_name}");

    let mut output = Vec::with_capacity(192 + body.len() + templates_tail.len());
    output.extend_from_slice(b"{\"type\":\"webui-pack\",\"version\":1,\"fragment\":");
    json(&mut output, &chunk_path)?;
    output.extend_from_slice(&body);
    output.extend_from_slice(b",\"templates\":{");
    json(&mut output, &chunk_path)?;
    output.extend_from_slice(b":{\"h\":\"\",\"f\":");
    json(&mut output, &chunk_path)?;
    output.extend_from_slice(b",\"o\":\"_shared\",\"v\":8}");
    output.extend_from_slice(&templates_tail);
    output.extend_from_slice(b"}}");
    let content =
        String::from_utf8(output).map_err(|error| HandlerError::Rendering(error.to_string()))?;
    Ok((file_name, content))
}
