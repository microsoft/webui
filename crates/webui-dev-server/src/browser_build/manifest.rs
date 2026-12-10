// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use webui_protocol::projection_manifest::{
    compute_analysis_hash, sha256_bytes, AnalysisHashInput, AnalysisImportRecord,
    AnalysisModuleKind, AnalysisModuleRecord, ProjectionAdapter, ProjectionComponent,
    ProjectionManifest, ProjectionProducer, PRODUCER_NAME, SCHEMA_ID,
};

use super::{resources, ClientBuild, ClientBuildError, ScriptSyntax};

// Keep aligned with the exact workspace pin; this identity is part of the proof.
const BUNDLER: &str = "rolldown@1.3.2";

pub(super) fn build(
    bundle: &ClientBuild,
    path: &Path,
) -> Result<ProjectionManifest, ClientBuildError> {
    resources::output_path(&bundle.project, path)?;
    let parents = path
        .parent()
        .map_or(0, |parent| parent.components().count());
    let root = if parents == 0 {
        ".".to_owned()
    } else {
        std::iter::repeat_n("..", parents)
            .collect::<Vec<_>>()
            .join("/")
    };
    let identities: BTreeMap<_, _> = bundle
        .graph
        .modules
        .keys()
        .map(|id| {
            bundle
                .metadata
                .inputs
                .get(id)
                .map(|input| (id.as_str(), input.source.clone()))
                .ok_or_else(|| {
                    ClientBuildError::Invalid(format!(
                        "module {id:?} has no captured input identity"
                    ))
                })
        })
        .collect::<Result<_, ClientBuildError>>()?;
    validate_sources(bundle)?;
    let retained: BTreeSet<&str> = bundle
        .membership
        .values()
        .flat_map(|members| members.iter().map(String::as_str))
        .collect();
    let surfaces = webui_projection::analyze_retained(&bundle.graph, &retained)?;
    let mut components = BTreeMap::new();
    for (tag, component) in surfaces {
        let outputs: Vec<_> = bundle
            .membership
            .iter()
            .filter(|(_, members)| {
                members.contains(&component.module)
                    || members.contains(&component.registration_module)
            })
            .map(|(output, _)| portable(output))
            .collect();
        if outputs.is_empty() {
            continue;
        }
        let module = identities.get(component.module.as_str()).ok_or_else(|| {
            ClientBuildError::Invalid("component module is absent from the source graph".into())
        })?;
        components.insert(
            tag,
            ProjectionComponent {
                module: module.clone(),
                outputs,
                hydration_keys: component.hydration_keys.into_iter().collect(),
                navigation_keys: component.navigation_keys.into_iter().collect(),
                attr_properties: component.attr_properties,
            },
        );
    }
    let inputs = bundle
        .graph
        .modules
        .keys()
        .map(|id| {
            let hash = if id.starts_with('\0') {
                "virtual".to_owned()
            } else {
                bundle.input_hashes.get(id).cloned().ok_or_else(|| {
                    ClientBuildError::Invalid("physical input has no captured byte hash".into())
                })?
            };
            Ok((identities[id.as_str()].clone(), hash))
        })
        .collect::<Result<_, ClientBuildError>>()?;
    let outputs = bundle
        .files
        .iter()
        .map(|(path, bytes)| (portable(path), hash(bytes)))
        .collect();
    let analysis_hash = analysis_hash(bundle, &identities)?;
    let entry_closures = entry_closures(bundle)?;
    let mut manifest = ProjectionManifest {
        schema: SCHEMA_ID.into(),
        producer: ProjectionProducer {
            name: PRODUCER_NAME.into(),
            version: env!("CARGO_PKG_VERSION").into(),
        },
        adapter: ProjectionAdapter {
            name: "rolldown".into(),
            bundler: BUNDLER.into(),
        },
        root,
        analysis_hash,
        build_id: String::new(),
        inputs,
        outputs,
        components,
        entry_closures,
    };
    manifest.build_id = manifest.compute_build_id();
    manifest.validate()?;
    Ok(manifest)
}

