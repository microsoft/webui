// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use crate::{
    decode_attribute_op, evaluate_condition_from_sources, render_template_attr_from_sources,
    resolve_borrowed_collection, resolve_state_backed_value, resolve_value_from_sources,
    BorrowedScope, BorrowedScopeValue, DecodedAttributeOp, HandlerError, LocalValueSources,
    LoopBinding, Result, ScopeEntry, ScopeMap, ScopeView, TemplateAttrEnv, VisibleLoopScope,
};
use webui_protocol::compact::{ATTR_FLAG_COMPLEX, ATTR_FLAG_RAW_VALUE, ATTR_FLAG_SKIP};
use webui_protocol::{CompactBodyBlock, CompactOp, CompactProtocol, CondId, FragId};
use webui_state::{OwnedValue, StateArrayRef, StateRef};

pub(super) struct Scope<'protocol, 'state> {
    pub(super) owned: ScopeMap,
    pub(super) borrowed: BorrowedScope<'protocol, 'state>,
    pub(super) visible: VisibleLoopScope,
}

impl Scope<'_, '_> {
    pub(super) fn new(loop_depth: usize) -> Self {
        Self {
            owned: ScopeMap::default(),
            borrowed: BorrowedScope::default(),
            visible: VisibleLoopScope {
                start: loop_depth,
                end: loop_depth,
            },
        }
    }
}

pub(super) struct Values<'context, 'protocol, 'state> {
    pub(super) scope: &'context Scope<'protocol, 'state>,
    pub(super) loops: &'context [LoopBinding<'protocol, 'state>],
    pub(super) state: StateRef<'state>,
    pub(super) locale_pack: Option<&'state crate::PreparedLocalePack>,
}

impl<'context, 'protocol, 'state> Values<'context, 'protocol, 'state> {
    fn locals(&self) -> LocalValueSources<'_, 'protocol, 'state> {
        LocalValueSources {
            owned: &self.scope.owned,
            borrowed: &self.scope.borrowed,
        }
    }

    fn scope_view(&self) -> ScopeView<'_, 'protocol, 'state> {
        ScopeView {
            loop_vars: self.loops,
            visible_loop_scope: self.scope.visible,
            locals: self.locals(),
            state: self.state,
        }
    }

    fn resolve(&self, path: &str) -> Option<StateRef<'_>> {
        resolve_value_from_sources(
            path,
            self.loops,
            self.scope.visible,
            self.locals(),
            self.state,
        )
    }

    pub(super) fn condition(&self, body: &CompactBodyBlock, cond: CondId) -> Result<bool> {
        evaluate_condition_from_sources(body, cond, self.scope_view())
    }

    pub(super) fn collection(&self, path: &str) -> Result<StateArrayRef<'state>> {
        if let Some(items) = resolve_borrowed_collection(
            path,
            self.loops,
            self.scope.visible,
            self.locals(),
            self.state,
        ) {
            return Ok(items);
        }
        match self.resolve(path) {
            None => Ok(StateArrayRef::empty()),
            Some(_) => Err(non_array_collection(path)),
        }
    }

    pub(super) fn attribute_op(
        &self,
        source: (
            &'protocol CompactProtocol,
            &'protocol CompactBodyBlock,
            CompactOp,
        ),
        #[cfg(feature = "shards")] resident: Option<
            &'protocol crate::shards::store::ResidentSnapshot,
        >,
        target: &mut Scope<'protocol, 'state>,
    ) -> Result<()> {
        let (protocol, body, op) = source;
        let Some(DecodedAttributeOp {
            name_id: raw_name,
            value_id,
            template_slot,
            cond_id,
            flags,
        }) = decode_attribute_op(body, op)
        else {
            return Ok(());
        };
        if (flags & ATTR_FLAG_SKIP) != 0 {
            return Ok(());
        }
        let raw_name_str = body.str(raw_name);
        let complex_double_colon = cond_id.is_none()
            && template_slot.is_none()
            && (flags & ATTR_FLAG_RAW_VALUE) == 0
            && (flags & ATTR_FLAG_COMPLEX) != 0
            && !body.str(value_id).is_empty()
            && raw_name_str.starts_with("::");
        let prop_cow: std::borrow::Cow<'protocol, str> = if complex_double_colon {
            std::borrow::Cow::Owned(webui_protocol::attrs::attribute_to_camel(
                raw_name_str.trim_prefix(':').trim_prefix(':'),
            ))
        } else {
            std::borrow::Cow::Borrowed(body.prop_name(raw_name))
        };
        let value_str = body.str(value_id);
        let owned = if !cond_id.is_none() {
            Some(OwnedValue::Bool(self.condition(body, cond_id)?))
        } else if !template_slot.is_none() {
            #[cfg(feature = "shards")]
            let rendered = self.template_attribute(protocol, resident, template_slot)?;
            #[cfg(not(feature = "shards"))]
            let rendered = self.template_attribute(protocol, template_slot)?;
            match rendered {
                Some(text) => Some(OwnedValue::from(text)),
                None => {
                    record_absent_prop(target, prop_cow);
                    return Ok(());
                }
            }
        } else if (flags & ATTR_FLAG_RAW_VALUE) != 0 {
            Some(OwnedValue::from(value_str))
        } else if value_str.is_empty() {
            None
        } else if let Some(value) = resolve_state_backed_value(
            value_str,
            self.loops,
            self.scope.visible,
            self.locals(),
            self.state,
        ) {
            match prop_cow {
                std::borrow::Cow::Borrowed(name) => {
                    target.owned.remove(name);
                    target
                        .borrowed
                        .insert(name, BorrowedScopeValue::Present(value));
                }
                std::borrow::Cow::Owned(name) => {
                    target.borrowed.remove(&name);
                    target
                        .owned
                        .insert(name, ScopeEntry::Present(value.to_owned_value()));
                }
            }
            return Ok(());
        } else if let Some(value) = self.resolve(value_str) {
            Some(value.to_owned_value())
        } else {
            record_absent_prop(target, prop_cow);
            return Ok(());
        };
        if let Some(value) = owned {
            target.borrowed.remove(prop_cow.as_ref());
            target
                .owned
                .insert(prop_cow.into_owned(), ScopeEntry::Present(value));
        }
        Ok(())
    }

    fn template_attribute(
        &self,
        protocol: &CompactProtocol,
        #[cfg(feature = "shards")] resident: Option<&crate::shards::store::ResidentSnapshot>,
        slot: FragId,
    ) -> Result<Option<String>> {
        render_template_attr_from_sources(
            TemplateAttrEnv {
                protocol,
                #[cfg(feature = "shards")]
                resident,
                locale_pack: self.locale_pack,
            },
            slot,
            self.scope_view(),
            None,
            true,
        )
    }
}

fn record_absent_prop<'protocol, 'state>(
    target: &mut Scope<'protocol, 'state>,
    prop: std::borrow::Cow<'protocol, str>,
) {
    match prop {
        std::borrow::Cow::Borrowed(name) => {
            target.owned.remove(name);
            target.borrowed.insert(name, BorrowedScopeValue::Absent);
        }
        std::borrow::Cow::Owned(name) => {
            target.borrowed.remove(&name);
            target.owned.insert(name, ScopeEntry::Absent);
        }
    }
}

#[cold]
#[inline(never)]
fn non_array_collection(path: &str) -> HandlerError {
    HandlerError::TypeError(format!("Collection '{path}' is not a state-backed array"))
}
