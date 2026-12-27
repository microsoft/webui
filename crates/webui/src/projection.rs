// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Build-time consumption of bundler-neutral state projection manifests.

use crate::error::WebUIError;
use crate::external_projection::NodeModulesBoundary;
use crate::ProjectionManifestSource;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use webui_parser::Diagnostic;
use webui_protocol::projection_manifest::{self, ProjectionComponent, ProjectionManifest};

/// Stable machine-readable projection diagnostic codes.
pub mod codes {
    /// Manifest or a declared physical file is missing/unreadable.
    pub const MANIFEST_UNREADABLE: &str = "PROJ-M001";
    /// Declared input content changed.
    pub const STALE_INPUT: &str = "PROJ-M003";
    /// Declared output content changed.
    pub const STALE_OUTPUT: &str = "PROJ-M004";
    /// Duplicate component ownership across fragments.
    pub const DUPLICATE_COMPONENT_OWNERSHIP: &str = "PROJ-M006";
    /// Same canonical artifact observed with conflicting hashes.
    pub const CONFLICTING_HASH: &str = "PROJ-M007";
    /// Missing, duplicate, unknown, or invalid manifest field/reference.
    pub const INVALID_FIELD: &str = "PROJ-M009";
    /// A compiled scripted component has no manifest entry.
    pub const MISSING_COVERAGE: &str = "PROJ-B001";
    /// Projection metadata was supplied to an incompatible plugin.
    pub const INCOMPATIBLE_PLUGIN: &str = "PROJ-B002";
    /// Manifest exceeds 16 MiB.
    pub const MANIFEST_TOO_LARGE: &str = "PROJ-S001";
    /// Root/path escapes or violates canonical syntax.
    pub const PATH_TRAVERSAL: &str = "PROJ-S003";
    /// Invalid SHA-256/virtual pairing.
    pub const INVALID_HASH_FORMAT: &str = "PROJ-S004";
}

const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
const MAX_MANIFEST_BYTES_USIZE: usize = 16 * 1024 * 1024;
const HASH_BUFFER_BYTES: usize = 16 * 1024;

/// One component's exact, validated client projection surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ComponentEntry {
    pub manifest_id: Arc<Path>,
    pub module: String,
    pub outputs: Vec<EntryClosureMember>,
    pub hydration_keys: Vec<String>,
    pub navigation_keys: Vec<String>,
    pub attr_properties: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum ArtifactIdentity {
    Physical(PathBuf),
    Virtual(String),
}

struct ValidatedFiles {
    manifest_values: BTreeMap<String, String>,
    identities: BTreeMap<ArtifactIdentity, String>,
    physical_paths: BTreeMap<String, PathBuf>,
    physical_checks: Vec<PhysicalArtifactCheck>,
}

/// One physical input/output hash check pinned from a preloaded disk or inline
/// manifest so finalization can re-verify exact artifact bytes without
/// re-reading manifest ownership from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PhysicalArtifactCheck {
    manifest_path: Arc<Path>,
    root: Arc<Path>,
    key: String,
    expected_hash: String,
    expected_canonical: PathBuf,
    kind: ArtifactKind,
}

impl PhysicalArtifactCheck {
    fn verify_with(&self, boundary: &mut NodeModulesBoundary<'_>) -> Result<PathBuf, WebUIError> {
        let joined = self.root.join(path_from_manifest_key(&self.key));
        let canonical = std::fs::canonicalize(&joined)
            .map_err(|_| missing_artifact(&self.manifest_path, self.kind, &self.key))?;
        let in_boundary = canonical.starts_with(&*self.root)
            || (matches!(self.kind, ArtifactKind::Input)
                && canonical.is_file()
                && boundary.is_valid_node_modules_symlink(&canonical, &self.key));
        if !in_boundary {
            return Err(path_error(&self.manifest_path, &self.key));
        }
        let actual_hash = hash_file(&canonical)
            .map_err(|_| missing_artifact(&self.manifest_path, self.kind, &self.key))?;
        if actual_hash != self.expected_hash {
            return Err(projection_error(
                self.kind.stale_code(),
                format!(
                    "projection manifest '{}' is stale: {} '{}' changed",
                    self.manifest_path.display(),
                    self.kind.label(),
                    self.key
                ),
                "Rebuild the client bundle so manifest hashes match the files on disk.",
            ));
        }
        Ok(canonical)
    }
}

/// Validated projection snapshot plus the physical input/output inventory
/// loaded from `Path`/`Inline` sources, allowing finalization to re-verify
/// artifact bytes and canonical identities against the exact pinned ownership
/// snapshot.
#[derive(Debug)]
pub(crate) struct PreloadedProjection {
    pub(crate) snapshot: Arc<ProjectionSnapshot>,
    physical_checks: Vec<PhysicalArtifactCheck>,
}

impl PreloadedProjection {
    /// Mark a snapshot loaded immediately before `apply_projection()` so
    /// zero-collision finalization avoids hashing the same physical artifacts
    /// twice back-to-back.
    pub(crate) fn mark_freshly_validated(&mut self) {
        self.physical_checks.clear();
    }

    pub(crate) fn revalidate_artifacts(&self) -> Result<(), WebUIError> {
        let mut boundary: Option<NodeModulesBoundary<'_>> = None;
        for check in &self.physical_checks {
            let active = match &mut boundary {
                Some(existing) if existing.project() == &*check.root => existing,
                slot => slot.insert(NodeModulesBoundary::new(&check.root)),
            };
            let canonical = check.verify_with(active)?;
            if canonical != check.expected_canonical {
                return Err(invalid_field(
                    &check.manifest_path,
                    &format!(
                        "{} '{}' resolved to a different canonical file after preload",
                        check.kind.label(),
                        check.key
                    ),
                ));
            }
        }
        Ok(())
    }
}

