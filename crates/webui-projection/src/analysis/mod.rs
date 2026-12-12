// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

mod classes;
mod decorators;
mod effects;
use classes::{class_binding, function_binding};
pub(super) use decorators::Effect as DecoratorEffect;

use std::collections::HashMap;

use oxc::allocator::Allocator;
use oxc::ast::{ast::*, AstKind};
use oxc::parser::Parser;
use oxc::semantic::{Semantic, SemanticBuilder};
use oxc::span::SourceType;
use oxc::syntax::{node::NodeId, symbol::SymbolId};

use crate::{diagnostic, ProjectionDiagnostic};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AttrOptionsProof {
    /// Non-boolean `@attr` with optional explicit lowercase HTML attribute name.
    String { attribute: Option<String> },
    /// Boolean `@attr({ mode: 'boolean' })` or non-static options (never deduplicate).
    UnprovenOrBoolean,
}

#[derive(Debug)]
pub(super) enum Value {
    Symbol(SymbolId),
    Global,
    Member(NodeId, String),
    Call {
        callee: NodeId,
        arguments: Vec<NodeId>,
        valid: bool,
        literal_arguments: bool,
        static_options: bool,
        attr_options: AttrOptionsProof,
    },
    Class,
    NeutralDecorator(DecoratorEffect),
    Alias(NodeId),
    Other,
}

#[derive(Debug)]
pub(super) enum Binding {
    Import {
        specifier: String,
        name: Option<String>,
    },
    Value(NodeId),
    Factory(Factory),
    Mutable,
    Other,
}

#[derive(Debug)]
pub(super) enum Export {
    Symbol(SymbolId),
    Value(NodeId),
    Forward {
        specifier: String,
        name: Option<String>,
    },
}

#[derive(Debug)]
pub(super) struct Factory {
    pub parameters: Vec<SymbolId>,
    pub class: NodeId,
}

#[derive(Debug)]
pub(super) struct Property {
    pub name: Option<String>,
    pub decorators: Vec<NodeId>,
}

#[derive(Debug)]
pub(super) struct Class {
    pub base: Option<NodeId>,
    pub properties: Vec<Property>,
    pub method_decorators: Vec<NodeId>,
    pub valid_factory: bool,
    pub source_identity_preserved: bool,
}

#[derive(Clone, Debug)]
pub(super) struct Definition {
    pub class: NodeId,
    pub tag: Option<String>,
    pub arguments_valid: bool,
    pub top_level: bool,
}

