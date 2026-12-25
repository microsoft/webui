// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Shared state-projection manifest schema and structural validation.

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;
use std::path::{Component, Path};

/// Stable manifest diagnostic codes shared by all hosts.
pub mod codes {
    pub const UNSUPPORTED_SCHEMA: &str = "PROJ-M002";
    pub const BUILD_ID_MISMATCH: &str = "PROJ-M005";
    pub const INVALID_JSON: &str = "PROJ-M008";
    pub const INVALID_FIELD: &str = "PROJ-M009";
    pub const TOO_MANY_COMPONENTS: &str = "PROJ-S002";
    pub const PATH_TRAVERSAL: &str = "PROJ-S003";
    pub const INVALID_HASH_FORMAT: &str = "PROJ-S004";
}

/// Current projection manifest schema identifier.
pub const SCHEMA_ID: &str = "webui.state-projection/v1";
/// Required producer identity.
pub const PRODUCER_NAME: &str = "@microsoft/webui/projection.js";
/// Maximum component entries in one fragment.
pub const MAX_COMPONENT_COUNT: usize = 65_535;
/// Maximum parent segments in `root`.
pub const MAX_ROOT_PARENTS: usize = 32;

/// A structurally invalid projection manifest.
#[derive(Debug)]
pub struct ProjectionManifestError {
    code: &'static str,
    message: String,
}

impl fmt::Display for ProjectionManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ProjectionManifestError {}

impl ProjectionManifestError {
    #[must_use]
    pub const fn code(&self) -> &'static str {
        self.code
    }
}

/// Versioned projection manifest fragment.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectionManifest {
    /// Versioned schema identifier.
    pub schema: String,
    /// Producer package identity.
    pub producer: ProjectionProducer,
    /// Adapter and bundler identity.
    pub adapter: ProjectionAdapter,
    /// Build root relative to the manifest directory.
    pub root: String,
    /// Hash of normalized graph edges and output membership.
    pub analysis_hash: String,
    /// Deterministic hash of the complete manifest proof.
    pub build_id: String,
    /// Emitted output path/virtual ID to content hash.
    #[serde(deserialize_with = "deserialize_unique_map")]
    pub outputs: BTreeMap<String, String>,
    /// Input path/virtual ID to content hash.
    #[serde(deserialize_with = "deserialize_unique_map")]
    pub inputs: BTreeMap<String, String>,
    /// Exact component surfaces keyed by custom-element tag.
    #[serde(deserialize_with = "deserialize_unique_map")]
    pub components: BTreeMap<String, ProjectionComponent>,
    /// Per-entry static import closure, keyed by entry output.
    ///
    /// Each value lists the **other** outputs an entry pulls in through static
    /// `import` statements, transitively, ordered largest-first. Dynamic
    /// `import()` edges are excluded: those are meant to cost a round trip.
    ///
    /// The bundler is the only party that knows output sizes, so it sorts.
    /// Consumers use the order as given rather than re-deriving it.
    ///
    /// Optional so manifests produced before this field existed still validate
    /// and still reproduce their original [`build_id`](Self::build_id).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[serde(deserialize_with = "deserialize_unique_map")]
    pub entry_closures: BTreeMap<String, Vec<String>>,
}

/// Manifest producer identity.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectionProducer {
    /// Producer package name.
    pub name: String,
    /// Producer package version.
    pub version: String,
}

/// Bundler adapter identity.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectionAdapter {
    /// Adapter name.
    pub name: String,
    /// Bundler name and version.
    pub bundler: String,
}

/// One shipped component's exact state surfaces.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectionComponent {
    /// Defining input module key.
    pub module: String,
    /// Output keys containing the component.
    pub outputs: Vec<String>,
    /// Exact initial `@observable` + `@attr` keys.
    pub hydration_keys: Vec<String>,
    /// Exact navigation `@observable + @attr` keys.
    pub navigation_keys: Vec<String>,
    /// Optional map of proven non-boolean `@attr` property names to their
    /// lowercase HTML attribute names (for build-time call-site deduplication).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[serde(deserialize_with = "deserialize_unique_map")]
    pub attr_properties: BTreeMap<String, String>,
}

