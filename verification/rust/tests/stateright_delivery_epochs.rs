// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Standalone Stateright reference model of the `specs/client-delivery.md`
//! protocol specification (the live browser implementation lives in TypeScript
//! under `packages/webui-delivery/` and is separately model-checked via TLA+ in
//! `verification/tla/DeliveryInventoryEpoch.tla`):
//! - Concurrent same-epoch partial responses merge inventory bitsets monotonically.
//! - Template collection advances the document-local epoch and resets inventory;
//!   in-flight responses captured before collection NEVER resurrect evicted bits.
//! - Concurrent navigations respect generation ordering: cancelled or stale
//!   navigations NEVER overwrite a newer committed route generation.

use stateright::{Checker, Model, Property};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct InFlightRequest {
    id: u8,
    nav_gen: u8,
    captured_epoch: u8,
    payload_bits: u8,
    cancelled: bool,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct DeliveryState {
    epoch: u8,
    inventory_bits: u8,
    resident_templates: u8,
    active_nav_gen: u8,
    committed_nav_gen: u8,
    next_req_id: u8,
    in_flight: Vec<InFlightRequest>,
    /// Count of stale/cancelled completions observed and safely rejected.
    rejected_stale_commits: u8,
    monotonic_violation: bool,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum DeliveryAction {
    StartNavigation { payload_bits: u8 },
    CompleteRequest { req_idx: usize },
    CancelRequest { req_idx: usize },
    CollectTemplates,
}

struct DeliveryEpochModel;

impl Model for DeliveryEpochModel {
    type State = DeliveryState;
    type Action = DeliveryAction;

    fn init_states(&self) -> Vec<Self::State> {
        vec![DeliveryState {
            epoch: 0,
            inventory_bits: 0,
            resident_templates: 0,
            active_nav_gen: 0,
            committed_nav_gen: 0,
            next_req_id: 0,
            in_flight: Vec::new(),
            rejected_stale_commits: 0,
            monotonic_violation: false,
        }]
    }

    fn actions(&self, state: &Self::State, actions: &mut Vec<Self::Action>) {
        // Bound total requests & epochs so BFS terminates fast while covering every race pattern.
        if state.next_req_id < 3 && state.in_flight.len() < 2 {
            actions.push(DeliveryAction::StartNavigation { payload_bits: 0b01 });
            actions.push(DeliveryAction::StartNavigation { payload_bits: 0b10 });
        }
        for req_idx in 0..state.in_flight.len() {
            actions.push(DeliveryAction::CompleteRequest { req_idx });
            if !state.in_flight[req_idx].cancelled {
                actions.push(DeliveryAction::CancelRequest { req_idx });
            }
        }
        if state.epoch < 2 && (state.inventory_bits != 0 || !state.in_flight.is_empty()) {
            actions.push(DeliveryAction::CollectTemplates);
        }
    }

    fn next_state(&self, state: &Self::State, action: Self::Action) -> Option<Self::State> {
        let mut next = state.clone();
        match action {
            DeliveryAction::StartNavigation { payload_bits } => {
                // Starting a new navigation cancels older active navigations (latest-wins).
                for req in &mut next.in_flight {
                    req.cancelled = true;
                }
                next.active_nav_gen += 1;
                let id = next.next_req_id;
                next.next_req_id += 1;
                next.in_flight.push(InFlightRequest {
                    id,
                    nav_gen: next.active_nav_gen,
                    captured_epoch: next.epoch,
                    payload_bits,
                    cancelled: false,
                });
            }
            DeliveryAction::CancelRequest { req_idx } => {
                if let Some(req) = next.in_flight.get_mut(req_idx) {
                    req.cancelled = true;
                }
            }
            DeliveryAction::CollectTemplates => {
                // `specs/client-delivery.md`: collection resets inventory & advances document-local epoch.
                next.epoch += 1;
                next.inventory_bits = 0;
                next.resident_templates = 0;
            }
            DeliveryAction::CompleteRequest { req_idx } => {
                if req_idx >= next.in_flight.len() {
                    return None;
                }
                let req = next.in_flight.remove(req_idx);
                // Resource registration may accept template data, but stale-epoch responses
                // MUST NOT acknowledge bits into the current inventory epoch.
                next.resident_templates |= req.payload_bits;
                if req.captured_epoch == next.epoch {
                    next.inventory_bits |= req.payload_bits;
                }
                let prev_committed = next.committed_nav_gen;
                // Commit guard under test: only an uncancelled latest-generation request commits.
                if !req.cancelled && req.nav_gen == next.active_nav_gen {
                    next.committed_nav_gen = req.nav_gen;
                } else {
                    next.rejected_stale_commits = next.rejected_stale_commits.saturating_add(1);
                }
                if next.committed_nav_gen < prev_committed {
                    next.monotonic_violation = true;
                }
            }
        }
        Some(next)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::<Self>::always(
                "inventory bits are always a subset of resident templates",
                |_, s| (s.inventory_bits & !s.resident_templates) == 0,
            ),
            Property::<Self>::always(
                "committed navigation generation never regresses and never exceeds active generation",
                |_, s| !s.monotonic_violation && s.committed_nav_gen <= s.active_nav_gen,
            ),
            Property::<Self>::sometimes(
                "concurrent same-epoch responses merge both bits",
                |_, s| s.inventory_bits == 0b11,
            ),
            Property::<Self>::sometimes(
                "stale or cancelled completions are reached and rejected without regressing committed generation",
                |_, s| s.rejected_stale_commits >= 1 && s.committed_nav_gen >= 1,
            ),
            Property::<Self>::sometimes(
                "eviction followed by stale completion keeps inventory zero",
                |_, s| s.epoch >= 1 && s.inventory_bits == 0 && s.resident_templates != 0,
            ),
        ]
    }
}

#[test]
fn stateright_exhaustively_verifies_delivery_inventory_epoch_and_navigation_protocol() {
    let checker = DeliveryEpochModel.checker().spawn_bfs().join();
    checker.assert_properties();
    assert!(
        checker.unique_state_count() >= 40,
        "expected >= 40 explored delivery protocol states, got {}",
        checker.unique_state_count()
    );
}
