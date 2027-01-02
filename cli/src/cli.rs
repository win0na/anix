use clap::{Args, Parser, Subcommand, ValueEnum};

/// Command-line interface for anix.
#[derive(Debug, Parser)]
#[command(
    name = "anix",
    version,
    propagate_version = true,
    about = "Install and operate anix hosts",
    long_about = "anix installs, converts, configures, and operates NixOS-first anix hosts.\n\nGlobal flags may be placed before or after a subcommand."
)]
pub struct Cli {
    /// Emit machine-readable JSON where supported.
    #[arg(long, global = true)]
    pub json: bool,

    /// Assume yes for confirmation prompts.
    #[arg(long, global = true)]
    pub yes: bool,

    /// Preview changes without applying them.
    #[arg(long, global = true)]
    pub dry_run: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Install anix on a fresh machine.
    Install(InstallArgs),
    /// Convert an existing NixOS host to anix.
    Convert(RemoteArgs),
    /// Reinstall anix on an existing host.
    Reinstall(RemoteArgs),
    /// Rebuild and switch the current host configuration.
    Switch,
    /// Build and set the next boot generation without switching to it.
    Boot,
    /// Build and activate the configuration without changing the boot default.
    Test,
    /// Roll back to the previous system generation.
    Rollback,
    /// Update flake.lock inputs and switch the host.
    Update(UpdateArgs),
    /// Show host and installation status.
    Status,
    /// Check host health and anix prerequisites.
    Doctor,
    /// Manage host profiles.
    Profile {
        #[command(subcommand)]
        command: ProfileCommand,
    },
    /// Manage host features.
    Feature {
        #[command(subcommand)]
        command: FeatureCommand,
    },
    /// Manage host secrets.
    Secrets {
        #[command(subcommand)]
        command: SecretsCommand,
    },
    /// Manage desktop integration.
    Desktop {
        #[command(subcommand)]
        command: DesktopCommand,
    },
    /// Hardware helpers.
    Hardware {
        #[command(subcommand)]
        command: HardwareCommand,
    },
    /// Build and serve netboot artifacts.
    Netboot {
        #[command(subcommand)]
        command: NetbootCommand,
    },
    /// Build installer media and installer configuration.
    Installer {
        #[command(subcommand)]
        command: InstallerCommand,
    },
    /// Windows and WSL interop helpers.
    Windows {
        #[command(subcommand)]
        command: WindowsCommand,
    },
    /// Generate shell completions.
    Completions(CompletionsArgs),
}

#[derive(Debug, Args)]
pub struct InstallArgs {
    /// Run the installation on a remote host over SSH.
    #[arg(long)]
    pub remote: bool,
}

#[derive(Debug, Args)]
pub struct RemoteArgs {
    /// Run the operation on a remote host over SSH.
    #[arg(long)]
    pub remote: bool,
}

#[derive(Debug, Args)]
pub struct UpdateArgs {
    /// Update flake.lock without switching the host configuration.
    #[arg(long)]
    pub no_switch: bool,
}

