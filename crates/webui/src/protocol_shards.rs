// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Deterministic build-time route-group sharding for finalized [`WebUIProtocol`]
//! artifacts.
//!
//! Emits a versioned [`ProtocolShell`] (`shell.<32-hex>.bin`), independently
//! loadable [`ProtocolShard`] binaries (`shard.<name>.<32-hex>.bin`), and a
//! bootstrap JSON manifest (`shards.json`) alongside the unchanged monolithic
//! `protocol.bin`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use webui_handler::shards::{
    extract_global_shell_facts, plan_route_shards, ShardDirectory, ShardPlanMode,
};
use webui_protocol::shards::{
    encode_protocol_shard_deterministic, encode_protocol_shell_deterministic, lower_sharded_ir,
    measure_shell_section_bytes, shard_hash_prefixed, PROTOCOL_SHARD_SCHEMA_VERSION,
};
use webui_protocol::{
    web_ui_fragment::Fragment, ProtocolShard, ProtocolShardDescriptor, ProtocolShell,
    ShardEdgeKind, ShardFragmentInfo, WebUIFragmentRoute, WebUIProtocol,
};

use crate::WebUIError;

/// Default output-relative subdirectory for emitted shard artifacts.
pub const DEFAULT_PROTOCOL_SHARDS_DIR: &str = "protocol-shards";

/// Strategy for placing fragments shared by two or more non-shell route groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProtocolShardSharedStrategy {
    /// Place multi-group shared fragments into a single `common` shard so
    /// unrelated route groups (that do not reference them) pay 0 bytes.
    #[default]
    #[serde(rename = "common")]
    CommonShard,
    /// Promote any fragment used by two or more route groups into the shell.
    Shell,
}

/// Explicit route-group assignment rule for [`ProtocolShardOptions`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProtocolShardGroup {
    /// Unique lowercase ASCII slug (`[a-z0-9-]`; `shell`, `common`, `overlays` reserved).
    pub name: String,
    /// Route path prefixes matched by longest segment boundary (e.g. `["/mail"]`).
    pub prefixes: Vec<String>,
    /// Optional explicit `<if lazy>` fragment IDs assigned to this group.
    #[serde(default)]
    pub lazy_regions: Vec<String>,
}

/// Opt-in configuration for emitting route-split protocol shards alongside
/// monolithic `protocol.bin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProtocolShardOptions {
    /// Explicit route-group rules. When empty, auto-partitions by the first
    /// unambiguous literal path segment below the root layout.
    #[serde(default)]
    pub route_groups: Vec<ProtocolShardGroup>,
    /// Placement strategy for components shared across multiple route groups.
    #[serde(default)]
    pub shared_strategy: ProtocolShardSharedStrategy,
    /// Split non-route shell `<if lazy>` overlays into an on-demand `overlays`
    /// shard when they do not uniquely target a single route group (default: `true`).
    #[serde(default = "default_true")]
    pub split_lazy_overlays: bool,
    /// Exact URL paths precompiled via the Rust route matcher into
    /// `shards.json`'s `offlineRoutes` disk-precache recipes.
    #[serde(default)]
    pub offline_routes: Vec<String>,
    /// Output-relative POSIX directory for emitted shard files (default: `"protocol-shards"`).
    #[serde(default = "default_out_dir")]
    pub out_dir: String,
}

const fn default_true() -> bool {
    true
}

fn default_out_dir() -> String {
    DEFAULT_PROTOCOL_SHARDS_DIR.to_string()
}

impl Default for ProtocolShardOptions {
    fn default() -> Self {
        Self {
            route_groups: Vec::new(),
            shared_strategy: ProtocolShardSharedStrategy::CommonShard,
            split_lazy_overlays: true,
            offline_routes: Vec::new(),
            out_dir: default_out_dir(),
        }
    }
}

/// One emitted binary protocol artifact (shell or monolithic metadata).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolArtifact {
    /// Basename inside [`ProtocolShardsOutput::out_dir`] (e.g. `"shell.<32-hex>.bin"`).
    pub file_name: String,
    /// Output-root-relative POSIX path (e.g. `"protocol-shards/shell.<32-hex>.bin"`).
    pub href: String,
    /// Full `"mmh3-128:<32-hex>"` integrity digest of [`Self::bytes`].
    pub content_hash: String,
    /// Byte length of [`Self::bytes`].
    pub byte_length: usize,
    /// Complete binary payload including magic prefix.
    pub bytes: Vec<u8>,
}

/// One independently loadable protocol shard artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolShardArtifact {
    /// Dense 1-based shard ID (`0` is shell).
    pub id: u32,
    /// Stable shard slug (e.g. `"common"`, `"mail"`, `"overlays"`).
    pub name: String,
    /// Basename inside [`ProtocolShardsOutput::out_dir`].
    pub file_name: String,
    /// Output-root-relative POSIX path.
    pub href: String,
    /// Full `"mmh3-128:<32-hex>"` integrity digest of [`Self::bytes`].
    pub content_hash: String,
    /// Byte length of [`Self::bytes`].
    pub byte_length: usize,
    /// Prerequisite shard IDs in topological order (excluding shell `0`).
    pub depends_on: Vec<u32>,
    /// Number of fragment records owned by this shard.
    pub record_count: u32,
    /// Complete binary payload including magic prefix.
    pub bytes: Vec<u8>,
}

/// Precomputed build-time offline precache recipe for one exact route path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OfflineRouteRecipe {
    /// Exact authored path requested in [`ProtocolShardOptions::offline_routes`].
    pub path: String,
    /// Required non-shell shard IDs in topological dependency order.
    pub shard_ids: Vec<u32>,
}

/// Byte-level shell and shard breakdown report for budget verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolShardsReport {
    /// Finalized monolithic `protocol.bin` byte length.
    pub monolithic_bytes: usize,
    /// Emitted `shell.<32-hex>.bin` byte length.
    pub shell_bytes: usize,
    /// Serialized byte length of `ProtocolShell.catalog` (global metadata).
    pub shell_catalog_bytes: usize,
    /// Serialized byte length of `ProtocolShell.directory` + `routes` + `boundaries`.
    pub shell_directory_bytes: usize,
    /// Serialized byte length of `ProtocolShell.shell_bodies`.
    pub shell_bodies_bytes: usize,
    /// Sum of emitted non-shell shard binary lengths.
    pub total_shard_bytes: usize,
    /// Per-shard binary byte lengths keyed by shard name.
    pub shard_sizes: BTreeMap<String, usize>,
}

/// Precomputed build-time route-prefix hint for 1-RTT parallel SW cold boot
/// (allows `sw-shards.js` to fetch `shell.bin` + initial route shards in parallel).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteShardHint {
    /// Longest-prefix route path (e.g. `"/mail"`, `"/calendar"`).
    pub prefix: String,
    /// Required non-shell shard IDs in topological dependency order.
    pub shard_ids: Vec<u32>,
}

