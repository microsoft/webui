// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use crate::ProtocolError;
use crate::{
    ClientFragmentData, ComponentAssetStylePreload, ComponentData, ComponentStyleClosure,
    FragmentList, HydrationReadPlan, StyleChunk, WebUIProtocol,
};
use serde::{ser::SerializeMap, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{self, Write};

struct SortedMap<'a, T>(Vec<(&'a str, &'a T)>);

impl<'a, T> SortedMap<'a, T> {
    fn new(values: &'a HashMap<String, T>) -> Self {
        let mut entries: Vec<_> = values
            .iter()
            .map(|(name, value)| (name.as_str(), value))
            .collect();
        entries.sort_unstable_by_key(|(name, _)| *name);
        Self(entries)
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<T: Serialize> Serialize for SortedMap<'_, T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (name, value) in &self.0 {
            map.serialize_entry(name, value)?;
        }
        map.end()
    }
}

#[derive(Serialize)]
struct Content<'a> {
    fragments: SortedMap<'a, FragmentList>,
    tokens: &'a [String],
    components: SortedMap<'a, ComponentData>,
    css_strategy: i32,
    initial_state_strategy: i32,
    module_preloads: &'a [String],
    component_render_css: &'a str,
    style_closures: SortedMap<'a, ComponentStyleClosure>,
    style_chunks: &'a [StyleChunk],
    component_asset_style_preloads: &'a [ComponentAssetStylePreload],
    client_fragments: SortedMap<'a, ClientFragmentData>,
    // Omitted when unset, so builds without an asset base keep their identity.
    #[serde(skip_serializing_if = "is_empty")]
    asset_base: &'a str,
    #[serde(skip_serializing_if = "SortedMap::is_empty")]
    hydration_reads: SortedMap<'a, HydrationReadPlan>,
}

fn is_empty(value: &&str) -> bool {
    value.is_empty()
}

impl<'a> Content<'a> {
    fn new(protocol: &'a WebUIProtocol) -> Self {
        Self {
            fragments: SortedMap::new(&protocol.fragments),
            tokens: &protocol.tokens,
            components: SortedMap::new(&protocol.components),
            css_strategy: protocol.css_strategy,
            initial_state_strategy: protocol.initial_state_strategy,
            module_preloads: &protocol.module_preloads,
            component_render_css: &protocol.component_render_css,
            style_closures: SortedMap::new(&protocol.style_closures),
            style_chunks: &protocol.style_chunks,
            component_asset_style_preloads: &protocol.component_asset_style_preloads,
            client_fragments: SortedMap::new(&protocol.client_fragments),
            asset_base: &protocol.asset_base,
            hydration_reads: SortedMap::new(&protocol.hydration_reads),
        }
    }
}

struct HashWriter(Sha256);

pub(crate) fn message_scope(messages: &[crate::i18n::MessageUse]) -> Result<String, ProtocolError> {
    let mut writer = HashWriter(Sha256::new());
    writer.0.update(b"webui.message-scope/v1\0");
    serde_json::to_writer(&mut writer, messages)
        .map_err(|error| ProtocolError::Validation(error.to_string()))?;
    Ok(crate::build_hash::format_sha256(&writer.0.finalize()))
}

impl Write for HashWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Serialize)]
struct ClientComponent<'a> {
    css: &'a str,
    css_href: &'a str,
    uses_shadow_dom: bool,
    ssr_only_html: bool,
    inert_ssr_only: bool,
}

#[derive(Serialize)]
struct ClientFragmentMeta<'a> {
    owner: &'a str,
    dependencies: &'a [String],
    entry: bool,
}

/// Serialize `FragmentList` with consecutive `Fragment::Raw` entries merged so
/// `compute_client` stays byte-identical before and after `deduplicate_raw_fragments`
/// while preserving exact historical hashes for protocols without adjacent `Raw` ops.
struct CoalescedFragmentList<'a>(&'a FragmentList);