#[derive(Debug, Subcommand)]
pub enum ProfileCommand {
    /// List configured profiles.
    List,
    /// Add a profile to the current host.
    Add {
        /// Profile name.
        #[arg(value_name = "NAME")]
        name: String,
    },
    /// Remove a profile from the current host.
    Remove {
        /// Profile name.
        #[arg(value_name = "NAME")]
        name: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum FeatureCommand {
    /// List configured features.
    List,
    /// Enable a feature on the current host.
    Enable {
        /// Feature name.
        #[arg(value_name = "NAME")]
        name: String,
    },
    /// Disable a feature on the current host.
    Disable {
        /// Feature name.
        #[arg(value_name = "NAME")]
        name: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum SecretsCommand {
    /// Initialize the host secrets store.
    Init,
    /// Edit encrypted host secrets.
    Edit,
    /// Register a host age recipient.
    AddHost {
        /// Host recipient name.
        #[arg(value_name = "HOST")]
        host: String,
    },
    /// Remove a host age recipient.
    RemoveHost {
        /// Host recipient name.
        #[arg(value_name = "HOST")]
        host: String,
    },
    /// Rotate host secrets.
    Rotate,
    /// Provision or rotate the recovery key.
    Recovery(RecoveryArgs),
    /// Diagnose secrets configuration.
    Doctor,
    /// Manage initrd recovery boot credentials.
    Initrd {
        #[command(subcommand)]
        action: Option<InitrdAction>,
    },
}

#[derive(Debug, Args)]
pub struct RecoveryArgs {
    /// Also write the recovery key to PATH with mode 0600.
    #[arg(long, value_name = "PATH")]
    pub recovery_out: Option<String>,
    /// Overwrite an existing recovery key or output file (requires confirmation unless --yes).
    #[arg(long)]
    pub force: bool,
}

#[derive(Debug, Subcommand)]
pub enum InitrdAction {
    /// Provision initrd recovery credentials.
    Init,
    /// Rotate initrd recovery credentials.
    Rotate,
    /// Remove initrd recovery credentials.
    Remove,
    /// Show initrd recovery credential status.
    Status,
}

#[derive(Debug, Subcommand)]
pub enum DesktopCommand {
    /// Show desktop integration status.
    Status,
    /// Manage the web console.
    Web,
    /// Pair a desktop client.
    Pair,
    /// Manage the web console password.
    Password(DesktopPasswordArgs),
}

#[derive(Debug, Args)]
pub struct DesktopPasswordArgs {
    /// Rotate the existing password instead of viewing or setting it.
    #[arg(long)]
    pub rotate: bool,
}

#[derive(Debug, Subcommand)]
pub enum HardwareCommand {
    /// Detect host hardware and available features.
    Detect,
}

#[derive(Debug, Subcommand)]
pub enum NetbootCommand {
    /// Build secret-free netboot kernel/initrd artifacts.
    Build,
    /// Serve netboot artifacts on the network.
    Serve,
}

#[derive(Debug, Subcommand)]
pub enum InstallerCommand {
    /// Build USB or ISO installer media.
    Media,
    /// Write or inspect installer configuration.
    Config,
}

#[derive(Debug, Subcommand)]
pub enum WindowsCommand {
    /// Show Windows and WSL interop status.
    Status,
    /// Manage Windows firewall rules.
    Firewall,
    /// Configure WSL interop.
    Interop,
    /// Manage the Windows-side sshd helper.
    Tsshd,
    /// Show or configure Tailscale for Windows interop.
    Tailscale,
    /// Manage WSL keepalive.
    Keepalive,
    /// Stage Windows-side bare-metal installation files.
    Stage,
}

#[derive(Debug, Args)]
pub struct CompletionsArgs {
    /// Shell to generate completions for.
    #[arg(value_enum, value_name = "SHELL")]
    pub shell: Shell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Shell {
    Bash,
    Zsh,
    Fish,
    Powershell,
    Elvish,
}

impl Command {
    /// Human-readable command path used in diagnostics and not-implemented errors.
    pub fn label(&self) -> String {
        match self {
            Command::Install(_) => "install".to_string(),
            Command::Convert(_) => "convert".to_string(),
            Command::Reinstall(_) => "reinstall".to_string(),
            Command::Switch => "switch".to_string(),
            Command::Boot => "boot".to_string(),
            Command::Test => "test".to_string(),
            Command::Rollback => "rollback".to_string(),
            Command::Update(_) => "update".to_string(),
            Command::Status => "status".to_string(),
            Command::Doctor => "doctor".to_string(),
            Command::Profile { command } => format!("profile {}", command.label()),
            Command::Feature { command } => format!("feature {}", command.label()),
            Command::Secrets { command } => format!("secrets {}", command.label()),
            Command::Desktop { command } => format!("desktop {}", command.label()),
            Command::Hardware { command } => format!("hardware {}", command.label()),
            Command::Netboot { command } => format!("netboot {}", command.label()),
            Command::Installer { command } => format!("installer {}", command.label()),
            Command::Windows { command } => format!("windows {}", command.label()),
            Command::Completions(_) => "completions".to_string(),
        }
    }
}

impl ProfileCommand {
    fn label(&self) -> &'static str {
        match self {
            ProfileCommand::List => "list",
            ProfileCommand::Add { .. } => "add",
            ProfileCommand::Remove { .. } => "remove",
        }
    }
}

impl FeatureCommand {
    fn label(&self) -> &'static str {
        match self {
            FeatureCommand::List => "list",
            FeatureCommand::Enable { .. } => "enable",
            FeatureCommand::Disable { .. } => "disable",
        }
    }
}

impl SecretsCommand {
    fn label(&self) -> String {
        match self {
            SecretsCommand::Init => "init".to_string(),
            SecretsCommand::Edit => "edit".to_string(),
            SecretsCommand::AddHost { .. } => "add-host".to_string(),
            SecretsCommand::RemoveHost { .. } => "remove-host".to_string(),
            SecretsCommand::Rotate => "rotate".to_string(),
            SecretsCommand::Recovery(_) => "recovery".to_string(),
            SecretsCommand::Doctor => "doctor".to_string(),
            SecretsCommand::Initrd { action } => match action {
                Some(action) => format!("initrd {}", action.label()),
                None => "initrd".to_string(),
            },
        }
    }
}

impl InitrdAction {
    fn label(&self) -> &'static str {
        match self {
            InitrdAction::Init => "init",
            InitrdAction::Rotate => "rotate",
            InitrdAction::Remove => "remove",
            InitrdAction::Status => "status",
        }
    }
}

impl DesktopCommand {
    fn label(&self) -> &'static str {
        match self {
            DesktopCommand::Status => "status",
            DesktopCommand::Web => "web",
            DesktopCommand::Pair => "pair",
            DesktopCommand::Password(_) => "password",
        }
    }
}

impl HardwareCommand {
    fn label(&self) -> &'static str {
        match self {
            HardwareCommand::Detect => "detect",
        }
    }
}

