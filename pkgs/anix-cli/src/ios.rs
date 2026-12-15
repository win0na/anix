use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use clap::Subcommand;
use serde_json::{json, Value};

use crate::proc::{self, Mode};
use crate::ui::{Ran, Ui};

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
    /// Check Xcode, the simulator runtimes, and the project.
    Doctor,
    /// Build the app for a simulator.
    Build(BuildArgs),
    /// Run the tests on a simulator.
    Test(BuildArgs),
    /// Build, install, and launch the app on a simulator.
    Run(RunArgs),
    /// List simulator devices.
    Devices,
    /// Boot a simulator.
    Boot(BootArgs),
    /// Stop a simulator.
    Stop(DeviceArgs),
    /// Capture a simulator screenshot.
    Shot(ShotArgs),
}

#[derive(Debug, clap::Args, Clone)]
pub struct BuildArgs {
    /// Simulator device name, such as "iPhone 16".
    #[arg(long, value_name = "NAME")]
    pub device: Option<String>,

    /// Xcode scheme.
    #[arg(long, value_name = "NAME")]
    pub scheme: Option<String>,

    /// Build in the Release configuration.
    #[arg(long)]
    pub release: bool,
}

#[derive(Debug, clap::Args)]
pub struct RunArgs {
    #[command(flatten)]
    pub build: BuildArgs,

    /// Reuse the last build instead of rebuilding.
    #[arg(long)]
    pub no_build: bool,
}

#[derive(Debug, clap::Args)]
pub struct BootArgs {
    /// Simulator device name.
    pub device: String,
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
    if env::consts::OS != "macos" {
        if ui.json {
            crate::print_json_error("anix ios runs on macOS");
        } else {
            ui.fail("anix ios runs on macOS");
            ui.hint("run it on the Mac; it drives xcodebuild and xcrun simctl");
        }
        return Ok(2);
    }

    let IosArgs { project, command } = args;
    match command {
        Command::Doctor => {
            let project = resolve_project(project.as_deref())?;
            doctor(ui, project.as_ref())
        }
        Command::Devices => devices(ui),
        Command::Boot(options) => boot(ui, &options),
        Command::Stop(options) => stop(ui, &options),
        Command::Shot(options) => shot(ui, &options),
        Command::Build(options) => build(ui, &required_project(project.as_deref())?, &options),
        Command::Test(options) => test(ui, &required_project(project.as_deref())?, &options),
        Command::Run(options) => run_app(ui, &required_project(project.as_deref())?, &options),
    }
}

