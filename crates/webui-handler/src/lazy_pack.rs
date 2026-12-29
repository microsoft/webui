// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Build-time template packs for lazy regions.
//!
//! A pack is the immutable JSON resource record for one lazy region: its
//! template (including condition plans), private and shared blocks, component
//! dependencies, styles, and inventory bits. Templates and styles that the
//! owning template already guarantees are omitted, and nested lazy regions
//! are separate packs. Builds publish packs as static files; hosts never
//! render them per request.

mod serialization;

use crate::{route_handler, HandlerError, Protocol, Result};
use std::collections::{HashMap, HashSet};
use webui_protocol::compact::{ATTR_KIND_MASK, ATTR_KIND_TEMPLATE};
use webui_protocol::{CompactOp, FragId};

impl Protocol {
    /// Template resources serialized by a lazy region's pack.
    ///
    /// Builds use this to render packs only after every template they contain
    /// has its final metadata.
    ///
    /// # Errors
    ///
    /// Returns [`HandlerError::MissingFragment`] for an unknown region and
    /// propagates malformed compiled metadata.
    #[must_use = "order dependent pack rendering with the returned templates"]
    pub fn lazy_pack_templates(&self, region: &str) -> Result<Vec<String>> {
        let pack = Pack::select(self, region)?;
        Ok(pack.needed.iter().map(|id| (*id).to_owned()).collect())
    }

    /// Render the immutable JSON pack for a lazy region.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::lazy_pack_templates`], plus
    /// serialization failures.
    #[must_use = "publish the rendered pack"]
    pub fn render_lazy_pack(
        &self,
        region: &str,
        template_jsons: &HashMap<String, String>,
    ) -> Result<String> {
        serialization::write(&Pack::select(self, region)?, template_jsons)
    }

    /// Render a region's pack omitting components and styles already carried by
    /// `shared` pack chunks, while still returning the region's full Link
    /// stylesheet closure for parallel `<link>` preloading.
    #[cfg(feature = "packs")]
    pub(crate) fn render_lazy_pack_deduped(
        &self,
        region: &str,
        excluded: &HashSet<&str>,
        shared: &[String],
        template_jsons: &HashMap<String, String>,
    ) -> Result<(String, Vec<&str>)> {
        let full = Pack::select(self, region)?;
        let stylesheets = full.styles.link_hrefs();
        if excluded.is_empty() {
            return Ok((serialization::write(&full, template_jsons)?, stylesheets));
        }
        let deduped = Pack::select_deduped(self, region, excluded, shared)?;
        Ok((serialization::write(&deduped, template_jsons)?, stylesheets))
    }

    /// Render a content-addressed shared component pack chunk under `dir_prefix`.
    #[cfg(feature = "packs")]
    pub(crate) fn render_shared_lazy_pack(
        &self,
        component_ids: &[&str],
        dir_prefix: &str,
        template_jsons: &HashMap<String, String>,
    ) -> Result<(String, String, Vec<String>)> {
        self.ensure_style_metadata()?;
        let document = self.protocol();
        let components = self.component_index();
        let style_index = self.style_resource_index();
        let chunk_index = document.style_chunk_index();
        let styles = route_handler::collect_borrowed_component_style_delta(
            document,
            component_ids.iter().copied(),
            &[],
            style_index,
            &chunk_index,
        )?;
        let link_hrefs: Vec<String> = styles.link_hrefs().into_iter().map(str::to_owned).collect();
        let mut style_bits = Vec::new();
        for name in styles.resource_names() {
            if let Some(&index) = style_index.get(name) {
                route_handler::set_component(&mut style_bits, index);
            }
        }
        let mut bits = Vec::new();
        for &id in component_ids {
            if let Some(&index) = components.get(id) {
                route_handler::set_component(&mut bits, index);
            }
        }
        let inventory = route_handler::encode_inventory(&bits);
        let style_inventory = route_handler::encode_inventory(&style_bits);
        let (file_name, content) = serialization::write_shared(
            self,
            component_ids,
            &styles,
            &inventory,
            &style_inventory,
            dir_prefix,
            template_jsons,
        )?;
        Ok((file_name, content, link_hrefs))
    }
}

struct Pack<'a> {
    protocol: &'a Protocol,
    root: &'a str,
    shared: &'a [String],
    /// Every template the region needs, including owner-provided ones.
    required: Vec<&'a str>,
    /// Templates serialized into the pack.
    needed: Vec<&'a str>,
    styles: route_handler::BorrowedComponentStyleDelta<'a>,
    inventory: String,
    style_inventory: String,
}

impl<'a> Pack<'a> {
    fn select(protocol: &'a Protocol, region: &str) -> Result<Self> {
        Self::select_deduped(protocol, region, &HashSet::new(), &[])
    }