impl ProjectionManifest {
    /// Parse and structurally validate one JSON manifest.
    pub fn from_slice(bytes: &[u8]) -> Result<Self, ProjectionManifestError> {
        let manifest: Self = serde_json::from_slice(bytes).map_err(parse_error)?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Validate schema, hashes, references, ordering, and deterministic ID.
    pub fn validate(&self) -> Result<(), ProjectionManifestError> {
        if self.schema != SCHEMA_ID {
            return Err(error(
                codes::UNSUPPORTED_SCHEMA,
                format!("unsupported projection schema '{}'", self.schema),
            ));
        }
        if self.producer.name != PRODUCER_NAME || self.producer.version.is_empty() {
            return Err(invalid_field(
                "producer must identify @microsoft/webui/projection.js with a non-empty version",
            ));
        }
        if self.adapter.name.is_empty() || self.adapter.bundler.is_empty() {
            return Err(invalid_field(
                "adapter.name and adapter.bundler must be non-empty",
            ));
        }
        if !is_canonical_root(&self.root) {
            return Err(error(
                codes::PATH_TRAVERSAL,
                "root must be '.' or at most 32 parent-only segments",
            ));
        }
        if !is_sha256(&self.analysis_hash) || !is_sha256(&self.build_id) {
            return Err(error(
                codes::INVALID_HASH_FORMAT,
                "analysisHash and buildId must be lowercase SHA-256 values",
            ));
        }
        if self.components.len() > MAX_COMPONENT_COUNT {
            return Err(error(
                codes::TOO_MANY_COMPONENTS,
                format!(
                    "manifest declares {} components, exceeding {}",
                    self.components.len(),
                    MAX_COMPONENT_COUNT
                ),
            ));
        }
        validate_hash_map(&self.inputs)?;
        validate_hash_map(&self.outputs)?;
        validate_components(self)?;
        validate_entry_closures(self)?;
        if self.compute_build_id() != self.build_id {
            return Err(error(
                codes::BUILD_ID_MISMATCH,
                "buildId does not match the canonical manifest contents",
            ));
        }
        Ok(())
    }

    /// Recompute the deterministic cross-language build ID.
    #[must_use]
    pub fn compute_build_id(&self) -> String {
        let mut canonical = String::with_capacity(512);
        append_record(&mut canonical, "schema", &[SCHEMA_ID]);
        append_record(
            &mut canonical,
            "producer",
            &[&self.producer.name, &self.producer.version],
        );
        append_record(
            &mut canonical,
            "adapter",
            &[&self.adapter.name, &self.adapter.bundler],
        );
        append_record(&mut canonical, "root", &[&self.root]);
        append_record(&mut canonical, "analysis", &[&self.analysis_hash]);

        let input_count = self.inputs.len().to_string();
        append_record(&mut canonical, "inputs", &[&input_count]);
        for (path, hash) in &self.inputs {
            append_record(&mut canonical, "input", &[path, hash]);
        }

        let output_count = self.outputs.len().to_string();
        append_record(&mut canonical, "outputs", &[&output_count]);
        for (path, hash) in &self.outputs {
            append_record(&mut canonical, "output", &[path, hash]);
        }

        let component_count = self.components.len().to_string();
        append_record(&mut canonical, "components", &[&component_count]);
        for (tag, component) in &self.components {
            let output_count = component.outputs.len().to_string();
            let hydration_count = component.hydration_keys.len().to_string();
            let navigation_count = component.navigation_keys.len().to_string();
            let mut fields = Vec::with_capacity(
                5 + component.outputs.len()
                    + component.hydration_keys.len()
                    + component.navigation_keys.len(),
            );
            fields.push(tag.as_str());
            fields.push(component.module.as_str());
            fields.push(output_count.as_str());
            fields.extend(component.outputs.iter().map(String::as_str));
            fields.push(hydration_count.as_str());
            fields.extend(component.hydration_keys.iter().map(String::as_str));
            fields.push(navigation_count.as_str());
            fields.extend(component.navigation_keys.iter().map(String::as_str));
            append_record(&mut canonical, "component", &fields);
        }

        // Appended only when present so manifests produced before this field
        // existed keep reproducing their original build ID.
        if !self.entry_closures.is_empty() {
            let closure_count = self.entry_closures.len().to_string();
            append_record(&mut canonical, "entryClosures", &[&closure_count]);
            for (entry, closure) in &self.entry_closures {
                let member_count = closure.len().to_string();
                let mut fields = Vec::with_capacity(2 + closure.len());
                fields.push(entry.as_str());
                fields.push(member_count.as_str());
                fields.extend(closure.iter().map(String::as_str));
                append_record(&mut canonical, "entryClosure", &fields);
            }
        }
        let attr_components: Vec<(&str, &BTreeMap<String, String>)> = self
            .components
            .iter()
            .filter(|(_, component)| !component.attr_properties.is_empty())
            .map(|(tag, component)| (tag.as_str(), &component.attr_properties))
            .collect();
        if !attr_components.is_empty() {
            let count = attr_components.len().to_string();
            append_record(&mut canonical, "attrProperties", &[&count]);
            for (tag, attrs) in attr_components {
                let pair_count = attrs.len().to_string();
                let mut fields = Vec::with_capacity(2 + attrs.len() * 2);
                fields.push(tag);
                fields.push(pair_count.as_str());
                for (prop, attr_name) in attrs {
                    fields.push(prop.as_str());
                    fields.push(attr_name.as_str());
                }
                append_record(&mut canonical, "componentAttrs", &fields);
            }
        }
        hash_bytes(canonical.as_bytes())
    }
}

/// Validate that every entry closure references declared, distinct outputs.
///
/// Closure order is meaningful (largest-first) and therefore deliberately not
/// required to be sorted — only to be free of duplicates and self-references.
fn validate_entry_closures(manifest: &ProjectionManifest) -> Result<(), ProjectionManifestError> {
    for (entry, closure) in &manifest.entry_closures {
        if !manifest.outputs.contains_key(entry) {
            return Err(invalid_field(&format!(
                "entry closure key '{entry}' is absent from outputs"
            )));
        }
        for member in closure {
            if member == entry {
                return Err(invalid_field(&format!(
                    "entry closure '{entry}' includes itself"
                )));
            }
            if !manifest.outputs.contains_key(member) {
                return Err(invalid_field(&format!(
                    "entry closure '{entry}' references undeclared output '{member}'"
                )));
            }
        }
        if has_duplicate(closure) {
            return Err(invalid_field(&format!(
                "entry closure '{entry}' repeats an output"
            )));
        }
    }
    Ok(())
}

/// Duplicate check that preserves a meaningful, non-sorted order.
///
/// Closures are O(1-10) members, so the quadratic scan avoids allocating a set
/// for what is almost always a two-element list.
fn has_duplicate(values: &[String]) -> bool {
    for (index, value) in values.iter().enumerate() {
        if values[index + 1..].contains(value) {
            return true;
        }
    }
    false
}

fn validate_hash_map(values: &BTreeMap<String, String>) -> Result<(), ProjectionManifestError> {
    for (path, hash) in values {
        if is_virtual_key(path) {
            if !is_canonical_virtual_key(path) || hash != "virtual" {
                return Err(error(
                    codes::INVALID_HASH_FORMAT,
                    format!("invalid virtual/hash pairing for '{path}'"),
                ));
            }
        } else {
            if !is_canonical_file_key(path) {
                return Err(error(
                    codes::PATH_TRAVERSAL,
                    format!("unsafe or non-canonical manifest path '{path}'"),
                ));
            }
            if !is_sha256(hash) {
                return Err(error(
                    codes::INVALID_HASH_FORMAT,
                    format!("invalid physical-file hash for '{path}'"),
                ));
            }
        }
    }
    Ok(())
}

fn validate_components(manifest: &ProjectionManifest) -> Result<(), ProjectionManifestError> {
    for (tag, component) in &manifest.components {
        if !is_component_tag(tag) {
            return Err(invalid_field(&format!(
                "component tag '{tag}' is not lowercase custom-element syntax"
            )));
        }
        if !manifest.inputs.contains_key(&component.module) {
            return Err(invalid_field(&format!(
                "component <{tag}> module '{}' is absent from inputs",
                component.module
            )));
        }
        if component.outputs.is_empty() || !is_sorted_unique(&component.outputs) {
            return Err(invalid_field(&format!(
                "component <{tag}> outputs must be non-empty, sorted, and unique"
            )));
        }
        if component
            .outputs
            .iter()
            .any(|output| !manifest.outputs.contains_key(output))
        {
            return Err(invalid_field(&format!(
                "component <{tag}> references an undeclared output"
            )));
        }
        if !valid_keys(&component.hydration_keys)
            || !valid_keys(&component.navigation_keys)
            || component
                .hydration_keys
                .iter()
                .any(|key| component.navigation_keys.binary_search(key).is_err())
        {
            return Err(invalid_field(&format!(
                "component <{tag}> key surfaces are invalid or navigation is not a hydration superset"
            )));
        }
        if component.attr_properties.iter().any(|(prop, attr_name)| {
            prop.is_empty()
                || attr_name.is_empty()
                || has_control(prop)
                || has_control(attr_name)
                || component.hydration_keys.binary_search(prop).is_err()
        }) {
            return Err(invalid_field(&format!(
                "component <{tag}> attrProperties entries must reference declared hydration keys with valid attribute names"
            )));
        }
    }
    Ok(())
}

fn valid_keys(values: &[String]) -> bool {
    is_sorted_unique(values)
        && values
            .iter()
            .all(|value| !value.is_empty() && !has_control(value))
}

fn deserialize_unique_map<'de, D, T>(deserializer: D) -> Result<BTreeMap<String, T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    deserializer.deserialize_map(UniqueMapVisitor(PhantomData))
}