/// Complete output produced when [`crate::BuildOptions::protocol_shards`] is enabled.
#[derive(Debug, Clone)]
pub struct ProtocolShardsOutput {
    /// Validated output-root-relative POSIX subdirectory (e.g. `"protocol-shards"`).
    pub out_dir: String,
    /// Emitted global shell envelope.
    pub shell: ProtocolArtifact,
    /// Emitted non-shell shards ordered by dense `id` (`1..=N`).
    pub shards: Vec<ProtocolShardArtifact>,
    /// Precomputed offline route recipes for disk-only SW precaching.
    pub offline_routes: Vec<OfflineRouteRecipe>,
    /// Compact route-prefix hints for 1-RTT parallel `shell + shard` cold-boot fetches.
    pub route_hints: Vec<RouteShardHint>,
    /// Deterministic JSON content for `<out_dir>/shards.json`.
    pub manifest_json: String,
    /// Byte-level shell/shard size breakdown.
    pub report: ProtocolShardsReport,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ManifestJson<'a> {
    schema: &'static str,
    build_id: &'a str,
    entry: &'a str,
    shell: ManifestArtifactJson<'a>,
    shards: Vec<ManifestShardJson<'a>>,
    offline_routes: &'a [OfflineRouteRecipe],
    route_hints: &'a [RouteShardHint],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ManifestArtifactJson<'a> {
    href: &'a str,
    content_hash: &'a str,
    byte_length: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ManifestShardJson<'a> {
    id: u32,
    name: &'a str,
    href: &'a str,
    content_hash: &'a str,
    byte_length: usize,
    depends_on: &'a [u32],
    record_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Bucket {
    Shell,
    Common,
    Group(String),
    Overlays,
}

impl Bucket {
    fn shard_name(&self) -> &str {
        match self {
            Self::Shell => "shell",
            Self::Common => "common",
            Self::Group(name) => name.as_str(),
            Self::Overlays => "overlays",
        }
    }
}

/// Partition a finalized monolithic [`WebUIProtocol`] into a validated
/// [`ProtocolShell`], content-addressed [`ProtocolShard`]s, and `shards.json`.
///
/// Must be called strictly **after** projection, leaf dematerialization,
/// hydration-read finalization, asset-base assignment, and `assign_build_id()`.
pub fn partition_protocol(
    protocol: &WebUIProtocol,
    entry_id: &str,
    monolithic_bytes: usize,
    options: &ProtocolShardOptions,
) -> Result<ProtocolShardsOutput, WebUIError> {
    let out_dir = normalize_and_validate_options(protocol, entry_id, options)?;
    let facts = extract_global_shell_facts(protocol);
    let slot_count = facts.sorted_ids.len();

    let mut slot_by_id: HashMap<&str, u32> = HashMap::with_capacity(slot_count);
    for (idx, id) in facts.sorted_ids.iter().enumerate() {
        let slot = u32::try_from(idx).map_err(|_| {
            WebUIError::InvalidBuildOptions("protocol fragment count exceeds u32".to_string())
        })?;
        slot_by_id.insert(id.as_str(), slot);
    }
    let entry_slot = *slot_by_id.get(entry_id).ok_or_else(|| {
        WebUIError::InvalidBuildOptions(format!(
            "protocol entry `{entry_id}` is missing from finalized protocol"
        ))
    })?;

    let (mut slot_edges, routes, eager_adj, lazy_edges) =
        extract_graph(protocol, &facts.sorted_ids, &slot_by_id)?;

    let assignment = compute_ownership(
        protocol,
        entry_slot,
        &facts.sorted_ids,
        &slot_by_id,
        &routes,
        &eager_adj,
        &lazy_edges,
        options,
    )?;

    let (bucket_to_id, ordered_buckets) = assign_shard_ids(&assignment.owners);
    let shard_count = ordered_buckets.len();

    let mut owner_shard_id = vec![0u32; slot_count];
    for (slot, bucket) in assignment.owners.iter().enumerate() {
        owner_shard_id[slot] = *bucket_to_id.get(bucket).unwrap_or(&0);
    }

    // Compute per-shard dense local slots (ordered by ascending global_slot).
    let mut next_local = vec![0u32; shard_count + 1];
    let mut local_slot = vec![0u32; slot_count];
    for (slot, &owner) in owner_shard_id.iter().enumerate() {
        let idx = owner as usize;
        local_slot[slot] = next_local[idx];
        next_local[idx] = next_local[idx].saturating_add(1);
    }

    // Compute topological `depends_on` for each non-shell shard from eager edges.
    let depends_on_map = compute_shard_dependencies(shard_count, &owner_shard_id, &eager_adj);

    // Lower finalized IR once into WUP2 shell catalog+body and per-shard CompactBodyBlocks.
    let lowered = lower_sharded_ir(protocol, &facts.sorted_ids, &owner_shard_id, shard_count)?;

    // Remap `ShardEdgeKind::Route` operands to exact root indices in `lowered.catalog.routes`.
    let route_kind_u32 = ShardEdgeKind::Route as u32;
    for (slot, edges) in slot_edges.iter_mut().enumerate() {
        for chunk in edges.as_chunks_mut::<3>().0 {
            if chunk[1] == route_kind_u32 {
                let op_pos = chunk[0] as usize;
                let r_idx = *lowered
                    .route_idx_by_pos
                    .get(&(slot, op_pos))
                    .ok_or_else(|| {
                        WebUIError::InvalidBuildOptions(format!(
                            "missing lowered route index for slot {slot} pos {op_pos}"
                        ))
                    })?;
                chunk[2] = r_idx;
            }
        }
    }

    // Serialize each non-shell shard deterministically (`WUSHD02`) and compute 128-bit integrity digests.
    let mut shard_artifacts = Vec::with_capacity(shard_count);
    let mut descriptors = Vec::with_capacity(shard_count);
    let mut shard_sizes = BTreeMap::new();
    let mut total_shard_bytes = 0usize;

    for (idx, (bucket, (global_slots, body))) in
        ordered_buckets.iter().zip(lowered.shard_bodies).enumerate()
    {
        let shard_id = u32::try_from(idx + 1)
            .map_err(|_| WebUIError::InvalidBuildOptions("shard count exceeds u32".to_string()))?;
        let name = bucket.shard_name().to_string();
        let depends_on = depends_on_map[shard_id as usize].clone();
        let record_count = u32::try_from(global_slots.len()).unwrap_or(u32::MAX);

        let shard_msg = ProtocolShard {
            build_id: protocol.build_id.as_str().into(),
            shard_id,
            name: name.as_str().into(),
            depends_on: depends_on.clone().into_boxed_slice(),
            global_slots: global_slots.into_boxed_slice(),
            body,
        };
        let bytes = encode_protocol_shard_deterministic(&shard_msg)?;
        let content_hash = shard_hash_prefixed(&bytes);
        let digest_hex = content_hash
            .strip_prefix("mmh3-128:")
            .unwrap_or(content_hash.as_str());
        let byte_length = bytes.len();
        let file_name = format!("shard.{name}.{digest_hex}.bin");
        let href = format!("{out_dir}/{file_name}");

        descriptors.push(ProtocolShardDescriptor {
            shard_id,
            name: name.clone(),
            href: href.clone(),
            content_hash: content_hash.clone(),
            byte_length: u32::try_from(byte_length).map_err(|_| {
                WebUIError::InvalidBuildOptions(format!("shard `{name}` exceeds 4 GiB"))
            })?,
            depends_on: depends_on.clone(),
            record_count,
        });
        total_shard_bytes = total_shard_bytes.saturating_add(byte_length);
        shard_sizes.insert(name.clone(), byte_length);
        shard_artifacts.push(ProtocolShardArtifact {
            id: shard_id,
            name,
            file_name,
            href,
            content_hash,
            byte_length,
            depends_on,
            record_count,
            bytes,
        });
    }

    // Build global directory.
    let mut directory = Vec::with_capacity(slot_count);
    for (slot, id) in facts.sorted_ids.iter().enumerate() {
        let frag_list = protocol
            .fragments
            .get(id)
            .ok_or_else(|| WebUIError::InvalidBuildOptions(format!("missing fragment `{id}`")))?;
        directory.push(ShardFragmentInfo {
            fragment_id: id.clone(),
            owner_shard: owner_shard_id[slot],
            local_slot: local_slot[slot],
            edge_words: slot_edges[slot].clone(),
            flags: facts.slot_flags[slot],
            fragment_count: u32::try_from(frag_list.fragments.len()).unwrap_or(u32::MAX),
        });
    }

    let shell_msg = ProtocolShell {
        schema_version: PROTOCOL_SHARD_SCHEMA_VERSION,
        catalog: lowered.catalog,
        entry_id: entry_id.to_string(),
        shell_global_slots: lowered.shell_global_slots,
        directory,
        shards: descriptors,
        boundaries: facts.boundaries,
        has_virtual_repeats: facts.has_virtual_repeats,
        misplaced_streaming_root_openings: facts.misplaced_streaming_root_openings,
        message_masks: lowered.message_masks,
    };

    // Measure shell sub-section sizes for the shell-metadata budget report.
    let (shell_catalog_bytes, shell_bodies_bytes) = measure_shell_section_bytes(&shell_msg)?;
    let shell_bytes_vec = encode_protocol_shell_deterministic(&shell_msg)?;
    let shell_bytes_len = shell_bytes_vec.len();
    let shell_directory_bytes = shell_bytes_len
        .saturating_sub(shell_catalog_bytes)
        .saturating_sub(shell_bodies_bytes);

    let shell_content_hash = shard_hash_prefixed(&shell_bytes_vec);
    let shell_digest_hex = shell_content_hash
        .strip_prefix("mmh3-128:")
        .unwrap_or(shell_content_hash.as_str());
    let shell_file_name = format!("shell.{shell_digest_hex}.bin");
    let shell_href = format!("{out_dir}/{shell_file_name}");

    // Precompute exact offline route recipes and 1-RTT route-prefix hints using
    // the real Rust route matcher in Buffered mode (excluding unrelated
    // cross-workspace shell `<if lazy>` overlays).
    let dir = ShardDirectory::from_shell(&shell_msg);
    let offline_routes: Vec<OfflineRouteRecipe> = options
        .offline_routes
        .iter()
        .map(|path| {
            let plan = plan_route_shards(
                &dir,
                &shell_msg.catalog,
                entry_slot,
                path,
                ShardPlanMode::Buffered,
            );
            OfflineRouteRecipe {
                path: path.clone(),
                shard_ids: plan.required_shards.to_vec(),
            }
        })
        .collect();
    let route_hints = build_route_shard_hints(&dir, &shell_msg.catalog, entry_slot, &routes);

    let manifest = ManifestJson {
        schema: "webui.protocol-shards/v2",
        build_id: &protocol.build_id,
        entry: entry_id,
        shell: ManifestArtifactJson {
            href: &shell_href,
            content_hash: &shell_content_hash,
            byte_length: shell_bytes_len,
        },
        shards: shard_artifacts
            .iter()
            .map(|s| ManifestShardJson {
                id: s.id,
                name: &s.name,
                href: &s.href,
                content_hash: &s.content_hash,
                byte_length: s.byte_length,
                depends_on: &s.depends_on,
                record_count: s.record_count,
            })
            .collect(),
        offline_routes: &offline_routes,
        route_hints: &route_hints,
    };
    let manifest_json = serde_json::to_string_pretty(&manifest).map_err(|err| {
        WebUIError::InvalidBuildOptions(format!("failed to serialize shards.json: {err}"))
    })?;

    let report = ProtocolShardsReport {
        monolithic_bytes,
        shell_bytes: shell_bytes_len,
        shell_catalog_bytes,
        shell_directory_bytes,
        shell_bodies_bytes,
        total_shard_bytes,
        shard_sizes,
    };

    Ok(ProtocolShardsOutput {
        out_dir,
        shell: ProtocolArtifact {
            file_name: shell_file_name,
            href: shell_href,
            content_hash: shell_content_hash,
            byte_length: shell_bytes_len,
            bytes: shell_bytes_vec,
        },
        shards: shard_artifacts,
        offline_routes,
        route_hints,
        manifest_json,
        report,
    })
}

fn route_prefix_and_probe(full: &str) -> (String, String) {
    let mut literal_prefix = String::new();
    let mut probe_path = String::new();
    let mut hit_dynamic = false;
    for seg in full.split('/').filter(|s| !s.is_empty()) {
        if seg.starts_with(':') || seg.starts_with('*') {
            hit_dynamic = true;
            probe_path.push_str("/_");
        } else {
            if !hit_dynamic {
                literal_prefix.push('/');
                literal_prefix.push_str(seg);
            }
            probe_path.push('/');
            probe_path.push_str(seg);
        }
    }
    if literal_prefix.is_empty() {
        literal_prefix.push('/');
    }
    if probe_path.is_empty() {
        probe_path.push('/');
    }
    (literal_prefix, probe_path)
}

fn build_route_shard_hints(
    dir: &ShardDirectory,
    catalog: &webui_protocol::CompactProtocol,
    entry_slot: u32,
    routes: &[WebUIFragmentRoute],
) -> Vec<RouteShardHint> {
    let mut static_prefixes: BTreeSet<String> = BTreeSet::new();
    let mut param_probes: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut stack: Vec<(&WebUIFragmentRoute, String)> =
        routes.iter().map(|r| (r, String::new())).collect();
    while let Some((route, parent)) = stack.pop() {
        let full = join_route_path(&parent, &route.path);
        let (literal_prefix, probe_path) = route_prefix_and_probe(&full);
        if probe_path == literal_prefix {
            static_prefixes.insert(literal_prefix);
        } else {
            param_probes
                .entry(literal_prefix)
                .or_default()
                .insert(probe_path);
        }
        for child in &route.children {
            stack.push((child, full.clone()));
        }
    }

    // Plan each static prefix directly, and only probe parameterized routes under
    // `literal_prefix` when no direct static route owns that prefix (so deeper
    // parameterized sub-routes like `mail/:folderId/id/:threadId` do not cause
    // false prefetches for a static `/mail` or `/mail/inbox` shell route).
    let mut probes_by_prefix: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for prefix in &static_prefixes {
        probes_by_prefix
            .entry(prefix.clone())
            .or_default()
            .insert(prefix.clone());
    }
    for (prefix, probes) in param_probes {
        if !static_prefixes.contains(&prefix) {
            probes_by_prefix.entry(prefix).or_default().extend(probes);
        }
    }

    // Deduplicate redundant child prefixes whose required shard set equals their parent's.
    let mut raw_hints: Vec<RouteShardHint> = probes_by_prefix
        .into_iter()
        .filter_map(|(prefix, probes)| {
            let mut shard_ids: BTreeSet<u32> = BTreeSet::new();
            for probe in probes {
                let plan =
                    plan_route_shards(dir, catalog, entry_slot, &probe, ShardPlanMode::Buffered);
                shard_ids.extend(plan.required_shards.iter().copied());
            }
            (!shard_ids.is_empty()).then_some(RouteShardHint {
                prefix,
                shard_ids: shard_ids.into_iter().collect(),
            })
        })
        .collect();
    raw_hints.sort_by(|a, b| {
        a.prefix
            .len()
            .cmp(&b.prefix.len())
            .then(a.prefix.cmp(&b.prefix))
    });
    let mut compact: Vec<RouteShardHint> = Vec::with_capacity(raw_hints.len());
    for hint in raw_hints {
        let covered_by_parent = compact
            .iter()
            .rev()
            .find(|parent| path_matches_prefix(&hint.prefix, &parent.prefix))
            .is_some_and(|parent| parent.shard_ids == hint.shard_ids);
        if !covered_by_parent {
            compact.push(hint);
        }
    }
    compact
}

/// Write immutable content-addressed shard and shell binaries to `out_dir`
/// first, then atomically replace `shards.json`.
///
/// Existing immutable binaries are preserved untouched if already present so
/// active deployments overlapping a rollout never lose older shards.
pub fn write_protocol_shards(
    out_dir: &Path,
    output: &ProtocolShardsOutput,
) -> Result<(), WebUIError> {
    let dir = out_dir.join(&output.out_dir);
    fs::create_dir_all(&dir).map_err(|source| WebUIError::Io {
        context: format!("Failed to create {}", dir.display()),
        source,
    })?;

    // 1. Write immutable shard binaries first.
    for shard in &output.shards {
        write_immutable_binary(&dir.join(&shard.file_name), &shard.bytes)?;
    }
    // 2. Write immutable shell binary (referencing the already-written shards).
    write_immutable_binary(&dir.join(&output.shell.file_name), &output.shell.bytes)?;
    // 3. Atomically write mutable bootstrap manifest `shards.json` last.
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let manifest_path = dir.join("shards.json");
    let tmp_path = dir.join(format!("shards.json.tmp.{}.{seq}", std::process::id()));
    fs::write(&tmp_path, output.manifest_json.as_bytes()).map_err(|source| WebUIError::Io {
        context: format!("Failed to write {}", tmp_path.display()),
        source,
    })?;
    fs::rename(&tmp_path, &manifest_path).map_err(|source| WebUIError::Io {
        context: format!("Failed to atomically publish {}", manifest_path.display()),
        source,
    })?;
    Ok(())
}

fn write_immutable_binary(path: &Path, bytes: &[u8]) -> Result<(), WebUIError> {
    if fs::read(path).is_ok_and(|existing| existing == bytes) {
        return Ok(());
    }
    fs::write(path, bytes).map_err(|source| WebUIError::Io {
        context: format!("Failed to write {}", path.display()),
        source,
    })
}

fn normalize_and_validate_options(
    protocol: &WebUIProtocol,
    entry_id: &str,
    options: &ProtocolShardOptions,
) -> Result<String, WebUIError> {
    if protocol.build_id.is_empty() {
        return Err(WebUIError::InvalidBuildOptions(
            "protocol sharding requires a finalized protocol with build_id".to_string(),
        ));
    }
    if !protocol.fragments.contains_key(entry_id) {
        return Err(WebUIError::InvalidBuildOptions(format!(
            "entry fragment `{entry_id}` not found in protocol"
        )));
    }
    let out_dir = options.out_dir.trim().trim_matches('/').to_string();
    if out_dir.is_empty()
        || out_dir.contains('\\')
        || out_dir.contains('\0')
        || out_dir.split('/').any(|seg| {
            seg.is_empty()
                || seg == "."
                || seg == ".."
                || !seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        })
    {
        return Err(WebUIError::InvalidBuildOptions(format!(
            "invalid protocol shard output directory `{}` (path segments must use ASCII alphanumeric, `-`, `_`, or `.` characters)",
            options.out_dir
        )));
    }

    let mut seen_names = HashSet::new();
    let mut seen_prefixes: HashMap<String, &str> = HashMap::new();
    let mut seen_lazy: HashMap<&str, &str> = HashMap::new();

    for group in &options.route_groups {
        validate_group_slug(&group.name)?;
        if !seen_names.insert(group.name.as_str()) {
            return Err(WebUIError::InvalidBuildOptions(format!(
                "duplicate protocol shard group name `{}`",
                group.name
            )));
        }
        if group.prefixes.is_empty() {
            return Err(WebUIError::InvalidBuildOptions(format!(
                "protocol shard group `{}` must specify at least one route prefix",
                group.name
            )));
        }
        for prefix in &group.prefixes {
            let norm = normalize_prefix(prefix)?;
            if let Some(prev) = seen_prefixes.insert(norm.clone(), group.name.as_str()) {
                if prev != group.name {
                    return Err(WebUIError::InvalidBuildOptions(format!(
                        "conflicting route prefix `{norm}` assigned to both `{prev}` and `{}`",
                        group.name
                    )));
                }
            }
        }
        for region in &group.lazy_regions {
            if !protocol.fragments.contains_key(region) {
                return Err(WebUIError::InvalidBuildOptions(format!(
                    "protocol shard group `{}` references unknown lazy region `{region}`",
                    group.name
                )));
            }
            if let Some(prev) = seen_lazy.insert(region.as_str(), group.name.as_str()) {
                if prev != group.name {
                    return Err(WebUIError::InvalidBuildOptions(format!(
                        "lazy region `{region}` assigned to both `{prev}` and `{}`",
                        group.name
                    )));
                }
            }
        }
    }
    Ok(out_dir)
}

fn validate_group_slug(name: &str) -> Result<(), WebUIError> {
    if name.is_empty()
        || matches!(name, "shell" | "common" | "overlays")
        || name.starts_with('-')
        || name.ends_with('-')
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(WebUIError::InvalidBuildOptions(format!(
            "invalid protocol shard group name `{name}` (must be lowercase [a-z0-9-] and not reserved: shell, common, overlays)"
        )));
    }
    Ok(())
}

fn normalize_prefix(prefix: &str) -> Result<String, WebUIError> {
    let trimmed = prefix.trim();
    if !trimmed.starts_with('/') {
        return Err(WebUIError::InvalidBuildOptions(format!(
            "protocol shard route prefix `{prefix}` must start with `/`"
        )));
    }
    let clean = trimmed.trim_end_matches('/');
    Ok(if clean.is_empty() {
        "/".to_string()
    } else {
        clean.to_string()
    })
}

type ExtractedGraph = (
    Vec<Vec<u32>>,
    Vec<WebUIFragmentRoute>,
    Vec<Vec<u32>>,
    Vec<(u32, u32)>,
);

fn extract_graph(
    protocol: &WebUIProtocol,
    sorted_ids: &[String],
    slot_by_id: &HashMap<&str, u32>,
) -> Result<ExtractedGraph, WebUIError> {
    let count = sorted_ids.len();
    let mut slot_edges = vec![Vec::new(); count];
    let mut routes = Vec::new();
    let mut eager_adj = vec![Vec::new(); count];
    let mut lazy_edges = Vec::new();

    for (slot_idx, id) in sorted_ids.iter().enumerate() {
        let Some(list) = protocol.fragments.get(id.as_str()) else {
            continue;
        };
        let slot_u32 = u32::try_from(slot_idx).unwrap_or(u32::MAX);
        let edges = &mut slot_edges[slot_idx];
        let eager = &mut eager_adj[slot_idx];

        for (pos, frag) in list.fragments.iter().enumerate() {
            let pos_u32 = u32::try_from(pos).unwrap_or(u32::MAX);
            match frag.fragment.as_ref() {
                Some(Fragment::Component(comp)) => {
                    let target = require_slot(slot_by_id, &comp.fragment_id)?;
                    edges.extend_from_slice(&[pos_u32, ShardEdgeKind::Component as u32, target]);
                    eager.push(target);
                }
                Some(Fragment::IfCond(ic)) => {
                    let target = require_slot(slot_by_id, &ic.fragment_id)?;
                    if ic.lazy {
                        edges.extend_from_slice(&[pos_u32, ShardEdgeKind::LazyIf as u32, target]);
                        lazy_edges.push((slot_u32, target));
                    } else {
                        edges.extend_from_slice(&[pos_u32, ShardEdgeKind::If as u32, target]);
                        eager.push(target);
                    }
                }
                Some(Fragment::ForLoop(fl)) => {
                    let target = require_slot(slot_by_id, &fl.fragment_id)?;
                    edges.extend_from_slice(&[pos_u32, ShardEdgeKind::For as u32, target]);
                    eager.push(target);
                }
                Some(Fragment::Attribute(attr)) if !attr.template.is_empty() => {
                    let target = require_slot(slot_by_id, &attr.template)?;
                    edges.extend_from_slice(&[pos_u32, ShardEdgeKind::Attribute as u32, target]);
                    eager.push(target);
                }
                Some(Fragment::Route(route)) => {
                    let route_idx = u32::try_from(routes.len()).map_err(|_| {
                        WebUIError::InvalidBuildOptions("route count exceeds u32".to_string())
                    })?;
                    routes.push((**route).clone());
                    edges.extend_from_slice(&[pos_u32, ShardEdgeKind::Route as u32, route_idx]);
                }
                Some(Fragment::Outlet(_)) => {
                    edges.extend_from_slice(&[pos_u32, ShardEdgeKind::Outlet as u32, 0]);
                }
                Some(Fragment::Boundary(boundary)) if !boundary.fallback_fragment_id.is_empty() => {
                    let target = require_slot(slot_by_id, &boundary.fallback_fragment_id)?;
                    edges.extend_from_slice(&[
                        pos_u32,
                        ShardEdgeKind::BoundaryFallback as u32,
                        target,
                    ]);
                    eager.push(target);
                }
                _ => {}
            }
        }
        eager.sort_unstable();
        eager.dedup();
    }

    Ok((slot_edges, routes, eager_adj, lazy_edges))
}

fn require_slot(slot_by_id: &HashMap<&str, u32>, id: &str) -> Result<u32, WebUIError> {
    slot_by_id.get(id).copied().ok_or_else(|| {
        WebUIError::InvalidBuildOptions(format!(
            "missing fragment reference `{id}` during sharding"
        ))
    })
}

struct OwnershipAssignment {
    owners: Vec<Bucket>,
}

#[allow(clippy::too_many_arguments)]
fn compute_ownership(
    protocol: &WebUIProtocol,
    entry_slot: u32,
    sorted_ids: &[String],
    slot_by_id: &HashMap<&str, u32>,
    routes: &[WebUIFragmentRoute],
    eager_adj: &[Vec<u32>],
    lazy_edges: &[(u32, u32)],
    options: &ProtocolShardOptions,
) -> Result<OwnershipAssignment, WebUIError> {
    let slot_count = sorted_ids.len();
    let mut consumers: Vec<BTreeSet<Bucket>> = vec![BTreeSet::new(); slot_count];

    // 1. Shell eager seeds: entry + root layout routes + all pending/error boundaries.
    let mut shell_seeds = vec![entry_slot];
    let mut route_seeds: Vec<(Bucket, u32)> = Vec::new();
    collect_route_seeds(
        routes,
        slot_by_id,
        options,
        &mut shell_seeds,
        &mut route_seeds,
    )?;

    propagate_eager_bucket(&Bucket::Shell, &shell_seeds, eager_adj, &mut consumers);
    for (bucket, seed_slot) in &route_seeds {
        propagate_eager_bucket(bucket, &[*seed_slot], eager_adj, &mut consumers);
    }

    // 2. Explicit lazy region map.
    let mut explicit_lazy: HashMap<u32, Bucket> = HashMap::new();
    for group in &options.route_groups {
        for region in &group.lazy_regions {
            if let Some(&slot) = slot_by_id.get(region.as_str()) {
                explicit_lazy.insert(slot, Bucket::Group(group.name.clone()));
            }
        }
    }

    // 3. Assign `<if lazy>` targets iteratively to fixed point (handles nested lazy).
    let lazy_ctx = LazyDecisionContext {
        explicit_lazy: &explicit_lazy,
        eager_adj,
        options,
    };
    let mut assigned_lazy: HashMap<u32, Bucket> = HashMap::new();
    let mut changed = true;
    while changed {
        changed = false;
        for &(owner_slot, target_slot) in lazy_edges {
            if assigned_lazy.contains_key(&target_slot) || consumers[owner_slot as usize].is_empty()
            {
                continue;
            }
            let target_bucket = lazy_ctx.decide(owner_slot, target_slot, &consumers);
            assigned_lazy.insert(target_slot, target_bucket.clone());
            propagate_eager_bucket(&target_bucket, &[target_slot], eager_adj, &mut consumers);
            changed = true;
        }
    }

    // Any remaining lazy edge whose owner was unreached gets resolved now.
    for &(owner_slot, target_slot) in lazy_edges {
        if let std::collections::hash_map::Entry::Vacant(entry) = assigned_lazy.entry(target_slot) {
            let target_bucket = lazy_ctx.decide(owner_slot, target_slot, &consumers);
            entry.insert(target_bucket.clone());
            propagate_eager_bucket(&target_bucket, &[target_slot], eager_adj, &mut consumers);
        }
    }

    // 4. Also fold `client_fragments` non-lazy dependencies for shell/pending boundaries.
    for cf in protocol.client_fragments.values() {
        if let Some(&owner_slot) = slot_by_id.get(cf.owner.as_str()) {
            if consumers[owner_slot as usize].contains(&Bucket::Shell) {
                let dep_slots: Vec<u32> = cf
                    .dependencies
                    .iter()
                    .filter_map(|dep| slot_by_id.get(dep.as_str()).copied())
                    .collect();
                if !dep_slots.is_empty() && !assigned_lazy.contains_key(&owner_slot) {
                    // Preserve lazy isolation: only propagate non-lazy shell deps.
                    for dep in dep_slots {
                        if !assigned_lazy.contains_key(&dep) && consumers[dep as usize].is_empty() {
                            propagate_eager_bucket(
                                &Bucket::Shell,
                                &[dep],
                                eager_adj,
                                &mut consumers,
                            );
                        }
                    }
                }
            }
        }
    }

    // 5. Collapse consumer sets into exactly one physical Bucket per global slot.
    let mut owners = vec![Bucket::Shell; slot_count];
    for (slot, set) in consumers.iter().enumerate() {
        owners[slot] = collapse_consumers(set, options.shared_strategy);
    }

    // 6. Enforce topological DAG invariant:
    //    - Shell (0) MUST NEVER eagerly reference a non-shell slot (promote target to Shell).
    //    - A non-shell bucket MUST ONLY eagerly reference Shell, itself, or Common (promote
    //      cross-group eager targets to Common, or Shell if CommonShard is disabled).
    let mut fixed = false;
    while !fixed {
        fixed = true;
        for (src, targets) in eager_adj.iter().enumerate() {
            let src_bucket = owners[src].clone();
            for &dst in targets {
                let dst_idx = dst as usize;
                let dst_bucket = &owners[dst_idx];
                if src_bucket == *dst_bucket || *dst_bucket == Bucket::Shell {
                    continue;
                }
                if src_bucket == Bucket::Shell {
                    owners[dst_idx] = Bucket::Shell;
                    fixed = false;
                } else if *dst_bucket != Bucket::Common {
                    // Cross-group eager dependency (or Common -> non-shell): promote to Common/Shell.
                    let promoted = match (&src_bucket, options.shared_strategy) {
                        (Bucket::Common, _) | (_, ProtocolShardSharedStrategy::Shell) => {
                            Bucket::Shell
                        }
                        (_, ProtocolShardSharedStrategy::CommonShard) => Bucket::Common,
                    };
                    if owners[dst_idx] != promoted {
                        owners[dst_idx] = promoted;
                        fixed = false;
                    }
                }
            }
        }
    }

    Ok(OwnershipAssignment { owners })
}

struct LazyDecisionContext<'a> {
    explicit_lazy: &'a HashMap<u32, Bucket>,
    eager_adj: &'a [Vec<u32>],
    options: &'a ProtocolShardOptions,
}

