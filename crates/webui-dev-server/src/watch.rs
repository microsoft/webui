// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Debounced filesystem watcher.
//!
//! Wraps `notify` behind an internal trailing-edge debouncer so callers receive
//! coalesced, deduplicated path batches. Returns a [`WatcherHandle`] that owns
//! the background threads; **the handle must be kept alive** for the watcher
//! to run.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result};
use notify::{
    event::{AccessKind, AccessMode},
    Event, EventKind,
};

#[path = "watch_backend.rs"]
mod backend;
#[path = "watch_debouncer.rs"]
mod debouncer;
#[path = "watch_hash.rs"]
mod hash;
#[path = "watch_subscriptions.rs"]
mod subscriptions;

#[cfg(test)]
#[path = "watch_hash_tests.rs"]
mod hash_tests;

use debouncer::{DebouncedPath, EventDebouncer};
use hash::{hash_file, HASH_BUFFER_SIZE};
use subscriptions::Subscriptions;

/// Maximum directory entries inspected when scanning a newly created or moved-in
/// directory so a large copy/move cannot stall the watcher thread.
const MAX_DIRECTORY_SCAN_ENTRIES: usize = 4096;

/// Owns the watcher background thread. Drop to stop watching.
///
/// Dropping the handle stops the OS watchers and joins the debouncer thread,
/// discarding events still inside the debounce window. Consumers should hold
/// this handle for the lifetime of their server and call
/// [`WatcherHandle::retarget`] when their inputs change instead of
/// replacing it.
pub struct WatcherHandle {
    debouncer: EventDebouncer,
    filter: Arc<Mutex<EventFilter>>,
    subscriptions: Subscriptions,
}

impl WatcherHandle {
    /// Change owned-output exclusions without resetting source content baselines
    /// or replacing native subscriptions and their pending events.
    pub fn set_ignored_paths(&mut self, paths: Vec<PathBuf>) {
        let paths = paths.into_iter().map(normalize_ignore_path).collect();
        self.filter
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .ignore = paths;
    }

    /// Replace the watched roots, exact files, and ignored subtrees in place.
    ///
    /// A replacement watcher would discard events this one has observed but
    /// not yet debounced, losing edits made while a host refreshes its inputs.
    /// Retargeting keeps the debouncer and unchanged roots registered, so those
    /// events are still delivered. Content baselines restart as they would for
    /// a new watcher: exact files are re-hashed and other paths forward their
    /// next event.
    ///
    /// # Errors
    ///
    /// Returns the first error from a path that exists but cannot be watched.
    /// The remaining paths are still registered, including requested roots
    /// nested inside the failed path, and the failed path is retried on the
    /// next retarget.
    pub fn retarget(&mut self, targets: WatchTargets) -> Result<()> {
        let WatchTargets {
            paths,
            explicit_files,
            ignore,
        } = targets;
        // Normalize ignore paths once. Non-existent absolute entries normalize
        // through their nearest existing ancestor so they still match if the
        // path appears mid-session (e.g. a fresh `dist/` or `target/`).
        let ignore = ignore.into_iter().map(normalize_ignore_path).collect();
        let explicit_files: Vec<PathBuf> = explicit_files
            .iter()
            .filter_map(|path| normalize_explicit_file(path))
            .collect();
        // Install the new filter before subscribing so events from new
        // subscriptions are judged against the new targets.
        self.filter
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .reset(ignore, explicit_files.clone());
        let watcher = self
            .debouncer
            .watcher()
            .context("file watcher backend is not active")?;
        self.subscriptions
            .retarget(watcher, &paths, &explicit_files)
    }
}

fn is_read_only_access_event(event: &Event) -> bool {
    // inotify reports read-only IN_OPEN as Any; actual writes still emit
    // modification and close-write events.
    matches!(
        event.kind,
        EventKind::Access(
            AccessKind::Read
                | AccessKind::Open(AccessMode::Any | AccessMode::Read)
                | AccessKind::Close(AccessMode::Read)
        )
    )
}