    fn select_deduped(
        protocol: &'a Protocol,
        region: &str,
        excluded: &HashSet<&str>,
        shared: &'a [String],
    ) -> Result<Self> {
        protocol.ensure_style_metadata()?;
        let document = protocol.protocol();
        let data = document
            .client_fragment(region)
            .filter(|data| data.entry)
            .ok_or_else(|| HandlerError::MissingFragment(region.to_owned()))?;
        let root = document.str(data.id);
        let owner = collect_resources(protocol, document.str(data.owner))?;
        let selected = collect_resources(protocol, root)?;
        let components = protocol.component_index();
        let style_index = protocol.style_resource_index();
        let chunk_index = document.style_chunk_index();

        // The owner and its eager closure (plus any shared pack chunks) provide these resources.
        let mut owned = Vec::new();
        for id in owner.iter().copied().chain(excluded.iter().copied()) {
            if let Some(&index) = components.get(id) {
                route_handler::set_component(&mut owned, index);
            }
        }
        let owner_styles = route_handler::collect_borrowed_component_style_delta(
            document,
            owner.iter().copied().chain(excluded.iter().copied()),
            &[],
            style_index,
            &chunk_index,
        )?;
        let mut owned_styles = Vec::new();
        for name in owner_styles.resource_names() {
            if let Some(&index) = style_index.get(name) {
                route_handler::set_component(&mut owned_styles, index);
            }
        }
        let styles = route_handler::collect_borrowed_component_style_delta(
            document,
            selected.iter().copied(),
            &owned_styles,
            style_index,
            &chunk_index,
        )?;
        let mut style_bits = Vec::new();
        for name in styles.resource_names() {
            if let Some(&index) = style_index.get(name) {
                route_handler::set_component(&mut style_bits, index);
            }
        }
        let mut bits = Vec::new();
        let mut needed = Vec::with_capacity(selected.len());
        for &id in &selected {
            if excluded.contains(id) {
                continue;
            }
            match components.get(id) {
                Some(&index) if route_handler::has_component(&owned, index) => {}
                Some(&index) => {
                    route_handler::set_component(&mut bits, index);
                    needed.push(id);
                }
                None => needed.push(id),
            }
        }
        needed.sort_unstable();
        let mut required = selected;
        required.sort_unstable();
        Ok(Self {
            protocol,
            root,
            shared,
            required,
            needed,
            styles,
            inventory: route_handler::encode_inventory(&bits),
            style_inventory: route_handler::encode_inventory(&style_bits),
        })
    }
}

