//! Tracks which blocks are in a window. When the user closes a pane, Rex removes it
//! from its window but keeps the block and its terminal alive for a few minutes for
//! "Undo Close". The block is not notified, so this module queries Rex after every
//! layout change. Based on 1.1.0-preview.2.

use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::os::unix::process::parent_id;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::log;

const SETTLED: Duration = Duration::from_secs(1);
const AGAIN: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Running {
    events: Option<Child>,
    over: bool,
}

/// Stops the event listener process on drop.
pub struct Watch(Arc<Mutex<Running>>);

impl Drop for Watch {
    fn drop(&mut self) {
        let Ok(mut running) = self.0.lock() else {
            return;
        };
        running.over = true;
        if let Some(mut child) = running.events.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Calls `tell` with the blocks that are in a window, first immediately and then
/// after each change, until it returns false.
pub fn watch(tell: impl Fn(HashSet<String>) -> bool + Send + 'static) -> Option<Watch> {
    let rex = server()?;
    let running = Arc::new(Mutex::new(Running::default()));
    let watch = Watch(running.clone());
    thread::spawn(move || {
        let look = || match placed(&rex) {
            Some(blocks) => tell(blocks),
            None => true,
        };
        while listen(&rex, &running, &look) {
            thread::sleep(AGAIN);
        }
    });
    Some(watch)
}

/// Plugins are started by the server, which is the same executable as `rex`.
fn server() -> Option<PathBuf> {
    let parent = parent_id().to_string();
    let linux = std::fs::read_link(format!("/proc/{parent}/exe")).ok();
    linux.or_else(|| {
        let out = Command::new("/bin/ps")
            .args(["-o", "comm=", "-p", &parent])
            .output()
            .ok()?;
        let path = PathBuf::from(String::from_utf8(out.stdout).ok()?.trim());
        path.is_absolute().then_some(path)
    })
}

fn rex(rex: &PathBuf, args: &[&str]) -> Command {
    let mut command = Command::new(rex);
    command
        .args(["--autostart=false", "--color=never"])
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    command
}

/// Returns false when it is time to exit.
fn listen(program: &PathBuf, running: &Mutex<Running>, look: &impl Fn() -> bool) -> bool {
    let (say, hear) = channel();
    {
        let Ok(mut running) = running.lock() else {
            return false;
        };
        if running.over {
            return false;
        }
        let child = rex(program, &["events", "--all", "--json"])
            .stdout(Stdio::piped())
            .spawn();
        let mut child = match child {
            Ok(child) => child,
            Err(e) => {
                log::line(&format!("cannot listen to events: {e}"));
                return false;
            }
        };
        let Some(out) = child.stdout.take() else {
            return false;
        };
        running.events = Some(child);
        thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if moves(&line) && say.send(()).is_err() {
                    return;
                }
            }
        });
    }
    // The layout may have changed before the listener started.
    let mut settled = false;
    loop {
        if !look() {
            return false;
        }
        let heard = if settled {
            hear.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            hear.recv_timeout(SETTLED)
        };
        match heard {
            Ok(()) => while hear.try_recv().is_ok() {},
            Err(RecvTimeoutError::Timeout) => settled = true,
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let Ok(mut running) = running.lock() else {
        return false;
    };
    if let Some(mut child) = running.events.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    !running.over
}

/// Ignores some events, because our own queries cause events as clients connect and
/// disconnect.
fn moves(line: &str) -> bool {
    line.contains(r#""session_view_changed""#)
        || (line.starts_with(r#"{"type":"session_"#)
            && !line.starts_with(r#"{"type":"session_event""#))
}

fn placed(program: &PathBuf) -> Option<HashSet<String>> {
    let out = rex(program, &["block", "list", "-A", "--short=false"])
        .output()
        .ok()?;
    if !out.status.success() {
        log::line("cannot list the blocks");
        return None;
    }
    Some(in_windows(&String::from_utf8_lossy(&out.stdout)))
}

/// `--json` is limited to one session, and a block can move to another.
fn in_windows(table: &str) -> HashSet<String> {
    table
        .lines()
        .filter(|line| line.split_whitespace().any(|word| word == "placed"))
        .filter_map(|line| line.split_whitespace().find(|w| w.starts_with("block:")))
        .map(Into::into)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_table_becomes_blocks() {
        let table = "\
WINDOW  ID       FLAVOR           LABEL  PLACEMENT  STATE    OWNER
1       block:1  a.shell          shell  placed     running  client:1
        block:2  demo.rust.nes    nes    detached   running  -
2       block:3  demo.rust.nes           placed     running  -
";
        let wanted = ["block:1", "block:3"].map(String::from);
        assert_eq!(in_windows(table), HashSet::from(wanted));
    }

    #[test]
    fn only_a_new_layout_counts() {
        assert!(moves(
            r#"{"type":"session_event","payload":{"event":{"type":"session_view_changed"}}}"#
        ));
        assert!(moves(r#"{"type":"session_destroyed","payload":{}}"#));
        assert!(!moves(
            r#"{"type":"session_event","payload":{"event":{"type":"client_connected"}}}"#
        ));
        assert!(!moves(r#"{"type":"client_left","payload":{}}"#));
    }
}
