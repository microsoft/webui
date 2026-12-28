// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Allocation-conscious sharded [`Protocol`] store, atomic route reservations,
//! cached immutable [`PreparedShardView`]s, and bounded LRU eviction.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::Value;
use webui_protocol::shards::{
    decode_protocol_shard, decode_protocol_shell, SHARD_FLAG_HAS_DIRECT_ROUTE, SHARD_FLAG_HAS_LAZY,
    SHARD_FLAG_HAS_OUTLET, SHARD_FLAG_REACHES_ROUTE, SHARD_FLAG_ROOT_VIRTUAL_REPEAT,
};
use webui_protocol::{
    FragmentList, ProtocolShardDescriptor, ProtocolShell, ShardBoundaryClass, ShardBoundaryInfo,
    ShardRouteRecord, WebUIProtocol,
};
use webui_state::StateSource;

use crate::lazy::LazyIndex;
use crate::route_handler::{BoundaryDeclaration, BoundaryDeclarationIndex, BoundaryHydrationClass};
use crate::route_matcher::CompiledRouteIndex;
use crate::shards::planner::{plan_route_shards, RouteShardPlan, ShardDirectory, ShardPlanMode};
use crate::shards::{MissingShardError, ShardRef};
use crate::streaming::{SessionOptions, StreamingSession};
use crate::{HandlerError, Protocol, RenderOptions, ResponseWriter, Result, WebUIHandler};

/// Maximum cached prepared views per sharded [`Protocol`] (bounded FIFO/LRU).
const MAX_CACHED_VIEWS: usize = 16;

/// Immutable decoded bodies for one loaded shard (including shell shard 0).
pub(crate) struct LoadedShard {
    pub(crate) global_slots: Box<[u32]>,
    pub(crate) bodies: Box<[FragmentList]>,
}

/// Immutable, reusable working-set view holding only the shell + required
/// resident shards for a route family (e.g. `[common, mail]`).
pub(crate) struct PreparedShardView {
    pub(crate) working_protocol: Arc<Protocol>,
}

struct ShardRegistry {
    loaded: Box<[Option<Arc<LoadedShard>>]>,
    reservations: Box<[u32]>,
    /// Most-recently-used at the back; updated only at route acquisition / load.
    lru: Vec<u32>,
    max_loaded: Option<usize>,
    /// Cached immutable working-set views keyed by sorted resident shard IDs.
    views: Vec<(Box<[u32]>, Arc<PreparedShardView>)>,
}

impl ShardRegistry {
    fn new(shard_count: usize) -> Self {
        Self {
            loaded: vec![None; shard_count + 1].into_boxed_slice(),
            reservations: vec![0; shard_count + 1].into_boxed_slice(),
            lru: Vec::new(),
            max_loaded: None,
            views: Vec::new(),
        }
    }

    fn touch_lru(&mut self, shard_id: u32) {
        if shard_id == 0 {
            return;
        }
        if let Some(pos) = self.lru.iter().position(|&id| id == shard_id) {
            self.lru.remove(pos);
        }
        self.lru.push(shard_id);
    }

    fn remove_from_lru(&mut self, shard_id: u32) {
        if let Some(pos) = self.lru.iter().position(|&id| id == shard_id) {
            self.lru.remove(pos);
        }
    }

    fn invalidate_views_containing(&mut self, shard_id: u32) {
        self.views.retain(|(ids, _)| !ids.contains(&shard_id));
    }

    fn evict_one_unreserved(&mut self, protected: &[u32]) -> bool {
        let victim_pos = self.lru.iter().position(|&id| {
            let idx = id as usize;
            !protected.contains(&id)
                && self.reservations.get(idx).copied().unwrap_or(0) == 0
                && self.loaded.get(idx).is_some_and(Option::is_some)
        });
        let Some(pos) = victim_pos else {
            return false;
        };
        let victim_id = self.lru.remove(pos);
        if let Some(slot) = self.loaded.get_mut(victim_id as usize) {
            *slot = None;
        }
        self.invalidate_views_containing(victim_id);
        true
    }

