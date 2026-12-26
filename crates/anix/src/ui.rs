use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufRead, BufReader, IsTerminal, Write};
use std::path::Path;
use std::process::ExitStatus;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use comfy_table::{
    presets::{ASCII_FULL, UTF8_FULL},
    Attribute, Cell, Color, ContentArrangement, Table,
};
use console::Style;
use indicatif::{ProgressBar, ProgressStyle};

use crate::cli::ColorWhen;
use crate::proc::{self, Mode};

/// Output settings from the global flags and the `ANIX_*` environment.
#[derive(Debug, Clone, Copy)]
pub struct Settings {
    pub quiet: u8,
    pub verbose: u8,
    pub progress: bool,
    pub json: bool,
    pub color: ColorWhen,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            quiet: 0,
            verbose: 0,
            progress: true,
            json: false,
            color: ColorWhen::Auto,
        }
    }
}

impl Settings {
    /// A flag wins over its environment variable, which wins over the default.
    pub fn from_cli(cli: &crate::cli::Cli) -> Self {
        let quiet = if cli.quiet > 0 {
            cli.quiet
        } else {
            env_count("ANIX_QUIET")
        };
        let verbose = if cli.verbose > 0 {
            cli.verbose
        } else {
            env_count("ANIX_VERBOSE")
        };
        Self {
            quiet,
            verbose: effective_verbose(quiet, verbose),
            progress: !cli.no_progress,
            json: cli.json,
            color: cli.color,
        }
    }
}

/// Quiet wins: `-q` suppresses the extra detail `-v` or `ANIX_VERBOSE` asks
/// for, so the two flags cannot contradict each other.
fn effective_verbose(quiet: u8, verbose: u8) -> u8 {
    if quiet > 0 {
        0
    } else {
        verbose
    }
}

/// `ANIX_QUIET=1`, `ANIX_VERBOSE=2`, and the usual truthy spellings.
fn env_count(name: &str) -> u8 {
    let Ok(value) = std::env::var(name) else {
        return 0;
    };
    let value = value.trim();
    if value.is_empty() {
        return 0;
    }
    match value.to_ascii_lowercase().as_str() {
        "0" | "false" | "no" | "off" => 0,
        _ => value.parse::<u8>().unwrap_or(1),
    }
}

#[derive(Debug, Clone, Copy)]
struct Glyphs {
    unicode: bool,
}

impl Glyphs {
    fn phase(self) -> &'static str {
        if self.unicode {
            "❯"
        } else {
            ">"
        }
    }

    fn ok(self) -> &'static str {
        if self.unicode {
            "✔"
        } else {
            "[ok]"
        }
    }

    fn fail(self) -> &'static str {
        if self.unicode {
            "✖"
        } else {
            "[!!]"
        }
    }

    fn warn(self) -> &'static str {
        if self.unicode {
            "⚠"
        } else {
            "[warn]"
        }
    }

    fn note(self) -> &'static str {
        if self.unicode {
            "•"
        } else {
            "-"
        }
    }

    fn arrow(self) -> &'static str {
        if self.unicode {
            "→"
        } else {
            "->"
        }
    }

    fn summary(self) -> &'static str {
        if self.unicode {
            "∑"
        } else {
            "="
        }
    }
}

const UNICODE_TICKS: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const ASCII_TICKS: [&str; 4] = ["-", "\\", "|", "/"];

/// Terminal output and prompts, aware of `--dry-run` and `--yes`.
pub struct Ui {
    pub dry_run: bool,
    pub assume_yes: bool,
    /// Machine-readable output was requested on stdout.
    pub json: bool,
    quiet: u8,
    verbose: u8,
    progress: bool,
    color_out: bool,
    color_err: bool,
    glyphs: Glyphs,
}

/// What a printed command did.
#[derive(Debug)]
pub enum Ran {
    Skipped,
    Status(ExitStatus),
}

impl Ran {
    pub fn ok(&self) -> bool {
        match self {
            Ran::Skipped => true,
            Ran::Status(status) => status.success(),
        }
    }

    pub fn code(&self) -> Option<i32> {
        match self {
            Ran::Skipped => Some(0),
            Ran::Status(status) => status.code(),
        }
    }
}

impl Ui {
    /// The defaults used by tests and by code that has no CLI settings.
    pub fn new(dry_run: bool, assume_yes: bool) -> Self {
        Self::with_settings(dry_run, assume_yes, Settings::default())
    }

