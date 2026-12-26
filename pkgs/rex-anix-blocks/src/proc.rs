//! Child processes for the worker: resolved binaries, bounded runtime with a
//! kill on timeout, and non-blocking pipe draining so a chatty child cannot
//! fill a pipe and deadlock the worker.

use std::env;
use std::ffi::OsStr;
use std::io::{ErrorKind, Read};
use std::os::fd::{AsRawFd, RawFd};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

pub const REX_TIMEOUT: Duration = Duration::from_secs(10);
pub const TTT_TIMEOUT: Duration = Duration::from_secs(5);
pub const GIT_TIMEOUT: Duration = Duration::from_secs(10);
pub const MAX_REX_OUTPUT: usize = 8 << 20;
pub const MAX_TTT_OUTPUT: usize = 1 << 20;

#[derive(Clone, Debug)]
pub struct CmdOutput {
    pub ok: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub stdout_truncated: bool,
}

impl CmdOutput {
    pub fn error_text(&self, label: &str) -> String {
        if self.timed_out {
            return format!("{label}: timed out");
        }
        let text = [&self.stderr, &self.stdout]
            .into_iter()
            .map(|t| t.trim())
            .find(|t| !t.is_empty());
        let detail = text
            .map(|t| truncate_chars(t, 600))
            .unwrap_or_else(|| format!("exit status {:?}", self.code));
        format!("{label}: {detail}")
    }
}

pub fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

/// Uses the environment override when set, otherwise searches PATH and the
/// usual install folders for the program.
pub fn resolve_bin(env_name: &str, fallback: &str) -> Result<PathBuf, String> {
    if let Some(raw) = env::var_os(env_name).filter(|v| !v.is_empty()) {
        let path = PathBuf::from(&raw);
        if path.is_file() {
            return Ok(path);
        }
        return Err(format!(
            "{env_name} points to {}, which is not a file",
            path.display()
        ));
    }
    rex_block::process::find(fallback)
        .ok_or_else(|| format!("{fallback} was not found; set {env_name} or PATH"))
}

/// Rex global arguments shared by every CLI call made by the plugin.
pub fn rex_args_with(server: Option<&str>, extra: &[String]) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(server) = server.filter(|s| !s.is_empty()) {
        args.push("-S".into());
        args.push(server.into());
    }
    args.push("--autostart=false".into());
    args.push("--timeout".into());
    args.push("10s".into());
    args.extend(extra.iter().cloned());
    args
}

pub fn rex_args(extra: &[String]) -> Vec<String> {
    match env::var("REX_SERVER") {
        Ok(server) => rex_args_with(Some(&server), extra),
        Err(_) => rex_args_with(None, extra),
    }
}