/// Configuration for [`spawn_watcher`].
pub struct WatchConfig {
    /// Roots to watch recursively. Non-existent entries are silently
    /// skipped.
    pub paths: Vec<PathBuf>,
    /// Exact files to watch through their parent directories.
    ///
    /// These files bypass `ignore` filtering, which lets a manifest under an
    /// ignored output directory act as an explicit synchronization point
    /// without forwarding unrelated bundle writes.
    /// Missing parents are watched non-recursively. Directory changes are
    /// forwarded as dependent file paths so hosts can refresh their watches.
    pub explicit_files: Vec<PathBuf>,
    /// Subtrees to ignore. An event is suppressed when its path lives
    /// underneath any entry here. Typical values: the build's `out_dir`,
    /// `node_modules`, `.git`, `target`.
    ///
    /// Each entry is canonicalized at registration time so symlink and
    /// path-form differences (`./dist` vs `dist`) compare correctly.
    pub ignore: Vec<PathBuf>,
    /// Debounce window — events arriving within this window are
    /// coalesced into a single callback invocation.
    pub debounce: Duration,
    /// Optional predicate that allows byte-identical file events through.
    ///
    /// `webui serve --watch` uses this while a rebuild error is active so a
    /// no-op save can retry transient failures. When the predicate returns
    /// `false` (the common clean state), identical saves are still dropped.
    pub retry_unchanged_when: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

/// Inputs that [`WatcherHandle::retarget`] replaces on a running watcher.
///
/// Fields mean the same as their [`WatchConfig`] counterparts.
pub struct WatchTargets {
    /// Roots to watch recursively. Non-existent entries are skipped until a
    /// later retarget finds them.
    pub paths: Vec<PathBuf>,
    /// Exact files to watch through their parent directories, bypassing
    /// `ignore`.
    pub explicit_files: Vec<PathBuf>,
    /// Subtrees whose events are suppressed.
    pub ignore: Vec<PathBuf>,
}

/// Event filtering state shared by the debouncer thread and
/// [`WatcherHandle::retarget`].
struct EventFilter {
    ignore: Vec<PathBuf>,
    explicit_files: Vec<PathBuf>,
    content_hashes: HashMap<PathBuf, u64>,
    hash_buffer: [u8; HASH_BUFFER_SIZE],
}

impl EventFilter {
    fn new() -> Self {
        Self {
            ignore: Vec::new(),
            explicit_files: Vec::new(),
            content_hashes: HashMap::new(),
            hash_buffer: [0; HASH_BUFFER_SIZE],
        }
    }

    /// Filter by new targets and restart content baselines, as a new watcher
    /// would: exact files compare with their current bytes.
    fn reset(&mut self, ignore: Vec<PathBuf>, explicit_files: Vec<PathBuf>) {
        self.ignore = ignore;
        self.explicit_files = explicit_files;
        self.content_hashes.clear();
        for file in &self.explicit_files {
            content_changed(&mut self.content_hashes, file, &mut self.hash_buffer);
        }
    }

    /// Changed source paths in one debounce window.
    fn changed_paths(&mut self, events: &[DebouncedPath], retry_unchanged: bool) -> Vec<PathBuf> {
        // Filter out ignored paths and dedupe (notify can emit
        // duplicate events for the same path within a window).
        let mut paths: Vec<PathBuf> = Vec::with_capacity(events.len());
        let mut seen: HashSet<PathBuf> = HashSet::with_capacity(events.len());
        for event in events {
            self.collect_event_paths(event, &mut seen, &mut paths);
        }
        // Recursive backends emit directory metadata events alongside
        // file writes. Existing directories are not source changes and
        // would otherwise retrigger a rebuild after every build; keep
        // missing paths so directory/file deletions still rebuild.
        paths.retain(|path| !path.is_dir());
        // Drop paths whose content is byte-identical to the last event.
        // Editors fire a write on every Ctrl+S even when nothing changed;
        // rebuilding then is pure wasted work, so a no-op save triggers no
        // rebuild at all in the clean state. When the caller reports that a
        // rebuild error is active, unchanged events are allowed through so a
        // no-op save can retry transient failures. Deletions and oversized
        // files always count as changed (see `content_changed`).
        paths.retain(|path| {
            should_forward_path(
                &mut self.content_hashes,
                path,
                retry_unchanged,
                &mut self.hash_buffer,
            )
        });
        paths
    }

    fn collect_event_paths(
        &self,
        event: &DebouncedPath,
        seen: &mut HashSet<PathBuf>,
        paths: &mut Vec<PathBuf>,
    ) {
        let is_directory = event.path.is_dir();
        if !self.explicit_files.is_empty() && (is_directory || !event.path.exists()) {
            if let Some(directory) = normalize_explicit_file(&event.path) {
                // Recursive backends can attach after a new directory is populated,
                // leaving its creation event as the only signal for included files.
                for file in &self.explicit_files {
                    if file != &directory
                        && file.starts_with(&directory)
                        && seen.insert(file.clone())
                    {
                        paths.push(file.clone());
                    }
                }
            }
        }
        if is_directory && event.scan_directory && !is_ignored(&event.path, &self.ignore) {
            self.collect_directory_files(&event.path, seen, paths);
        }
        if !is_directory
            && !should_ignore_event(&event.path, &self.ignore, &self.explicit_files)
            && seen.insert(event.path.clone())
        {
            paths.push(event.path.clone());
        }
    }