    fn evict_to_budget(&mut self, incoming_id: u32, protected: &[u32]) {
        let Some(cap) = self.max_loaded else {
            return;
        };
        if cap == 0 {
            return;
        }
        let currently_loaded = self.loaded.iter().skip(1).filter(|s| s.is_some()).count();
        let already_present = self
            .loaded
            .get(incoming_id as usize)
            .is_some_and(Option::is_some);
        let needed = if already_present {
            currently_loaded
        } else {
            currently_loaded.saturating_add(1)
        };
        let mut excess = needed.saturating_sub(cap);
        while excess > 0 {
            if !self.evict_one_unreserved(protected) {
                break;
            }
            excess -= 1;
        }
    }

    fn lookup_view(&self, shard_ids: &[u32]) -> Option<Arc<PreparedShardView>> {
        self.views
            .iter()
            .find(|(ids, _)| ids.as_ref() == shard_ids)
            .map(|(_, view)| Arc::clone(view))
    }

    fn insert_view(&mut self, shard_ids: Box<[u32]>, view: Arc<PreparedShardView>) {
        if self
            .views
            .iter()
            .any(|(ids, _)| ids.as_ref() == shard_ids.as_ref())
        {
            return;
        }
        if self.views.len() >= MAX_CACHED_VIEWS {
            self.views.remove(0);
        }
        self.views.push((shard_ids, view));
    }
}

/// Core runtime store owned by a sharded [`Protocol`].
pub(crate) struct ShardedStore {
    pub(crate) directory: Arc<ShardDirectory>,
    pub(crate) catalog: WebUIProtocol,
    pub(crate) routes: Box<[ShardRouteRecord]>,
    pub(crate) boundaries: Box<[ShardBoundaryInfo]>,
    pub(crate) has_virtual_repeats: bool,
    pub(crate) misplaced_streaming_root_openings: bool,
    pub(crate) shell: Arc<LoadedShard>,
    registry: Mutex<ShardRegistry>,
}

impl ShardedStore {
    pub(crate) fn from_shell(
        shell: ProtocolShell,
    ) -> std::result::Result<Arc<Self>, webui_protocol::ProtocolError> {
        let directory = Arc::new(ShardDirectory::from_shell(&shell));
        let catalog = shell.catalog.ok_or_else(|| {
            webui_protocol::ProtocolError::Validation("ProtocolShell missing catalog".to_string())
        })?;
        let mut global_slots = Vec::with_capacity(shell.shell_bodies.len());
        let mut bodies = Vec::with_capacity(shell.shell_bodies.len());
        for entry in shell.shell_bodies {
            let body = entry.body.ok_or_else(|| {
                webui_protocol::ProtocolError::Validation(
                    "ProtocolShell shell_body missing FragmentList".to_string(),
                )
            })?;
            global_slots.push(entry.global_slot);
            bodies.push(body);
        }
        let shard_count = directory.descriptors.len();
        Ok(Arc::new(Self {
            directory,
            catalog,
            routes: shell.routes.into_boxed_slice(),
            boundaries: shell.boundaries.into_boxed_slice(),
            has_virtual_repeats: shell.has_virtual_repeats,
            misplaced_streaming_root_openings: shell.misplaced_streaming_root_openings,
            shell: Arc::new(LoadedShard {
                global_slots: global_slots.into_boxed_slice(),
                bodies: bodies.into_boxed_slice(),
            }),
            registry: Mutex::new(ShardRegistry::new(shard_count)),
        }))
    }

    pub(crate) fn descriptor(&self, shard_id: u32) -> Option<&ProtocolShardDescriptor> {
        shard_id
            .checked_sub(1)
            .and_then(|idx| self.directory.descriptors.get(idx as usize))
    }

