//! Runs other programs without delaying the blocks.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::parent_id;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

use crate::Job;

/// Where programs are often installed. Rex may run with a shorter `PATH` than a shell.
const USUAL: [&str; 3] = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"];

/// How long a program may take to stop when it is asked to.
const PATIENCE: Duration = Duration::from_secs(2);

/// Looks for a program in `PATH`, and then in the usual places.
pub fn find(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH").unwrap_or_default();
    let home = env::var_os("HOME").map(|h| Path::new(&h).join(".local/bin"));
    env::split_paths(&path)
        .chain(USUAL.iter().map(PathBuf::from))
        .chain(home)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

/// A program with its arguments.
#[derive(Clone, Debug)]
pub struct Program {
    path: PathBuf,
    args: Vec<OsString>,
    dir: Option<PathBuf>,
    env: Vec<(String, String)>,
    input: Option<String>,
}

/// What a program wrote, and whether it was successful.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Output {
    pub ok: bool,
    pub out: String,
    pub err: String,
}

impl Output {
    /// The output, or the error message if the program failed.
    pub fn result(self) -> Result<String, String> {
        if self.ok {
            return Ok(self.out);
        }
        let text = [self.err, self.out]
            .into_iter()
            .find(|t| !t.trim().is_empty());
        Err(text.map_or_else(
            || "it failed without a message".into(),
            |t| t.trim_end().to_owned(),
        ))
    }
}

type Slot = Arc<Mutex<Option<Child>>>;

fn lock<T>(slot: &Mutex<T>) -> MutexGuard<'_, T> {
    slot.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Asks a program to stop, and forces it if that takes too long. A program that is
