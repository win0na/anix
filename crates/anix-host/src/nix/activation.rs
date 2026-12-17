//! Userspace activation: run ordered activation scripts inside a root.
//!
//! There is no systemd in the guest. An activation is a list of
//! [`ActivationStep`]s, each a script relative to the root, run in order with a
//! cleared environment that only carries the allowlisted variables. Output is
//! captured per step and there is no timeout. The first failing step stops the
//! run. Successful steps are recorded in a state file, so an idempotent re-run
//! after an interruption skips them.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

/// The state file, relative to the activation root.
pub const STATE_FILE: &str = "activation-state.json";
/// The state file schema this build writes.
pub const STATE_VERSION: u32 = 1;
/// The variable carrying the activation root to every step.
pub const ROOT_ENV: &str = "ANIX_ACTIVATION_ROOT";
/// The variables passed through by default.
pub const DEFAULT_ENV_ALLOWLIST: &[&str] = &["PATH", "HOME", "TMPDIR", "LANG"];

/// One activation step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivationStep {
    /// The unique name recorded in the state file.
    pub name: String,
    /// The script, relative to the activation root.
    pub script: PathBuf,
}

impl ActivationStep {
    /// A step named `name` that runs `script`.
    pub fn new(name: impl Into<String>, script: impl Into<PathBuf>) -> Self {
        ActivationStep {
            name: name.into(),
            script: script.into(),
        }
    }
}

/// Runs activation steps inside one root.
#[derive(Debug, Clone)]
pub struct Activation {
    root: PathBuf,
    env_allowlist: Vec<String>,
    idempotent: bool,
}

impl Activation {
    /// A non-idempotent activation rooted at `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Activation {
            root: root.into(),
            env_allowlist: DEFAULT_ENV_ALLOWLIST
                .iter()
                .map(|name| (*name).to_string())
                .collect(),
            idempotent: false,
        }
    }

    /// Replace the environment allowlist.
    ///
    /// Only these variables are copied from the parent process into a step.
    /// Names that are not valid environment variable names are ignored.
    pub fn allow_env<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.env_allowlist = names.into_iter().map(Into::into).collect();
        self
    }

    /// Skip steps the state file records as done.
    pub fn idempotent(mut self, yes: bool) -> Self {
        self.idempotent = yes;
        self
    }

    /// The state file path, `<root>/activation-state.json`.
    pub fn state_path(&self) -> PathBuf {
        self.root.join(STATE_FILE)
    }

    /// Run the steps in order.
    ///
    /// A nonzero exit stops the run and sets [`ActivationReport::failed`].
    /// A successful step is recorded in the state file; a failed one is
    /// cleared from it, so an idempotent retry runs it again. Only a step
    /// that cannot be started, an unsafe script path or an unreadable state
    /// file returns an error.
    pub fn run(&self, steps: &[ActivationStep]) -> Result<ActivationReport, ActivationError> {
        let mut names = BTreeSet::new();
        for step in steps {
            if !names.insert(step.name.as_str()) {
                return Err(ActivationError::DuplicateStep {
                    name: step.name.clone(),
                });
            }
        }
        let root = std::path::absolute(&self.root)
            .map_err(|source| ActivationError::io(&self.root, "resolve", source))?;
        fs::create_dir_all(&root).map_err(|source| ActivationError::io(&root, "create", source))?;
        let state_path = root.join(STATE_FILE);
        let mut state = load_state(&state_path)?;
        let mut report = ActivationReport::default();
        for step in steps {
            if self.idempotent && state.done.contains_key(&step.name) {
                report.steps.push(StepOutcome {
                    name: step.name.clone(),
                    script: step.script.clone(),
                    skipped: true,
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                });
                continue;
            }
            let script = resolve_script(&root, &step.script)?;
            // Linux reports a transient ETXTBSY when another thread holds a
            // write descriptor to a just-written script at exec time, so
            // retry briefly instead of failing the activation.
            let mut attempt = 0;
            let output = loop {
                match Command::new(&script)
                    .current_dir(&root)
                    .env_clear()
                    .envs(step_environment(&self.env_allowlist, &root))
                    .output()
                {
                    Ok(output) => break output,
                    Err(source)
                        if source.raw_os_error() == Some(26) && attempt < 20 =>
                    {
                        attempt += 1;
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(source) => {
                        return Err(ActivationError::io(&script, "run", source));
                    }
                }
            };
            let success = output.status.success();
            report.steps.push(StepOutcome {
                name: step.name.clone(),
                script: step.script.clone(),
                skipped: false,
                exit_code: output.status.code(),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            });
            if success {
                state.done.insert(
                    step.name.clone(),
                    DoneStep {
                        finished_unix: super::unix_now(),
                    },
                );
                save_state(&root, &state_path, &state)?;
            } else {
                // A step that just failed is not done, even if an earlier run
                // recorded it: an idempotent retry must run it again.
                if state.done.remove(&step.name).is_some() {
                    save_state(&root, &state_path, &state)?;
                }
                report.failed = Some(step.name.clone());
                break;
            }
        }
        Ok(report)
    }
}

