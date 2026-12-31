// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use crate::{
    format_plain_json_scalar, resolve_borrowed_collection, resolve_state_backed_value,
    resolve_value_from_sources, BorrowedScope, BorrowedScopeValue, HandlerError, LocalValueSources,
    LoopBinding, Result, ScalarBuffer, ScopeEntry, ScopeMap, VisibleLoopScope,
};
use webui_expressions::{evaluate_bytecode_with_state_resolver, ExpressionError};
use webui_protocol::compact::{
    ATTR_FLAG_COMPLEX, ATTR_FLAG_RAW_VALUE, ATTR_FLAG_SKIP, ATTR_KIND_COND, ATTR_KIND_MASK,
    ATTR_KIND_TEMPLATE, ATTR_KIND_VALUE,
};
use webui_protocol::{CompactBodyBlock, CompactOp, CompactProtocol, CondId, FragId, StrId};
use webui_state::{write_state_ref_json, OwnedValue, StateArrayRef, StateKind, StateRef};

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
    pub(super) i18n_pack_source: Option<StateRef<'state>>,
}

impl<'context, 'protocol, 'state> Values<'context, 'protocol, 'state> {
    fn locals(&self) -> LocalValueSources<'_, 'protocol, 'state> {
        LocalValueSources {
            owned: &self.scope.owned,
            borrowed: &self.scope.borrowed,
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
        let Some(tape) = body.cond_slice(cond) else {
            return Err(HandlerError::Evaluation(
                "Empty condition expression".to_owned(),
            ));
        };
        match evaluate_bytecode_with_state_resolver(tape, &body.strings, |path| self.resolve(path))
        {
            Ok(value) => Ok(value),
            Err(ExpressionError::MissingValue(_)) => Ok(false),
            Err(error) => Err(HandlerError::Evaluation(error.to_string())),
        }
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
        let (raw_name, value_id, template_slot, cond_id, flags) = match op {
            CompactOp::Attribute {
                name,
                operand,
                flags,
            } => {
                let (v, t, c) = match flags & ATTR_KIND_MASK {
                    ATTR_KIND_VALUE => (StrId(operand), FragId::NONE, CondId::NONE),
                    ATTR_KIND_TEMPLATE => (StrId::EMPTY, FragId(operand), CondId::NONE),
                    ATTR_KIND_COND => (StrId::EMPTY, FragId::NONE, CondId(operand)),
                    _ => (StrId::EMPTY, FragId::NONE, CondId::NONE),
                };
                (name, v, t, c, flags)
            }
            CompactOp::AttributeExt(idx) => {
                let Some(&ext) = body.attr_ext.get(idx as usize) else {
                    return Ok(());
                };
                (ext.name, ext.value, ext.template, ext.cond, ext.flags)
            }
            _ => return Ok(()),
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
        #[cfg(feature = "shards")]
        let resolved = crate::resolve_slot_body(protocol, resident, slot)?;
        #[cfg(not(feature = "shards"))]
        let resolved = crate::resolve_slot_body(protocol, slot)?;
        let Some((tpl_body, local_slot)) = resolved else {
            #[cfg(feature = "shards")]
            let name = crate::resolve_slot_name(protocol, resident, slot);
            #[cfg(not(feature = "shards"))]
            let name = crate::resolve_slot_name(protocol, slot);
            return Err(HandlerError::MissingFragment(name.unwrap_or("").to_owned()));
        };
        let ops = tpl_body.slot_ops(local_slot);
        let mut value = String::with_capacity(crate::template_attr_capacity_body(tpl_body, ops));
        for &op in ops {
            match op {
                CompactOp::Raw(id) => value.push_str(tpl_body.str(id)),
                CompactOp::Signal { value: id, .. } => {
                    if let Some(resolved) = self.resolve(tpl_body.str(id)) {
                        match resolved.kind() {
                            StateKind::Str(text) => value.push_str(text),
                            _ => {
                                let mut scratch = ScalarBuffer::new();
                                if let Some(text) = format_plain_json_scalar(&mut scratch, resolved)
                                {
                                    value.push_str(text);
                                } else {
                                    let mut buf = Vec::new();
                                    write_state_ref_json(&mut buf, resolved);
                                    if let Ok(serialized) = std::str::from_utf8(&buf) {
                                        value.push_str(serialized);
                                    }
                                }
                            }
                        }
                    }
                }
                CompactOp::Message(msg_idx) => {
                    // Speculative lazy CSS selection runs before streaming
                    // boundaries resume and during partial navigation without a
                    // locale pack; defer unresolved messages to authoritative SSR.
                    let source = self
                        .i18n_pack_source
                        .or_else(|| crate::i18n::ResolvedLocalePack::source(self.state));
                    if source.is_none_or(StateRef::is_null) {
                        return Ok(None);
                    }
                    let pack =
                        crate::i18n::ResolvedLocalePack::resolve_pack(source, &protocol.build_id)?;
                    if pack.pending_count(tpl_body, msg_idx, |path| self.resolve(path).is_none())? {
                        return Ok(None);
                    }
                    pack.render_compact(
                        tpl_body,
                        msg_idx,
                        |path| self.resolve(path),
                        &mut crate::i18n::RawStringSink(&mut value),
                    )?;
                }
                _ => {}
            }
        }
        Ok(Some(value))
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