    pub fn with_settings(dry_run: bool, assume_yes: bool, settings: Settings) -> Self {
        let json = settings.json;
        Self {
            dry_run,
            assume_yes,
            json,
            quiet: settings.quiet,
            verbose: settings.verbose,
            progress: progress_allowed(
                settings.progress,
                json,
                settings.quiet,
                is_dumb_terminal(),
                io::stderr().is_terminal(),
            ),
            color_out: !json && color_enabled(settings.color, io::stdout().is_terminal()),
            color_err: !json && color_enabled(settings.color, io::stderr().is_terminal()),
            glyphs: Glyphs {
                unicode: !json && unicode_supported(),
            },
        }
    }

    /// Whether stdout will be colored. Reporting commands use this for their
    /// own tables and structured output.
    pub fn color_stdout(&self) -> bool {
        self.color_out
    }

    /// Whether table borders and glyphs may use Unicode. Reporting commands
    /// use this for their own tables so they follow the same policy.
    pub fn unicode(&self) -> bool {
        self.glyphs.unicode
    }

    /// Whether spinners and rom may draw. Off a terminal, with `-q`, with
    /// `--json`, or with `--no-progress`, they may not.
    pub fn progress_enabled(&self) -> bool {
        self.progress
    }

    /// A phase header. Narration goes to stderr so stdout stays a result.
    pub fn phase(&self, message: &str) {
        if self.quiet > 0 {
            return;
        }
        eprintln!(
            "\n{}",
            self.paint_err(
                &format!("{} {message}", self.glyphs.phase()),
                Style::new().bold()
            )
        );
    }

    /// The old name for a phase header.
    pub fn step(&self, message: &str) {
        self.phase(message);
    }

    /// A narration or confirmation line on stdout, for callers that keep
    /// status text on stdout. `-q` removes it, and `--json` keeps stdout for
    /// the payload. Results that must survive `-q` use `result`.
    pub fn info(&self, message: &str) {
        if self.json || self.quiet > 0 {
            return;
        }
        println!("    {message}");
    }

    /// A status result on stdout. `--json` still keeps stdout for the payload,
    /// but `-q` and `-qq` keep this line: quiet trims narration, not what the
    /// command was asked to report.
    pub fn result(&self, message: &str) {
        if self.json {
            return;
        }
        println!("{message}");
    }

    /// A dry-run plan line. It is the result of a dry run, so `-q` keeps it;
    /// `--json` and a real run suppress it. The caller passes the action, not
    /// the word "would".
    pub fn would(&self, message: &str) {
        if self.json || !self.dry_run {
            return;
        }
        self.emit_plan(message);
    }

    /// A narration line under a phase. It goes to stderr, so stdout remains
    /// the command's result.
    pub fn detail(&self, message: &str) {
        if self.quiet > 0 {
            return;
        }
        eprintln!("    {message}");
    }

    /// An informational note. Hidden unless `-v` or a dry run makes the plan
    /// the result the caller asked for.
    pub fn note(&self, message: &str) {
        if self.quiet > 0 || (self.verbose == 0 && !self.dry_run) {
            return;
        }
        eprintln!(
            "  {} {message}",
            self.paint_err(self.glyphs.note(), Style::new().dim())
        );
    }

    pub fn ok(&self, message: &str) {
        if self.json || self.quiet > 0 {
            return;
        }
        println!(
            "  {} {message}",
            self.paint_out(self.glyphs.ok(), Style::new().green())
        );
    }

    /// An actionable warning. `-q` keeps it; `-qq` hides it.
    pub fn warn(&self, message: &str) {
        if self.quiet >= 2 {
            return;
        }
        eprintln!(
            "{}",
            self.paint_err(
                &format!("{} {message}", self.glyphs.warn()),
                Style::new().yellow()
            )
        );
    }

    pub fn fail(&self, message: &str) {
        eprintln!(
            "{}",
            self.paint_err(
                &format!("{} error: {message}", self.glyphs.fail()),
                Style::new().red()
            )
        );
    }

    /// An actionable next step. Unlike `note`, this stays visible at the
    /// default verbosity because the command cannot finish the job alone.
    pub fn hint(&self, message: &str) {
        if self.quiet > 0 {
            return;
        }
        eprintln!(
            "{}",
            self.paint_err(
                &format!("{} {message}", self.glyphs.arrow()),
                Style::new().cyan()
            )
        );
    }

    /// The one-line close. `-q` keeps it; `-qq` is errors only.
    pub fn summary(&self, message: &str) {
        if self.quiet >= 2 {
            return;
        }
        eprintln!(
            "{}",
            self.paint_err(
                &format!("{} {message}", self.glyphs.summary()),
                Style::new().bold()
            )
        );
    }

    /// Render a table for a result. Tables are stdout, not narration.
    pub fn table(&self, headers: &[&str], rows: &[Vec<String>]) {
        if self.json {
            return;
        }
        println!(
            "{}",
            render_table(headers, rows, self.glyphs.unicode, self.color_out)
        );
    }