/// What one activation run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivationReport {
    /// Every step that ran or was skipped, in order, up to a failure.
    pub steps: Vec<StepOutcome>,
    /// The name of the step that failed, if any.
    pub failed: Option<String>,
}

impl ActivationReport {
    /// Whether every step ran or was skipped successfully.
    pub fn succeeded(&self) -> bool {
        self.failed.is_none()
    }
}

/// The result of one step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepOutcome {
    /// The step name.
    pub name: String,
    /// The script, relative to the root.
    pub script: PathBuf,
    /// Whether the state file recorded the step as done.
    pub skipped: bool,
    /// The exit code; `None` when skipped or killed by a signal.
    pub exit_code: Option<i32>,
    /// The captured standard output.
    pub stdout: String,
    /// The captured standard error.
    pub stderr: String,
}

/// The state file: the steps that finished, by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ActivationState {
    version: u32,
    #[serde(default)]
    done: BTreeMap<String, DoneStep>,
}

impl Default for ActivationState {
    fn default() -> Self {
        ActivationState {
            version: STATE_VERSION,
            done: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DoneStep {
    finished_unix: u64,
}

fn load_state(path: &Path) -> Result<ActivationState, ActivationError> {
    match fs::read_to_string(path) {
        Ok(text) => {
            let state: ActivationState =
                serde_json::from_str(&text).map_err(|error| ActivationError::State {
                    path: path.to_path_buf(),
                    reason: error.to_string(),
                })?;
            if state.version != STATE_VERSION {
                return Err(ActivationError::State {
                    path: path.to_path_buf(),
                    reason: format!(
                        "unsupported state version {}; this build reads {STATE_VERSION}",
                        state.version
                    ),
                });
            }
            Ok(state)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(ActivationState::default())
        }
        Err(source) => Err(ActivationError::io(path, "read", source)),
    }
}

fn save_state(root: &Path, path: &Path, state: &ActivationState) -> Result<(), ActivationError> {
    let text = serde_json::to_string_pretty(state).map_err(|error| ActivationError::State {
        path: path.to_path_buf(),
        reason: error.to_string(),
    })?;
    // A rename keeps the state file whole if the process dies mid-write.
    let temp = root.join(format!(".activation-state.tmp-{}", std::process::id()));
    fs::write(&temp, text).map_err(|source| ActivationError::io(&temp, "write", source))?;
    fs::rename(&temp, path).map_err(|source| ActivationError::io(path, "replace", source))
}

/// Resolve a step script under `root`, rejecting anything that could escape.
fn resolve_script(root: &Path, script: &Path) -> Result<PathBuf, ActivationError> {
    let unsafe_script = || ActivationError::UnsafeScript {
        script: script.to_path_buf(),
    };
    if script.as_os_str().is_empty() || script.is_absolute() {
        return Err(unsafe_script());
    }
    let mut parts = PathBuf::new();
    for component in script.components() {
        match component {
            Component::Normal(part) => parts.push(part),
            Component::CurDir => {}
            _ => return Err(unsafe_script()),
        }
    }
    if parts.as_os_str().is_empty() {
        return Err(unsafe_script());
    }
    Ok(root.join(parts))
}

/// The environment of one step: the allowlisted variables and the root.
fn step_environment(allowlist: &[String], root: &Path) -> Vec<(OsString, OsString)> {
    let mut environment = Vec::new();
    for name in allowlist {
        if name.is_empty() || name.contains('=') || name.contains('\0') {
            continue;
        }
        if let Some(value) = std::env::var_os(name) {
            environment.push((OsString::from(name), value));
        }
    }
    environment.push((OsString::from(ROOT_ENV), root.as_os_str().to_os_string()));
    environment
}

/// One activation error.
#[derive(Debug)]
pub enum ActivationError {
    /// A script path is absolute or leaves the root.
    UnsafeScript { script: PathBuf },
    /// Two steps share a name.
    DuplicateStep { name: String },
    /// The state file is not valid or has an unsupported version.
    State { path: PathBuf, reason: String },
    /// A filesystem or process operation failed.
    Io {
        path: PathBuf,
        action: &'static str,
        source: std::io::Error,
    },
}

impl ActivationError {
    fn io(path: impl AsRef<Path>, action: &'static str, source: std::io::Error) -> Self {
        ActivationError::Io {
            path: path.as_ref().to_path_buf(),
            action,
            source,
        }
    }
}

impl fmt::Display for ActivationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ActivationError::UnsafeScript { script } => write!(
                f,
                "activation script {} is absolute or leaves the root",
                script.display()
            ),
            ActivationError::DuplicateStep { name } => {
                write!(f, "duplicate activation step name {name:?}")
            }
            ActivationError::State { path, reason } => {
                write!(f, "invalid activation state {}: {reason}", path.display())
            }
            ActivationError::Io {
                path,
                action,
                source,
            } => write!(f, "could not {action} {}: {source}", path.display()),
        }
    }
}

impl std::error::Error for ActivationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ActivationError::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}
