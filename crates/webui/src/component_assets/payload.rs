// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use rayon::prelude::*;
use std::borrow::Cow;
use std::collections::HashMap;
use webui_protocol::{CssStrategy, WebUIProtocol};

use super::graph::AssetGraphPlan;
use super::json::encode_json_string;
use crate::WebUIError;

const PARALLEL_RENDER_THRESHOLD: usize = 128;

pub(super) struct RenderedComponent<'a> {
    pub resource: Option<RenderedStyleResource<'a>>,
    pub template: Cow<'a, str>,
}

#[derive(Clone, Copy)]
pub(super) enum RenderedStyleResource<'a> {
    Link(&'a str),
    Style(&'a str),
    Module(&'a str),
}

pub(super) fn render_component_payloads<'a>(
    protocol: &'a WebUIProtocol,
    template_jsons: &'a HashMap<String, String>,
    plan: &AssetGraphPlan,
) -> Result<Vec<Option<RenderedComponent<'a>>>, WebUIError> {
    let mut payloads: Vec<Option<RenderedComponent<'a>>> = std::iter::repeat_with(|| None)
        .take(plan.component_names.len())
        .collect();
    if plan.emitted_components.len() < PARALLEL_RENDER_THRESHOLD {
        for component in &plan.emitted_components {
            payloads[*component] = Some(render_component(
                protocol,
                template_jsons,
                plan.component_names[*component],
            )?);
        }
        return Ok(payloads);
    }

    let rendered: Vec<Result<(usize, RenderedComponent<'a>), WebUIError>> = plan
        .emitted_components
        .par_iter()
        .map(|component| {
            render_component(protocol, template_jsons, plan.component_names[*component])
                .map(|payload| (*component, payload))
        })
        .collect();
    for payload in rendered {
        let (component, payload) = payload?;
        payloads[component] = Some(payload);
    }
    Ok(payloads)
}

fn render_component<'a>(
    protocol: &'a WebUIProtocol,
    template_jsons: &'a HashMap<String, String>,
    tag: &str,
) -> Result<RenderedComponent<'a>, WebUIError> {
    let component = protocol.components.get(tag).ok_or_else(|| {
        WebUIError::InvalidBuildOptions(format!(
            "component asset payload for <{tag}> is missing protocol metadata"
        ))
    })?;
    let resource = render_style_resource(protocol, tag)?;
    let template = match template_jsons.get(tag).map(String::as_str) {
        Some(json) if !json.is_empty() => Cow::Borrowed(json),
        _ => Cow::Owned(encode_json_string(
            &component.template,
            "component template",
        )?),
    };
    Ok(RenderedComponent { resource, template })
}

/// Resolve a component's delivered style resource, tagged with the shape the
/// asset payload should emit.
///
/// The strategy-dependent field selection lives in
/// [`WebUIProtocol::component_style_resource`]; this only classifies the result
/// so the serializer knows which JSON shape to write.
pub(super) fn render_style_resource<'a>(
    protocol: &'a WebUIProtocol,
    tag: &str,
) -> Result<Option<RenderedStyleResource<'a>>, WebUIError> {
    if !protocol.components.contains_key(tag) {
        return Err(WebUIError::InvalidBuildOptions(format!(
            "component asset style resource for <{tag}> is missing protocol metadata"
        )));
    }
    let Some((resource, strategy)) = protocol.component_style_resource_with_strategy(tag) else {
        return Ok(None);
    };
    Ok(Some(match strategy {
        CssStrategy::Link => RenderedStyleResource::Link(resource),
        CssStrategy::Style => RenderedStyleResource::Style(resource),
        CssStrategy::Module => RenderedStyleResource::Module(resource),
    }))
}