#[derive(Debug, Default)]
pub(super) struct Analysis {
    pub bindings: HashMap<SymbolId, Binding>,
    pub exports: HashMap<String, Export>,
    pub stars: Vec<String>,
    pub values: HashMap<NodeId, Value>,
    pub classes: HashMap<NodeId, Class>,
    pub definitions: Vec<Definition>,
    pub unproven_define: bool,
    pub runtime_references: Vec<RuntimeReference>,
    pub inert_arguments: std::collections::HashSet<NodeId>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct RuntimeReference {
    pub value: NodeId,
    pub static_receiver: bool,
}

pub(super) fn supported(module: &str) -> bool {
    matches!(
        std::path::Path::new(module)
            .extension()
            .and_then(|extension| extension.to_str()),
        Some("ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs")
    )
}

pub(super) fn parse(
    module: &str,
    source: &str,
    syntax: Option<crate::ScriptSyntax>,
    source_only: bool,
) -> Result<Analysis, ProjectionDiagnostic> {
    let allocator = Allocator::default();
    let inferred = SourceType::from_path(module).unwrap_or_default();
    let source_type = syntax.map_or(inferred, |syntax| {
        inferred
            .with_typescript(matches!(
                syntax,
                crate::ScriptSyntax::Ts | crate::ScriptSyntax::Tsx
            ))
            .with_javascript(matches!(
                syntax,
                crate::ScriptSyntax::Js | crate::ScriptSyntax::Jsx
            ))
            .with_jsx(matches!(
                syntax,
                crate::ScriptSyntax::Jsx | crate::ScriptSyntax::Tsx
            ))
    });
    let parsed = Parser::new(&allocator, source, source_type).parse();
    if !parsed.diagnostics.is_empty() {
        return Err(diagnostic(
            module,
            "PROJ-C001",
            format!(
                "Fix invalid TypeScript/JavaScript syntax: {:?}",
                parsed.diagnostics
            ),
        ));
    }
    let built = SemanticBuilder::new()
        .with_build_nodes(true)
        .build(&parsed.program);
    if !built.diagnostics.is_empty() {
        return Err(diagnostic(
            module,
            "PROJ-C001",
            format!(
                "Fix invalid TypeScript/JavaScript bindings: {:?}",
                built.diagnostics
            ),
        ));
    }
    let semantic = built.semantic;
    let mut result = Analysis::default();
    let mut decorators = (source_only
        && !semantic.scoping().root_scope_flags().contains_direct_eval())
    .then(|| decorators::Proof::new(&semantic));
    for node in semantic.nodes().iter() {
        let value = value(node.kind(), &semantic, decorators.as_mut());
        if !matches!(value, Value::Other) {
            result.values.insert(node.id(), value);
        }
        if source_only {
            effects::collect(node.kind(), node.id(), &semantic, &mut result);
        }
        match node.kind() {
            AstKind::ImportDeclaration(import) => {
                imports(import, &mut result).ok_or_else(|| {
                    diagnostic(
                        module,
                        "PROJ-C001",
                        "Module specifiers must be valid UTF-8 strings.",
                    )
                })?
            }
            AstKind::VariableDeclarator(variable) => {
                variable_binding(variable, &semantic, &mut result)
            }
            AstKind::Class(class) => class_binding(class, &semantic, &mut result),
            AstKind::Function(function) => function_binding(function, &semantic, &mut result),
            AstKind::CallExpression(call) => {
                if source_only && call.arguments.len() > 1 {
                    result.inert_arguments.extend(
                        call.arguments
                            .iter()
                            .filter(|arg| effects::inert_factory_argument(arg, &semantic))
                            .map(Argument::node_id),
                    );
                }
                definition(call, &semantic, &mut result);
            }
            AstKind::ExportDeclaration(export) => {
                declaration_exports(&export.declaration, &mut result)
            }
            AstKind::ExportNamedDeclaration(export) => {
                for specifier in &export.specifiers {
                    if let ModuleExportName::IdentifierReference(local) = &specifier.local {
                        if let Some(symbol) = reference_symbol(local, &semantic) {
                            result.exports.insert(
                                specifier.exported.name().to_string(),
                                Export::Symbol(symbol),
                            );
                        }
                    }
                }
            }
            AstKind::ExportFromDeclaration(export) => {
                for specifier in &export.specifiers {
                    result.exports.insert(
                        specifier.exported.name().to_string(),
                        Export::Forward {
                            specifier: export
                                .source
                                .value
                                .as_str()
                                .ok_or_else(|| {
                                    diagnostic(
                                        module,
                                        "PROJ-C001",
                                        "Module specifiers must be valid UTF-8 strings.",
                                    )
                                })?
                                .to_owned(),
                            name: Some(specifier.local.name().to_string()),
                        },
                    );
                }
            }
            AstKind::ExportAllDeclaration(export) => {
                let specifier = export
                    .source
                    .value
                    .as_str()
                    .ok_or_else(|| {
                        diagnostic(
                            module,
                            "PROJ-C001",
                            "Module specifiers must be valid UTF-8 strings.",
                        )
                    })?
                    .to_owned();
                if let Some(name) = &export.exported {
                    result.exports.insert(
                        name.name().to_string(),
                        Export::Forward {
                            specifier,
                            name: None,
                        },
                    );
                } else {
                    result.stars.push(specifier);
                }
            }
            AstKind::ExportDefaultDeclaration(export) => {
                let id = match &export.declaration {
                    ExportDefaultDeclarationKind::ClassDeclaration(class) => {
                        Some(class.node_id.get())
                    }
                    ExportDefaultDeclarationKind::FunctionDeclaration(function) => {
                        Some(function.node_id.get())
                    }
                    other => other.as_expression().map(Expression::node_id),
                };
                if let Some(id) = id {
                    result.exports.insert("default".into(), Export::Value(id));
                }
            }
            _ => {}
        }
    }
    Ok(result)
}

fn reference_symbol(
    reference: &IdentifierReference<'_>,
    semantic: &Semantic<'_>,
) -> Option<SymbolId> {
    reference
        .reference_id
        .get()
        .and_then(|id| semantic.scoping().get_reference(id).symbol_id())
}

fn value<'a>(
    kind: AstKind<'a>,
    semantic: &Semantic<'a>,
    decorators: Option<&mut decorators::Proof<'_, 'a>>,
) -> Value {
    match kind {
        AstKind::IdentifierReference(reference) => {
            reference_symbol(reference, semantic).map_or(Value::Global, Value::Symbol)
        }
        AstKind::StaticMemberExpression(member) => {
            Value::Member(member.object.node_id(), member.property.name.to_string())
        }
        AstKind::CallExpression(call) => Value::Call {
            callee: call.callee.node_id(),
            arguments: call.arguments.iter().map(Argument::node_id).collect(),
            valid: !call.optional
                && !call
                    .arguments
                    .iter()
                    .any(|arg| matches!(arg, Argument::SpreadElement(_))),
            literal_arguments: decorators.is_some()
                && call.arguments.iter().all(decorators::literal_argument),
            static_options: decorators.is_some()
                && matches!(
                    semantic.nodes().parent_kind(call.node_id.get()),
                    AstKind::Decorator(_)
                )
                && call
                    .arguments
                    .iter()
                    .all(|arg| arg.as_expression().is_some_and(effects::inert_initializer)),
            attr_options: extract_attr_options(call, semantic),
        },
        AstKind::Class(_) => Value::Class,
        AstKind::ParenthesizedExpression(node) => Value::Alias(node.expression.node_id()),
        AstKind::TSAsExpression(node) => Value::Alias(node.expression.node_id()),
        AstKind::TSSatisfiesExpression(node) => Value::Alias(node.expression.node_id()),
        AstKind::TSNonNullExpression(node) => Value::Alias(node.expression.node_id()),
        AstKind::TSInstantiationExpression(node) => Value::Alias(node.expression.node_id()),
        AstKind::TSTypeAssertion(node) => Value::Alias(node.expression.node_id()),
        _ => decorators
            .and_then(|proof| proof.classify(kind))
            .map_or(Value::Other, Value::NeutralDecorator),
    }
}