    /// Iteratively scan a newly created or moved-in directory so files written
    /// before recursive watches (notably Linux inotify) attached are not lost.
    fn collect_directory_files(
        &self,
        root: &Path,
        seen: &mut HashSet<PathBuf>,
        paths: &mut Vec<PathBuf>,
    ) {
        let Ok(metadata) = std::fs::symlink_metadata(root) else {
            return;
        };
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return;
        }
        let mut stack = vec![root.to_path_buf()];
        let mut visited = 0usize;
        while let Some(directory) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                if visited >= MAX_DIRECTORY_SCAN_ENTRIES {
                    return;
                }
                visited += 1;
                let Ok(file_type) = entry.file_type() else {
                    continue;
                };
                if file_type.is_symlink() {
                    continue;
                }
                let entry_path = entry.path();
                if file_type.is_dir() {
                    if !is_ignored(&entry_path, &self.ignore) {
                        stack.push(entry_path);
                    }
                } else if file_type.is_file()
                    && !should_ignore_event(&entry_path, &self.ignore, &self.explicit_files)
                    && seen.insert(entry_path.clone())
                {
                    paths.push(entry_path);
                }
            }
        }
    }
}

/// Start a debounced recursive watcher.
///
/// The closure `on_event` is invoked once per debounce window with the
/// owned, deduplicated list of paths that changed outside any
/// `cfg.ignore` root. If every event in a window targets an ignored
/// subtree, the callback is not invoked.
///
/// Paths whose file content is byte-identical to the previous event are dropped
/// in the clean state, so a no-op save (e.g. repeated Ctrl+S that rewrites the
/// same bytes) triggers **no** rebuild. If `retry_unchanged_when` returns true,
/// unchanged events are forwarded so callers can retry an active error.
/// Deletions and files larger than an internal cap always count as changed.
///
/// Non-existent paths in `cfg.paths` are silently skipped; this matches
/// the dev-server use case where some watched directories (e.g. an
/// optional `public/`) may not exist yet. Use [`WatcherHandle::retarget`]
/// to change the watched paths later.
///
/// # Errors
///
/// Returns an error if the watcher cannot be created or if a path that
/// exists cannot be watched (typically a permissions issue).
pub fn spawn_watcher<F>(cfg: WatchConfig, on_event: F) -> Result<WatcherHandle>
where
    F: Fn(Vec<PathBuf>) + Send + 'static,
{
    let WatchConfig {
        paths,
        explicit_files,
        ignore,
        debounce,
        retry_unchanged_when,
    } = cfg;
    let filter = Arc::new(Mutex::new(EventFilter::new()));
    let events_filter = Arc::clone(&filter);
    let notify_config = notify::Config::default().with_follow_symlinks(false);
    let debouncer = EventDebouncer::new(
        debounce,
        notify_config,
        move |events| {
            // Ask the host before taking the filter lock.
            let retry_unchanged = retry_unchanged_when
                .as_ref()
                .is_some_and(|predicate| predicate());
            let paths = events_filter
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .changed_paths(&events, retry_unchanged);
            if !paths.is_empty() {
                on_event(paths);
            }
        },
        |error| {
            eprintln!("watcher error: {error:?}");
        },
    )
    .context("Cannot start file watcher")?;

    let mut handle = WatcherHandle {
        debouncer,
        filter,
        subscriptions: Subscriptions::default(),
    };
    handle.retarget(WatchTargets {
        paths,
        explicit_files,
        ignore,
    })?;
    Ok(handle)
}

fn normalize_ignore_path(path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        return normalize_explicit_file(&path).unwrap_or(path);
    }
    std::fs::canonicalize(&path).unwrap_or(path)
}

fn normalize_explicit_file(path: &Path) -> Option<PathBuf> {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return Some(canonical);
    }
    let path = std::path::absolute(path).ok()?;
    for ancestor in path.ancestors().skip(1) {
        if let Ok(canonical) = std::fs::canonicalize(ancestor) {
            return Some(canonical.join(path.strip_prefix(ancestor).ok()?));
        }
    }
    None
}

fn is_explicit_file(event_path: &Path, explicit_files: &[PathBuf]) -> bool {
    if explicit_files.is_empty() {
        return false;
    }
    if explicit_files.iter().any(|path| path == event_path) {
        return true;
    }
    let normalized = std::fs::canonicalize(event_path).unwrap_or_else(|_| event_path.to_path_buf());
    explicit_files.iter().any(|path| path == &normalized)
}

fn should_ignore_event(event_path: &Path, ignore: &[PathBuf], explicit_files: &[PathBuf]) -> bool {
    is_ignored(event_path, ignore) && !is_explicit_file(event_path, explicit_files)
}