    /// A two-column field/value result with no header row.
    pub fn key_values(&self, rows: &[(&str, String)]) {
        if self.json {
            return;
        }
        println!(
            "{}",
            render_key_values(rows, self.glyphs.unicode, self.color_out)
        );
    }

    /// Print a command the way a shell would show it.
    pub fn command<S: AsRef<str>>(&self, program: &str, args: &[S]) -> String {
        let mut text = quote(program);
        for arg in args {
            text.push(' ');
            text.push_str(&quote(arg.as_ref()));
        }
        text
    }

    /// Run a command with inherited stdio, echoing it only under `-v` or after
    /// a failure. Under `--json` the child's stdout follows the parent's
    /// stderr, so only the JSON document reaches stdout.
    pub fn run<S: AsRef<str>>(&self, program: &str, args: &[S]) -> Result<Ran> {
        let line = self.command(program, args);
        if self.dry_run {
            self.would(&format!("run {line}"));
            return Ok(Ran::Skipped);
        }
        if self.verbose > 0 {
            self.echo(&line);
        }
        let refs: Vec<&str> = args.iter().map(|a| a.as_ref()).collect();
        let output = proc::run(program, &refs, self.inherit_mode())?;
        if !output.status.success() && self.verbose == 0 {
            self.echo(&line);
        }
        Ok(Ran::Status(output.status))
    }

    /// Run a command with extra environment, echoing it only under `-v` or
    /// after a failure.
    pub fn run_env<S: AsRef<str>>(
        &self,
        program: &str,
        args: &[S],
        env: &[(&str, &str)],
    ) -> Result<Ran> {
        let line = self.command(program, args);
        if self.dry_run {
            self.would(&format!("run {line}"));
            return Ok(Ran::Skipped);
        }
        if self.verbose > 0 {
            self.echo(&line);
        }
        let refs: Vec<&str> = args.iter().map(|a| a.as_ref()).collect();
        let output = proc::run_with(program, &refs, self.inherit_mode(), env)?;
        if !output.status.success() && self.verbose == 0 {
            self.echo(&line);
        }
        Ok(Ran::Status(output.status))
    }

    /// Run a command with both streams written to `log`. Only a spinner marks
    /// the run; the caller tails the log when the command fails.
    pub fn run_log<S: AsRef<str>>(
        &self,
        program: &str,
        args: &[S],
        log: &Path,
    ) -> Result<Ran> {
        let label = format!("running {program}");
        self.run_log_label(program, args, log, &label)
    }

    /// `run_log` with a display label for the spinner and the log line. The
    /// log path is printed first, so an off-terminal or `--no-progress` run
    /// still says where the output went; quiet mode keeps the path out.
    pub fn run_log_label<S: AsRef<str>>(
        &self,
        program: &str,
        args: &[S],
        log: &Path,
        label: &str,
    ) -> Result<Ran> {
        let line = self.command(program, args);
        if self.dry_run {
            self.would(&format!("run {line}"));
            return Ok(Ran::Skipped);
        }
        if self.verbose > 0 {
            self.echo(&line);
        }
        self.detail(&format!("log: {}", log.display()));
        let spinner = self.spinner(label.to_string());
        let refs: Vec<&str> = args.iter().map(|a| a.as_ref()).collect();
        let output = proc::run(program, &refs, Mode::Log(log.to_path_buf()));
        spinner.finish_and_clear();
        let output = output?;
        if !output.status.success() && self.verbose == 0 {
            self.echo(&line);
        }
        Ok(Ran::Status(output.status))
    }

    /// Run a command whose stdout is narration, never the result: the child's
    /// stdout always lands on the parent's stderr, in a normal run as well as
    /// with `--json`. The commands lane uses it for the remote rebuild, whose
    /// remote script narrates on stdout; stdout stays free for the result or
    /// the JSON document.
    pub fn run_narration<S: AsRef<str>>(
        &self,
        program: &str,
        args: &[S],
        env: &[(&str, &str)],
    ) -> Result<Ran> {
        let line = self.command(program, args);
        if self.dry_run {
            self.would(&format!("run {line}"));
            return Ok(Ran::Skipped);
        }
        if self.verbose > 0 {
            self.echo(&line);
        }
        let refs: Vec<&str> = args.iter().map(|a| a.as_ref()).collect();
        let output = proc::run_with(program, &refs, self.narration_mode(), env)?;
        if !output.status.success() && self.verbose == 0 {
            self.echo(&line);
        }
        Ok(Ran::Status(output.status))
    }

