// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Cross-platform child-process lifecycle management.
//!
//! Provides spawning children in their own process group and graceful shutdown
//! via SIGTERM (Unix) or `CTRL_BREAK_EVENT` (Windows), with a timed fallback
//! to a forced kill.
//!
//! On Windows, spawned children are assigned to a Job Object so the entire
//! process tree is terminated when the handle is dropped  even when the direct
//! child is a `cmd.exe /c` wrapper.

use std::collections::VecDeque;
use std::path::Path;
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::util;

/// Maximum time to wait for a child to exit after a graceful stop signal before
/// escalating to a forced kill.
const GRACEFUL_TIMEOUT: Duration = Duration::from_secs(3);

/// Maximum number of recent output lines retained per captured child process.
const MAX_CAPTURED_LINES: usize = 80;

/// Maximum byte length retained for a single captured output line.
const MAX_CAPTURED_LINE_BYTES: usize = 1024;

/// Chunk size used when draining captured child pipes.
const CAPTURE_READ_CHUNK_BYTES: usize = 4096;

/// Grace period to wait for captured pipe readers to reach EOF after a
/// graceful stop before escalating to a forced process-group kill.
const READER_DRAIN_GRACE: Duration = Duration::from_millis(500);

/// Maximum time to wait for pipe readers to finish after a forced kill before
/// detaching them and returning the captured snapshot.
const READER_DRAIN_FORCE_TIMEOUT: Duration = Duration::from_secs(2);

/// A port that must remain free before starting a managed process group.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReservedPort<'a> {
    label: &'a str,
    port: u16,
}

impl<'a> ReservedPort<'a> {
    #[must_use]
    pub const fn new(label: &'a str, port: u16) -> Self {
        Self { label, port }
    }
}

// ---------------------------------------------------------------------------
// ManagedChild
// ---------------------------------------------------------------------------

/// A child process with platform-specific process-tree tracking.
///
/// On Windows this wraps the child in a Job Object so that `cmd.exe /c`
/// wrapper processes and their descendants are cleaned up on drop.
pub struct ManagedChild {
    inner: Child,
    reaped: Option<std::process::ExitStatus>,
    #[cfg(windows)]
    _job: sys::JobHandle,
    #[cfg(windows)]
    pending_exit: Option<std::process::ExitStatus>,
}

impl ManagedChild {
    /// Return whether the direct child has already been reaped.
    #[must_use]
    pub fn is_reaped(&self) -> bool {
        self.reaped.is_some()
    }

    /// Return the cached exit status once the child has been reaped.
    #[must_use]
    pub fn reaped_status(&self) -> Option<std::process::ExitStatus> {
        self.reaped
    }

    /// Check whether the child has exited without reaping a Unix process-group
    /// leader, keeping its PID/PGID pinned until group cleanup completes.
    ///
    /// On Windows, also reports an immediate exit when the direct child failed
    /// (non-zero status) even if a job descendant is still alive, while
    /// preserving the wrapper-handoff behavior for zero-status exits.
    pub fn peek_exited(&mut self) -> std::io::Result<bool> {
        if self.reaped.is_some() {
            return Ok(true);
        }

        #[cfg(unix)]
        {
            sys::peek_exited(&self.inner)
        }

        #[cfg(windows)]
        {
            if self.try_wait()?.is_some() {
                return Ok(true);
            }
            Ok(self.pending_exit.is_some_and(|status| !status.success()))
        }
    }

    /// Check if the child has exited without blocking.
    pub fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        if let Some(status) = self.reaped {
            return Ok(Some(status));
        }

        #[cfg(windows)]
        if self.pending_exit.is_some() {
            if self._job.has_active_processes() {
                return Ok(None);
            }
            let status = self.pending_exit.take();
            self.reaped = status;
            return Ok(status);
        }

        let status = self.inner.try_wait()?;

        #[cfg(windows)]
        if let Some(status) = status {
            if self._job.has_active_processes() {
                self.pending_exit = Some(status);
                return Ok(None);
            }
            self.reaped = Some(status);
            return Ok(Some(status));
        }

        #[cfg(not(windows))]
        if let Some(status) = status {
            self.reaped = Some(status);
        }

