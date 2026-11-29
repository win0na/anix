use clap::{Args, Parser, Subcommand, ValueEnum};

/// Install and operate the anix hosts.
#[derive(Debug, Parser)]
#[command(name = "anix", version, about, long_about = None)]
pub struct Cli {
    /// Accept defaults and never prompt.
    #[arg(long, global = true)]
    pub yes: bool,

    /// Print the plan without changing anything.
    #[arg(long, global = true)]
    pub dry_run: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Print the version.
    Version,
    /// Install or update this host.
    Install,
    /// Migrate Ubuntu WSL to NixOS-WSL.
    Migrate,
    /// Check this machine and report what is missing.
    Doctor(DoctorArgs),
    /// Rebuild a host.
    Rebuild(RebuildArgs),
    /// Mount the anix project root over NFS (macOS).
    MountSrc,
    /// Move home directories under the shared project root.
    Projects(ProjectsArgs),
    /// Build and install an iOS app on the Mac.
    Ios(crate::commands::IosArgs),
}

#[derive(Debug, Args)]
pub struct RebuildArgs {
    /// Host to rebuild: anix or amac. Defaults to this machine.
    pub host: Option<String>,
}

#[derive(Debug, Args)]
pub struct ProjectsArgs {
    /// Directory names under $HOME to move. Without them, list candidates.
    pub names: Vec<String>,
}

#[derive(Debug, Args)]
pub struct DoctorArgs {
    /// Machine to inspect. Defaults to the detected machine.
    #[arg(value_enum)]
    pub host: Option<Host>,

    /// Print machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Host {
    /// The NixOS-WSL machine.
    Anix,
    /// The macOS machine.
    Amac,
}

impl Host {
    pub fn name(self) -> &'static str {
        match self {
            Host::Anix => "anix",
            Host::Amac => "amac",
        }
    }
}
