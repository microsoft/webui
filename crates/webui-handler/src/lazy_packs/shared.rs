// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Shared component-only pack chunks extracted across sibling lazy regions.
//!
//! When three or more lazy regions introduce the same ordinary component set
//! totaling at least [`MIN_SHARED_PACK_BYTES`] bytes, those component templates
//! and styles are emitted once into `_webui/packs/shared.<hash>.json` and
//! referenced via `"shared"` on each consuming region's pack.

use super::references::Children;
use super::{LazyPackFile, LazyTrigger, PACK_OUTPUT_DIR};
use crate::{Protocol, Result};
use std::collections::{BTreeMap, HashMap, HashSet};
use webui_protocol::WebUIProtocol;

/// Minimum number of consuming lazy regions before extracting a shared chunk.
pub const MIN_SHARED_PACK_CONSUMERS: usize = 3;

/// Minimum combined raw template and style bytes before extracting a shared chunk.
pub const MIN_SHARED_PACK_BYTES: usize = 2_048;

/// Maximum shared pack chunks referenced by any single region pack.
const MAX_SHARED_CHUNKS_PER_REGION: usize = 4;

/// Owner marker identifying a shared component-only pack chunk.
pub const SHARED_PACK_OWNER: &str = "_shared";

pub(super) struct RegionSharedPlan {
    pub(super) excluded: HashSet<String>,
    pub(super) shared_paths: Vec<String>,
}

pub(super) struct SharedExtraction {
    pub(super) shared_files: Vec<LazyPackFile>,
    pub(super) by_region: HashMap<String, RegionSharedPlan>,
}

pub(super) fn extract_shared_packs(
    protocol: &WebUIProtocol,
    template_jsons: &HashMap<String, String>,
    contents: &HashMap<&str, Vec<String>>,
    children: &HashMap<String, Children>,
    view: &Protocol,
) -> Result<SharedExtraction> {
    let mut consumers_by_tag: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (&region, ids) in contents {
        for id in ids {
            if protocol.components.contains_key(id.as_str()) && !children.contains_key(id.as_str())
            {
                consumers_by_tag
                    .entry(id.as_str())
                    .or_default()
                    .push(region);
            }
        }
    }

    let mut classes: BTreeMap<Vec<&str>, Vec<&str>> = BTreeMap::new();
    for (tag, mut consumers) in consumers_by_tag {
        consumers.sort_unstable();
        consumers.dedup();
        if consumers.len() >= MIN_SHARED_PACK_CONSUMERS {
            classes.entry(consumers).or_default().push(tag);
        }
    }
    if classes.is_empty() {
        return Ok(SharedExtraction {
            shared_files: Vec::new(),
            by_region: HashMap::new(),
        });
    }

    let mut candidates: Vec<(usize, Vec<&str>, Vec<&str>)> = Vec::new();
    for (consumers, mut tags) in classes {
        tags.sort_unstable();
        let raw_bytes: usize = tags
            .iter()
            .filter_map(|tag| {
                protocol
                    .components
                    .get(*tag)
                    .map(|c| template_jsons.get(*tag).map_or(0, String::len) + c.css.len())
            })
            .sum();
        if raw_bytes >= MIN_SHARED_PACK_BYTES {
            let savings_weight = raw_bytes.saturating_mul(consumers.len().saturating_sub(1));
            candidates.push((savings_weight, consumers, tags));
        }
    }
    candidates.sort_unstable_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });

    let dir_prefix = format!("{PACK_OUTPUT_DIR}/");
    let mut shared_files = Vec::new();
    let mut by_region: HashMap<String, RegionSharedPlan> = HashMap::new();
    for (_, consumers, tags) in candidates {
        if consumers.iter().any(|region| {
            by_region
                .get(*region)
                .is_some_and(|plan| plan.shared_paths.len() >= MAX_SHARED_CHUNKS_PER_REGION)
        }) {
            continue;
        }
        let (file_name, content, stylesheets) =
            view.render_shared_lazy_pack(&tags, &dir_prefix, template_jsons)?;
        let chunk_path = format!("{dir_prefix}{file_name}");
        for &region in &consumers {
            let plan = by_region
                .entry(region.to_owned())
                .or_insert_with(|| RegionSharedPlan {
                    excluded: HashSet::new(),
                    shared_paths: Vec::new(),
                });
            for &tag in &tags {
                plan.excluded.insert(tag.to_owned());
            }
            plan.shared_paths.push(chunk_path.clone());
        }
        shared_files.push(LazyPackFile {
            file_name,
            content,
            region: chunk_path,
            owner: SHARED_PACK_OWNER.to_owned(),
            trigger: LazyTrigger::Demand,
            components: tags.into_iter().map(str::to_owned).collect(),
            stylesheets,
            scripts: Vec::new(),
            shared_packs: Vec::new(),
            module_chunks: Vec::new(),
            brotli_bytes: None,
        });
    }
    for plan in by_region.values_mut() {
        plan.shared_paths.sort_unstable();
    }
    Ok(SharedExtraction {
        shared_files,
        by_region,
    })
}