        Ok(status)
    }

    /// Block until the child exits and return its status.
    pub fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        if let Some(status) = self.reaped {
            return Ok(status);
        }

        #[cfg(windows)]
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            thread::sleep(Duration::from_millis(50));
        }

        #[cfg(not(windows))]
        {
            let status = self.inner.wait()?;
            self.reaped = Some(status);
            Ok(status)
        }
    }

    /// Send a graceful stop signal to the child's process group if not reaped.
    fn signal_graceful_stop(&self) {
        if self.reaped.is_some() {
            return;
        }
        #[cfg(windows)]
        if self.pending_exit.is_some() {
            return;
        }
        sys::send_graceful_stop(&self.inner);
    }

    /// Force-kill the child process and its process group if not yet reaped.
    pub fn kill(&mut self) -> std::io::Result<()> {
        if self.reaped.is_some() {
            return Ok(());
        }

        #[cfg(windows)]
        {
            self._job.terminate_all();
            if self.pending_exit.is_some() {
                return Ok(());
            }
            match self.inner.kill() {
                Ok(()) => Ok(()),
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::InvalidInput | std::io::ErrorKind::NotFound
                    ) =>
                {
                    Ok(())
                }
                Err(error) => Err(error),
            }
        }

        #[cfg(unix)]
        {
            sys::send_force_kill(&self.inner);
            match self.inner.kill() {
                Ok(()) => Ok(()),
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::InvalidInput | std::io::ErrorKind::NotFound
                    ) =>
                {
                    Ok(())
                }
                Err(error) => Err(error),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Spawning
// ---------------------------------------------------------------------------

/// Internal: configure and spawn a command in its own process group with
/// a Job Object on Windows.
fn spawn_managed(command: &mut Command) -> Result<ManagedChild, std::io::Error> {
    sys::configure_process_group(command);
    let child = command.spawn()?;

    #[cfg(windows)]
    let _job = sys::JobHandle::attach(&child);

    Ok(ManagedChild {
        inner: child,
        reaped: None,
        #[cfg(windows)]
        _job,
        #[cfg(windows)]
        pending_exit: None,
    })
}

/// Shared flag to suppress output during shutdown.
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

/// Spawn a labelled child process with prefixed output.
///
/// Each line of stdout and stderr is printed with a colored `[label]` prefix.
/// Reader threads handle the prefixing and terminate when the child's pipes close.
/// Output is suppressed once [`SHUTTING_DOWN`] is set (during Ctrl+C).
pub fn spawn_child_prefixed(
    label: &str,
    cmd: &str,
    args: &[&str],
    cwd: &Path,
    color: console::Color,
) -> Option<ManagedChild> {
    let mut command = util::build_command(cmd, args);
    // Use piped stdin (not null) — tools like esbuild --watch exit when stdin closes.
    // A piped stdin stays open until the parent drops it.
    command
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // Children write through our pipes, not a TTY, so their own `console`
    // color auto-detection disables ANSI and their output arrives plain.
    // Propagate the parent's terminal color decision: force color when we are
    // attached to an interactive terminal (so prefixed child output stays
    // colored), and leave it off when redirected / in CI (so logs stay clean).
    // `CLICOLOR_FORCE` covers the Rust/`console` server; `FORCE_COLOR` covers
    // pnpm and other Node/chalk-based tooling.
    if console::colors_enabled_stderr() {
        command.env("CLICOLOR_FORCE", "1");
        command.env("FORCE_COLOR", "1");
    }

    match spawn_managed(&mut command) {
        Ok(mut managed) => {
            fn pipe_reader<R: std::io::Read + Send + 'static>(
                pipe: R,
                tag: String,
                color: console::Color,
            ) {
                thread::spawn(move || {
                    use std::io::BufRead;
                    for line in std::io::BufReader::new(pipe).lines() {
                        let Ok(line) = line else { break };
                        if SHUTTING_DOWN.load(Ordering::SeqCst) {
                            break;
                        }
                        eprintln!(
                            "  {} {}",
                            console::style(format!("[{tag}]")).fg(color).bold(),
                            line,
                        );
                    }
                });
            }
            if let Some(stdout) = managed.inner.stdout.take() {
                pipe_reader(stdout, label.to_string(), color);
            }
            if let Some(stderr) = managed.inner.stderr.take() {
                pipe_reader(stderr, label.to_string(), color);
            }
            Some(managed)
        }
        Err(e) => {
            eprintln!(
                "  {} [{}] failed to start: {}",
                console::style("✘").red().bold(),
                label,
                e
            );
            None
        }
    }
}

/// A managed child process whose stdout and stderr are continuously drained
/// into a bounded in-memory ring buffer so diagnostics can be surfaced if the
/// process exits unexpectedly or fails a readiness check.
pub struct CapturedChild {
    child: ManagedChild,
    output: Arc<Mutex<VecDeque<String>>>,
    reader_state: Arc<(Mutex<usize>, Condvar)>,
    readers: Vec<thread::JoinHandle<()>>,
}

impl CapturedChild {
    /// Check whether the child has exited without reaping a Unix process-group
    /// leader, keeping its PID/PGID pinned until group cleanup completes.
    pub fn peek_exited(&mut self) -> std::io::Result<bool> {
        self.child.peek_exited()
    }

    /// Return the cached exit status once the child has been reaped.
    #[must_use]
    pub fn reaped_status(&self) -> Option<std::process::ExitStatus> {
        self.child.reaped_status()
    }

    /// Snapshot the currently buffered output lines without stopping the child.
    #[must_use]
    pub fn snapshot_output(&self) -> Vec<String> {
        let guard = match self.output.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.iter().cloned().collect()
    }
}