/// One entry output and its ordered static-import closure, retaining the
/// manifest-relative names needed to derive browser URLs. The snapshot map is
/// keyed separately by the entry's canonical physical path so independent
/// manifests may use identical relative names without colliding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EntryClosure {
    pub(crate) manifest_id: Arc<Path>,
    pub(crate) entry_key: String,
    pub(crate) members: Vec<EntryClosureMember>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EntryClosureMember {
    pub(crate) key: String,
    pub(crate) identity: PathBuf,
}

#[derive(Debug, Default)]
pub(crate) struct ProjectionSnapshot {
    pub(crate) components: BTreeMap<String, ComponentEntry>,
    /// Per-entry transitive static import closure, in the manifest's own
    /// build-root-relative key space and its own load order (largest first).
    ///
    /// Kept verbatim because only the bundler knows output sizes; resolving
    /// these to servable URLs is [`crate::module_preload`]'s job.
    pub(crate) entry_closures: BTreeMap<PathBuf, EntryClosure>,
    /// True when any manifest input retains `@microsoft/webui-framework/lazy-prefetch.js`.
    pub(crate) uses_lazy_prefetch: bool,
    artifacts: BTreeMap<ArtifactIdentity, String>,
}

/// Load, validate, and merge all disk manifest fragments.
pub(crate) fn load_and_merge(
    sources: &[ProjectionManifestSource],
) -> Result<Option<Arc<ProjectionSnapshot>>, WebUIError> {
    load_and_merge_preloaded(sources).map(|loaded| loaded.map(|preloaded| preloaded.snapshot))
}

/// Load, validate, and merge manifest fragments while retaining the exact
/// physical input/output checks from `Path`/`Inline` sources so finalization
/// can re-verify artifact bytes without re-reading ownership from disk.
pub(crate) fn load_and_merge_preloaded(
    sources: &[ProjectionManifestSource],
) -> Result<Option<PreloadedProjection>, WebUIError> {
    if sources.is_empty() {
        return Ok(None);
    }

    if sources.len() == 1 {
        let (snapshot, physical_checks) = load_source_with_checks(&sources[0])?;
        return Ok(Some(PreloadedProjection {
            snapshot,
            physical_checks,
        }));
    }

    let mut components = BTreeMap::new();
    let mut artifacts = BTreeMap::new();
    let mut entry_closures: BTreeMap<PathBuf, EntryClosure> = BTreeMap::new();
    let mut uses_lazy_prefetch = false;
    let mut physical_checks = Vec::new();
    for source in sources {
        let (fragment, fragment_checks) = load_source_with_checks(source)?;
        uses_lazy_prefetch |= fragment.uses_lazy_prefetch;
        for (tag, entry) in &fragment.components {
            if components.insert(tag.clone(), entry.clone()).is_some() {
                return Err(projection_error(
                    codes::DUPLICATE_COMPONENT_OWNERSHIP,
                    format!("component <{tag}> is declared by more than one projection manifest"),
                    "Each custom-element tag must be owned by exactly one manifest fragment.",
                ));
            }
        }
        for (entry_identity, closure) in &fragment.entry_closures {
            // Two fragments describing the same output must agree. Identical
            // repeats are fine (one bundler run feeding several manifests);
            // differing ones mean the fragments came from different builds,
            // and picking either would emit preloads for chunks that may not
            // exist.
            match entry_closures.get(entry_identity) {
                Some(existing) if !same_closure_artifacts(existing, closure) => {
                    return Err(conflicting_entry_closure(&closure.entry_key));
                }
                Some(_) => {}
                None => {
                    entry_closures.insert(entry_identity.clone(), closure.clone());
                }
            }
        }
        merge_artifact_refs(&mut artifacts, &fragment.artifacts)?;
        physical_checks.extend(fragment_checks);
    }
    Ok(Some(PreloadedProjection {
        snapshot: Arc::new(ProjectionSnapshot {
            components,
            entry_closures,
            uses_lazy_prefetch,
            artifacts,
        }),
        physical_checks,
    }))
}

fn load_source_with_checks(
    source: &ProjectionManifestSource,
) -> Result<(Arc<ProjectionSnapshot>, Vec<PhysicalArtifactCheck>), WebUIError> {
    match source {
        ProjectionManifestSource::Path(path) => {
            let (snapshot, checks) = load_fragment_path(path)?;
            Ok((Arc::new(snapshot), checks))
        }
        ProjectionManifestSource::Inline {
            manifest_path,
            json,
        } => {
            let (snapshot, checks) = load_fragment_bytes(manifest_path, json.as_bytes())?;
            Ok((Arc::new(snapshot), checks))
        }
        ProjectionManifestSource::Prepared(prepared) => {
            Ok((Arc::clone(&prepared.snapshot), Vec::new()))
        }
        ProjectionManifestSource::Pending(pending) => pending
            .wait()
            .map(|prepared| (prepared.snapshot, Vec::new())),
    }
}

fn load_fragment_path(
    path: &Path,
) -> Result<(ProjectionSnapshot, Vec<PhysicalArtifactCheck>), WebUIError> {
    let metadata = std::fs::metadata(path).map_err(|_| manifest_unreadable(path))?;
    if metadata.len() > MAX_MANIFEST_BYTES {
        return Err(projection_error(
            codes::MANIFEST_TOO_LARGE,
            format!(
                "projection manifest '{}' is {} bytes, exceeding the 16 MiB limit",
                path.display(),
                metadata.len()
            ),
            "Projection manifests contain only hashes and exact key metadata; verify the bundler adapter output.",
        ));
    }

    let bytes = std::fs::read(path).map_err(|_| manifest_unreadable(path))?;
    load_fragment_bytes(path, &bytes)
}