fn path_matches_ignore(path: &Path, ignore: &[PathBuf]) -> bool {
    for root in ignore {
        if root.is_absolute() {
            if path.starts_with(root) {
                return true;
            }
            continue;
        }
        // Relative root: treat as a name to match against any path
        // component. Skips the absolute-prefix mismatch trap that
        // would otherwise let `target` / `node_modules` through.
        let mut components = root.components();
        let first = components.next();
        let only_one_component = components.next().is_none();
        if let (Some(first), true) = (first, only_one_component) {
            if path
                .components()
                .any(|c| c.as_os_str() == first.as_os_str())
            {
                return true;
            }
        } else if path.starts_with(root) {
            // Multi-component relative root — fall back to prefix.
            return true;
        }
    }
    false
}

/// Returns true when `event_path` lives under any ignored root.
///
/// Matching uses two strategies:
/// 1. **Absolute roots** (e.g. canonicalized `dist/`): the event path
///    must literally start with the root. Handles "ignore this exact
///    output directory" cases.
/// 2. **Single-component relative roots** (e.g. `node_modules`,
///    `.git`, `target`): match if any component of the event path
///    equals that name. This is what makes `default_ignore_paths()`
///    work universally — `target` matches `/repo/target/...`,
///    `/repo/sub/target/...`, etc., regardless of where the watcher
///    cwd was when the path was registered.
fn is_ignored(event_path: &Path, ignore: &[PathBuf]) -> bool {
    if ignore.is_empty() {
        return false;
    }
    // Check the lexical event path before its canonical form: pnpm
    // dependencies are symlinks whose canonical form drops `node_modules`, and
    // skipping `canonicalize` on already-matched build outputs avoids opening
    // transient Windows handles inside directories being renamed by a build.
    if path_matches_ignore(event_path, ignore) {
        return true;
    }
    std::fs::canonicalize(event_path)
        .ok()
        .or_else(|| normalize_explicit_file(event_path))
        .is_some_and(|candidate| path_matches_ignore(&candidate, ignore))
}

/// Default ignore subtrees common to dev servers. Includes the universal
/// junk: `node_modules`, `.git`, `target`. Callers should append their
/// own build-output directory and any tool-specific cache directories
/// before passing this to [`spawn_watcher`].
#[must_use]
pub fn default_ignore_paths() -> Vec<PathBuf> {
    vec![
        PathBuf::from("node_modules"),
        PathBuf::from(".git"),
        PathBuf::from("target"),
    ]
}

/// Whether `path`'s content changed since the previous event, updating `cache`.
///
/// A path that cannot be read as a regular file within the size cap (deleted,
/// a directory, a permissions error, or oversized) is treated as **changed** so
/// deletions still trigger a rebuild and large files are never silently skipped.
fn content_changed(
    cache: &mut HashMap<PathBuf, u64>,
    path: &Path,
    buffer: &mut [u8; HASH_BUFFER_SIZE],
) -> bool {
    match hash_file(path, buffer) {
        Some(hash) => match cache.insert(path.to_path_buf(), hash) {
            Some(previous) => previous != hash,
            None => true,
        },
        None => {
            cache.retain(|cached, _| cached != path && !cached.starts_with(path));
            true
        }
    }
}