impl Serialize for CoalescedFragmentList<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use crate::compact::shard_coalesce::DoctypePrefixState;

        let has_adjacent_raw = self.0.fragments.windows(2).any(|w| {
            matches!(
                (&w[0].fragment, &w[1].fragment),
                (
                    Some(crate::web_ui_fragment::Fragment::Raw(_)),
                    Some(crate::web_ui_fragment::Fragment::Raw(_))
                )
            )
        });
        if !has_adjacent_raw {
            return self.0.serialize(serializer);
        }
        let mut coalesced = Vec::with_capacity(self.0.fragments.len());
        let mut i = 0;
        while i < self.0.fragments.len() {
            if let Some(crate::web_ui_fragment::Fragment::Raw(first)) =
                self.0.fragments[i].fragment.as_ref()
            {
                let mut leading_doctype =
                    (i == 0).then(|| DoctypePrefixState::Start.advance(first.value.as_bytes()));
                let mut j = i + 1;
                while j < self.0.fragments.len() {
                    let Some(crate::web_ui_fragment::Fragment::Raw(next_raw)) =
                        self.0.fragments[j].fragment.as_ref()
                    else {
                        break;
                    };
                    if let Some(cur_state) = leading_doctype {
                        let next_state = cur_state.advance(next_raw.value.as_bytes());
                        if !matches!(cur_state, DoctypePrefixState::Complete)
                            && matches!(next_state, DoctypePrefixState::Complete)
                        {
                            // Preserve leading `Raw` boundaries when merging would alter
                            // `doctype_prefix_end` style placement on headless documents.
                            break;
                        }
                        leading_doctype = Some(next_state);
                    }
                    j += 1;
                }
                if j == i + 1 {
                    coalesced.push(self.0.fragments[i].clone());
                } else {
                    let total_len: usize = self.0.fragments[i..j]
                        .iter()
                        .filter_map(|item| match item.fragment.as_ref() {
                            Some(crate::web_ui_fragment::Fragment::Raw(r)) => Some(r.value.len()),
                            _ => None,
                        })
                        .sum();
                    let mut merged = String::with_capacity(total_len);
                    merged.push_str(&first.value);
                    for item in &self.0.fragments[i + 1..j] {
                        if let Some(crate::web_ui_fragment::Fragment::Raw(r)) =
                            item.fragment.as_ref()
                        {
                            merged.push_str(&r.value);
                        }
                    }
                    coalesced.push(crate::WebUIFragment::raw(merged));
                }
                i = j;
            } else {
                coalesced.push(self.0.fragments[i].clone());
                i += 1;
            }
        }
        // Reuse `FragmentList`'s derived `Serialize` implementation so field order,
        // names, and future schema changes cannot drift between split and unsplit paths.
        let normalized = FragmentList {
            fragments: coalesced,
            ..*self.0
        };
        normalized.serialize(serializer)
    }
}

struct SortedCoalescedMap<'a>(Vec<(&'a str, CoalescedFragmentList<'a>)>);

impl<'a> SortedCoalescedMap<'a> {
    fn new(values: &'a HashMap<String, FragmentList>) -> Self {
        let mut entries: Vec<_> = values
            .iter()
            .map(|(name, value)| (name.as_str(), CoalescedFragmentList(value)))
            .collect();
        entries.sort_unstable_by_key(|(name, _)| *name);
        Self(entries)
    }
}

impl Serialize for SortedCoalescedMap<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (name, value) in &self.0 {
            map.serialize_entry(name, value)?;
        }
        map.end()
    }
}

#[derive(Serialize)]
struct ClientContent<'a> {
    fragments: SortedCoalescedMap<'a>,
    tokens: &'a [String],
    components: Vec<(&'a str, ClientComponent<'a>)>,
    css_strategy: i32,
    component_render_css: &'a str,
    style_closures: SortedMap<'a, ComponentStyleClosure>,
    style_chunks: &'a [StyleChunk],
    client_fragments: Vec<(&'a str, ClientFragmentMeta<'a>)>,
}

impl<'a> ClientContent<'a> {
    fn new(protocol: &'a WebUIProtocol) -> Self {
        let mut components: Vec<_> = protocol
            .components
            .iter()
            .map(|(tag, c)| {
                (
                    tag.as_str(),
                    ClientComponent {
                        css: &c.css,
                        css_href: &c.css_href,
                        uses_shadow_dom: c.uses_shadow_dom,
                        ssr_only_html: c.ssr_only_html,
                        inert_ssr_only: c.inert_ssr_only,
                    },
                )
            })
            .collect();
        components.sort_unstable_by_key(|(tag, _)| *tag);
        let mut client_fragments: Vec<_> = protocol
            .client_fragments
            .iter()
            .map(|(id, f)| {
                (
                    id.as_str(),
                    ClientFragmentMeta {
                        owner: &f.owner,
                        dependencies: &f.dependencies,
                        entry: f.entry,
                    },
                )
            })
            .collect();
        client_fragments.sort_unstable_by_key(|(id, _)| *id);
        Self {
            fragments: SortedCoalescedMap::new(&protocol.fragments),
            tokens: &protocol.tokens,
            components,
            css_strategy: protocol.css_strategy,
            component_render_css: &protocol.component_render_css,
            style_closures: SortedMap::new(&protocol.style_closures),
            style_chunks: &protocol.style_chunks,
            client_fragments,
        }
    }
}