fn load_fragment_bytes(
    path: &Path,
    bytes: &[u8],
) -> Result<(ProjectionSnapshot, Vec<PhysicalArtifactCheck>), WebUIError> {
    if bytes.len() > MAX_MANIFEST_BYTES_USIZE {
        return Err(projection_error(
            codes::MANIFEST_TOO_LARGE,
            format!(
                "projection manifest '{}' is {} bytes, exceeding the 16 MiB limit",
                path.display(),
                bytes.len()
            ),
            "Projection manifests contain only hashes and exact key metadata; verify the bundler adapter output.",
        ));
    }
    let raw = ProjectionManifest::from_slice(bytes)
        .map_err(|error| shared_manifest_error(path, &error))?;

    let manifest_path = canonical_manifest_location(path)?;
    let root = resolve_root(&manifest_path, &raw.root)?;
    let shared_manifest_path: Arc<Path> = Arc::from(path);
    let shared_root: Arc<Path> = Arc::from(root.as_path());
    let inputs = validate_files(
        &shared_manifest_path,
        &shared_root,
        raw.inputs,
        ArtifactKind::Input,
    )?;
    let outputs = validate_files(
        &shared_manifest_path,
        &shared_root,
        raw.outputs,
        ArtifactKind::Output,
    )?;
    let manifest_id: Arc<Path> = Arc::from(manifest_path.as_path());
    let entry_closures = qualify_entry_closures(
        path,
        &manifest_id,
        raw.entry_closures,
        &outputs.physical_paths,
    )?;
    let components = validate_components(
        path,
        raw.components,
        &inputs.manifest_values,
        &outputs.manifest_values,
    )?;

    let uses_lazy_prefetch = inputs.manifest_values.keys().any(|key| {
        key.ends_with("/lazy-prefetch-entry.js")
            || key.ends_with("/lazy-prefetch-entry.ts")
            || key.ends_with("/lazy-prefetch.js")
    });
    let mut artifacts = inputs.identities;
    merge_artifacts(&mut artifacts, outputs.identities)?;
    let mut physical_checks =
        Vec::with_capacity(inputs.physical_checks.len() + outputs.physical_checks.len());
    physical_checks.extend(inputs.physical_checks);
    physical_checks.extend(outputs.physical_checks);
    let output_paths = outputs.physical_paths;
    let runtime_components = components
        .into_iter()
        .map(|(tag, entry)| {
            let qualified_outputs = entry
                .outputs
                .into_iter()
                .filter_map(|key| {
                    output_paths.get(&key).map(|identity| EntryClosureMember {
                        key,
                        identity: identity.clone(),
                    })
                })
                .collect();
            (
                tag,
                ComponentEntry {
                    manifest_id: Arc::clone(&manifest_id),
                    module: entry.module,
                    outputs: qualified_outputs,
                    hydration_keys: entry.hydration_keys,
                    navigation_keys: entry.navigation_keys,
                    attr_properties: entry.attr_properties,
                },
            )
        })
        .collect();
    Ok((
        ProjectionSnapshot {
            components: runtime_components,
            entry_closures,
            uses_lazy_prefetch,
            artifacts,
        },
        physical_checks,
    ))
}

fn canonical_manifest_location(path: &Path) -> Result<PathBuf, WebUIError> {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return Ok(canonical);
    }
    let parent = path
        .parent()
        .filter(|value| !value.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let parent = std::fs::canonicalize(parent).map_err(|_| manifest_unreadable(path))?;
    let file_name = path.file_name().ok_or_else(|| manifest_unreadable(path))?;
    Ok(parent.join(file_name))
}

fn resolve_root(manifest_path: &Path, raw: &str) -> Result<PathBuf, WebUIError> {
    if raw.contains('\\') || raw.is_empty() {
        return Err(path_error(manifest_path, raw));
    }
    let parent_count = if raw == "." {
        0
    } else {
        let segments: Vec<&str> = raw.split('/').collect();
        if segments.len() > projection_manifest::MAX_ROOT_PARENTS
            || segments.iter().any(|segment| *segment != "..")
        {
            return Err(path_error(manifest_path, raw));
        }
        segments.len()
    };

    let mut root = manifest_path
        .parent()
        .ok_or_else(|| path_error(manifest_path, raw))?
        .to_path_buf();
    for _ in 0..parent_count {
        if !root.pop() {
            return Err(path_error(manifest_path, raw));
        }
    }
    let root = std::fs::canonicalize(&root).map_err(|_| manifest_unreadable(&root))?;
    if !manifest_path.starts_with(&root) {
        return Err(path_error(manifest_path, raw));
    }
    Ok(root)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArtifactKind {
    Input,
    Output,
}

impl ArtifactKind {
    const fn stale_code(self) -> &'static str {
        match self {
            Self::Input => codes::STALE_INPUT,
            Self::Output => codes::STALE_OUTPUT,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Output => "output",
        }
    }
}