struct UniqueMapVisitor<T>(PhantomData<T>);

impl<'de, T> Visitor<'de> for UniqueMapVisitor<T>
where
    T: Deserialize<'de>,
{
    type Value = BTreeMap<String, T>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an object with unique string keys")
    }

    fn visit_map<A>(self, mut access: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut values = BTreeMap::new();
        while let Some((key, value)) = access.next_entry::<String, T>()? {
            if values.insert(key.clone(), value).is_some() {
                return Err(serde::de::Error::custom(format!(
                    "duplicate object key '{key}'"
                )));
            }
        }
        Ok(values)
    }
}

fn parse_error(source: serde_json::Error) -> ProjectionManifestError {
    let code = if source.classify() == serde_json::error::Category::Syntax
        || source.classify() == serde_json::error::Category::Eof
    {
        codes::INVALID_JSON
    } else {
        codes::INVALID_FIELD
    };
    error(
        code,
        format!("projection manifest could not be parsed: {source}"),
    )
}

fn invalid_field(message: &str) -> ProjectionManifestError {
    error(codes::INVALID_FIELD, message)
}

fn error(code: &'static str, message: impl Into<String>) -> ProjectionManifestError {
    ProjectionManifestError {
        code,
        message: message.into(),
    }
}

fn append_record(output: &mut String, label: &str, fields: &[&str]) {
    output.push_str(label);
    for field in fields {
        output.push_str(&field.len().to_string());
        output.push(':');
        output.push_str(field);
    }
    output.push('\n');
}