impl LazyDecisionContext<'_> {
    fn decide(&self, owner_slot: u32, target_slot: u32, consumers: &[BTreeSet<Bucket>]) -> Bucket {
        if let Some(bucket) = self.explicit_lazy.get(&target_slot) {
            return bucket.clone();
        }
        // Check if the lazy target's eager closure already uniquely targets one route group
        // (e.g. `mail-app::lazy:@3` rendering `mail-settings-page` owned by `settings`).
        let mut reached_groups: BTreeSet<String> = BTreeSet::new();
        let mut stack = vec![target_slot];
        let mut visited = HashSet::new();
        while let Some(slot) = stack.pop() {
            if !visited.insert(slot) {
                continue;
            }
            for b in &consumers[slot as usize] {
                if let Bucket::Group(name) = b {
                    reached_groups.insert(name.clone());
                }
            }
            stack.extend_from_slice(&self.eager_adj[slot as usize]);
        }
        if reached_groups.len() == 1 {
            if let Some(group_name) = reached_groups.into_iter().next() {
                return Bucket::Group(group_name);
            }
        }
        let owner_consumers = &consumers[owner_slot as usize];
        if owner_consumers.contains(&Bucket::Shell) {
            if self.options.split_lazy_overlays {
                return Bucket::Overlays;
            }
            return Bucket::Shell;
        }
        if owner_consumers.len() == 1 {
            if let Some(single) = owner_consumers.iter().next() {
                return single.clone();
            }
        }
        if self.options.split_lazy_overlays {
            Bucket::Overlays
        } else {
            Bucket::Shell
        }
    }
}

