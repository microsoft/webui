// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use webui_projection::{ModuleGraph, ScriptSyntax};
use webui_protocol::projection_manifest::{
    compute_analysis_hash, AnalysisHashInput, AnalysisImportRecord, AnalysisModuleKind,
    AnalysisModuleRecord, ProjectionAdapter, ProjectionComponent, ProjectionManifest,
    ProjectionProducer, PRODUCER_NAME, SCHEMA_ID,
};

use super::{invalid, Error};

pub(super) struct Proof<'a> {
    pub graph: &'a ModuleGraph,
    pub membership: &'a BTreeMap<String, Vec<String>>,
    pub input_hashes: &'a BTreeMap<String, String>,
    pub identities: BTreeMap<&'a str, String>,
    pub output_hashes: BTreeMap<String, String>,
}

impl Proof<'_> {
    pub(super) fn manifest(
        self,
        root: String,
        adapter: ProjectionAdapter,
        entry_closures: BTreeMap<String, Vec<String>>,
    ) -> Result<ProjectionManifest, Error> {
        let retained: BTreeSet<&str> = self
            .membership
            .values()
            .flat_map(|members| members.iter().map(String::as_str))
            .collect();
        let surfaces = webui_projection::analyze_retained(self.graph, &retained)?;
        let mut by_module: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for surface in surfaces.values() {
            by_module.entry(surface.module.as_str()).or_default();
            by_module
                .entry(surface.registration_module.as_str())
                .or_default();
        }
        for (output, members) in self.membership {
            for member in members {
                if let Some(outputs) = by_module.get_mut(member.as_str()) {
                    outputs.push(output);
                }
            }
        }
        let mut components = BTreeMap::new();
        for (tag, surface) in &surfaces {
            let mut outputs = BTreeSet::new();
            for key in [
                surface.module.as_str(),
                surface.registration_module.as_str(),
            ] {
                if let Some(list) = by_module.get(key) {
                    outputs.extend(list.iter().copied());
                }
            }
            if !outputs.is_empty() {
                components.insert(
                    tag.clone(),
                    ProjectionComponent {
                        module: self.identity(&surface.module)?.to_owned(),
                        outputs: outputs.into_iter().map(str::to_owned).collect(),
                        hydration_keys: surface.hydration_keys.iter().cloned().collect(),
                        navigation_keys: surface.navigation_keys.iter().cloned().collect(),
                        attr_properties: surface.attr_properties.clone(),
                    },
                );
            }
        }
        let inputs = self
            .input_hashes
            .iter()
            .map(|(id, hash)| {
                let hash = if id.starts_with('\0') {
                    "virtual"
                } else {
                    hash
                };
                Ok((self.identity(id)?.to_owned(), hash.to_owned()))
            })
            .collect::<Result<_, Error>>()?;
        let analysis_hash = self.analysis_hash()?;
        let mut manifest = ProjectionManifest {
            schema: SCHEMA_ID.into(),
            producer: ProjectionProducer {
                name: PRODUCER_NAME.into(),
                version: env!("CARGO_PKG_VERSION").into(),
            },
            adapter,
            root,
            analysis_hash,
            build_id: String::new(),
            inputs,
            outputs: self.output_hashes,
            components,
            entry_closures,
        };
        manifest.build_id = manifest.compute_build_id();
        manifest.validate()?;
        Ok(manifest)
    }

    fn identity(&self, id: &str) -> Result<&str, Error> {
        self.identities
            .get(id)
            .map(String::as_str)
            .ok_or_else(|| invalid("a referenced module is missing from the captured graph"))
    }

    fn analysis_hash(&self) -> Result<String, Error> {
        let entries = self
            .graph
            .entries
            .iter()
            .map(|id| self.identity(id))
            .collect::<Result<Vec<_>, _>>()?;
        let mut modules = Vec::with_capacity(self.identities.len());
        for (&id, identity) in &self.identities {
            let module = &self.graph.modules[id];
            let kind = if module.opaque {
                AnalysisModuleKind::Opaque
            } else if id.starts_with('\0') {
                AnalysisModuleKind::Virtual
            } else {
                AnalysisModuleKind::File
            };
            let mut imports = Vec::with_capacity(module.imports.len());
            for edge in &module.imports {
                let target = if edge.resolved.is_empty() {
                    Cow::Borrowed("")
                } else if let Some(identity) = self.identities.get(edge.resolved.as_str()) {
                    Cow::Borrowed(identity.as_str())
                } else if edge.external {
                    if edge.resolved.contains('\\') {
                        Cow::Owned(edge.resolved.replace('\\', "/"))
                    } else {
                        Cow::Borrowed(edge.resolved.as_str())
                    }
                } else {
                    return Err(invalid("an internal edge is missing its resolved module"));
                };
                imports.push(AnalysisImportRecord {
                    specifier: &edge.specifier,
                    target,
                    external: edge.external,
                    dynamic: edge.dynamic,
                    package_name: edge.package_name.as_deref().unwrap_or(""),
                });
            }
            modules.push(AnalysisModuleRecord {
                identity: identity.as_str(),
                kind,
                package_name: module.package_name.as_deref().unwrap_or(""),
                input_hash: self.input_hashes[id].as_str(),
                syntax: module.syntax.map(syntax_name),
                imports,
            });
        }
        let mut memberships = Vec::with_capacity(self.membership.len());
        for (output, members) in self.membership {
            let ids = members
                .iter()
                .map(|member| self.identity(member))
                .collect::<Result<Vec<_>, _>>()?;
            memberships.push((output.as_str(), ids));
        }
        Ok(compute_analysis_hash(AnalysisHashInput {
            entries,
            modules,
            memberships,
        }))
    }
}

fn syntax_name(syntax: ScriptSyntax) -> &'static str {
    match syntax {
        ScriptSyntax::Js => "js",
        ScriptSyntax::Jsx => "jsx",
        ScriptSyntax::Ts => "ts",
        ScriptSyntax::Tsx => "tsx",
    }
}
