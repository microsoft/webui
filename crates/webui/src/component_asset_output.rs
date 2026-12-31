// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Transactional publication of generated ESM inputs and locale packs.

#[path = "component_asset_output/transaction.rs"]
mod transaction;

use crate::{
    ComponentAssetFile, GeneratedModule, WebUIError, LAZY_SCRIPTS_DECLARATION, LAZY_SCRIPTS_MODULE,
};
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use transaction::Publication;

type Result<T> = std::result::Result<T, WebUIError>;

/// A generated file to publish, borrowed from its build result.
struct OutputFile<'a> {
    name: &'a str,
    content: &'a str,
}

trait Context<T> {
    fn context(self, context: impl Into<String>) -> Result<T>;
    fn with_context(self, context: impl FnOnce() -> String) -> Result<T>;
}

impl<T, E: std::error::Error + Send + Sync + 'static> Context<T> for std::result::Result<T, E> {
    fn context(self, context: impl Into<String>) -> Result<T> {
        self.map_err(|source| publication_error(context.into(), source))
    }

    fn with_context(self, context: impl FnOnce() -> String) -> Result<T> {
        self.map_err(|source| publication_error(context(), source))
    }
}

#[cold]
#[inline(never)]
fn publication_error(
    context: String,
    source: impl std::error::Error + Send + Sync + 'static,
) -> WebUIError {
    WebUIError::ComponentAssetPublication {
        context,
        source: Box::new(source),
    }
}

static PUBLISH_ID: AtomicU64 = AtomicU64::new(0);

/// Publish generated component inputs without deleting unrelated or older files.
///
/// Content-addressed dependencies are written before stable root entries.
/// Unchanged files keep their identity and modification times. The output
/// directory is developer-owned; callers may remove it when they need a clean
/// build. Hosts must serialize publishers targeting the same directory.
///
/// # Errors
///
/// Returns an error on invalid filenames, content-address collisions, or I/O
/// failure. Failed publication restores stable roots changed by this call.
/// Immutable payloads already published remain available to concurrent readers.
#[must_use = "component asset publication failures must be handled"]
pub fn publish(output_dir: &Path, files: &[ComponentAssetFile]) -> Result<()> {
    publish_modules_with(output_dir, files, &[], || Ok(()))
}

/// Publish assets and finalize a related output within the rollback boundary.
///
/// `finish` must itself preserve its previous output on failure. It is invoked
/// even for an unchanged graph, without rewriting component inputs.
///
/// # Errors
///
/// Returns publication or finalization errors after rolling back stable roots
/// changed by this call. Immutable payloads already published remain available
/// to concurrent readers.
#[must_use = "component asset finalization failures must be handled"]
pub fn publish_with<F>(output_dir: &Path, files: &[ComponentAssetFile], finish: F) -> Result<()>
where
    F: FnOnce() -> Result<()>,
{
    publish_modules_with(output_dir, files, &[], finish)
}

/// Publish component assets and generated modules, such as
/// [`LAZY_SCRIPTS_MODULE`] and its declarations, then finalize a related output.
///
/// Generated modules and their declarations are stable roots: they are
/// replaced atomically after component dependencies, declarations before their
/// modules, keep their identity and modification time when unchanged, and are
/// restored if publication or `finish` fails.
///
/// # Errors
///
/// Returns the errors of [`publish_with`], and rejects a module or declaration
/// whose file name is not a generated module or declaration name.
#[must_use = "generated module publication failures must be handled"]
pub fn publish_modules_with<F>(
    output_dir: &Path,
    files: &[ComponentAssetFile],
    modules: &[GeneratedModule],
    finish: F,
) -> Result<()>
where
    F: FnOnce() -> Result<()>,
{
    let outputs = output_files(files, modules)?;
    validate_payload_directory(output_dir, "components")?;
    publish_outputs_with(output_dir, &outputs, finish)
}

