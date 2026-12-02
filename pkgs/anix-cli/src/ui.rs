use std::io::{self, BufRead, IsTerminal, Write};
use std::process::ExitStatus;

use anyhow::{Context, Result};
use console::Style;

use crate::proc::{self, Mode};

/// Terminal output and prompts, aware of `--dry-run` and `--yes`.
pub struct Ui {
    pub dry_run: bool,
    pub assume_yes: bool,
    color: bool,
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
    pub fn new(dry_run: bool, assume_yes: bool) -> Self {
        Self {
            dry_run,
            assume_yes,
            color: colors(),
        }
    }

    pub fn step(&self, message: &str) {
        println!(
            "\n{}",
            self.paint(&format!("==> {message}"), Style::new().bold())
        );
    }

    pub fn info(&self, message: &str) {
        println!("    {message}");
    }

    pub fn note(&self, message: &str) {
        println!("  {message}");
    }

    pub fn warn(&self, message: &str) {
        eprintln!(
            "{}",
            self.paint(&format!("warning: {message}"), Style::new().yellow())
        );
    }

    pub fn fail(&self, message: &str) {
        eprintln!(
            "{}",
            self.paint(&format!("error: {message}"), Style::new().red())
        );
    }

    pub fn ok(&self, message: &str) {
        println!("  {} {message}", self.paint("ok", Style::new().green()));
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

    /// Run a command with inherited stdio, printing it first.
    pub fn run<S: AsRef<str>>(&self, program: &str, args: &[S]) -> Result<Ran> {
        println!("  $ {}", self.command(program, args));
        if self.dry_run {
            return Ok(Ran::Skipped);
        }
        let refs: Vec<&str> = args.iter().map(|a| a.as_ref()).collect();
        let output = proc::run(program, &refs, Mode::Inherit)?;
        Ok(Ran::Status(output.status))
    }

    /// Run a command with extra environment, printing it first.
    pub fn run_env<S: AsRef<str>>(
        &self,
        program: &str,
        args: &[S],
        env: &[(&str, &str)],
    ) -> Result<Ran> {
        println!("  $ {}", self.command(program, args));
        if self.dry_run {
            return Ok(Ran::Skipped);
        }
        let refs: Vec<&str> = args.iter().map(|a| a.as_ref()).collect();
        let output = proc::run_with(program, &refs, Mode::Inherit, env)?;
        Ok(Ran::Status(output.status))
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

    /// Whether a question can be asked at all. A dry run must never block a
    /// bare host on a prompt, and `--yes` answers everything with the default.
    fn may_prompt(&self) -> bool {
        !self.dry_run && !self.assume_yes
    }

    /// Ask a yes/no question. Defaults apply under `--yes`, `--dry-run`, and
    /// off a tty.
    pub fn ask(&self, question: &str, default: bool) -> Result<bool> {
        if !self.may_prompt() || !io::stdin().is_terminal() {
            return Ok(default);
        }
        let hint = if default { "[Y/n]" } else { "[y/N]" };
        print!("{question} {hint} ");
        io::stdout().flush().ok();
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
        if !self.may_prompt() || !io::stdin().is_terminal() {
            return Ok(default.to_string());
        }
        print!("{label} [{default}]: ");
        io::stdout().flush().ok();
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
        if self.assume_yes || !io::stdin().is_terminal() {
            return Ok(String::new());
        }
        print!("{label}: ");
        io::stdout().flush().ok();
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
        if self.assume_yes || !io::stdin().is_terminal() {
            return Ok(default.min(options.len() - 1));
        }
        println!("{label}");
        for (i, option) in options.iter().enumerate() {
            let marker = if i == default { "*" } else { " " };
            println!("  {marker} {}. {option}", i + 1);
        }
        loop {
            print!("Choose 1-{} [{}]: ", options.len(), default.min(options.len() - 1) + 1);
            io::stdout().flush().ok();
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
            println!("  not a choice; enter a number or a name from the list");
        }
    }

    /// Ask for a value without echoing it. A pipe is read as a line, so tests
    /// and scripted runs can feed the secret.
    pub fn ask_secret(&self, label: &str) -> Result<String> {
        if !io::stdin().is_terminal() {
            let mut line = String::new();
            io::stdin().lock().read_line(&mut line)?;
            return Ok(line.trim_end_matches('\n').to_string());
        }
        print!("{label} ");
        io::stdout().flush().ok();
        let value = rpassword::read_password().context("could not read the secret")?;
        Ok(value)
    }

    fn paint(&self, text: &str, style: Style) -> String {
        if self.color {
            style.apply_to(text).to_string()
        } else {
            text.to_string()
        }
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

fn colors() -> bool {
    if std::env::var_os("NO_COLOR").is_some() {
        return false;
    }
    if std::env::var("TERM").is_ok_and(|term| term == "dumb") {
        return false;
    }
    io::stdout().is_terminal()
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
        println!("  $ {}", self.command(program, args));
        if self.dry_run {
            return Ok(Ran::Skipped);
        }
        let refs: Vec<&str> = args.iter().map(|a| a.as_ref()).collect();
        let output = proc::run_in(program, &refs, Mode::Inherit, env, cwd)?;
        Ok(Ran::Status(output.status))
    }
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
    fn a_choice_defaults_under_yes() {
        let ui = Ui::new(false, true);
        let options = ["UTC", "Europe/Paris", "Asia/Tokyo"];
        assert_eq!(ui.ask_choice("Time zone", &options, 1).unwrap(), 1);
        assert_eq!(ui.ask_choice("Time zone", &options, 9).unwrap(), 2);
        assert_eq!(ui.ask_choice("Time zone", &[], 4).unwrap(), 4);
    }
}
