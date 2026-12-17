// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

mod index;
mod scope;

use crate::{
    route_matcher, route_renderer, BorrowedScopeValue, HandlerError, LoopBinding,
    RenderFragmentList, ResolvedRenderFragmentIndex, Result, ScopeEntry, VisibleLoopScope,
};
use index::{Step, HAS_ENTRY_IF, HAS_LAZY};
use scope::{Scope, Values};
use std::borrow::Cow;
use std::collections::HashSet;
use webui_protocol::{
    web_ui_fragment::Fragment, WebUIFragmentFor, WebUIProtocol, WebUiFragmentRoute,
};
use webui_state::{StateArrayRef, StateRef};

pub(crate) use index::{CompiledEntryStyleOp, LazyIndex};

#[derive(Default)]
pub(crate) struct LazySelection<'a> {
    pub(crate) lazy: HashSet<&'a str>,
    pub(crate) entry_ifs: Vec<&'a str>,
    pub(crate) has_entry_ifs: bool,
}

impl<'a> LazySelection<'a> {
    #[inline]
    pub(crate) fn contains_lazy(&self, id: &str) -> bool {
        self.lazy.contains(id)
    }

    #[inline]
    pub(crate) fn contains_entry_if(&self, id: &str) -> bool {
        self.entry_ifs.contains(&id)
    }

    #[inline]
    pub(crate) fn record_entry_if(&mut self, id: &'a str) {
        if !self.entry_ifs.contains(&id) {
            self.entry_ifs.push(id);
        }
    }

    #[cfg(test)]
    pub(crate) fn contains(&self, id: &str) -> bool {
        self.lazy.contains(id) || self.entry_ifs.contains(&id)
    }
}

pub(crate) const MAX_PLAN_STEPS: usize = 1_000_000;
pub(crate) const MAX_PLAN_DEPTH: usize = 1024;

pub(crate) struct SelectionInput<'protocol, 'state, 'index> {
    pub(crate) protocol: &'protocol WebUIProtocol,
    pub(crate) render: &'index ResolvedRenderFragmentIndex<'protocol>,
    pub(crate) index: &'protocol LazyIndex,
    pub(crate) state: StateRef<'state>,
    pub(crate) entry: &'protocol str,
    pub(crate) request_path: &'protocol str,
    pub(crate) routes: &'protocol route_matcher::CompiledRouteIndex,
    pub(crate) skip_boundaries: bool,
}

enum Frame<'protocol, 'state> {
    Record {
        slot: usize,
        next: usize,
        matched: Option<(String, usize)>,
        in_entry_scope: bool,
        boundary_depth: usize,
    },
    ComponentEnd,
    Component(&'protocol str),
    Repeat {
        repeat: &'protocol WebUIFragmentFor,
        items: StateArrayRef<'state>,
        next: usize,
        in_entry_scope: bool,
    },
    IterationEnd(VisibleLoopScope),
    RepeatEnd {
        name: &'protocol str,
        owned: Option<ScopeEntry>,
        borrowed: Option<BorrowedScopeValue<'state>>,
    },
    RouteEnd {
        base: Cow<'protocol, str>,
        children: &'protocol [WebUiFragmentRoute],
    },
}

struct Selection<'protocol, 'state, 'index> {
    input: SelectionInput<'protocol, 'state, 'index>,
    frames: Vec<Frame<'protocol, 'state>>,
    scopes: Vec<Scope<'protocol, 'state>>,
    loops: Vec<LoopBinding<'protocol, 'state>>,
    active: LazySelection<'protocol>,
    base: Cow<'protocol, str>,
    children: &'protocol [WebUiFragmentRoute],
}