/// Gracefully stop all captured children in parallel, boundedly drain their
/// pipe readers, force-kill any still-owned process group before reaping the
/// leader, and join finished readers.
pub fn terminate_captured_group(children: &mut [&mut CapturedChild]) {
    let exited = {
        let mut leaders: Vec<&mut ManagedChild> =
            children.iter_mut().map(|child| &mut child.child).collect();
        signal_and_await_leaders(&mut leaders)
    };
    for (child, &has_exited) in children.iter_mut().zip(&exited) {
        if !has_exited {
            let _ = child.child.kill();
        }
    }

    drain_captured_group_readers(children);

    for child in children.iter_mut() {
        if !child.child.is_reaped() {
            // Force-kill the still-owned process group / Job Object before
            // reaping so descendants that ignored SIGTERM (even with
            // redirected stdout/stderr) cannot survive wrapper exit.
            let _ = child.child.kill();
            let _ = child.child.wait();
        }
        if active_reader_count(&child.reader_state) == 0 {
            for reader in child.readers.drain(..) {
                let _ = reader.join();
            }
        } else {
            // Avoid blocking indefinitely if an escaped process still holds a pipe.
            child.readers.clear();
        }
    }
}

fn drain_captured_group_readers(children: &mut [&mut CapturedChild]) {
    let grace_deadline = Instant::now() + READER_DRAIN_GRACE;
    let mut still_open = Vec::new();
    for (i, child) in children.iter().enumerate() {
        if !wait_for_readers_until(&child.reader_state, grace_deadline) {
            still_open.push(i);
        }
    }

    if still_open.is_empty() {
        return;
    }

    // A descendant in the process group may still hold stdout/stderr open
    // (for example, on Unix after a wrapper exits while a child ignores
    // SIGTERM). Force-kill the group while the leader is still unreaped.
    for &i in &still_open {
        let _ = children[i].child.kill();
    }

    let force_deadline = Instant::now() + READER_DRAIN_FORCE_TIMEOUT;
    for &i in &still_open {
        let _ = wait_for_readers_until(&children[i].reader_state, force_deadline);
    }
}

/// Spawn a preconfigured command as a managed child with stdout and stderr
/// continuously drained into a bounded ring buffer.
pub fn spawn_command_captured(label: &str, command: &mut Command) -> Option<CapturedChild> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    match spawn_managed(command) {
        Ok(mut managed) => {
            let output = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_CAPTURED_LINES)));
            let stdout = managed.inner.stdout.take();
            let stderr = managed.inner.stderr.take();
            let count = usize::from(stdout.is_some()) + usize::from(stderr.is_some());
            let reader_state = Arc::new((Mutex::new(count), Condvar::new()));
            let mut readers = Vec::with_capacity(count);
            if let Some(pipe) = stdout {
                readers.push(spawn_capture_reader(
                    pipe,
                    Arc::clone(&output),
                    Arc::clone(&reader_state),
                ));
            }
            if let Some(pipe) = stderr {
                readers.push(spawn_capture_reader(
                    pipe,
                    Arc::clone(&output),
                    Arc::clone(&reader_state),
                ));
            }
            Some(CapturedChild {
                child: managed,
                output,
                reader_state,
                readers,
            })
        }
        Err(e) => {
            eprintln!(
                "  {} [{}] failed to start: {}",
                console::style("✘").red().bold(),
                label,
                e
            );
            None
        }
    }
}

struct ReaderFinishGuard {
    state: Arc<(Mutex<usize>, Condvar)>,
}

impl Drop for ReaderFinishGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.state;
        let mut remaining = match lock.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        *remaining = remaining.saturating_sub(1);
        if *remaining == 0 {
            cvar.notify_all();
        }
    }
}

fn active_reader_count(state: &(Mutex<usize>, Condvar)) -> usize {
    let (lock, _) = state;
    let guard = match lock.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    *guard
}

fn wait_for_readers_until(state: &(Mutex<usize>, Condvar), deadline: Instant) -> bool {
    let (lock, cvar) = state;
    let mut remaining = match lock.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    while *remaining > 0 {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        let (guard, wait_result) = match cvar.wait_timeout(remaining, left) {
            Ok(result) => result,
            Err(poisoned) => poisoned.into_inner(),
        };
        remaining = guard;
        if *remaining == 0 {
            return true;
        }
        if wait_result.timed_out() {
            return false;
        }
    }
    true
}

fn spawn_capture_reader<R: std::io::Read + Send + 'static>(
    pipe: R,
    output: Arc<Mutex<VecDeque<String>>>,
    reader_state: Arc<(Mutex<usize>, Condvar)>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let _finish_guard = ReaderFinishGuard {
            state: reader_state,
        };
        drain_pipe_into_buffer(pipe, &output);
    })
}

/// Drain `pipe` in fixed-size chunks into the bounded ring buffer `output`.
///
/// Only the retained prefix of each line is buffered (`MAX_CAPTURED_LINE_BYTES`
/// plus one byte for a trailing `\r`); any excess bytes on an oversized or
/// unterminated line are discarded while streaming until the next newline/EOF.
fn drain_pipe_into_buffer<R: std::io::Read>(mut pipe: R, output: &Mutex<VecDeque<String>>) {
    let max_retained = MAX_CAPTURED_LINE_BYTES + 1;
    let mut chunk = [0u8; CAPTURE_READ_CHUNK_BYTES];
    let mut line_buf = Vec::with_capacity(max_retained);
    let mut overflowed = false;

    loop {
        match pipe.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let mut rest = &chunk[..n];
                while let Some(nl_pos) = rest.iter().position(|&b| b == b'\n') {
                    append_bounded(
                        &mut line_buf,
                        &mut overflowed,
                        &rest[..nl_pos],
                        max_retained,
                    );
                    push_captured_line(output, &line_buf, overflowed);
                    line_buf.clear();
                    overflowed = false;
                    rest = &rest[nl_pos + 1..];
                }
                append_bounded(&mut line_buf, &mut overflowed, rest, max_retained);
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }

    if !line_buf.is_empty() || overflowed {
        push_captured_line(output, &line_buf, overflowed);
    }
}