    /// Print the last `count` lines of a log, then the log path. Only those
    /// lines are held in memory, so a multi-gigabyte build log stays cheap.
    pub fn tail(&self, path: &Path, count: usize) {
        if let Ok(file) = File::open(path) {
            for line in last_lines(BufReader::new(file), count) {
                eprintln!("  {line}");
            }
        }
        eprintln!("  full log: {}", path.display());
    }

    /// Print the last lines of a raw `--log-format internal-json` log, rendered
    /// by rom. rom draws its presentation on stderr, so a pipeline that pipes
    /// rom into `tee` leaves an empty file; replaying the raw stream through
    /// rom reconstructs the plain lines for a failure tail. Only the last few
    /// thousand records are replayed, so a huge build log stays cheap.
    pub fn tail_rendered(&self, path: &Path) {
        match proc::run("bash", &["-c", &rendered_tail(path)], Mode::Capture) {
            Ok(output) => {
                for line in output.stdout.lines() {
                    eprintln!("  {line}");
                }
            }
            Err(error) => self.warn(&format!("could not render {}: {error}", path.display())),
        }
        eprintln!("  full log: {}", path.display());
    }

    /// Run a command only when its output is needed; never prints it.
    pub fn capture<S: AsRef<str>>(&self, program: &str, args: &[S]) -> Result<proc::Output> {
        let refs: Vec<&str> = args.iter().map(|a| a.as_ref()).collect();
        proc::run(program, &refs, Mode::Capture)
    }

    pub fn capture_env<S: AsRef<str>>(
        &self,
        program: &str,
        args: &[S],
        env: &[(&str, &str)],
    ) -> Result<proc::Output> {
        let refs: Vec<&str> = args.iter().map(|a| a.as_ref()).collect();
        proc::run_with(program, &refs, Mode::Capture, env)
    }

    /// A spinner that is already hidden when progress is off, JSON is on, or
    /// stderr is not a terminal.
    pub fn spinner(&self, message: impl Into<String>) -> ProgressBar {
        if !self.progress {
            return ProgressBar::hidden();
        }
        let bar = ProgressBar::new_spinner();
        let style = ProgressStyle::with_template("{spinner:.cyan} {msg}")
            .unwrap_or_else(|_| ProgressStyle::default_spinner())
            .tick_strings(if self.glyphs.unicode {
                &UNICODE_TICKS[..]
            } else {
                &ASCII_TICKS[..]
            });
        bar.set_style(style);
        bar.enable_steady_tick(Duration::from_millis(100));
        bar.set_message(message.into());
        bar
    }

    /// Whether a question can be asked at all. A dry run must never block a
    /// bare host on a prompt, `--yes` answers everything with the default, and
    /// `--json` must keep stdout to one document instead of blocking a script.
    fn may_prompt(&self) -> bool {
        !self.dry_run && !self.assume_yes && !self.json
    }

    /// A question is a hard error under `--json` unless `--yes` already
    /// answered it. Falling back to the default would change files without
    /// consent; waiting would hang a caller that asked for a machine document.
    fn check_prompt_allowed(&self, question: &str) -> Result<()> {
        if self.json && !self.assume_yes {
            bail!(
                "{question} needs an answer, and --json cannot prompt; \
                 rerun without --json, or pass --yes"
            );
        }
        Ok(())
    }

    /// Ask a yes/no question. Defaults apply under `--yes`, `--dry-run`, and
    /// off a tty.
    pub fn ask(&self, question: &str, default: bool) -> Result<bool> {
        self.check_prompt_allowed(question)?;
        if !self.may_prompt() || !io::stdin().is_terminal() {
            return Ok(default);
        }
        let hint = if default { "[Y/n]" } else { "[y/N]" };
        eprint!("{question} {hint} ");
        io::stderr().flush().ok();
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        let answer = line.trim().to_ascii_lowercase();
        Ok(match answer.as_str() {
            "" => default,
            "y" | "yes" => true,
            "n" | "no" => false,
            _ => default,
        })
    }

    /// Ask for a line, with a default. Printing the value is the caller's job.
    pub fn ask_text(&self, label: &str, default: &str) -> Result<String> {
        self.check_prompt_allowed(label)?;
        if !self.may_prompt() || !io::stdin().is_terminal() {
            return Ok(default.to_string());
        }
        eprint!("{label} [{default}]: ");
        io::stderr().flush().ok();
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        let value = line.trim();
        Ok(if value.is_empty() {
            default.to_string()
        } else {
            value.to_string()
        })
    }

    /// Ask for a line with no default. Empty input means the caller finishes.
    pub fn ask_line(&self, label: &str) -> Result<String> {
        self.check_prompt_allowed(label)?;
        if self.assume_yes || !io::stdin().is_terminal() {
            return Ok(String::new());
        }
        eprint!("{label}: ");
        io::stderr().flush().ok();
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        Ok(line.trim().to_string())
    }