/// Stage the CLI's client packs and server pack together. Scope IDs describe
/// contracts, not wording, so all packs are replaceable and must roll back.
#[cfg(feature = "cli")]
#[doc(hidden)]
pub fn publish_locale_packs(
    output_dir: &Path,
    server: &str,
    clients: &[(String, String)],
) -> Result<()> {
    if !clients.is_empty() {
        validate_payload_directory(output_dir, "client")?;
    }
    let mut outputs = Vec::with_capacity(clients.len() + 1);
    let mut seen = HashSet::with_capacity(clients.len());
    for (name, content) in clients {
        let digest = name
            .strip_prefix("client/")
            .and_then(|file| file.strip_suffix(".json"));
        if !digest.is_some_and(|hex| {
            hex.len() == 64
                && hex
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        }) || !seen.insert(name)
        {
            return Err(WebUIError::InvalidBuildOptions(format!(
                "invalid or duplicate generated locale pack path '{name}'"
            )));
        }
        outputs.push(OutputFile { name, content });
    }
    outputs.push(OutputFile {
        name: "server.json",
        content: server,
    });
    publish_outputs_with(output_dir, &outputs, || Ok(()))
}

fn publish_outputs_with(
    output_dir: &Path,
    outputs: &[OutputFile<'_>],
    finish: impl FnOnce() -> Result<()>,
) -> Result<()> {
    fs::create_dir_all(output_dir)
        .with_context(|| format!("Failed to create {}", output_dir.display()))?;
    let mut changed = Vec::with_capacity(outputs.len());
    for file in outputs {
        if !unchanged_file(output_dir, file)? {
            changed.push(file);
        }
    }
    if changed.is_empty() {
        return finish();
    }

    let publish_id = PUBLISH_ID.fetch_add(1, Ordering::Relaxed);
    let temporary_dir = output_dir.join(format!(
        ".webui-component-assets-tmp-{}-{publish_id}",
        std::process::id()
    ));
    fs::create_dir(&temporary_dir)
        .with_context(|| format!("Failed to create {}", temporary_dir.display()))?;

    let mut preserve_staging = false;
    let result = (|| {
        for file in &changed {
            write_staged_file(&temporary_dir, file)?;
        }

        let mut publication = Publication::new(output_dir, &temporary_dir);
        let published = (|| {
            publication.publish_group(&changed, false)?;
            publication.publish_group(&changed, true)?;
            finish()
        })();
        match published {
            Ok(()) => Ok(()),
            Err(error) => match publication.rollback() {
                Ok(()) => Err(error),
                Err(rollback) => {
                    preserve_staging = true;
                    Err(WebUIError::ComponentAssetPublication {
                        context: format!(
                            "Rollback also failed: {}. Recovery files remain in {}",
                            rollback.chain_message(),
                            temporary_dir.display()
                        ),
                        source: Box::new(error),
                    })
                }
            },
        }
    })();
    if !preserve_staging {
        if let Err(error) = fs::remove_dir_all(&temporary_dir) {
            log::warn!(
                "Failed to clean component asset staging directory {}: {error}",
                temporary_dir.display()
            );
        }
    }
    result
}

fn is_root_file(file: &OutputFile<'_>) -> bool {
    !file.name.starts_with("components/")
}

fn is_owned_file_name(name: &str) -> bool {
    if name.contains('\\') {
        return false;
    }
    let mut parts = name.split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(file), None, None) => is_component_asset_file_name(file),
        (Some("components"), Some(file), None) => is_component_payload_file_name(file),
        _ => false,
    }
}