fn set_nonblocking(fd: RawFd) -> Result<(), String> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(format!(
            "fcntl F_GETFL: {}",
            std::io::Error::last_os_error()
        ));
    }
    let result = unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
    if result < 0 {
        return Err(format!(
            "fcntl F_SETFL: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

fn drain<T: Read>(
    pipe: &mut Option<T>,
    done: &mut bool,
    out: &mut Vec<u8>,
    cap: usize,
    truncated: &mut bool,
) {
    if *done {
        return;
    }
    let mut chunk = [0u8; 8192];
    loop {
        let Some(reader) = pipe.as_mut() else {
            *done = true;
            return;
        };
        let result = reader.read(&mut chunk);
        match result {
            Ok(0) => {
                *pipe = None;
                *done = true;
                return;
            }
            Ok(n) => {
                let room = cap.saturating_sub(out.len());
                if n > room {
                    out.extend_from_slice(&chunk[..room]);
                    *truncated = true;
                } else {
                    out.extend_from_slice(&chunk[..n]);
                }
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => return,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => {
                *pipe = None;
                *done = true;
                return;
            }
        }
    }
}

/// Runs a program with stdin closed, draining both output pipes while waiting,
/// and kills it once `timeout` passes.
pub fn run(
    program: &Path,
    args: &[String],
    cwd: Option<&Path>,
    envs: &[(String, String)],
    timeout: Duration,
    max_out: usize,
) -> Result<CmdOutput, String> {
    let mut command = Command::new(program);
    command
        .args(args.iter().map(OsStr::new))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (name, value) in envs {
        command.env(name, value);
    }
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let mut child: Child = command
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", program.display()))?;
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    if let Some(pipe) = &stdout {
        set_nonblocking(pipe.as_raw_fd())?;
    }
    if let Some(pipe) = &stderr {
        set_nonblocking(pipe.as_raw_fd())?;
    }

    let deadline = Instant::now() + timeout;
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut out_done = stdout.is_none();
    let mut err_done = stderr.is_none();
    let mut out_truncated = false;
    let mut _err_truncated = false;
    let mut status: Option<ExitStatus> = None;
    let mut timed_out = false;

    loop {
        drain(
            &mut stdout,
            &mut out_done,
            &mut out,
            max_out,
            &mut out_truncated,
        );
        drain(
            &mut stderr,
            &mut err_done,
            &mut err,
            max_out,
            &mut _err_truncated,
        );
        if status.is_none() {
            match child.try_wait() {
                Ok(Some(found)) => status = Some(found),
                Ok(None) => {}
                Err(e) => {
                    let _ = child.kill();
                    return Err(format!("waiting for {}: {e}", program.display()));
                }
            }
        }
        if status.is_some() && out_done && err_done {
            break;
        }
        if Instant::now() >= deadline {
            if status.is_none() {
                timed_out = true;
                let _ = child.kill();
                let reaped = Instant::now() + Duration::from_millis(500);
                loop {
                    match child.try_wait() {
                        Ok(Some(found)) => {
                            status = Some(found);
                            break;
                        }
                        Ok(None) if Instant::now() < reaped => {
                            thread::sleep(Duration::from_millis(2));
                        }
                        _ => break,
                    }
                }
                let drain_until = Instant::now() + Duration::from_millis(100);
                while (!out_done || !err_done) && Instant::now() < drain_until {
                    drain(
                        &mut stdout,
                        &mut out_done,
                        &mut out,
                        max_out,
                        &mut out_truncated,
                    );
                    drain(
                        &mut stderr,
                        &mut err_done,
                        &mut err,
                        max_out,
                        &mut _err_truncated,
                    );
                    if out_done && err_done {
                        break;
                    }
                    thread::sleep(Duration::from_millis(2));
                }
            }
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }

    let code = status.and_then(|s| s.code());
    let ok = !timed_out && matches!(status, Some(s) if s.success());
    Ok(CmdOutput {
        ok,
        code,
        stdout: String::from_utf8_lossy(&out).into_owned(),
        stderr: String::from_utf8_lossy(&err).into_owned(),
        timed_out,
        stdout_truncated: out_truncated,
    })
}

pub fn run_rex(extra: &[String]) -> Result<CmdOutput, String> {
    let rex = resolve_bin("REX_ANIX_REX", "rex")?;
    let args = rex_args(extra);
    run(&rex, &args, None, &[], REX_TIMEOUT, MAX_REX_OUTPUT)
}

pub fn parse_json_output(text: &str) -> Option<Value> {
    let trimmed = text.trim();
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        return Some(value);
    }
    for line in trimmed.lines().rev() {
        let line = line.trim();
        if !(line.starts_with('{') || line.starts_with('[')) {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<Value>(line) {
            return Some(value);
        }
    }
    None
}

pub fn rex_json(extra: &[String], label: &str) -> Result<Value, String> {
    let output = run_rex(extra)?;
    if output.timed_out {
        return Err(format!("{label} timed out"));
    }
    if !output.ok {
        return Err(output.error_text(label));
    }
    parse_json_output(&output.stdout).ok_or_else(|| {
        format!(
            "{label} returned output that is not JSON: {}",
            truncate_chars(output.stdout.trim(), 300)
        )
    })
}

pub fn api_call_args(session_id: &str, method: &str, body: &Value) -> Vec<String> {
    vec![
        "api".into(),
        "call".into(),
        "-s".into(),
        session_id.into(),
        method.into(),
        body.to_string(),
    ]
}

pub fn api_call(
    session_id: &str,
    method: &str,
    body: &Value,
    label: &str,
) -> Result<Value, String> {
    let extra = api_call_args(session_id, method, body);
    rex_json(&extra, label)
}

pub fn session_view(session_id: &str) -> Result<Value, String> {
    api_call(
        session_id,
        "session.view",
        &serde_json::json!({"session_id": session_id}),
        "session.view",
    )
}

pub fn open_items(
    session_id: &str,
    opener: &str,
    with: &str,
    items: &Value,
) -> Result<Value, String> {
    let body = crate::layout::open_items_body(session_id, opener, with, items.clone(), 0);
    api_call(
        session_id,
        "session.open_items",
        &body,
        "session.open_items",
    )
}

pub fn block_close(session_id: &str, block_id: &str) -> Result<(), String> {
    let extra = vec![
        "block".into(),
        "close".into(),
        "-s".into(),
        session_id.into(),
        block_id.into(),
    ];
    let output = run_rex(&extra)?;
    if output.ok {
        Ok(())
    } else {
        Err(output.error_text("block close"))
    }
}

pub fn focus_block(session_id: &str, block_id: &str) -> Result<(), String> {
    let extra = vec![
        "focus".into(),
        "-s".into(),
        session_id.into(),
        block_id.into(),
    ];
    let output = run_rex(&extra)?;
    if output.ok {
        Ok(())
    } else {
        Err(output.error_text("focus"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rex_arguments_share_the_same_prefix() {
        let extra = vec!["api".to_owned(), "call".to_owned()];
        assert_eq!(
            rex_args_with(Some("/run/rex/server.sock"), &extra),
            [
                "-S",
                "/run/rex/server.sock",
                "--autostart=false",
                "--timeout",
                "10s",
                "api",
                "call"
            ]
        );
        assert_eq!(
            rex_args_with(None, &extra),
            ["--autostart=false", "--timeout", "10s", "api", "call"]
        );
    }

    #[test]
    fn builds_api_calls_with_the_session_flag() {
        let body = serde_json::json!({"session_id": "session:1"});
        assert_eq!(
            rex_args_with(
                Some("unix:///s.sock"),
                &api_call_args("session:1", "session.view", &body)
            ),
            [
                "-S",
                "unix:///s.sock",
                "--autostart=false",
                "--timeout",
                "10s",
                "api",
                "call",
                "-s",
                "session:1",
                "session.view",
                "{\"session_id\":\"session:1\"}"
            ]
        );
    }

    #[test]
    fn reads_json_from_pretty_or_noisy_output() {
        assert_eq!(
            parse_json_output("{\"ok\":true}\n").unwrap()["ok"],
            serde_json::json!(true)
        );
        assert_eq!(
            parse_json_output("warning: something\n{\"ok\":2}\n").unwrap()["ok"],
            serde_json::json!(2)
        );
        assert!(parse_json_output("not json").is_none());
    }
}
