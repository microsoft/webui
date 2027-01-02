// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Zero-clone `WUP2` sharded [`Protocol`] store, direct [`CompactBodyBlock`]
//! residency, lightweight [`ResidentSnapshot`] pinning, and bounded LRU eviction.

use std::sync::{Arc, Mutex, OnceLock};

#[cfg(feature = "serde-json")]
use serde_json::Value;
use webui_protocol::shards::{
    decode_protocol_shard_with_view, decode_protocol_shell, BorrowedShardFragmentInfo,
    ShardDirectoryView, SHARD_FLAG_HAS_LAZY, SHARD_FLAG_HAS_OUTLET, SHARD_FLAG_REACHES_ROUTE,
    SHARD_FLAG_ROOT_VIRTUAL_REPEAT,
};
use webui_protocol::{
    CompactBodyBlock, CompactProtocol, FragId, ProtocolShardDescriptor, ProtocolShell,
    ShardBoundaryClass, ShardBoundaryInfo,
};
use webui_state::StateSource;

use crate::lazy::LazyIndex;
use crate::route_handler::{BoundaryDeclaration, BoundaryDeclarationIndex, BoundaryHydrationClass};
use crate::route_matcher::CompiledRouteIndex;
use crate::shards::planner::{plan_route_shards, RouteShardPlan, ShardDirectory, ShardPlanMode};
use crate::shards::{MissingShardError, ShardRef};
use crate::streaming::{SessionOptions, StreamingSession};
use crate::{HandlerError, Protocol, RenderOptions, ResponseWriter, Result, WebUIHandler};

/// Tiny immutable per-request snapshot of currently resident
/// `Arc<CompactBodyBlock>` handles (`0` = shell body owned directly by
/// `protocol.protocol().body`, `1..=N` = loaded non-shell shards).
///
/// Captures ALL currently resident shards so dynamically loaded retry shards
/// (e.g. `overlays` loaded on `WEBUI_MISSING_SHARD`) are visible immediately,
/// while pinning every active `Arc<CompactBodyBlock>` against concurrent
/// `evict_shard`.
pub(crate) struct ResidentSnapshot {
    pub(crate) directory: Arc<ShardDirectory>,
    pub(crate) loaded: Box<[Option<Arc<CompactBodyBlock>>]>,
}

