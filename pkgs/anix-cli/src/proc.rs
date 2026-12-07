use std::fs::{self, File};
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::Duration;

use anyhow::{bail, Context, Result};

/// How a child process talks to the terminal.
///
/// Anything that can prompt must `Inherit`, or `sudo` and `ssh` lose their
/// tty. Probes `Capture`. Noisy builds that never prompt write a `Log` file.
#[derive(Debug, Clone)]
pub enum Mode {
    /// Share stdin, stdout and stderr with the terminal.
    Inherit,
    /// Share stdin and stderr with the terminal, but point the child's stdout
    /// at the parent's stderr. `--json` keeps stdout for one document, so a
    /// child that narrates on stdout must not write there.
    InheritStdoutToStderr,
    /// Collect stdout and stderr in memory. Stdin is closed.
    Capture,
    /// Send stdout and stderr to a file. Stdin is closed.
    Log(PathBuf),
}

#[derive(Debug)]
pub struct Output {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn success(&self) -> bool {
        self.status.success()
    }
}

pub fn run(program: &str, args: &[&str], mode: Mode) -> Result<Output> {
    run_with(program, args, mode, &[])
}

/// Linux returns `ETXTBSY` when a script is executed while another thread or
/// process still has it open for writing. The fake adapters in the tests are
/// written and executed concurrently, so retry that transient error a few
/// times; every other error returns immediately.
fn retry_executable_busy<T>(mut run: impl FnMut() -> Result<T>) -> Result<T> {
    const ATTEMPTS: u32 = 6;
    let mut delay = Duration::from_millis(10);
    for attempt in 1..=ATTEMPTS {
        match run() {
            Err(error) if is_executable_busy(&error) && attempt < ATTEMPTS => {
                std::thread::sleep(delay);
                delay = delay.saturating_mul(2);
            }
            result => return result,
        }
    }
    unreachable!("the loop returns on the last attempt")
}

fn is_executable_busy(error: &anyhow::Error) -> bool {
    error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<io::Error>())
        .any(|error| error.kind() == io::ErrorKind::ExecutableFileBusy)
}

/// Spawn a prepared command, retrying the transient `ETXTBSY` race. The
/// `Mode::Log` arms call `retry_executable_busy` directly because they
/// recreate their stdio handles on each attempt, so the shared invariant is
/// the retry policy, not one wrapper around every spawn. Only the spawn is
/// repeated, never the child's work.
fn spawn_with_retry(program: &str, command: &mut Command) -> Result<Child> {
    retry_executable_busy(|| command.spawn().with_context(|| format!("could not run {program}")))
}