/// Collect a template's ordinary resource closure; nested lazy bodies stay separate.
fn collect_resources<'a>(protocol: &'a Protocol, root: &'a str) -> Result<Vec<&'a str>> {
    let document = protocol.protocol();
    let mut pending: Vec<(Option<&'a str>, Option<FragId>)> =
        vec![(Some(root), document.named_root(root))];
    let mut visited_names = HashSet::new();
    let mut visited_slots = HashSet::new();
    let mut selected = Vec::new();
    while let Some((name, slot)) = pending.pop() {
        let name = name.or_else(|| slot.and_then(|s| document.slot_name(s)));
        if let Some(id) = name {
            if !visited_names.insert(id) {
                continue;
            }
            if document
                .client_template(id)
                .is_some_and(|data| data.has_webui_template || !data.legacy_html.is_empty())
            {
                selected.push(id);
            }
            if let Some(fragment) = document.client_fragment(id) {
                for &dep in document.client_fragment_deps(fragment) {
                    let dep_name = document.str(dep);
                    pending.push((Some(dep_name), document.named_root(dep_name)));
                }
            }
        }
        let slot = slot.or_else(|| name.and_then(|id| document.named_root(id)));
        let Some(slot) = slot else {
            if name.is_some_and(|id| document.client_fragment(id).is_some()) {
                continue;
            }
            return Err(HandlerError::MissingFragment(name.unwrap_or("").to_owned()));
        };
        if !visited_slots.insert(slot) {
            continue;
        }
        for &op in document.body.slot_ops(slot.0 as usize).iter().rev() {
            match op {
                CompactOp::Component { target, comp, .. } => {
                    let cname = if !comp.is_none() {
                        Some(document.str(document.components[comp.0 as usize].tag))
                    } else {
                        document.slot_name(target)
                    };
                    pending.push((cname, (!target.is_none()).then_some(target)));
                }
                CompactOp::ForLoop(for_idx) => {
                    let target = document.body.for_loops[for_idx as usize].target;
                    pending.push((None, (!target.is_none()).then_some(target)));
                }
                CompactOp::IfCond { target, lazy, .. } if !lazy => {
                    pending.push((None, (!target.is_none()).then_some(target)));
                }
                CompactOp::Attribute { operand, flags, .. }
                    if (flags & ATTR_KIND_MASK) == ATTR_KIND_TEMPLATE =>
                {
                    let target = FragId(operand);
                    pending.push((None, (!target.is_none()).then_some(target)));
                }
                CompactOp::AttributeExt(idx) => {
                    let target = document.body.attr_ext[idx as usize].template;
                    if !target.is_none() {
                        pending.push((None, Some(target)));
                    }
                }
                _ => {}
            }
        }
    }
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::collections::HashMap;
    use webui_protocol::{
        lazy_fragment_id, ClientFragmentData, ComponentData, ConditionExpr, FragmentList,
        WebUIFragment, WebUIProtocol,
    };

    fn fixture() -> (Protocol, HashMap<String, String>) {
        let root = lazy_fragment_id("app-shell", 0);
        let nested = lazy_fragment_id("app-shell", 1);
        let mut template_jsons = HashMap::new();
        let mut document = WebUIProtocol::new(HashMap::from([
            (
                "app-shell".to_owned(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::component("shared-badge"),
                        WebUIFragment::lazy_if(ConditionExpr::identifier("open"), &root),
                    ],
                    ..Default::default()
                },
            ),
            (
                root.clone(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::component("shared-badge"),
                        WebUIFragment::component("settings-form"),
                        WebUIFragment::lazy_if(ConditionExpr::identifier("advanced"), &nested),
                    ],
                    ..Default::default()
                },
            ),
            (nested.clone(), FragmentList::default()),
            ("shared-badge".to_owned(), FragmentList::default()),
            ("settings-form".to_owned(), FragmentList::default()),
        ]));
        for tag in ["app-shell", "shared-badge", "settings-form"] {
            document.components.insert(
                tag.to_owned(),
                ComponentData {
                    has_client_template: true,
                    ..Default::default()
                },
            );
            template_jsons.insert(tag.to_owned(), format!(r#"{{"h":"<p>{tag}</p>","v":8}}"#));
        }
        for id in [root, nested] {
            document.client_fragments.insert(
                id.clone(),
                ClientFragmentData {
                    owner: "app-shell".into(),
                    entry: true,
                    ..Default::default()
                },
            );
            template_jsons.insert(id, r#"{"h":"<p>Inline</p>","v":8}"#.into());
        }
        (Protocol::new(document), template_jsons)
    }

    #[test]
    fn packs_omit_owner_templates_and_nested_regions() {
        let (protocol, template_jsons) = fixture();
        let region = lazy_fragment_id("app-shell", 0);
        assert_eq!(
            protocol.lazy_pack_templates(&region).unwrap(),
            [region.as_str(), "settings-form"]
        );
        let pack: Value =
            serde_json::from_str(&protocol.render_lazy_pack(&region, &template_jsons).unwrap())
                .unwrap();
        assert_eq!(pack["type"], "webui-pack");
        assert_eq!(pack["version"], 1);
        assert_eq!(pack["fragment"], region);
        assert!(pack.get("buildId").is_none(), "packs are content-addressed");
        assert!(pack.get("state").is_none());
        assert!(
            pack.get("componentStyles").is_none(),
            "unstyled packs omit the style catalog"
        );
        let templates = pack["templates"].as_object().unwrap();
        assert!(templates.contains_key(&region));
        assert!(templates.contains_key("settings-form"));
        assert!(
            !templates.contains_key("shared-badge"),
            "the owner already mounted it"
        );
        assert!(
            !templates.contains_key("app-shell::lazy:@1"),
            "nested regions are separate packs"
        );
        assert_eq!(
            pack["required"],
            serde_json::json!([region, "settings-form", "shared-badge"])
        );
        let bits = pack["bits"].as_object().unwrap();
        assert_eq!(bits.len(), 2);
        let components = protocol.component_index();
        assert_eq!(bits["settings-form"], components["settings-form"]);
        assert_eq!(bits[&region], components[&region]);
    }

    #[test]
    fn rendering_is_deterministic_and_rejects_unknown_regions() {
        let (protocol, template_jsons) = fixture();
        let region = lazy_fragment_id("app-shell", 0);
        assert_eq!(
            protocol.render_lazy_pack(&region, &template_jsons).unwrap(),
            protocol.render_lazy_pack(&region, &template_jsons).unwrap()
        );
        assert!(matches!(
            protocol.render_lazy_pack("app-shell::lazy:@9", &template_jsons),
            Err(HandlerError::MissingFragment(_))
        ));
        assert!(matches!(
            protocol.lazy_pack_templates("shared-badge"),
            Err(HandlerError::MissingFragment(_))
        ));
    }
}