    pub(crate) fn descriptors(&self) -> Vec<ShardRef<'_>> {
        self.directory
            .descriptors
            .iter()
            .map(descriptor_to_ref)
            .collect()
    }

    pub(crate) fn plan_for_route(
        &self,
        entry_id: &str,
        request_path: &str,
        mode: ShardPlanMode,
    ) -> Result<RouteShardPlan> {
        let entry_slot = self
            .directory
            .slot(entry_id)
            .ok_or_else(|| HandlerError::MissingFragment(entry_id.to_string()))?;
        Ok(plan_route_shards(
            &self.directory,
            entry_slot,
            request_path,
            mode,
        ))
    }

    pub(crate) fn missing_shards_for_route(
        &self,
        entry_id: &str,
        request_path: &str,
        mode: ShardPlanMode,
    ) -> Result<Vec<ShardRef<'_>>> {
        let plan = self.plan_for_route(entry_id, request_path, mode)?;
        let reg = lock_registry(&self.registry)?;
        let mut missing = Vec::new();
        for &id in &plan.required_shards {
            let is_loaded = reg.loaded.get(id as usize).is_some_and(Option::is_some);
            if !is_loaded {
                if let Some(desc) = self.descriptor(id) {
                    missing.push(descriptor_to_ref(desc));
                }
            }
        }
        Ok(missing)
    }

    pub(crate) fn load_shard(&self, shard_id: u32, bytes: &[u8]) -> Result<()> {
        let desc = self.descriptor(shard_id).ok_or_else(|| {
            HandlerError::Protocol(webui_protocol::ProtocolError::Validation(format!(
                "unknown shard_id {shard_id}"
            )))
        })?;
        // Fast idempotency check before decoding/hashing when already resident.
        {
            let mut reg = lock_registry(&self.registry)?;
            if reg
                .loaded
                .get(shard_id as usize)
                .is_some_and(Option::is_some)
            {
                reg.touch_lru(shard_id);
                return Ok(());
            }
        }

        // Verify exact byte length + SHA-256 + directory edges outside the lock.
        let shard = decode_protocol_shard(
            bytes,
            &self.catalog.build_id,
            desc,
            &self.directory_as_infos(),
            &self.routes,
        )?;
        let mut global_slots = Vec::with_capacity(shard.bodies.len());
        let mut bodies = Vec::with_capacity(shard.bodies.len());
        for entry in shard.bodies {
            let Some(body) = entry.body else {
                return Err(HandlerError::Protocol(
                    webui_protocol::ProtocolError::Validation(
                        "ProtocolShard body missing FragmentList".to_string(),
                    ),
                ));
            };
            global_slots.push(entry.global_slot);
            bodies.push(body);
        }
        let loaded = Arc::new(LoadedShard {
            global_slots: global_slots.into_boxed_slice(),
            bodies: bodies.into_boxed_slice(),
        });

        let mut reg = lock_registry(&self.registry)?;
        // Evict obsolete unreserved shards BEFORE inserting to keep memory bounded.
        reg.evict_to_budget(shard_id, &desc.depends_on);
        if let Some(slot) = reg.loaded.get_mut(shard_id as usize) {
            *slot = Some(loaded);
        }
        reg.touch_lru(shard_id);
        Ok(())
    }

    pub(crate) fn evict_shard(&self, shard_id: u32) -> bool {
        if shard_id == 0 {
            return false;
        }
        let Ok(mut reg) = lock_registry(&self.registry) else {
            return false;
        };
        let was_loaded = reg
            .loaded
            .get_mut(shard_id as usize)
            .and_then(Option::take)
            .is_some();
        if was_loaded {
            reg.remove_from_lru(shard_id);
            reg.invalidate_views_containing(shard_id);
        }
        was_loaded
    }

    pub(crate) fn loaded_shards(&self) -> Vec<u32> {
        let Ok(reg) = lock_registry(&self.registry) else {
            return Vec::new();
        };
        reg.loaded
            .iter()
            .enumerate()
            .skip(1)
            .filter_map(|(id, slot)| slot.as_ref().and_then(|_| u32::try_from(id).ok()))
            .collect()
    }

    pub(crate) fn set_max_loaded_shards(&self, cap: Option<usize>) {
        if let Ok(mut reg) = lock_registry(&self.registry) {
            reg.max_loaded = cap;
            if let Some(limit) = cap {
                let mut current = reg.loaded.iter().skip(1).filter(|s| s.is_some()).count();
                while current > limit {
                    if !reg.evict_one_unreserved(&[]) {
                        break;
                    }
                    current -= 1;
                }
            }
        }
    }

    /// Acquire (or build and cache) an immutable working-set [`PreparedShardView`]
    /// for `(entry_id, request_path, mode)`. Fails explicitly with
    /// [`HandlerError::MissingShard`] if any required shard is not loaded.
    pub(crate) fn resolve_view_for_route(
        &self,
        entry_id: &str,
        request_path: &str,
        mode: ShardPlanMode,
    ) -> Result<Arc<PreparedShardView>> {
        let plan = self.plan_for_route(entry_id, request_path, mode)?;
        self.acquire_view_for_required(&plan.required_shards, entry_id)
    }

    fn acquire_view_for_required(
        &self,
        required: &[u32],
        trigger_fragment: &str,
    ) -> Result<Arc<PreparedShardView>> {
        let loaded_arcs = {
            let mut reg = lock_registry(&self.registry)?;
            for &id in required {
                reg.touch_lru(id);
            }
            if let Some(cached) = reg.lookup_view(required) {
                return Ok(cached);
            }
            let mut arcs = Vec::with_capacity(required.len());
            for &id in required {
                let Some(arc) = reg.loaded.get(id as usize).and_then(Option::as_ref) else {
                    return Err(self.missing_shard_error(id, trigger_fragment));
                };
                arcs.push(Arc::clone(arc));
            }
            arcs
        };

        let working = build_working_set_protocol(self, &loaded_arcs);
        let view = Arc::new(PreparedShardView {
            working_protocol: Arc::new(working),
        });

        let mut reg = lock_registry(&self.registry)?;
        // Only cache the view if all member shards are still resident.
        let all_still_resident = required
            .iter()
            .all(|&id| reg.loaded.get(id as usize).is_some_and(Option::is_some));
        if all_still_resident {
            reg.insert_view(required.to_vec().into_boxed_slice(), Arc::clone(&view));
        }
        Ok(view)
    }

    pub(crate) fn prepare_route(
        self: &Arc<Self>,
        entry_id: &str,
        request_path: &str,
        mode: ShardPlanMode,
    ) -> Result<PreparedShardRoute> {
        let plan = self.plan_for_route(entry_id, request_path, mode)?;
        let (missing, cached_view) = {
            let mut reg = lock_registry(&self.registry)?;
            let mut missing = Vec::new();
            for &id in &plan.required_shards {
                if let Some(res) = reg.reservations.get_mut(id as usize) {
                    *res = res.saturating_add(1);
                }
                reg.touch_lru(id);
                if reg.loaded.get(id as usize).is_none_or(Option::is_none) {
                    missing.push(id);
                }
            }
            let cached = if missing.is_empty() {
                reg.lookup_view(&plan.required_shards)
            } else {
                None
            };
            (missing, cached)
        };

        let view = if let Some(v) = cached_view {
            Some(v)
        } else if missing.is_empty() {
            Some(self.acquire_view_for_required(&plan.required_shards, entry_id)?)
        } else {
            None
        };

        Ok(PreparedShardRoute {
            store: Arc::clone(self),
            entry_id: entry_id.to_string(),
            request_path: request_path.to_string(),
            mode,
            required_shards: plan.required_shards,
            missing_shards: missing,
            view,
        })
    }

    fn release_reservations(&self, shard_ids: &[u32]) {
        if let Ok(mut reg) = lock_registry(&self.registry) {
            for &id in shard_ids {
                if let Some(res) = reg.reservations.get_mut(id as usize) {
                    *res = res.saturating_sub(1);
                }
            }
        }
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn missing_shard_error(&self, shard_id: u32, fragment_id: &str) -> HandlerError {
        let (shard_name, href) = self.descriptor(shard_id).map_or_else(
            || (format!("shard-{shard_id}"), String::new()),
            |d| (d.name.clone(), d.href.clone()),
        );
        HandlerError::MissingShard(Box::new(MissingShardError {
            shard_id,
            shard_name,
            href,
            fragment_id: fragment_id.to_string(),
        }))
    }

    fn directory_as_infos(&self) -> Vec<webui_protocol::ShardFragmentInfo> {
        let dir = &self.directory;
        (0..dir.locations.len())
            .map(|slot| {
                let rec = dir.records[slot];
                let start = rec.edge_start as usize;
                let end = start + rec.edge_len as usize;
                webui_protocol::ShardFragmentInfo {
                    fragment_id: dir.fragment_ids[slot].to_string(),
                    owner_shard: dir.locations[slot].owner,
                    local_slot: dir.locations[slot].local_slot,
                    edge_words: dir.edge_words[start..end].to_vec(),
                    flags: rec.flags,
                    fragment_count: rec.fragment_count,
                }
            })
            .collect()
    }
}