/// killed at once may leave things behind, such as the lock file of Git.
fn stop(slot: Slot) {
    thread::spawn(move || {
        let running = |slot: &Slot| {
            let mut child = lock(slot);
            let child = child.as_mut()?;
            matches!(child.try_wait(), Ok(None)).then(|| child.id())
        };
        let Some(id) = running(&slot) else { return };
        let asked = Command::new("kill")
            .arg(id.to_string())
            .stderr(Stdio::null())
            .status();
        let begin = Instant::now();
        while asked.is_ok() && begin.elapsed() < PATIENCE {
            if running(&slot).is_none() {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        if let Some(child) = lock(&slot).as_mut() {
            // Fails if the program has ended by now.
            let _ = child.kill();
            let _ = child.wait();
        }
    });
}

/// The search path with the usual places, because a program may start others.
fn path() -> Option<OsString> {
    let path = env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<_> = env::split_paths(&path).collect();
    for dir in USUAL.map(PathBuf::from) {
        if !dirs.contains(&dir) && dir.is_dir() {
            dirs.push(dir);
        }
    }
    env::join_paths(dirs).ok()
}

impl Program {
    /// Returns an error if the program is not installed.
    pub fn new(name: &str) -> Result<Self, String> {
        let path = find(name).ok_or_else(|| format!("{name} is not installed"))?;
        Ok(Self::at(path))
    }

    fn at(path: PathBuf) -> Self {
        Self {
            path,
            args: Vec::new(),
            dir: None,
            env: Vec::new(),
            input: None,
        }
    }

    pub fn args(mut self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Self {
        self.args
            .extend(args.into_iter().map(|a| a.as_ref().to_owned()));
        self
    }

    /// Runs the program in this folder.
    pub fn dir(mut self, dir: &Path) -> Self {
        self.dir = Some(dir.into());
        self
    }

    pub fn env(mut self, name: &str, value: &str) -> Self {
        self.env.push((name.into(), value.into()));
        self
    }

    /// Text for the standard input, which is empty otherwise.
    pub fn input(mut self, text: String) -> Self {
        self.input = Some(text);
        self
    }

    fn start(&self) -> Result<Child, String> {
        let mut command = Command::new(&self.path);
        command
            .args(&self.args)
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .stdin(match self.input {
                Some(_) => Stdio::piped(),
                None => Stdio::null(),
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(path) = path() {
            command.env("PATH", path);
        }
        if let Some(dir) = &self.dir {
            command.current_dir(dir);
        }
        let mut child = command
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", self.path.display()))?;
        if let (Some(text), Some(mut pipe)) = (self.input.clone(), child.stdin.take()) {
            // In a thread, because the program may write before it has read everything.
            thread::spawn(move || {
                // Fails if the program ends early, and its own message says why.
                let _ = pipe.write_all(text.as_bytes());
            });
        }
        Ok(child)
    }

    /// Runs the program and waits for its end. Do this in a [`Job`].
    pub fn run(&self) -> Result<Output, String> {
        self.run_in(&Slot::default())
    }

    fn run_in(&self, slot: &Slot) -> Result<Output, String> {
        let mut child = self.start()?;
        let (out, err) = (child.stdout.take(), child.stderr.take());
        *lock(slot) = Some(child);
        let err = thread::spawn(move || text(err));
        let out = text(out);
        let err = err.join().unwrap_or_default();
        // Its outputs are closed, so this does not take long.
        let status = lock(slot).as_mut().map(Child::wait);
        let ok = matches!(status, Some(Ok(s)) if s.success());
        Ok(Output { ok, out, err })
    }

    /// Runs the program in the background. It is stopped if the job is dropped.
    pub fn job(self) -> Job<Output> {
        let slot = Slot::default();
        let child = slot.clone();
        Job::new(move || self.run_in(&child)).on_drop(move || stop(slot))
    }

    /// Runs the program until the result is dropped, and collects its lines. If nobody
    /// asks for them, only the last `keep` are kept.
    pub fn follow(self, keep: usize) -> Result<Follow, String> {
        let mut child = self.start()?;
        let pipes: [Option<Box<dyn Read + Send>>; 2] = [
            child.stdout.take().map(|p| Box::new(p) as _),
            child.stderr.take().map(|p| Box::new(p) as _),
        ];
        let lines = Arc::new(Mutex::new(Lines {
            waiting: VecDeque::new(),
            open: 2,
        }));
        for pipe in pipes.into_iter().flatten() {
            let lines = lines.clone();
            thread::spawn(move || {
                let mut pipe = BufReader::new(pipe);
                let mut bytes = Vec::new();
                while matches!(pipe.read_until(b'\n', &mut bytes), Ok(n) if n > 0) {
                    let line = String::from_utf8_lossy(&bytes);
                    let line = line.trim_end_matches(['\r', '\n']).to_owned();
                    let mut all = lock(&lines);
                    if all.waiting.len() == keep {
                        all.waiting.pop_front();
                    }
                    all.waiting.push_back(line);
                    drop(all);
                    bytes.clear();
                }
                lock(&lines).open -= 1;
            });
        }
        Ok(Follow {
            lines,
            child: Arc::new(Mutex::new(Some(child))),
        })
    }
}

fn text(pipe: Option<impl Read>) -> String {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        // What was read before an error is still useful.
        let _ = pipe.read_to_end(&mut bytes);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

struct Lines {
    waiting: VecDeque<String>,
    /// The number of outputs that may still bring more.
    open: usize,
}

/// A program that keeps running, such as one that shows a log.
pub struct Follow {
    lines: Arc<Mutex<Lines>>,
    child: Slot,
}

impl Follow {
    /// The lines since the last call.
    pub fn lines(&self) -> Vec<String> {
        lock(&self.lines).waiting.drain(..).collect()
    }

    /// Whether the program has ended and all of its lines were read.
    pub fn is_over(&self) -> bool {
        let lines = lock(&self.lines);
        lines.open == 0 && lines.waiting.is_empty()
    }
}

impl Drop for Follow {
    fn drop(&mut self) {
        stop(self.child.clone());
    }
}

/// Copies a text to the clipboard of the machine that runs the block.
pub fn copy(text: &str) -> Result<(), String> {
    let programs: [(&str, &[&str]); 3] = [
        ("pbcopy", &[]),
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
    ];
    let mut found = programs.iter().filter_map(|(name, args)| {
        let program = Program::new(name).ok()?;
        Some(program.args(*args).input(text.into()))
    });
    let program = found
        .next()
        .ok_or("this machine has no clipboard program")?;
    program.run()?.result().map(|_| ())
}

/// The `rex` program. It is not in the search path of a plugin, but the server that
/// started this one is the same program.
fn rex() -> Option<PathBuf> {
    let server = parent_id().to_string();
    let linux = Path::new("/proc").join(&server).join("exe");
    let running = || {
        let ps = Command::new("ps")
            .args(["-o", "comm=", "-p", &server])
            .output();
        Some(PathBuf::from(
            String::from_utf8(ps.ok()?.stdout).ok()?.trim(),
        ))
    };
    let server = fs::read_link(linux).ok().or_else(running);
    let is_rex = |p: &PathBuf| p.file_name().is_some_and(|n| n == "rex") && p.is_file();
    server.filter(is_rex).or_else(|| find("rex"))
}

/// Opens a terminal with a command next to a block. `block` is its
/// [`id`](crate::Cx::id).
pub fn split(block: &str, dir: Option<&Path>, command: &[&str]) -> Result<(), String> {
    // Rex tells a plugin which server it belongs to with `REX_SERVER`.
    let path = rex().ok_or("the rex program was not found")?;
    let mut program = Program::at(path).args(["split", "--block", block]);
    if let Some(dir) = dir {
        program = program.args(["--cwd".as_ref(), dir.as_os_str()]);
    }
    let output = program.args(["--"]).args(command).run()?;
    output.result().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str) -> Program {
        Program::new("sh").unwrap().args(["-c", script])
    }

    #[test]
    fn returns_what_a_program_writes() {
        let out = sh("cat; pwd; echo $WORD >&2")
            .input("in\n".into())
            .dir(Path::new("/"))
            .env("WORD", "err")
            .run()
            .unwrap();
        assert_eq!((out.ok, out.out.as_str()), (true, "in\n/\n"));
        assert_eq!(out.err, "err\n");
        let failed = sh("echo reason >&2; exit 3").run().unwrap();
        assert_eq!(failed.result(), Err("reason".into()));
        assert!(Program::new("no-such-program-here").is_err());
    }

    #[test]
    fn follows_a_program_and_stops_it() {
        let program = sh("echo one; echo two; sleep 100");
        let begin = Instant::now();
        let follow = program.follow(10).unwrap();
        let mut lines = Vec::new();
        while lines.len() < 2 {
            assert!(begin.elapsed() < Duration::from_secs(20));
            lines.extend(follow.lines());
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(lines, ["one", "two"]);
        assert!(!follow.is_over());
        drop(follow);

        let short = sh("for i in 1 2 3 4 5; do echo $i; done")
            .follow(3)
            .unwrap();
        while lock(&short.lines).open > 0 {
            assert!(begin.elapsed() < Duration::from_secs(20));
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(short.lines(), ["3", "4", "5"]);
        assert!(short.is_over());
    }

    #[test]
    fn a_program_can_clean_up_when_its_job_is_dropped() {
        let dir = env::temp_dir().join(format!("rex-block-stop-{}", std::process::id()));
        let file = dir.join("lock");
        fs::create_dir_all(&dir).unwrap();
        let script = "trap 'rm lock; exit' TERM; touch lock; while :; do sleep 0.01; done";
        let begin = Instant::now();
        let wait = |there: bool| {
            while file.exists() != there {
                assert!(begin.elapsed() < Duration::from_secs(20));
                thread::sleep(Duration::from_millis(5));
            }
        };
        let job = sh(script).dir(&dir).job();
        wait(true);
        drop(job);
        wait(false);
        fs::remove_dir(dir).unwrap();
    }
}