    /// Pick one entry from a numbered list. `default` is a zero-based index.
    /// `--yes` and a run without a terminal take the default.
    pub fn ask_choice(&self, label: &str, options: &[&str], default: usize) -> Result<usize> {
        if options.is_empty() {
            return Ok(default);
        }
        self.check_prompt_allowed(label)?;
        if self.assume_yes || !io::stdin().is_terminal() {
            return Ok(default.min(options.len() - 1));
        }
        eprintln!("{label}");
        for (i, option) in options.iter().enumerate() {
            let marker = if i == default { "*" } else { " " };
            eprintln!("  {marker} {}. {option}", i + 1);
        }
        loop {
            eprint!(
                "Choose 1-{} [{}]: ",
                options.len(),
                default.min(options.len() - 1) + 1
            );
            io::stderr().flush().ok();
            let mut line = String::new();
            if io::stdin().lock().read_line(&mut line)? == 0 {
                return Ok(default.min(options.len() - 1));
            }
            let answer = line.trim();
            if answer.is_empty() {
                return Ok(default.min(options.len() - 1));
            }
            if let Ok(number) = answer.parse::<usize>() {
                if (1..=options.len()).contains(&number) {
                    return Ok(number - 1);
                }
            }
            if let Some(index) = options.iter().position(|option| *option == answer) {
                return Ok(index);
            }
            eprintln!("  not a choice; enter a number or a name from the list");
        }
    }

    /// Ask for a value without echoing it. A pipe is read as a line, so tests
    /// and scripted runs can feed the secret. `--json` always refuses: a
    /// secret has no safe default, even with `--yes`.
    pub fn ask_secret(&self, label: &str) -> Result<String> {
        if self.json {
            bail!(
                "{label} needs an answer, and --json cannot prompt; \
                 rerun without --json"
            );
        }
        if !io::stdin().is_terminal() {
            let mut line = String::new();
            io::stdin().lock().read_line(&mut line)?;
            return Ok(line.trim_end_matches('\n').to_string());
        }
        eprint!("{label} ");
        io::stderr().flush().ok();
        let value = rpassword::read_password().context("could not read the secret")?;
        Ok(value)
    }

    /// Whether a child should inherit the terminal, or send its stdout to the
    /// parent's stderr under `--json`.
    fn inherit_mode(&self) -> Mode {
        if self.json {
            Mode::InheritStdoutToStderr
        } else {
            Mode::Inherit
        }
    }

    /// The mode for a command whose stdout is narration: always stderr.
    fn narration_mode(&self) -> Mode {
        Mode::InheritStdoutToStderr
    }

    fn emit_plan(&self, message: &str) {
        let mut lines = message.lines();
        if let Some(first) = lines.next() {
            eprintln!("  would {first}");
        }
        for line in lines {
            eprintln!("    {line}");
        }
    }

    fn echo(&self, line: &str) {
        let marker = self.paint_err("$", Style::new().dim());
        let mut lines = line.lines();
        if let Some(first) = lines.next() {
            eprintln!("  {marker} {first}");
        }
        for rest in lines {
            eprintln!("    {rest}");
        }
    }

    fn paint_out(&self, text: &str, style: Style) -> String {
        paint(text, style, self.color_out)
    }

    fn paint_err(&self, text: &str, style: Style) -> String {
        paint(text, style, self.color_err)
    }
}

impl Ui {
    /// Run a command in a working directory with extra environment.
    pub fn run_env_in<S: AsRef<str>>(
        &self,
        program: &str,
        args: &[S],
        env: &[(&str, &str)],
        cwd: &std::path::Path,
    ) -> Result<Ran> {
        let line = self.command(program, args);
        if self.dry_run {
            self.would(&format!("run {line}"));
            return Ok(Ran::Skipped);
        }
        if self.verbose > 0 {
            self.echo(&line);
        }
        let refs: Vec<&str> = args.iter().map(|a| a.as_ref()).collect();
        let output = proc::run_in(program, &refs, self.inherit_mode(), env, cwd)?;
        if !output.status.success() && self.verbose == 0 {
            self.echo(&line);
        }
        Ok(Ran::Status(output.status))
    }
}