/// Validate every name and borrow the files in publication order.
fn output_files<'a>(
    files: &'a [ComponentAssetFile],
    modules: &'a [GeneratedModule],
) -> Result<Vec<OutputFile<'a>>> {
    let mut seen = HashSet::with_capacity(files.len() + modules.len());
    let mut outputs = Vec::with_capacity(files.len() + modules.len());
    for file in files {
        if !is_owned_file_name(&file.name) || !seen.insert(file.name.as_str()) {
            return Err(WebUIError::InvalidBuildOptions(format!(
                "invalid or duplicate generated component asset path '{}'",
                file.name
            )));
        }
        outputs.push(OutputFile {
            name: &file.name,
            content: &file.content,
        });
    }
    for module in modules {
        if module.file_name != LAZY_SCRIPTS_MODULE
            || module.declaration.file_name != LAZY_SCRIPTS_DECLARATION
        {
            return Err(WebUIError::InvalidBuildOptions(
                "invalid generated lazy module or declaration name".to_owned(),
            ));
        }
        for (name, content) in module.files() {
            let valid = matches!(name, LAZY_SCRIPTS_MODULE | LAZY_SCRIPTS_DECLARATION)
                || webui_handler::lazy_packs::is_sidecar_module_name(name);
            if !valid || !seen.insert(name) {
                return Err(WebUIError::InvalidBuildOptions(format!(
                    "invalid or duplicate generated module path '{name}'"
                )));
            }
            outputs.push(OutputFile { name, content });
        }
    }
    Ok(outputs)
}

fn unchanged_file(output_dir: &Path, file: &OutputFile<'_>) -> Result<bool> {
    let path = output_dir.join(file.name);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return Err(WebUIError::InvalidBuildOptions(format!(
                "Generated module output {} must be a regular file, not a directory or symlink",
                path.display()
            )));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Failed to inspect generated module {}", path.display()));
        }
    }
    match fs::read(&path) {
        Ok(content) if content == file.content.as_bytes() => Ok(true),
        Ok(_) if file.name.starts_with("components/") => Err(WebUIError::InvalidBuildOptions(
            format!("Component asset content hash collision for {}", file.name),
        )),
        Ok(_) => Ok(false),
        Err(error) => Err(error)
            .with_context(|| format!("Failed to read generated module {}", path.display())),
    }
}

fn validate_payload_directory(output_dir: &Path, directory: &str) -> Result<()> {
    let path = output_dir.join(directory);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(WebUIError::InvalidBuildOptions(format!(
            "{} must be a real payload directory. Remove the conflicting file or symlink, or choose another output directory.",
            path.display()
        ))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("Failed to inspect generated payload directory"),
    }
}

fn is_component_payload_file_name(name: &str) -> bool {
    const CONTENT_ID_LEN: usize = 16;
    let Some(stem) = name.strip_suffix(".webui.js") else {
        return false;
    };
    let Some((tag, content_id)) = stem.rsplit_once('.') else {
        return false;
    };
    content_id.len() == CONTENT_ID_LEN
        && content_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        && is_component_tag(tag)
}

fn is_component_asset_file_name(name: &str) -> bool {
    let Some(tag) = name.strip_suffix(".webui.js") else {
        return false;
    };
    is_component_tag(tag)
}

