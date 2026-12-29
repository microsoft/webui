// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Zero-clone sharded [`Protocol`] store, per-shard compiled execution slices,
//! lightweight 32-byte [`ResidentSnapshot`] pinning, and bounded LRU eviction.

use std::sync::{Arc, Mutex, OnceLock};

#[cfg(feature = "serde-json")]
use serde_json::Value;
use webui_protocol::shards::{
    decode_protocol_shard_with_view, decode_protocol_shell, BorrowedShardFragmentInfo,
    ShardDirectoryView, SHARD_FLAG_HAS_DIRECT_ROUTE, SHARD_FLAG_HAS_LAZY, SHARD_FLAG_HAS_OUTLET,
    SHARD_FLAG_REACHES_ROUTE, SHARD_FLAG_ROOT_VIRTUAL_REPEAT,
};
use webui_protocol::{
    FragmentList, ProtocolShardDescriptor, ProtocolShell, ShardBoundaryClass, ShardBoundaryInfo,
    ShardRouteRecord,
};
use webui_state::StateSource;

use crate::lazy::LazyIndex;
use crate::route_handler::{BoundaryDeclaration, BoundaryDeclarationIndex, BoundaryHydrationClass};
use crate::route_matcher::CompiledRouteIndex;
use crate::shards::planner::{plan_route_shards, RouteShardPlan, ShardDirectory, ShardPlanMode};
use crate::shards::{MissingShardError, ShardRef};
use crate::streaming::{SessionOptions, StreamingSession};
use crate::{
    compile_fragment_slot, HandlerError, PreparedFragmentSlot, Protocol, RenderOptions,
    ResponseWriter, Result, WebUIHandler,
};

/// Immutable decoded bodies and lazy per-slot render plans for ONE shard
/// (including shell shard 0). Owned once behind `Arc<LoadedShard>` and never
/// cloned; unvisited fragments pay zero metadata RAM and eviction frees every
/// compiled slot back to the allocator.
pub(crate) struct LoadedShard {
    pub(crate) bodies: Box<[FragmentList]>,
    pub(crate) prepared: Box<[OnceLock<Box<PreparedFragmentSlot>>]>,
}

impl LoadedShard {
    pub(crate) fn new(bodies: Vec<FragmentList>) -> Self {
        let prepared = (0..bodies.len()).map(|_| OnceLock::new()).collect();
        Self {
            bodies: bodies.into_boxed_slice(),
            prepared,
        }
    }
}

/// Tiny (~32 bytes on `wasm32`) immutable per-request snapshot of currently
/// resident `Arc<LoadedShard>` handles (index `0` = shell, `1..=N` = loaded shards).
///
/// Captures ALL currently resident shards so dynamically loaded retry shards
/// (e.g. `overlays` loaded on `WEBUI_MISSING_SHARD`) are visible immediately,
/// while pinning every active `Arc<LoadedShard>` against concurrent `evict_shard`.
pub(crate) struct ResidentSnapshot {
    pub(crate) directory: Arc<ShardDirectory>,
    pub(crate) loaded: Box<[Option<Arc<LoadedShard>>]>,
}

