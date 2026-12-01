// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use sha2::{Digest, Sha256};
use webui_projection::{Import, ModuleGraph, ScriptSyntax};
use webui_protocol::projection_manifest::{
    ProjectionAdapter, ProjectionComponent, ProjectionManifest, ProjectionProducer, PRODUCER_NAME,
    SCHEMA_ID,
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
        let surfaces = webui_projection::analyze(self.graph)?;
        let mut by_module: BTreeMap<&str, Vec<&str>> = surfaces
            .values()
            .map(|surface| (surface.module.as_str(), Vec::new()))
            .collect();
        for (output, members) in self.membership {
            for member in members {
                if let Some(outputs) = by_module.get_mut(member.as_str()) {
                    outputs.push(output);
                }
            }
        }
        let mut components = BTreeMap::new();
        for (tag, surface) in &surfaces {
            let Some(outputs) = by_module.get(surface.module.as_str()) else {
                continue;
            };
            if !outputs.is_empty() {
                components.insert(
                    tag.clone(),
                    ProjectionComponent {
                        module: self.identity(&surface.module)?.to_owned(),
                        outputs: outputs.iter().map(|output| (*output).to_owned()).collect(),
                        hydration_keys: surface.hydration_keys.iter().cloned().collect(),
                        navigation_keys: surface.navigation_keys.iter().cloned().collect(),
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
        let mut hash = Sha256::new();
        let mut entries = self
            .graph
            .entries
            .iter()
            .map(|id| self.identity(id))
            .collect::<Result<Vec<_>, _>>()?;
        entries.sort_unstable();
        record(&mut hash, "entries", [entries.len().to_string().as_str()]);
        for entry in entries {
            record(&mut hash, "entry", [entry]);
        }
        let mut modules: Vec<_> = self.identities.iter().collect();
        modules.sort_unstable_by_key(|(_, identity)| *identity);
        record(&mut hash, "modules", [modules.len().to_string().as_str()]);
        for (&id, identity) in modules {
            self.hash_module(&mut hash, id, identity)?;
        }
        record(
            &mut hash,
            "memberships",
            [self.membership.len().to_string().as_str()],
        );
        for (output, members) in self.membership {
            let mut ids = members
                .iter()
                .map(|member| self.identity(member))
                .collect::<Result<Vec<_>, _>>()?;
            ids.sort_unstable();
            let count = ids.len().to_string();
            record(
                &mut hash,
                "membership",
                [output.as_str(), &count].into_iter().chain(ids),
            );
        }
        Ok(hex("sha256:", hash.finalize().as_slice()))
    }

    fn hash_module(&self, digest: &mut Sha256, id: &str, identity: &str) -> Result<(), Error> {
        let module = &self.graph.modules[id];
        let mut edges: Vec<_> = module.imports.iter().collect();
        edges.sort_unstable_by(|left, right| import_order(left).cmp(&import_order(right)));
        let classification = if module.opaque {
            "opaque"
        } else if id.starts_with('\0') {
            "virtual"
        } else {
            "file"
        };
        let count = edges.len().to_string();
        digest.update(b"module");
        let mut length = String::with_capacity(24);
        for value in [
            identity,
            classification,
            module.package_name.as_deref().unwrap_or(""),
            &self.input_hashes[id],
            &count,
        ] {
            field(digest, &mut length, value);
        }
        for edge in edges {
            let (specifier, resolved, external, kind, package) = import_order(edge);
            let normalized;
            let target = if resolved.is_empty() {
                ""
            } else if let Some(identity) = self.identities.get(resolved) {
                identity
            } else if external {
                normalized = resolved.replace('\\', "/");
                &normalized
            } else {
                return Err(invalid("an internal edge is missing its resolved module"));
            };
            let boundary = if external { "external" } else { "internal" };
            for value in [specifier, target, boundary, kind, package] {
                field(digest, &mut length, value);
            }
        }
        digest.update(b"\n");
        if let Some(syntax) = module.syntax {
            let name = match syntax {
                ScriptSyntax::Js => "js",
                ScriptSyntax::Jsx => "jsx",
                ScriptSyntax::Ts => "ts",
                ScriptSyntax::Tsx => "tsx",
            };
            record(digest, "syntax", [identity, name]);
        }
        Ok(())
    }
}

fn import_order(edge: &Import) -> (&str, &str, bool, &str, &str) {
    (
        &edge.specifier,
        &edge.resolved,
        edge.external,
        if edge.dynamic { "dynamic" } else { "static" },
        edge.package_name.as_deref().unwrap_or(""),
    )
}

fn record<'a>(digest: &mut Sha256, name: &str, fields: impl IntoIterator<Item = &'a str>) {
    digest.update(name.as_bytes());
    let mut length = String::with_capacity(24);
    for value in fields {
        field(digest, &mut length, value);
    }
    digest.update(b"\n");
}

fn field(digest: &mut Sha256, length: &mut String, value: &str) {
    length.clear();
    let _ = write!(length, "{}:", value.len());
    digest.update(length.as_bytes());
    digest.update(value.as_bytes());
}

pub(super) fn hash(bytes: &[u8]) -> String {
    hex("sha256:", Sha256::digest(bytes).as_slice())
}

pub(super) fn hex(prefix: &str, bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(prefix.len() + bytes.len() * 2);
    output.push_str(prefix);
    for byte in bytes {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 15)]));
    }
    output
}
