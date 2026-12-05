// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use notify::event::{CreateKind, ModifyKind, RenameMode};
use notify::{Config, Event, EventKind};

use super::backend::ContentChangeWatcher;

/// One deduplicated path flushed at the end of a debounce window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DebouncedPath {
    pub path: PathBuf,
    /// True when the path received a directory-creation or rename-destination
    /// event, so newly populated descendants must be scanned once the batch
    /// settles.
    pub scan_directory: bool,
}

pub(super) enum DebouncerMessage {
    Event(notify::Result<Event>),
    Shutdown,
}

/// Trailing-edge event debouncer backed by [`ContentChangeWatcher`].
///
/// Extends the batch deadline as bursts arrive (up to `4 * debounce`) so
/// multi-step filesystem operations such as atomic write+rename or recursive
/// `mkdir`+`write` flush together in one batch without losing `EventKind`.
pub(super) struct EventDebouncer {
    watcher: Option<ContentChangeWatcher>,
    stop: Sender<DebouncerMessage>,
    thread: Option<JoinHandle<()>>,
}

impl EventDebouncer {
    pub(super) fn new<F, E>(
        debounce: Duration,
        notify_config: Config,
        mut on_batch: F,
        mut on_error: E,
    ) -> notify::Result<Self>
    where
        F: FnMut(Vec<DebouncedPath>) + Send + 'static,
        E: FnMut(notify::Error) + Send + 'static,
    {
        let (tx, rx) = mpsc::channel();
        let watcher = ContentChangeWatcher::from_sender(tx.clone(), notify_config)?;
        let thread = thread::Builder::new()
            .name("webui-watcher-debouncer".into())
            .spawn(move || {
                let mut batch = DebounceBatch::new(debounce);
                loop {
                    if let Some(deadline) = batch.deadline() {
                        let now = Instant::now();
                        if now >= deadline {
                            let flushed = batch.drain();
                            if !flushed.is_empty() {
                                on_batch(flushed);
                            }
                            continue;
                        }
                        match rx.recv_timeout(deadline - now) {
                            Ok(DebouncerMessage::Event(Ok(event))) => {
                                batch.record(event, Instant::now());
                            }
                            Ok(DebouncerMessage::Event(Err(error))) => on_error(error),
                            Ok(DebouncerMessage::Shutdown)
                            | Err(RecvTimeoutError::Disconnected) => {
                                break;
                            }
                            Err(RecvTimeoutError::Timeout) => {
                                let flushed = batch.drain();
                                if !flushed.is_empty() {
                                    on_batch(flushed);
                                }
                            }
                        }
                    } else {
                        match rx.recv() {
                            Ok(DebouncerMessage::Event(Ok(event))) => {
                                batch.record(event, Instant::now());
                            }
                            Ok(DebouncerMessage::Event(Err(error))) => on_error(error),
                            Ok(DebouncerMessage::Shutdown) | Err(_) => break,
                        }
                    }
                }
            })
            .map_err(notify::Error::io)?;

        Ok(Self {
            watcher: Some(watcher),
            stop: tx,
            thread: Some(thread),
        })
    }

    pub(super) fn watcher(&mut self) -> Option<&mut ContentChangeWatcher> {
        self.watcher.as_mut()
    }
}

impl Drop for EventDebouncer {
    fn drop(&mut self) {
        // Stop native OS watchers first so no further events are queued.
        self.watcher.take();
        let _ = self.stop.send(DebouncerMessage::Shutdown);
        if let Some(handle) = self.thread.take() {
            if handle.thread().id() != thread::current().id() {
                let _ = handle.join();
            }
        }
    }
}

/// Pure batch accumulator, separated for deterministic unit testing.
struct DebounceBatch {
    entries: HashMap<PathBuf, bool>,
    batch_start: Option<Instant>,
    deadline: Option<Instant>,
    debounce: Duration,
    max_wait: Duration,
}

impl DebounceBatch {
    fn new(debounce: Duration) -> Self {
        Self {
            entries: HashMap::new(),
            batch_start: None,
            deadline: None,
            debounce,
            max_wait: debounce.saturating_mul(4),
        }
    }

    fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    fn record(&mut self, event: Event, now: Instant) {
        if event.paths.is_empty() {
            return;
        }
        let start = *self.batch_start.get_or_insert(now);
        let next = (now + self.debounce).min(start + self.max_wait);
        self.deadline = Some(next);
        let count = event.paths.len();
        for (index, path) in event.paths.into_iter().enumerate() {
            let scan = should_scan_directory(event.kind, index, count);
            self.entries
                .entry(path)
                .and_modify(|existing| *existing |= scan)
                .or_insert(scan);
        }
    }

    fn drain(&mut self) -> Vec<DebouncedPath> {
        self.batch_start = None;
        self.deadline = None;
        self.entries
            .drain()
            .map(|(path, scan_directory)| DebouncedPath {
                path,
                scan_directory,
            })
            .collect()
    }
}

/// Whether `path_index` of an event with `kind` may introduce an existing
/// directory whose children were populated before recursive watches attached.
pub(super) fn should_scan_directory(kind: EventKind, path_index: usize, path_count: usize) -> bool {
    match kind {
        EventKind::Create(CreateKind::Folder | CreateKind::Any)
        | EventKind::Modify(ModifyKind::Name(RenameMode::To | RenameMode::Any)) => true,
        EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => path_index + 1 == path_count,
        _ => false,
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use notify::event::{DataChange, MetadataKind, RemoveKind};

    #[test]
    fn trailing_edge_coalesces_atomic_write_and_rename_into_one_batch() {
        let mut batch = DebounceBatch::new(Duration::from_millis(50));
        let start = Instant::now();
        let tmp = PathBuf::from("web/atomic.html");
        let dst = PathBuf::from("web/home.html");

        batch.record(
            Event::new(EventKind::Create(CreateKind::File)).add_path(tmp.clone()),
            start,
        );
        assert_eq!(batch.deadline(), Some(start + Duration::from_millis(50)));

        let second = start + Duration::from_millis(2);
        batch.record(
            Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
                .add_path(tmp.clone())
                .add_path(dst.clone()),
            second,
        );
        // Deadline extends cleanly from the later event rather than splitting the burst.
        assert_eq!(batch.deadline(), Some(second + Duration::from_millis(50)));

        let flushed = batch.drain();
        assert_eq!(batch.deadline(), None);
        assert_eq!(flushed.len(), 2);
        assert!(flushed.contains(&DebouncedPath {
            path: tmp,
            scan_directory: false,
        }));
        assert!(flushed.contains(&DebouncedPath {
            path: dst,
            scan_directory: true,
        }));
    }

    #[test]
    fn continuous_burst_caps_deadline_at_max_wait() {
        let mut batch = DebounceBatch::new(Duration::from_millis(50));
        let start = Instant::now();
        for step in 0..10 {
            batch.record(
                Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)))
                    .add_path(PathBuf::from("a.html")),
                start + Duration::from_millis(step * 40),
            );
        }
        assert_eq!(batch.deadline(), Some(start + Duration::from_millis(200)));
    }

    #[test]
    fn scan_directory_flag_sticks_across_subsequent_metadata_events() {
        let mut batch = DebounceBatch::new(Duration::from_millis(50));
        let start = Instant::now();
        let dir = PathBuf::from("web/nested");

        batch.record(
            Event::new(EventKind::Create(CreateKind::Folder)).add_path(dir.clone()),
            start,
        );
        batch.record(
            Event::new(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)))
                .add_path(dir.clone()),
            start + Duration::from_millis(5),
        );

        assert_eq!(
            batch.drain(),
            vec![DebouncedPath {
                path: dir,
                scan_directory: true,
            }]
        );
    }

    #[test]
    fn parent_metadata_and_generic_modify_events_do_not_scan_directories() {
        for kind in [
            EventKind::Modify(ModifyKind::Any),
            EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)),
            EventKind::Modify(ModifyKind::Data(DataChange::Any)),
            EventKind::Modify(ModifyKind::Name(RenameMode::From)),
            EventKind::Create(CreateKind::File),
            EventKind::Remove(RemoveKind::Folder),
        ] {
            assert!(!should_scan_directory(kind, 0, 1), "{kind:?}");
        }
        assert!(!should_scan_directory(
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            0,
            2
        ));
        assert!(should_scan_directory(
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            1,
            2
        ));
    }
}