fn is_component_tag(tag: &str) -> bool {
    let bytes = tag.as_bytes();
    !bytes.is_empty()
        && bytes.contains(&b'-')
        && bytes[0].is_ascii_lowercase()
        && bytes[bytes.len() - 1].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

fn write_staged_file(temporary_dir: &Path, file: &OutputFile<'_>) -> Result<()> {
    let path = temporary_dir.join(file.name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create {}", parent.display()))?;
    }
    fs::write(path, file.content)
        .with_context(|| format!("Failed to stage generated module {}", file.name))
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn file(name: &str, content: &str) -> ComponentAssetFile {
        ComponentAssetFile {
            name: name.to_string(),
            content: content.to_string(),
        }
    }

    #[cfg(feature = "cli")]
    #[test]
    fn locale_publication_preserves_existing_release_on_invalid_client_output() {
        let output = TempDir::new().unwrap();
        let first = format!("client/{}.json", "a".repeat(64));
        let blocked = format!("client/{}.json", "b".repeat(64));
        let publish = |server, clients: &[(String, String)]| {
            publish_locale_packs(output.path(), server, clients)
        };
        publish("old", &[(first.clone(), "old client".into())]).unwrap();
        fs::create_dir(output.path().join(&blocked)).unwrap();
        let next = [
            (first.clone(), "new client".into()),
            (blocked.clone(), "new".into()),
        ];
        assert!(publish("new", &next).is_err());
        assert_eq!(
            fs::read_to_string(output.path().join(&first)).unwrap(),
            "old client"
        );
        assert_eq!(
            fs::read_to_string(output.path().join("server.json")).unwrap(),
            "old"
        );

        fs::remove_dir(output.path().join(&blocked)).unwrap();
        publish("new", &next).unwrap();
        assert_eq!(
            fs::read_to_string(output.path().join(&first)).unwrap(),
            "new client"
        );
        publish("next", &next[..1]).unwrap();
        assert_eq!(
            fs::read_to_string(output.path().join(&blocked)).unwrap(),
            "new"
        );
        assert_eq!(
            fs::read_to_string(output.path().join("server.json")).unwrap(),
            "next"
        );
    }

    #[test]
    fn publish_overwrites_roots_and_leaves_older_payloads_alone() {
        const OLD_PAYLOAD: &str = "components/lazy-card.aaaaaaaaaaaaaaaa.webui.js";
        const NEW_PAYLOAD: &str = "components/lazy-card.bbbbbbbbbbbbbbbb.webui.js";
        let output = TempDir::new().unwrap();
        publish(
            output.path(),
            &[
                file(OLD_PAYLOAD, "old component"),
                file("lazy-card.webui.js", "old root"),
            ],
        )
        .unwrap();
        fs::write(output.path().join("application.js"), "owned by app").unwrap();

        publish(
            output.path(),
            &[
                file(NEW_PAYLOAD, "new component"),
                file("lazy-card.webui.js", "new root"),
            ],
        )
        .unwrap();

        assert!(output.path().join(OLD_PAYLOAD).is_file());
        assert!(output.path().join(NEW_PAYLOAD).is_file());
        assert_eq!(
            fs::read_to_string(output.path().join("lazy-card.webui.js")).unwrap(),
            "new root"
        );
        assert_eq!(
            fs::read_to_string(output.path().join("application.js")).unwrap(),
            "owned by app"
        );
    }

    #[test]
    fn finish_failure_restores_roots_and_retains_published_payloads() {
        const PAYLOAD: &str = "components/new-card.bbbbbbbbbbbbbbbb.webui.js";
        let output = TempDir::new().unwrap();
        publish(output.path(), &[file("stable-root.webui.js", "old root")]).unwrap();

        let error = publish_with(
            output.path(),
            &[
                file("stable-root.webui.js", "new root"),
                file(PAYLOAD, "new payload"),
            ],
            || {
                assert_eq!(
                    fs::read_to_string(output.path().join("stable-root.webui.js")).unwrap(),
                    "new root"
                );
                assert!(output.path().join(PAYLOAD).is_file());
                Err(WebUIError::InvalidBuildOptions(
                    "metafile commit failed".to_string(),
                ))
            },
        )
        .unwrap_err();

        assert!(error.to_string().contains("metafile commit failed"));
        assert_eq!(
            fs::read_to_string(output.path().join("stable-root.webui.js")).unwrap(),
            "old root"
        );
        assert_eq!(
            fs::read_to_string(output.path().join(PAYLOAD)).unwrap(),
            "new payload"
        );
    }

    #[test]
    fn content_hash_collision_preserves_published_payload() {
        const PAYLOAD: &str = "components/test-card.0000000100000000.webui.js";
        let output = TempDir::new().unwrap();
        publish(output.path(), &[file(PAYLOAD, "a")]).unwrap();
        let error = publish(output.path(), &[file(PAYLOAD, "b")]).unwrap_err();
        assert!(error.to_string().contains("content hash collision"));
        assert_eq!(
            fs::read_to_string(output.path().join(PAYLOAD)).unwrap(),
            "a"
        );
    }

    #[test]
    fn generated_modules_are_stable_roots_that_keep_unchanged_times() {
        let output = TempDir::new().unwrap();
        let module = |content: &str| GeneratedModule::lazy_scripts_entry(content.to_string());
        let path = output.path().join(LAZY_SCRIPTS_MODULE);
        let declaration = output.path().join(LAZY_SCRIPTS_DECLARATION);
        publish_modules_with(output.path(), &[], &[module("first")], || Ok(())).unwrap();
        assert_eq!(
            fs::read_to_string(&declaration).unwrap(),
            module("first").declaration.content
        );
        let before =
            [&path, &declaration].map(|path| fs::metadata(path).unwrap().modified().unwrap());
        publish_modules_with(output.path(), &[], &[module("first")], || Ok(())).unwrap();
        assert_eq!(
            [&path, &declaration].map(|path| fs::metadata(path).unwrap().modified().unwrap()),
            before
        );

        let error = publish_modules_with(output.path(), &[], &[module("second")], || {
            assert_eq!(fs::read_to_string(&path).unwrap(), "second");
            Err(WebUIError::InvalidBuildOptions(
                "metafile commit failed".to_string(),
            ))
        })
        .unwrap_err();
        assert!(error.to_string().contains("metafile commit failed"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "first");

        publish_modules_with(
            output.path(),
            &[file("lazy-card.webui.js", "root")],
            &[module("second")],
            || Ok(()),
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "second");
        assert_eq!(
            fs::metadata(&declaration).unwrap().modified().unwrap(),
            before[1],
            "an unchanged declaration keeps its time when its module changes"
        );
        assert!(output.path().join("lazy-card.webui.js").is_file());

        for name in ["other.js", "components/lazy.webui.js", "../lazy.webui.js"] {
            let mut invalid = module("");
            invalid.file_name = name.to_string();
            assert!(publish_modules_with(output.path(), &[], &[invalid], || Ok(())).is_err());
        }
        for name in ["lazy.webui.js", "other.d.ts", "../lazy.webui.d.ts"] {
            let mut invalid = module("");
            invalid.declaration.file_name = name.to_string();
            assert!(publish_modules_with(output.path(), &[], &[invalid], || Ok(())).is_err());
        }
        assert!(
            publish_modules_with(output.path(), &[], &[module("a"), module("b")], || Ok(()))
                .is_err()
        );
    }

    #[test]
    fn failed_first_publication_removes_the_new_module_and_declaration() {
        let output = TempDir::new().unwrap();
        let module = GeneratedModule::lazy_scripts_entry("first".to_string());
        let error = publish_modules_with(output.path(), &[], &[module], || {
            Err(WebUIError::InvalidBuildOptions(
                "metafile commit failed".to_string(),
            ))
        })
        .unwrap_err();
        assert!(error.to_string().contains("metafile commit failed"));
        assert!(!output.path().join(LAZY_SCRIPTS_MODULE).exists());
        assert!(!output.path().join(LAZY_SCRIPTS_DECLARATION).exists());
    }

    #[test]
    fn generated_modules_roll_back_and_reject_duplicate_paths() {
        let output = TempDir::new().unwrap();
        let module = |content: &str| GeneratedModule::lazy_scripts_entry(content.to_string());
        publish_modules_with(output.path(), &[], &[module("first")], || Ok(())).unwrap();
        let path = output.path().join(LAZY_SCRIPTS_MODULE);
        assert!(
            publish_modules_with(output.path(), &[], &[module("second")], || {
                assert_eq!(fs::read_to_string(&path).unwrap(), "second");
                Err(WebUIError::InvalidBuildOptions("rollback".to_string()))
            })
            .is_err()
        );
        assert_eq!(fs::read_to_string(path).unwrap(), "first");
        assert!(publish_modules_with(
            output.path(),
            &[],
            &[module("second"), module("third")],
            || Ok(())
        )
        .is_err());
    }

    #[test]
    fn unchanged_graph_preserves_file_identities_and_runs_finish() {
        const PAYLOAD: &str = "components/test-card.0000000100000000.webui.js";
        let output = TempDir::new().unwrap();
        let files = [file("stable-root.webui.js", "root"), file(PAYLOAD, "a")];
        publish(output.path(), &files).unwrap();
        let paths = [
            output.path().join("stable-root.webui.js"),
            output.path().join(PAYLOAD),
        ];
        let before = paths
            .each_ref()
            .map(|path| fs::metadata(path).unwrap().modified().unwrap());
        #[cfg(unix)]
        let inodes = paths.each_ref().map(|path| {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(path).unwrap().ino()
        });
        let mut finished = false;
        publish_with(output.path(), &files, || {
            finished = true;
            Ok(())
        })
        .unwrap();
        assert!(finished);
        let after = paths
            .each_ref()
            .map(|path| fs::metadata(path).unwrap().modified().unwrap());
        assert_eq!(before, after);
        #[cfg(unix)]
        assert_eq!(
            inodes,
            paths.each_ref().map(|path| {
                use std::os::unix::fs::MetadataExt;
                fs::metadata(path).unwrap().ino()
            })
        );

        // Rebuilding a modified lazy.<owner>.webui.js sidecar into the same directory
        // replaces the sidecar cleanly and rolls back on finalizer error.
        let with_sidecar = |entry: &str, sidecar: &str| {
            GeneratedModule::lazy_scripts(webui_handler::lazy_packs::SplitScriptsModules {
                entry: entry.to_string(),
                sidecars: vec![(
                    "lazy.settings-page.webui.js".to_string(),
                    sidecar.to_string(),
                )],
            })
        };
        publish_modules_with(output.path(), &[], &[with_sidecar("e1", "s1")], || Ok(())).unwrap();
        assert_eq!(
            fs::read_to_string(output.path().join("lazy.settings-page.webui.js")).unwrap(),
            "s1"
        );
        publish_modules_with(output.path(), &[], &[with_sidecar("e2", "s2")], || Ok(())).unwrap();
        assert_eq!(
            fs::read_to_string(output.path().join("lazy.settings-page.webui.js")).unwrap(),
            "s2"
        );
        assert!(
            publish_modules_with(output.path(), &[], &[with_sidecar("e3", "s3")], || {
                Err(WebUIError::InvalidBuildOptions(
                    "rollback sidecar".to_string(),
                ))
            })
            .is_err()
        );
        assert_eq!(
            fs::read_to_string(output.path().join("lazy.settings-page.webui.js")).unwrap(),
            "s2"
        );
    }

    #[test]
    fn invalid_paths_fail_before_writing_any_outputs() {
        let output = TempDir::new().unwrap();
        for name in [
            "../escape.webui.js",
            "not-a-component.js",
            "components/invalid.webui.js",
        ] {
            assert!(publish(output.path(), &[file(name, "invalid")]).is_err());
        }
        assert_eq!(fs::read_dir(output.path()).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn publication_rejects_symlinked_payload_directories() {
        let output = TempDir::new().unwrap();
        let external = TempDir::new().unwrap();
        std::os::unix::fs::symlink(external.path(), output.path().join("components")).unwrap();
        assert!(publish(output.path(), &[]).is_err());
        assert_eq!(fs::read_dir(external.path()).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn publication_rejects_regular_and_dangling_root_symlinks() {
        let output = TempDir::new().unwrap();
        let target = output.path().join("target.js");
        fs::write(&target, "target").unwrap();
        let root = output.path().join("stable-root.webui.js");
        std::os::unix::fs::symlink(&target, &root).unwrap();

        assert!(publish(output.path(), &[file("stable-root.webui.js", "new")]).is_err());
        assert!(fs::symlink_metadata(&root)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_to_string(&target).unwrap(), "target");

        fs::remove_file(&root).unwrap();
        std::os::unix::fs::symlink(output.path().join("missing.js"), &root).unwrap();
        assert!(publish(output.path(), &[file("stable-root.webui.js", "new")]).is_err());
        assert!(fs::symlink_metadata(&root)
            .unwrap()
            .file_type()
            .is_symlink());
    }
}