pub(crate) fn select<'protocol>(
    input: SelectionInput<'protocol, '_, '_>,
) -> Result<LazySelection<'protocol>> {
    let slot = input
        .render
        .index(input.entry)
        .ok_or_else(|| HandlerError::MissingFragment(input.entry.to_owned()))?;
    let entry_is_doc = input.index.is_entry_doc(slot);
    let record_flags = input.index.records[slot].flags;
    let has_entry_ifs = entry_is_doc && (record_flags & HAS_ENTRY_IF != 0);
    if (record_flags & HAS_LAZY == 0) && !has_entry_ifs {
        return Ok(LazySelection::default());
    }
    if record_flags & HAS_LAZY == 0 {
        return select_entry_ifs_only(&input, slot);
    }
    let mut selection = Selection {
        input,
        frames: Vec::with_capacity(16),
        scopes: vec![Scope::new(0)],
        loops: Vec::new(),
        active: LazySelection {
            lazy: HashSet::new(),
            entry_ifs: Vec::new(),
            has_entry_ifs,
        },
        base: Cow::Borrowed("/"),
        children: &[],
    };
    selection.enter_record(slot, entry_is_doc)?;
    let mut steps = 0;
    let mut entry_budget_exceeded = false;
    while let Some(frame) = selection.frames.pop() {
        steps += 1;
        if steps > MAX_PLAN_STEPS || selection.frames.len() > MAX_PLAN_DEPTH {
            if has_entry_ifs {
                entry_budget_exceeded = true;
                break;
            }
            return Err(selection_limit());
        }
        selection.advance(frame)?;
    }
    if !entry_budget_exceeded {
        return Ok(selection.active);
    }
    // Optional entry-`<if>` pruning exhausted the step budget in a protocol
    // that also has `<if lazy>` regions: re-run strictly for lazy regions
    // (preserving the hard limit on actual lazy selection) and conservatively
    // activate all prunable entry `<if>` branches so templates, state, and CSS
    // remain consistent.
    selection.frames.clear();
    selection.scopes.clear();
    selection.scopes.push(Scope::new(0));
    selection.loops.clear();
    selection.base = Cow::Borrowed("/");
    selection.children = &[];
    selection.active = LazySelection {
        lazy: HashSet::new(),
        entry_ifs: conservative_all_entry_ifs(&selection.input),
        has_entry_ifs: true,
    };
    selection.enter_record(slot, false)?;
    let mut lazy_steps = 0;
    while let Some(frame) = selection.frames.pop() {
        lazy_steps += 1;
        if lazy_steps > MAX_PLAN_STEPS || selection.frames.len() > MAX_PLAN_DEPTH {
            return Err(selection_limit());
        }
        selection.advance(frame)?;
    }
    Ok(selection.active)
}

fn conservative_all_entry_ifs<'protocol>(
    input: &SelectionInput<'protocol, '_, '_>,
) -> Vec<&'protocol str> {
    let mut ids = Vec::with_capacity(input.index.entry_if_ids().len());
    for id in input.index.entry_if_ids() {
        if let Some((key, _)) = input.protocol.fragments.get_key_value(id.as_ref()) {
            ids.push(key.as_str());
        }
    }
    ids
}

enum EntryFrame<'protocol, 'state> {
    Record {
        slot: usize,
        next: usize,
        boundary_depth: usize,
    },
    Repeat {
        target_slot: usize,
        item_name: &'protocol str,
        items: StateArrayRef<'state>,
        next: usize,
    },
    PopLoop,
}

struct EntrySelectState<'protocol, 'state> {
    frames: Vec<EntryFrame<'protocol, 'state>>,
    loops: Vec<LoopBinding<'protocol, 'state>>,
    scope: Scope<'protocol, 'state>,
    active: LazySelection<'protocol>,
}

/// Fast path when an entry document contains entry-only `<if>` directives and
/// zero `<if lazy>` regions: never allocates `Scope` maps or `HashSet`s and
/// never touches component or route records.
fn select_entry_ifs_only<'protocol, 'state>(
    input: &SelectionInput<'protocol, 'state, '_>,
    root_slot: usize,
) -> Result<LazySelection<'protocol>> {
    let mut state = EntrySelectState {
        frames: Vec::with_capacity(4),
        loops: Vec::new(),
        scope: Scope::new(0),
        active: LazySelection {
            lazy: HashSet::new(),
            entry_ifs: Vec::new(),
            has_entry_ifs: true,
        },
    };
    state.frames.push(EntryFrame::Record {
        slot: root_slot,
        next: 0,
        boundary_depth: 0,
    });
    let mut steps = 0usize;
    while let Some(frame) = state.frames.pop() {
        steps += 1;
        if steps > MAX_PLAN_STEPS || state.frames.len() > MAX_PLAN_DEPTH {
            // Entry-only pruning is an optimization: if an unusually large or
            // deeply nested entry loop exceeds the selector budget, fall back
            // to conservative inclusion (marking all prunable entry `<if>` IDs
            // active so templates, state, and detached CSS remain consistent).
            return Ok(LazySelection {
                lazy: HashSet::new(),
                entry_ifs: conservative_all_entry_ifs(input),
                has_entry_ifs: true,
            });
        }
        step_entry_frame(input, frame, &mut state)?;
    }
    Ok(state.active)
}

