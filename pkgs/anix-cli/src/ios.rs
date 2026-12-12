use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use clap::Subcommand;
use serde_json::{json, Value};

use crate::proc::{self, Mode};
use crate::ui::{Ran, Ui};

const DEFAULT_TIMEOUT: f64 = 1800.0;

#[derive(Debug, clap::Args)]
pub struct IosArgs {
    /// Project directory. Defaults to the nearest iOS project above this one.
    #[arg(long, value_name = "DIR", global = true)]
    pub project: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Install the simulator engine and the Mac-free Apple toolchain.
    Setup(SetupArgs),
    /// Check the toolchain, the simulator, and the project.
    Doctor,
    /// Build the app for a simulator.
    Build(BuildArgs),
    /// Run the tests on a simulator.
    Test(BuildArgs),
    /// Build, install, and launch the app on a simulator.
    Run(RunArgs),
    /// List simulator devices.
    Devices,
    /// Boot a simulator and wait for its home screen.
    Boot(BootArgs),
    /// Stop a simulator.
    Stop(DeviceArgs),
    /// Capture a simulator screenshot.
    Shot(ShotArgs),
}

#[derive(Debug, clap::Args)]
pub struct SetupArgs {
    /// Toolchain component to install.
    #[arg(default_value = "all")]
    pub step: String,

    /// Path to a local Xcode.xip for the iOS SDK.
    #[arg(long, value_name = "PATH")]
    pub xip: Option<PathBuf>,
}

#[derive(Debug, clap::Args, Clone)]
pub struct BuildArgs {
    /// Simulator device name, such as ipad-pro-m5.
    #[arg(long, value_name = "NAME")]
    pub device: Option<String>,

    /// Xcode scheme. Required on macOS; simbox derives it on Linux.
    #[arg(long, value_name = "NAME")]
    pub scheme: Option<String>,

    /// Build in the Release configuration.
    #[arg(long)]
    pub release: bool,

    /// Seconds before the step is abandoned.
    #[arg(long, value_name = "SECONDS", default_value_t = DEFAULT_TIMEOUT)]
    pub timeout: f64,
}

#[derive(Debug, clap::Args)]
pub struct RunArgs {
    #[command(flatten)]
    pub build: BuildArgs,

    /// Boot the simulator first if it is stopped.
    #[arg(long)]
    pub start: bool,

    /// Reuse the last build instead of rebuilding.
    #[arg(long)]
    pub no_build: bool,
}

#[derive(Debug, clap::Args)]
pub struct BootArgs {
    /// Simulator device name.
    pub device: String,

    /// Seconds before the step is abandoned.
    #[arg(long, value_name = "SECONDS", default_value_t = 180.0)]
    pub timeout: f64,
}

#[derive(Debug, clap::Args)]
pub struct DeviceArgs {
    /// Simulator device name.
    pub device: String,
}

#[derive(Debug, clap::Args)]
pub struct ShotArgs {
    /// Simulator device name.
    pub device: String,

    /// Output PNG path.
    #[arg(long, value_name = "PATH")]
    pub out: PathBuf,

    /// Integer scale divisor.
    #[arg(long)]
    pub scale: Option<u8>,
}

/// The project layout found on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectKind {
    XcodeGen,
    XcodeProject,
    Workspace,
    SwiftPackage,
}