fn hash_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    crate::build_hash::format_sha256(digest.as_slice())
}

/// Canonical classification of one module in an analysis hash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalysisModuleKind {
    /// Physical source file.
    File,
    /// Bundler-synthesized virtual module.
    Virtual,
    /// Non-JavaScript / opaque asset.
    Opaque,
}

impl AnalysisModuleKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Virtual => "virtual",
            Self::Opaque => "opaque",
        }
    }
}

/// Borrowed import edge for canonical `analysisHash` encoding.
#[derive(Debug, Clone)]
pub struct AnalysisImportRecord<'a> {
    /// Authored import specifier.
    pub specifier: &'a str,
    /// Canonical resolved target identity, or empty for unresolved externals.
    pub target: Cow<'a, str>,
    /// Whether the bundler kept this dependency external.
    pub external: bool,
    /// Whether this edge is a dynamic import.
    pub dynamic: bool,
    /// Owning package established by the adapter, or empty.
    pub package_name: &'a str,
}

/// Borrowed module record for canonical `analysisHash` encoding.
#[derive(Debug, Clone)]
pub struct AnalysisModuleRecord<'a> {
    /// Canonical manifest identity (`path` or `virtual:<hex>`).
    pub identity: &'a str,
    /// Classification of the module.
    pub kind: AnalysisModuleKind,
    /// Owning package, or empty.
    pub package_name: &'a str,
    /// Original source SHA-256 hash or `"virtual"`.
    pub input_hash: &'a str,
    /// Explicit script syntax override (`"js"`, `"jsx"`, `"ts"`, `"tsx"`).
    pub syntax: Option<&'a str>,
    /// Authored import edges reported by the bundler.
    pub imports: Vec<AnalysisImportRecord<'a>>,
}