impl NetbootCommand {
    fn label(&self) -> &'static str {
        match self {
            NetbootCommand::Build => "build",
            NetbootCommand::Serve => "serve",
        }
    }
}

impl InstallerCommand {
    fn label(&self) -> &'static str {
        match self {
            InstallerCommand::Media => "media",
            InstallerCommand::Config => "config",
        }
    }
}

impl WindowsCommand {
    fn label(&self) -> &'static str {
        match self {
            WindowsCommand::Status => "status",
            WindowsCommand::Firewall => "firewall",
            WindowsCommand::Interop => "interop",
            WindowsCommand::Tsshd => "tsshd",
            WindowsCommand::Tailscale => "tailscale",
            WindowsCommand::Keepalive => "keepalive",
            WindowsCommand::Stage => "stage",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::error::ErrorKind;
    use clap::Parser;

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_from(args).unwrap_or_else(|err| panic!("failed to parse {args:?}: {err}"))
    }

    #[test]
    fn global_flags_default_to_false() {
        let cli = parse(&["anix", "status"]);
        assert!(!cli.json);
        assert!(!cli.yes);
        assert!(!cli.dry_run);
        assert!(matches!(cli.command, Command::Status));
    }

    #[test]
    fn global_flags_before_subcommand() {
        let cli = parse(&["anix", "--json", "--yes", "--dry-run", "status"]);
        assert!(cli.json);
        assert!(cli.yes);
        assert!(cli.dry_run);
        assert!(matches!(cli.command, Command::Status));
    }

    #[test]
    fn global_flags_after_subcommand() {
        let cli = parse(&["anix", "doctor", "--json", "--yes", "--dry-run"]);
        assert!(cli.json);
        assert!(cli.yes);
        assert!(cli.dry_run);
        assert!(matches!(cli.command, Command::Doctor));
    }