fn extract_attr_options(call: &CallExpression<'_>, semantic: &Semantic<'_>) -> AttrOptionsProof {
    if !matches!(
        semantic.nodes().parent_kind(call.node_id.get()),
        AstKind::Decorator(_)
    ) {
        return AttrOptionsProof::UnprovenOrBoolean;
    }
    if call.arguments.is_empty() {
        return AttrOptionsProof::String { attribute: None };
    }
    if call.arguments.len() != 1 {
        return AttrOptionsProof::UnprovenOrBoolean;
    }
    let Some(Expression::ObjectExpression(obj)) = call.arguments[0].as_expression() else {
        return AttrOptionsProof::UnprovenOrBoolean;
    };
    let mut attribute: Option<String> = None;
    for prop in &obj.properties {
        let ObjectPropertyKind::ObjectProperty(prop) = prop else {
            return AttrOptionsProof::UnprovenOrBoolean;
        };
        if prop.computed {
            return AttrOptionsProof::UnprovenOrBoolean;
        }
        let key = match &prop.key {
            PropertyKey::StaticIdentifier(id) => id.name.as_str(),
            PropertyKey::StringLiteral(s) => {
                let Some(value) = s.value.as_str() else {
                    return AttrOptionsProof::UnprovenOrBoolean;
                };
                value
            }
            _ => return AttrOptionsProof::UnprovenOrBoolean,
        };
        match key {
            "mode" => {
                let Expression::StringLiteral(val) = &prop.value else {
                    return AttrOptionsProof::UnprovenOrBoolean;
                };
                if val.value.as_str() != Some("string") {
                    return AttrOptionsProof::UnprovenOrBoolean;
                }
            }
            "attribute" => {
                let Expression::StringLiteral(val) = &prop.value else {
                    return AttrOptionsProof::UnprovenOrBoolean;
                };
                let Some(name) = val.value.as_str().filter(|s| !s.is_empty()) else {
                    return AttrOptionsProof::UnprovenOrBoolean;
                };
                attribute = Some(name.to_ascii_lowercase());
            }
            _ => {}
        }
    }
    AttrOptionsProof::String { attribute }
}

