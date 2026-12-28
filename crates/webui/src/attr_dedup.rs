// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Build-time deduplication of host-attribute-reflected `@attr` keys from
//! initial `#webui-data.state`.
//!
//! At runtime, `WebUIElement.$shouldApplySSRState(key)` skips initializing an
//! `@attr` property from `#webui-data.state` whenever its reflected HTML
//! attribute is already present on the host element (`!this.hasAttribute(attr)`).
//!
//! When build-time projection proves that:
//! 1. A component property `prop` is a non-boolean `@attr` with known static
//!    HTML attribute name `attr_name`,
//! 2. The component is never mounted without host attributes (not a `<route>`
//!    component or component-asset root, and has at least one static call-site),
//! 3. Every call-site of that component in `protocol.fragments` supplies
//!    `attr_name` as a non-complex, non-boolean HTML attribute,
//!
//! then `prop` can be omitted from `component.hydration_keys` while preserving
//! `component.navigation_keys` untouched (and preserving `prop` if any other
//! component on the page reads it via `@observable`). Strictly iterative.

use std::collections::{BTreeMap, HashMap, HashSet};

use webui_protocol::{
    web_ui_fragment::Fragment, StateProjectionMode, WebUIFragment, WebUIFragmentRoute,
    WebUIProtocol,
};

/// Prune `@attr` keys proven always supplied via HTML attributes from per-component
/// `hydration_keys` (downgrading `hydration_mode` to `None` when empty).
///
/// Never mutates `navigation_keys`.
pub(crate) fn prune_always_reflected_attr_keys(
    protocol: &mut WebUIProtocol,
    attr_properties_by_tag: &BTreeMap<String, BTreeMap<String, String>>,
    component_asset_roots: &[String],
) {
    if attr_properties_by_tag.is_empty() {
        return;
    }

    let ineligible = collect_unattributed_instantiation_tags(protocol, component_asset_roots);
    let call_site_intersection = collect_call_site_attribute_intersections(protocol);

    for (tag, attr_map) in attr_properties_by_tag {
        if attr_map.is_empty() || ineligible.contains(tag.as_str()) {
            continue;
        }
        let Some(always_present) = call_site_intersection.get(tag.as_str()) else {
            continue;
        };
        if always_present.is_empty() {
            continue;
        }
        let Some(component) = protocol.components.get_mut(tag) else {
            continue;
        };
        if StateProjectionMode::try_from(component.hydration_mode) != Ok(StateProjectionMode::Keys)
        {
            continue;
        }
        let before_len = component.hydration_keys.len();
        component.hydration_keys.retain(|key| {
            let Some(attr_name) = attr_map.get(key) else {
                return true;
            };
            !always_present.contains(attr_name.as_str())
        });
        if component.hydration_keys.len() != before_len && component.hydration_keys.is_empty() {
            component.hydration_mode = StateProjectionMode::None as i32;
        }
    }
}

/// Components instantiated by the router or component-asset loaders have no
/// static call-site host attributes and must retain their `@attr` hydration keys.
fn collect_unattributed_instantiation_tags(
    protocol: &WebUIProtocol,
    component_asset_roots: &[String],
) -> HashSet<String> {
    let mut ineligible: HashSet<String> = component_asset_roots.iter().cloned().collect();
    for list in protocol.fragments.values() {
        for frag in &list.fragments {
            if let Some(Fragment::Route(route)) = frag.fragment.as_ref() {
                collect_route_tags_iterative(route, &mut ineligible);
            }
        }
    }
    ineligible
}

fn collect_route_tags_iterative(root: &WebUIFragmentRoute, out: &mut HashSet<String>) {
    let mut stack = vec![root];
    while let Some(route) = stack.pop() {
        if !route.fragment_id.is_empty() {
            out.insert(route.fragment_id.clone());
        }
        if !route.pending_component.is_empty() {
            out.insert(route.pending_component.clone());
        }
        if !route.error_component.is_empty() {
            out.insert(route.error_component.clone());
        }
        for child in &route.children {
            stack.push(child);
        }
    }
}