fn collapse_consumers(
    set: &BTreeSet<Bucket>,
    shared_strategy: ProtocolShardSharedStrategy,
) -> Bucket {
    if set.is_empty() || set.contains(&Bucket::Shell) {
        return Bucket::Shell;
    }
    if set.len() == 1 {
        return set.iter().next().cloned().unwrap_or(Bucket::Shell);
    }
    match shared_strategy {
        ProtocolShardSharedStrategy::CommonShard => Bucket::Common,
        ProtocolShardSharedStrategy::Shell => Bucket::Shell,
    }
}

fn propagate_eager_bucket(
    bucket: &Bucket,
    seeds: &[u32],
    eager_adj: &[Vec<u32>],
    consumers: &mut [BTreeSet<Bucket>],
) {
    let mut stack: Vec<u32> = seeds.to_vec();
    while let Some(slot) = stack.pop() {
        if consumers[slot as usize].insert(bucket.clone()) {
            stack.extend_from_slice(&eager_adj[slot as usize]);
        }
    }
}

fn collect_route_seeds(
    routes: &[WebUIFragmentRoute],
    slot_by_id: &HashMap<&str, u32>,
    options: &ProtocolShardOptions,
    shell_seeds: &mut Vec<u32>,
    route_seeds: &mut Vec<(Bucket, u32)>,
) -> Result<(), WebUIError> {
    struct RouteFrame<'a> {
        route: &'a WebUIFragmentRoute,
        parent_path: String,
        parent_bucket: Option<Bucket>,
    }

    let mut stack: Vec<RouteFrame<'_>> = routes
        .iter()
        .map(|route| RouteFrame {
            route,
            parent_path: String::new(),
            parent_bucket: None,
        })
        .collect();

    while let Some(frame) = stack.pop() {
        let full_path = join_route_path(&frame.parent_path, &frame.route.path);
        // Pin pending & error boundary components to shell unconditionally.
        for boundary_tag in [&frame.route.pending_component, &frame.route.error_component] {
            if !boundary_tag.is_empty() {
                if let Some(&slot) = slot_by_id.get(boundary_tag.as_str()) {
                    shell_seeds.push(slot);
                }
            }
        }

        let is_root_layout = full_path == "/" && !frame.route.children.is_empty();
        let bucket = if is_root_layout {
            Bucket::Shell
        } else {
            resolve_route_bucket(&full_path, frame.parent_bucket.as_ref(), options)?
        };

        for id in [
            frame.route.fragment_id.as_str(),
            frame.route.content_fragment_id.as_str(),
        ] {
            if !id.is_empty() {
                if let Some(&slot) = slot_by_id.get(id) {
                    if bucket == Bucket::Shell {
                        shell_seeds.push(slot);
                    } else {
                        route_seeds.push((bucket.clone(), slot));
                    }
                }
            }
        }

        let next_parent_bucket = if bucket == Bucket::Shell {
            None
        } else {
            Some(bucket)
        };
        for child in &frame.route.children {
            stack.push(RouteFrame {
                route: child,
                parent_path: full_path.clone(),
                parent_bucket: next_parent_bucket.clone(),
            });
        }
    }
    Ok(())
}