fn step_entry_frame<'protocol, 'state>(
    input: &SelectionInput<'protocol, 'state, '_>,
    frame: EntryFrame<'protocol, 'state>,
    state: &mut EntrySelectState<'protocol, 'state>,
) -> Result<()> {
    match frame {
        EntryFrame::PopLoop => {
            state.loops.pop();
            state.scope.visible.end = state.loops.len();
            Ok(())
        }
        EntryFrame::Repeat {
            target_slot,
            item_name,
            items,
            next,
        } => {
            let Some(item) = items.get(next) else {
                return Ok(());
            };
            state.frames.push(EntryFrame::Repeat {
                target_slot,
                item_name,
                items,
                next: next + 1,
            });
            state.frames.push(EntryFrame::PopLoop);
            state.loops.push(LoopBinding {
                name: item_name,
                value: item,
            });
            state.scope.visible.end = state.loops.len();
            state.frames.push(EntryFrame::Record {
                slot: target_slot,
                next: 0,
                boundary_depth: 0,
            });
            Ok(())
        }
        EntryFrame::Record {
            slot,
            next,
            boundary_depth,
        } => step_entry_record(input, (slot, next, boundary_depth), state),
    }
}

fn step_entry_record<'protocol, 'state>(
    input: &SelectionInput<'protocol, 'state, '_>,
    cursor: (usize, usize, usize),
    state: &mut EntrySelectState<'protocol, 'state>,
) -> Result<()> {
    let (slot, mut next, mut boundary_depth) = cursor;
    let step_slice = &input.index.records[slot].steps;
    let record = input.render.list(slot).ok_or_else(invalid_plan)?;
    while let Some(step) = step_slice.get(next) {
        next += 1;
        if input.skip_boundaries {
            match step {
                Step::BoundaryStart => {
                    // Stop speculative head evaluation at the first streaming
                    // suspension point so post-boundary `<for>`/`<if>` are not
                    // evaluated against incomplete pre-resume state.
                    state.frames.clear();
                    return Ok(());
                }
                Step::BoundaryEnd => {
                    boundary_depth = boundary_depth.saturating_sub(1);
                    continue;
                }
                _ if boundary_depth > 0 => continue,
                _ => {}
            }
        }
        match step {
            Step::Component { position, .. } => {
                if input.skip_boundaries {
                    if let Some(Fragment::Component(comp)) =
                        record.fragments[*position].fragment.as_ref()
                    {
                        if input
                            .protocol
                            .fragments
                            .get(&comp.fragment_id)
                            .is_some_and(|l| l.contains_boundary)
                        {
                            state.frames.clear();
                            return Ok(());
                        }
                    }
                }
            }
            Step::Condition(position) => {
                let Some(Fragment::IfCond(cond)) = record.fragments[*position].fragment.as_ref()
                else {
                    return Err(invalid_plan());
                };
                let expr = cond.condition.as_ref().ok_or_else(invalid_plan)?;
                let values = Values {
                    scope: &state.scope,
                    loops: &state.loops,
                    state: input.state,
                };
                if !values.condition(expr)? {
                    continue;
                }
                let target = input
                    .render
                    .index(&cond.fragment_id)
                    .ok_or_else(|| HandlerError::MissingFragment(cond.fragment_id.clone()))?;
                if input.index.is_entry_if(target) {
                    state.active.record_entry_if(cond.fragment_id.as_str());
                }
                if input.index.records[target].flags & HAS_ENTRY_IF != 0 {
                    state.frames.push(EntryFrame::Record {
                        slot,
                        next,
                        boundary_depth,
                    });
                    state.frames.push(EntryFrame::Record {
                        slot: target,
                        next: 0,
                        boundary_depth: 0,
                    });
                    return Ok(());
                }
                if input.skip_boundaries
                    && input
                        .protocol
                        .fragments
                        .get(&cond.fragment_id)
                        .is_some_and(|l| l.contains_boundary)
                {
                    state.frames.clear();
                    return Ok(());
                }
            }
            Step::Repeat(position) => {
                let Some(Fragment::ForLoop(repeat)) = record.fragments[*position].fragment.as_ref()
                else {
                    return Err(invalid_plan());
                };
                let target = input
                    .render
                    .index(&repeat.fragment_id)
                    .ok_or_else(|| HandlerError::MissingFragment(repeat.fragment_id.clone()))?;
                let target_has_entry_if = input.index.records[target].flags & HAS_ENTRY_IF != 0;
                let target_has_boundary = input.skip_boundaries
                    && input
                        .protocol
                        .fragments
                        .get(&repeat.fragment_id)
                        .is_some_and(|l| l.contains_boundary);
                if !target_has_entry_if && !target_has_boundary {
                    continue;
                }
                let values = Values {
                    scope: &state.scope,
                    loops: &state.loops,
                    state: input.state,
                };
                let items = values.collection(&repeat.collection)?;
                if !target_has_entry_if {
                    if !items.is_empty() {
                        state.frames.clear();
                        return Ok(());
                    }
                    continue;
                }
                state.frames.push(EntryFrame::Record {
                    slot,
                    next,
                    boundary_depth,
                });
                state.frames.push(EntryFrame::Repeat {
                    target_slot: target,
                    item_name: repeat.item.as_str(),
                    items,
                    next: 0,
                });
                return Ok(());
            }
            Step::Route(position) if input.skip_boundaries => {
                if let Some(Fragment::Route(route)) = record.fragments[*position].fragment.as_ref()
                {
                    if input.protocol.route_subtree_contains_boundary(route) {
                        state.frames.clear();
                        return Ok(());
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

impl<'protocol, 'state> Selection<'protocol, 'state, '_> {
    fn values(&self) -> Values<'_, 'protocol, 'state> {
        Values {
            scope: &self.scopes[self.scopes.len() - 1],
            loops: &self.loops,
            state: self.input.state,
        }
    }

    fn record(&self, slot: usize) -> Result<RenderFragmentList<'protocol>> {
        self.input
            .render
            .list(slot)
            .ok_or_else(|| HandlerError::Invariant("lazy selection lost a compiled record".into()))
    }

    fn target(&self, id: &str) -> Result<usize> {
        self.input
            .render
            .index(id)
            .ok_or_else(|| HandlerError::MissingFragment(id.to_owned()))
    }

    fn relevant(&self, slot: usize, in_entry_scope: bool) -> bool {
        self.input
            .index
            .relevant_in_scope(slot, !self.children.is_empty(), in_entry_scope)
    }

    fn enter_record(&mut self, slot: usize, in_entry_scope: bool) -> Result<()> {
        if !self.relevant(slot, in_entry_scope) {
            return Ok(());
        }
        let record = self.record(slot)?;
        let matched = if record.has_routes {
            route_renderer::find_best_route_match(
                record.fragments,
                self.input.request_path,
                &self.base,
                self.input.routes,
            )
            .map(|(name, matched)| (name, matched.consumed_segments))
        } else {
            None
        };
        self.frames.push(Frame::Record {
            slot,
            next: 0,
            matched,
            in_entry_scope,
            boundary_depth: 0,
        });
        Ok(())
    }

    fn advance(&mut self, frame: Frame<'protocol, 'state>) -> Result<()> {
        match frame {
            Frame::Record {
                slot,
                next,
                matched,
                in_entry_scope,
                boundary_depth,
            } => {
                let Some(step) = self.input.index.records[slot].steps.get(next).cloned() else {
                    return Ok(());
                };
                if self.input.skip_boundaries {
                    match step {
                        Step::BoundaryStart => {
                            if in_entry_scope {
                                self.frames.clear();
                                return Ok(());
                            }
                            self.frames.push(Frame::Record {
                                slot,
                                next: next + 1,
                                matched,
                                in_entry_scope,
                                boundary_depth: boundary_depth + 1,
                            });
                            return Ok(());
                        }
                        Step::BoundaryEnd => {
                            self.frames.push(Frame::Record {
                                slot,
                                next: next + 1,
                                matched,
                                in_entry_scope,
                                boundary_depth: boundary_depth.saturating_sub(1),
                            });
                            return Ok(());
                        }
                        _ if boundary_depth > 0 => {
                            self.frames.push(Frame::Record {
                                slot,
                                next: next + 1,
                                matched,
                                in_entry_scope,
                                boundary_depth,
                            });
                            return Ok(());
                        }
                        _ => {}
                    }
                } else if matches!(step, Step::BoundaryStart | Step::BoundaryEnd) {
                    self.frames.push(Frame::Record {
                        slot,
                        next: next + 1,
                        matched,
                        in_entry_scope,
                        boundary_depth,
                    });
                    return Ok(());
                }
                let consumed = match (&step, &matched) {
                    (Step::Route(position), Some((name, consumed))) => {
                        match self.record(slot)?.fragments[*position].fragment.as_ref() {
                            Some(Fragment::Route(route)) if route.fragment_id == *name => {
                                Some(*consumed)
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                };
                self.frames.push(Frame::Record {
                    slot,
                    next: next + 1,
                    matched,
                    in_entry_scope,
                    boundary_depth,
                });
                self.step(slot, step, consumed, in_entry_scope)
            }
            Frame::ComponentEnd => {
                self.scopes.pop();
                Ok(())
            }
            Frame::Component(id) => self.component(self.target(id)?, Scope::new(self.loops.len())),
            Frame::Repeat {
                repeat,
                items,
                next,
                in_entry_scope,
            } => self.repeat(repeat, items, next, in_entry_scope),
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
        slot: usize,
        step: Step,
        consumed: Option<usize>,
        in_entry_scope: bool,
    ) -> Result<()> {
        let record = self.record(slot)?;
        match step {
            Step::Component {
                position,
                attributes,
            } => {
                let Some(Fragment::Component(component)) =
                    record.fragments[position].fragment.as_ref()
                else {
                    return Err(invalid_plan());
                };
                let target = self.target(&component.fragment_id)?;
                if in_entry_scope
                    && self.input.skip_boundaries
                    && self
                        .input
                        .protocol
                        .fragments
                        .get(&component.fragment_id)
                        .is_some_and(|l| l.contains_boundary)
                {
                    self.frames.clear();
                    return Ok(());
                }
                if !self.relevant(target, false) {
                    return Ok(());
                }
                let mut scope = Scope::new(self.loops.len());
                for position in attributes {
                    if let Some(Fragment::Attribute(attribute)) =
                        record.fragments[position].fragment.as_ref()
                    {
                        if let Some(name) = record.component_attr_name(position) {
                            self.values().attribute(
                                attribute,
                                name,
                                self.input.protocol,
                                &mut scope,
                            )?;
                        }
                    }
                }
                self.component(target, scope)
            }
            Step::Condition(position) => {
                let fragment = record.fragments[position].fragment.as_ref();
                let (condition, lazy) = match fragment {
                    Some(Fragment::IfCond(condition)) => (condition, condition.lazy),
                    _ => return Err(invalid_plan()),
                };
                let target = self.target(&condition.fragment_id)?;
                let is_entry_if = in_entry_scope && !lazy && self.input.index.is_entry_if(target);
                let target_has_boundary = in_entry_scope
                    && !lazy
                    && self.input.skip_boundaries
                    && self
                        .input
                        .protocol
                        .fragments
                        .get(&condition.fragment_id)
                        .is_some_and(|l| l.contains_boundary);
                let relevant = self.relevant(target, in_entry_scope);
                if !lazy && !is_entry_if && !relevant && !target_has_boundary {
                    return Ok(());
                }
                let expression = condition.condition.as_ref().ok_or_else(invalid_plan)?;
                if self.values().condition(expression)? {
                    if lazy {
                        self.active.lazy.insert(condition.fragment_id.as_str());
                    } else if is_entry_if {
                        self.active.record_entry_if(condition.fragment_id.as_str());
                    }
                    if relevant {
                        self.enter_record(target, in_entry_scope)?;
                    } else if target_has_boundary {
                        self.frames.clear();
                    }
                }
                Ok(())
            }
            Step::Repeat(position) => {
                let Some(Fragment::ForLoop(repeat)) = record.fragments[position].fragment.as_ref()
                else {
                    return Err(invalid_plan());
                };
                let target = self.target(&repeat.fragment_id)?;
                let relevant = self.relevant(target, in_entry_scope);
                let target_has_boundary = in_entry_scope
                    && self.input.skip_boundaries
                    && self
                        .input
                        .protocol
                        .fragments
                        .get(&repeat.fragment_id)
                        .is_some_and(|l| l.contains_boundary);
                if !relevant && !target_has_boundary {
                    return Ok(());
                }
                let items = self.values().collection(&repeat.collection)?;
                if !relevant {
                    if !items.is_empty() {
                        self.frames.clear();
                    }
                    return Ok(());
                }
                let last = self.scopes.len() - 1;
                let owned = self.scopes[last].owned.remove(repeat.item.as_str());
                let borrowed = self.scopes[last].borrowed.remove(&repeat.item);
                self.frames.push(Frame::RepeatEnd {
                    name: &repeat.item,
                    owned,
                    borrowed,
                });
                self.frames.push(Frame::Repeat {
                    repeat,
                    items,
                    next: 0,
                    in_entry_scope,
                });
                Ok(())
            }
            Step::Route(position) => {
                let Some(Fragment::Route(route)) = record.fragments[position].fragment.as_ref()
                else {
                    return Err(invalid_plan());
                };
                if let Some(consumed) = consumed {
                    if in_entry_scope
                        && self.input.skip_boundaries
                        && self.input.protocol.route_subtree_contains_boundary(route)
                    {
                        self.frames.clear();
                        return Ok(());
                    }
                    self.route(route, consumed)?;
                }
                Ok(())
            }
            Step::Outlet => self.outlet(),
            Step::BoundaryStart | Step::BoundaryEnd => Ok(()),
        }
    }

    fn component(&mut self, slot: usize, scope: Scope<'protocol, 'state>) -> Result<()> {
        if !self.relevant(slot, false) {
            return Ok(());
        }
        self.scopes.push(scope);
        self.frames.push(Frame::ComponentEnd);
        self.enter_record(slot, false)
    }

    fn repeat(
        &mut self,
        repeat: &'protocol WebUIFragmentFor,
        items: StateArrayRef<'state>,
        next: usize,
        in_entry_scope: bool,
    ) -> Result<()> {
        let Some(item) = items.get(next) else {
            return Ok(());
        };
        self.frames.push(Frame::Repeat {
            repeat,
            items,
            next: next + 1,
            in_entry_scope,
        });
        let last = self.scopes.len() - 1;
        self.frames
            .push(Frame::IterationEnd(self.scopes[last].visible));
        self.loops.push(LoopBinding {
            name: &repeat.item,
            value: item,
        });
        self.scopes[last].visible.end = self.loops.len();
        self.enter_record(self.target(&repeat.fragment_id)?, in_entry_scope)
    }

    fn route(&mut self, route: &'protocol WebUiFragmentRoute, consumed: usize) -> Result<()> {
        let base = std::mem::replace(
            &mut self.base,
            Cow::Owned(route_matcher::compute_route_base(
                self.input.request_path,
                consumed,
            )),
        );
        let children = std::mem::replace(&mut self.children, &route.children);
        self.frames.push(Frame::RouteEnd { base, children });
        if !route.fragment_id.is_empty() {
            self.frames.push(Frame::Component(&route.fragment_id));
        }
        if !route.content_fragment_id.is_empty() {
            self.enter_record(self.target(&route.content_fragment_id)?, false)?;
        }
        Ok(())
    }

    fn outlet(&mut self) -> Result<()> {
        let children = std::mem::take(&mut self.children);
        let segments = route_matcher::split_request_path(self.input.request_path);
        let mut best = None;
        for route in children {
            if let Some(matched) = route_matcher::match_route_indexed_with_segments(
                self.input.routes,
                &route.path,
                &self.base,
                &segments,
                route.exact,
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
            self.route(route, matched.consumed_segments)?;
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