/// Prepared, reservation-holding route handle returned by
/// [`Protocol::prepare_shard_route`].
///
/// Releases its shard reservations automatically on [`Drop`].
pub struct PreparedShardRoute {
    store: Arc<ShardedStore>,
    entry_id: String,
    request_path: String,
    mode: ShardPlanMode,
    required_shards: Box<[u32]>,
    missing_shards: Vec<u32>,
    view: Option<Arc<PreparedShardView>>,
}

impl PreparedShardRoute {
    /// All non-shell shard IDs required for this route (topological order).
    #[must_use]
    pub fn required_shard_ids(&self) -> &[u32] {
        &self.required_shards
    }

    /// Non-shell shard IDs not yet resident when this route was prepared/refreshed.
    #[must_use]
    pub fn missing_shard_ids(&self) -> &[u32] {
        &self.missing_shards
    }

    /// Whether every required shard is resident and the prepared view is ready.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.missing_shards.is_empty() && self.view.is_some()
    }

    /// Planning mode used when preparing this route.
    #[must_use]
    pub fn mode(&self) -> ShardPlanMode {
        self.mode
    }

    /// Re-check residency after the host calls [`Protocol::load_shard`] for any
    /// missing shard IDs, without rematching the route path.
    pub fn refresh(&mut self) -> Result<bool> {
        let missing = {
            let reg = lock_registry(&self.store.registry)?;
            let mut list = Vec::new();
            for &id in &self.required_shards {
                if reg.loaded.get(id as usize).is_none_or(Option::is_none) {
                    list.push(id);
                }
            }
            list
        };
        self.missing_shards = missing;
        if self.missing_shards.is_empty() {
            self.view = Some(
                self.store
                    .acquire_view_for_required(&self.required_shards, &self.entry_id)?,
            );
            Ok(true)
        } else {
            self.view = None;
            Ok(false)
        }
    }

    fn require_view(&self) -> Result<&Arc<PreparedShardView>> {
        if let Some(first_missing) = self.missing_shards.first().copied() {
            return Err(self
                .store
                .missing_shard_error(first_missing, &self.entry_id));
        }
        self.view.as_ref().ok_or_else(|| {
            HandlerError::Invariant(
                "PreparedShardRoute view unavailable; call refresh() after load_shard()"
                    .to_string(),
            )
        })
    }

    /// Render a full document or fragment using the pinned resident view.
    pub fn render_with<S: StateSource + ?Sized>(
        &self,
        handler: &WebUIHandler,
        state: &S,
        options: &RenderOptions<'_>,
        writer: &mut dyn ResponseWriter,
    ) -> Result<()> {
        let view = self.require_view()?;
        handler.render(&view.working_protocol, state, options, writer)
    }

    /// Produce a partial-navigation JSON response from serialized JSON state.
    pub fn render_partial_json(&self, state_json: &str, style_inventory: &str) -> Result<String> {
        let view = self.require_view()?;
        view.working_protocol.render_partial_json(
            state_json,
            &self.entry_id,
            &self.request_path,
            style_inventory,
        )
    }

    /// Produce a partial-navigation JSON response from a parsed JSON [`Value`].
    pub fn render_partial(&self, state: Value, style_inventory: &str) -> Result<String> {
        let view = self.require_view()?;
        view.working_protocol.render_partial(
            state,
            &self.entry_id,
            &self.request_path,
            style_inventory,
        )
    }

    /// Open a progressive [`StreamingSession`] pinned to this route's immutable
    /// working-set view (requires [`ShardPlanMode::Streaming`]).
    pub fn stream_response(
        &self,
        handler: Arc<WebUIHandler>,
        options: SessionOptions,
    ) -> Result<StreamingSession> {
        if self.mode != ShardPlanMode::Streaming {
            return Err(HandlerError::Invariant(
                "stream_response() requires a route prepared with ShardPlanMode::Streaming"
                    .to_string(),
            ));
        }
        let view = self.require_view()?;
        StreamingSession::new(handler, Arc::clone(&view.working_protocol), options)
    }
}