fn join_route_path(parent: &str, child: &str) -> String {
    let trimmed = child.trim();
    if trimmed.is_empty() {
        return if parent.is_empty() {
            "/".to_string()
        } else {
            parent.to_string()
        };
    }
    if trimmed.starts_with('/') {
        let clean = trimmed.trim_end_matches('/');
        return if clean.is_empty() {
            "/".to_string()
        } else {
            clean.to_string()
        };
    }
    let rel = trimmed.trim_start_matches("./").trim_end_matches('/');
    let base = parent.trim_end_matches('/');
    if base.is_empty() {
        format!("/{rel}")
    } else if rel.is_empty() {
        base.to_string()
    } else {
        format!("{base}/{rel}")
    }
}

fn resolve_route_bucket(
    full_path: &str,
    parent_bucket: Option<&Bucket>,
    options: &ProtocolShardOptions,
) -> Result<Bucket, WebUIError> {
    if !options.route_groups.is_empty() {
        let mut best: Option<(usize, &str)> = None;
        for group in &options.route_groups {
            for prefix in &group.prefixes {
                let norm = normalize_prefix(prefix)?;
                if path_matches_prefix(full_path, &norm) {
                    let len = norm.len();
                    if best.is_none_or(|(best_len, _)| len > best_len) {
                        best = Some((len, group.name.as_str()));
                    }
                }
            }
        }
        if let Some((_, name)) = best {
            return Ok(Bucket::Group(name.to_string()));
        }
        return Ok(parent_bucket.cloned().unwrap_or(Bucket::Shell));
    }

    // Auto-partition by first unambiguous literal segment below root.
    if let Some(first_seg) = full_path.split('/').find(|s| !s.is_empty()) {
        if !first_seg.starts_with(':') && !first_seg.starts_with('*') {
            if let Some(slug) = sanitize_auto_slug(first_seg) {
                return Ok(Bucket::Group(slug));
            }
        }
    }
    Ok(parent_bucket.cloned().unwrap_or(Bucket::Shell))
}