pub fn quote(value: &str) -> String {
    if value.is_empty() {
        return "''".to_string();
    }
    if value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "-_./:=+,@%^".contains(c))
    {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

/// The replay `tail_rendered` runs: the last few thousand internal-json
/// records go through rom, and only rom's final lines reach the failure tail.
fn rendered_tail(path: &Path) -> String {
    format!(
        "tail -n 5000 {} | rom 2>&1 | tail -n 30",
        quote(&path.display().to_string())
    )
}

/// The last `count` lines of a reader, holding only those lines in memory.
/// A line that is not valid UTF-8 is read lossily instead of ending the tail.
fn last_lines<R: BufRead>(mut reader: R, count: usize) -> Vec<String> {
    if count == 0 {
        return Vec::new();
    }
    let mut lines = VecDeque::with_capacity(count.min(1024));
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if buf.last() == Some(&b'\n') {
            buf.pop();
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
        }
        if lines.len() == count {
            lines.pop_front();
        }
        lines.push_back(String::from_utf8_lossy(&buf).into_owned());
    }
    lines.into()
}

#[cfg(unix)]
fn terminal_columns() -> Option<u16> {
    use std::os::unix::io::AsRawFd as _;

    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: `size` is a valid writable winsize and the ioctl only fills it.
    let result = unsafe { libc::ioctl(io::stdout().as_raw_fd(), libc::TIOCGWINSZ, &mut size) };
    (result == 0 && size.ws_col > 0).then_some(size.ws_col)
}

#[cfg(not(unix))]
fn terminal_columns() -> Option<u16> {
    None
}

/// The width a table should use. A terminal reports its own columns; a pipe,
/// a test harness, or a Nix build sandbox gets a fixed width so the output is
/// deterministic and does not collapse when no width is available.
pub(crate) fn table_width() -> u16 {
    if io::stdout().is_terminal() {
        if let Some(columns) = terminal_columns() {
            return columns;
        }
    }
    100
}

/// Render a table with the same shape every reporting command uses. With
/// `color`, the header is bold cyan and everything else stays plain.
pub fn render_table(
    headers: &[&str],
    rows: &[Vec<String>],
    unicode: bool,
    color: bool,
) -> String {
    let mut table = Table::new();
    table
        .load_style(preset(unicode))
        .set_content_arrangement(ContentArrangement::Dynamic);
    if color {
        table.enforce_styling();
    }
    table.set_width(table_width());
    table.set_header(headers.iter().map(|header| label_cell(header, color)));
    for row in rows {
        table.add_row(row.iter().map(Cell::new));
    }
    table.to_string()
}

/// A field/value table with no header row. With `color`, the keys are bold
/// cyan and the values stay plain.
pub fn render_key_values(rows: &[(&str, String)], unicode: bool, color: bool) -> String {
    let mut table = Table::new();
    table
        .load_style(preset(unicode))
        .set_content_arrangement(ContentArrangement::Dynamic);
    if color {
        table.enforce_styling();
    }
    table.set_width(table_width());
    for (key, value) in rows {
        table.add_row(vec![label_cell(key, color), Cell::new(value)]);
    }
    table.to_string()
}

/// A row label: bold cyan when color is on, and untouched otherwise, so
/// `--color=never` and a non-terminal stay escape-free.
fn label_cell(text: &str, color: bool) -> Cell {
    if color {
        Cell::new(text)
            .fg(Color::Cyan)
            .add_attribute(Attribute::Bold)
    } else {
        Cell::new(text)
    }
}

/// Border set for the terminal's capabilities.
pub fn preset(unicode: bool) -> comfy_table::TableStyle {
    if unicode {
        UTF8_FULL
    } else {
        ASCII_FULL
    }
}

fn paint(text: &str, style: Style, color: bool) -> String {
    // `force_styling` overrides console's own stdout/stderr tty detection,
    // which ignores `--color=always` and the per-stream color decision.
    style.force_styling(color).apply_to(text).to_string()
}

/// Spinners and rom need every gate: `--no-progress` off, no JSON, no quiet,
/// a real terminal, and a `TERM` that can draw. `TERM=dumb` must not tick.
fn progress_allowed(progress: bool, json: bool, quiet: u8, dumb: bool, terminal: bool) -> bool {
    progress && !json && quiet == 0 && !dumb && terminal
}

fn is_dumb_terminal() -> bool {
    std::env::var("TERM").is_ok_and(|term| term == "dumb")
}

/// `--color` first, then `NO_COLOR`, `CLICOLOR_FORCE`, `CLICOLOR`, and the
/// stream's own tty state.
fn color_enabled(choice: ColorWhen, is_tty: bool) -> bool {
    match choice {
        ColorWhen::Always => true,
        ColorWhen::Never => false,
        ColorWhen::Auto => {
            if std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty()) {
                return false;
            }
            if let Some(force) = std::env::var_os("CLICOLOR_FORCE") {
                if !force.is_empty() && force.to_str() != Some("0") {
                    return true;
                }
            }
            if std::env::var("CLICOLOR").is_ok_and(|value| value == "0") {
                return false;
            }
            if is_dumb_terminal() {
                return false;
            }
            is_tty
        }
    }
}

