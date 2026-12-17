use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

/// Install and operate the anix hosts.
#[derive(Debug, Parser)]
#[command(name = "anix", version, about, long_about = None, disable_help_subcommand = true)]
pub struct Cli {
    /// Config checkout to read or update.
    #[arg(
        long,
        global = true,
        value_name = "DIR",
        long_help = "Config checkout to read or update.\n\nANIX_CONFIG_DIR sets the same value when the flag is absent; the flag wins. The default is ~/.config/anix-config."
    )]
    pub config_dir: Option<PathBuf>,

    /// Accept defaults and never prompt.
    #[arg(long, global = true)]
    pub yes: bool,

    /// Print the plan without changing anything.
    #[arg(long, global = true)]
    pub dry_run: bool,

    /// Reduce narration. Repeat to hide warnings too.
    #[arg(
        short = 'q',
        long,
        global = true,
        action = clap::ArgAction::Count,
        long_help = "Reduce narration. Repeat to hide warnings too.\n\nANIX_QUIET sets the same count when the flag is absent. Quiet wins when both quiet and verbose are set."
    )]
    pub quiet: u8,

    /// Add detail.
    #[arg(
        short = 'v',
        long,
        global = true,
        action = clap::ArgAction::Count,
        long_help = "Add detail.\n\nThe flag is still a count for compatibility, but levels above one add no detail. ANIX_VERBOSE sets the count when the flag is absent. Quiet wins when both quiet and verbose are set."
    )]
    pub verbose: u8,

    /// Disable spinners and rom.
    #[arg(long, global = true)]
    pub no_progress: bool,

    /// Print machine-readable JSON on stdout (doctor, dev, ios, tailscale
    /// status, rex status, rex ide, rea status, rebuild); other commands
    /// reject it.
    #[arg(long, global = true)]
    pub json: bool,

    /// When to color output.
    #[arg(long, global = true, value_enum, default_value = "auto")]
    pub color: ColorWhen,

    #[command(subcommand)]
    pub command: Command,
}

/// The `--color` values, with `auto` following the usual tty and environment
/// rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ColorWhen {
    Auto,
    Always,
    Never,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Print the version.
    Version,
    /// Print help, or the command reference as Markdown.
    Help(HelpArgs),
    /// Install or update this host.
    Install(InstallArgs),
    /// Prepare the Mac over SSH and start its first switch (run on anix).
    Mac(MacArgs),
    /// Read and write Apple Passwords through apw (Linux; macOS stub).
    Apw(crate::apw::Args),
    /// Herdr shortcuts, IDE layout, and plugins.
    Herdr(crate::editor::HerdrArgs),
    /// Open files in ttt, forwarding inside a Linux Rex pane.
    Ttt(crate::editor::TttArgs),
    /// Check this machine and report what is missing.
    Doctor(DoctorArgs),
    /// Report or change host Tailscale.
    Tailscale(crate::tailscale::Args),
    /// Operate the Rex server.
    Rex(crate::rex::Args),
    /// Set up REA and inspect reverse-engineering tools.
    Rea(crate::rea::Args),
    /// Store the Apify API token in sops.
    Apify(crate::apify::Args),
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
    /// Run the local gate and GitHub Actions helpers.
    Dev(crate::dev::DevArgs),
    /// Manage iOS devices, apps, and the config repository.
    Ios(crate::ios::IosArgs),
}

#[derive(Debug, Args)]
pub struct InteropArgs {
    /// Restart the distro under gsudo when the Windows token is not elevated,
    /// or print the manual [interop] steps.
    #[arg(long)]
    pub fix: bool,
}

#[derive(Debug, Args)]
pub struct InstallArgs {
    /// Skip preparing the Mac after the switch.
    #[arg(long)]
    pub no_mac: bool,

    /// Keep FileVault on. The default disables it so auto-login can work.
    #[arg(long)]
    pub keep_filevault: bool,

    /// Set Tailscale and Rex off; enable them after the host boots.
    #[arg(long, conflicts_with = "tailscale")]
    pub minimal: bool,

    /// Enable host Tailscale. A fresh install also enables Rex.
    #[arg(long, conflicts_with = "no_tailscale")]
    pub tailscale: bool,

    /// Leave host Tailscale and Rex off (CI/scratch only; implies --no-mac).
    #[arg(long)]
    pub no_tailscale: bool,

    /// Provision the first non-root user in a fresh NixOS-WSL image (root only).
    #[arg(long, value_name = "NAME")]
    pub provision_user: Option<String>,

    /// Host to install, declared in the config repository's inventory.
    #[arg(long, value_name = "NAME")]
    pub host: Option<String>,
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

    /// Mac host name, overriding ANIX_HOST and macHost.
    #[arg(long, value_name = "NAME")]
    pub host: Option<String>,

    /// Prepare the Mac and add its host key, then stop before the first switch.
    #[arg(long)]
    pub no_first_switch: bool,

    /// Keep FileVault on. The default disables it so auto-login can work.
    #[arg(long)]
    pub keep_filevault: bool,

    /// Set Tailscale and Rex off; enable them after the host boots.
    #[arg(long)]
    pub minimal: bool,
}

#[derive(Debug, Subcommand)]
pub enum MacCommand {
    /// Inspect or toggle Screen Sharing on the Mac (run on anix).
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

    /// Mac host name, overriding ANIX_HOST and macHost.
    #[arg(long, value_name = "NAME")]
    pub host: Option<String>,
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

    /// Host to rebuild, overriding the positional host and ANIX_HOST.
    #[arg(long = "host", value_name = "NAME")]
    pub host_name: Option<String>,

    /// Update every flake input, then rebuild the host.
    #[arg(long)]
    pub update: bool,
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

    /// Host name to inspect, overriding the positional host and ANIX_HOST.
    #[arg(long = "host", value_name = "NAME")]
    pub host_name: Option<String>,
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
