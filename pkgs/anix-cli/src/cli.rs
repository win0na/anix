use clap::{Args, Parser, Subcommand, ValueEnum};

/// Install and operate the anix hosts.
#[derive(Debug, Parser)]
#[command(name = "anix", version, about, long_about = None, disable_help_subcommand = true)]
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
    /// Print help, or the command reference as Markdown.
    Help(HelpArgs),
    /// Install or update this host.
    Install(InstallArgs),
    /// Prepare the Mac over SSH and start its first switch.
    Mac(MacArgs),
    /// Migrate Ubuntu WSL to NixOS-WSL.
    Migrate,
    /// Read and write Apple Passwords through apw.
    Apw(crate::apw::Args),
    /// Herdr shortcuts, IDE layout, and plugins.
    Herdr(crate::editor::HerdrArgs),
    /// Open files in a Mac editor.
    Ttt(crate::editor::TttArgs),
    /// Check this machine and report what is missing.
    Doctor(DoctorArgs),
    /// Check Windows interop and elevation, and print the fix (WSL).
    Interop(InteropArgs),
    /// Rebuild a host.
    Rebuild(RebuildArgs),
    /// Mount the anix project root over NFS (macOS).
    MountSrc,
    /// Move home directories under the shared project root.
    Projects(ProjectsArgs),
    /// Build the CLI and push it to the binary cache.
    Cache(CacheArgs),
    /// Build and install an iOS app on the Mac.
    Ios(crate::commands::IosArgs),
}

#[derive(Debug, Args)]
pub struct InteropArgs {
    /// Write the `[interop]` block, or restart the distro under gsudo when the
    /// Windows token is not elevated.
    #[arg(long)]
    pub fix: bool,
}

#[derive(Debug, Args)]
pub struct InstallArgs {
    /// Import NixOS beside Ubuntu without exporting Ubuntu first.
    ///
    /// Only meaningful inside Ubuntu WSL. `scripts/install` sets it, because
    /// the export needs about twice the size of the distro in free space.
    #[arg(long)]
    pub fresh: bool,

    /// Skip preparing the Mac after the switch.
    #[arg(long)]
    pub no_mac: bool,
}

#[derive(Debug, Args)]
pub struct CacheArgs {
    #[command(subcommand)]
    pub command: CacheCommand,
}

#[derive(Debug, Subcommand)]
pub enum CacheCommand {
    /// Build this system's CLI and push it to the cache.
    Push,
}

#[derive(Debug, Args)]
pub struct MacArgs {
    #[command(subcommand)]
    pub command: Option<MacCommand>,

    /// Prepare the Mac and add its host key, then stop before the first switch.
    #[arg(long)]
    pub no_first_switch: bool,

    /// Disable FileVault without prompting.
    #[arg(long)]
    pub disable_filevault: bool,
}

#[derive(Debug, Subcommand)]
pub enum MacCommand {
    /// Inspect or toggle Screen Sharing on the Mac.
    ScreenSharing(ScreenSharingArgs),
}

#[derive(Debug, Args)]
pub struct ScreenSharingArgs {
    /// Enable Screen Sharing.
    #[arg(long, conflicts_with = "disable")]
    pub enable: bool,

    /// Stop and disable Screen Sharing.
    #[arg(long)]
    pub disable: bool,
}

#[derive(Debug, Args)]
pub struct HelpArgs {
    /// Print the command reference that docs/reference.md embeds.
    #[arg(long)]
    pub markdown: bool,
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