/// For each component tag with >= 1 static call-site in `protocol.fragments`,
/// compute the intersection of non-complex, non-boolean HTML attribute names
/// present on every call-site opening tag.
fn collect_call_site_attribute_intersections(
    protocol: &WebUIProtocol,
) -> HashMap<String, HashSet<String>> {
    let mut intersections: HashMap<String, HashSet<String>> = HashMap::new();

    for list in protocol.fragments.values() {
        let frags = &list.fragments;
        for (idx, frag) in frags.iter().enumerate() {
            let Some(Fragment::Component(comp)) = frag.fragment.as_ref() else {
                continue;
            };
            let attrs = collect_call_site_attrs(frags, idx, &comp.fragment_id);
            match intersections.get_mut(&comp.fragment_id) {
                Some(existing) => existing.retain(|name| attrs.contains(name)),
                None => {
                    intersections.insert(comp.fragment_id.clone(), attrs);
                }
            }
        }
    }

    intersections
}

/// Walk backwards from `Fragment::Component(tag)` at `comp_idx` to the matching
/// `<tag` opening raw fragment, collecting all unconditionally emitted HTML
/// attribute names (`!complex && condition_tree.is_none()`).
fn collect_call_site_attrs(frags: &[WebUIFragment], comp_idx: usize, tag: &str) -> HashSet<String> {
    let mut attrs = HashSet::new();
    let mut i = comp_idx;
    let mut saw_close_gt = false;

    while i > 0 {
        i -= 1;
        match frags[i].fragment.as_ref() {
            Some(Fragment::Raw(raw)) => {
                if !saw_close_gt {
                    if raw.value.starts_with('>') {
                        saw_close_gt = true;
                        continue;
                    }
                    // Allow DSD `<template shadowrootmode=...>` or style tags
                    // emitted between the host's `>` and `Fragment::Component`.
                    if raw.value.starts_with("<template") || raw.value.starts_with("<style") {
                        continue;
                    }
                }
                // Opening tag fragment ends with `<tag` (possibly preceded by static HTML).
                if raw.value.ends_with(tag)
                    && raw.value.len() > tag.len()
                    && raw.value.as_bytes()[raw.value.len() - tag.len() - 1] == b'<'
                {
                    break;
                }
                // Unexpected raw fragment before `<tag` — stop conservatively.
                break;
            }
            Some(Fragment::Attribute(attr)) if saw_close_gt => {
                // Only attributes guaranteed to serialize unconditionally (static
                // literals and mixed template strings) prove the host attribute
                // will be present in SSR HTML; bare dynamic `attr="{{expr}}"` is
                // omitted when its value is null.
                if !attr.complex
                    && attr.condition_tree.is_none()
                    && (attr.raw_value || !attr.template.is_empty())
                {
                    attrs.insert(attr.name.to_ascii_lowercase());
                }
            }
            Some(Fragment::Plugin(_)) => continue,
            Some(Fragment::Signal(sig)) if sig.value.starts_with("}}}webui:") => {
                // Structural compiler marker (e.g. `}}}webui:streaming_root:<tag>`) inside opening tag.
                continue;
            }
            _ => break,
        }
    }

    attrs
}

#[cfg(test)]
mod tests {
    use super::*;
    use webui_protocol::{
        ComponentData, ConditionExpr, FragmentList, WebUIFragmentAttribute, WebUIFragmentComponent,
        WebUIFragmentRaw,
    };

    fn raw_frag(s: &str) -> WebUIFragment {
        WebUIFragment {
            fragment: Some(Fragment::Raw(WebUIFragmentRaw { value: s.into() })),
        }
    }

    fn attr_frag(
        name: &str,
        value: &str,
        complex: bool,
        boolean: bool,
        raw_value: bool,
        template: &str,
    ) -> WebUIFragment {
        WebUIFragment {
            fragment: Some(Fragment::Attribute(Box::new(WebUIFragmentAttribute {
                name: name.into(),
                value: value.into(),
                complex,
                raw_value,
                template: template.into(),
                condition_tree: boolean.then(|| ConditionExpr::identifier(value)),
                ..Default::default()
            }))),
        }
    }

    fn comp_frag(tag: &str) -> WebUIFragment {
        WebUIFragment {
            fragment: Some(Fragment::Component(WebUIFragmentComponent {
                fragment_id: tag.into(),
                streaming_style_source: false,
            })),
        }
    }