fn imports(import: &ImportDeclaration<'_>, result: &mut Analysis) -> Option<()> {
    let source = import.source.value.as_str()?;
    for specifier in import.specifiers.iter().flatten() {
        let (local, name) = match specifier {
            ImportDeclarationSpecifier::ImportSpecifier(specifier) => (
                &specifier.local,
                Some(specifier.imported.name().to_string()),
            ),
            ImportDeclarationSpecifier::ImportDefaultSpecifier(specifier) => {
                (&specifier.local, Some("default".into()))
            }
            ImportDeclarationSpecifier::ImportNamespaceSpecifier(specifier) => {
                (&specifier.local, None)
            }
        };
        if let Some(symbol) = local.symbol_id.get() {
            result.bindings.insert(
                symbol,
                Binding::Import {
                    specifier: source.to_owned(),
                    name,
                },
            );
        }
    }
    Some(())
}

fn variable_binding(
    variable: &VariableDeclarator<'_>,
    semantic: &Semantic<'_>,
    result: &mut Analysis,
) {
    let Some(symbol) = variable
        .id
        .get_binding_identifier()
        .and_then(|id| id.symbol_id.get())
    else {
        return;
    };
    let binding = if semantic.scoping().symbol_is_mutated(symbol)
        || !semantic.scoping().symbol_flags(symbol).is_const_variable()
    {
        Binding::Mutable
    } else {
        variable
            .init
            .as_ref()
            .map_or(Binding::Other, |expr| Binding::Value(expr.node_id()))
    };
    result.bindings.insert(symbol, binding);
}

fn definition(call: &CallExpression<'_>, semantic: &Semantic<'_>, result: &mut Analysis) {
    let Expression::StaticMemberExpression(member) = &call.callee else {
        return;
    };
    if member.property.name != "define" {
        return;
    }
    let custom = match &member.object {
        Expression::Identifier(id) if id.name == "customElements" => {
            if reference_symbol(id, semantic).is_some() {
                return;
            }
            true
        }
        _ => false,
    };
    let class = if custom {
        let Some(argument) = call.arguments.get(1) else {
            return;
        };
        argument.node_id()
    } else {
        member.object.node_id()
    };
    let tag = match call.arguments.first() {
        Some(Argument::StringLiteral(tag)) => tag.value.as_str().map(str::to_owned),
        _ => None,
    };
    result.definitions.push(Definition {
        class,
        tag,
        arguments_valid: call.arguments.len() == if custom { 2 } else { 1 },
        top_level: !call.optional
            && !member.optional
            && matches!(
                semantic.nodes().parent_kind(call.node_id.get()),
                AstKind::ExpressionStatement(_)
            )
            && matches!(
                semantic
                    .nodes()
                    .parent_kind(semantic.nodes().parent_id(call.node_id.get())),
                AstKind::Program(_)
            ),
    });
}

fn declaration_exports(declaration: &Declaration<'_>, result: &mut Analysis) {
    let mut identifiers = Vec::new();
    match declaration {
        Declaration::ClassDeclaration(class) => identifiers.extend(class.id.as_ref()),
        Declaration::FunctionDeclaration(function) => identifiers.extend(function.id.as_ref()),
        Declaration::VariableDeclaration(variable) => {
            identifiers.extend(
                variable
                    .declarations
                    .iter()
                    .filter_map(|decl| decl.id.get_binding_identifier()),
            );
        }
        _ => {}
    }
    for identifier in identifiers {
        if let Some(symbol) = identifier.symbol_id.get() {
            result
                .exports
                .insert(identifier.name.to_string(), Export::Symbol(symbol));
        }
    }
}