impl ProjectKind {
    pub fn label(self) -> &'static str {
        match self {
            ProjectKind::XcodeGen => "xcodegen",
            ProjectKind::XcodeProject => "xcodeproj",
            ProjectKind::Workspace => "xcworkspace",
            ProjectKind::SwiftPackage => "swiftpm",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundProject {
    pub root: PathBuf,
    pub kind: ProjectKind,
}

pub fn run(ui: &Ui, args: IosArgs) -> Result<u8> {
    if let Command::Setup(options) = &args.command {
        return setup(ui, options);
    }
    let project = resolve_project(args.project.as_deref())?;

    if matches!(args.command, Command::Doctor) {
        return doctor(ui, project.as_ref());
    }
    let project = project
        .context("no iOS project above this directory; run from the project or pass --project")?;

    match args.command {
        Command::Setup(options) => setup(ui, &options),
        Command::Doctor => unreachable!("doctor returns before the project is required"),
        Command::Build(options) => build(ui, &project, &options),
        Command::Test(options) => test(ui, &project, &options),
        Command::Run(options) => run_app(ui, &project, &options),
        Command::Devices => devices(ui),
        Command::Boot(options) => boot(ui, &options),
        Command::Stop(options) => stop(ui, &options),
        Command::Shot(options) => shot(ui, &options),
    }
}

fn resolve_project(path: Option<&Path>) -> Result<Option<FoundProject>> {
    match path {
        Some(path) => {
            let root = path
                .canonicalize()
                .with_context(|| format!("project directory not found: {}", path.display()))?;
            detected(&root).map(Some).with_context(|| {
                format!(
                    "no project.yml, .xcworkspace, .xcodeproj, or Package.swift in {}",
                    root.display()
                )
            })
        }
        None => {
            let cwd = env::current_dir()?;
            Ok(detect_project(&cwd))
        }
    }
}

fn setup(ui: &Ui, options: &SetupArgs) -> Result<u8> {
    if cfg!(target_os = "macos") {
        bail!("simbox runs on Linux; on macOS use Xcode and xcodebuild directly");
    }
    require(ui, "simbox")?;
    let engine = vec![
        "engine".to_string(),
        "install".to_string(),
        "--backend".to_string(),
        "x86sim".to_string(),
    ];
    let ran = ui.run("simbox", &engine)?;
    if !ran.ok() {
        ui.fail("the x86sim engine install failed");
        return Ok(1);
    }
    let step = setup_args(&options.step, options.xip.as_deref());
    let ran = ui.run("simbox", &step)?;
    if !ran.ok() {
        ui.fail("the Apple toolchain setup failed");
        return Ok(1);
    }
    ui.summary("iOS toolchain ready");
    Ok(0)
}

fn doctor(ui: &Ui, project: Option<&FoundProject>) -> Result<u8> {
    let platform = if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    };
    let mut checks = vec![match project {
        Some(project) => Check::new(
            "project",
            true,
            format!("{} ({})", project.root.display(), project.kind.label()),
        ),
        None => Check::optional("project", "no iOS project above this directory"),
    }];

    if cfg!(target_os = "macos") {
        checks.push(probe("xcodebuild", &["-version"]));
        checks.push(probe("xcrun", &["simctl", "list", "runtimes"]));
    } else {
        let simbox = locate("simbox");
        match &simbox {
            Ok(path) => checks.push(Check::new("simbox", true, path.display().to_string())),
            Err(error) => checks.push(Check::new("simbox", false, error.to_string())),
        }
        if simbox.is_ok() {
            let mut engine = probe("simbox", &["engine", "status", "--backend", "x86sim"]);
            engine.name = "engine".to_string();
            if engine.detail.contains("not installed") {
                engine.ok = false;
            }
            checks.push(engine);
            checks.push(toolchain_check());
        }
    }

    let ok = checks.iter().filter(|check| check.required).all(|check| check.ok);
    if ui.json {
        let document = json!({
            "ok": ok,
            "platform": platform,
            "project": project.map(|project| project.root.display().to_string()),
            "kind": project.map(|project| project.kind.label()),
            "checks": checks.iter().map(Check::document).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string(&document)?);
    } else {
        ui.key_values(
            &checks
                .iter()
                .map(|check| {
                    (
                        check.name.as_str(),
                        format!(
                            "{} {}",
                            if !check.required {
                                "warn"
                            } else if check.ok {
                                "ok  "
                            } else {
                                "fail"
                            },
                            check.detail
                        ),
                    )
                })
                .collect::<Vec<_>>(),
        );
        if ok {
            ui.summary("iOS toolchain ready");
        } else {
            ui.fail("the iOS toolchain is not ready; run anix ios setup");
        }
    }
    Ok(if ok { 0 } else { 1 })
}

fn build(ui: &Ui, project: &FoundProject, options: &BuildArgs) -> Result<u8> {
    if cfg!(target_os = "macos") {
        let mut args = xcode_common(project, options)?;
        args.push("build".to_string());
        return finish(ui, &args, "the iOS build");
    }
    require(ui, "simbox")?;
    finish(ui, &build_args(&project.root, options), "the iOS build")
}

fn test(ui: &Ui, project: &FoundProject, options: &BuildArgs) -> Result<u8> {
    if cfg!(target_os = "macos") {
        let mut args = xcode_common(project, options)?;
        args.push("test".to_string());
        return finish(ui, &args, "the iOS tests");
    }
    require(ui, "simbox")?;
    finish(ui, &test_args(&project.root, options), "the iOS tests")
}

fn run_app(ui: &Ui, project: &FoundProject, options: &RunArgs) -> Result<u8> {
    if cfg!(target_os = "macos") {
        return mac_run(ui, project, options);
    }
    require(ui, "simbox")?;
    finish(ui, &run_args(&project.root, options), "the iOS run")
}

fn devices(ui: &Ui) -> Result<u8> {
    if cfg!(target_os = "macos") {
        return finish(
            ui,
            &[
                "xcrun".to_string(),
                "simctl".to_string(),
                "list".to_string(),
                "devices".to_string(),
                "available".to_string(),
            ],
            "the device list",
        );
    }
    require(ui, "simbox")?;
    if ui.json && !ui.dry_run {
        let output = proc::run("simbox", &["native", "devices", "--json"], Mode::Capture)?;
        if output.success() {
            print!("{}", output.stdout);
            return Ok(0);
        }
        ui.fail("the device list failed");
        eprint!("{}", output.stderr);
        return Ok(1);
    }
    finish(
        ui,
        &[
            "simbox".to_string(),
            "native".to_string(),
            "devices".to_string(),
        ],
        "the device list",
    )
}

fn boot(ui: &Ui, options: &BootArgs) -> Result<u8> {
    if cfg!(target_os = "macos") {
        let args = vec![
            "xcrun".to_string(),
            "simctl".to_string(),
            "boot".to_string(),
            options.device.clone(),
        ];
        return finish(ui, &args, "the simulator command");
    }
    require(ui, "simbox")?;
    let args = vec![
        "simbox".to_string(),
        "native".to_string(),
        "boot".to_string(),
        options.device.clone(),
        "--timeout".to_string(),
        options.timeout.to_string(),
    ];
    finish(ui, &args, "the simulator command")
}

fn stop(ui: &Ui, options: &DeviceArgs) -> Result<u8> {
    if cfg!(target_os = "macos") {
        let args = vec![
            "xcrun".to_string(),
            "simctl".to_string(),
            "shutdown".to_string(),
            options.device.clone(),
        ];
        return finish(ui, &args, "the simulator command");
    }
    require(ui, "simbox")?;
    let args = vec![
        "simbox".to_string(),
        "native".to_string(),
        "stop".to_string(),
        options.device.clone(),
    ];
    finish(ui, &args, "the simulator command")
}

fn shot(ui: &Ui, options: &ShotArgs) -> Result<u8> {
    if cfg!(target_os = "macos") {
        let args = vec![
            "xcrun".to_string(),
            "simctl".to_string(),
            "io".to_string(),
            options.device.clone(),
            "screenshot".to_string(),
            options.out.display().to_string(),
        ];
        return finish(ui, &args, "the screenshot");
    }
    require(ui, "simbox")?;
    let mut args = vec![
        "simbox".to_string(),
        "native".to_string(),
        "screenshot".to_string(),
        options.device.clone(),
        "--out".to_string(),
        options.out.display().to_string(),
    ];
    if let Some(scale) = options.scale {
        args.extend(["--scale".to_string(), scale.to_string()]);
    }
    finish(ui, &args, "the screenshot")
}

/// Run a command that is already fully spelled out and turn its status into an
/// exit code, printing the command's own diagnostics on failure.
fn finish(ui: &Ui, command: &[String], what: &str) -> Result<u8> {
    let (program, args) = command.split_first().context("empty command")?;
    let ran: Ran = ui.run(program, args)?;
    if ran.ok() {
        Ok(0)
    } else {
        ui.fail(what);
        Ok(1)
    }
}

fn mac_run(ui: &Ui, project: &FoundProject, options: &RunArgs) -> Result<u8> {
    let device = options
        .build
        .device
        .as_deref()
        .context("--device is required on macOS; run anix ios devices")?;

    if !options.no_build {
        let mut args = xcode_common(project, &options.build)?;
        args.push("build".to_string());
        if finish(ui, &args, "the iOS build")? != 0 {
            return Ok(1);
        }
    }

    let mut settings = xcode_common(project, &options.build)?;
    settings.extend(["-showBuildSettings".to_string(), "-json".to_string()]);
    let output = proc::run(
        &settings[0],
        &settings[1..].iter().map(String::as_str).collect::<Vec<_>>(),
        Mode::Capture,
    )?;
    if !output.success() {
        eprint!("{}", output.stderr);
        bail!("could not read the build settings");
    }
    let (app, bundle) = app_bundle(&output.stdout)?;

    let booted = ui.run("xcrun", &["simctl", "bootstatus", device, "-b"])?;
    if !booted.ok() {
        ui.fail("the simulator did not boot");
        return Ok(1);
    }
    let installed = ui.run("xcrun", &["simctl", "install", device, &app])?;
    if !installed.ok() {
        ui.fail("the app did not install");
        return Ok(1);
    }
    let launched = ui.run("xcrun", &["simctl", "launch", device, &bundle])?;
    if !launched.ok() {
        ui.fail("the app did not launch");
        return Ok(1);
    }
    ui.summary("app launched");
    Ok(0)
}

fn app_bundle(stdout: &str) -> Result<(String, String)> {
    let document: Value = serde_json::from_str(stdout).context("xcodebuild did not print JSON")?;
    let settings = document
        .as_array()
        .and_then(|targets| targets.first())
        .and_then(|target| target.get("buildSettings"))
        .context("xcodebuild printed no build settings")?;
    let field = |name: &str| -> Result<String> {
        settings
            .get(name)
            .and_then(Value::as_str)
            .map(str::to_string)
            .with_context(|| format!("build setting {name} is missing"))
    };
    let directory = field("TARGET_BUILD_DIR")?;
    let product = field("FULL_PRODUCT_NAME")?;
    let bundle = field("PRODUCT_BUNDLE_IDENTIFIER")?;
    Ok((format!("{directory}/{product}"), bundle))
}

fn xcode_common(project: &FoundProject, options: &BuildArgs) -> Result<Vec<String>> {
    let scheme = options
        .scheme
        .as_deref()
        .context("--scheme is required on macOS")?;
    let (flag, file) = if project.kind == ProjectKind::Workspace {
        ("-workspace", project_file(project)?)
    } else {
        ("-project", project_file(project)?)
    };
    let mut args = vec![
        "xcodebuild".to_string(),
        flag.to_string(),
        file.display().to_string(),
    ];
    args.extend([
        "-scheme".to_string(),
        scheme.to_string(),
        "-configuration".to_string(),
        configuration(options.release),
    ]);
    if let Some(device) = &options.device {
        args.extend([
            "-destination".to_string(),
            format!("platform=iOS Simulator,name={device}"),
        ]);
    } else {
        args.extend([
            "-destination".to_string(),
            "generic/platform=iOS Simulator".to_string(),
        ]);
    }
    Ok(args)
}

fn project_file(project: &FoundProject) -> Result<PathBuf> {
    if project.kind == ProjectKind::Workspace {
        return first_entry(&project.root, ".xcworkspace")
            .context("no .xcworkspace in the project");
    }
    let generated = first_entry(&project.root, ".xcodeproj");
    if let Some(path) = generated {
        return Ok(path);
    }
    if project.kind == ProjectKind::XcodeGen {
        let ran = proc::run(
            "xcodegen",
            &["generate", "--spec", "project.yml"],
            Mode::Inherit,
        )
        .context("xcodegen is not installed; run xcodegen generate yourself")?;
        if !ran.success() {
            bail!("xcodegen generate failed");
        }
        return first_entry(&project.root, ".xcodeproj")
            .context("xcodegen generated no .xcodeproj");
    }
    bail!("no .xcodeproj at the root of the project")
}

fn first_entry(root: &Path, suffix: &str) -> Option<PathBuf> {
    fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().ends_with(suffix))
                .unwrap_or(false)
        })
}