fn path_matches_prefix(full_path: &str, prefix: &str) -> bool {
    if prefix == "/" {
        return full_path.starts_with('/');
    }
    full_path == prefix
        || full_path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn sanitize_auto_slug(segment: &str) -> Option<String> {
    let mut slug = String::with_capacity(segment.len());
    for b in segment.bytes() {
        if b.is_ascii_alphanumeric() {
            slug.push(char::from(b.to_ascii_lowercase()));
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        return None;
    }
    if matches!(slug.as_str(), "shell" | "common" | "overlays") {
        slug.insert_str(0, "route-");
    }
    Some(slug)
}

fn assign_shard_ids(owners: &[Bucket]) -> (HashMap<Bucket, u32>, Vec<Bucket>) {
    let mut has_common = false;
    let mut has_overlays = false;
    let mut groups: BTreeSet<String> = BTreeSet::new();

    for bucket in owners {
        match bucket {
            Bucket::Shell => {}
            Bucket::Common => has_common = true,
            Bucket::Overlays => has_overlays = true,
            Bucket::Group(name) => {
                groups.insert(name.clone());
            }
        }
    }

    let mut ordered = Vec::new();
    if has_common {
        ordered.push(Bucket::Common);
    }
    for name in groups {
        ordered.push(Bucket::Group(name));
    }
    if has_overlays {
        ordered.push(Bucket::Overlays);
    }

    let mut map = HashMap::with_capacity(ordered.len() + 1);
    map.insert(Bucket::Shell, 0);
    for (idx, bucket) in ordered.iter().enumerate() {
        if let Ok(id) = u32::try_from(idx + 1) {
            map.insert(bucket.clone(), id);
        }
    }
    (map, ordered)
}

fn compute_shard_dependencies(
    shard_count: usize,
    owner_shard_id: &[u32],
    eager_adj: &[Vec<u32>],
) -> Vec<Vec<u32>> {
    let mut deps: Vec<BTreeSet<u32>> = vec![BTreeSet::new(); shard_count + 1];
    for (src, targets) in eager_adj.iter().enumerate() {
        let src_owner = owner_shard_id[src];
        if src_owner == 0 {
            continue;
        }
        for &dst in targets {
            let dst_owner = owner_shard_id[dst as usize];
            if dst_owner != 0 && dst_owner != src_owner {
                deps[src_owner as usize].insert(dst_owner);
            }
        }
    }
    deps.into_iter().map(|s| s.into_iter().collect()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build, build_to_disk, BuildOptions, CssStrategy, DomStrategy, Plugin};
    use tempfile::TempDir;
    use webui_protocol::shards::{decode_protocol_shard, decode_protocol_shell};

    fn multi_route_app() -> TempDir {
        let dir = TempDir::new().expect("tempdir");
        let files = [
            (
                "index.html",
                r#"<!DOCTYPE html><html><head><title>App</title></head><body><route path="/" component="app-shell"><route path="/mail" component="mail-page" pending="app-skeleton"></route><route path="/calendar" component="calendar-page"></route><route path="/settings" component="settings-page"></route></route></body></html>"#,
            ),
            (
                "app-shell.html",
                r#"<template><header>Nav</header><if condition="showSettings" lazy><settings-page></settings-page></if><if condition="showOverlay" lazy><quick-overlay></quick-overlay></if><outlet></outlet></template>"#,
            ),
            ("app-skeleton.html", "<template><div>Loading...</div></template>"),
            (
                "mail-page.html",
                "<template><shared-badge text=\"{{badge}}\"></shared-badge><p>Mail {{inbox}}</p></template>",
            ),
            (
                "calendar-page.html",
                "<template><shared-badge text=\"{{badge}}\"></shared-badge><p>Calendar {{events}}</p></template>",
            ),
            (
                "settings-page.html",
                "<template><p>Settings {{theme}}</p></template>",
            ),
            (
                "quick-overlay.html",
                "<template><aside>Quick Overlay</aside></template>",
            ),
            (
                "shared-badge.html",
                "<template><span>{{text}}</span></template>",
            ),
            ("shared-badge.css", "shared-badge { color: red; }"),
        ];
        for (name, content) in files {
            fs::write(dir.path().join(name), content).expect("write fixture");
        }
        dir
    }

    #[test]
    fn partitions_multi_route_app_with_common_settings_lazy_and_overlays() {
        let app = multi_route_app();
        let result = build(BuildOptions {
            app_dir: app.path().to_path_buf(),
            css: CssStrategy::Link,
            dom: DomStrategy::Light,
            plugin: Some(Plugin::WebUI),
            protocol_shards: Some(ProtocolShardOptions {
                offline_routes: vec!["/mail".to_string(), "/settings".to_string()],
                ..ProtocolShardOptions::default()
            }),
            ..BuildOptions::default()
        })
        .expect("build with protocol shards");

        let shards = result.protocol_shards.as_ref().expect("shards output");
        let names: Vec<&str> = shards.shards.iter().map(|s| s.name.as_str()).collect();
        // `common` owns `shared-badge` (used by mail + calendar, NOT settings);
        // `mail-app`'s lazy `<settings-page>` attaches to `settings` (not shell/overlays);
        // `quick-overlay` goes into `overlays`.
        assert!(names.contains(&"calendar"), "names={names:?}");
        assert!(names.contains(&"mail"), "names={names:?}");
        assert!(names.contains(&"settings"), "names={names:?}");
        assert!(names.contains(&"overlays"), "names={names:?}");

        // Shell decodes & validates strictly, preserving exact monolithic build_id.
        let decoded_shell = decode_protocol_shell(&shards.shell.bytes).expect("decode shell");
        let catalog = &decoded_shell.catalog;
        assert_eq!(catalog.build_id.as_ref(), result.protocol.build_id.as_str());

        // Every shard decodes & passes 128-bit digest + directory-edge validation, covering 100% of fragments.
        let mut seen_fragment_ids: HashSet<String> = HashSet::new();
        for (local_idx, &global_slot) in decoded_shell.shell_global_slots.iter().enumerate() {
            let id = &decoded_shell.directory[global_slot as usize].fragment_id;
            assert_eq!(
                catalog.body.slot_ops(local_idx).len(),
                result.protocol.fragments[id].fragments.len()
            );
            assert!(seen_fragment_ids.insert(id.clone()));
        }
        for (idx, artifact) in shards.shards.iter().enumerate() {
            let decoded_shard =
                decode_protocol_shard(&artifact.bytes, &decoded_shell, &decoded_shell.shards[idx])
                    .expect("decode shard");
            for (local_idx, &global_slot) in decoded_shard.global_slots.iter().enumerate() {
                let id = &decoded_shell.directory[global_slot as usize].fragment_id;
                assert_eq!(
                    decoded_shard.body.slot_ops(local_idx).len(),
                    result.protocol.fragments[id].fragments.len()
                );
                assert!(seen_fragment_ids.insert(id.clone()));
            }
        }
        // Reassembled fragment set MUST cover 100% of the finalized monolith!
        let expected_ids: HashSet<String> = result.protocol.fragments.keys().cloned().collect();
        assert_eq!(seen_fragment_ids, expected_ids);

        // Offline route recipes use the real Rust matcher: `/settings` does NOT pull `mail` or `calendar`.
        let settings_recipe = shards
            .offline_routes
            .iter()
            .find(|r| r.path == "/settings")
            .expect("settings recipe");
        let mail_id = shards
            .shards
            .iter()
            .find(|s| s.name == "mail")
            .expect("mail shard")
            .id;
        assert!(!settings_recipe.shard_ids.contains(&mail_id));

        // Shell-owned `app-skeleton` (pending component) is in shell (owner 0).
        let skel_info = decoded_shell
            .directory
            .iter()
            .find(|d| d.fragment_id == "app-skeleton")
            .expect("app-skeleton");
        assert_eq!(skel_info.owner_shard, 0);

        // Verify shell metadata breakdown report is populated.
        assert!(shards.report.monolithic_bytes > 0);
        assert!(shards.report.shell_bytes > 0);
        assert!(shards.report.total_shard_bytes > 0);
    }

    #[test]
    fn explicit_route_groups_shell_shared_and_build_to_disk_publish_shards_json() {
        let app = multi_route_app();
        let out = TempDir::new().expect("out dir");
        build_to_disk(
            BuildOptions {
                app_dir: app.path().to_path_buf(),
                css: CssStrategy::Link,
                dom: DomStrategy::Light,
                plugin: Some(Plugin::WebUI),
                protocol_shards: Some(ProtocolShardOptions {
                    route_groups: vec![
                        ProtocolShardGroup {
                            name: "comms".to_string(),
                            prefixes: vec!["/mail".to_string(), "/calendar".to_string()],
                            lazy_regions: Vec::new(),
                        },
                        ProtocolShardGroup {
                            name: "prefs".to_string(),
                            prefixes: vec!["/settings".to_string()],
                            lazy_regions: Vec::new(),
                        },
                    ],
                    shared_strategy: ProtocolShardSharedStrategy::Shell,
                    split_lazy_overlays: true,
                    offline_routes: vec!["/mail".to_string()],
                    out_dir: "custom-shards".to_string(),
                }),
                ..BuildOptions::default()
            },
            out.path(),
        )
        .expect("build_to_disk");

        assert!(out.path().join("protocol.bin").is_file());
        let manifest_text =
            fs::read_to_string(out.path().join("custom-shards").join("shards.json"))
                .expect("read shards.json");
        let manifest: serde_json::Value =
            serde_json::from_str(&manifest_text).expect("parse shards.json");
        assert_eq!(manifest["schema"], "webui.protocol-shards/v2");
        assert!(
            manifest["shell"]["contentHash"]
                .as_str()
                .is_some_and(|h| h.starts_with("mmh3-128:") && h.len() == 41),
            "expected mmh3-128 contentHash, got: {}",
            manifest["shell"]["contentHash"]
        );
        let shell_href = manifest["shell"]["href"].as_str().expect("shell href");
        assert!(out.path().join(shell_href).is_file());
        let shard_names: Vec<&str> = manifest["shards"]
            .as_array()
            .expect("shards array")
            .iter()
            .filter_map(|s| s["name"].as_str())
            .collect();
        assert!(shard_names.contains(&"comms"), "{shard_names:?}");
        assert!(shard_names.contains(&"prefs"), "{shard_names:?}");
        assert!(!shard_names.contains(&"common"));
    }

    #[test]
    fn rejects_reserved_group_names_and_conflicting_prefixes() {
        let app = multi_route_app();
        let reserved = build(BuildOptions {
            app_dir: app.path().to_path_buf(),
            plugin: Some(Plugin::WebUI),
            protocol_shards: Some(ProtocolShardOptions {
                route_groups: vec![ProtocolShardGroup {
                    name: "common".to_string(),
                    prefixes: vec!["/mail".to_string()],
                    lazy_regions: Vec::new(),
                }],
                ..ProtocolShardOptions::default()
            }),
            ..BuildOptions::default()
        });
        assert!(reserved.is_err());

        let conflict = build(BuildOptions {
            app_dir: app.path().to_path_buf(),
            plugin: Some(Plugin::WebUI),
            protocol_shards: Some(ProtocolShardOptions {
                route_groups: vec![
                    ProtocolShardGroup {
                        name: "a".to_string(),
                        prefixes: vec!["/mail".to_string()],
                        lazy_regions: Vec::new(),
                    },
                    ProtocolShardGroup {
                        name: "b".to_string(),
                        prefixes: vec!["/mail/".to_string()],
                        lazy_regions: Vec::new(),
                    },
                ],
                ..ProtocolShardOptions::default()
            }),
            ..BuildOptions::default()
        });
        assert!(conflict.is_err());
    }

    #[test]
    fn parameterized_subroutes_do_not_pollute_static_prefix_hints() {
        let dir = TempDir::new().expect("tempdir");
        let files = [
            (
                "index.html",
                concat!(
                    "<!DOCTYPE html><html><head><title>App</title></head><body>",
                    "<route path=\"/\" component=\"app-shell\">",
                    "<route path=\"\" component=\"inbox-page\" exact></route>",
                    "<route path=\"mail\" component=\"inbox-page\" exact></route>",
                    "<route path=\"mail/inbox\" component=\"inbox-page\" exact></route>",
                    "<route path=\"mail/:folderId/id/:threadId\" component=\"thread-page\" exact></route>",
                    "<route path=\"mail/compose/:draftId?\" component=\"compose-page\" exact></route>",
                    "<route path=\"calendar\" component=\"calendar-page\" exact></route>",
                    "</route></body></html>",
                ),
            ),
            (
                "app-shell.html",
                "<template><header>Nav</header><outlet></outlet></template>",
            ),
            ("inbox-page.html", "<template><p>Inbox</p></template>"),
            ("thread-page.html", "<template><p>Thread</p></template>"),
            ("compose-page.html", "<template><p>Compose</p></template>"),
            ("calendar-page.html", "<template><p>Cal</p></template>"),
        ];
        for (name, content) in files {
            fs::write(dir.path().join(name), content).expect("write fixture");
        }
        let built = build(BuildOptions {
            app_dir: dir.path().to_path_buf(),
            css: CssStrategy::Link,
            dom: DomStrategy::Light,
            plugin: Some(Plugin::WebUI),
            protocol_shards: Some(ProtocolShardOptions {
                route_groups: vec![
                    ProtocolShardGroup {
                        name: "mail".to_string(),
                        prefixes: vec!["/mail".to_string()],
                        lazy_regions: Vec::new(),
                    },
                    ProtocolShardGroup {
                        name: "calendar".to_string(),
                        prefixes: vec!["/calendar".to_string()],
                        lazy_regions: Vec::new(),
                    },
                ],
                ..ProtocolShardOptions::default()
            }),
            ..BuildOptions::default()
        })
        .expect("build");
        let shards_out = built.protocol_shards.as_ref().expect("shards");
        // `/mail` has a direct static route owned by the shell (`inbox-page`), so deeper
        // `mail/:folderId/id/:threadId` must NOT pollute `/mail` with the `mail` shard.
        assert!(
            !shards_out.route_hints.iter().any(|h| h.prefix == "/mail"),
            "static shell `/mail` must not be polluted by deeper parameterized sub-routes: {:?}",
            shards_out.route_hints
        );
        // Pure parameterized prefix `/mail/compose` (no direct static route) still emits a hint.
        assert!(
            shards_out
                .route_hints
                .iter()
                .any(|h| h.prefix == "/mail/compose" && !h.shard_ids.is_empty()),
            "expected `/mail/compose` hint, got: {:?}",
            shards_out.route_hints
        );
    }

    #[test]
    fn rejects_url_unsafe_out_dir_and_preserves_nested_outlet_params_and_residency() {
        let dir = TempDir::new().expect("tempdir");
        // `aaa-mail-page` sorts lexicographically BEFORE `index.html`, ensuring
        // global slot != shell-local slot (regression for collect_nested_route_params),
        // and `<outlet>` lives inside nested `<layout-frame>` (regression for planner).
        let files = [
            (
                "index.html",
                concat!(
                    "<!DOCTYPE html><html><head><title>App</title></head><body>",
                    "<route path=\"/\" component=\"app-shell\">",
                    "<route path=\"/mail/:folderId\" component=\"aaa-mail-page\"></route>",
                    "<route path=\"/settings\" component=\"settings-page\"></route>",
                    "</route></body></html>",
                ),
            ),
            (
                "app-shell.html",
                "<template><layout-frame></layout-frame></template>",
            ),
            (
                "layout-frame.html",
                "<template><main><outlet></outlet></main></template>",
            ),
            ("aaa-mail-page.html", "<template><p>Mail</p></template>"),
            ("settings-page.html", "<template><p>Settings</p></template>"),
        ];
        for (name, content) in files {
            fs::write(dir.path().join(name), content).expect("write fixture");
        }

        // URL-special characters in `out_dir` must be rejected at build time.
        for bad_dir in ["my#build", "my?build", "bad space", "a%20b"] {
            assert!(
                build(BuildOptions {
                    app_dir: dir.path().to_path_buf(),
                    plugin: Some(Plugin::WebUI),
                    protocol_shards: Some(ProtocolShardOptions {
                        out_dir: bad_dir.to_string(),
                        ..ProtocolShardOptions::default()
                    }),
                    ..BuildOptions::default()
                })
                .is_err(),
                "expected `{bad_dir}` to be rejected"
            );
        }

        let built = build(BuildOptions {
            app_dir: dir.path().to_path_buf(),
            css: CssStrategy::Link,
            dom: DomStrategy::Light,
            plugin: Some(Plugin::WebUI),
            protocol_shards: Some(ProtocolShardOptions::default()),
            ..BuildOptions::default()
        })
        .expect("build nested outlet app");
        let shards_out = built.protocol_shards.as_ref().expect("shards");
        let sharded =
            webui_handler::Protocol::from_shell_bytes(&shards_out.shell.bytes).expect("shell");

        // Issue #11: Nested `<layout-frame><outlet></outlet></layout-frame>` must still
        // report `mail` as missing for `/mail/inbox` in both Buffered and Streaming modes.
        let missing_buf = sharded
            .missing_shards_for_route("index.html", "/mail/inbox", ShardPlanMode::Buffered)
            .expect("plan buffered");
        assert!(
            missing_buf.iter().any(|s| s.name == "mail"),
            "expected nested outlet to require `mail` shard, got: {missing_buf:?}"
        );
        let missing_stream = sharded
            .missing_shards_for_route("index.html", "/mail/inbox", ShardPlanMode::Streaming)
            .expect("plan streaming");
        assert!(
            missing_stream.iter().any(|s| s.name == "mail"),
            "expected nested outlet streaming plan to require `mail` shard, got: {missing_stream:?}"
        );

        // Issue #12: `collect_nested_route_params` must extract `:folderId` even when
        // `aaa-mail-page` sorts before `index.html` (global slot != shell-local slot).
        let params = webui_handler::route_handler::collect_nested_route_params(
            &sharded,
            "index.html",
            "/mail/inbox",
        );
        assert_eq!(params.get("folderId").map(String::as_str), Some("inbox"));

        // Issue #10: Failed admission of another shard must NOT evict a working resident shard.
        let mail_art = shards_out
            .shards
            .iter()
            .find(|s| s.name == "mail")
            .expect("mail shard");
        let settings_art = shards_out
            .shards
            .iter()
            .find(|s| s.name == "settings")
            .expect("settings shard");
        sharded.set_max_loaded_shards(Some(1));
        sharded
            .load_shard(mail_art.id, &mail_art.bytes)
            .expect("load mail");
        assert_eq!(sharded.loaded_shards(), vec![mail_art.id]);

        let mut bad_settings = settings_art.bytes.clone();
        bad_settings[0] ^= 0xff;
        assert!(sharded.load_shard(settings_art.id, &bad_settings).is_err());
        assert_eq!(
            sharded.loaded_shards(),
            vec![mail_art.id],
            "failed shard admission must not evict resident mail shard"
        );
    }

    #[test]
    fn sharded_route_params_match_monolith_for_separated_siblings_and_lazy_if_routes() {
        let dir = TempDir::new().expect("tempdir");
        let files = [
            (
                "index.html",
                concat!(
                    "<!DOCTYPE html><html><head><title>Parity</title></head><body>",
                    "<route path=\"/users/:id\" component=\"user-detail\"></route>",
                    "<div class=\"sep\"></div>",
                    "<route path=\"/users/settings\" component=\"user-settings\"></route>",
                    "<if condition=\"showExtra\" lazy>",
                    "<route path=\"/extra/:slug\" component=\"extra-page\"></route>",
                    "</if></body></html>",
                ),
            ),
            ("user-detail.html", "<template><p>User</p></template>"),
            ("user-settings.html", "<template><p>Settings</p></template>"),
            ("extra-page.html", "<template><p>Extra</p></template>"),
        ];
        for (name, content) in files {
            fs::write(dir.path().join(name), content).expect("write fixture");
        }

        let built = build(BuildOptions {
            app_dir: dir.path().to_path_buf(),
            css: CssStrategy::Link,
            dom: DomStrategy::Light,
            plugin: Some(Plugin::WebUI),
            protocol_shards: Some(ProtocolShardOptions::default()),
            ..BuildOptions::default()
        })
        .expect("build parity fixture");
        let shards_out = built.protocol_shards.as_ref().expect("shards");
        let monolith = webui_handler::Protocol::from_bytes(&built.protocol_bytes).expect("mono");
        let sharded =
            webui_handler::Protocol::from_shell_bytes(&shards_out.shell.bytes).expect("shell");

        for path in ["/users/settings", "/users/42", "/extra/hello"] {
            let mono_params = webui_handler::route_handler::collect_nested_route_params(
                &monolith,
                "index.html",
                path,
            );
            let shard_params = webui_handler::route_handler::collect_nested_route_params(
                &sharded,
                "index.html",
                path,
            );
            assert_eq!(shard_params, mono_params, "param parity mismatch on {path}");
        }
        let settings_params = webui_handler::route_handler::collect_nested_route_params(
            &sharded,
            "index.html",
            "/users/settings",
        );
        assert!(
            !settings_params.contains_key("id"),
            "literal /users/settings must beat separated /users/:id: {settings_params:?}"
        );
        let extra_params = webui_handler::route_handler::collect_nested_route_params(
            &sharded,
            "index.html",
            "/extra/hello",
        );
        assert_eq!(extra_params.get("slug").map(String::as_str), Some("hello"));
    }
}
