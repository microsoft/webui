// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

mod index;
mod scope;

use crate::{
    route_matcher, route_renderer, BorrowedScopeValue, HandlerError, LoopBinding, Result,
    ScopeEntry, VisibleLoopScope,
};
use index::Step;
#[cfg(not(feature = "shards"))]
use index::HAS_LAZY;
use scope::{Scope, Values};
use std::borrow::Cow;
use std::collections::HashSet;
use webui_protocol::compact::{CompactRoute, SLOT_FLAG_HAS_ROUTES};
use webui_protocol::{CompactOp, CompactProtocol, FragId};
use webui_state::{StateArrayRef, StateRef};

pub(crate) use index::LazyIndex;
#[cfg(feature = "shards")]
pub(crate) use index::{HAS_LAZY, HAS_OUTLET};
pub(crate) type LazySelection<'a> = HashSet<&'a str>;

pub(crate) const MAX_PLAN_STEPS: usize = 1_000_000;
pub(crate) const MAX_PLAN_DEPTH: usize = 1024;

pub(crate) struct SelectionInput<'protocol, 'state> {
    pub(crate) protocol: &'protocol CompactProtocol,
    #[cfg(feature = "shards")]
    pub(crate) resident: Option<&'protocol crate::shards::store::ResidentSnapshot>,
    pub(crate) index: &'protocol LazyIndex,
    pub(crate) state: StateRef<'state>,
    pub(crate) i18n_pack_source: Option<crate::i18n::LocalePackSource<'state>>,
    pub(crate) entry: &'protocol str,
    pub(crate) request_path: &'protocol str,
    pub(crate) routes: &'protocol route_matcher::CompiledRouteIndex,
}

enum Frame<'protocol, 'state> {
    Record {
        slot: usize,
        body: &'protocol webui_protocol::CompactBodyBlock,
        local_slot: usize,
        next: usize,
        matched: Option<(usize, usize)>,
    },
    ComponentEnd,
    Component(FragId),
    Repeat {
        item_name: &'protocol str,
        target: FragId,
        items: StateArrayRef<'state>,
        next: usize,
    },
    IterationEnd(VisibleLoopScope),
    RepeatEnd {
        name: &'protocol str,
        owned: Option<ScopeEntry>,
        borrowed: Option<BorrowedScopeValue<'state>>,
    },
    RouteEnd {
        base: Cow<'protocol, str>,
        children: &'protocol [u32],
    },
}

struct Selection<'protocol, 'state> {
    input: SelectionInput<'protocol, 'state>,
    frames: Vec<Frame<'protocol, 'state>>,
    scopes: Vec<Scope<'protocol, 'state>>,
    loops: Vec<LoopBinding<'protocol, 'state>>,
    active: LazySelection<'protocol>,
    base: Cow<'protocol, str>,
    children: &'protocol [u32],
}

pub(crate) fn select<'protocol>(
    input: SelectionInput<'protocol, '_>,
) -> Result<LazySelection<'protocol>> {
    #[cfg(feature = "shards")]
    let entry_slot = if let Some(snap) = input.resident {
        snap.directory.slot(input.entry).map(FragId)
    } else {
        input.protocol.named_root(input.entry)
    };
    #[cfg(not(feature = "shards"))]
    let entry_slot = input.protocol.named_root(input.entry);
    let slot = entry_slot
        .ok_or_else(|| HandlerError::MissingFragment(input.entry.to_owned()))?
        .0 as usize;
    if input.index.flags.get(slot).copied().unwrap_or(0) & HAS_LAZY == 0 {
        return Ok(HashSet::new());
    }
    let mut selection = Selection {
        input,
        frames: Vec::with_capacity(16),
        scopes: vec![Scope::new(0)],
        loops: Vec::new(),
        active: HashSet::new(),
        base: Cow::Borrowed("/"),
        children: &[],
    };
    selection.enter_record(slot)?;
    let mut steps = 0;
    while let Some(frame) = selection.frames.pop() {
        steps += 1;
        if steps > MAX_PLAN_STEPS || selection.frames.len() > MAX_PLAN_DEPTH {
            return Err(selection_limit());
        }
        selection.advance(frame)?;
    }
    Ok(selection.active)
}

