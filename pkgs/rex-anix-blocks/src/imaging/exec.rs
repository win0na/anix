//! Bounded child-process execution for external image converters.
//!
//! Every command runs in its own process group with a cleared environment, a
//! wall-clock deadline, optional RLIMIT_FSIZE/RLIMIT_CPU/RLIMIT_AS on Linux,
//! bounded stdout and stderr capture, and a process-group SIGKILL on timeout
//! or output overflow.

use std::ffi::OsString;
use std::fmt;
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const EXECUTABLE_BUSY_ATTEMPTS: u32 = 6;

/// Linux returns `ETXTBSY` when a script is executed while another thread or
/// process still has it open for writing. Converter tests write fake shell
/// scripts and spawn them concurrently, so retry that transient error a few
/// times; every other error returns immediately.
fn retry_executable_busy<T>(
    mut run: impl FnMut() -> std::io::Result<T>,
) -> std::io::Result<T> {
    let mut delay = Duration::from_millis(10);
    for attempt in 1..=EXECUTABLE_BUSY_ATTEMPTS {
        match run() {
            Err(error) if is_executable_busy(&error) && attempt < EXECUTABLE_BUSY_ATTEMPTS => {
                thread::sleep(delay);
                delay = delay.saturating_mul(2);
            }
            result => return result,
        }
    }
    unreachable!("the retry loop returns on the last attempt")
}

fn is_executable_busy(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::ExecutableFileBusy
        || error.raw_os_error() == Some(libc::ETXTBSY)
}

/// Spawn a prepared command, retrying only the transient `ETXTBSY` race. The
/// same `Command` (including its `pre_exec` closure and stdio setup) is reused
/// because the failed attempt did not start a child; only `spawn` is repeated.
fn spawn_with_retry(command: &mut Command) -> std::io::Result<std::process::Child> {
    retry_executable_busy(|| command.spawn())
}

pub(crate) struct CommandSpec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// Complete environment; the child starts from an empty environment.
    pub env: Vec<(OsString, OsString)>,
    pub cwd: Option<PathBuf>,
    pub stdin: Option<Vec<u8>>,
    pub timeout: Duration,
    pub stdout_cap: usize,
    pub stderr_cap: usize,
    pub fsize_limit: Option<u64>,
    pub cpu_limit_secs: Option<u64>,
    /// Hard address-space limit in bytes (`RLIMIT_AS`), set cur and max.
    /// Applied on Linux only; macOS `setrlimit(RLIMIT_AS)` returns EINVAL.
    pub memory_limit: Option<u64>,
}

#[derive(Debug)]
pub(crate) struct CommandOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

#[derive(Debug)]
pub(crate) enum ExecError {
    Spawn(String),
    Io(String),
    Timeout(Duration),
    OutputTooLarge(usize),
}

impl fmt::Display for ExecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn(message) => write!(f, "{message}"),
            Self::Io(message) => write!(f, "{message}"),
            Self::Timeout(limit) => write!(f, "timed out after {} ms", limit.as_millis()),
            Self::OutputTooLarge(cap) => write!(f, "output exceeded the {} byte limit", cap),
        }
    }
}

