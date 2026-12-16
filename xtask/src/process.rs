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

use std::path::Path;
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::util;

/// Maximum time to wait for a child to exit after a graceful stop signal before
/// escalating to a forced kill.
const GRACEFUL_TIMEOUT: Duration = Duration::from_secs(3);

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
    #[cfg(unix)]
    leader_reaped: bool,
    #[cfg(unix)]
    group_finished: bool,
    #[cfg(unix)]
    sigkill_sent_at: Option<Instant>,
    #[cfg(windows)]
    _job: sys::JobHandle,
    pending_exit: Option<std::process::ExitStatus>,
}

impl ManagedChild {
    #[cfg(unix)]
    fn refresh_group_finished(&mut self) -> bool {
        if !self.group_finished {
            let timed_out_after_sigkill = self
                .sigkill_sent_at
                .is_some_and(|sent| sent.elapsed() >= Duration::from_secs(2));
            if timed_out_after_sigkill || !sys::is_process_group_alive(&self.inner) {
                self.group_finished = true;
            }
        }
        self.group_finished
    }

    #[cfg(unix)]
    fn should_skip_signal(&mut self) -> bool {
        self.group_finished
            || self.sigkill_sent_at.is_some()
            || (self.leader_reaped && self.refresh_group_finished())
    }

    /// Check if the child (and its managed process group / job) has exited without blocking.
    pub fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        #[cfg(windows)]
        if self.pending_exit.is_some() {
            if self._job.has_active_processes() {
                return Ok(None);
            }
            return Ok(self.pending_exit.take());
        }

        #[cfg(unix)]
        if self.pending_exit.is_some() {
            if !self.refresh_group_finished() {
                return Ok(None);
            }
            return Ok(self.pending_exit.take());
        }

        let status = self.inner.try_wait()?;

        #[cfg(unix)]
        if let Some(status) = status {
            self.leader_reaped = true;
            if !self.refresh_group_finished() {
                self.pending_exit = Some(status);
                return Ok(None);
            }
            return Ok(Some(status));
        }

        #[cfg(windows)]
        if let Some(status) = status {
            if self._job.has_active_processes() {
                self.pending_exit = Some(status);
                return Ok(None);
            }
            return Ok(Some(status));
        }

        Ok(status)
    }

    /// Block until the child (and its managed process group / job) exits and return its status.
    pub fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        #[cfg(windows)]
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            thread::sleep(Duration::from_millis(50));
        }

        #[cfg(unix)]
        {
            let status = match self.pending_exit.take() {
                Some(status) => status,
                None => {
                    let status = self.inner.wait()?;
                    self.leader_reaped = true;
                    status
                }
            };
            while !self.refresh_group_finished() {
                thread::sleep(Duration::from_millis(50));
            }
            Ok(status)
        }
    }

    /// Force-kill the child process (and its process tree / group).
    pub fn kill(&mut self) -> std::io::Result<()> {
        #[cfg(windows)]
        {
            self._job.terminate_all();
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
            if self.should_skip_signal() {
                return Ok(());
            }
            sys::kill_process_group(&self.inner, self.leader_reaped);
            self.sigkill_sent_at = Some(Instant::now());
            if self.leader_reaped {
                let _ = self.refresh_group_finished();
                return Ok(());
            }
            match self.inner.kill() {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => {
                    self.leader_reaped = true;
                    let _ = self.refresh_group_finished();
                    Ok(())
                }
                Err(error) => Err(error),
            }
        }
    }

    /// Send a graceful stop signal (`SIGTERM` on Unix, `CTRL_BREAK_EVENT` on Windows).
    fn send_graceful_stop(&mut self) {
        #[cfg(unix)]
        {
            if self.should_skip_signal() {
                return;
            }
            sys::send_graceful_stop(&self.inner, self.leader_reaped);
        }
        #[cfg(windows)]
        sys::send_graceful_stop(&self.inner);
    }

    /// Send `SIGINT` to the child's process group on Unix (simulating Ctrl+C).
    #[cfg(unix)]
    pub(crate) fn send_sigint(&mut self) {
        if self.should_skip_signal() {
            return;
        }
        sys::send_sigint(&self.inner, self.leader_reaped);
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
        #[cfg(unix)]
        leader_reaped: false,
        #[cfg(unix)]
        group_finished: false,
        #[cfg(unix)]
        sigkill_sent_at: None,
        #[cfg(windows)]
        _job,
        pending_exit: None,
    })
}

/// Spawn a command in its own process group (and Windows Job Object) with
/// null `stdin` and piped `stdout` / `stderr`.
pub(crate) fn spawn_managed_piped(
    command: &mut Command,
) -> Result<
    (
        ManagedChild,
        std::process::ChildStdout,
        std::process::ChildStderr,
    ),
    String,
> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut managed = spawn_managed(command).map_err(|error| error.to_string())?;
    let stdout = managed
        .inner
        .stdout
        .take()
        .ok_or("missing piped stdout on managed child")?;
    let stderr = managed
        .inner
        .stderr
        .take()
        .ok_or("missing piped stderr on managed child")?;
    Ok((managed, stdout, stderr))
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