    #[test]
    fn omits_guaranteed_serialized_attr_keys_and_preserves_nullable_dynamic_complex_boolean_and_observable_keys(
    ) {
        let mut protocol = WebUIProtocol::default();
        protocol.fragments.insert(
            "index.html".into(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![
                    // Call-site 1 passes static title, template href, bare nullable dynamic subtitle,
                    // omitted cta-href, :payload, ?disabled
                    raw_frag("<my-card"),
                    attr_frag("title", "Static Title", false, false, true, ""),
                    attr_frag("href", "", false, false, false, "attr_0"),
                    attr_frag("subtitle", "subtitle", false, false, false, ""),
                    attr_frag("cta-href", "/cta", false, false, true, ""),
                    attr_frag("payload", "payload", true, false, false, ""),
                    attr_frag("disabled", "disabled", false, true, false, ""),
                    raw_frag(">"),
                    comp_frag("my-card"),
                    raw_frag("</my-card><my-card"),
                    // Call-site 2 passes static title, template href, bare subtitle, omits cta-href
                    attr_frag("title", "Second Title", false, false, true, ""),
                    attr_frag("href", "", false, false, false, "attr_1"),
                    attr_frag("subtitle", "subtitle", false, false, false, ""),
                    raw_frag(">"),
                    comp_frag("my-card"),
                    raw_frag("</my-card>"),
                ],
            },
        );
        protocol.components.insert(
            "my-card".into(),
            ComponentData {
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec![
                    "count".into(),
                    "ctaHref".into(),
                    "disabled".into(),
                    "href".into(),
                    "payload".into(),
                    "subtitle".into(),
                    "title".into(),
                ],
                navigation_mode: Some(StateProjectionMode::Keys as i32),
                navigation_keys: vec![
                    "count".into(),
                    "ctaHref".into(),
                    "disabled".into(),
                    "href".into(),
                    "payload".into(),
                    "subtitle".into(),
                    "title".into(),
                ],
                ..Default::default()
            },
        );

        let attrs = BTreeMap::from([(
            "my-card".into(),
            BTreeMap::from([
                ("title".into(), "title".into()),
                ("href".into(), "href".into()),
                ("subtitle".into(), "subtitle".into()),
                ("ctaHref".into(), "cta-href".into()),
                ("payload".into(), "payload".into()),
            ]),
        )]);
        prune_always_reflected_attr_keys(&mut protocol, &attrs, &[]);

        let comp = &protocol.components["my-card"];
        // `title` (raw_value) and `href` (template) always serialize on BOTH call-sites -> elided!
        // `subtitle` is bare dynamic `{{subtitle}}` (omitted if null) -> preserved!
        // `ctaHref` was omitted on call-site 2 -> preserved!
        // `payload` was `:payload` complex -> preserved!
        // `disabled` was `?disabled` boolean -> preserved!
        // `count` is `@observable` -> preserved!
        assert_eq!(
            comp.hydration_keys,
            vec!["count", "ctaHref", "disabled", "payload", "subtitle"]
        );
        // navigation_keys must never be pruned.
        assert_eq!(
            comp.navigation_keys,
            vec!["count", "ctaHref", "disabled", "href", "payload", "subtitle", "title"]
        );
    }

    #[test]
    fn downgrades_mode_to_none_when_all_hydration_keys_are_reflected_attrs() {
        let mut protocol = WebUIProtocol::default();
        protocol.fragments.insert(
            "index.html".into(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![
                    raw_frag("<my-badge"),
                    attr_frag("label", "Throughput", false, false, true, ""),
                    raw_frag(">"),
                    comp_frag("my-badge"),
                    raw_frag("</my-badge>"),
                ],
            },
        );
        protocol.components.insert(
            "my-badge".into(),
            ComponentData {
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec!["label".into()],
                navigation_mode: Some(StateProjectionMode::Keys as i32),
                navigation_keys: vec!["label".into()],
                ..Default::default()
            },
        );
        let attrs = BTreeMap::from([(
            "my-badge".into(),
            BTreeMap::from([("label".into(), "label".into())]),
        )]);
        prune_always_reflected_attr_keys(&mut protocol, &attrs, &[]);

        let comp = &protocol.components["my-badge"];
        assert!(comp.hydration_keys.is_empty());
        assert_eq!(comp.hydration_mode, StateProjectionMode::None as i32);
        assert_eq!(comp.navigation_keys, vec!["label"]);
    }
}
