//! Build limits for the single-user Nix in the guest.
//!
//! Nix bounds a build with `--max-jobs` and `--cores`, and the build
//! environment gets `NIX_BUILD_CORES` so each derivation knows how many cores
//! it may use. Nix has no memory setting, so the memory budget travels as
//! `ANIX_BUILD_MEMORY_BYTES` for the guest build wrapper to enforce.

use std::fmt;

/// The most parallel build jobs accepted.
pub const MAX_JOBS: u32 = 64;
/// The most cores accepted per job.
pub const MAX_CORES: u32 = 64;
/// The smallest memory budget accepted: 64 MiB.
pub const MIN_MEMORY_BYTES: u64 = 64 * 1024 * 1024;
/// The largest memory budget accepted: 1 TiB.
pub const MAX_MEMORY_BYTES: u64 = 1 << 40;
/// The environment variable Nix reads for the cores of one build.
pub const BUILD_CORES_ENV: &str = "NIX_BUILD_CORES";
/// The environment variable carrying the memory budget to the build wrapper.
pub const MEMORY_ENV: &str = "ANIX_BUILD_MEMORY_BYTES";

/// The bounds a Nix build runs within.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildLimits {
    /// Parallel build jobs (`--max-jobs`).
    pub max_jobs: u32,
    /// Cores one job may use (`--cores`, `NIX_BUILD_CORES`).
    pub cores: u32,
    /// The memory budget for one build, in bytes.
    pub memory_bytes: u64,
}

impl Default for BuildLimits {
    /// A conservative limit for a single-user build on a phone.
    fn default() -> Self {
        BuildLimits {
            max_jobs: 1,
            cores: 2,
            memory_bytes: 1024 * 1024 * 1024,
        }
    }
}

impl BuildLimits {
    /// Check that every limit is nonzero and within its maximum.
    pub fn validate(&self) -> Result<(), LimitsError> {
        if self.max_jobs == 0 {
            return Err(LimitsError::ZeroJobs);
        }
        if self.cores == 0 {
            return Err(LimitsError::ZeroCores);
        }
        if self.max_jobs > MAX_JOBS {
            return Err(LimitsError::JobsTooLarge {
                max_jobs: self.max_jobs,
                limit: MAX_JOBS,
            });
        }
        if self.cores > MAX_CORES {
            return Err(LimitsError::CoresTooLarge {
                cores: self.cores,
                limit: MAX_CORES,
            });
        }
        if self.memory_bytes < MIN_MEMORY_BYTES {
            return Err(LimitsError::MemoryTooSmall {
                memory_bytes: self.memory_bytes,
                limit: MIN_MEMORY_BYTES,
            });
        }
        if self.memory_bytes > MAX_MEMORY_BYTES {
            return Err(LimitsError::MemoryTooLarge {
                memory_bytes: self.memory_bytes,
                limit: MAX_MEMORY_BYTES,
            });
        }
        Ok(())
    }

    /// The Nix options for these limits: `--max-jobs N --cores N`.
    pub fn build_args(&self) -> Result<Vec<String>, LimitsError> {
        self.validate()?;
        Ok(vec![
            "--max-jobs".to_string(),
            self.max_jobs.to_string(),
            "--cores".to_string(),
            self.cores.to_string(),
        ])
    }

    /// The environment entries for these limits.
    ///
    /// `NIX_BUILD_CORES` is Nix's own variable. `ANIX_BUILD_MEMORY_BYTES` is
    /// read by the guest build wrapper: Nix has no memory setting.
    pub fn environment(&self) -> Result<Vec<(String, String)>, LimitsError> {
        self.validate()?;
        Ok(vec![
            (BUILD_CORES_ENV.to_string(), self.cores.to_string()),
            (MEMORY_ENV.to_string(), self.memory_bytes.to_string()),
        ])
    }

    /// The `nix build` command carrying these limits.
    pub fn build_command(&self) -> Result<BuildCommand, LimitsError> {
        let mut args = vec!["build".to_string()];
        args.extend(self.build_args()?);
        Ok(BuildCommand {
            program: "nix".to_string(),
            args,
            env: self.environment()?,
        })
    }
}

/// A `nix build` invocation carrying the build limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildCommand {
    /// The program to run.
    pub program: String,
    /// The arguments, starting with `build`.
    pub args: Vec<String>,
    /// The environment entries to add.
    pub env: Vec<(String, String)>,
}

impl BuildCommand {
    /// Render the command as one POSIX shell line.
    pub fn render(&self) -> String {
        let mut line = String::new();
        for (name, value) in &self.env {
            line.push_str(&quote(name));
            line.push('=');
            line.push_str(&quote(value));
            line.push(' ');
        }
        line.push_str(&quote(&self.program));
        for arg in &self.args {
            line.push(' ');
            line.push_str(&quote(arg));
        }
        line
    }
}

/// Quote one word for a POSIX shell when it needs it.
fn quote(value: &str) -> String {
    let safe = !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_./:=+-".contains(&byte));
    if safe {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

/// One build limit error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LimitsError {
    /// No build job is allowed.
    ZeroJobs,
    /// No core is allowed.
    ZeroCores,
    /// `max_jobs` is above [`MAX_JOBS`].
    JobsTooLarge { max_jobs: u32, limit: u32 },
    /// `cores` is above [`MAX_CORES`].
    CoresTooLarge { cores: u32, limit: u32 },
    /// The memory budget is below [`MIN_MEMORY_BYTES`].
    MemoryTooSmall { memory_bytes: u64, limit: u64 },
    /// The memory budget is above [`MAX_MEMORY_BYTES`].
    MemoryTooLarge { memory_bytes: u64, limit: u64 },
}

impl fmt::Display for LimitsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LimitsError::ZeroJobs => write!(f, "max_jobs must be at least 1"),
            LimitsError::ZeroCores => write!(f, "cores must be at least 1"),
            LimitsError::JobsTooLarge { max_jobs, limit } => {
                write!(f, "max_jobs {max_jobs} is above the limit {limit}")
            }
            LimitsError::CoresTooLarge { cores, limit } => {
                write!(f, "cores {cores} is above the limit {limit}")
            }
            LimitsError::MemoryTooSmall {
                memory_bytes,
                limit,
            } => write!(
                f,
                "memory_bytes {memory_bytes} is below the minimum {limit}"
            ),
            LimitsError::MemoryTooLarge {
                memory_bytes,
                limit,
            } => write!(
                f,
                "memory_bytes {memory_bytes} is above the maximum {limit}"
            ),
        }
    }
}

impl std::error::Error for LimitsError {}