fn detected(root: &Path) -> Option<FoundProject> {
    detect_at(root)
}

fn detect_project(start: &Path) -> Option<FoundProject> {
    start.ancestors().find_map(detect_at)
}

fn detect_at(dir: &Path) -> Option<FoundProject> {
    let found = |kind| {
        Some(FoundProject {
            root: dir.to_path_buf(),
            kind,
        })
    };
    if dir.join("project.yml").is_file() {
        return found(ProjectKind::XcodeGen);
    }
    let mut workspace = false;
    let mut xcodeproj = false;
    let mut package = false;
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                workspace |= name.ends_with(".xcworkspace");
                xcodeproj |= name.ends_with(".xcodeproj");
            } else if path.file_name().is_some_and(|name| name == "Package.swift") {
                package = true;
            }
        }
    }
    if workspace {
        return found(ProjectKind::Workspace);
    }
    if xcodeproj {
        return found(ProjectKind::XcodeProject);
    }
    if package {
        return found(ProjectKind::SwiftPackage);
    }
    None
}

fn configuration(release: bool) -> String {
    if release { "Release" } else { "Debug" }.to_string()
}

fn build_args(project: &Path, options: &BuildArgs) -> Vec<String> {
    simbox_dev(
        &["build"],
        project,
        options,
        &[("--timeout", options.timeout.to_string())],
    )
}