impl Drop for PreparedShardRoute {
    fn drop(&mut self) {
        self.store.release_reservations(&self.required_shards);
    }
}

fn descriptor_to_ref(desc: &ProtocolShardDescriptor) -> ShardRef<'_> {
    ShardRef {
        id: desc.shard_id,
        name: &desc.name,
        href: &desc.href,
        content_hash: &desc.content_hash,
        byte_length: desc.byte_length,
        depends_on: &desc.depends_on,
        record_count: desc.record_count,
    }
}

fn lock_registry(mutex: &Mutex<ShardRegistry>) -> Result<std::sync::MutexGuard<'_, ShardRegistry>> {
    mutex
        .lock()
        .map_err(|_| HandlerError::Invariant("shard registry lock poisoned".to_string()))
}

/// Build an immutable working-set [`Protocol`] containing ONLY `shell` +
/// `loaded_shards` fragment bodies while preserving 100% of global monolithic
/// index positions (`component_index`, `style_resource_index`, `fragment_slots`,
/// `route_index`, `boundary_declarations`, `route_reachability_bits`, `LazyIndex`).
fn build_working_set_protocol(
    store: &ShardedStore,
    loaded_shards: &[Arc<LoadedShard>],
) -> Protocol {
    let dir = &store.directory;
    let total_resident: usize =
        store.shell.bodies.len() + loaded_shards.iter().map(|s| s.bodies.len()).sum::<usize>();

    let mut working_doc = store.catalog.clone();
    working_doc.fragments = HashMap::with_capacity(total_resident);
    for shard in std::iter::once(&store.shell).chain(loaded_shards.iter()) {
        for (&global_slot, body) in shard.global_slots.iter().zip(shard.bodies.iter()) {
            if let Some(id) = dir.fragment_ids.get(global_slot as usize) {
                working_doc.fragments.insert(id.to_string(), body.clone());
            }
        }
    }

    let route_index = CompiledRouteIndex::from_route_records(&store.routes);
    let global_ids: Vec<Arc<str>> = dir.fragment_ids.to_vec();
    let global_slots = dir.fragment_slots.clone();

    let lazy_index = build_sharded_lazy_index(&working_doc, dir);
    let boundary_index = build_sharded_boundary_index(&store.boundaries, &dir.fragment_ids);
    let route_reach_bits = build_sharded_route_reachability_bits(dir);
    let (route_presence, root_virtual_presence) =
        build_sharded_presence_bitsets(dir, store.has_virtual_repeats);

    Protocol::from_sharded_working_set(
        working_doc,
        ShardedWorkingSetParts {
            global_ids,
            global_slots,
            route_index,
            lazy_index,
            boundary_index,
            route_reach_bits,
            route_presence,
            root_virtual_presence,
            has_virtual_repeats: store.has_virtual_repeats,
            misplaced_streaming_root_openings: store.misplaced_streaming_root_openings,
            directory: Arc::clone(&store.directory),
        },
    )
}

