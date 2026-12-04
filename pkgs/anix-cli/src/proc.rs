use std::fs::{self, File};
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};

use anyhow::{bail, Context, Result};

/// How a child process talks to the terminal.
///
/// Anything that can prompt must `Inherit`, or `sudo` and `ssh` lose their
/// tty. Probes `Capture`. Noisy builds that never prompt write a `Log` file.
#[allow(dead_code)] // Inherit and Log back install and migrate from Pass 2 on.
#[derive(Debug, Clone)]
pub enum Mode {
    /// Share stdin, stdout and stderr with the terminal.
    Inherit,
    /// Collect stdout and stderr in memory. Stdin is closed.
    Capture,
    /// Send stdout and stderr to a file. Stdin is closed.
    Log(PathBuf),
}

#[derive(Debug)]
pub struct Output {
    pub status: ExitStatus,
    pub stdout: String,
    #[allow(dead_code)] // Captured probes report stderr during install.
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

pub fn run_with(program: &str, args: &[&str], mode: Mode, env: &[(&str, &str)]) -> Result<Output> {
    let mut command = Command::new(program);
    command.args(args);
    for (key, value) in env {
        command.env(key, value);
    }

    match mode {
        Mode::Inherit => {
            let status = command
                .status()
                .with_context(|| format!("could not run {program}"))?;
            Ok(Output {
                status,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
        Mode::Capture => {
            let output = command
                .output()
                .with_context(|| format!("could not run {program}"))?;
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
            let file = File::create(&path)
                .with_context(|| format!("could not write {}", path.display()))?;
            let errors = file
                .try_clone()
                .with_context(|| format!("could not write {}", path.display()))?;
            let status = command
                .stdin(Stdio::null())
                .stdout(Stdio::from(file))
                .stderr(Stdio::from(errors))
                .status()
                .with_context(|| format!("could not run {program}"))?;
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
    use std::io::Write;

    let mut command = Command::new(program);
    command.args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .with_context(|| format!("could not run {program}"))?;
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
    use std::io::Write as _;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    let mut command = Command::new(program);
    command.args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .with_context(|| format!("could not run {program}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        // A child that exits early closes the pipe; its status and output are
        // the useful result, so an EPIPE here is not a separate error.
        let _ = stdin.write_all(input);
    }
    let finished = Arc::new(AtomicBool::new(false));
    let timed_out = Arc::new(AtomicBool::new(false));
    let pid = child.id();
    let watchdog = {
        let finished = Arc::clone(&finished);
        let timed_out = Arc::clone(&timed_out);
        std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + timeout;
            while std::time::Instant::now() < deadline {
                if finished.load(Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            if !finished.load(Ordering::SeqCst) {
                timed_out.store(true, Ordering::SeqCst);
                unsafe {
                    libc::kill(pid as i32, libc::SIGKILL);
                }
            }
        })
    };
    let output = child
        .wait_with_output()
        .with_context(|| format!("could not wait for {program}"))?;
    finished.store(true, Ordering::SeqCst);
    let _ = watchdog.join();
    if timed_out.load(Ordering::SeqCst) {
        bail!("{program} timed out after {} seconds", timeout.as_secs());
    }
    Ok(Output {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// Run a command with `input` on stdin, leaving its output on the terminal.
pub fn run_with_stdin(
    program: &str,
    args: &[&str],
    env: &[(&str, &str)],
    input: &[u8],
) -> Result<Output> {
    use std::io::Write;

    let mut command = Command::new(program);
    command.args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    command.stdin(Stdio::piped());
    let mut child = command
        .spawn()
        .with_context(|| format!("could not run {program}"))?;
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
    match mode {
        Mode::Inherit => {
            for (key, value) in env {
                command.env(key, value);
            }
            let status = command
                .status()
                .with_context(|| format!("could not run {program}"))?;
            Ok(Output {
                status,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
        Mode::Capture => {
            for (key, value) in env {
                command.env(key, value);
            }
            let output = command
                .output()
                .with_context(|| format!("could not run {program}"))?;
            Ok(Output {
                status: output.status,
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            })
        }
        Mode::Log(path) => {
            for (key, value) in env {
                command.env(key, value);
            }
            let file = File::create(&path)
                .with_context(|| format!("could not write {}", path.display()))?;
            let errors = file
                .try_clone()
                .with_context(|| format!("could not write {}", path.display()))?;
            let status = command
                .stdin(Stdio::null())
                .stdout(Stdio::from(file))
                .stderr(Stdio::from(errors))
                .status()
                .with_context(|| format!("could not run {program}"))?;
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
    fn probe_ignores_failures() {
        assert!(probe("sh", &["-c", "echo hi"]).is_some());
        assert!(probe("sh", &["-c", "exit 1"]).is_none());
        assert!(probe("anix-no-such-program", &[]).is_none());
    }
}