impl ResidentSnapshot {
    /// O(1) zero-hash direct fragment + lazy per-slot metadata lookup by dense global slot.
    #[inline]
    pub(crate) fn resolve_entry<'a>(
        &'a self,
        global_slot: usize,
        id: &str,
        protocol: &Protocol,
    ) -> Option<(&'a FragmentList, &'a PreparedFragmentSlot)> {
        let loc = *self.directory.locations.get(global_slot)?;
        let shard = self.loaded.get(loc.owner as usize)?.as_ref()?;
        let local = loc.local_slot as usize;
        let body = shard.bodies.get(local)?;
        let cell = shard.prepared.get(local)?;
        let prepared = if let Some(prepared) = cell.get() {
            prepared.as_ref()
        } else {
            let has_root_virtual_for = self
                .directory
                .records
                .get(global_slot)
                .is_some_and(|r| (r.flags & SHARD_FLAG_ROOT_VIRTUAL_REPEAT) != 0);
            Self::init_slot_cold(cell, id, body, protocol, has_root_virtual_for)
        };
        Some((body, prepared))
    }

    #[cold]
    #[inline(never)]
    fn init_slot_cold<'a>(
        cell: &'a OnceLock<Box<PreparedFragmentSlot>>,
        id: &str,
        body: &FragmentList,
        protocol: &Protocol,
        has_root_virtual_for: bool,
    ) -> &'a PreparedFragmentSlot {
        cell.get_or_init(|| {
            let mut slot = compile_fragment_slot(id, body, protocol);
            slot.has_root_virtual_for = has_root_virtual_for;
            Box::new(slot)
        })
        .as_ref()
    }

    /// O(1) direct fragment body lookup by dense global slot.
    #[inline]
    pub(crate) fn fragment_by_slot(&self, global_slot: usize) -> Option<&FragmentList> {
        let loc = *self.directory.locations.get(global_slot)?;
        let shard = self.loaded.get(loc.owner as usize)?.as_ref()?;
        shard.bodies.get(loc.local_slot as usize)
    }

    /// Look up a fragment body by ID, distinguishing unknown IDs (`Ok(None)`),
    /// declared-but-unloaded shards (`Err(MissingShard)`), and resident bodies (`Ok(Some)`).
    #[inline]
    pub(crate) fn fragment_by_id(&self, id: &str) -> Result<Option<&FragmentList>> {
        let Some(slot) = self.directory.slot(id) else {
            return Ok(None);
        };
        let loc = self.directory.locations[slot as usize];
        let Some(shard) = self.loaded.get(loc.owner as usize).and_then(Option::as_ref) else {
            return Err(self.missing_shard_error(loc.owner, id));
        };
        Ok(shard.bodies.get(loc.local_slot as usize))
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn missing_shard_error(&self, shard_id: u32, fragment_id: &str) -> HandlerError {
        let (shard_name, href) = shard_id
            .checked_sub(1)
            .and_then(|idx| self.directory.descriptors.get(idx as usize))
            .map_or_else(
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
}

struct ShardRegistry {
    loaded: Box<[Option<Arc<LoadedShard>>]>,
    reservations: Box<[u32]>,
    /// Most-recently-used at the back; updated only at route acquisition / load.
    lru: Vec<u32>,
    max_loaded: Option<usize>,
}

impl ShardRegistry {
    fn new(shard_count: usize) -> Self {
        Self {
            loaded: vec![None; shard_count + 1].into_boxed_slice(),
            reservations: vec![0; shard_count + 1].into_boxed_slice(),
            lru: Vec::new(),
            max_loaded: None,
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

    fn snapshot(
        &self,
        directory: &Arc<ShardDirectory>,
        shell: &Arc<LoadedShard>,
    ) -> ResidentSnapshot {
        let mut loaded = Vec::with_capacity(self.loaded.len());
        loaded.push(Some(Arc::clone(shell)));
        for slot in self.loaded.iter().skip(1) {
            loaded.push(slot.as_ref().map(Arc::clone));
        }
        ResidentSnapshot {
            directory: Arc::clone(directory),
            loaded: loaded.into_boxed_slice(),
        }
    }
}

/// Core runtime shard registry owned directly by the SINGLE shell [`Protocol`].
///
/// Stores zero duplicate `catalog`s and zero cached cloned `Protocol` views.
pub(crate) struct ShardedStore {
    pub(crate) directory: Arc<ShardDirectory>,
    pub(crate) routes: Box<[ShardRouteRecord]>,
    pub(crate) shell: Arc<LoadedShard>,
    registry: Mutex<ShardRegistry>,
}

impl ShardedStore {
    #[inline]
    pub(crate) fn has_direct_route(&self, global_slot: usize) -> bool {
        self.directory
            .records
            .get(global_slot)
            .is_some_and(|r| (r.flags & SHARD_FLAG_HAS_DIRECT_ROUTE) != 0)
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

    pub(crate) fn load_shard(
        &self,
        protocol: &Protocol,
        shard_id: u32,
        bytes: &[u8],
    ) -> Result<()> {
        let desc = self.descriptor(shard_id).ok_or_else(|| {
            HandlerError::Protocol(webui_protocol::ProtocolError::Validation(format!(
                "unknown shard_id {shard_id}"
            )))
        })?;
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
            // Evict obsolete unreserved shards BEFORE decoding incoming bytes
            // so `dlmalloc` reuses freed blocks instead of growing WASM pages!
            reg.evict_to_budget(shard_id, &desc.depends_on);
        }

        let shard = decode_protocol_shard_with_view(
            bytes,
            &protocol.protocol().build_id,
            desc,
            &*self.directory,
            &self.routes,
        )?;
        let mut bodies = Vec::with_capacity(shard.bodies.len());
        for entry in shard.bodies {
            let Some(body) = entry.body else {
                return Err(HandlerError::Protocol(
                    webui_protocol::ProtocolError::Validation(
                        "ProtocolShard body missing FragmentList".to_string(),
                    ),
                ));
            };
            bodies.push(body);
        }
        let loaded = Arc::new(LoadedShard::new(bodies));

        let mut reg = lock_registry(&self.registry)?;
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
        // Normalize `Some(0)` to `None` (unlimited) consistently with `evict_to_budget`.
        let cap = cap.filter(|&n| n > 0);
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

    /// Verify all shards required by `(entry_id, request_path, mode)` are
    /// resident and capture a tiny 32-byte [`ResidentSnapshot`] containing ALL
    /// currently loaded shards (zero `Protocol` / `FragmentList` cloning).
    pub(crate) fn snapshot_for_route(
        &self,
        entry_id: &str,
        request_path: &str,
        mode: ShardPlanMode,
    ) -> Result<ResidentSnapshot> {
        let plan = self.plan_for_route(entry_id, request_path, mode)?;
        let mut reg = lock_registry(&self.registry)?;
        for &id in &plan.required_shards {
            if reg.loaded.get(id as usize).is_none_or(Option::is_none) {
                return Err(self.missing_shard_error(id, entry_id));
            }
            reg.touch_lru(id);
        }
        Ok(reg.snapshot(&self.directory, &self.shell))
    }

    pub(crate) fn prepare_route(
        &self,
        protocol: &Arc<Protocol>,
        entry_id: &str,
        request_path: &str,
        mode: ShardPlanMode,
    ) -> Result<PreparedShardRoute> {
        let plan = self.plan_for_route(entry_id, request_path, mode)?;
        let (missing, snapshot) = {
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
            let snap = if missing.is_empty() {
                Some(Arc::new(reg.snapshot(&self.directory, &self.shell)))
            } else {
                None
            };
            (missing, snap)
        };

        Ok(PreparedShardRoute {
            protocol: Arc::clone(protocol),
            entry_id: entry_id.to_string(),
            request_path: request_path.to_string(),
            mode,
            required_shards: plan.required_shards,
            missing_shards: missing,
            snapshot,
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
}

impl ShardDirectoryView for ShardDirectory {
    fn slot_by_id(&self, id: &str) -> Option<u32> {
        self.slot(id)
    }

    fn fragment_info(&self, slot: u32) -> Option<BorrowedShardFragmentInfo<'_>> {
        let idx = usize::try_from(slot).ok()?;
        let rec = *self.records.get(idx)?;
        let loc = *self.locations.get(idx)?;
        let id = self.fragment_ids.get(idx)?;
        let start = rec.edge_start as usize;
        let end = start.checked_add(rec.edge_len as usize)?;
        let edge_words = self.edge_words.get(start..end)?;
        Some(BorrowedShardFragmentInfo {
            fragment_id: id.as_ref(),
            owner_shard: loc.owner,
            local_slot: loc.local_slot,
            edge_words,
            flags: rec.flags,
            fragment_count: rec.fragment_count,
        })
    }
}

/// Prepared, reservation-holding route handle returned by
/// [`Protocol::prepare_shard_route`].
///
/// Pins the single shell [`Protocol`] and a tiny 32-byte [`ResidentSnapshot`]
/// (zero protocol/catalog/fragment cloning), automatically exposing any
/// dynamically loaded retry shards on `refresh()`. Releases reservations on `Drop`.
pub struct PreparedShardRoute {
    protocol: Arc<Protocol>,
    entry_id: String,
    request_path: String,
    mode: ShardPlanMode,
    required_shards: Box<[u32]>,
    missing_shards: Vec<u32>,
    snapshot: Option<Arc<ResidentSnapshot>>,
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

    /// Whether every required shard is resident and the pinned snapshot is ready.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.missing_shards.is_empty() && self.snapshot.is_some()
    }

    /// Planning mode used when preparing this route.
    #[must_use]
    pub fn mode(&self) -> ShardPlanMode {
        self.mode
    }

    /// Re-check residency after calling [`Protocol::load_shard`], capturing ALL
    /// currently resident shards (including dynamically loaded retry shards)
    /// without rematching the route path or cloning any protocol data.
    pub fn refresh(&mut self) -> Result<bool> {
        let Some(store) = self.protocol.sharded_store() else {
            return Err(HandlerError::Invariant(
                "PreparedShardRoute belongs to a non-sharded Protocol".to_string(),
            ));
        };
        let (missing, snap) = {
            let reg = lock_registry(&store.registry)?;
            let mut list = Vec::new();
            for &id in &self.required_shards {
                if reg.loaded.get(id as usize).is_none_or(Option::is_none) {
                    list.push(id);
                }
            }
            let snap = if list.is_empty() {
                Some(Arc::new(reg.snapshot(&store.directory, &store.shell)))
            } else {
                None
            };
            (list, snap)
        };
        self.missing_shards = missing;
        self.snapshot = snap;
        Ok(self.is_ready())
    }

    fn require_snapshot(&self) -> Result<&Arc<ResidentSnapshot>> {
        if let Some(first_missing) = self.missing_shards.first().copied() {
            if let Some(store) = self.protocol.sharded_store() {
                return Err(store.missing_shard_error(first_missing, &self.entry_id));
            }
        }
        self.snapshot.as_ref().ok_or_else(|| {
            HandlerError::Invariant(
                "PreparedShardRoute snapshot unavailable; call refresh() after load_shard()"
                    .to_string(),
            )
        })
    }

    /// Render a full document or fragment using the pinned zero-clone snapshot.
    pub fn render_with<S: StateSource + ?Sized>(
        &self,
        handler: &WebUIHandler,
        state: &S,
        options: &RenderOptions<'_>,
        writer: &mut dyn ResponseWriter,
    ) -> Result<()> {
        let snap = self.require_snapshot()?;
        handler.render_with_snapshot((&self.protocol, snap), state, options, writer)
    }

    /// Produce a partial-navigation JSON response using the pinned zero-clone snapshot.
    pub fn render_partial_json(&self, state_json: &str, style_inventory: &str) -> Result<String> {
        let snap = self.require_snapshot()?;
        self.protocol.render_partial_json_with_snapshot(
            state_json,
            (&self.entry_id, &self.request_path, style_inventory),
            snap,
        )
    }

    /// Produce a partial-navigation JSON response from a parsed JSON [`Value`].
    #[cfg(feature = "serde-json")]
    pub fn render_partial(&self, state: Value, style_inventory: &str) -> Result<String> {
        let snap = self.require_snapshot()?;
        self.protocol.render_partial_with_snapshot(
            state,
            (&self.entry_id, &self.request_path, style_inventory),
            snap,
        )
    }

    /// Open a progressive [`StreamingSession`] pinned to this route's immutable
    /// zero-clone snapshot (requires [`ShardPlanMode::Streaming`]).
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
        let snap = Arc::clone(self.require_snapshot()?);
        StreamingSession::new_with_resident(
            handler,
            Arc::clone(&self.protocol),
            options,
            Some(snap),
        )
    }
}

impl Drop for PreparedShardRoute {
    fn drop(&mut self) {
        if let Some(store) = self.protocol.sharded_store() {
            store.release_reservations(&self.required_shards);
        }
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

pub(crate) struct ShardedShellParts {
    pub(crate) global_ids: Vec<Arc<str>>,
    pub(crate) route_index: CompiledRouteIndex,
    pub(crate) lazy_index: Option<LazyIndex>,
    pub(crate) boundary_index: BoundaryDeclarationIndex,
    pub(crate) route_reach_bits: Box<[u8]>,
    pub(crate) has_virtual_repeats: bool,
    pub(crate) misplaced_streaming_root_openings: bool,
    pub(crate) directory: Arc<ShardDirectory>,
}

fn build_sharded_lazy_index(dir: &ShardDirectory) -> Option<LazyIndex> {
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
    Some(LazyIndex::from_flags_only(&flags))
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
        let mut sparse = Vec::with_capacity(boundaries.len());
        for info in boundaries {
            let entry = boundary_info_to_decl(info, fragment_ids);
            if let Some(slot) = sparse.iter_mut().find(|(id, _)| *id == info.declaration_id) {
                slot.1 = entry;
            } else {
                sparse.push((info.declaration_id, entry));
            }
        }
        crate::small_sort::sort_by_key(&mut sparse, |(id, _)| *id);
        BoundaryDeclarationIndex::Sparse(sparse.into_boxed_slice())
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

/// Decode and construct a zero-clone sharded [`Protocol`] from shell bytes.
pub(crate) fn protocol_from_shell_bytes(
    bytes: &[u8],
) -> std::result::Result<Protocol, webui_protocol::ProtocolError> {
    let shell = decode_protocol_shell(bytes)?;
    protocol_from_decoded_shell(shell)
}

/// Construct a zero-clone sharded [`Protocol`] from an already decoded
/// [`ProtocolShell`] (allocating `catalog`, `route_index`, `directory`, and
/// shell `LoadedShard` **exactly once**).
pub(crate) fn protocol_from_decoded_shell(
    shell: ProtocolShell,
) -> std::result::Result<Protocol, webui_protocol::ProtocolError> {
    let directory = Arc::new(ShardDirectory::from_shell(&shell));
    let catalog = shell.catalog.ok_or_else(|| {
        webui_protocol::ProtocolError::Validation("ProtocolShell missing catalog".to_string())
    })?;
    let mut shell_bodies = Vec::with_capacity(shell.shell_bodies.len());
    for entry in shell.shell_bodies {
        let body = entry.body.ok_or_else(|| {
            webui_protocol::ProtocolError::Validation(
                "ProtocolShell shell_body missing FragmentList".to_string(),
            )
        })?;
        shell_bodies.push(body);
    }

    let route_index = CompiledRouteIndex::from_route_records(&shell.routes);
    let global_ids: Vec<Arc<str>> = directory.fragment_ids.to_vec();
    let lazy_index = build_sharded_lazy_index(&directory);
    let boundary_index = build_sharded_boundary_index(&shell.boundaries, &directory.fragment_ids);
    let route_reach_bits = build_sharded_route_reachability_bits(&directory);

    let mut protocol = Protocol::from_sharded_shell(
        catalog,
        ShardedShellParts {
            global_ids,
            route_index,
            lazy_index,
            boundary_index,
            route_reach_bits,
            has_virtual_repeats: shell.has_virtual_repeats,
            misplaced_streaming_root_openings: shell.misplaced_streaming_root_openings,
            directory: Arc::clone(&directory),
        },
    );

    let shell_shard = Arc::new(LoadedShard::new(shell_bodies));
    let shard_count = directory.descriptors.len();
    let store = Arc::new(ShardedStore {
        directory,
        routes: shell.routes.into_boxed_slice(),
        shell: shell_shard,
        registry: Mutex::new(ShardRegistry::new(shard_count)),
    });
    protocol.attach_sharded_store(store);
    Ok(protocol)
}

/// Helper to create a pre-initialized [`OnceLock`].
pub(crate) fn initialized_once_lock<T>(value: T) -> OnceLock<T> {
    let lock = OnceLock::new();
    let _ = lock.set(value);
    lock
}
