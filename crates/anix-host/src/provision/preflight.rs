//! Preflight facts and the typed confirmation for a destructive install.
//!
//! [`Preflight`] is what the installer found: the host identity, the platform,
//! every candidate disk with its model, serial, size, and existing partitions,
//! and the dangerous actions the install would perform.
//!
//! [`Confirmation`] is what the operator typed. It must repeat the exact host
//! name and the exact disk path from the preflight: a host mismatch or an
//! unlisted disk is a typed error that names what was expected.

use std::fmt;
use std::path::{Path, PathBuf};

/// An existing partition on a candidate disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionInfo {
    /// The partition device path.
    pub path: PathBuf,
    /// The partition size in bytes.
    pub size_bytes: u64,
    /// The filesystem the preflight found, if any.
    pub filesystem: Option<String>,
}

/// One candidate disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskInfo {
    /// The whole-disk device path.
    pub path: PathBuf,
    /// The disk model.
    pub model: String,
    /// The disk serial number.
    pub serial: String,
    /// The disk size in bytes.
    pub size_bytes: u64,
    /// Partitions that already exist on the disk.
    pub partitions: Vec<PartitionInfo>,
}

/// The facts gathered before an install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preflight {
    /// The host name this preflight was gathered for.
    pub host: String,
    /// The operating system of the installer, e.g. `NixOS`.
    pub os: String,
    /// The architecture, e.g. `x86_64-linux`.
    pub arch: String,
    /// The candidate disks.
    pub disks: Vec<DiskInfo>,
    /// The destructive actions the install would perform.
    pub dangerous_actions: Vec<String>,
}

impl Preflight {
    /// The disk with exactly this path.
    pub fn disk(&self, path: &Path) -> Option<&DiskInfo> {
        self.disks.iter().find(|disk| disk.path == path)
    }

    /// The listed disk paths.
    pub fn disk_paths(&self) -> Vec<PathBuf> {
        self.disks.iter().map(|disk| disk.path.clone()).collect()
    }

    /// Check a typed confirmation against this preflight.
    ///
    /// The host name and the disk path must match exactly. The check does not
    /// touch the filesystem.
    pub fn confirm(&self, confirmation: &Confirmation) -> Result<&DiskInfo, PreflightError> {
        if confirmation.host != self.host {
            return Err(PreflightError::HostMismatch {
                expected: self.host.clone(),
                typed: confirmation.host.clone(),
            });
        }
        self.disk(&confirmation.disk)
            .ok_or_else(|| PreflightError::DiskMismatch {
                typed: confirmation.disk.clone(),
                available: self.disk_paths(),
            })
    }
}

/// The exact host name and target disk path the operator typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirmation {
    /// The typed host name.
    pub host: String,
    /// The typed target disk path.
    pub disk: PathBuf,
}

impl Confirmation {
    /// A typed confirmation.
    pub fn new(host: impl Into<String>, disk: impl Into<PathBuf>) -> Self {
        Confirmation {
            host: host.into(),
            disk: disk.into(),
        }
    }
}

/// What an accepted [`plan_install`] will do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallPlan {
    /// The confirmed host.
    pub host: String,
    /// The confirmed target disk.
    pub disk: DiskInfo,
    /// The destructive actions the install will perform.
    pub dangerous_actions: Vec<String>,
}

/// Plan an install for `host` on `disk`.
///
/// Refuses a host that differs from the preflight and a disk path that the
/// preflight did not list.
pub fn plan_install(
    preflight: &Preflight,
    host: &str,
    disk: &Path,
) -> Result<InstallPlan, PreflightError> {
    if host != preflight.host {
        return Err(PreflightError::HostMismatch {
            expected: preflight.host.clone(),
            typed: host.to_string(),
        });
    }
    let info = preflight
        .disk(disk)
        .ok_or_else(|| PreflightError::DiskMismatch {
            typed: disk.to_path_buf(),
            available: preflight.disk_paths(),
        })?;
    Ok(InstallPlan {
        host: host.to_string(),
        disk: info.clone(),
        dangerous_actions: preflight.dangerous_actions.clone(),
    })
}

/// One preflight or confirmation error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreflightError {
    /// The typed host does not equal the preflight host.
    HostMismatch { expected: String, typed: String },
    /// The typed disk is not one of the preflight disks.
    DiskMismatch {
        typed: PathBuf,
        available: Vec<PathBuf>,
    },
}

impl fmt::Display for PreflightError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PreflightError::HostMismatch { expected, typed } => write!(
                f,
                "the typed host name {typed:?} does not match {expected:?}; type the host name exactly"
            ),
            PreflightError::DiskMismatch { typed, available } => {
                write!(
                    f,
                    "the typed disk {} is not listed by the preflight",
                    typed.display()
                )?;
                match available.split_first() {
                    None => write!(f, "; it found no disks"),
                    Some((first, rest)) => {
                        write!(f, "; expected one of {first:?}")?;
                        for path in rest {
                            write!(f, ", {path:?}")?;
                        }
                        Ok(())
                    }
                }
            }
        }
    }
}

impl std::error::Error for PreflightError {}