/// Normalized graph and output membership inputs for canonical `analysisHash`.
#[derive(Debug, Clone)]
pub struct AnalysisHashInput<'a> {
    /// Canonical entry identities.
    pub entries: Vec<&'a str>,
    /// Normalized module records.
    pub modules: Vec<AnalysisModuleRecord<'a>>,
    /// Output keys paired with their contributing canonical module identities.
    pub memberships: Vec<(&'a str, Vec<&'a str>)>,
}

/// Compute the canonical `sha256:...` digest for a byte slice.
#[must_use]
pub fn sha256_bytes(bytes: &[u8]) -> String {
    hash_bytes(bytes)
}

/// Encode a virtual module name as `virtual:<lowercase-hex>`.
#[must_use]
pub fn encode_virtual_key(name: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let bytes = name.as_bytes();
    let mut output = String::with_capacity("virtual:".len() + bytes.len() * 2);
    output.push_str("virtual:");
    for byte in bytes {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 15)]));
    }
    output
}

/// Compute the canonical `analysisHash` shared by all projection producers.
#[must_use]
pub fn compute_analysis_hash(mut input: AnalysisHashInput<'_>) -> String {
    let mut digest = Sha256::new();
    let mut len_buf = String::with_capacity(24);
    input.entries.sort_unstable();
    let entry_count = input.entries.len().to_string();
    write_hash_record(&mut digest, &mut len_buf, "entries", [entry_count.as_str()]);
    for entry in &input.entries {
        write_hash_record(&mut digest, &mut len_buf, "entry", [*entry]);
    }

    input.modules.sort_unstable_by_key(|module| module.identity);
    let module_count = input.modules.len().to_string();
    write_hash_record(
        &mut digest,
        &mut len_buf,
        "modules",
        [module_count.as_str()],
    );
    for module in &mut input.modules {
        write_module_hash_record(&mut digest, &mut len_buf, module);
    }

    input
        .memberships
        .sort_unstable_by_key(|(output, _)| *output);
    let membership_count = input.memberships.len().to_string();
    write_hash_record(
        &mut digest,
        &mut len_buf,
        "memberships",
        [membership_count.as_str()],
    );
    for (output, members) in &mut input.memberships {
        members.sort_unstable();
        let member_count = members.len().to_string();
        write_hash_record(
            &mut digest,
            &mut len_buf,
            "membership",
            [*output, member_count.as_str()]
                .into_iter()
                .chain(members.iter().copied()),
        );
    }
    crate::build_hash::format_sha256(digest.finalize().as_slice())
}