impl ResidentSnapshot {
    /// O(1) direct `CompactBodyBlock` + local-slot lookup by dense global [`FragId`].
    ///
    /// Distinguishes unknown slots (`Ok(None)`), declared-but-unloaded shards
    /// (`Err(MissingShard)`), and resident bodies (`Ok(Some((body, local_slot)))`).
    #[inline]
    pub(crate) fn resolve_slot<'a>(
        &'a self,
        protocol: &'a CompactProtocol,
        global_slot: FragId,
    ) -> Result<Option<(&'a CompactBodyBlock, usize)>> {
        let Some(&loc) = self.directory.locations.get(global_slot.0 as usize) else {
            return Ok(None);
        };
        if loc.owner == 0 {
            return Ok(Some((&protocol.body, loc.local_slot as usize)));
        }
        let Some(body) = self.loaded.get(loc.owner as usize).and_then(Option::as_ref) else {
            return Err(self.missing_shard_slot_error(protocol, loc.owner, global_slot));
        };
        Ok(Some((body.as_ref(), loc.local_slot as usize)))
    }

    /// Look up a fragment body by ID, returning `(global_slot, body, local_slot)`.
    #[inline]
    pub(crate) fn resolve_by_id<'a>(
        &'a self,
        protocol: &'a CompactProtocol,
        id: &str,
    ) -> Result<Option<(FragId, &'a CompactBodyBlock, usize)>> {
        let Some(slot) = self.directory.slot(protocol, id) else {
            return Ok(None);
        };
        let fid = FragId(slot);
        let Some((body, local)) = self.resolve_slot(protocol, fid)? else {
            return Ok(None);
        };
        Ok(Some((fid, body, local)))
    }

    /// Borrow the fragment ID string for a dense global [`FragId`].
    #[inline]
    pub(crate) fn slot_name<'a>(
        &self,
        protocol: &'a CompactProtocol,
        global_slot: FragId,
    ) -> Option<&'a str> {
        self.directory.slot_name(protocol, global_slot)
    }

    /// Whether a global slot directly hosts a root-level virtualized `<for>`.
    #[inline]
    pub(crate) fn has_root_virtual_for(&self, global_slot: FragId) -> bool {
        self.directory
            .records
            .get(global_slot.0 as usize)
            .is_some_and(|r| (r.flags & SHARD_FLAG_ROOT_VIRTUAL_REPEAT) != 0)
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn missing_shard_slot_error(
        &self,
        protocol: &CompactProtocol,
        shard_id: u32,
        global_slot: FragId,
    ) -> HandlerError {
        if let Some(name) = self.directory.slot_name(protocol, global_slot) {
            return self.missing_shard_error(shard_id, name);
        }
        let fallback = format!("~f{:06}", global_slot.0);
        self.missing_shard_error(shard_id, &fallback)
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
    loaded: Box<[Option<Arc<CompactBodyBlock>>]>,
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

    fn snapshot(&self, directory: &Arc<ShardDirectory>) -> ResidentSnapshot {
        let mut loaded = Vec::with_capacity(self.loaded.len());
        loaded.push(None);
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
pub(crate) struct ShardedStore {
    pub(crate) directory: Arc<ShardDirectory>,
    pub(crate) message_masks: Box<[u16]>,
    registry: Mutex<ShardRegistry>,
}

impl ShardedStore {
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
        catalog: &CompactProtocol,
        entry_id: &str,
        request_path: &str,
        mode: ShardPlanMode,
    ) -> Result<RouteShardPlan> {
        let entry_slot = self
            .directory
            .slot(catalog, entry_id)
            .ok_or_else(|| HandlerError::MissingFragment(entry_id.to_string()))?;
        Ok(plan_route_shards(
            &self.directory,
            catalog,
            entry_slot,
            request_path,
            mode,
        ))
    }

    pub(crate) fn missing_shards_for_route(
        &self,
        catalog: &CompactProtocol,
        entry_id: &str,
        request_path: &str,
        mode: ShardPlanMode,
    ) -> Result<Vec<ShardRef<'_>>> {
        let plan = self.plan_for_route(catalog, entry_id, request_path, mode)?;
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
            reg.evict_to_budget(shard_id, &desc.depends_on);
        }

        let shard = decode_protocol_shard_with_view(
            bytes,
            &protocol.protocol().build_id,
            desc,
            &StoreDirectoryView {
                store: self,
                catalog: protocol.protocol(),
            },
            protocol.protocol(),
        )?;
        if let Some(error) = crate::route_handler::validate_shard_shadow_style_hooks(
            protocol.protocol(),
            &shard.body,
            &shard.global_slots,
            &self.directory,
        ) {
            return Err(HandlerError::Invariant(error));
        }
        let loaded = Arc::new(shard.body);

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

    pub(crate) fn snapshot_for_route(
        &self,
        catalog: &CompactProtocol,
        entry_id: &str,
        request_path: &str,
        mode: ShardPlanMode,
    ) -> Result<ResidentSnapshot> {
        let plan = self.plan_for_route(catalog, entry_id, request_path, mode)?;
        let mut reg = lock_registry(&self.registry)?;
        for &id in &plan.required_shards {
            if reg.loaded.get(id as usize).is_none_or(Option::is_none) {
                return Err(self.missing_shard_error(id, entry_id));
            }
            reg.touch_lru(id);
        }
        Ok(reg.snapshot(&self.directory))
    }

    pub(crate) fn prepare_route(
        &self,
        protocol: &Arc<Protocol>,
        entry_id: &str,
        request_path: &str,
        mode: ShardPlanMode,
    ) -> Result<PreparedShardRoute> {
        let plan = self.plan_for_route(protocol.protocol(), entry_id, request_path, mode)?;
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
                Some(Arc::new(reg.snapshot(&self.directory)))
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

struct StoreDirectoryView<'a> {
    store: &'a ShardedStore,
    catalog: &'a CompactProtocol,
}

impl ShardDirectoryView for StoreDirectoryView<'_> {
    fn len(&self) -> usize {
        self.store.directory.locations.len()
    }

    fn message_masks(&self) -> &[u16] {
        &self.store.message_masks
    }

    fn slot_by_id(&self, id: &str) -> Option<u32> {
        self.store.directory.slot(self.catalog, id)
    }

    fn fragment_info(&self, slot: u32) -> Option<BorrowedShardFragmentInfo<'_>> {
        let idx = usize::try_from(slot).ok()?;
        let rec = *self.store.directory.records.get(idx)?;
        let loc = *self.store.directory.locations.get(idx)?;
        let fragment_id = self
            .store
            .directory
            .slot_name(self.catalog, FragId(slot))
            .unwrap_or("");
        let start = rec.edge_start as usize;
        let end = start.checked_add(rec.edge_len as usize)?;
        let edge_words = self.store.directory.edge_words.get(start..end)?;
        Some(BorrowedShardFragmentInfo {
            fragment_id,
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

    /// Re-check residency after calling [`Protocol::load_shard`].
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
                Some(Arc::new(reg.snapshot(&store.directory)))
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
        self.render_partial_json_with_options(
            state_json,
            &RenderOptions::new(&self.entry_id, &self.request_path)
                .with_style_inventory(style_inventory),
        )
    }

    /// Render a partial with the pinned entry and path, style inventory and optional locale.
    pub fn render_partial_json_with_options(
        &self,
        state_json: &str,
        options: &RenderOptions<'_>,
    ) -> Result<String> {
        let target = RenderOptions {
            entry_id: &self.entry_id,
            request_path: &self.request_path,
            ..*options
        };
        self.protocol.render_partial_json_with_snapshot(
            state_json,
            &target,
            self.require_snapshot()?,
        )
    }

    /// Produce a partial-navigation JSON response from a parsed JSON [`Value`].
    #[cfg(feature = "serde-json")]
    pub fn render_partial(&self, state: Value, style_inventory: &str) -> Result<String> {
        self.render_partial_with_options(
            state,
            &RenderOptions::new(&self.entry_id, &self.request_path)
                .with_style_inventory(style_inventory),
        )
    }

    /// Render parsed state with the pinned entry and path, style inventory and optional locale.
    #[cfg(feature = "serde-json")]
    pub fn render_partial_with_options(
        &self,
        state: Value,
        options: &RenderOptions<'_>,
    ) -> Result<String> {
        let target = RenderOptions {
            entry_id: &self.entry_id,
            request_path: &self.request_path,
            ..*options
        };
        self.protocol
            .render_partial_with_snapshot(state, &target, self.require_snapshot()?)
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
    pub(crate) route_index: CompiledRouteIndex,
    pub(crate) lazy_index: Option<LazyIndex>,
    pub(crate) boundary_index: BoundaryDeclarationIndex,
    pub(crate) route_reach_bits: Box<[u8]>,
    pub(crate) has_virtual_repeats: bool,
    pub(crate) misplaced_streaming_root_openings: bool,
    pub(crate) shell_global_slots: Box<[u32]>,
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
    directory: &ShardDirectory,
    catalog: &CompactProtocol,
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
            dense[info.declaration_id as usize] =
                Some(boundary_info_to_decl(info, directory, catalog));
        }
        BoundaryDeclarationIndex::Dense(dense.into_boxed_slice())
    } else {
        let mut sparse = Vec::with_capacity(boundaries.len());
        for info in boundaries {
            let entry = boundary_info_to_decl(info, directory, catalog);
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
    directory: &ShardDirectory,
    catalog: &CompactProtocol,
) -> BoundaryDeclaration {
    let owner = Arc::from(
        directory
            .slot_name(catalog, FragId(info.owner_slot))
            .unwrap_or(""),
    );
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
/// [`ProtocolShell`] (allocating `catalog`, `route_index`, and `directory` once).
pub(crate) fn protocol_from_decoded_shell(
    shell: ProtocolShell,
) -> std::result::Result<Protocol, webui_protocol::ProtocolError> {
    let directory = Arc::new(ShardDirectory::from_shell(&shell));
    let route_index = CompiledRouteIndex::new(&shell.catalog);
    let lazy_index = build_sharded_lazy_index(&directory);
    let boundary_index =
        build_sharded_boundary_index(&shell.boundaries, &directory, &shell.catalog);
    let route_reach_bits = build_sharded_route_reachability_bits(&directory);

    let mut protocol = Protocol::from_sharded_shell(
        shell.catalog,
        ShardedShellParts {
            route_index,
            lazy_index,
            boundary_index,
            route_reach_bits,
            has_virtual_repeats: shell.has_virtual_repeats,
            misplaced_streaming_root_openings: shell.misplaced_streaming_root_openings,
            shell_global_slots: shell.shell_global_slots.into_boxed_slice(),
            directory: Arc::clone(&directory),
        },
    );

    let shard_count = directory.descriptors.len();
    let store = Arc::new(ShardedStore {
        directory,
        message_masks: shell.message_masks,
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

#[cfg(all(test, feature = "compiler-ir"))]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use webui_protocol::shards::{
        encode_protocol_shard_deterministic, encode_protocol_shell_deterministic,
        lower_sharded_ir_with_entry, sha256_hex, sha256_prefixed, PROTOCOL_SHARD_SCHEMA_VERSION,
    };
    use webui_protocol::{
        ConditionExpr, FragmentList, ProtocolShard, ShardEdgeKind, ShardFragmentInfo,
        WebUIFragment, WebUIProtocol,
    };

    #[test]
    fn missing_shard_error_on_unnamed_slot_uses_synthetic_slot_label() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![WebUIFragment::if_cond(
                    ConditionExpr::identifier("show"),
                    "if-0",
                )],
            },
        );
        fragments.insert(
            "if-0".to_string(),
            FragmentList {
                contains_boundary: false,
                fragments: vec![WebUIFragment::raw("<p>hi</p>")],
            },
        );
        let mut ir = WebUIProtocol::new(fragments);
        ir.build_id =
            "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string();

        let sorted_ids = vec!["index.html".to_string(), "if-0".to_string()];
        let owners = vec![0u32, 1u32];
        let mut lowered =
            lower_sharded_ir_with_entry(&ir, &sorted_ids, &owners, 1, Some("index.html"))
                .expect("lower");
        let (s_slots, s_body) = lowered.shard_bodies.remove(0);
        let shard = ProtocolShard {
            build_id: ir.build_id.as_str().into(),
            shard_id: 1,
            name: "branch".into(),
            depends_on: Box::default(),
            global_slots: s_slots.into_boxed_slice(),
            body: s_body,
        };
        let shard_bytes = encode_protocol_shard_deterministic(&shard).expect("encode shard");
        let shell = ProtocolShell {
            schema_version: PROTOCOL_SHARD_SCHEMA_VERSION,
            catalog: lowered.catalog,
            entry_id: "index.html".to_string(),
            shell_global_slots: lowered.shell_global_slots,
            directory: vec![
                ShardFragmentInfo {
                    fragment_id: "index.html".to_string(),
                    owner_shard: 0,
                    local_slot: 0,
                    edge_words: vec![0, ShardEdgeKind::If as u32, 1],
                    flags: 0,
                    fragment_count: 1,
                },
                ShardFragmentInfo {
                    fragment_id: String::new(),
                    owner_shard: 1,
                    local_slot: 0,
                    edge_words: Vec::new(),
                    flags: 0,
                    fragment_count: 1,
                },
            ],
            shards: vec![ProtocolShardDescriptor {
                shard_id: 1,
                name: "branch".to_string(),
                href: format!(
                    "protocol-shards/shard.branch.{}.bin",
                    sha256_hex(&shard_bytes)
                ),
                content_hash: sha256_prefixed(&shard_bytes),
                byte_length: u32::try_from(shard_bytes.len()).expect("len"),
                depends_on: Vec::new(),
                record_count: 1,
            }],
            boundaries: Vec::new(),
            has_virtual_repeats: false,
            misplaced_streaming_root_openings: false,
            message_masks: lowered.message_masks,
        };
        let shell_bytes = encode_protocol_shell_deterministic(&shell).expect("encode shell");
        let protocol = Protocol::from_shell_bytes(&shell_bytes).expect("decode shell");
        let store = protocol.sharded_store().expect("sharded store");
        let snap = ResidentSnapshot {
            directory: Arc::clone(&store.directory),
            loaded: vec![None, None].into_boxed_slice(),
        };
        let err = snap
            .resolve_slot(protocol.protocol(), FragId(1))
            .expect_err("unloaded unnamed slot must fail with MissingShard");
        assert!(
            matches!(err, HandlerError::MissingShard(ref e) if e.fragment_id == "~f000001"),
            "expected ~f000001 fallback label, got: {err:?}"
        );
    }
}