fn required_project(path: Option<&Path>) -> Result<FoundProject> {
    resolve_project(path)?
        .context("no iOS project above this directory; run from the project or pass --project")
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

fn doctor(ui: &Ui, project: Option<&FoundProject>) -> Result<u8> {
    let mut checks = vec![match project {
        Some(project) => Check::new(
            "project",
            true,
            format!("{} ({})", project.root.display(), project.kind.label()),
        ),
        None => Check::optional("project", "no iOS project above this directory"),
    }];
    checks.push(probe("xcodebuild", &["-version"]));
    checks.push(probe("xcrun", &["simctl", "list", "runtimes"]));

    let ok = checks.iter().filter(|check| check.required).all(|check| check.ok);
    if ui.json {
        let document = json!({
            "ok": ok,
            "platform": "macos",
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
            ui.fail("the iOS toolchain is not ready; install Xcode and a simulator runtime");
        }
    }
    Ok(if ok { 0 } else { 1 })
}

fn build(ui: &Ui, project: &FoundProject, options: &BuildArgs) -> Result<u8> {
    let mut args = xcode_common(project, options)?;
    args.push("build".to_string());
    finish(ui, &args, "the iOS build")
}

fn test(ui: &Ui, project: &FoundProject, options: &BuildArgs) -> Result<u8> {
    let mut args = xcode_common(project, options)?;
    args.push("test".to_string());
    finish(ui, &args, "the iOS tests")
}

fn run_app(ui: &Ui, project: &FoundProject, options: &RunArgs) -> Result<u8> {
    let device = options
        .build
        .device
        .as_deref()
        .context("--device is required; run anix ios devices")?;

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

fn devices(ui: &Ui) -> Result<u8> {
    let mut command = vec![
        "xcrun".to_string(),
        "simctl".to_string(),
        "list".to_string(),
        "devices".to_string(),
        "available".to_string(),
    ];
    if ui.json {
        command.push("--json".to_string());
    }
    if ui.json && !ui.dry_run {
        let refs: Vec<&str> = command.iter().map(String::as_str).collect();
        let output = proc::run(refs[0], &refs[1..], Mode::Capture)?;
        if output.success() {
            print!("{}", output.stdout);
            return Ok(0);
        }
        ui.fail("the device list failed");
        eprint!("{}", output.stderr);
        return Ok(1);
    }
    finish(ui, &command, "the device list")
}

fn boot(ui: &Ui, options: &BootArgs) -> Result<u8> {
    let args = vec![
        "xcrun".to_string(),
        "simctl".to_string(),
        "boot".to_string(),
        options.device.clone(),
    ];
    finish(ui, &args, "the simulator command")
}

fn stop(ui: &Ui, options: &DeviceArgs) -> Result<u8> {
    let args = vec![
        "xcrun".to_string(),
        "simctl".to_string(),
        "shutdown".to_string(),
        options.device.clone(),
    ];
    finish(ui, &args, "the simulator command")
}

fn shot(ui: &Ui, options: &ShotArgs) -> Result<u8> {
    let args = vec![
        "xcrun".to_string(),
        "simctl".to_string(),
        "io".to_string(),
        options.device.clone(),
        "screenshot".to_string(),
        options.out.display().to_string(),
    ];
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
    let scheme = options.scheme.as_deref().context("--scheme is required")?;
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

    fn xcode_project(name: &str) -> FoundProject {
        let root = fixture(name);
        fs::create_dir_all(root.join("App.xcodeproj")).unwrap();
        FoundProject {
            root,
            kind: ProjectKind::XcodeProject,
        }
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
    fn xcode_build_passes_the_scheme_and_destination() {
        let project = xcode_project("xcode-args");
        let options = BuildArgs {
            device: Some("iPhone 16".to_string()),
            scheme: Some("App".to_string()),
            release: true,
        };
        assert_eq!(
            xcode_common(&project, &options).unwrap(),
            vec![
                "xcodebuild",
                "-project",
                project.root.join("App.xcodeproj").to_str().unwrap(),
                "-scheme",
                "App",
                "-configuration",
                "Release",
                "-destination",
                "platform=iOS Simulator,name=iPhone 16",
            ]
        );
    }

    #[test]
    fn xcode_build_uses_a_generic_destination_without_a_device() {
        let project = xcode_project("xcode-generic");
        let options = BuildArgs {
            device: None,
            scheme: Some("App".to_string()),
            release: false,
        };
        let args = xcode_common(&project, &options).unwrap();
        assert_eq!(
            &args[args.len() - 2..],
            ["-destination", "generic/platform=iOS Simulator"]
        );
        assert!(args.contains(&"Debug".to_string()));
    }

    #[test]
    fn xcode_build_requires_a_scheme() {
        let project = xcode_project("xcode-scheme");
        let options = BuildArgs {
            device: None,
            scheme: None,
            release: false,
        };
        let error = xcode_common(&project, &options).unwrap_err();
        assert!(error.to_string().contains("--scheme is required"));
    }

    #[test]
    fn app_bundle_reads_the_build_settings() {
        let settings = r#"[
          {
            "buildSettings": {
              "TARGET_BUILD_DIR": "/tmp/build",
              "FULL_PRODUCT_NAME": "App.app",
              "PRODUCT_BUNDLE_IDENTIFIER": "invalid.example.app"
            }
          }
        ]"#;
        assert_eq!(
            app_bundle(settings).unwrap(),
            (
                "/tmp/build/App.app".to_string(),
                "invalid.example.app".to_string()
            )
        );
        assert!(app_bundle("[]").is_err());
    }

    #[test]
    fn the_first_program_line_is_the_detail() {
        assert_eq!(
            first_line("\n  error: kernel too old\nmore\n"),
            Some("error: kernel too old".to_string())
        );
        assert_eq!(first_line(" \n"), None);
    }
}