fn unicode_supported() -> bool {
    if !io::stdout().is_terminal() {
        return false;
    }
    if is_dumb_terminal() {
        return false;
    }
    // An empty variable is unset for locale purposes: an empty LC_ALL must not
    // hide a UTF-8 LANG.
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .find_map(|key| {
            std::env::var(key)
                .ok()
                .filter(|value| !value.trim().is_empty())
        })
        .unwrap_or_default()
        .to_ascii_lowercase();
    locale.contains("utf-8") || locale.contains("utf8")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_only_when_needed() {
        assert_eq!(quote("nix"), "nix");
        assert_eq!(quote("/home/x/a b"), "'/home/x/a b'");
        assert_eq!(quote("it's"), "'it'\\''s'");
        assert_eq!(quote(""), "''");
    }

    #[test]
    fn the_rendered_tail_replays_the_raw_stream_through_rom() {
        assert_eq!(
            rendered_tail(Path::new("/home/x/rebuild.log.raw")),
            "tail -n 5000 /home/x/rebuild.log.raw | rom 2>&1 | tail -n 30"
        );
        assert_eq!(
            rendered_tail(Path::new("/home/x/a b/rebuild.log.raw")),
            "tail -n 5000 '/home/x/a b/rebuild.log.raw' | rom 2>&1 | tail -n 30"
        );
    }

    #[test]
    fn dry_run_skips_everything() {
        let ui = Ui::new(true, true);
        let ran = ui.run("sh", &["-c", "exit 9"]).unwrap();
        assert!(ran.ok());
        assert_eq!(ran.code(), Some(0));
    }

    #[test]
    fn a_dry_run_takes_the_default_without_prompting() {
        assert!(!Ui::new(true, false).may_prompt());
        assert!(!Ui::new(true, true).may_prompt());
        assert!(!Ui::new(false, true).may_prompt());
        assert!(Ui::new(false, false).may_prompt());
        // A dry run on a bare host must not block on the age-key or tunnel
        // questions; both return their default.
        let ui = Ui::new(true, false);
        assert!(ui.ask("Encrypt the backup?", true).unwrap());
        assert!(!ui.ask("Encrypt the backup?", false).unwrap());
        assert_eq!(ui.ask_text("Tunnel host", "none").unwrap(), "none");
    }

    #[test]
    fn json_refuses_to_prompt_instead_of_defaulting() {
        let settings = Settings {
            json: true,
            ..Settings::default()
        };
        let ui = Ui::with_settings(false, false, settings);
        assert!(!ui.may_prompt());
        for error in [
            ui.ask("Generate the key?", true).unwrap_err(),
            ui.ask_text("Tunnel host", "none").unwrap_err(),
            ui.ask_line("Public key").unwrap_err(),
            ui.ask_choice("Time zone", &["UTC", "Europe/Paris"], 0)
                .unwrap_err(),
            ui.ask_secret("Tailscale auth key:").unwrap_err(),
        ] {
            let text = error.to_string();
            assert!(
                text.contains("--json cannot prompt"),
                "unclear JSON prompt error: {text}"
            );
        }
        // `--yes` already answered the question, so a JSON run keeps the
        // explicit default instead of failing.
        let yes = Ui::with_settings(false, true, settings);
        assert!(yes.ask("Generate the key?", true).unwrap());
        assert_eq!(yes.ask_text("Tunnel host", "none").unwrap(), "none");
        assert!(yes.ask_secret("Tailscale auth key:").is_err());
    }

    #[test]
    fn narration_always_keeps_child_stdout_off_stdout() {
        for ui in [
            Ui::new(false, true),
            Ui::with_settings(
                false,
                true,
                Settings {
                    json: true,
                    ..Settings::default()
                },
            ),
        ] {
            assert!(matches!(
                ui.narration_mode(),
                Mode::InheritStdoutToStderr
            ));
        }
    }

    #[test]
    fn a_choice_defaults_under_yes() {
        let ui = Ui::new(false, true);
        let options = ["UTC", "Europe/Paris", "Asia/Tokyo"];
        assert_eq!(ui.ask_choice("Time zone", &options, 1).unwrap(), 1);
        assert_eq!(ui.ask_choice("Time zone", &options, 9).unwrap(), 2);
        assert_eq!(ui.ask_choice("Time zone", &[], 4).unwrap(), 4);
    }

    #[test]
    fn glyphs_have_ascii_fallbacks() {
        let unicode = Glyphs { unicode: true };
        let ascii = Glyphs { unicode: false };
        assert_eq!(unicode.ok(), "✔");
        assert_eq!(ascii.ok(), "[ok]");
        assert_eq!(ascii.fail(), "[!!]");
        assert_eq!(ascii.warn(), "[warn]");
        assert_eq!(ascii.phase(), ">");
        assert_eq!(ascii.note(), "-");
        assert_eq!(unicode.arrow(), "→");
        assert_eq!(ascii.arrow(), "->");
    }

    #[test]
    fn quiet_wins_over_verbose() {
        assert_eq!(effective_verbose(0, 0), 0);
        assert_eq!(effective_verbose(0, 2), 2);
        assert_eq!(effective_verbose(1, 2), 0);
        assert_eq!(effective_verbose(2, 1), 0);
    }

    #[test]
    fn a_table_keeps_headers_and_cells() {
        let table = render_table(
            &["check", "status"],
            &[vec!["platform".to_string(), "ok".to_string()]],
            true,
            false,
        );
        assert!(table.contains("check"));
        assert!(table.contains("status"));
        assert!(table.contains("platform"));
        assert!(table.contains("ok"));
    }

    #[test]
    fn key_values_keep_both_columns() {
        let table = render_key_values(
            &[
                ("Rex", "healthy".to_string()),
                ("MagicDNS", "rex-anix.tailnet.ts.net".to_string()),
            ],
            true,
            false,
        );
        assert!(table.contains("Rex"));
        assert!(table.contains("healthy"));
        assert!(table.contains("MagicDNS"));
        assert!(table.contains("rex-anix.tailnet.ts.net"));
    }

    #[test]
    fn ascii_tables_have_no_unicode_borders() {
        let table = render_table(
            &["check", "status"],
            &[vec!["platform".to_string(), "ok".to_string()]],
            false,
            false,
        );
        assert!(
            table.chars().all(|c| c.is_ascii()),
            "non-ASCII border under unicode=false:\n{table}"
        );
        let fields = render_key_values(&[("Rex", "healthy".to_string())], false, false);
        assert!(fields.chars().all(|c| c.is_ascii()), "{fields}");
    }

    #[test]
    fn an_uncolored_table_has_no_escapes() {
        let table = render_table(
            &["check"],
            &[vec!["ok".to_string()]],
            true,
            false,
        );
        assert!(!table.contains('\u{1b}'), "{table}");
    }

    #[test]
    fn a_colored_table_styles_its_header() {
        let table = render_table(
            &["check", "status"],
            &[vec!["platform".to_string(), "ok".to_string()]],
            true,
            true,
        );
        assert!(table.contains('\u{1b}'), "{table}");
        assert!(table.contains("check"), "{table}");
        assert!(table.contains("platform"), "{table}");
    }

    #[test]
    fn colored_key_values_style_the_keys() {
        let fields = render_key_values(&[("Rex", "healthy".to_string())], true, true);
        assert!(fields.contains('\u{1b}'), "{fields}");
        assert!(fields.contains("Rex"), "{fields}");
        assert!(fields.contains("healthy"), "{fields}");
    }

    #[test]
    fn tail_keeps_only_the_last_lines() {
        let mut input = String::new();
        for i in 1..=10_000 {
            input.push_str(&format!("line {i}\n"));
        }
        assert_eq!(
            last_lines(std::io::Cursor::new(input), 3),
            ["line 9998", "line 9999", "line 10000"]
        );
        assert!(last_lines(std::io::Cursor::new("a\nb\n"), 0).is_empty());
        assert_eq!(
            last_lines(std::io::Cursor::new("only\n"), 5),
            ["only".to_string()]
        );
    }

    #[test]
    fn tail_does_not_stop_at_an_invalid_utf8_line() {
        let input: &[u8] = b"before\n\xff broken\nafter\n";
        assert_eq!(
            last_lines(std::io::Cursor::new(input), 3),
            ["before".to_string(), "\u{fffd} broken".to_string(), "after".to_string()]
        );
    }

    #[test]
    fn progress_needs_every_gate_and_a_dumb_terminal_stops_it() {
        assert!(progress_allowed(true, false, 0, false, true));
        assert!(!progress_allowed(false, false, 0, false, true));
        assert!(!progress_allowed(true, true, 0, false, true));
        assert!(!progress_allowed(true, false, 1, false, true));
        assert!(!progress_allowed(true, false, 0, true, true));
        assert!(!progress_allowed(true, false, 0, false, false));
    }

    #[test]
    fn no_progress_wins_even_when_the_stream_is_a_terminal() {
        let settings = Settings {
            progress: false,
            ..Settings::default()
        };
        let ui = Ui::with_settings(false, true, settings);
        assert!(!ui.progress);
    }
}