fn write_module_hash_record(
    digest: &mut Sha256,
    len_buf: &mut String,
    module: &mut AnalysisModuleRecord<'_>,
) {
    module.imports.sort_unstable_by(|left, right| {
        let left_kind = if left.dynamic { "dynamic" } else { "static" };
        let right_kind = if right.dynamic { "dynamic" } else { "static" };
        (
            left.specifier,
            left.target.as_ref(),
            left.external,
            left_kind,
            left.package_name,
        )
            .cmp(&(
                right.specifier,
                right.target.as_ref(),
                right.external,
                right_kind,
                right.package_name,
            ))
    });
    let edge_count = module.imports.len().to_string();
    digest.update(b"module");
    for field in [
        module.identity,
        module.kind.as_str(),
        module.package_name,
        module.input_hash,
        edge_count.as_str(),
    ] {
        write_hash_field(digest, len_buf, field);
    }
    for edge in &module.imports {
        let boundary = if edge.external {
            "external"
        } else {
            "internal"
        };
        let kind = if edge.dynamic { "dynamic" } else { "static" };
        for field in [
            edge.specifier,
            edge.target.as_ref(),
            boundary,
            kind,
            edge.package_name,
        ] {
            write_hash_field(digest, len_buf, field);
        }
    }
    digest.update(b"\n");
    if let Some(syntax) = module.syntax {
        write_hash_record(digest, len_buf, "syntax", [module.identity, syntax]);
    }
}

fn write_hash_record<'a>(
    digest: &mut Sha256,
    len_buf: &mut String,
    name: &str,
    fields: impl IntoIterator<Item = &'a str>,
) {
    digest.update(name.as_bytes());
    for field in fields {
        write_hash_field(digest, len_buf, field);
    }
    digest.update(b"\n");
}

fn write_hash_field(digest: &mut Sha256, len_buf: &mut String, value: &str) {
    use std::fmt::Write as _;
    len_buf.clear();
    let _ = write!(len_buf, "{}:", value.len());
    digest.update(len_buf.as_bytes());
    digest.update(value.as_bytes());
}

/// Whether a value is exactly `sha256:` plus 64 lowercase hex characters.
#[must_use]
pub fn is_sha256(value: &str) -> bool {
    let Some(hex) = value.strip_prefix("sha256:") else {
        return false;
    };
    hex.len() == 64 && hex.bytes().all(is_lower_hex)
}

fn is_lower_hex(byte: u8) -> bool {
    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
}

/// Whether a manifest key identifies a virtual module/output.
#[must_use]
pub fn is_virtual_key(value: &str) -> bool {
    value.starts_with("virtual:")
}

fn is_canonical_virtual_key(value: &str) -> bool {
    let Some(hex) = value.strip_prefix("virtual:") else {
        return false;
    };
    !hex.is_empty() && hex.len().is_multiple_of(2) && hex.bytes().all(is_lower_hex)
}

/// Whether a physical manifest key is safe and canonical.
#[must_use]
pub fn is_canonical_file_key(value: &str) -> bool {
    if value.is_empty()
        || value.starts_with('/')
        || value.starts_with("./")
        || value.contains('\\')
        || has_control(value)
    {
        return false;
    }
    let mut saw_segment = false;
    for component in Path::new(value).components() {
        match component {
            Component::Normal(segment) if !segment.is_empty() => saw_segment = true,
            _ => return false,
        }
    }
    saw_segment && value.split('/').all(|segment| !segment.is_empty())
}