pub(crate) fn run_process(spec: CommandSpec) -> Result<CommandOutput, ExecError> {
    let program_label = spec.program.display().to_string();
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .env_clear()
        .stdin(if spec.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    for (key, value) in &spec.env {
        command.env(key, value);
    }
    if let Some(cwd) = &spec.cwd {
        command.current_dir(cwd);
    }
    let fsize = spec.fsize_limit;
    let cpu = spec.cpu_limit_secs;
    let memory = spec.memory_limit;
    if fsize.is_some() || cpu.is_some() || memory.is_some() {
        // SAFETY: the closure only calls async-signal-safe setrlimit(2).
        unsafe {
            command.pre_exec(move || {
                if let Some(limit) = fsize {
                    let lim = libc::rlimit {
                        rlim_cur: limit as libc::rlim_t,
                        rlim_max: limit as libc::rlim_t,
                    };
                    if libc::setrlimit(libc::RLIMIT_FSIZE, &lim) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                if let Some(limit) = cpu {
                    let lim = libc::rlimit {
                        rlim_cur: limit as libc::rlim_t,
                        rlim_max: limit as libc::rlim_t,
                    };
                    if libc::setrlimit(libc::RLIMIT_CPU, &lim) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                #[cfg(target_os = "linux")]
                if let Some(limit) = memory {
                    let lim = libc::rlimit {
                        rlim_cur: limit as libc::rlim_t,
                        rlim_max: limit as libc::rlim_t,
                    };
                    if libc::setrlimit(libc::RLIMIT_AS, &lim) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
    }

    let mut child = spawn_with_retry(&mut command)
        .map_err(|e| ExecError::Spawn(format!("cannot start {program_label}: {e}")))?;
    let pid = child.id();

    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stdin_data = spec.stdin;

    let stdin_thread = thread::spawn(move || {
        if let (Some(mut pipe), Some(data)) = (stdin, stdin_data) {
            let _ = pipe.write_all(&data);
            let _ = pipe.flush();
        }
    });

    let overflow = Arc::new(AtomicBool::new(false));
    let stdout_overflow = overflow.clone();
    let stdout_cap = spec.stdout_cap;
    let stdout_thread = thread::spawn(move || {
        let mut collected = Vec::new();
        let Some(mut pipe) = stdout else {
            return (collected, false);
        };
        let mut buf = [0u8; 16 * 1024];
        loop {
            match pipe.read(&mut buf) {
                Ok(0) => break,
                Ok(read) => {
                    let room = stdout_cap.saturating_sub(collected.len());
                    if read > room {
                        stdout_overflow.store(true, Ordering::Relaxed);
                    }
                    if room > 0 {
                        collected.extend_from_slice(&buf[..read.min(room)]);
                    }
                }
                Err(_) => break,
            }
        }
        let truncated = stdout_overflow.load(Ordering::Relaxed);
        (collected, truncated)
    });

    let stderr_cap = spec.stderr_cap;
    let stderr_thread = thread::spawn(move || {
        let mut collected = Vec::new();
        let Some(mut pipe) = stderr else {
            return collected;
        };
        let mut buf = [0u8; 8 * 1024];
        loop {
            match pipe.read(&mut buf) {
                Ok(0) => break,
                Ok(read) => {
                    let room = stderr_cap.saturating_sub(collected.len());
                    if room > 0 {
                        collected.extend_from_slice(&buf[..read.min(room)]);
                    }
                }
                Err(_) => break,
            }
        }
        collected
    });

    let started = Instant::now();
    let mut timed_out = false;
    let mut status: Option<ExitStatus> = None;
    loop {
        match child.try_wait() {
            Ok(Some(exited)) => {
                status = Some(exited);
                break;
            }
            Ok(None) => {}
            Err(e) => {
                kill_group(pid);
                let _ = child.kill();
                let _ = child.wait();
                return Err(ExecError::Io(format!(
                    "cannot wait for {program_label}: {e}"
                )));
            }
        }
        if started.elapsed() >= spec.timeout {
            timed_out = true;
            kill_group(pid);
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        if overflow.load(Ordering::Relaxed) {
            kill_group(pid);
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }

    // Clean up any descendants that outlived the direct child and could hold
    // the stdout/stderr pipes open. The child is already exited or killed.
    kill_group(pid);

    let _ = stdin_thread.join();
    let (stdout_bytes, stdout_truncated) = stdout_thread.join().unwrap_or_default();
    let stderr_bytes = stderr_thread.join().unwrap_or_default();

    if timed_out {
        return Err(ExecError::Timeout(spec.timeout));
    }
    if overflow.load(Ordering::Relaxed) || stdout_truncated {
        return Err(ExecError::OutputTooLarge(spec.stdout_cap));
    }
    let Some(status) = status else {
        return Err(ExecError::Io(format!(
            "process {program_label} ended without a status"
        )));
    };
    Ok(CommandOutput {
        status,
        stdout: stdout_bytes,
        stderr: stderr_bytes,
    })
}

fn kill_group(pid: u32) {
    if pid == 0 {
        return;
    }
    let Ok(pid) = i32::try_from(pid) else {
        return;
    };
    // SAFETY: kill(2) with a negative pid targets our child's process group.
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(script: &str, timeout: Duration) -> CommandSpec {
        CommandSpec {
            program: PathBuf::from("/bin/sh"),
            args: vec![OsString::from("-c"), OsString::from(script)],
            env: vec![
                (OsString::from("LC_ALL"), OsString::from("C")),
                (OsString::from("ONLY_THIS"), OsString::from("1")),
            ],
            cwd: None,
            stdin: None,
            timeout,
            stdout_cap: 64 * 1024,
            stderr_cap: 4096,
            fsize_limit: None,
            cpu_limit_secs: None,
            memory_limit: None,
        }
    }

    #[test]
    fn captures_stdout_stderr_and_clears_environment() {
        let spec = shell(
            "printf '%s' \"$ONLY_THIS\"; printf '%s' \"${HOME-unset}\" >&2; exit 3",
            Duration::from_secs(2),
        );
        let out = run_process(spec).unwrap();
        assert_eq!(out.stdout, b"1");
        assert_eq!(out.stderr, b"unset");
        assert_eq!(out.status.code(), Some(3));
    }

    #[test]
    fn feeds_stdin_and_enforces_stdout_cap() {
        let mut spec = shell(
            "/bin/cat; printf '0123456789abcdef'",
            Duration::from_secs(2),
        );
        spec.stdin = Some(b"hello".to_vec());
        spec.stdout_cap = 7;
        let err = run_process(spec).unwrap_err();
        assert!(matches!(err, ExecError::OutputTooLarge(7)), "{err}");
    }

    #[test]
    fn recovers_from_bounded_executable_busy_and_retries_after_spawn_error() {
        let mut attempts = 0;
        let value = retry_executable_busy(|| {
            attempts += 1;
            if attempts < 3 {
                Err(std::io::Error::from_raw_os_error(libc::ETXTBSY))
            } else {
                Ok(42)
            }
        })
        .unwrap();
        assert_eq!(value, 42);
        assert_eq!(attempts, 3);

        // Non-ETXTBSY errors fail fast without retrying.
        let mut attempts = 0;
        let error = retry_executable_busy(|| -> std::io::Result<()> {
            attempts += 1;
            Err(std::io::Error::from(std::io::ErrorKind::NotFound))
        })
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        assert_eq!(attempts, 1);

        // Persistent ETXTBSY is bounded and returns the last error.
        let mut attempts = 0;
        let error = retry_executable_busy(|| -> std::io::Result<()> {
            attempts += 1;
            Err(std::io::Error::from_raw_os_error(libc::ETXTBSY))
        })
        .unwrap_err();
        assert!(is_executable_busy(&error));
        assert_eq!(attempts, EXECUTABLE_BUSY_ATTEMPTS);

        // A Command can be respawned after a transient spawn error.
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "exit 0"]);
        let mut attempts = 0;
        let mut child = retry_executable_busy(|| {
            attempts += 1;
            if attempts == 1 {
                Err(std::io::Error::from_raw_os_error(libc::ETXTBSY))
            } else {
                command.spawn()
            }
        })
        .unwrap();
        assert_eq!(attempts, 2);
        assert!(child.wait().unwrap().success());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn enforces_address_space_limit_on_child() {
        let limit = 96u64 * 1024 * 1024;
        let mut spec = shell(
            "while IFS= read -r line; do printf '%s\\n' \"$line\"; done < /proc/self/limits",
            Duration::from_secs(2),
        );
        spec.memory_limit = Some(limit);
        let out = run_process(spec).unwrap();
        assert_eq!(out.status.code(), Some(0));
        let text = String::from_utf8_lossy(&out.stdout);
        let line = text
            .lines()
            .find(|line| line.starts_with("Max address space"))
            .unwrap_or_else(|| panic!("missing Max address space line: {text}"));
        assert!(
            line.contains(&limit.to_string()),
            "expected RLIMIT_AS {limit} in: {line}"
        );
    }

    #[test]
    fn timeout_kills_process_group_and_descendants() {
        let dir = std::env::temp_dir().join(format!(
            "rex-anix-exec-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("child.pid");
        let script = format!(
            "while :; do :; done & echo $! > {}; wait",
            pid_file.to_string_lossy()
        );
        let started = Instant::now();
        let err = run_process(shell(&script, Duration::from_millis(300))).unwrap_err();
        let elapsed = started.elapsed();
        assert!(matches!(err, ExecError::Timeout(_)), "{err}");
        assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap_or_default()
            .trim()
            .parse()
            .unwrap_or(0);
        assert!(pid > 0, "child pid was not recorded");
        // The descendant should be gone; give the kernel a moment to reap it.
        let mut alive = true;
        for _ in 0..20 {
            // SAFETY: signal 0 only probes for existence.
            let rc = unsafe { libc::kill(pid, 0) };
            if rc != 0 {
                alive = false;
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!alive, "grandchild {pid} survived process-group kill");
    }
}