pub(crate) struct ShardedWorkingSetParts {
    pub(crate) global_ids: Vec<Arc<str>>,
    pub(crate) global_slots: HashMap<Arc<str>, u32>,
    pub(crate) route_index: CompiledRouteIndex,
    pub(crate) lazy_index: Option<LazyIndex>,
    pub(crate) boundary_index: BoundaryDeclarationIndex,
    pub(crate) route_reach_bits: Box<[u8]>,
    pub(crate) route_presence: Box<[u64]>,
    pub(crate) root_virtual_presence: Box<[u64]>,
    pub(crate) has_virtual_repeats: bool,
    pub(crate) misplaced_streaming_root_openings: bool,
    pub(crate) directory: Arc<ShardDirectory>,
}

fn build_sharded_lazy_index(
    working_doc: &WebUIProtocol,
    dir: &ShardDirectory,
) -> Option<LazyIndex> {
    let any_lazy = dir
        .records
        .iter()
        .any(|r| (r.flags & SHARD_FLAG_HAS_LAZY) != 0);
    if !any_lazy {
        return None;
    }
    let flags: Vec<u8> = dir
        .records
        .iter()
        .map(|r| {
            let mut f = 0u8;
            if r.flags & SHARD_FLAG_HAS_LAZY != 0 {
                f |= crate::lazy::HAS_LAZY;
            }
            if r.flags & SHARD_FLAG_HAS_OUTLET != 0 {
                f |= crate::lazy::HAS_OUTLET;
            }
            f
        })
        .collect();
    Some(LazyIndex::from_global_flags(
        working_doc,
        &dir.fragment_ids,
        &flags,
    ))
}