fn is_canonical_root(value: &str) -> bool {
    if value == "." {
        return true;
    }
    let segments: Vec<&str> = value.split('/').collect();
    !segments.is_empty()
        && segments.len() <= MAX_ROOT_PARENTS
        && segments.iter().all(|segment| *segment == "..")
}

fn has_control(value: &str) -> bool {
    value.chars().any(char::is_control)
}

fn is_component_tag(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() < 3 || !bytes.contains(&b'-') || !bytes[0].is_ascii_lowercase() {
        return false;
    }
    bytes.iter().all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(*byte, b'-' | b'.' | b'_')
    })
}

fn is_sorted_unique(values: &[String]) -> bool {
    values
        .windows(2)
        .all(|pair| pair[0].as_bytes() < pair[1].as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cross_language_build_id_matches() {
        let mut manifest = ProjectionManifest {
            schema: SCHEMA_ID.to_string(),
            producer: ProjectionProducer {
                name: PRODUCER_NAME.to_string(),
                version: "0.0.18".to_string(),
            },
            adapter: ProjectionAdapter {
                name: "esbuild".to_string(),
                bundler: "esbuild@0.28.1".to_string(),
            },
            root: "..".to_string(),
            analysis_hash: format!("sha256:{}", "1".repeat(64)),
            build_id: String::new(),
            outputs: BTreeMap::from([(
                "dist/a.js".to_string(),
                format!("sha256:{}", "3".repeat(64)),
            )]),
            inputs: BTreeMap::from([(
                "src/a.ts".to_string(),
                format!("sha256:{}", "2".repeat(64)),
            )]),
            components: BTreeMap::from([(
                "a-card".to_string(),
                ProjectionComponent {
                    module: "src/a.ts".to_string(),
                    outputs: vec!["dist/a.js".to_string()],
                    hydration_keys: vec!["displayValue".to_string()],
                    navigation_keys: vec!["displayValue".to_string(), "é".to_string()],
                    ..Default::default()
                },
            )]),
            entry_closures: BTreeMap::new(),
        };
        manifest.build_id = manifest.compute_build_id();
        assert_eq!(
            manifest.build_id,
            "sha256:8319202a060626c39cce76df50197c92dee27aab29d601161183c188204d7c18"
        );
        assert!(manifest.validate().is_ok());
    }

    #[test]
    fn duplicate_json_key_is_rejected() {
        let error = ProjectionManifest::from_slice(
            br#"{"schema":"webui.state-projection/v1","schema":"duplicate"}"#,
        )
        .unwrap_err();
        assert_eq!(error.code(), codes::INVALID_FIELD);
    }

    /// Build a two-output manifest so entry-closure cases have somewhere to point.
    fn manifest_with_closures(closures: BTreeMap<String, Vec<String>>) -> ProjectionManifest {
        let mut manifest = ProjectionManifest {
            schema: SCHEMA_ID.to_string(),
            producer: ProjectionProducer {
                name: PRODUCER_NAME.to_string(),
                version: "0.0.19".to_string(),
            },
            adapter: ProjectionAdapter {
                name: "esbuild".to_string(),
                bundler: "esbuild@0.28.1".to_string(),
            },
            root: "..".to_string(),
            analysis_hash: format!("sha256:{}", "1".repeat(64)),
            build_id: String::new(),
            outputs: BTreeMap::from([
                (
                    "dist/index.js".to_string(),
                    format!("sha256:{}", "3".repeat(64)),
                ),
                (
                    "dist/chunk.js".to_string(),
                    format!("sha256:{}", "4".repeat(64)),
                ),
            ]),
            inputs: BTreeMap::from([(
                "src/a.ts".to_string(),
                format!("sha256:{}", "2".repeat(64)),
            )]),
            components: BTreeMap::new(),
            entry_closures: closures,
        };
        manifest.build_id = manifest.compute_build_id();
        manifest
    }

    #[test]
    fn entry_closure_rejects_undeclared_key() {
        let manifest = manifest_with_closures(BTreeMap::from([(
            "dist/missing.js".to_string(),
            vec!["dist/chunk.js".to_string()],
        )]));
        let error = manifest.validate().unwrap_err();
        assert_eq!(error.code(), codes::INVALID_FIELD);
    }

    #[test]
    fn entry_closure_rejects_undeclared_member() {
        let manifest = manifest_with_closures(BTreeMap::from([(
            "dist/index.js".to_string(),
            vec!["dist/absent.js".to_string()],
        )]));
        let error = manifest.validate().unwrap_err();
        assert_eq!(error.code(), codes::INVALID_FIELD);
    }

    #[test]
    fn entry_closure_rejects_self_reference() {
        let manifest = manifest_with_closures(BTreeMap::from([(
            "dist/index.js".to_string(),
            vec!["dist/index.js".to_string()],
        )]));
        let error = manifest.validate().unwrap_err();
        assert_eq!(error.code(), codes::INVALID_FIELD);
    }

    #[test]
    fn entry_closure_rejects_repeated_member() {
        let manifest = manifest_with_closures(BTreeMap::from([(
            "dist/index.js".to_string(),
            vec!["dist/chunk.js".to_string(), "dist/chunk.js".to_string()],
        )]));
        let error = manifest.validate().unwrap_err();
        assert_eq!(error.code(), codes::INVALID_FIELD);
    }

    #[test]
    fn entry_closure_order_changes_build_id() {
        let unordered = manifest_with_closures(BTreeMap::new());
        let one = manifest_with_closures(BTreeMap::from([(
            "dist/index.js".to_string(),
            vec!["dist/chunk.js".to_string()],
        )]));
        assert_ne!(unordered.compute_build_id(), one.compute_build_id());

        // Closures are largest-first, so member order is load order and must be
        // covered by the build ID rather than normalized away. Both arms are
        // kept valid, so this proves the property for closures a real build can
        // emit rather than for self-referential ones `validate` rejects.
        let mut a = manifest_with_closures(BTreeMap::new());
        a.outputs.insert(
            "dist/shared.js".to_string(),
            format!("sha256:{}", "5".repeat(64)),
        );
        let mut b = a.clone();
        a.entry_closures = BTreeMap::from([(
            "dist/index.js".to_string(),
            vec!["dist/chunk.js".to_string(), "dist/shared.js".to_string()],
        )]);
        b.entry_closures = BTreeMap::from([(
            "dist/index.js".to_string(),
            vec!["dist/shared.js".to_string(), "dist/chunk.js".to_string()],
        )]);
        assert_ne!(a.compute_build_id(), b.compute_build_id());

        a.build_id = a.compute_build_id();
        b.build_id = b.compute_build_id();
        assert!(a.validate().is_ok());
        assert!(b.validate().is_ok());
    }

    #[test]
    fn entry_closure_round_trips_as_camel_case() {
        let manifest = manifest_with_closures(BTreeMap::from([(
            "dist/index.js".to_string(),
            vec!["dist/chunk.js".to_string()],
        )]));
        let json = serde_json::to_vec(&manifest).expect("manifest serializes");
        assert!(String::from_utf8_lossy(&json).contains("\"entryClosures\""));

        let parsed = ProjectionManifest::from_slice(&json).expect("manifest parses");
        assert_eq!(
            parsed.entry_closures.get("dist/index.js"),
            Some(&vec!["dist/chunk.js".to_string()])
        );
    }

    #[test]
    fn absent_entry_closures_parse_as_empty() {
        let mut manifest = manifest_with_closures(BTreeMap::new());
        manifest.build_id = manifest.compute_build_id();
        let json = serde_json::to_vec(&manifest).expect("manifest serializes");
        assert!(!String::from_utf8_lossy(&json).contains("entryClosures"));
        assert!(ProjectionManifest::from_slice(&json).is_ok());
    }
}