    #[test]
    fn version_flag_is_displayed_globally() {
        for args in [
            vec!["anix", "--version"],
            vec!["anix", "status", "--version"],
        ] {
            let err = Cli::try_parse_from(args.clone()).expect_err("version should exit early");
            assert_eq!(err.kind(), ErrorKind::DisplayVersion, "for {args:?}");
            assert!(err.to_string().contains(env!("CARGO_PKG_VERSION")));
        }
    }

    #[test]
    fn help_is_displayed() {
        let err = Cli::try_parse_from(["anix", "--help"]).expect_err("help should exit early");
        assert_eq!(err.kind(), ErrorKind::DisplayHelp);
        let help = err.to_string();
        for command in [
            "install",
            "convert",
            "reinstall",
            "switch",
            "boot",
            "test",
            "rollback",
            "update",
            "status",
            "doctor",
            "profile",
            "feature",
            "secrets",
            "desktop",
            "hardware",
            "netboot",
            "installer",
            "windows",
            "completions",
        ] {
            assert!(help.contains(command), "help missing {command}");
        }
    }

    #[test]
    fn planned_command_tree_parses() {
        let cases: &[&[&str]] = &[
            &["install"],
            &["install", "--remote"],
            &["convert"],
            &["convert", "--remote"],
            &["reinstall"],
            &["reinstall", "--remote"],
            &["switch"],
            &["boot"],
            &["test"],
            &["rollback"],
            &["update"],
            &["update", "--no-switch"],
            &["status"],
            &["doctor"],
            &["profile", "list"],
            &["profile", "add", "desktop"],
            &["profile", "remove", "desktop"],
            &["feature", "list"],
            &["feature", "enable", "gaming"],
            &["feature", "disable", "gaming"],
            &["secrets", "init"],
            &["secrets", "edit"],
            &["secrets", "add-host", "laptop"],
            &["secrets", "remove-host", "laptop"],
            &["secrets", "rotate"],
            &["secrets", "recovery"],
            &["secrets", "recovery", "--recovery-out", "/tmp/recovery.key"],
            &["secrets", "recovery", "--force"],
            &["secrets", "doctor"],
            &["secrets", "initrd"],
            &["secrets", "initrd", "init"],
            &["secrets", "initrd", "rotate"],
            &["secrets", "initrd", "remove"],
            &["secrets", "initrd", "status"],
            &["desktop", "status"],
            &["desktop", "web"],
            &["desktop", "pair"],
            &["desktop", "password"],
            &["desktop", "password", "--rotate"],
            &["hardware", "detect"],
            &["netboot", "build"],
            &["netboot", "serve"],
            &["installer", "media"],
            &["installer", "config"],
            &["windows", "status"],
            &["windows", "firewall"],
            &["windows", "interop"],
            &["windows", "tsshd"],
            &["windows", "tailscale"],
            &["windows", "keepalive"],
            &["windows", "stage"],
            &["completions", "bash"],
            &["completions", "zsh"],
            &["completions", "fish"],
            &["completions", "powershell"],
            &["completions", "elvish"],
        ];
        for case in cases {
            let mut args = vec!["anix"];
            args.extend_from_slice(case);
            Cli::try_parse_from(args).unwrap_or_else(|err| panic!("failed {case:?}: {err}"));
        }
    }

    #[test]
    fn old_migrate_command_is_rejected() {
        let err = Cli::try_parse_from(["anix", "migrate"]).expect_err("migrate must not exist");
        assert_eq!(err.kind(), ErrorKind::InvalidSubcommand);
    }

    #[test]
    fn labels_are_stable() {
        let cli = parse(&["anix", "secrets", "initrd", "rotate"]);
        assert_eq!(cli.command.label(), "secrets initrd rotate");
        let cli = parse(&["anix", "desktop", "password", "--rotate"]);
        assert_eq!(cli.command.label(), "desktop password");
    }
}