fn build_sharded_boundary_index(
    boundaries: &[ShardBoundaryInfo],
    fragment_ids: &[Arc<str>],
) -> BoundaryDeclarationIndex {
    if boundaries.is_empty() {
        return BoundaryDeclarationIndex::Dense(Box::new([]));
    }
    let max_id = boundaries
        .iter()
        .map(|b| b.declaration_id as usize)
        .max()
        .unwrap_or(0);
    let use_dense = max_id < boundaries.len().saturating_mul(2).max(16);
    if use_dense {
        let mut dense: Vec<Option<BoundaryDeclaration>> = (0..=max_id).map(|_| None).collect();
        for info in boundaries {
            dense[info.declaration_id as usize] = Some(boundary_info_to_decl(info, fragment_ids));
        }
        BoundaryDeclarationIndex::Dense(dense.into_boxed_slice())
    } else {
        let mut sparse = HashMap::with_capacity(boundaries.len());
        for info in boundaries {
            sparse.insert(
                info.declaration_id,
                boundary_info_to_decl(info, fragment_ids),
            );
        }
        BoundaryDeclarationIndex::Sparse(sparse)
    }
}

fn boundary_info_to_decl(
    info: &ShardBoundaryInfo,
    fragment_ids: &[Arc<str>],
) -> BoundaryDeclaration {
    let owner = fragment_ids
        .get(info.owner_slot as usize)
        .cloned()
        .unwrap_or_else(|| Arc::from(""));
    let hydration_class = match ShardBoundaryClass::try_from(info.hydration_class) {
        Ok(ShardBoundaryClass::StaticScriptless) => BoundaryHydrationClass::StaticScriptless,
        Ok(ShardBoundaryClass::StaticInteractive) => BoundaryHydrationClass::StaticInteractive,
        _ => BoundaryHydrationClass::Conditional,
    };
    BoundaryDeclaration {
        owner,
        name: Arc::from(info.name.as_str()),
        may_emit_link: info.may_emit_link,
        hydration_class,
    }
}

fn build_sharded_route_reachability_bits(dir: &ShardDirectory) -> Box<[u8]> {
    let count = dir.records.len();
    let mut bits = vec![0u8; count.div_ceil(8)];
    for (slot, rec) in dir.records.iter().enumerate() {
        if rec.flags & SHARD_FLAG_REACHES_ROUTE != 0 {
            bits[slot / 8] |= 1u8 << (slot % 8);
        }
    }
    bits.into_boxed_slice()
}

fn build_sharded_presence_bitsets(
    dir: &ShardDirectory,
    has_virtual_repeats: bool,
) -> (Box<[u64]>, Box<[u64]>) {
    let count = dir.records.len();
    let words = count.div_ceil(64);
    let mut route_presence = vec![0u64; words];
    let mut root_virtual_presence = if has_virtual_repeats {
        vec![0u64; words]
    } else {
        Vec::new()
    };
    for (slot, rec) in dir.records.iter().enumerate() {
        if rec.flags & SHARD_FLAG_HAS_DIRECT_ROUTE != 0 {
            route_presence[slot / 64] |= 1u64 << (slot % 64);
        }
        if has_virtual_repeats && rec.flags & SHARD_FLAG_ROOT_VIRTUAL_REPEAT != 0 {
            root_virtual_presence[slot / 64] |= 1u64 << (slot % 64);
        }
    }
    (
        route_presence.into_boxed_slice(),
        root_virtual_presence.into_boxed_slice(),
    )
}

/// Construct a shell-backed [`Protocol`] from a decoded [`ProtocolShell`].
pub(crate) fn protocol_from_shell_bytes(
    bytes: &[u8],
) -> std::result::Result<Protocol, webui_protocol::ProtocolError> {
    let shell = decode_protocol_shell(bytes)?;
    protocol_from_decoded_shell(shell)
}

/// Construct a shell-backed [`Protocol`] from an already decoded [`ProtocolShell`]
/// (allows WASM bindings to `drop(bytes)` before building indexes).
pub(crate) fn protocol_from_decoded_shell(
    shell: ProtocolShell,
) -> std::result::Result<Protocol, webui_protocol::ProtocolError> {
    let store = ShardedStore::from_shell(shell)?;
    let mut base = build_working_set_protocol(&store, &[]);
    base.attach_sharded_store(store);
    Ok(base)
}

/// Helper to create a pre-initialized [`OnceLock`].
pub(crate) fn initialized_once_lock<T>(value: T) -> OnceLock<T> {
    let lock = OnceLock::new();
    let _ = lock.set(value);
    lock
}