fn test_args(project: &Path, options: &BuildArgs) -> Vec<String> {
    let flags = [
        ("--xctest", String::new()),
        ("--timeout", options.timeout.to_string()),
    ];
    simbox_dev(&["test"], project, options, &flags)
}

fn run_args(project: &Path, options: &RunArgs) -> Vec<String> {
    let mut flags: Vec<(&str, String)> = vec![("--timeout", options.build.timeout.to_string())];
    if options.start {
        flags.push(("--start", String::new()));
    }
    if options.no_build {
        flags.push(("--no-build", String::new()));
    }
    simbox_dev(&["run"], project, &options.build, &flags)
}

/// Build `simbox dev <verb> <project> [--device] [--release] [flags]`.
/// A flag with an empty value is passed on its own.
fn simbox_dev(
    verb: &[&str],
    project: &Path,
    options: &BuildArgs,
    flags: &[(&str, String)],
) -> Vec<String> {
    let mut args = vec!["simbox".to_string(), "dev".to_string()];
    args.extend(verb.iter().map(|word| word.to_string()));
    args.push(project.display().to_string());
    if let Some(device) = &options.device {
        args.extend(["--device".to_string(), device.clone()]);
    }
    if options.release {
        args.push("--release".to_string());
    }
    for (flag, value) in flags {
        args.push((*flag).to_string());
        if !value.is_empty() {
            args.push(value.clone());
        }
    }
    args
}

