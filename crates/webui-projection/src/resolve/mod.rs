// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

mod components;
mod graph;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use oxc::syntax::{node::NodeId, symbol::SymbolId};

use crate::analysis::{self, Analysis, Binding, Export, Value};
use crate::source::SourceEvidence;
use crate::{diagnostic, AnalysisReport, ComponentSurface, ModuleGraph, ProjectionDiagnostic};

const FRAMEWORK: &str = "\0framework:@microsoft/webui-framework";
const FRAMEWORK_FORM: &str = "\0framework:@microsoft/webui-framework/form.js";
const FRAMEWORK_PACKAGE: &str = "\0framework:@microsoft/webui-framework/*";

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct Target {
    module: String,
    value: NodeId,
    environment: Option<usize>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum Query {
    Value(Target),
    Symbol(String, SymbolId, Option<usize>),
    Export(String, String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Identity {
    Class(Target),
    Factory(String, SymbolId),
    Namespace(String),
    Framework,
    FrameworkForm,
    FrameworkPackage,
    Element,
    FormElement,
    Observable,
    Attr,
    NeutralDecorator(analysis::DecoratorEffect),
    Mutable,
    Other,
    Invalid(&'static str),
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum Continuation {
    Member(String),
    Call(Target, Vec<NodeId>),
}

struct Frame {
    parent: Option<usize>,
    bindings: HashMap<(String, SymbolId), Target>,
}

enum Evidence<'a> {
    Bundle(&'a ModuleGraph),
    Source(SourceEvidence),
}

pub(super) struct Compiler<'a> {
    evidence: Evidence<'a>,
    analyses: BTreeMap<String, Analysis>,
    environments: Vec<Frame>,
    diagnostics: Vec<ProjectionDiagnostic>,
    attempted: BTreeSet<String>,
    source_failures: BTreeMap<String, ProjectionDiagnostic>,
}

impl<'a> Compiler<'a> {
    pub(super) fn new(graph: &'a ModuleGraph) -> Self {
        Self::with_evidence(Evidence::Bundle(graph))
    }

    pub(super) fn source(evidence: SourceEvidence) -> Self {
        Self::with_evidence(Evidence::Source(evidence))
    }

    fn with_evidence(evidence: Evidence<'a>) -> Self {
        Self {
            evidence,
            analyses: BTreeMap::new(),
            environments: Vec::new(),
            diagnostics: Vec::new(),
            attempted: BTreeSet::new(),
            source_failures: BTreeMap::new(),
        }
    }

    fn prepare(&mut self, module: &str) -> bool {
        if self.analyses.contains_key(module) {
            return true;
        }
        if let Some(error) = self.source_failures.get(module) {
            self.diagnostics.push(error.clone());
            return false;
        }
        if !self.attempted.insert(module.to_owned()) {
            return false;
        }
        let parsed = match &mut self.evidence {
            Evidence::Bundle(graph) => {
                let Some(input) = graph.modules.get(module).filter(|input| !input.opaque) else {
                    return false;
                };
                if input.syntax.is_none() && !analysis::supported(module) {
                    return false;
                }
                let Some(source) = input.source.as_deref() else {
                    return false;
                };
                analysis::parse(module, source, input.syntax, false)
            }
            Evidence::Source(evidence) => evidence
                .read(module, self.attempted.len())
                .and_then(|source| analysis::parse(module, &source, None, true)),
        };
        match parsed {
            Ok(analysis) => {
                self.analyses.insert(module.to_owned(), analysis);
                true
            }
            Err(error) => {
                if matches!(self.evidence, Evidence::Source(_)) {
                    self.source_failures
                        .insert(module.to_owned(), error.clone());
                }
                self.diagnostics.push(error);
                false
            }
        }
    }

    pub(super) fn analyze_retained(mut self, retained: Option<&BTreeSet<&str>>) -> AnalysisReport {
        let Evidence::Bundle(graph) = self.evidence else {
            return AnalysisReport {
                components: BTreeMap::new(),
                diagnostics: self.diagnostics,
                parsed_modules: Vec::new(),
            };
        };
        self.diagnostics = graph::validate(graph);
        if !self.diagnostics.is_empty() {
            return AnalysisReport {
                components: BTreeMap::new(),
                diagnostics: self.diagnostics,
                parsed_modules: Vec::new(),
            };
        }
        let modules: Vec<_> = graph
            .modules
            .iter()
            .filter(|(id, module)| {
                retained.is_none_or(|set| set.contains(id.as_str()))
                    && !module.opaque
                    && (module.syntax.is_some() || analysis::supported(id))
                    && module
                        .source
                        .as_deref()
                        .is_some_and(|source| source.contains("define"))
            })
            .map(|(id, _)| id.clone())
            .collect();
        for module in modules {
            self.prepare(&module);
        }
        let sites: Vec<_> = self
            .analyses
            .iter()
            .filter(|(module, _)| retained.is_none_or(|set| set.contains(module.as_str())))
            .flat_map(|(module, analysis)| {
                analysis
                    .definitions
                    .iter()
                    .cloned()
                    .map(move |site| (module.clone(), site))
            })
            .collect();
        let mut components = BTreeMap::new();
        for (module, site) in sites {
            self.component(&module, site, &mut components);
        }
        AnalysisReport {
            components,
            diagnostics: self.diagnostics,
            parsed_modules: self.attempted.into_iter().collect(),
        }
    }

    fn imported(
        &self,
        module: &str,
        specifier: &str,
        name: Option<&str>,
    ) -> Result<Query, Identity> {
        let Evidence::Bundle(graph) = &self.evidence else {
            let Evidence::Source(evidence) = &self.evidence else {
                return Err(Identity::Invalid("PROJ-C002"));
            };
            let resolved = match specifier {
                "@microsoft/webui-framework"
                | "@microsoft/webui-framework/aot.js"
                | "@microsoft/webui-framework/aot" => FRAMEWORK.to_owned(),
                "@microsoft/webui-framework/form.js"
                | "@microsoft/webui-framework/aot-form.js"
                | "@microsoft/webui-framework/aot-form" => FRAMEWORK_FORM.to_owned(),
                _ => evidence
                    .relative_import(module, specifier)
                    .ok_or(Identity::Invalid("PROJ-C002"))?,
            };
            return Ok(Query::Export(resolved, name.unwrap_or("").to_owned()));
        };
        let edge = graph
            .modules
            .get(module)
            .and_then(|module| {
                module
                    .imports
                    .iter()
                    .find(|edge| !edge.dynamic && edge.specifier == specifier)
            })
            .ok_or(Identity::Invalid("PROJ-C002"))?;
        if graph::package_name(graph, edge) == Some("@microsoft/webui-framework") {
            let target = match edge.specifier.as_str() {
                "@microsoft/webui-framework"
                | "@microsoft/webui-framework/aot.js"
                | "@microsoft/webui-framework/aot" => FRAMEWORK,
                "@microsoft/webui-framework/form.js"
                | "@microsoft/webui-framework/aot-form.js"
                | "@microsoft/webui-framework/aot-form" => FRAMEWORK_FORM,
                _ => FRAMEWORK_PACKAGE,
            };
            return Ok(Query::Export(
                target.to_owned(),
                name.unwrap_or("").to_owned(),
            ));
        }
        if edge.external {
            return Err(Identity::Invalid("PROJ-C006"));
        }
        Ok(name.map_or_else(
            || Query::Export(edge.resolved.clone(), String::new()),
            |name| Query::Export(edge.resolved.clone(), name.to_owned()),
        ))
    }

    fn substituted(
        &self,
        module: &str,
        symbol: SymbolId,
        mut environment: Option<usize>,
    ) -> Option<Target> {
        while let Some(index) = environment {
            let frame = &self.environments[index];
            if let Some(target) = frame.bindings.get(&(module.to_owned(), symbol)) {
                return Some(target.clone());
            }
            environment = frame.parent;
        }
        None
    }

    fn resolve(&mut self, query: Query) -> Identity {
        let mut pending = vec![(query, Vec::<Continuation>::new())];
        let mut seen = HashSet::new();
        let mut failure = Identity::Other;
        while let Some((query, mut continuations)) = pending.pop() {
            if seen.len() >= 65_535 || !seen.insert((query.clone(), continuations.clone())) {
                failure = Identity::Invalid("PROJ-C012");
                continue;
            }
            let step = self.step(query);
            let mut identity = match step {
                Step::Next(query) => {
                    pending.push((query, continuations));
                    continue;
                }
                Step::Continue(query, continuation) => {
                    continuations.push(continuation);
                    pending.push((query, continuations));
                    continue;
                }
                Step::Branches(queries) => {
                    for query in queries {
                        pending.push((query, continuations.clone()));
                    }
                    continue;
                }
                Step::Done(identity) => identity,
            };
            let mut deferred = false;
            while let Some(continuation) = continuations.pop() {
                match self.continue_with(identity, continuation) {
                    Step::Next(query) => {
                        pending.push((query, continuations));
                        deferred = true;
                        identity = Identity::Other;
                        break;
                    }
                    Step::Done(value) => identity = value,
                    _ => {
                        identity = Identity::Invalid("PROJ-C013");
                        break;
                    }
                }
            }
            if deferred {
                continue;
            }
            if matches!(identity, Identity::Invalid(_)) {
                failure = identity;
                continue;
            }
            return identity;
        }
        failure
    }

    fn step(&mut self, query: Query) -> Step {
        if let Query::Export(module, name) = &query {
            match module.as_str() {
                FRAMEWORK => {
                    return Step::Done(if name.is_empty() {
                        Identity::Framework
                    } else {
                        framework_name(name)
                    });
                }
                FRAMEWORK_FORM => {
                    return Step::Done(if name.is_empty() {
                        Identity::FrameworkForm
                    } else {
                        framework_form_name(name)
                    });
                }
                FRAMEWORK_PACKAGE => {
                    return Step::Done(if name.is_empty() {
                        Identity::FrameworkPackage
                    } else {
                        framework_package_name(name)
                    });
                }
                _ => {}
            }
        }
        let module = match &query {
            Query::Value(target) => &target.module,
            Query::Symbol(module, ..) | Query::Export(module, _) => module,
        };
        if !self.prepare(module) {
            return Step::Done(Identity::Invalid("PROJ-C006"));
        }
        let analysis = &self.analyses[module];
        match query {
            Query::Value(target) => match analysis.values.get(&target.value) {
                Some(Value::Symbol(symbol)) => {
                    Step::Next(Query::Symbol(target.module, *symbol, target.environment))
                }
                Some(Value::Member(base, name)) => Step::Continue(
                    Query::Value(Target {
                        value: *base,
                        ..target
                    }),
                    Continuation::Member(name.clone()),
                ),
                Some(Value::Call {
                    callee,
                    arguments,
                    valid: true,
                    ..
                }) => Step::Continue(
                    Query::Value(Target {
                        value: *callee,
                        ..target.clone()
                    }),
                    Continuation::Call(target, arguments.clone()),
                ),
                Some(Value::Class) => Step::Done(Identity::Class(target)),
                Some(Value::NeutralDecorator(effect)) => {
                    Step::Done(Identity::NeutralDecorator(*effect))
                }
                Some(Value::Alias(value)) => Step::Next(Query::Value(Target {
                    value: *value,
                    ..target
                })),
                Some(Value::Global) => Step::Done(Identity::Invalid("PROJ-C004")),
                _ => Step::Done(Identity::Other),
            },
            Query::Symbol(module, symbol, environment) => {
                if let Some(target) = self.substituted(&module, symbol, environment) {
                    return Step::Next(Query::Value(target));
                }
                match analysis.bindings.get(&symbol) {
                    Some(Binding::Value(value)) => Step::Next(Query::Value(Target {
                        module,
                        value: *value,
                        environment,
                    })),
                    Some(Binding::Import { specifier, name }) => self
                        .imported(&module, specifier, name.as_deref())
                        .map_or_else(Step::Done, Step::Next),
                    Some(Binding::Factory(_)) => Step::Done(Identity::Factory(module, symbol)),
                    Some(Binding::Mutable) => Step::Done(Identity::Mutable),
                    Some(Binding::Other) => Step::Done(Identity::Other),
                    None => Step::Done(Identity::Invalid("PROJ-C004")),
                }
            }
            Query::Export(module, name) if name.is_empty() => {
                Step::Done(Identity::Namespace(module))
            }
            Query::Export(module, name) => match analysis.exports.get(&name) {
                Some(Export::Symbol(symbol)) => Step::Next(Query::Symbol(module, *symbol, None)),
                Some(Export::Value(value)) => Step::Next(Query::Value(Target {
                    module,
                    value: *value,
                    environment: None,
                })),
                Some(Export::Forward { specifier, name }) => self
                    .imported(&module, specifier, name.as_deref())
                    .map_or_else(Step::Done, Step::Next),
                None if matches!(self.evidence, Evidence::Bundle(_)) => {
                    let queries: Vec<_> = analysis
                        .stars
                        .iter()
                        .filter_map(|specifier| self.imported(&module, specifier, Some(&name)).ok())
                        .collect();
                    if queries.is_empty() {
                        Step::Done(Identity::Invalid("PROJ-C003"))
                    } else {
                        Step::Branches(queries)
                    }
                }
                None => Step::Done(Identity::Invalid("PROJ-C003")),
            },
        }
    }

    fn continue_with(&mut self, identity: Identity, continuation: Continuation) -> Step {
        match continuation {
            Continuation::Member(name) => match identity {
                Identity::Namespace(module) => Step::Next(Query::Export(module, name)),
                Identity::Framework => Step::Done(framework_name(&name)),
                Identity::FrameworkForm => Step::Done(framework_form_name(&name)),
                Identity::FrameworkPackage => Step::Done(framework_package_name(&name)),
                _ => Step::Done(Identity::Other),
            },
            Continuation::Call(site, arguments) => {
                let Identity::Factory(module, symbol) = identity else {
                    return Step::Done(Identity::Other);
                };
                let Some(analysis) = self.analyses.get(&module) else {
                    return Step::Done(Identity::Invalid("PROJ-C013"));
                };
                let Some(Binding::Factory(factory)) = analysis.bindings.get(&symbol) else {
                    return Step::Done(Identity::Other);
                };
                let Some(class) = analysis.classes.get(&factory.class) else {
                    return Step::Done(Identity::Other);
                };
                let Some(Value::Symbol(base)) = class.base.and_then(|id| analysis.values.get(&id))
                else {
                    return Step::Done(Identity::Invalid("PROJ-C005"));
                };
                let Some(base_index) = factory
                    .parameters
                    .iter()
                    .position(|parameter| parameter == base)
                else {
                    return Step::Done(Identity::Invalid("PROJ-C005"));
                };
                if !class.valid_factory {
                    return Step::Done(Identity::Invalid("PROJ-C005"));
                }
                if matches!(self.evidence, Evidence::Source(_))
                    && arguments.len() > 1
                    && arguments.iter().enumerate().any(|(index, id)| {
                        index != base_index
                            && !self.analyses[&site.module].inert_arguments.contains(id)
                    })
                {
                    return Step::Done(Identity::Invalid("PROJ-C005"));
                }
                if self.environments.len() >= 65_535 {
                    return Step::Done(Identity::Invalid("PROJ-C012"));
                }
                let bindings = factory
                    .parameters
                    .iter()
                    .zip(arguments)
                    .map(|(parameter, value)| {
                        (
                            (module.clone(), *parameter),
                            Target {
                                value,
                                ..site.clone()
                            },
                        )
                    })
                    .collect();
                let value = factory.class;
                let environment = Some(self.environments.len());
                self.environments.push(Frame {
                    parent: site.environment,
                    bindings,
                });
                Step::Done(Identity::Class(Target {
                    module,
                    value,
                    environment,
                }))
            }
        }
    }
}

enum Step {
    Next(Query),
    Continue(Query, Continuation),
    Branches(Vec<Query>),
    Done(Identity),
}

fn framework_name(name: &str) -> Identity {
    match name {
        "WebUIElement" => Identity::Element,
        "observable" => Identity::Observable,
        "attr" => Identity::Attr,
        _ => Identity::Invalid("PROJ-C003"),
    }
}

fn framework_form_name(name: &str) -> Identity {
    match name {
        "WebUIFormElement" => Identity::FormElement,
        _ => Identity::Invalid("PROJ-C003"),
    }
}

fn framework_package_name(name: &str) -> Identity {
    match name {
        "WebUIElement" => Identity::Element,
        "WebUIFormElement" => Identity::FormElement,
        "observable" => Identity::Observable,
        "attr" => Identity::Attr,
        _ => Identity::Invalid("PROJ-C003"),
    }
}