fn should_forward_path(
    cache: &mut HashMap<PathBuf, u64>,
    path: &Path,
    retry_unchanged: bool,
    buffer: &mut [u8; HASH_BUFFER_SIZE],
) -> bool {
    content_changed(cache, path, buffer) || retry_unchanged
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use std::sync::mpsc::{self, RecvTimeoutError};

    fn event(path: &Path) -> DebouncedPath {
        DebouncedPath {
            path: path.to_path_buf(),
            scan_directory: false,
        }
    }

    fn scan_event(path: &Path) -> DebouncedPath {
        DebouncedPath {
            path: path.to_path_buf(),
            scan_directory: true,
        }
    }

    #[test]
    fn reset_restarts_content_baselines_like_a_new_watcher() {
        let dir = tempfile::tempdir().unwrap();
        let exact = dir.path().join("state.json");
        let source = dir.path().join("page.md");
        std::fs::write(&exact, "1").unwrap();
        std::fs::write(&source, "# Page").unwrap();
        let mut filter = EventFilter::new();
        filter.reset(Vec::new(), vec![exact.clone()]);

        assert!(filter.changed_paths(&[event(&exact)], false).is_empty());
        assert_eq!(
            filter.changed_paths(&[event(&source)], false),
            std::slice::from_ref(&source)
        );
        assert!(filter.changed_paths(&[event(&source)], false).is_empty());

        std::fs::write(&exact, "2").unwrap();
        filter.reset(Vec::new(), vec![exact.clone()]);
        assert!(filter.changed_paths(&[event(&exact)], false).is_empty());
        assert_eq!(filter.changed_paths(&[event(&source)], false), [source]);
    }

    #[test]
    fn retarget_delivers_edits_observed_before_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("page.md");
        std::fs::write(&source, "# One")?;
        let (sender, receiver) = mpsc::channel();
        let mut watcher = spawn_watcher(
            WatchConfig {
                paths: vec![dir.path().to_path_buf()],
                explicit_files: Vec::new(),
                ignore: Vec::new(),
                debounce: Duration::from_millis(50),
                retry_unchanged_when: None,
            },
            move |paths| {
                let _ = sender.send(paths);
            },
        )?;

        std::fs::write(&source, "# Two")?;
        // A host refreshing its inputs right after the edit must not drop it.
        watcher.retarget(WatchTargets {
            paths: vec![dir.path().to_path_buf()],
            explicit_files: Vec::new(),
            ignore: Vec::new(),
        })?;
        let changed = receiver.recv_timeout(Duration::from_secs(5))?;
        let source = std::fs::canonicalize(&source)?;
        assert!(
            changed
                .iter()
                .any(|path| std::fs::canonicalize(path).is_ok_and(|path| path == source)),
            "missing {} in {changed:?}",
            source.display()
        );
        Ok(())
    }

    #[test]
    fn changing_ignores_preserves_pending_exact_source_edits() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("entry.ts");
        std::fs::write(&source, "export const value = 1;")?;
        let (sender, receiver) = mpsc::channel();
        let mut watcher = spawn_watcher(
            WatchConfig {
                paths: vec![dir.path().to_path_buf()],
                explicit_files: vec![source.clone()],
                ignore: Vec::new(),
                debounce: Duration::from_millis(50),
                retry_unchanged_when: None,
            },
            move |paths| {
                let _ = sender.send(paths);
            },
        )?;
        std::fs::write(&source, "export const value = 2;")?;
        watcher.set_ignored_paths(vec![dir.path().join("dist")]);
        let changed = receiver.recv_timeout(Duration::from_secs(5))?;
        let source = source.canonicalize()?;
        assert!(
            changed
                .iter()
                .any(|path| path.canonicalize().is_ok_and(|path| path == source)),
            "missing {} in {changed:?}",
            source.display()
        );
        Ok(())
    }

    #[test]
    fn retarget_moves_exact_file_subscriptions() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let first = dir.path().join("target/first/state.json");
        let second = dir.path().join("target/second/state.json");
        for file in [&first, &second] {
            std::fs::create_dir_all(file.parent().context("state parent")?)?;
            std::fs::write(file, "1")?;
        }
        let ignore = || vec![PathBuf::from("target")];
        let (sender, receiver) = mpsc::channel();
        let mut watcher = spawn_watcher(
            WatchConfig {
                paths: Vec::new(),
                explicit_files: vec![first.clone()],
                ignore: ignore(),
                debounce: Duration::from_millis(25),
                retry_unchanged_when: None,
            },
            move |paths| {
                let _ = sender.send(paths);
            },
        )?;

        watcher.retarget(WatchTargets {
            paths: Vec::new(),
            explicit_files: vec![second.clone()],
            ignore: ignore(),
        })?;
        std::fs::write(&first, "2")?;
        let stale = receiver.recv_timeout(Duration::from_millis(500));
        assert!(
            matches!(stale, Err(RecvTimeoutError::Timeout)),
            "a released include must not rebuild: {stale:?}"
        );
        std::fs::write(&second, "2")?;
        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(5))?,
            [std::fs::canonicalize(&second)?]
        );
        Ok(())
    }

    #[test]
    fn is_ignored_matches_descendant() {
        let dir = tempfile::tempdir().unwrap();
        let dist = dir.path().join("dist");
        std::fs::create_dir(&dist).unwrap();
        let nested = dist.join("a/b.html");
        std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
        std::fs::write(&nested, "x").unwrap();

        let ignore = vec![std::fs::canonicalize(&dist).unwrap()];
        assert!(is_ignored(&nested, &ignore));
    }

    #[test]
    fn explicit_manifest_bypasses_ignored_output_directory() {
        let dir = tempfile::tempdir().unwrap();
        let dist = dir.path().join("dist");
        std::fs::create_dir(&dist).unwrap();
        let manifest = dist.join("webui-projection.json");
        let bundle = dist.join("index.js");
        std::fs::write(&manifest, "{}").unwrap();
        std::fs::write(&bundle, "export {};").unwrap();

        let ignore = vec![std::fs::canonicalize(&dist).unwrap()];
        let explicit = vec![std::fs::canonicalize(&manifest).unwrap()];
        assert!(!should_ignore_event(&manifest, &ignore, &explicit));
        assert!(should_ignore_event(&bundle, &ignore, &explicit));
    }

    #[test]
    fn explicit_file_tracks_missing_parent_directories() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("target/new/state.json");
        let normalized = normalize_explicit_file(&file)
            .ok_or_else(|| std::io::Error::other("missing include was discarded"))?;
        assert_eq!(
            normalized,
            std::fs::canonicalize(dir.path())?.join("target/new/state.json")
        );
        std::fs::create_dir_all(
            file.parent()
                .ok_or_else(|| std::io::Error::other("missing state parent"))?,
        )?;
        std::fs::write(&file, "{}")?;
        assert!(!should_ignore_event(
            &file,
            &[PathBuf::from("target")],
            &[normalized]
        ));
        Ok(())
    }

    #[test]
    fn directory_event_rechecks_explicit_files_created_before_recursive_watch() {
        let dir = tempfile::tempdir().unwrap();
        let directory = dir.path().join("target/new");
        let file = directory.join("state.json");
        let explicit = vec![normalize_explicit_file(&file).unwrap()];
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(&file, "{}").unwrap();
        let mut filter = EventFilter::new();
        filter.reset(vec![PathBuf::from("target")], explicit.clone());
        let mut seen = HashSet::new();
        let mut paths = Vec::new();
        filter.collect_event_paths(&event(&directory), &mut seen, &mut paths);
        assert_eq!(paths, explicit);
    }

    #[test]
    fn directory_rechecks_dedupe_and_skip_unchanged_explicit_files() {
        let dir = tempfile::tempdir().unwrap();
        let directory = dir.path().join("target/new");
        std::fs::create_dir_all(&directory).unwrap();
        let file = directory.join("state.json");
        std::fs::write(&file, "{}").unwrap();
        let explicit = vec![normalize_explicit_file(&file).unwrap()];
        let mut filter = EventFilter::new();
        filter.reset(vec![PathBuf::from("target")], explicit.clone());
        let mut hashes = HashMap::new();
        let mut buffer = [0_u8; HASH_BUFFER_SIZE];
        assert!(content_changed(&mut hashes, &explicit[0], &mut buffer));
        let mut seen = HashSet::new();
        let mut paths = Vec::new();
        for _ in 0..2 {
            filter.collect_event_paths(&event(&directory), &mut seen, &mut paths);
        }
        assert_eq!(paths, explicit);
        assert!(!should_forward_path(
            &mut hashes,
            &paths[0],
            false,
            &mut buffer
        ));
        std::fs::write(&file, "{\"count\":7}").unwrap();
        assert!(should_forward_path(
            &mut hashes,
            &paths[0],
            false,
            &mut buffer
        ));
    }

    #[test]
    fn directory_events_ignore_unrelated_files_and_recheck_removed_parents() {
        let dir = tempfile::tempdir().unwrap();
        let directory = dir.path().join("target/new");
        let unrelated = dir.path().join("target/other");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::create_dir_all(&unrelated).unwrap();
        let file = directory.join("state.json");
        std::fs::write(&file, "{}").unwrap();
        let explicit = vec![normalize_explicit_file(&file).unwrap()];
        let mut filter = EventFilter::new();
        filter.reset(vec![PathBuf::from("target")], explicit.clone());
        let mut seen = HashSet::new();
        let mut paths = Vec::new();
        filter.collect_event_paths(&event(&unrelated), &mut seen, &mut paths);
        assert!(paths.is_empty());
        std::fs::remove_file(&file).unwrap();
        std::fs::remove_dir(&directory).unwrap();
        filter.collect_event_paths(&event(&directory), &mut seen, &mut paths);
        assert_eq!(paths, explicit);
    }

    #[test]
    fn created_directory_event_discovers_nested_files_while_parent_metadata_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("web/home-page/nested");
        let deep = nested.join("deep");
        std::fs::create_dir_all(&deep).unwrap();
        let note = deep.join("note.txt");
        std::fs::write(&note, "new nested directory").unwrap();

        let mut filter = EventFilter::new();
        // A plain metadata event on an existing directory must not scan its tree.
        assert!(filter.changed_paths(&[event(&nested)], false).is_empty());
        // A directory-creation or rename-destination event scans newly populated files.
        assert_eq!(
            filter.changed_paths(&[scan_event(&nested)], false),
            [note.clone()]
        );
        // A trailing direct file event with identical bytes is deduplicated via the cached hash.
        assert!(filter.changed_paths(&[event(&note)], false).is_empty());
        // Subsequent edits to the discovered file still trigger a rebuild.
        std::fs::write(&note, "nested edit").unwrap();
        assert_eq!(filter.changed_paths(&[event(&note)], false), [note]);
    }

    #[test]
    fn created_ignored_directory_and_deleted_ignored_entries_stay_suppressed() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        let ignored_file = target.join("nested/generated.txt");

        let mut filter = EventFilter::new();
        // Ignore path normalized before `target` exists on disk.
        filter.reset(vec![normalize_ignore_path(target.clone())], Vec::new());

        std::fs::create_dir_all(ignored_file.parent().unwrap()).unwrap();
        std::fs::write(&ignored_file, "generated").unwrap();
        assert!(filter
            .changed_paths(&[scan_event(&target)], false)
            .is_empty());
        assert!(filter
            .changed_paths(&[event(&ignored_file)], false)
            .is_empty());

        std::fs::remove_dir_all(&target).unwrap();
        assert!(filter
            .changed_paths(&[event(&ignored_file)], false)
            .is_empty());
    }

    #[test]
    fn removed_directory_prunes_cached_descendant_hashes() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("nested");
        let deep = nested.join("deep");
        let note = deep.join("note.txt");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(&note, "same content").unwrap();

        let mut filter = EventFilter::new();
        assert_eq!(
            filter.changed_paths(&[scan_event(&nested)], false),
            [note.clone()]
        );
        assert!(filter.changed_paths(&[event(&note)], false).is_empty());

        std::fs::remove_dir_all(&nested).unwrap();
        assert_eq!(
            filter.changed_paths(&[event(&nested)], false),
            [nested.clone()]
        );

        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(&note, "same content").unwrap();
        assert_eq!(filter.changed_paths(&[scan_event(&nested)], false), [note]);
    }

    #[test]
    fn spawn_watcher_detects_rapid_nested_directory_creation_and_write() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (sender, receiver) = mpsc::channel();
        let _watcher = spawn_watcher(
            WatchConfig {
                paths: vec![dir.path().to_path_buf()],
                explicit_files: Vec::new(),
                ignore: Vec::new(),
                debounce: Duration::from_millis(25),
                retry_unchanged_when: None,
            },
            move |paths| {
                let _ = sender.send(paths);
            },
        )?;

        for index in 0..5 {
            let deep = dir.path().join(format!("nested-{index}/deep"));
            std::fs::create_dir_all(&deep)?;
            let note = deep.join("note.txt");
            std::fs::write(&note, format!("new nested directory {index}"))?;

            let canonical = std::fs::canonicalize(&note)?;
            let changed = receiver.recv_timeout(Duration::from_secs(5))?;
            assert!(
                changed
                    .iter()
                    .any(|path| std::fs::canonicalize(path).is_ok_and(|path| path == canonical)),
                "iteration {index}: missing {} in {changed:?}",
                canonical.display()
            );

            std::fs::write(&note, format!("nested edit {index}"))?;
            let edited = receiver.recv_timeout(Duration::from_secs(5))?;
            assert!(
                edited
                    .iter()
                    .any(|path| std::fs::canonicalize(path).is_ok_and(|path| path == canonical)),
                "iteration {index} edit: missing {} in {edited:?}",
                canonical.display()
            );
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn created_symlink_directory_is_not_followed() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        let secret = outside.path().join("outside.txt");
        std::fs::write(&secret, "do not scan")?;
        let link = dir.path().join("linked");
        std::os::unix::fs::symlink(outside.path(), &link)?;

        let mut filter = EventFilter::new();
        assert!(filter.changed_paths(&[scan_event(&link)], false).is_empty());
        Ok(())
    }

    #[test]
    fn is_ignored_misses_sibling() {
        let dir = tempfile::tempdir().unwrap();
        let dist = dir.path().join("dist");
        let other = dir.path().join("src/a.md");
        std::fs::create_dir(&dist).unwrap();
        std::fs::create_dir_all(other.parent().unwrap()).unwrap();
        std::fs::write(&other, "x").unwrap();

        let ignore = vec![std::fs::canonicalize(&dist).unwrap()];
        assert!(!is_ignored(&other, &ignore));
    }

    #[test]
    fn is_ignored_matches_relative_component_anywhere() {
        // `target` (single relative component) must match no matter
        // how deep — this is how default_ignore_paths() actually
        // works in the wild against absolute paths from notify.
        let ignore = vec![PathBuf::from("target")];
        assert!(is_ignored(Path::new("/repo/target/debug/build"), &ignore));
        assert!(is_ignored(
            Path::new("/repo/sub/crate/target/foo.rs"),
            &ignore
        ));
        assert!(!is_ignored(Path::new("/repo/src/target_name.rs"), &ignore));
    }

    #[test]
    fn is_ignored_handles_node_modules_and_git() {
        let ignore = default_ignore_paths();
        assert!(is_ignored(
            Path::new("/repo/node_modules/foo/index.js"),
            &ignore
        ));
        assert!(is_ignored(Path::new("/repo/.git/HEAD"), &ignore));
        assert!(!is_ignored(Path::new("/repo/src/index.ts"), &ignore));
    }

    #[test]
    fn read_only_access_events_are_not_content_changes() {
        use notify::event::ModifyKind;

        for kind in [
            AccessKind::Read,
            AccessKind::Open(AccessMode::Any),
            AccessKind::Open(AccessMode::Read),
            AccessKind::Close(AccessMode::Read),
        ] {
            assert!(is_read_only_access_event(&Event::new(EventKind::Access(
                kind
            ))));
        }
        for kind in [
            AccessKind::Any,
            AccessKind::Open(AccessMode::Write),
            AccessKind::Close(AccessMode::Write),
        ] {
            assert!(!is_read_only_access_event(&Event::new(EventKind::Access(
                kind
            ))));
        }
        assert!(!is_read_only_access_event(&Event::new(EventKind::Modify(
            ModifyKind::Any
        ))));
    }

    #[cfg(unix)]
    #[test]
    fn is_ignored_matches_node_modules_symlink_path() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("packages/example");
        let node_modules = dir.path().join("node_modules");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::create_dir(&node_modules).unwrap();
        std::fs::write(package.join("index.js"), "export {};").unwrap();
        symlink(&package, node_modules.join("example")).unwrap();

        let linked_file = node_modules.join("example/index.js");
        let canonical = std::fs::canonicalize(&linked_file).unwrap();
        assert!(!canonical
            .components()
            .any(|component| component.as_os_str() == "node_modules"));
        assert!(is_ignored(&linked_file, &[PathBuf::from("node_modules")]));
    }

    #[test]
    fn unchanged_save_can_retry_when_error_active() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.css");
        std::fs::write(&file, "a { color: red; }").unwrap();
        let mut cache = HashMap::new();
        let mut buffer = [0_u8; HASH_BUFFER_SIZE];

        assert!(should_forward_path(&mut cache, &file, false, &mut buffer));
        assert!(!should_forward_path(&mut cache, &file, false, &mut buffer));
        assert!(should_forward_path(&mut cache, &file, true, &mut buffer));
        assert!(!should_forward_path(&mut cache, &file, false, &mut buffer));

        std::fs::write(&file, "a { color: blue; }").unwrap();
        assert!(should_forward_path(&mut cache, &file, true, &mut buffer));
        assert!(!should_forward_path(&mut cache, &file, false, &mut buffer));
    }

    #[test]
    fn unhashable_paths_forget_cached_content() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("a.css");
        let mut cache = HashMap::new();
        let mut buffer = [0_u8; HASH_BUFFER_SIZE];

        for replacement in ["deleted", "directory", "oversized"] {
            std::fs::write(&file, "original")?;
            assert!(content_changed(&mut cache, &file, &mut buffer));
            assert!(!content_changed(&mut cache, &file, &mut buffer));

            std::fs::remove_file(&file)?;
            match replacement {
                "directory" => std::fs::create_dir(&file)?,
                "oversized" => std::fs::File::create(&file)?.set_len(8 * 1024 * 1024 + 1)?,
                _ => {}
            }
            for _ in 0..2 {
                assert!(content_changed(&mut cache, &file, &mut buffer));
                assert!(!cache.contains_key(&file));
            }
            match replacement {
                "directory" => std::fs::remove_dir(&file)?,
                "oversized" => std::fs::remove_file(&file)?,
                _ => {}
            }
        }
        std::fs::write(&file, "original")?;
        assert!(content_changed(&mut cache, &file, &mut buffer));
        Ok(())
    }

    #[test]
    fn hash_buffer_is_reused_across_files_and_event_batches() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = [
            dir.path().join("large.css"),
            dir.path().join("empty.css"),
            dir.path().join("small.css"),
        ];
        for (path, size) in paths.iter().zip([3 * HASH_BUFFER_SIZE + 1, 0, 7]) {
            std::fs::write(path, vec![b'x'; size])?;
        }
        let mut cache = HashMap::new();
        let mut buffer = [0_u8; HASH_BUFFER_SIZE];
        for changed in [true, false, false] {
            for path in &paths {
                assert_eq!(content_changed(&mut cache, path, &mut buffer), changed);
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_symlink_loop_forgets_cached_content() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("unreadable.css");
        std::fs::write(&file, "original")?;
        let mut cache = HashMap::new();
        let mut buffer = [0_u8; HASH_BUFFER_SIZE];
        assert!(content_changed(&mut cache, &file, &mut buffer));
        std::fs::remove_file(&file)?;
        std::os::unix::fs::symlink("unreadable.css", &file)?;
        assert!(content_changed(&mut cache, &file, &mut buffer));
        assert!(!cache.contains_key(&file));
        std::fs::remove_file(&file)?;
        std::fs::write(&file, "original")?;
        assert!(content_changed(&mut cache, &file, &mut buffer));
        Ok(())
    }
}