fn setup_args(step: &str, xip: Option<&Path>) -> Vec<String> {
    let mut args = vec!["dev".to_string(), "setup".to_string(), step.to_string()];
    if let Some(path) = xip {
        args.extend(["--xip".to_string(), path.display().to_string()]);
    }
    args
}

/// Locate an executable without running a shell.
pub fn find_program(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    env::var_os("PATH").and_then(|path| {
        env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|candidate| {
                candidate.is_file()
                    && candidate
                        .metadata()
                        .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
                        .unwrap_or(false)
            })
    })
}

fn locate(name: &str) -> Result<PathBuf> {
    find_program(name).with_context(|| {
        format!("{name} is not installed; enable anix.simbox and run anix ios setup")
    })
}

/// Skip the lookup in a dry run: the plan is what the run would execute.
fn require(ui: &Ui, name: &str) -> Result<()> {
    if ui.dry_run {
        return Ok(());
    }
    locate(name).map(|_| ())
}

#[derive(Debug)]
struct Check {
    name: String,
    ok: bool,
    required: bool,
    detail: String,
}

impl Check {
    fn new(name: impl Into<String>, ok: bool, detail: impl Into<String>) -> Self {
        Check {
            name: name.into(),
            ok,
            required: true,
            detail: detail.into(),
        }
    }

    /// A check that informs the result without failing it.
    fn optional(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Check {
            name: name.into(),
            ok: true,
            required: false,
            detail: detail.into(),
        }
    }

    fn document(&self) -> Value {
        json!({
            "name": self.name,
            "ok": self.ok,
            "required": self.required,
            "detail": self.detail,
        })
    }
}

/// Summarize the Apple toolchain from simbox's own report.
fn toolchain_check() -> Check {
    match proc::run("simbox", &["dev", "status", "--json"], Mode::Capture) {
        Ok(output) if output.success() => {
            let document: Value = serde_json::from_str(&output.stdout).unwrap_or(Value::Null);
            let pieces = document.get("pieces").and_then(Value::as_array);
            let mut ready = Vec::new();
            let mut missing = Vec::new();
            for id in ["swift", "swift-frontend", "xtool", "sdk"] {
                let state = pieces
                    .and_then(|pieces| {
                        pieces
                            .iter()
                            .find(|piece| piece.get("id").and_then(Value::as_str) == Some(id))
                    })
                    .and_then(|piece| piece.get("state"))
                    .and_then(Value::as_str)
                    .unwrap_or("missing");
                if state == "ok" {
                    ready.push(id);
                } else {
                    missing.push(format!("{id} {state}"));
                }
            }
            if missing.is_empty() {
                Check::new("toolchain", true, format!("{} ok", ready.join(", ")))
            } else {
                Check::new("toolchain", false, format!("{} not ready", missing.join(", ")))
            }
        }
        Ok(output) => Check::new(
            "toolchain",
            false,
            first_line(&output.stderr).unwrap_or_else(|| "simbox dev status failed".to_string()),
        ),
        Err(error) => Check::new("toolchain", false, error.to_string()),
    }
}