fn portable(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

pub(super) fn hash(bytes: &[u8]) -> String {
    sha256_bytes(bytes)
}

fn validate_sources(bundle: &ClientBuild) -> Result<(), ClientBuildError> {
    for (id, module) in &bundle.graph.modules {
        let captured = bundle.metadata.inputs.get(id).ok_or_else(|| {
            ClientBuildError::Invalid("module has no native input classification".into())
        })?;
        if captured.opaque != module.opaque || captured.syntax != module.syntax {
            return Err(ClientBuildError::Invalid(
                "module classification changed after native capture; rebuild before requesting a proof".into(),
            ));
        }
        if let Some(source) = &module.source {
            if bundle
                .input_hashes
                .get(id)
                .is_none_or(|captured| *captured != hash(source.as_bytes()))
            {
                return Err(ClientBuildError::Invalid(
                    "the source graph changed after native capture; rebuild before requesting a proof".into(),
                ));
            }
        }
    }
    Ok(())
}

fn analysis_hash(
    bundle: &ClientBuild,
    identities: &BTreeMap<&str, String>,
) -> Result<String, ClientBuildError> {
    let entries: Vec<_> = bundle
        .graph
        .entries
        .iter()
        .map(|id| identities[id.as_str()].as_str())
        .collect();
    let mut modules = Vec::with_capacity(bundle.graph.modules.len());
    for (id, module) in &bundle.graph.modules {
        let kind = if module.opaque {
            AnalysisModuleKind::Opaque
        } else if id.starts_with('\0') {
            AnalysisModuleKind::Virtual
        } else {
            AnalysisModuleKind::File
        };
        let input_hash = bundle
            .input_hashes
            .get(id)
            .map(String::as_str)
            .ok_or_else(|| {
                ClientBuildError::Invalid("module has no captured source hash".into())
            })?;
        let mut imports = Vec::with_capacity(module.imports.len());
        for edge in &module.imports {
            let target = if edge.resolved.is_empty() {
                Cow::Borrowed("")
            } else if let Some(identity) = identities.get(edge.resolved.as_str()) {
                Cow::Borrowed(identity.as_str())
            } else if edge.external {
                if edge.resolved.contains('\\') {
                    Cow::Owned(edge.resolved.replace('\\', "/"))
                } else {
                    Cow::Borrowed(edge.resolved.as_str())
                }
            } else {
                return Err(ClientBuildError::Invalid(
                    "internal edge has no captured identity".into(),
                ));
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
            identity: identities[id.as_str()].as_str(),
            kind,
            package_name: module.package_name.as_deref().unwrap_or(""),
            input_hash,
            syntax: module.syntax.map(syntax_name),
            imports,
        });
    }
    let output_keys: Vec<_> = bundle
        .membership
        .keys()
        .map(|output| portable(output))
        .collect();
    let mut memberships = Vec::with_capacity(bundle.membership.len());
    for (output_key, (_, members)) in output_keys.iter().zip(bundle.membership.iter()) {
        let ids = members
            .iter()
            .map(|member| {
                identities
                    .get(member.as_str())
                    .map(String::as_str)
                    .ok_or_else(|| {
                        ClientBuildError::Invalid(
                            "output references an unavailable source module".into(),
                        )
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        memberships.push((output_key.as_str(), ids));
    }
    Ok(compute_analysis_hash(AnalysisHashInput {
        entries,
        modules,
        memberships,
    }))
}

fn syntax_name(syntax: ScriptSyntax) -> &'static str {
    match syntax {
        ScriptSyntax::Js => "js",
        ScriptSyntax::Jsx => "jsx",
        ScriptSyntax::Ts => "ts",
        ScriptSyntax::Tsx => "tsx",
    }
}

fn entry_closures(bundle: &ClientBuild) -> Result<BTreeMap<String, Vec<String>>, ClientBuildError> {
    let mut result = BTreeMap::new();
    for entry in &bundle.entries {
        let mut pending = vec![entry.clone()];
        let mut seen = BTreeSet::new();
        seen.insert(entry.clone());
        let mut closure = Vec::<PathBuf>::new();
        while let Some(module) = pending.pop() {
            for import in bundle.imports.get(&module).into_iter().flatten() {
                let path = PathBuf::from(import);
                resources::output_path(&bundle.project, &path)?;
                if bundle.files.contains_key(&path) && seen.insert(path.clone()) {
                    closure.push(path.clone());
                    pending.push(path);
                }
            }
        }
        closure.sort_unstable_by(|left, right| {
            bundle.files[right]
                .len()
                .cmp(&bundle.files[left].len())
                .then_with(|| portable(left).cmp(&portable(right)))
        });
        result.insert(
            portable(entry),
            closure.iter().map(|path| portable(path)).collect(),
        );
    }
    Ok(result)
}