impl<'protocol, 'state> Selection<'protocol, 'state> {
    fn values(&self) -> Values<'_, 'protocol, 'state> {
        Values {
            scope: &self.scopes[self.scopes.len() - 1],
            loops: &self.loops,
            state: self.input.state,
            i18n_pack_source: self.input.i18n_pack_source,
        }
    }

    fn resolve_slot(
        &self,
        slot: usize,
    ) -> Result<(&'protocol webui_protocol::CompactBodyBlock, usize)> {
        let fid = FragId(u32::try_from(slot).unwrap_or(u32::MAX));
        #[cfg(feature = "shards")]
        let resolved = crate::resolve_slot_body(self.input.protocol, self.input.resident, fid)?;
        #[cfg(not(feature = "shards"))]
        let resolved = crate::resolve_slot_body(self.input.protocol, fid)?;
        resolved.ok_or_else(|| {
            #[cfg(feature = "shards")]
            let name = crate::resolve_slot_name(self.input.protocol, self.input.resident, fid);
            #[cfg(not(feature = "shards"))]
            let name = crate::resolve_slot_name(self.input.protocol, fid);
            HandlerError::MissingFragment(name.unwrap_or("").to_owned())
        })
    }

    fn relevant(&self, slot: usize) -> bool {
        self.input.index.relevant(slot, !self.children.is_empty())
    }

    fn enter_record(&mut self, slot: usize) -> Result<()> {
        if !self.relevant(slot) {
            return Ok(());
        }
        let (body, local_slot) = self.resolve_slot(slot)?;
        let ops = body.slot_ops(local_slot);
        let has_routes = (body.slot_flags(local_slot) & SLOT_FLAG_HAS_ROUTES) != 0;
        let matched = if has_routes {
            route_renderer::find_best_route_match(
                self.input.protocol,
                ops,
                self.input.request_path,
                &self.base,
                self.input.routes,
            )
            .map(|(index, matched)| (index, matched.consumed_segments))
        } else {
            None
        };
        self.frames.push(Frame::Record {
            slot,
            body,
            local_slot,
            next: 0,
            matched,
        });
        Ok(())
    }

    fn advance(&mut self, frame: Frame<'protocol, 'state>) -> Result<()> {
        match frame {
            Frame::Record {
                slot,
                body,
                local_slot,
                next,
                matched,
            } => {
                let ops = body.slot_ops(local_slot);
                let Some(&step) = self.input.index.steps(slot, ops, &body.attr_ext).get(next)
                else {
                    return Ok(());
                };
                let consumed = match (step, matched) {
                    (Step::Route(position), Some((best_idx, consumed)))
                        if position as usize == best_idx =>
                    {
                        Some(consumed)
                    }
                    _ => None,
                };
                self.frames.push(Frame::Record {
                    slot,
                    body,
                    local_slot,
                    next: next + 1,
                    matched,
                });
                self.step(body, local_slot, step, consumed)
            }
            Frame::ComponentEnd => {
                self.scopes.pop();
                Ok(())
            }
            Frame::Component(frag) => self.component(frag.0 as usize, Scope::new(self.loops.len())),
            Frame::Repeat {
                item_name,
                target,
                items,
                next,
            } => self.repeat(item_name, target, items, next),
            Frame::IterationEnd(visible) => {
                self.loops.pop();
                let last = self.scopes.len() - 1;
                self.scopes[last].visible = visible;
                Ok(())
            }
            Frame::RepeatEnd {
                name,
                owned,
                borrowed,
            } => {
                let last = self.scopes.len() - 1;
                if let Some(value) = owned {
                    self.scopes[last].owned.insert(name.to_owned(), value);
                }
                if let Some(value) = borrowed {
                    self.scopes[last].borrowed.insert(name, value);
                }
                Ok(())
            }
            Frame::RouteEnd { base, children } => {
                self.base = base;
                self.children = children;
                Ok(())
            }
        }
    }

    fn step(
        &mut self,
        body: &'protocol webui_protocol::CompactBodyBlock,
        local_slot: usize,
        step: Step,
        consumed: Option<usize>,
    ) -> Result<()> {
        let protocol = self.input.protocol;
        let ops = body.slot_ops(local_slot);
        match step {
            Step::Component {
                position,
                attr_start,
                attr_end,
            } => {
                let CompactOp::Component { target, .. } = ops[position as usize] else {
                    return Err(invalid_plan());
                };
                let target_idx = target.0 as usize;
                if !self.relevant(target_idx) {
                    return Ok(());
                }
                let mut scope = Scope::new(self.loops.len());
                for &op in &ops[attr_start as usize..attr_end as usize] {
                    #[cfg(feature = "shards")]
                    self.values().attribute_op(
                        (protocol, body, op),
                        self.input.resident,
                        &mut scope,
                    )?;
                    #[cfg(not(feature = "shards"))]
                    self.values()
                        .attribute_op((protocol, body, op), &mut scope)?;
                }
                self.component(target_idx, scope)
            }
            Step::Condition(position) => {
                let CompactOp::IfCond { cond, target, lazy } = ops[position as usize] else {
                    return Err(invalid_plan());
                };
                let target_idx = target.0 as usize;
                if !lazy && !self.relevant(target_idx) {
                    return Ok(());
                }
                if self.values().condition(body, cond)? {
                    if lazy {
                        #[cfg(feature = "shards")]
                        let name = crate::resolve_slot_name(protocol, self.input.resident, target);
                        #[cfg(not(feature = "shards"))]
                        let name = crate::resolve_slot_name(protocol, target);
                        if let Some(name) = name {
                            self.active.insert(name);
                        }
                    }
                    self.enter_record(target_idx)?;
                }
                Ok(())
            }
            Step::Repeat(position) => {
                let CompactOp::ForLoop(idx) = ops[position as usize] else {
                    return Err(invalid_plan());
                };
                let repeat = body.for_loops[idx as usize];
                if !self.relevant(repeat.target.0 as usize) {
                    return Ok(());
                }
                let collection = body.str(repeat.collection);
                let item_name = body.str(repeat.item);
                let items = self.values().collection(collection)?;
                let last = self.scopes.len() - 1;
                let owned = self.scopes[last].owned.remove(item_name);
                let borrowed = self.scopes[last].borrowed.remove(item_name);
                self.frames.push(Frame::RepeatEnd {
                    name: item_name,
                    owned,
                    borrowed,
                });
                self.frames.push(Frame::Repeat {
                    item_name,
                    target: repeat.target,
                    items,
                    next: 0,
                });
                Ok(())
            }
            Step::Route(position) => {
                let CompactOp::Route(route_idx) = ops[position as usize] else {
                    return Err(invalid_plan());
                };
                if let Some(consumed) = consumed {
                    let route = &protocol.routes[route_idx as usize];
                    self.route(route, consumed, false)?;
                }
                Ok(())
            }
            Step::Outlet => self.outlet(),
        }
    }

    fn component(&mut self, slot: usize, scope: Scope<'protocol, 'state>) -> Result<()> {
        if !self.relevant(slot) {
            return Ok(());
        }
        self.scopes.push(scope);
        self.frames.push(Frame::ComponentEnd);
        self.enter_record(slot)
    }

    fn repeat(
        &mut self,
        item_name: &'protocol str,
        target: FragId,
        items: StateArrayRef<'state>,
        next: usize,
    ) -> Result<()> {
        let Some(item) = items.get(next) else {
            return Ok(());
        };
        self.frames.push(Frame::Repeat {
            item_name,
            target,
            items,
            next: next + 1,
        });
        let last = self.scopes.len() - 1;
        self.frames
            .push(Frame::IterationEnd(self.scopes[last].visible));
        self.loops.push(LoopBinding {
            name: item_name,
            value: item,
        });
        self.scopes[last].visible.end = self.loops.len();
        self.enter_record(target.0 as usize)
    }

    fn route(
        &mut self,
        route: &'protocol CompactRoute,
        consumed: usize,
        preserve_base_on_zero: bool,
    ) -> Result<()> {
        let next_base = if preserve_base_on_zero && consumed == 0 {
            self.base.clone()
        } else {
            Cow::Owned(route_matcher::compute_route_base(
                self.input.request_path,
                consumed,
            ))
        };
        let base = std::mem::replace(&mut self.base, next_base);
        let children = std::mem::replace(
            &mut self.children,
            self.input.protocol.route_child_indices(route),
        );
        self.frames.push(Frame::RouteEnd { base, children });
        if !route.target_frag.is_none() {
            self.frames.push(Frame::Component(route.target_frag));
        }
        if !route.content_frag.is_none() {
            self.enter_record(route.content_frag.0 as usize)?;
        }
        Ok(())
    }

    fn outlet(&mut self) -> Result<()> {
        let children = std::mem::take(&mut self.children);
        let segments = route_matcher::split_request_path(self.input.request_path);
        let mut best = None;
        for &route_idx in children {
            let Some(route) = self.input.protocol.routes.get(route_idx as usize) else {
                continue;
            };
            if let Some(matched) = route_matcher::match_route_indexed_with_segments(
                self.input.routes,
                self.input.protocol.str(route.path),
                &self.base,
                &segments,
                route.exact(),
            ) {
                if best
                    .as_ref()
                    .is_none_or(|(_, previous): &(_, route_matcher::RouteMatch)| {
                        matched.specificity > previous.specificity
                    })
                {
                    best = Some((route, matched));
                }
            }
        }
        if let Some((route, matched)) = best {
            self.route(route, matched.consumed_segments, true)?;
        }
        Ok(())
    }
}

#[cold]
#[inline(never)]
fn invalid_plan() -> HandlerError {
    HandlerError::Invariant(
        "invalid compiled lazy-selection instruction; rebuild the protocol".into(),
    )
}

#[cold]
#[inline(never)]
pub(crate) fn selection_limit() -> HandlerError {
    HandlerError::Rendering(
        "lazy-selection limit exceeded; reduce nested or repeated lazy regions".into(),
    )
}