/// Spawn a labelled child process with suppressed I/O.
///
/// All output goes to null — useful for servers whose shutdown noise
/// (e.g. pnpm printing `STATUS_CONTROL_C_EXIT`) should not appear.
pub fn spawn_child_quiet(
    label: &str,
    cmd: &str,
    args: &[&str],
    cwd: &Path,
) -> Option<ManagedChild> {
    let mut command = util::build_command(cmd, args);
    command
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    match spawn_managed(&mut command) {
        Ok(managed) => Some(managed),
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
    managed.send_graceful_stop();

    let deadline = Instant::now() + GRACEFUL_TIMEOUT;
    while Instant::now() < deadline {
        if matches!(managed.try_wait(), Ok(Some(_))) {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }

    let _ = managed.kill();
    let _ = managed.wait();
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

/// Signal all children gracefully, then force-kill any that don't exit in time.
fn shutdown_group(children: &mut [(&str, ManagedChild)]) {
    for (_, child) in children.iter_mut() {
        child.send_graceful_stop();
    }

    let deadline = Instant::now() + GRACEFUL_TIMEOUT;
    let mut done = vec![false; children.len()];

    while Instant::now() < deadline && done.iter().any(|d| !d) {
        for (i, (_, child)) in children.iter_mut().enumerate() {
            if !done[i] {
                done[i] = matches!(child.try_wait(), Ok(Some(_)));
            }
        }
        if done.iter().any(|d| !d) {
            thread::sleep(Duration::from_millis(50));
        }
    }

    for (i, (_, child)) in children.iter_mut().enumerate() {
        if !done[i] {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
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

    /// Check whether any non-zombie process remains in the child's process group.
    pub fn is_process_group_alive(child: &Child) -> bool {
        let Ok(pid) = libc::pid_t::try_from(child.id()) else {
            return false;
        };
        if pid <= 1 || !kill_zero_process_group(pid) {
            return false;
        }
        #[cfg(target_os = "linux")]
        {
            has_live_non_zombie_member(pid)
        }
        #[cfg(not(target_os = "linux"))]
        {
            true
        }
    }

    #[allow(unsafe_code)]
    fn kill_zero_process_group(pid: libc::pid_t) -> bool {
        // SAFETY: `libc::kill(-pid, 0)` performs an existence check on process
        // group `pid` without delivering a signal.
        let rc = unsafe { libc::kill(-pid, 0) };
        if rc == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }

    #[cfg(any(target_os = "linux", test))]
    pub(super) fn parse_proc_stat_state_and_pgrp(stat: &str) -> Option<(&str, libc::pid_t)> {
        let close = stat.rfind(')')?;
        let mut fields = stat.get(close + 1..)?.split_whitespace();
        let state = fields.next()?;
        let _ppid = fields.next()?;
        let pgrp = fields.next()?.parse::<libc::pid_t>().ok()?;
        Some((state, pgrp))
    }

    #[cfg(target_os = "linux")]
    enum ProcGroupScan {
        HasLive,
        OnlyZombies(Vec<u32>),
        Empty,
        Unreadable,
    }

    #[cfg(target_os = "linux")]
    fn inspect_proc_entry(
        entry: &std::fs::DirEntry,
        target_pgrp: libc::pid_t,
    ) -> Option<(u32, bool)> {
        let entry_pid = entry.file_name().to_str()?.parse::<u32>().ok()?;
        let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
        let (state, pgrp) = parse_proc_stat_state_and_pgrp(&stat)?;
        if pgrp != target_pgrp {
            return None;
        }
        let is_live = !matches!(state, "Z" | "X" | "x");
        Some((entry_pid, is_live))
    }

    #[cfg(target_os = "linux")]
    fn scan_proc_group(target_pgrp: libc::pid_t) -> ProcGroupScan {
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return ProcGroupScan::Unreadable;
        };
        let mut zombies = Vec::new();
        for entry in entries.flatten() {
            if let Some((entry_pid, is_live)) = inspect_proc_entry(&entry, target_pgrp) {
                if is_live {
                    return ProcGroupScan::HasLive;
                }
                zombies.push(entry_pid);
            }
        }
        if zombies.is_empty() {
            ProcGroupScan::Empty
        } else {
            zombies.sort_unstable();
            ProcGroupScan::OnlyZombies(zombies)
        }
    }

    #[cfg(target_os = "linux")]
    fn has_live_non_zombie_member(pid: libc::pid_t) -> bool {
        match scan_proc_group(pid) {
            ProcGroupScan::HasLive => true,
            ProcGroupScan::OnlyZombies(first_zombies) => match scan_proc_group(pid) {
                ProcGroupScan::HasLive => true,
                ProcGroupScan::OnlyZombies(second_zombies) => !second_zombies
                    .iter()
                    .all(|z| first_zombies.binary_search(z).is_ok()),
                ProcGroupScan::Empty | ProcGroupScan::Unreadable => kill_zero_process_group(pid),
            },
            ProcGroupScan::Empty | ProcGroupScan::Unreadable => kill_zero_process_group(pid),
        }
    }

    /// Send SIGTERM to the child's process group, falling back to the child PID
    /// directly only when the leader has not yet been reaped.
    pub fn send_graceful_stop(child: &Child, leader_reaped: bool) {
        send_signal(child, libc::SIGTERM, leader_reaped);
    }

    /// Send SIGINT to the child's process group, falling back to the child PID
    /// only when the leader has not yet been reaped.
    pub fn send_sigint(child: &Child, leader_reaped: bool) {
        send_signal(child, libc::SIGINT, leader_reaped);
    }

    /// Force-kill the child's entire process group with SIGKILL.
    pub fn kill_process_group(child: &Child, leader_reaped: bool) {
        send_signal(child, libc::SIGKILL, leader_reaped);
    }

    #[allow(unsafe_code)]
    fn send_signal(child: &Child, signal: libc::c_int, leader_reaped: bool) {
        let Ok(pid) = libc::pid_t::try_from(child.id()) else {
            return;
        };
        if pid <= 1 {
            return;
        }
        // SAFETY: `libc::kill` with a positive pid > 1 and standard signal
        // number is safe; we only inspect the return value. Once the group
        // leader has been reaped, never target single-PID `pid` directly.
        unsafe {
            if libc::kill(-pid, signal) != 0 && !leader_reaped {
                libc::kill(pid, signal);
            }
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
        assert!(
            error.contains(&format!("server={port}")),
            "unexpected error: {error}"
        );
        drop(listener);
    }

    #[cfg(unix)]
    fn assert_pipe_reaches_eof<R: std::io::Read + Send + 'static>(mut pipe: R) {
        let (eof_tx, eof_rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let mut buf = Vec::new();
            let result = pipe.read_to_end(&mut buf);
            let _ = eof_tx.send(result.map(|_| buf.len()));
        });
        let read_len = eof_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("inherited pipe did not reach EOF after group kill")
            .unwrap();
        assert_eq!(read_len, 0);
    }

    #[cfg(unix)]
    #[test]
    fn test_unix_managed_child_kills_descendant_group_and_noops_after_reap() {
        use std::io::{BufRead, BufReader};

        let mut command = Command::new("/bin/sh");
        command.args(["-c", "sleep 30 & echo ready; wait"]);
        let (mut managed, stdout, stderr) = spawn_managed_piped(&mut command).unwrap();

        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "ready");

        managed.kill().unwrap();
        let _ = managed.wait().unwrap();
        assert!(managed.leader_reaped);
        assert!(managed.group_finished);

        // Inherited stderr reaching EOF proves the descendant terminated (independent of zombie reaping).
        assert_pipe_reaches_eof(stderr);

        // Post-completion signal helpers must short-circuit without signalling a recycled PID.
        managed.kill().unwrap();
        managed.send_sigint();
        terminate_gracefully(&mut managed);
        assert!(managed.try_wait().unwrap().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn test_unix_try_wait_tracks_surviving_group_after_wrapper_exits() {
        use std::io::{BufRead, BufReader};

        let mut command = Command::new("/bin/sh");
        command.args(["-c", "sleep 30 & echo ready; exit 0"]);
        let (mut managed, stdout, stderr) = spawn_managed_piped(&mut command).unwrap();

        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "ready");
        drop(reader);

        let deadline = Instant::now() + Duration::from_secs(2);
        while !managed.leader_reaped && Instant::now() < deadline {
            assert!(
                managed.try_wait().unwrap().is_none(),
                "try_wait must remain pending while descendant in process group is alive"
            );
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            managed.leader_reaped,
            "wrapper process should have exited and been reaped"
        );
        assert!(!managed.group_finished);
        assert!(managed.try_wait().unwrap().is_none());

        // Killing after the wrapper exited must still terminate the surviving process group.
        managed.kill().unwrap();
        let status = managed.wait().unwrap();
        assert!(status.success());
        assert!(managed.group_finished);
        assert_pipe_reaches_eof(stderr);
        assert!(managed.try_wait().unwrap().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn test_unix_wait_completes_naturally_after_wrapper_exits_first() {
        use std::io::{BufRead, BufReader};

        let mut command = Command::new("/bin/sh");
        command.args(["-c", "sleep 0.25 & echo ready; exit 0"]);
        let (mut managed, stdout, stderr) = spawn_managed_piped(&mut command).unwrap();

        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "ready");
        drop(reader);

        assert!(managed.try_wait().unwrap().is_none());

        // `wait()` without `kill()` must wait for the descendant to exit naturally and then finish cleanly.
        let status = managed.wait().unwrap();
        assert!(status.success());
        assert!(managed.leader_reaped);
        assert!(managed.group_finished);
        assert_pipe_reaches_eof(stderr);
    }

    #[cfg(unix)]
    #[test]
    fn test_parse_proc_stat_handles_comm_with_spaces_and_parentheses() {
        assert_eq!(
            sys::parse_proc_stat_state_and_pgrp("4242 (weird (comm) Z) S 1 9001 9001 0 -1"),
            Some(("S", 9001))
        );
        assert_eq!(
            sys::parse_proc_stat_state_and_pgrp("4242 (sleep) Z 1 9001 9001 0 -1"),
            Some(("Z", 9001))
        );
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
}