fn validate_files(
    manifest_path: &Arc<Path>,
    root: &Arc<Path>,
    declared: BTreeMap<String, String>,
    kind: ArtifactKind,
) -> Result<ValidatedFiles, WebUIError> {
    let mut values = BTreeMap::new();
    let mut identities = BTreeMap::new();
    let mut physical_paths = BTreeMap::new();
    let mut physical_checks = Vec::new();
    let mut boundary = NodeModulesBoundary::new(root);

    for (key, expected_hash) in declared {
        if projection_manifest::is_virtual_key(&key) {
            if matches!(kind, ArtifactKind::Output) {
                return Err(projection_error(
                    codes::INVALID_HASH_FORMAT,
                    format!(
                        "disk projection manifest '{}' declares virtual output '{key}'",
                        manifest_path.display()
                    ),
                    "Disk manifests must hash exact emitted output bytes; virtual outputs are reserved for in-memory hosts.",
                ));
            }
            identities.insert(
                ArtifactIdentity::Virtual(key.clone()),
                expected_hash.clone(),
            );
            values.insert(key, expected_hash);
            continue;
        }

        if !projection_manifest::is_canonical_file_key(&key) {
            return Err(path_error(manifest_path, &key));
        }
        if !projection_manifest::is_sha256(&expected_hash) {
            return Err(invalid_hash(manifest_path, &key));
        }
        let mut check = PhysicalArtifactCheck {
            manifest_path: Arc::clone(manifest_path),
            root: Arc::clone(root),
            key: key.clone(),
            expected_hash: expected_hash.clone(),
            expected_canonical: PathBuf::new(),
            kind,
        };
        let canonical = check.verify_with(&mut boundary)?;
        check.expected_canonical = canonical.clone();

        physical_paths.insert(key.clone(), canonical.clone());
        let identity = ArtifactIdentity::Physical(canonical);
        if identities.insert(identity, expected_hash.clone()).is_some() {
            return Err(invalid_field(
                manifest_path,
                &format!(
                    "multiple keys resolve to the same canonical {} file",
                    kind.label()
                ),
            ));
        }
        physical_checks.push(check);
        values.insert(key, expected_hash);
    }

    Ok(ValidatedFiles {
        manifest_values: values,
        identities,
        physical_paths,
        physical_checks,
    })
}

fn qualify_entry_closures(
    manifest_path: &Path,
    manifest_id: &Arc<Path>,
    declared: BTreeMap<String, Vec<String>>,
    outputs: &BTreeMap<String, PathBuf>,
) -> Result<BTreeMap<PathBuf, EntryClosure>, WebUIError> {
    let mut qualified = BTreeMap::new();
    for (entry_key, members) in declared {
        let Some(entry_identity) = outputs.get(&entry_key) else {
            return Err(invalid_field(
                manifest_path,
                &format!("entryClosures references undeclared output '{entry_key}'"),
            ));
        };
        let mut qualified_members = Vec::with_capacity(members.len());
        for key in members {
            let Some(identity) = outputs.get(&key) else {
                return Err(invalid_field(
                    manifest_path,
                    &format!("entryClosures references undeclared output '{key}'"),
                ));
            };
            qualified_members.push(EntryClosureMember {
                key,
                identity: identity.clone(),
            });
        }
        qualified.insert(
            entry_identity.clone(),
            EntryClosure {
                manifest_id: Arc::clone(manifest_id),
                entry_key,
                members: qualified_members,
            },
        );
    }
    Ok(qualified)
}

fn same_closure_artifacts(left: &EntryClosure, right: &EntryClosure) -> bool {
    left.members.len() == right.members.len()
        && left
            .members
            .iter()
            .zip(&right.members)
            .all(|(left, right)| left.identity == right.identity)
}

