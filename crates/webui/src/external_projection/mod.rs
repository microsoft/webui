// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;
use webui_projection::{Import, Module, ModuleGraph, ScriptSyntax};
use webui_protocol::projection_manifest::{
    encode_virtual_key, is_canonical_file_key, is_sha256, sha256_bytes, ProjectionAdapter,
    ProjectionManifest, MAX_ROOT_PARENTS,
};

mod manifest;
mod resources;
#[cfg(test)]
mod tests;

const SCHEMA: &str = "webui.projection-input/v1";
const INPUT_LIMIT: usize = 64 * 1024 * 1024;
const GRAPH_LIMIT: usize = 64 * 1024 * 1024;
const MODULES_LIMIT: usize = 65_535;
const MODULE_LIMIT: usize = 16 * 1024 * 1024;

/// A recoverable failure to prove a completed external browser build.
#[derive(Debug, thiserror::Error)]
pub enum ExternalProjectionError {
    /// The caller's captured evidence does not meet the input contract.
    #[error("PROJ-E001: {0}")]
    Invalid(String),
    /// The actual artifact no longer matches the original or final bytes captured by the bundler.
    #[error(
        "{code}: {key:?} changed after bundling; regenerate the graph and capture its final bytes"
    )]
    Stale {
        /// Stable source- or output-specific diagnostic code.
        code: &'static str,
        /// Project-relative key identifying the changed file.
        key: String,
    },
    /// A physical artifact cannot be read.
    #[error(
        "PROJ-M001: could not read projection artifact {}: {source}; ensure the project directory, manifest parent directory, and all declared physical inputs and outputs exist and are readable",
        path.display()
    )]
    Read {
        /// Artifact that failed.
        path: PathBuf,
        /// Underlying filesystem error.
        #[source]
        source: std::io::Error,
    },
    /// Exact state surfaces could not be proven.
    #[error(transparent)]
    Projection(#[from] webui_projection::ProjectionError),
    /// The completed manifest violates the shared protocol contract.
    #[error(transparent)]
    Manifest(#[from] webui_protocol::projection_manifest::ProjectionManifestError),
}

use ExternalProjectionError as Error;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Input {
    schema: String,
    project: PathBuf,
    manifest_path: String,
    adapter: ProjectionAdapter,
    entries: Vec<String>,
    modules: Vec<ModuleInput>,
    outputs: Vec<Output>,
    #[serde(default)]
    entry_closures: BTreeMap<String, Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ModuleInput {
    id: String,
    hash: Option<String>,
    source: Option<String>,
    package_name: Option<String>,
    #[serde(default)]
    opaque: bool,
    syntax: Option<ScriptSyntax>,
    #[serde(default)]
    imports: Vec<ImportInput>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ImportInput {
    specifier: String,
    resolved: Option<String>,
    #[serde(default)]
    dynamic: bool,
    #[serde(default)]
    external: bool,
    package_name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Output {
    path: String,
    hash: String,
    modules: Vec<String>,
}

/// Finalized external-bundle proof; the caller owns its publication.
pub struct ExternalProjection {
    /// Validated absolute location used to anchor the manifest.
    pub manifest_path: PathBuf,
    /// The standard v1 manifest consumed by template builds.
    pub manifest: ProjectionManifest,
}

/// Generate a v1 manifest from a serialized bundler-owned graph and byte hashes.
///
/// Validates the captured hashes against disk. This does not resolve imports,
/// execute JavaScript, or write a manifest or browser files.
pub fn compile_projection(json: &str) -> Result<ExternalProjection, ExternalProjectionError> {
    if json.len() > INPUT_LIMIT {
        return Err(invalid("input JSON exceeds 64 MiB"));
    }
    let input: Input = serde_json::from_str(json)
        .map_err(|error| invalid(format!("invalid graph JSON: {error}")))?;
    if input.schema != SCHEMA {
        return Err(invalid(format!("unsupported schema {:?}", input.schema)));
    }
    if input.entries.is_empty()
        || input.modules.is_empty()
        || input.outputs.is_empty()
        || input.entries.len() > MODULES_LIMIT
        || input.modules.len() > MODULES_LIMIT
        || input.outputs.len() > MODULES_LIMIT
    {
        return Err(invalid(
            "supply at least one entry, module, and output, with at most 65,535 modules or outputs",
        ));
    }
    let project = canonicalize(&input.project)?;
    if !project.is_dir() {
        return Err(invalid("project must be a directory"));
    }
    let (manifest_path, root) = anchor_manifest(&project, &input.manifest_path)?;
    let capture = capture_graph(&project, input.entries, input.modules, &input.manifest_path)?;
    let outputs = capture_outputs(
        &project,
        input.outputs,
        &capture.graph,
        &input.manifest_path,
    )?;
    let identities = capture
        .graph
        .modules
        .keys()
        .map(|id| {
            let key = id
                .strip_prefix('\0')
                .map_or_else(|| id.clone(), encode_virtual_key);
            (id.as_str(), key)
        })
        .collect();
    let manifest = manifest::Proof {
        graph: &capture.graph,
        membership: &outputs.membership,
        input_hashes: &capture.hashes,
        identities,
        output_hashes: outputs.hashes,
    }
    .manifest(root, input.adapter, input.entry_closures)?;
    Ok(ExternalProjection {
        manifest_path,
        manifest,
    })
}

fn anchor_manifest(project: &Path, key: &str) -> Result<(PathBuf, String), Error> {
    validate_key(key)?;
    let relative = Path::new(key);
    if relative.components().count() > MAX_ROOT_PARENTS + 1 {
        return Err(invalid("manifestPath is nested too deeply"));
    }
    let path = project.join(relative);
    let parent = path
        .parent()
        .ok_or_else(|| invalid("manifestPath needs a parent"))?;
    if canonicalize(parent)? != parent {
        return Err(invalid(
            "manifestPath must use a canonical project directory",
        ));
    }
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() && canonicalize(&path)? == path => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        _ => {
            return Err(invalid(
                "manifestPath must be a regular file or a new file location",
            ))
        }
    }
    let parents = relative.components().count() - 1;
    let root = if parents == 0 {
        ".".into()
    } else {
        let mut root = "../".repeat(parents - 1);
        root.push_str("..");
        root
    };
    Ok((path, root))
}

struct CapturedGraph {
    graph: ModuleGraph,
    hashes: BTreeMap<String, String>,
}

fn capture_graph(
    project: &Path,
    entries: Vec<String>,
    modules: Vec<ModuleInput>,
    manifest_path: &str,
) -> Result<CapturedGraph, Error> {
    let mut graph = ModuleGraph::default();
    for entry in entries {
        if !graph.entries.insert(entry) {
            return Err(invalid("duplicate entry module"));
        }
    }
    let mut hashes = BTreeMap::new();
    let mut resolver = PhysicalModuleResolver::new(project);
    let mut remaining = GRAPH_LIMIT;
    for module in modules {
        let id = module.id.as_str();
        if graph.modules.contains_key(id) || id == manifest_path {
            return Err(invalid(format!("duplicate module or manifest path {id:?}")));
        }
        let source = if let Some(virtual_id) = id.strip_prefix('\0') {
            if virtual_id.is_empty() || virtual_id.contains('\0') || module.hash.is_some() {
                return Err(invalid(
                    "virtual modules need an ID and cannot claim a physical hash",
                ));
            }
            if let Some(source) = &module.source {
                remaining = charge(source.len(), remaining)?;
                hashes.insert(id.to_owned(), sha256_bytes(source.as_bytes()));
            } else {
                hashes.insert(id.to_owned(), "virtual".into());
            }
            module.source
        } else {
            if module.source.is_some() {
                return Err(invalid(
                    "physical modules are read from disk; supply only their hash",
                ));
            }
            let expected = module
                .hash
                .ok_or_else(|| invalid(format!("missing module hash for {id:?}")))?;
            let path = resolver.resolve(id)?;
            let limit = MODULE_LIMIT.min(remaining);
            let bytes = resources::read_bounded(&path, limit)?;
            remaining = charge(bytes.len(), remaining)?;
            verify_hash(
                &expected,
                &sha256_bytes(&bytes),
                id,
                crate::projection::codes::STALE_INPUT,
            )?;
            hashes.insert(id.to_owned(), expected);
            if module.opaque {
                None
            } else {
                Some(
                    String::from_utf8(bytes)
                        .map_err(|_| invalid(format!("input {id:?} is not UTF-8")))?,
                )
            }
        };
        let imports = module
            .imports
            .into_iter()
            .map(import)
            .collect::<Result<_, _>>()?;
        graph.modules.insert(
            module.id,
            Module {
                source,
                imports,
                package_name: module.package_name,
                opaque: module.opaque,
                syntax: module.syntax,
            },
        );
    }
    Ok(CapturedGraph { graph, hashes })
}

fn import(edge: ImportInput) -> Result<Import, Error> {
    if edge.specifier.is_empty()
        || edge.specifier.contains('\0')
        || (edge.resolved.as_deref().is_none_or(str::is_empty) && !edge.external)
    {
        return Err(invalid(
            "each edge needs an authored specifier and each internal edge a resolved module ID",
        ));
    }
    Ok(Import {
        specifier: edge.specifier,
        resolved: edge.resolved.unwrap_or_default(),
        dynamic: edge.dynamic,
        external: edge.external,
        package_name: edge.package_name,
    })
}

struct CapturedOutputs {
    membership: BTreeMap<String, Vec<String>>,
    hashes: BTreeMap<String, String>,
}

fn capture_outputs(
    project: &Path,
    outputs: Vec<Output>,
    graph: &ModuleGraph,
    manifest_path: &str,
) -> Result<CapturedOutputs, Error> {
    let mut membership = BTreeMap::new();
    let mut hashes = BTreeMap::new();
    for output in outputs {
        let key = &output.path;
        if key == manifest_path || graph.modules.contains_key(key) || hashes.contains_key(key) {
            return Err(invalid(format!(
                "output {key:?} collides with another artifact"
            )));
        }
        let mut seen = BTreeSet::new();
        for id in &output.modules {
            if !graph.modules.contains_key(id) || !seen.insert(id) {
                return Err(invalid(format!(
                    "output {key:?} has an unknown or duplicate contributing module {id:?}"
                )));
            }
        }
        let path = physical_output(project, key)?;
        let actual =
            crate::projection::hash_file(&path).map_err(|source| Error::Read { path, source })?;
        verify_hash(
            &output.hash,
            &actual,
            key,
            crate::projection::codes::STALE_OUTPUT,
        )?;
        membership.insert(key.clone(), output.modules);
        hashes.insert(output.path, output.hash);
    }
    Ok(CapturedOutputs { membership, hashes })
}

pub(crate) struct NodeModulesBoundary<'a> {
    project: &'a Path,
    root_node_modules: Option<Option<PathBuf>>,
    ancestor_node_modules: Option<Vec<PathBuf>>,
}

impl<'a> NodeModulesBoundary<'a> {
    pub(crate) fn new(project: &'a Path) -> Self {
        Self {
            project,
            root_node_modules: None,
            ancestor_node_modules: None,
        }
    }

    pub(crate) fn project(&self) -> &Path {
        self.project
    }

    pub(crate) fn is_valid_node_modules_symlink(&mut self, path: &Path, key: &str) -> bool {
        if let Some(rest) = key.strip_prefix("node_modules/") {
            if self.matches_root_node_modules(path, rest) {
                return true;
            }
        }
        if let Some((parent_prefix, rest)) = key.rsplit_once("/node_modules/") {
            if self.matches_nested_node_modules(path, parent_prefix, rest) {
                return true;
            }
        }
        false
    }

    fn matches_root_node_modules(&mut self, path: &Path, rest: &str) -> bool {
        let Some(canonical_nm) = self.root_node_modules() else {
            return false;
        };
        if matches_relative(path, canonical_nm, rest) {
            return true;
        }
        let canonical_nm = canonical_nm.to_path_buf();
        let nm_dir = self.project.join("node_modules");
        self.matches_package_symlink(path, &nm_dir, &canonical_nm, rest)
    }

    fn matches_nested_node_modules(
        &mut self,
        path: &Path,
        parent_prefix: &str,
        rest: &str,
    ) -> bool {
        let Ok(canonical_parent) = std::fs::canonicalize(self.project.join(parent_prefix)) else {
            return false;
        };
        // Require the directory before `node_modules` to stay canonical inside
        // `project` so symlinks outside `node_modules` cannot escape.
        if !matches_relative(&canonical_parent, self.project, parent_prefix) {
            return false;
        }
        let nm_dir = canonical_parent.join("node_modules");
        let Ok(canonical_nm) = std::fs::canonicalize(&nm_dir) else {
            return false;
        };
        if !canonical_nm.is_dir() || self.project.starts_with(&canonical_nm) {
            return false;
        }
        if matches_relative(path, &canonical_nm, rest) {
            return true;
        }
        self.matches_package_symlink(path, &nm_dir, &canonical_nm, rest)
    }

    fn matches_package_symlink(
        &mut self,
        path: &Path,
        nm_dir: &Path,
        canonical_nm: &Path,
        rest: &str,
    ) -> bool {
        let Some((pkg_prefix, subpath)) = split_package_key(rest) else {
            return false;
        };
        let Ok(canonical_pkg) = std::fs::canonicalize(nm_dir.join(pkg_prefix)) else {
            return false;
        };
        if !canonical_pkg.is_dir()
            || self.project.starts_with(&canonical_pkg)
            || !matches_relative(path, &canonical_pkg, subpath)
        {
            return false;
        }
        self.is_allowed_package_target(&canonical_pkg, canonical_nm)
    }

    fn is_allowed_package_target(&mut self, canonical_pkg: &Path, canonical_nm: &Path) -> bool {
        if is_strict_descendant(canonical_pkg, canonical_nm)
            || is_strict_descendant(canonical_pkg, self.project)
        {
            return true;
        }
        if self
            .root_node_modules()
            .is_some_and(|root_nm| is_strict_descendant(canonical_pkg, root_nm))
        {
            return true;
        }
        self.ancestor_node_modules()
            .iter()
            .any(|anc_nm| is_strict_descendant(canonical_pkg, anc_nm))
    }

    fn root_node_modules(&mut self) -> Option<&Path> {
        let project = self.project;
        self.root_node_modules
            .get_or_insert_with(|| {
                let canonical = std::fs::canonicalize(project.join("node_modules")).ok()?;
                (canonical.is_dir() && !project.starts_with(&canonical)).then_some(canonical)
            })
            .as_deref()
    }

    fn ancestor_node_modules(&mut self) -> &[PathBuf] {
        let project = self.project;
        self.ancestor_node_modules.get_or_insert_with(|| {
            let mut dirs = Vec::new();
            for ancestor in project.ancestors().skip(1) {
                let candidate = ancestor.join("node_modules");
                if let Ok(canonical) = std::fs::canonicalize(&candidate) {
                    if canonical.is_dir() && !project.starts_with(&canonical) {
                        dirs.push(canonical);
                    }
                }
            }
            dirs
        })
    }
}

struct PhysicalModuleResolver<'a> {
    boundary: NodeModulesBoundary<'a>,
    seen_canonical: HashSet<PathBuf>,
}

impl<'a> PhysicalModuleResolver<'a> {
    fn new(project: &'a Path) -> Self {
        Self {
            boundary: NodeModulesBoundary::new(project),
            seen_canonical: HashSet::new(),
        }
    }

    fn resolve(&mut self, key: &str) -> Result<PathBuf, Error> {
        validate_key(key)?;
        let project = self.boundary.project();
        let path = canonicalize(&project.join(key))?;
        if !path.is_file() {
            return Err(non_canonical_artifact(key));
        }
        let valid = matches_relative(&path, project, key)
            || self.boundary.is_valid_node_modules_symlink(&path, key);
        if !valid {
            return Err(non_canonical_artifact(key));
        }
        if !self.seen_canonical.insert(path.clone()) {
            return Err(invalid(format!(
                "multiple module keys resolve to the same canonical file for {key:?}"
            )));
        }
        Ok(path)
    }
}

fn physical_output(project: &Path, key: &str) -> Result<PathBuf, Error> {
    validate_key(key)?;
    let path = canonicalize(&project.join(key))?;
    if !path.is_file() || !matches_relative(&path, project, key) {
        return Err(non_canonical_artifact(key));
    }
    Ok(path)
}

fn matches_relative(path: &Path, base: &Path, expected_key: &str) -> bool {
    let Ok(relative) = path.strip_prefix(base) else {
        return false;
    };
    let mut expected = expected_key.split('/');
    for component in relative.components() {
        let Component::Normal(segment) = component else {
            return false;
        };
        if expected.next().is_none_or(|part| segment != part) {
            return false;
        }
    }
    expected.next().is_none()
}

fn is_strict_descendant(path: &Path, base: &Path) -> bool {
    path != base && path.starts_with(base)
}

fn split_package_key(rest: &str) -> Option<(&str, &str)> {
    if rest.starts_with('@') {
        let scope_end = rest.find('/')?;
        if scope_end <= 1 {
            return None;
        }
        let after_scope = &rest[scope_end + 1..];
        let pkg_end = after_scope.find('/')?;
        let pkg_name = &after_scope[..pkg_end];
        let subpath = &after_scope[pkg_end + 1..];
        if pkg_name.is_empty() || pkg_name.starts_with('.') || subpath.is_empty() {
            return None;
        }
        Some((&rest[..scope_end + 1 + pkg_end], subpath))
    } else {
        let pkg_end = rest.find('/')?;
        let pkg_name = &rest[..pkg_end];
        let subpath = &rest[pkg_end + 1..];
        if pkg_name.is_empty() || pkg_name.starts_with('.') || subpath.is_empty() {
            return None;
        }
        Some((pkg_name, subpath))
    }
}

#[cold]
#[inline(never)]
fn non_canonical_artifact(key: &str) -> Error {
    invalid(format!(
        "artifact {key:?} is not a canonical project-relative regular file"
    ))
}

fn canonicalize(path: &Path) -> Result<PathBuf, Error> {
    std::fs::canonicalize(path).map_err(|source| Error::Read {
        path: path.to_owned(),
        source,
    })
}

fn validate_key(key: &str) -> Result<(), Error> {
    if !is_canonical_file_key(key)
        || key.contains(':')
        || key.split('/').any(|segment| matches!(segment, "." | ".."))
    {
        return Err(invalid(format!(
            "use a canonical project-relative path, not {key:?}"
        )));
    }
    Ok(())
}

fn charge(bytes: usize, remaining: usize) -> Result<usize, Error> {
    if bytes <= MODULE_LIMIT && bytes <= remaining {
        Ok(remaining - bytes)
    } else {
        Err(invalid(
            "source evidence exceeds 16 MiB per module or 64 MiB total",
        ))
    }
}

fn verify_hash(expected: &str, actual: &str, key: &str, stale: &'static str) -> Result<(), Error> {
    if !is_sha256(expected) {
        return Err(invalid(format!(
            "expected a lowercase SHA-256 hash for {key:?}"
        )));
    }
    if expected != actual {
        return Err(Error::Stale {
            code: stale,
            key: key.to_owned(),
        });
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}
