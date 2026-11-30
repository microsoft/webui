// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use super::*;
use oxc::ast::ast::PropertyKind;

pub(super) fn inert_initializer(expression: &Expression<'_>) -> bool {
    let mut pending = Vec::new();
    let mut next = Some(expression);
    while let Some(expression) = next {
        match expression.get_inner_expression() {
            expression if expression.is_literal() => {}
            Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_) => {}
            Expression::ObjectExpression(object) => {
                for property in &object.properties {
                    let ObjectPropertyKind::ObjectProperty(property) = property else {
                        return false;
                    };
                    if property.computed
                        || property.kind != PropertyKind::Init
                        || property
                            .key
                            .static_name()
                            .is_none_or(|name| name == "__proto__")
                    {
                        return false;
                    }
                    pending.push(&property.value);
                }
            }
            _ => return false,
        }
        next = pending.pop();
    }
    true
}

pub(super) fn collect(
    node: AstKind<'_>,
    id: NodeId,
    semantic: &Semantic<'_>,
    result: &mut Analysis,
) {
    let nodes = semantic.nodes();
    if let Some(member) = node.as_member_expression_kind() {
        if member.static_property_name().and_then(|name| name.as_str()) == Some("define")
            && !matches!(nodes.parent_kind(id), AstKind::CallExpression(call)
                if call.callee.node_id() == id && matches!(node, AstKind::StaticMemberExpression(_)))
        {
            result.unproven_define = true;
        }
    }
    let symbol = match node {
        AstKind::IdentifierReference(reference) => reference_symbol(reference, semantic),
        AstKind::StaticMemberExpression(member) => match member.object.get_inner_expression() {
            Expression::Identifier(reference) => reference_symbol(reference, semantic),
            _ => None,
        },
        _ => None,
    };
    let Some(symbol) = symbol else { return };
    let scoping = semantic.scoping();
    let flags = scoping.symbol_flags(symbol);
    let might_alias_import = flags.is_const_variable()
        && matches!(nodes.kind(scoping.symbol_declaration(symbol)), AstKind::VariableDeclarator(variable)
            if matches!(variable.init.as_ref().map(Expression::get_inner_expression),
                Some(Expression::Identifier(_) | Expression::StaticMemberExpression(_))));
    if flags.is_import() || might_alias_import {
        if let Some(reference) = runtime_reference(id, semantic) {
            result.runtime_references.push(reference);
        }
    }
}

pub(super) fn inert_factory_argument(argument: &Argument<'_>, semantic: &Semantic<'_>) -> bool {
    decorators::literal_argument(argument)
        || argument.as_expression().is_some_and(|expression| {
            match expression.get_inner_expression() {
                Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_) => true,
                Expression::Identifier(reference) => {
                    reference_symbol(reference, semantic).is_some()
                }
                _ => false,
            }
        })
}

fn runtime_reference(value: NodeId, semantic: &Semantic<'_>) -> Option<RuntimeReference> {
    let nodes = semantic.nodes();
    let mut id = value;
    let mut decorator_call = false;
    loop {
        let parent = nodes.parent_id(id);
        match nodes.kind(parent) {
            AstKind::ParenthesizedExpression(_)
            | AstKind::TSAsExpression(_)
            | AstKind::TSSatisfiesExpression(_)
            | AstKind::TSNonNullExpression(_)
            | AstKind::TSInstantiationExpression(_)
            | AstKind::TSTypeAssertion(_) => id = parent,
            AstKind::CallExpression(call) if !decorator_call && call.callee.node_id() == id => {
                decorator_call = true;
                id = parent;
            }
            AstKind::Decorator(_) => return None,
            AstKind::StaticMemberExpression(member) if member.object.node_id() == id => {
                return Some(RuntimeReference {
                    value,
                    static_receiver: !decorator_call,
                });
            }
            AstKind::VariableDeclarator(variable)
                if !decorator_call
                    && variable
                        .id
                        .get_binding_identifier()
                        .is_some_and(|identifier| {
                            identifier.symbol_id.get().is_some_and(|symbol| {
                                let scoping = semantic.scoping();
                                scoping.symbol_flags(symbol).is_const_variable()
                                    && !scoping.symbol_is_mutated(symbol)
                            })
                        }) =>
            {
                return None;
            }
            AstKind::ExportSpecifier(_) | AstKind::ExportDefaultDeclaration(_)
                if !decorator_call =>
            {
                return None;
            }
            _ => {
                return Some(RuntimeReference {
                    value,
                    static_receiver: false,
                })
            }
        }
    }
}