/// Deterministic 23-char (`"sha256:"` + 16 lowercase hex) fingerprint covering
/// only pre-projection client-visible protocol fields, so `prepare_build()` and
/// `finish()` emit identical `aot/_shared.client.mjs` `buildId` prefixes while
/// detecting template/CSS/route/style skew across deploys.
pub(crate) fn compute_client(protocol: &WebUIProtocol) -> Result<String, ProtocolError> {
    let mut writer = HashWriter(Sha256::new());
    writer.0.update(b"webui.client-content/v1\0");
    serde_json::to_writer(&mut writer, &ClientContent::new(protocol))
        .map_err(|error| ProtocolError::Validation(error.to_string()))?;
    let full = crate::build_hash::format_sha256(writer.0.finalize().as_slice());
    Ok(full[..23].to_owned())
}

pub(crate) fn compute(protocol: &WebUIProtocol) -> Result<String, ProtocolError> {
    let client_prefix = compute_client(protocol)?;
    let mut writer = HashWriter(Sha256::new());
    writer.0.update(b"webui.protocol-content/v1\0");
    serde_json::to_writer(&mut writer, &Content::new(protocol))
        .map_err(|error| ProtocolError::Validation(error.to_string()))?;
    let full = crate::build_hash::format_sha256(writer.0.finalize().as_slice());
    // Embed the 16-hex pre-projection client prefix ahead of 48-hex full hash so
    // `protocol.build_id` remains a 71-char `"sha256:<64-hex>"` sensitive to every
    // protocol field while prefix-matching split-build `aot/_shared.client.mjs`.
    let mut out = String::with_capacity(71);
    out.push_str(&client_prefix);
    out.push_str(&full[7..55]);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WebUIFragment;

    #[test]
    fn identity_is_independent_of_map_iteration_and_its_existing_identity() {
        let entries = [
            (
                "x-first".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<p>First</p>")],
                    ..Default::default()
                },
            ),
            (
                "x-second".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<p>Second</p>")],
                    ..Default::default()
                },
            ),
        ];
        let first = WebUIProtocol::new(entries.clone().into_iter().collect());
        let mut second = WebUIProtocol::new(entries.into_iter().rev().collect());
        second.build_id = "previous".into();
        assert_eq!(compute(&first).unwrap(), compute(&second).unwrap());
        second.tokens.push("changed".into());
        assert_ne!(compute(&first).unwrap(), compute(&second).unwrap());
    }

    #[test]
    fn identity_covers_every_protocol_field_except_itself() {
        let mut protocol = WebUIProtocol::new(HashMap::new());
        protocol.asset_base = "https://cdn.example.com/app/".into();
        let mut expected = serde_json::to_value(&protocol).unwrap();
        expected.as_object_mut().unwrap().remove("build_id");
        assert_eq!(
            serde_json::to_value(Content::new(&protocol)).unwrap(),
            expected
        );
    }

    #[test]
    fn an_unset_asset_base_keeps_existing_identities() {
        let protocol = WebUIProtocol::new(HashMap::new());
        let content = serde_json::to_value(Content::new(&protocol)).unwrap();
        assert!(content.get("asset_base").is_none(), "{content}");
        let mut based = protocol.clone();
        based.asset_base = "/static/".into();
        assert_ne!(compute(&protocol).unwrap(), compute(&based).unwrap());
    }

    #[test]
    fn client_identity_is_invariant_to_raw_fragment_splitting() {
        let mut unsplit = HashMap::new();
        unsplit.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div><span>hello</span></div>"),
                    WebUIFragment::signal("name", false),
                ],
                contains_boundary: false,
            },
        );
        let mut split = HashMap::new();
        split.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::raw("<span>hello</span>"),
                    WebUIFragment::raw("</div>"),
                    WebUIFragment::signal("name", false),
                ],
                contains_boundary: false,
            },
        );
        let p_unsplit = WebUIProtocol::new(unsplit);
        let p_split = WebUIProtocol::new(split);
        assert_eq!(
            compute_client(&p_unsplit).unwrap(),
            compute_client(&p_split).unwrap()
        );
        assert!(compute(&p_split)
            .unwrap()
            .starts_with(&compute_client(&p_unsplit).unwrap()));
    }

    #[test]
    fn client_identity_distinguishes_split_leading_doctype_from_combined_raw() {
        let mut combined = HashMap::new();
        combined.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<!DOCTYPE html><main>hi</main>")],
                contains_boundary: false,
            },
        );
        let mut split_doctype = HashMap::new();
        split_doctype.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<!DOC"),
                    WebUIFragment::raw("TYPE html><main>hi</main>"),
                ],
                contains_boundary: false,
            },
        );
        let p_combined = WebUIProtocol::new(combined);
        let p_split = WebUIProtocol::new(split_doctype);
        assert_ne!(
            compute_client(&p_combined).unwrap(),
            compute_client(&p_split).unwrap(),
            "client identity must distinguish split leading doctype from combined Raw (which changes headless style placement)"
        );
    }
}
