// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

use notify::{Config, Event, RecommendedWatcher, RecursiveMode, Watcher};

use super::debouncer::DebouncerMessage;
use super::is_read_only_access_event;

/// Notify backends that feed one debouncer.
///
/// Recursive roots and exact-file parents use separate backends. Exact-file
/// parents are re-registered on every retarget, and FSEvents applies each
/// subscription change by restarting its stream, which would also drop root
/// events during the restart.
pub(super) struct ContentChangeWatcher {
    roots: RecommendedWatcher,
    files: Option<RecommendedWatcher>,
    file_paths: HashSet<PathBuf>,
    sender: Sender<DebouncerMessage>,
    config: Config,
}

fn backend(
    sender: &Sender<DebouncerMessage>,
    config: Config,
) -> notify::Result<RecommendedWatcher> {
    let sender = sender.clone();
    RecommendedWatcher::new(
        move |event: notify::Result<Event>| {
            if matches!(&event, Ok(event) if is_read_only_access_event(event)) {
                return;
            }
            let _ = sender.send(DebouncerMessage::Event(event));
        },
        config,
    )
}

impl ContentChangeWatcher {
    pub(super) fn from_sender(
        sender: Sender<DebouncerMessage>,
        config: Config,
    ) -> notify::Result<Self> {
        Ok(Self {
            roots: backend(&sender, config)?,
            files: None,
            file_paths: HashSet::new(),
            sender,
            config,
        })
    }

    pub(super) fn watch(
        &mut self,
        path: &Path,
        recursive_mode: RecursiveMode,
    ) -> notify::Result<()> {
        if recursive_mode == RecursiveMode::Recursive {
            return self.roots.watch(path, recursive_mode);
        }
        let files = match self.files.take() {
            Some(files) => files,
            None => backend(&self.sender, self.config)?,
        };
        self.files.insert(files).watch(path, recursive_mode)?;
        self.file_paths.insert(path.to_path_buf());
        Ok(())
    }

    pub(super) fn unwatch(&mut self, path: &Path) -> notify::Result<()> {
        if !self.file_paths.remove(path) {
            return self.roots.unwatch(path);
        }
        match &mut self.files {
            Some(files) => files.unwatch(path),
            None => Ok(()),
        }
    }
}