/// Run a read-only probe and keep the first line that explains the result.
fn probe(program: &str, args: &[&str]) -> Check {
    match proc::run(program, args, Mode::Capture) {
        Ok(output) => {
            let ok = output.success();
            let text = if ok { &output.stdout } else { &output.stderr };
            let detail = first_line(text).unwrap_or_else(|| {
                if ok {
                    "ok".to_string()
                } else {
                    format!("{} exited {}", program, output.status)
                }
            });
            Check::new(program, ok, detail)
        }
        Err(error) => Check::new(program, false, error.to_string()),
    }
}

fn first_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    fn fixture(name: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!("anix-ios-{}-{id}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn detects_an_xcodegen_project_from_a_nested_directory() {
        let root = fixture("gen");
        fs::write(root.join("project.yml"), "name: c41\n").unwrap();
        let nested = root.join("Sources/App");
        fs::create_dir_all(&nested).unwrap();
        let found = detect_project(&nested).unwrap();
        assert_eq!(found.root, root);
        assert_eq!(found.kind, ProjectKind::XcodeGen);
    }

    #[test]
    fn prefers_a_workspace_over_a_project() {
        let root = fixture("workspace");
        fs::create_dir_all(root.join("App.xcodeproj")).unwrap();
        fs::create_dir_all(root.join("App.xcworkspace")).unwrap();
        assert_eq!(detect_project(&root).unwrap().kind, ProjectKind::Workspace);
    }

    #[test]
    fn finds_a_swift_package_without_xcode_files() {
        let root = fixture("spm");
        fs::write(root.join("Package.swift"), "// swift-tools-version: 6.2\n").unwrap();
        assert_eq!(
            detect_project(&root).unwrap().kind,
            ProjectKind::SwiftPackage
        );
    }

    #[test]
    fn returns_none_when_no_project_exists() {
        let root = fixture("empty");
        assert!(detect_at(&root).is_none());
    }

    #[test]
    fn build_flags_reach_simbox_in_order() {
        let options = BuildArgs {
            device: Some("ipad-pro-m5".to_string()),
            scheme: None,
            release: true,
            timeout: 900.0,
        };
        assert_eq!(
            build_args(Path::new("/src/c41"), &options),
            vec![
                "simbox",
                "dev",
                "build",
                "/src/c41",
                "--device",
                "ipad-pro-m5",
                "--release",
                "--timeout",
                "900",
            ]
        );
    }

    #[test]
    fn tests_ask_for_xctest() {
        let options = BuildArgs {
            device: None,
            scheme: None,
            release: false,
            timeout: 1800.0,
        };
        assert_eq!(
            test_args(Path::new("/src/c41"), &options),
            vec![
                "simbox",
                "dev",
                "test",
                "/src/c41",
                "--xctest",
                "--timeout",
                "1800",
            ]
        );
    }

    #[test]
    fn run_passes_start_and_no_build_only_when_set() {
        let quiet = RunArgs {
            build: BuildArgs {
                device: None,
                scheme: None,
                release: false,
                timeout: 1800.0,
            },
            start: false,
            no_build: false,
        };
        assert!(!run_args(Path::new("/src/c41"), &quiet).contains(&"--start".to_string()));

        let loud = RunArgs {
            start: true,
            no_build: true,
            ..quiet
        };
        let args = run_args(Path::new("/src/c41"), &loud);
        assert!(args.contains(&"--start".to_string()));
        assert!(args.contains(&"--no-build".to_string()));
    }

    #[test]
    fn setup_passes_a_user_supplied_xip() {
        assert_eq!(
            setup_args("all", Some(Path::new("/tmp/Xcode.xip"))),
            vec!["dev", "setup", "all", "--xip", "/tmp/Xcode.xip"]
        );
    }

    #[test]
    fn the_first_program_line_is_the_detail() {
        assert_eq!(
            first_line("\n  error: kernel too old\nmore\n"),
            Some("error: kernel too old".to_string())
        );
        assert_eq!(first_line(" \n"), None);
    }

    #[test]
    fn a_missing_binary_is_reported_not_panicked() {
        assert!(find_program("anix-no-such-program-anywhere").is_none());
    }
}