fn append_bounded(
    line_buf: &mut Vec<u8>,
    overflowed: &mut bool,
    slice: &[u8],
    max_retained: usize,
) {
    let space = max_retained.saturating_sub(line_buf.len());
    let take = slice.len().min(space);
    line_buf.extend_from_slice(&slice[..take]);
    if slice.len() > take {
        *overflowed = true;
    }
}

fn push_captured_line(output: &Mutex<VecDeque<String>>, line_buf: &[u8], overflowed: bool) {
    let formatted = format_captured_line(line_buf, overflowed);
    let mut guard = match output.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if guard.len() == MAX_CAPTURED_LINES {
        guard.pop_front();
    }
    guard.push_back(formatted);
}

fn format_captured_line(line_buf: &[u8], overflowed: bool) -> String {
    if !overflowed {
        let trimmed = line_buf.strip_suffix(b"\r").unwrap_or(line_buf);
        if trimmed.len() <= MAX_CAPTURED_LINE_BYTES {
            return String::from_utf8_lossy(trimmed).into_owned();
        }
        return format_truncated_bytes(&trimmed[..MAX_CAPTURED_LINE_BYTES]);
    }
    let capped = &line_buf[..line_buf.len().min(MAX_CAPTURED_LINE_BYTES)];
    format_truncated_bytes(capped)
}

fn format_truncated_bytes(bytes: &[u8]) -> String {
    let valid = trim_incomplete_utf8_tail(bytes);
    let text = String::from_utf8_lossy(valid);
    let mut truncated = String::with_capacity(text.len() + 3);
    truncated.push_str(&text);
    truncated.push_str("...");
    truncated
}

fn trim_incomplete_utf8_tail(bytes: &[u8]) -> &[u8] {
    let len = bytes.len();
    let mut start = len;
    while start > 0 && len - start < 4 && (bytes[start - 1] & 0xC0) == 0x80 {
        start -= 1;
    }
    if start > 0 {
        let lead = bytes[start - 1];
        let expected = match lead {
            0x00..=0x7F => 1,
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF7 => 4,
            _ => 0,
        };
        if expected > 1 && len - (start - 1) < expected {
            return &bytes[..start - 1];
        }
    }
    bytes
}

// ---------------------------------------------------------------------------
// Port pre-check: shared reserved-port validation
// ---------------------------------------------------------------------------

/// Return an error when one or more required ports are already occupied.
pub fn ensure_reserved_ports_available(
    target: &str,
    ports: &[ReservedPort<'_>],
) -> Result<(), String> {
    let occupied: Vec<String> = ports
        .iter()
        .filter(|entry| !is_local_port_available(entry.port))
        .map(|entry| format!("{}={}", entry.label, entry.port))
        .collect();

    if occupied.is_empty() {
        return Ok(());
    }

    let noun = if occupied.len() == 1 {
        "port is"
    } else {
        "ports are"
    };
    Err(format!(
        "Cannot start {target}: required {noun} already in use ({})",
        occupied.join(", ")
    ))
}

fn is_local_port_available(port: u16) -> bool {
    std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))
        .map(drop)
        .is_ok()
}

// ---------------------------------------------------------------------------
// Graceful shutdown
// ---------------------------------------------------------------------------
pub fn terminate_gracefully(managed: &mut ManagedChild) {
    terminate_group_gracefully(&mut [managed]);
}

/// Run a Ctrl+C–aware poll loop for a group of named child processes.
///
/// * On Ctrl+C all children receive a graceful stop signal in parallel.
/// * If any child exits on its own the others are also stopped.
/// * Returns [`ExitCode::SUCCESS`] for user-initiated stops, or
///   [`ExitCode::FAILURE`] if a child crashed.
pub fn wait_for_group(children: &mut [(&str, ManagedChild)]) -> ExitCode {
    let ctrlc = Arc::new(AtomicBool::new(false));
    let flag = ctrlc.clone();
    if let Err(e) = ctrlc::set_handler(move || {
        flag.store(true, Ordering::SeqCst);
    }) {
        eprintln!("warning: failed to set Ctrl+C handler: {e}");
    }

    loop {
        if ctrlc.load(Ordering::SeqCst) {
            SHUTTING_DOWN.store(true, Ordering::SeqCst);
            shutdown_group(children);
            eprintln!("\n  {} Stopped gracefully", console::style("👋").green(),);
            return ExitCode::SUCCESS;
        }

        let any_done = children
            .iter_mut()
            .any(|(_, c)| matches!(c.try_wait(), Ok(Some(_))));

        if any_done {
            SHUTTING_DOWN.store(true, Ordering::SeqCst);

            // Terminate every child that hasn't exited yet.
            for (_, child) in children.iter_mut() {
                if matches!(child.try_wait(), Ok(None)) {
                    terminate_gracefully(child);
                }
            }

            // Collect exit codes.
            let statuses: Vec<(&str, i32)> = children
                .iter_mut()
                .map(|(label, child)| {
                    let code = child.wait().map(|s| s.code().unwrap_or(1)).unwrap_or(1);
                    (*label, code)
                })
                .collect();

            if ctrlc.load(Ordering::SeqCst) {
                eprintln!("\n  {} Stopped gracefully", console::style("👋").green(),);
                return ExitCode::SUCCESS;
            }

            let summary: Vec<String> = statuses
                .iter()
                .map(|(label, code)| format!("{label}={code}"))
                .collect();
            eprintln!(
                "\n  {} dev processes exited ({})",
                console::style("✘").red().bold(),
                summary.join(", "),
            );
            return ExitCode::FAILURE;
        }

        thread::sleep(Duration::from_millis(100));
    }
}