fn validate_components(
    manifest_path: &Path,
    declared: BTreeMap<String, ProjectionComponent>,
    inputs: &BTreeMap<String, String>,
    outputs: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, ProjectionComponent>, WebUIError> {
    let mut validated = BTreeMap::new();
    for (tag, entry) in declared {
        if projection_manifest::is_virtual_key(&entry.module)
            || inputs
                .get(&entry.module)
                .is_none_or(|hash| hash == "virtual")
        {
            return Err(invalid_field(
                manifest_path,
                &format!(
                    "component <{tag}> module '{}' is not a physical inputs entry",
                    entry.module
                ),
            ));
        }
        for output in &entry.outputs {
            if outputs.get(output).is_none_or(|hash| hash == "virtual") {
                return Err(invalid_field(
                    manifest_path,
                    &format!("component <{tag}> references undeclared physical output '{output}'"),
                ));
            }
        }
        // Reinsert after disk-only checks; shared validation already proved
        // tag syntax, references, ordering, and hydration/navigation subset.
        validated.insert(tag, entry);
    }
    Ok(validated)
}

fn merge_artifacts(
    target: &mut BTreeMap<ArtifactIdentity, String>,
    source: BTreeMap<ArtifactIdentity, String>,
) -> Result<(), WebUIError> {
    for (identity, hash) in source {
        if let Some(existing) = target.get(&identity) {
            if existing != &hash {
                return Err(conflicting_artifact_hash());
            }
        } else {
            target.insert(identity, hash);
        }
    }
    Ok(())
}

fn merge_artifact_refs(
    target: &mut BTreeMap<ArtifactIdentity, String>,
    source: &BTreeMap<ArtifactIdentity, String>,
) -> Result<(), WebUIError> {
    for (identity, hash) in source {
        if let Some(existing) = target.get(identity) {
            if existing != hash {
                return Err(conflicting_artifact_hash());
            }
        } else {
            target.insert(identity.clone(), hash.clone());
        }
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn conflicting_artifact_hash() -> WebUIError {
    projection_error(
        codes::CONFLICTING_HASH,
        "projection manifest fragments observed one canonical artifact with conflicting hashes",
        "Rebuild all fragments from one consistent source/output snapshot.",
    )
}

#[cold]
#[inline(never)]
fn conflicting_entry_closure(entry: &str) -> WebUIError {
    projection_error(
        codes::CONFLICTING_HASH,
        format!("projection manifest fragments disagree on the import closure of output '{entry}'"),
        "Rebuild all fragments from one consistent source/output snapshot.",
    )
}

/// Require exact metadata for every compiled scripted component.
pub(crate) fn validate_coverage(
    merged: &BTreeMap<String, ComponentEntry>,
    scripted_tags: &[&str],
) -> Result<(), WebUIError> {
    let mut missing: Vec<&str> = scripted_tags
        .iter()
        .copied()
        .filter(|tag| !merged.contains_key(*tag))
        .collect();
    missing.sort_unstable();
    missing.dedup();
    if missing.is_empty() {
        return Ok(());
    }

    let mut names = String::with_capacity(missing.len() * 16);
    for (index, tag) in missing.iter().enumerate() {
        if index > 0 {
            names.push_str(", ");
        }
        names.push('<');
        names.push_str(tag);
        names.push('>');
    }
    Err(projection_error(
        codes::MISSING_COVERAGE,
        format!(
            "scripted component(s) compiled into the protocol have no projection entry: {names}"
        ),
        "Bundle every compiled scripted component with a projection adapter, or provide its separate manifest fragment.",
    ))
}

/// Union client keys with Rust template roots.
pub(crate) fn union_keys(left: &[String], right: &[String]) -> Vec<String> {
    let mut keys = Vec::with_capacity(left.len() + right.len());
    keys.extend_from_slice(left);
    keys.extend_from_slice(right);
    keys.sort_unstable();
    keys.dedup();
    keys
}

pub(crate) fn hash_file(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; HASH_BUFFER_BYTES];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    Ok(format_digest(digest.finalize().as_slice()))
}

#[cfg(test)]
fn hash_bytes(bytes: &[u8]) -> String {
    format_digest(Sha256::digest(bytes).as_slice())
}

fn format_digest(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(71);
    output.push_str("sha256:");
    for byte in bytes {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    output
}

fn path_from_manifest_key(value: &str) -> PathBuf {
    let mut path = PathBuf::new();
    for segment in value.split('/') {
        path.push(segment);
    }
    path
}

#[cold]
#[inline(never)]
fn projection_error(
    code: &'static str,
    title: impl Into<String>,
    help: impl Into<String>,
) -> WebUIError {
    let diagnostic = Diagnostic::error(title.into()).code(code).help(help.into());
    WebUIError::Projection(Box::new(diagnostic))
}

#[cold]
#[inline(never)]
fn manifest_unreadable(path: &Path) -> WebUIError {
    projection_error(
        codes::MANIFEST_UNREADABLE,
        format!(
            "projection manifest or declared file '{}' is missing or unreadable",
            path.display()
        ),
        "Run the client bundler successfully and pass the completed manifest path.",
    )
}

#[cold]
#[inline(never)]
fn shared_manifest_error(
    path: &Path,
    source: &projection_manifest::ProjectionManifestError,
) -> WebUIError {
    projection_error(
        source.code(),
        format!(
            "projection manifest '{}' is invalid: {source}",
            path.display()
        ),
        "Regenerate the manifest with a conformant projection adapter instead of editing it.",
    )
}

#[cold]
#[inline(never)]
fn invalid_field(path: &Path, detail: &str) -> WebUIError {
    projection_error(
        codes::INVALID_FIELD,
        format!(
            "projection manifest '{}' has an invalid field: {detail}",
            path.display()
        ),
        "Regenerate the manifest with a compatible @microsoft/webui projection adapter.",
    )
}

#[cold]
#[inline(never)]
fn invalid_hash(path: &Path, field: &str) -> WebUIError {
    projection_error(
        codes::INVALID_HASH_FORMAT,
        format!(
            "projection manifest '{}' has an invalid hash for '{field}'",
            path.display()
        ),
        "Use sha256:<64 lowercase hex> for physical files and virtual only with a virtual: key.",
    )
}

#[cold]
#[inline(never)]
fn path_error(path: &Path, field: &str) -> WebUIError {
    projection_error(
        codes::PATH_TRAVERSAL,
        format!(
            "projection manifest '{}' declares an unsafe or non-canonical path '{field}'",
            path.display()
        ),
        "Use a parent-only root and root-relative forward-slash file keys without . or .. segments.",
    )
}

#[cold]
#[inline(never)]
fn missing_artifact(path: &Path, kind: ArtifactKind, key: &str) -> WebUIError {
    projection_error(
        codes::MANIFEST_UNREADABLE,
        format!(
            "projection manifest '{}' references missing {} '{key}'",
            path.display(),
            kind.label()
        ),
        "Rebuild the client bundle and consume the manifest only after its atomic write completes.",
    )
}

/// Build the incompatible-plugin diagnostic.
#[cold]
#[inline(never)]
pub(crate) fn incompatible_plugin_error() -> WebUIError {
    projection_error(
        codes::INCOMPATIBLE_PLUGIN,
        "projection manifests require the WebUI plugin",
        "Select Plugin::WebUI or remove projection_manifests; default and FAST plugins preserve full state.",
    )
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::fs;
    use webui_protocol::projection_manifest::{ProjectionAdapter, ProjectionProducer};

    pub(crate) fn write_manifest(dir: &Path, name: &str, contents: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, contents).unwrap();
        path
    }

    pub(crate) fn build_valid_manifest_json(
        dir: &Path,
        inputs: &[(&str, &str)],
        outputs: &[(&str, &str)],
        components: &[(&str, &str, &[&str], &[&str], &[&str])],
    ) -> String {
        let mut input_hashes = BTreeMap::new();
        for (name, content) in inputs {
            write_fixture(dir, name, content);
            input_hashes.insert((*name).to_string(), hash_bytes(content.as_bytes()));
        }
        let mut output_hashes = BTreeMap::new();
        for (name, content) in outputs {
            write_fixture(dir, name, content);
            output_hashes.insert((*name).to_string(), hash_bytes(content.as_bytes()));
        }
        let mut entries = BTreeMap::new();
        for (tag, module, component_outputs, hydration_keys, navigation_keys) in components {
            entries.insert(
                (*tag).to_string(),
                ProjectionComponent {
                    module: (*module).to_string(),
                    outputs: component_outputs
                        .iter()
                        .map(|value| (*value).to_string())
                        .collect(),
                    hydration_keys: hydration_keys
                        .iter()
                        .map(|value| (*value).to_string())
                        .collect(),
                    navigation_keys: navigation_keys
                        .iter()
                        .map(|value| (*value).to_string())
                        .collect(),
                    ..Default::default()
                },
            );
        }
        let mut manifest = ProjectionManifest {
            schema: projection_manifest::SCHEMA_ID.to_string(),
            producer: ProjectionProducer {
                name: projection_manifest::PRODUCER_NAME.to_string(),
                version: "0.0.18".to_string(),
            },
            adapter: ProjectionAdapter {
                name: "test".to_string(),
                bundler: "test@1.0.0".to_string(),
            },
            root: ".".to_string(),
            analysis_hash: format!("sha256:{}", "1".repeat(64)),
            build_id: String::new(),
            outputs: output_hashes,
            inputs: input_hashes,
            components: entries,
            entry_closures: BTreeMap::new(),
        };
        manifest.build_id = manifest.compute_build_id();
        serde_json::to_string(&manifest).unwrap()
    }

    fn write_fixture(dir: &Path, name: &str, content: &str) {
        let path = dir.join(path_from_manifest_key(name));
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{build_valid_manifest_json, write_manifest};
    use super::*;
    use std::fs;
    use tempfile::TempDir;
    use webui_protocol::projection_manifest::{ProjectionAdapter, ProjectionProducer};

    #[test]
    fn loads_valid_exact_and_empty_surfaces() {
        let dir = TempDir::new().unwrap();
        let json = build_valid_manifest_json(
            dir.path(),
            &[("src/card.ts", "source"), ("src/static.ts", "static")],
            &[("dist/index.js", "output")],
            &[
                (
                    "demo-card",
                    "src/card.ts",
                    &["dist/index.js"],
                    &["count", "name"],
                    &["count", "name"],
                ),
                ("static-card", "src/static.ts", &["dist/index.js"], &[], &[]),
            ],
        );
        let manifest = write_manifest(dir.path(), "projection.json", &json);
        let merged = load_and_merge(&[manifest.into()]).unwrap().unwrap();
        assert_eq!(
            merged.components["demo-card"].hydration_keys,
            ["count", "name"]
        );
        assert_eq!(
            merged.components["demo-card"].navigation_keys,
            ["count", "name"]
        );
        assert!(merged.components["static-card"].hydration_keys.is_empty());
        assert!(merged.components["static-card"].navigation_keys.is_empty());
    }

    #[test]
    fn loads_inline_manifest_with_logical_path() {
        let dir = TempDir::new().unwrap();
        let json = build_valid_manifest_json(
            dir.path(),
            &[("src/card.ts", "source")],
            &[("dist/index.js", "output")],
            &[(
                "demo-card",
                "src/card.ts",
                &["dist/index.js"],
                &["name"],
                &["name"],
            )],
        );
        let source = ProjectionManifestSource::Inline {
            manifest_path: dir.path().join("projection.json"),
            json,
        };
        let merged = load_and_merge(&[source]).unwrap().unwrap();
        assert_eq!(merged.components["demo-card"].hydration_keys, ["name"]);
    }

    #[test]
    fn root_allows_dist_manifest_to_validate_src_and_dist_files() {
        let project = TempDir::new().unwrap();
        fs::create_dir_all(project.path().join("src")).unwrap();
        fs::create_dir_all(project.path().join("dist")).unwrap();
        fs::write(project.path().join("src/card.ts"), "source").unwrap();
        fs::write(project.path().join("dist/index.js"), "output").unwrap();

        let input_hash = hash_file(&project.path().join("src/card.ts")).unwrap();
        let output_hash = hash_file(&project.path().join("dist/index.js")).unwrap();
        let inputs = BTreeMap::from([("src/card.ts".to_string(), input_hash)]);
        let outputs = BTreeMap::from([("dist/index.js".to_string(), output_hash)]);
        let components = BTreeMap::from([(
            "demo-card".to_string(),
            ProjectionComponent {
                module: "src/card.ts".to_string(),
                outputs: vec!["dist/index.js".to_string()],
                hydration_keys: vec!["name".to_string()],
                navigation_keys: vec!["name".to_string()],
                ..Default::default()
            },
        )]);
        let mut projection = ProjectionManifest {
            schema: projection_manifest::SCHEMA_ID.to_string(),
            producer: ProjectionProducer {
                name: projection_manifest::PRODUCER_NAME.to_string(),
                version: "0.0.18".to_string(),
            },
            adapter: ProjectionAdapter {
                name: "test".to_string(),
                bundler: "test@1.0.0".to_string(),
            },
            root: "..".to_string(),
            analysis_hash: format!("sha256:{}", "1".repeat(64)),
            build_id: String::new(),
            outputs,
            inputs,
            components,
            entry_closures: BTreeMap::new(),
        };
        projection.build_id = projection.compute_build_id();
        let json = serde_json::to_string(&projection).unwrap();
        let manifest = write_manifest(&project.path().join("dist"), "projection.json", &json);
        assert!(load_and_merge(&[manifest.into()]).is_ok());
    }

    #[test]
    fn rejects_stale_input_and_output() {
        let dir = TempDir::new().unwrap();
        let json = build_valid_manifest_json(
            dir.path(),
            &[("src/card.ts", "source")],
            &[("dist/index.js", "output")],
            &[(
                "demo-card",
                "src/card.ts",
                &["dist/index.js"],
                &["name"],
                &["name"],
            )],
        );
        let input_manifest = write_manifest(dir.path(), "input.json", &json);
        fs::write(dir.path().join("src/card.ts"), "changed").unwrap();
        assert_error_code(
            &load_and_merge(&[input_manifest.into()]).unwrap_err(),
            codes::STALE_INPUT,
        );

        let json = build_valid_manifest_json(
            dir.path(),
            &[("src/card.ts", "source")],
            &[("dist/index.js", "output")],
            &[(
                "demo-card",
                "src/card.ts",
                &["dist/index.js"],
                &["name"],
                &["name"],
            )],
        );
        let output_manifest = write_manifest(dir.path(), "output.json", &json);
        fs::write(dir.path().join("dist/index.js"), "changed").unwrap();
        assert_error_code(
            &load_and_merge(&[output_manifest.into()]).unwrap_err(),
            codes::STALE_OUTPUT,
        );
    }

    #[test]
    fn rejects_path_traversal_virtual_bypass_and_bad_references() {
        let dir = TempDir::new().unwrap();
        let base = format!(
            r#""schema":"{}","producer":{{"name":"{}","version":"0.0.18"}},"adapter":{{"name":"test","bundler":"test@1.0.0"}},"root":".","analysisHash":"sha256:{}","buildId":"sha256:{}""#,
            projection_manifest::SCHEMA_ID,
            projection_manifest::PRODUCER_NAME,
            "1".repeat(64),
            "2".repeat(64)
        );
        let traversal = write_manifest(
            dir.path(),
            "traversal.json",
            &format!(
                r#"{{{base},"outputs":{{}},"inputs":{{"../secret.ts":"sha256:{}"}},"components":{{}}}}"#,
                "3".repeat(64)
            ),
        );
        assert_error_code(
            &load_and_merge(&[traversal.into()]).unwrap_err(),
            codes::PATH_TRAVERSAL,
        );

        let virtual_output = write_manifest(
            dir.path(),
            "virtual-output.json",
            &format!(
                r#"{{{base},"outputs":{{"dist/index.js":"virtual"}},"inputs":{{}},"components":{{}}}}"#
            ),
        );
        assert_error_code(
            &load_and_merge(&[virtual_output.into()]).unwrap_err(),
            codes::INVALID_HASH_FORMAT,
        );

        let invalid_reference = write_manifest(
            dir.path(),
            "reference.json",
            &format!(
                r#"{{{base},"outputs":{{}},"inputs":{{}},"components":{{"demo-card":{{"module":"src/card.ts","outputs":["dist/index.js"],"hydrationKeys":[],"navigationKeys":[]}}}}}}"#
            ),
        );
        assert_error_code(
            &load_and_merge(&[invalid_reference.into()]).unwrap_err(),
            codes::INVALID_FIELD,
        );
    }

    #[test]
    fn rejects_duplicate_json_keys_and_duplicate_component_ownership() {
        let dir = TempDir::new().unwrap();
        let duplicate_key = write_manifest(
            dir.path(),
            "duplicate-key.json",
            r#"{"schema":"webui.state-projection/v1","schema":"webui.state-projection/v1"}"#,
        );
        assert_error_code(
            &load_and_merge(&[duplicate_key.into()]).unwrap_err(),
            codes::INVALID_FIELD,
        );

        let json = build_valid_manifest_json(
            dir.path(),
            &[("src/card.ts", "source")],
            &[("dist/index.js", "output")],
            &[(
                "demo-card",
                "src/card.ts",
                &["dist/index.js"],
                &["name"],
                &["name"],
            )],
        );
        let first = write_manifest(dir.path(), "first.json", &json);
        let second = write_manifest(dir.path(), "second.json", &json);
        assert_error_code(
            &load_and_merge(&[first.into(), second.into()]).unwrap_err(),
            codes::DUPLICATE_COMPONENT_OWNERSHIP,
        );
    }

    #[test]
    fn same_relative_names_under_different_roots_do_not_conflict() {
        let first_dir = TempDir::new().unwrap();
        let first_json = build_valid_manifest_json(
            first_dir.path(),
            &[("src/card.ts", "first")],
            &[
                ("dist/index.js", "first-output"),
                ("chunks/shared.js", "first-shared"),
            ],
            &[("first-card", "src/card.ts", &["dist/index.js"], &[], &[])],
        );
        let mut first_manifest: ProjectionManifest = serde_json::from_str(&first_json).unwrap();
        first_manifest.entry_closures.insert(
            "dist/index.js".to_string(),
            vec!["chunks/shared.js".to_string()],
        );
        first_manifest.build_id = first_manifest.compute_build_id();
        let first_json = serde_json::to_string(&first_manifest).unwrap();
        let first = write_manifest(first_dir.path(), "projection.json", &first_json);

        let second_dir = TempDir::new().unwrap();
        let second_json = build_valid_manifest_json(
            second_dir.path(),
            &[("src/card.ts", "second")],
            &[
                ("dist/index.js", "second-output"),
                ("chunks/shared.js", "second-shared"),
            ],
            &[("second-card", "src/card.ts", &["dist/index.js"], &[], &[])],
        );
        let mut second_manifest: ProjectionManifest = serde_json::from_str(&second_json).unwrap();
        second_manifest.entry_closures.insert(
            "dist/index.js".to_string(),
            vec!["chunks/shared.js".to_string()],
        );
        second_manifest.build_id = second_manifest.compute_build_id();
        let second_json = serde_json::to_string(&second_manifest).unwrap();
        let second = write_manifest(second_dir.path(), "projection.json", &second_json);

        let merged = load_and_merge(&[first.into(), second.into()])
            .unwrap()
            .unwrap();
        assert!(merged.components.contains_key("first-card"));
        assert!(merged.components.contains_key("second-card"));
        assert_eq!(
            merged.entry_closures.len(),
            2,
            "entry closure identity is canonical, not root-relative"
        );
    }

    #[test]
    fn prepared_snapshot_is_shared_and_preserves_artifact_conflicts() {
        let dir = TempDir::new().unwrap();
        let first_json = build_valid_manifest_json(
            dir.path(),
            &[("src/shared.ts", "first-source")],
            &[("dist/shared.js", "first-output")],
            &[],
        );
        let first = write_manifest(dir.path(), "first.json", &first_json);
        let prepared = crate::prepare_projection_manifests(&[first.into()]).unwrap();

        let loaded = load_and_merge(&[ProjectionManifestSource::Prepared(prepared.clone())])
            .unwrap()
            .unwrap();
        assert!(Arc::ptr_eq(&loaded, &prepared.snapshot));

        fs::write(dir.path().join("src/shared.ts"), "second-source").unwrap();
        fs::write(dir.path().join("dist/shared.js"), "second-output").unwrap();
        let second_json = build_valid_manifest_json(
            dir.path(),
            &[("src/shared.ts", "second-source")],
            &[("dist/shared.js", "second-output")],
            &[],
        );
        let second = write_manifest(dir.path(), "second.json", &second_json);

        assert_error_code(
            &load_and_merge(&[ProjectionManifestSource::Prepared(prepared), second.into()])
                .unwrap_err(),
            codes::CONFLICTING_HASH,
        );
    }

    #[test]
    fn validates_coverage_and_key_union() {
        let merged = BTreeMap::from([(
            "demo-card".to_string(),
            ComponentEntry {
                manifest_id: Arc::from(Path::new("manifest.json")),
                module: "demo-card.ts".to_string(),
                outputs: vec![EntryClosureMember {
                    key: "dist/index.js".to_string(),
                    identity: PathBuf::from("dist/index.js"),
                }],
                hydration_keys: vec!["client".to_string()],
                navigation_keys: vec!["client".to_string()],
                attr_properties: BTreeMap::new(),
            },
        )]);
        assert!(validate_coverage(&merged, &["demo-card"]).is_ok());
        assert_error_code(
            &validate_coverage(&merged, &["demo-card", "missing-card"]).unwrap_err(),
            codes::MISSING_COVERAGE,
        );
        assert_eq!(
            union_keys(
                &["client".to_string(), "shared".to_string()],
                &["server".to_string(), "shared".to_string()]
            ),
            ["client", "server", "shared"]
        );
    }

    #[test]
    fn preloaded_revalidation_rejects_canonical_identity_drift() {
        let dir = TempDir::new().unwrap();
        let json = build_valid_manifest_json(
            dir.path(),
            &[("src/card.ts", "source")],
            &[
                ("dist/a.js", "identical-bytes"),
                ("dist/b.js", "identical-bytes"),
            ],
            &[(
                "demo-card",
                "src/card.ts",
                &["dist/a.js", "dist/b.js"],
                &["name"],
                &["name"],
            )],
        );
        let manifest = write_manifest(dir.path(), "projection.json", &json);
        let preloaded = load_and_merge_preloaded(&[manifest.into()])
            .unwrap()
            .unwrap();
        assert!(preloaded.revalidate_artifacts().is_ok());

        // On Unix (and Windows when symlink privileges are enabled), verify
        // replacing dist/b.js with an in-root symlink to dist/a.js is rejected
        // even though both files carry identical SHA-256 bytes.
        let path_a = dir.path().join("dist/a.js");
        let path_b = dir.path().join("dist/b.js");
        #[cfg(unix)]
        {
            fs::remove_file(&path_b).unwrap();
            std::os::unix::fs::symlink(&path_a, &path_b).unwrap();
            assert_error_code(
                &preloaded.revalidate_artifacts().unwrap_err(),
                codes::INVALID_FIELD,
            );
        }
        #[cfg(not(unix))]
        {
            #[cfg(windows)]
            {
                fs::remove_file(&path_b).unwrap();
                if std::os::windows::fs::symlink_file(&path_a, &path_b).is_ok() {
                    assert_error_code(
                        &preloaded.revalidate_artifacts().unwrap_err(),
                        codes::INVALID_FIELD,
                    );
                    return;
                }
                fs::write(&path_b, "identical-bytes").unwrap();
            }
            // Fallback when OS symlink creation is unprivileged: pin b.js to
            // a.js's canonical path to verify identity mismatch rejection.
            let mut preloaded = preloaded;
            let canon_a = std::fs::canonicalize(&path_a).unwrap();
            let b_check = preloaded
                .physical_checks
                .iter_mut()
                .find(|c| c.key == "dist/b.js")
                .unwrap();
            b_check.expected_canonical = canon_a;
            assert_error_code(
                &preloaded.revalidate_artifacts().unwrap_err(),
                codes::INVALID_FIELD,
            );
        }
    }

    #[test]
    fn rejects_oversize_manifest_before_parsing() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("oversize.json");
        let file = File::create(&path).unwrap();
        file.set_len(MAX_MANIFEST_BYTES + 1).unwrap();
        assert_error_code(
            &load_and_merge(&[path.into()]).unwrap_err(),
            codes::MANIFEST_TOO_LARGE,
        );
    }

    fn assert_error_code(error: &WebUIError, expected: &str) {
        let WebUIError::Projection(diagnostic) = error else {
            panic!("expected projection error, got {error:?}");
        };
        assert_eq!(diagnostic.error_code(), Some(expected));
    }
}