/// Point the child's stdout at the inherited stderr descriptor. `pre_exec`
/// runs between fork and exec, where `dup2` is async-signal-safe; only the
/// child's file descriptors change, so the parent's stdout stays clean.
fn send_stdout_to_stderr(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        unsafe {
            command.pre_exec(|| {
                if libc::dup2(libc::STDERR_FILENO, libc::STDOUT_FILENO) == -1 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
    }
    #[cfg(not(unix))]
    {
        let _ = command;
    }
}

fn wait_inherited(program: &str, command: &mut Command) -> Result<Output> {
    let status = spawn_with_retry(program, command)?
        .wait()
        .with_context(|| format!("could not wait for {program}"))?;
    Ok(Output {
        status,
        stdout: String::new(),
        stderr: String::new(),
    })
}

pub fn run_with(program: &str, args: &[&str], mode: Mode, env: &[(&str, &str)]) -> Result<Output> {
    let mut command = Command::new(program);
    command.args(args);
    for (key, value) in env {
        command.env(key, value);
    }

    match mode {
        Mode::Inherit => wait_inherited(program, &mut command),
        Mode::InheritStdoutToStderr => {
            send_stdout_to_stderr(&mut command);
            wait_inherited(program, &mut command)
        }
        Mode::Capture => {
            // `Command::output` nulls stdin; do the same before spawning so
            // the captured child cannot read the parent's terminal.
            command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let output = spawn_with_retry(program, &mut command)?
                .wait_with_output()
                .with_context(|| format!("could not wait for {program}"))?;
            Ok(Output {
                status: output.status,
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            })
        }
        Mode::Log(path) => {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("could not create {}", parent.display()))?;
            }
            // Recreate the log handles on each attempt: `Stdio::from` consumes
            // them, so a retry needs its own file. The failed exec wrote
            // nothing, so truncating again is safe. Only the spawn is retried.
            let mut child = retry_executable_busy(|| {
                let file = File::create(&path)
                    .with_context(|| format!("could not write {}", path.display()))?;
                let errors = file
                    .try_clone()
                    .with_context(|| format!("could not write {}", path.display()))?;
                command
                    .stdin(Stdio::null())
                    .stdout(Stdio::from(file))
                    .stderr(Stdio::from(errors))
                    .spawn()
                    .with_context(|| format!("could not run {program}"))
            })?;
            let status = child
                .wait()
                .with_context(|| format!("could not wait for {program}"))?;
            Ok(Output {
                status,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }
}

/// Run a command with `input` on stdin and collect its output.
pub fn run_capture_stdin(
    program: &str,
    args: &[&str],
    env: &[(&str, &str)],
    input: &[u8],
) -> Result<Output> {
    let mut command = Command::new(program);
    command.args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawn_with_retry(program, &mut command)?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(input)
            .with_context(|| format!("could not write to {program}"))?;
    }
    let output = child
        .wait_with_output()
        .with_context(|| format!("could not wait for {program}"))?;
    Ok(Output {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// Run a command with `input` on stdin, collect its output, and kill it after
/// `timeout`. Used for an app helper that can otherwise hang a LaunchAgent.
pub fn run_capture_stdin_timeout(
    program: &str,
    args: &[&str],
    env: &[(&str, &str)],
    input: &[u8],
    timeout: std::time::Duration,
) -> Result<Output> {
    use std::io::{Read as _, Write as _};
    use std::os::unix::process::CommandExt as _;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let mut command = Command::new(program);
    command.args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    // A process group lets the timeout stop helpers the app may have started.
    // Killing only the direct child leaves inherited stdout/stderr open and
    // the reader waits forever.
    command.process_group(0);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawn_with_retry(program, &mut command)?;
    let pid = child.id();
    // Write stdin on its own thread. A child that never reads must not block
    // the parent before the timeout and reader threads exist.
    let stdin_thread = child.stdin.take().map(|mut stdin| {
        let input = input.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        })
    });
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("could not capture {program} stdout"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow::anyhow!("could not capture {program} stderr"))?;
    // Send the buffers over channels instead of joining the readers. A helper
    // that escaped the group can keep a pipe open forever; a bounded receive
    // lets the caller return while the orphan thread is detached.
    let (out_tx, out_rx) = mpsc::channel();
    let (err_tx, err_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut stdout = stdout;
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        let _ = out_tx.send(bytes);
    });
    std::thread::spawn(move || {
        let mut stderr = stderr;
        let mut bytes = Vec::new();
        let _ = stderr.read_to_end(&mut bytes);
        let _ = err_tx.send(bytes);
    });

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .with_context(|| format!("could not wait for {program}"))?
        {
            break status;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            // Negative pid is the process group created by process_group(0).
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
            break child
                .wait()
                .with_context(|| format!("could not wait for {program}"))?;
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    // A normally exited child can still leave a helper holding the pipes.
    // Bound the receive and stop the group at most once; once the child is
    // reaped an empty pgid may be reused, so check that the group still has
    // a member before signaling it.
    let group_alive = || unsafe { libc::kill(-(pid as i32), 0) == 0 };
    let grace = Duration::from_secs(1);
    let deadline = Instant::now() + grace;
    let remaining = || {
        deadline
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(100))
    };
    let mut stdout = out_rx.recv_timeout(grace);
    let mut group_killed = false;
    if stdout.is_err() && group_alive() {
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
        group_killed = true;
        stdout = out_rx.recv_timeout(remaining());
    }
    // stderr gets the rest of the same grace period, not a fixed 100 ms; the
    // enrolment classifier needs its error text.
    let mut stderr = err_rx.recv_timeout(remaining());
    if stderr.is_err() && !group_killed && group_alive() {
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
        stderr = err_rx.recv_timeout(remaining());
    }
    // Do not join the stdin writer: an orphan holding the read end must not
    // hold the caller past the deadline.
    drop(stdin_thread);
    let stdout = stdout.unwrap_or_default();
    let stderr = stderr.unwrap_or_default();
    if timed_out {
        bail!("{program} timed out after {} seconds", timeout.as_secs());
    }
    Ok(Output {
        status,
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

/// Run a command with `input` on stdin, leaving its output on the terminal.
pub fn run_with_stdin(
    program: &str,
    args: &[&str],
    env: &[(&str, &str)],
    input: &[u8],
) -> Result<Output> {
    let mut command = Command::new(program);
    command.args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    command.stdin(Stdio::piped());
    let mut child = spawn_with_retry(program, &mut command)?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(input)
            .with_context(|| format!("could not write to {program}"))?;
    }
    let status = child
        .wait()
        .with_context(|| format!("could not wait for {program}"))?;
    Ok(Output {
        status,
        stdout: String::new(),
        stderr: String::new(),
    })
}

/// Run a probe and return its trimmed stdout when it succeeds.
pub fn probe(program: &str, args: &[&str]) -> Option<String> {
    let output = run(program, args, Mode::Capture).ok()?;
    if !output.success() {
        return None;
    }
    let text = output.stdout.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}


/// Run a child in `cwd` with extra environment.
pub fn run_in(
    program: &str,
    args: &[&str],
    mode: Mode,
    env: &[(&str, &str)],
    cwd: &std::path::Path,
) -> Result<Output> {
    let mut command = Command::new(program);
    command.args(args).current_dir(cwd);
    for (key, value) in env {
        command.env(key, value);
    }
    match mode {
        Mode::Inherit => wait_inherited(program, &mut command),
        Mode::InheritStdoutToStderr => {
            send_stdout_to_stderr(&mut command);
            wait_inherited(program, &mut command)
        }
        Mode::Capture => {
            command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let output = spawn_with_retry(program, &mut command)?
                .wait_with_output()
                .with_context(|| format!("could not wait for {program}"))?;
            Ok(Output {
                status: output.status,
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            })
        }
        Mode::Log(path) => {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("could not create {}", parent.display()))?;
            }
            // As in `run_with`: fresh handles per attempt, retry only the
            // spawn.
            let mut child = retry_executable_busy(|| {
                let file = File::create(&path)
                    .with_context(|| format!("could not write {}", path.display()))?;
                let errors = file
                    .try_clone()
                    .with_context(|| format!("could not write {}", path.display()))?;
                command
                    .stdin(Stdio::null())
                    .stdout(Stdio::from(file))
                    .stderr(Stdio::from(errors))
                    .spawn()
                    .with_context(|| format!("could not run {program}"))
            })?;
            let status = child
                .wait()
                .with_context(|| format!("could not wait for {program}"))?;
            Ok(Output {
                status,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    fn tempdir() -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!("anix-cli-proc-{}-{}", std::process::id(), n));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn capture_collects_stdout() {
        let output = run("sh", &["-c", "printf hello"], Mode::Capture).unwrap();
        assert!(output.success());
        assert_eq!(output.stdout, "hello");
    }

    #[test]
    fn json_mode_points_the_child_stdout_at_stderr() {
        // After the dup2 in pre_exec, both descriptors name the same file. The
        // test never inspects the parent's streams, so it is stable under the
        // harness and under `--nocapture`.
        let output = run(
            "bash",
            &["-c", "test /dev/fd/1 -ef /dev/fd/2"],
            Mode::InheritStdoutToStderr,
        )
        .unwrap();
        assert!(
            output.success(),
            "child stdout was not a dup of stderr: {:?}",
            output.status
        );
    }

    #[test]
    fn capture_collects_stderr_and_status() {
        let output = run("sh", &["-c", "echo bad >&2; exit 3"], Mode::Capture).unwrap();
        assert!(!output.success());
        assert_eq!(output.status.code(), Some(3));
        assert_eq!(output.stderr.trim(), "bad");
    }

    #[test]
    fn log_writes_both_streams() {
        let dir = tempdir();
        let log = dir.join("nested/build.log");
        let output = run(
            "sh",
            &["-c", "echo out; echo err >&2"],
            Mode::Log(log.clone()),
        )
        .unwrap();
        assert!(output.success());
        let text = fs::read_to_string(&log).unwrap();
        assert!(text.contains("out") && text.contains("err"), "{text:?}");
    }

    #[test]
    fn log_reports_a_failing_status() {
        let dir = tempdir();
        let log = dir.join("build.log");
        let output = run("sh", &["-c", "exit 7"], Mode::Log(log)).unwrap();
        assert_eq!(output.status.code(), Some(7));
    }

    #[test]
    fn run_in_log_creates_the_parent_directory() {
        let dir = tempdir();
        let cwd = dir.join("cwd");
        fs::create_dir_all(&cwd).unwrap();
        let log = dir.join("nested/run-in.log");
        let output = run_in(
            "sh",
            &["-c", "echo here"],
            Mode::Log(log.clone()),
            &[],
            &cwd,
        )
        .unwrap();
        assert!(output.success());
        let text = fs::read_to_string(&log).unwrap();
        assert!(text.contains("here"), "{text:?}");
    }

    #[test]
    fn probe_ignores_failures() {
        assert!(probe("sh", &["-c", "echo hi"]).is_some());
        assert!(probe("sh", &["-c", "exit 1"]).is_none());
        assert!(probe("anix-no-such-program", &[]).is_none());
    }

    #[test]
    fn a_timed_out_child_returns_without_waiting_for_it() {
        let started = std::time::Instant::now();
        let error = run_capture_stdin_timeout(
            "sh",
            &["-c", "sleep 5"],
            &[],
            b"",
            std::time::Duration::from_millis(100),
        )
        .unwrap_err();
        assert!(error.to_string().contains("timed out"), "{error:#}");
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
    }

    #[test]
    fn executable_busy_is_retried_but_other_errors_are_not() {
        let mut attempts = 0;
        let value = retry_executable_busy(|| {
            attempts += 1;
            if attempts < 3 {
                Err(io::Error::from_raw_os_error(libc::ETXTBSY).into())
            } else {
                Ok(42)
            }
        })
        .unwrap();
        assert_eq!(value, 42);
        assert_eq!(attempts, 3);

        let mut attempts = 0;
        let error = retry_executable_busy(|| -> Result<()> {
            attempts += 1;
            Err(io::Error::from(io::ErrorKind::NotFound).into())
        })
        .unwrap_err();
        assert_eq!(
            error.downcast_ref::<io::Error>().map(io::Error::kind),
            Some(io::ErrorKind::NotFound)
        );
        assert_eq!(attempts, 1);
    }

    #[test]
    fn a_wrapped_executable_busy_error_is_retried() {
        let mut attempts = 0;
        let value = retry_executable_busy(|| -> Result<u8> {
            attempts += 1;
            if attempts < 3 {
                Err(io::Error::from_raw_os_error(libc::ETXTBSY)).context("could not run x")
            } else {
                Ok(7)
            }
        })
        .unwrap();
        assert_eq!(value, 7);
        assert_eq!(attempts, 3);
    }
}