/// Signal every unreaped child gracefully in parallel and poll `peek_exited`
/// up to [`GRACEFUL_TIMEOUT`], returning which leaders had exited by the
/// deadline without reaping them.
fn signal_and_await_leaders(children: &mut [&mut ManagedChild]) -> Vec<bool> {
    let mut exited: Vec<bool> = children.iter().map(|child| child.is_reaped()).collect();

    for (child, &already_reaped) in children.iter().zip(&exited) {
        if !already_reaped {
            child.signal_graceful_stop();
        }
    }

    let deadline = Instant::now() + GRACEFUL_TIMEOUT;
    while Instant::now() < deadline && exited.iter().any(|&done| !done) {
        for (i, child) in children.iter_mut().enumerate() {
            if !exited[i] {
                exited[i] = matches!(child.peek_exited(), Ok(true));
            }
        }
        if exited.iter().any(|&done| !done) {
            thread::sleep(Duration::from_millis(50));
        }
    }
    exited
}

/// Signal all children gracefully in parallel, then force-kill any still-owned
/// process group before reaping. Already-reaped children are skipped so their
/// numeric PIDs are never signaled again.
pub fn terminate_group_gracefully(children: &mut [&mut ManagedChild]) {
    let _ = signal_and_await_leaders(children);

    for child in children.iter_mut() {
        if !child.is_reaped() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Signal all labelled children gracefully, then force-kill any that don't exit in time.
fn shutdown_group(children: &mut [(&str, ManagedChild)]) {
    let mut refs: Vec<&mut ManagedChild> = children.iter_mut().map(|(_, child)| child).collect();
    terminate_group_gracefully(&mut refs);
}

// ---------------------------------------------------------------------------
// Platform-specific implementations
// ---------------------------------------------------------------------------

#[cfg(unix)]
mod sys {
    use std::process::{Child, Command};

    /// Make the child a process-group leader so we can signal the entire tree.
    #[allow(unsafe_code)]
    pub fn configure_process_group(command: &mut Command) {
        use std::os::unix::process::CommandExt;

        // SAFETY: `setpgid(0, 0)` is async-signal-safe and makes the child its
        // own process-group leader. Called between fork and exec.
        unsafe {
            command.pre_exec(|| {
                libc::setpgid(0, 0);
                Ok(())
            });
        }
    }

    /// Check whether `child` has exited without reaping it, keeping its PID
    /// and process-group ID pinned in the kernel until cleanup finishes.
    #[allow(unsafe_code)]
    pub fn peek_exited(child: &Child) -> std::io::Result<bool> {
        let id = libc::id_t::from(child.id());
        loop {
            // SAFETY: `siginfo_t` is a plain C struct; zero-initialization is
            // required by POSIX `waitid` with `WNOHANG` so `si_signo == 0`
            // reliably indicates no child state change.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let rc = unsafe {
                libc::waitid(
                    libc::P_PID,
                    id,
                    &mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            if rc == 0 {
                return Ok(info.si_signo == libc::SIGCHLD);
            }
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
    }

    /// Send SIGTERM to the child's process group, falling back to the child PID
    /// directly if the group signal fails.
    #[allow(unsafe_code)]
    pub fn send_graceful_stop(child: &Child) {
        #[allow(clippy::cast_possible_wrap)]
        let pid = child.id() as i32;
        if pid <= 0 {
            return;
        }
        // SAFETY: `libc::kill` with a valid pid is safe; we only inspect the
        // return value.
        unsafe {
            if libc::kill(-pid, libc::SIGTERM) != 0 {
                libc::kill(pid, libc::SIGTERM);
            }
        }
    }

    /// Send SIGKILL to the child's process group so descendants that ignored
    /// SIGTERM or outlived a wrapper are also terminated.
    #[allow(unsafe_code)]
    pub fn send_force_kill(child: &Child) {
        #[allow(clippy::cast_possible_wrap)]
        let pid = child.id() as i32;
        if pid <= 0 {
            return;
        }
        // SAFETY: `libc::kill` with `-pid` targets the child's process group
        // created via `setpgid(0, 0)` in `configure_process_group`.
        unsafe {
            let _ = libc::kill(-pid, libc::SIGKILL);
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod sys {
    use std::ffi::c_void;
    use std::process::{Child, Command};

    /// `CREATE_NEW_PROCESS_GROUP` makes the child the root of a new process
    /// group that can receive console control events.
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    /// `CTRL_BREAK_EVENT` can be targeted at a specific process group (unlike
    /// `CTRL_C_EVENT` which always targets the current console's group).
    const CTRL_BREAK_EVENT: u32 = 1;

    // -- Job Object constants ------------------------------------------------

    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;
    const JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION: u32 = 1;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: u32 = 9;
    const PROCESS_SET_QUOTA: u32 = 0x0100;
    const PROCESS_TERMINATE: u32 = 0x0001;

    type Handle = *mut c_void;

    extern "system" {
        fn GenerateConsoleCtrlEvent(dw_ctrl_event: u32, dw_process_group_id: u32) -> i32;
        fn CreateJobObjectW(security_attributes: Handle, name: *const u16) -> Handle;
        fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
        fn QueryInformationJobObject(
            job: Handle,
            class: u32,
            info: *mut c_void,
            len: u32,
            returned_len: *mut u32,
        ) -> i32;
        fn SetInformationJobObject(job: Handle, class: u32, info: *const c_void, len: u32) -> i32;
        fn TerminateJobObject(job: Handle, exit_code: u32) -> i32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        fn CloseHandle(handle: Handle) -> i32;
    }

    // -- repr(C) structs matching the Windows Job Object API ------------------

    /// `JOBOBJECT_BASIC_LIMIT_INFORMATION`. The compiler-inserted padding
    /// matches the C layout on both x86 and x86_64.
    #[repr(C)]
    #[allow(dead_code)]
    struct BasicLimitInfo {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    /// `IO_COUNTERS`.
    #[repr(C)]
    #[allow(dead_code)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    /// `JOBOBJECT_BASIC_ACCOUNTING_INFORMATION`.
    #[repr(C)]
    #[allow(dead_code)]
    struct BasicAccountingInfo {
        total_user_time: i64,
        total_kernel_time: i64,
        this_period_total_user_time: i64,
        this_period_total_kernel_time: i64,
        total_page_fault_count: u32,
        total_processes: u32,
        active_processes: u32,
        total_terminated_processes: u32,
    }

    /// `JOBOBJECT_EXTENDED_LIMIT_INFORMATION`.
    #[repr(C)]
    #[allow(dead_code)]
    struct ExtendedLimitInfo {
        basic: BasicLimitInfo,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    // -- JobHandle RAII wrapper -----------------------------------------------

    /// RAII wrapper for a Windows Job Object handle.
    ///
    /// When dropped, the handle is closed. Because the job is created with
    /// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, all processes still in the job are
    /// terminated  ensuring no orphaned children survive a `cmd.exe /c` wrapper.
    pub struct JobHandle(Handle);

    // SAFETY: Job Object handles are not bound to a specific thread.
    unsafe impl Send for JobHandle {}
    unsafe impl Sync for JobHandle {}

    impl JobHandle {
        /// Create a Job Object with `KILL_ON_JOB_CLOSE` and assign `child` to
        /// it. Returns a no-op handle if any Win32 call fails (best-effort).
        pub fn attach(child: &Child) -> Self {
            // SAFETY: `CreateJobObjectW` with null args creates an unnamed job.
            let job = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
            if job.is_null() {
                return Self(std::ptr::null_mut());
            }

            let info = ExtendedLimitInfo {
                basic: BasicLimitInfo {
                    per_process_user_time_limit: 0,
                    per_job_user_time_limit: 0,
                    limit_flags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                    minimum_working_set_size: 0,
                    maximum_working_set_size: 0,
                    active_process_limit: 0,
                    affinity: 0,
                    priority_class: 0,
                    scheduling_class: 0,
                },
                io_info: IoCounters {
                    read_operation_count: 0,
                    write_operation_count: 0,
                    other_operation_count: 0,
                    read_transfer_count: 0,
                    write_transfer_count: 0,
                    other_transfer_count: 0,
                },
                process_memory_limit: 0,
                job_memory_limit: 0,
                peak_process_memory_used: 0,
                peak_job_memory_used: 0,
            };

            // SAFETY: `info` is a valid, zero-initialised
            // `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` with only `LimitFlags` set.
            #[allow(clippy::cast_possible_truncation)]
            let info_size = std::mem::size_of::<ExtendedLimitInfo>() as u32;
            unsafe {
                SetInformationJobObject(
                    job,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                    std::ptr::addr_of!(info).cast(),
                    info_size,
                );
            }

            let access = PROCESS_SET_QUOTA | PROCESS_TERMINATE;
            // SAFETY: `child.id()` is a valid PID of a process we just spawned.
            let process = unsafe { OpenProcess(access, 0, child.id()) };
            if !process.is_null() {
                // SAFETY: both handles are valid.
                unsafe {
                    AssignProcessToJobObject(job, process);
                    CloseHandle(process);
                }
            }

            Self(job)
        }

        pub fn has_active_processes(&self) -> bool {
            self.active_process_count() > 0
        }

        pub fn terminate_all(&self) {
            if self.0.is_null() {
                return;
            }

            // SAFETY: `self.0` is a valid job handle and terminating the job is
            // the intended forced-shutdown path for the managed process tree.
            unsafe {
                TerminateJobObject(self.0, 1);
            }
        }

        fn active_process_count(&self) -> u32 {
            if self.0.is_null() {
                return 0;
            }

            let mut info = BasicAccountingInfo {
                total_user_time: 0,
                total_kernel_time: 0,
                this_period_total_user_time: 0,
                this_period_total_kernel_time: 0,
                total_page_fault_count: 0,
                total_processes: 0,
                active_processes: 0,
                total_terminated_processes: 0,
            };
            let mut returned_len = 0u32;

            // SAFETY: `info` points to a valid writable buffer of the requested
            // type and `self.0` is a valid job handle.
            #[allow(clippy::cast_possible_truncation)]
            let info_size = std::mem::size_of::<BasicAccountingInfo>() as u32;
            let ok = unsafe {
                QueryInformationJobObject(
                    self.0,
                    JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION,
                    std::ptr::addr_of_mut!(info).cast(),
                    info_size,
                    std::ptr::addr_of_mut!(returned_len),
                )
            };

            if ok == 0 {
                return 0;
            }

            info.active_processes
        }
    }

    impl Drop for JobHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is a valid Job Object handle (guarded).
                // Closing triggers `KILL_ON_JOB_CLOSE` for remaining processes.
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    pub fn configure_process_group(command: &mut Command) {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }

    /// Send `CTRL_BREAK_EVENT` to the child's process group  the Windows
    /// equivalent of Unix SIGTERM for console applications.
    pub fn send_graceful_stop(child: &Child) {
        // SAFETY: `GenerateConsoleCtrlEvent` is safe to call with a valid
        // process group id. The child was created with
        // `CREATE_NEW_PROCESS_GROUP`, so its PID doubles as its group id.
        unsafe {
            GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, child.id());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, TcpListener};

    #[test]
    fn test_ensure_reserved_ports_available_reports_port_conflict() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();

        let error =
            ensure_reserved_ports_available("demo-app", &[ReservedPort::new("server", port)])
                .unwrap_err();

        assert!(error.contains("demo-app"));
        assert!(error.contains(&format!("server={port}")));
        drop(listener);
    }

    #[cfg(windows)]
    #[test]
    fn test_try_wait_ignores_wrapper_exit_while_job_processes_are_alive() {
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        let script_path = dir.path().join("detach.cmd");
        std::fs::write(
            &script_path,
            "@echo off\r\nstart \"\" /b powershell -NoProfile -WindowStyle Hidden -Command \"Start-Sleep -Seconds 2\"\r\nexit /b 0\r\n",
        )
        .unwrap();

        let mut command = Command::new("cmd");
        command
            .arg("/c")
            .arg(&script_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let mut managed = spawn_managed(&mut command).unwrap();

        thread::sleep(Duration::from_millis(200));
        assert!(managed.try_wait().unwrap().is_none());

        let status = managed.wait().unwrap();
        assert_eq!(status.code(), Some(0));
    }

    #[test]
    fn test_drain_pipe_bounds_oversized_and_unterminated_lines() {
        let output = Mutex::new(VecDeque::with_capacity(MAX_CAPTURED_LINES));

        let mut stream = Vec::new();
        // 1. Exact MAX_CAPTURED_LINE_BYTES ASCII line with CRLF must not truncate.
        stream.extend(std::iter::repeat_n(b'a', MAX_CAPTURED_LINE_BYTES));
        stream.extend_from_slice(b"\r\n");
        // 2. Oversized multi-byte UTF-8 line (64 KB) must truncate cleanly on a char boundary.
        let utf8_line = "雪".repeat(22_000);
        stream.extend_from_slice(utf8_line.as_bytes());
        stream.push(b'\n');
        // 3. Unterminated trailing line at EOF.
        stream.extend_from_slice(b"trailing-no-newline");

        drain_pipe_into_buffer(std::io::Cursor::new(stream), &output);

        let guard = match output.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let lines: Vec<String> = guard.iter().cloned().collect();
        drop(guard);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].len(), MAX_CAPTURED_LINE_BYTES);
        assert!(!lines[0].ends_with("..."));
        assert!(lines[1].ends_with("..."));
        assert!(lines[1].len() <= MAX_CAPTURED_LINE_BYTES + 3);
        assert!(
            !lines[1].contains('\u{FFFD}'),
            "truncation must not split a UTF-8 code point"
        );
        assert_eq!(lines[2], "trailing-no-newline");
    }

    #[test]
    fn test_wait_for_readers_times_out_when_reader_stays_active() {
        let state = (Mutex::new(1usize), Condvar::new());
        let start = Instant::now();
        assert!(!wait_for_readers_until(
            &state,
            start + Duration::from_millis(50)
        ));
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[cfg(unix)]
    #[test]
    fn test_drain_and_snapshot_output_bounds_surviving_descendant_holding_pipe(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "trap '' TERM; (trap '' TERM; sleep 30) & echo wrapper-exiting",
        ]);
        let mut captured = spawn_command_captured("unix-orphan-pipe", &mut command)
            .ok_or("failed to spawn sh fixture")?;

        let exit_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < exit_deadline {
            if captured.peek_exited()? {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }

        // Leader must remain unreaped while peek_exited() observes its exit.
        assert!(captured.reaped_status().is_none());

        let start = Instant::now();
        terminate_captured_group(&mut [&mut captured]);
        let lines = captured.snapshot_output();
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "terminate_captured_group must not hang when a descendant ignores SIGTERM"
        );
        assert!(
            captured.reaped_status().is_some(),
            "terminate_captured_group must reap the leader after group cleanup"
        );
        assert!(
            lines.iter().any(|line| line.contains("wrapper-exiting")),
            "expected wrapper output, got: {lines:?}"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn test_terminate_captured_group_kills_redirected_sigterm_ignoring_descendant(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use std::net::TcpStream;
        use tempfile::TempDir;

        let dir = TempDir::new()?;
        let port_file = dir.path().join("port.txt");
        let port_tmp = dir.path().join("port.tmp");
        let node_script = "process.on('SIGTERM', () => {}); \
            const fs = require('node:fs'); \
            const net = require('node:net'); \
            const s = net.createServer().listen(0, '127.0.0.1', () => { \
                fs.writeFileSync(process.argv[1], String(s.address().port)); \
                fs.renameSync(process.argv[1], process.argv[2]); \
            }); \
            setInterval(() => {}, 30000);";

        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("trap '' TERM; (trap '' TERM; exec node -e \"$1\" \"$2\" \"$3\") </dev/null >/dev/null 2>&1 & echo ready; exit 0")
            .arg("sh")
            .arg(node_script)
            .arg(&port_tmp)
            .arg(&port_file);
        let mut captured = spawn_command_captured("unix-redirected-orphan", &mut command)
            .ok_or("failed to spawn sh fixture")?;

        let ready_deadline = Instant::now() + Duration::from_secs(10);
        let mut port = None;
        while Instant::now() < ready_deadline {
            if captured.peek_exited()? && active_reader_count(&captured.reader_state) == 0 {
                if let Ok(text) = std::fs::read_to_string(&port_file) {
                    if let Ok(parsed) = text.trim().parse::<u16>() {
                        if TcpStream::connect((Ipv4Addr::LOCALHOST, parsed)).is_ok() {
                            port = Some(parsed);
                            break;
                        }
                    }
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
        let Some(port) = port else {
            terminate_captured_group(&mut [&mut captured]);
            return Err("redirected descendant never started listening on its port".into());
        };
        assert_eq!(
            active_reader_count(&captured.reader_state),
            0,
            "pipe readers must already have reached EOF before cleanup"
        );

        terminate_captured_group(&mut [&mut captured]);

        // Even if the SIGKILLed descendant remains an unreaped zombie under a
        // container PID 1, the kernel closes all of its sockets on exit.
        let closed_deadline = Instant::now() + Duration::from_secs(2);
        let mut still_listening = true;
        while Instant::now() < closed_deadline {
            if TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err() {
                still_listening = false;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !still_listening,
            "redirected SIGTERM-ignoring descendant kept port {port} open after cleanup"
        );
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn test_peek_exited_reports_failed_wrapper_while_job_descendant_is_alive(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use tempfile::TempDir;

        let dir = TempDir::new()?;
        let script_path = dir.path().join("fail-with-child.cmd");
        std::fs::write(
            &script_path,
            "@echo off\r\nstart \"\" /b powershell -NoProfile -WindowStyle Hidden -Command \"Start-Sleep -Seconds 30\"\r\necho wrapper-crashed\r\nexit /b 42\r\n",
        )?;

        let mut command = Command::new("cmd");
        command.arg("/c").arg(&script_path);

        let mut captured = spawn_command_captured("win-failed-wrapper", &mut command)
            .ok_or("failed to spawn cmd fixture")?;

        let started = Instant::now();
        let mut detected = false;
        while started.elapsed() < Duration::from_secs(5) {
            if captured.peek_exited()? {
                detected = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            detected,
            "failed wrapper exit must be reported immediately even while a job descendant is alive"
        );
        assert!(
            captured.reaped_status().is_none(),
            "job descendant should keep the child unreaped until cleanup terminates the job"
        );

        let cleanup_start = Instant::now();
        terminate_captured_group(&mut [&mut captured]);
        assert!(
            cleanup_start.elapsed() < Duration::from_secs(5),
            "terminate_captured_group must terminate surviving job descendants promptly"
        );
        assert_eq!(
            captured.reaped_status().and_then(|status| status.code()),
            Some(42)
        );
        Ok(())
    }

    #[test]
    fn test_captured_child_retains_bounded_output_tail() -> Result<(), Box<dyn std::error::Error>> {
        let mut command = util::build_command(
            "node",
            &[
                "-e",
                "for (let i = 1; i <= 100; i++) console.error('line-' + i);",
            ],
        );
        let mut captured = spawn_command_captured("tail-test", &mut command)
            .ok_or("failed to spawn node fixture")?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if captured.peek_exited()? {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        terminate_captured_group(&mut [&mut captured]);
        let lines = captured.snapshot_output();
        assert!(captured.reaped_status().is_some());
        assert_eq!(lines.len(), MAX_CAPTURED_LINES);
        assert_eq!(
            lines.first().map(String::as_str),
            Some("line-21"),
            "oldest lines beyond MAX_CAPTURED_LINES should be evicted"
        );
        assert_eq!(lines.last().map(String::as_str), Some("line-100"));
        Ok(())
    }
}
