use std::env;
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};

use crate::proc::{self, Output};
use crate::ui::{Ran, Ui};

/// Put Nix on PATH when it is installed but the login shell has not exported it.
pub fn find() -> bool {
    if proc::probe("nix", &["--version"]).is_some() {
        return true;
    }
    let mut candidates = Vec::new();
    if let Some(home) = env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join(".nix-profile/bin"));
    }
    candidates.push(PathBuf::from("/nix/var/nix/profiles/default/bin"));
    // NixOS-WSL keeps its nix here and the login shell may not export it.
    candidates.push(PathBuf::from("/run/current-system/sw/bin"));
    for dir in candidates {
        if dir.join("nix").is_file() {
            let mut path = dir.into_os_string();
            if let Some(old) = env::var_os("PATH") {
                path.push(":");
                path.push(old);
            }
            // Safe on the single-threaded startup path.
            env::set_var("PATH", path);
            return true;
        }
    }
    false
}

pub fn require(ui: &Ui) -> Result<()> {
    if find() {
        Ok(())
    } else if ui.dry_run {
        ui.warn("nix is missing; the dry run needs it");
        Ok(())
    } else {
        bail!("nix is not on PATH; install it and rerun")
    }
}

pub fn on_path(program: &str) -> bool {
    let Some(path) = env::var_os("PATH") else {
        return false;
    };
    env::split_paths(&path).any(|dir| {
        let file = dir.join(program);
        file.is_file()
    })
}

/// Nix commands for one checkout and host.
pub struct Nix<'a> {
    pub ui: &'a Ui,
    pub root: &'a Path,
    pub host: &'static str,
}

impl<'a> Nix<'a> {
    pub fn new(ui: &'a Ui, root: &'a Path, host: &'static str) -> Self {
        Self { ui, root, host }
    }

    /// The flake reference that can see gitignored `local/`.
    pub fn flake(&self) -> String {
        format!("path:{}", self.root.display())
    }

    /// macOS tracks nixpkgs 26.05; anix tracks unstable.
    pub fn input(&self) -> &'static str {
        if self.host == "amac" {
            "nixpkgs-2605"
        } else {
            "nixpkgs"
        }
    }

    fn base(&self) -> Vec<String> {
        vec![
            "--extra-experimental-features".to_string(),
            "nix-command flakes".to_string(),
        ]
    }

    /// The common flags followed by `args`, for callers that need to run the
    /// command through a pipeline instead of `capture`.
    pub fn args(&self, args: &[&str]) -> Vec<String> {
        let mut all = self.base();
        all.extend(args.iter().map(|arg| arg.to_string()));
        all
    }

    pub fn capture(&self, args: &[&str]) -> Result<Output> {
        let mut all = self.base();
        all.extend(args.iter().map(|arg| arg.to_string()));
        self.ui.capture("nix", &all)
    }

    /// Run a tool from the host's nixpkgs when it is not already on PATH.
    #[allow(dead_code)]
    pub fn tool_run(&self, tool: &str, args: &[&str]) -> Result<Ran> {
        self.tool_bin_run(tool, tool, args)
    }

    pub fn tool_bin_run(&self, package: &str, bin: &str, args: &[&str]) -> Result<Ran> {
        self.tool_bin_run_env(package, bin, args, &[])
    }

    pub fn tool_bin_run_env(
        &self,
        package: &str,
        bin: &str,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> Result<Ran> {
        if on_path(bin) {
            return self.ui.run_env(bin, args, env);
        }
        self.ui
            .run_env("nix", &self.tool_bin_args(package, bin, args), env)
    }

    #[allow(dead_code)]
    pub fn tool_capture(&self, tool: &str, args: &[&str]) -> Result<Output> {
        self.tool_bin_capture(tool, tool, args)
    }

    pub fn tool_bin_capture(&self, package: &str, bin: &str, args: &[&str]) -> Result<Output> {
        self.tool_bin_capture_env(package, bin, args, &[])
    }

    pub fn tool_bin_capture_env(
        &self,
        package: &str,
        bin: &str,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> Result<Output> {
        if on_path(bin) {
            return self.ui.capture_env(bin, args, env);
        }
        self.ui
            .capture_env("nix", &self.tool_bin_args(package, bin, args), env)
    }

    /// Resolve a tool to an executable path, building it when absent.
    pub fn tool_path(&self, package: &str, bin: &str) -> Result<String> {
        if on_path(bin) {
            return Ok(bin.to_string());
        }
        let flake = self.flake();
        let input = format!("{}#{package}", self.input());
        let output = self.capture(&[
            "build",
            "--no-link",
            "--print-out-paths",
            "--inputs-from",
            &flake,
            &input,
        ])?;
        if !output.success() {
            bail!(
                "could not build {} from {}: {}",
                input,
                flake,
                output.stderr.trim()
            );
        }
        Ok(format!("{}/bin/{bin}", output.stdout.trim()))
    }

    /// Run a nixpkgs tool that reads its input on stdin.
    pub fn tool_bin_capture_stdin(
        &self,
        package: &str,
        bin: &str,
        args: &[&str],
        input: &[u8],
    ) -> Result<Output> {
        self.tool_bin_capture_stdin_env(package, bin, args, &[], input)
    }

    pub fn tool_bin_capture_stdin_env(
        &self,
        package: &str,
        bin: &str,
        args: &[&str],
        env: &[(&str, &str)],
        input: &[u8],
    ) -> Result<Output> {
        if on_path(bin) {
            return proc::run_capture_stdin(bin, args, env, input);
        }
        let all = self.tool_bin_args(package, bin, args);
        let refs: Vec<&str> = all.iter().map(String::as_str).collect();
        proc::run_capture_stdin("nix", &refs, env, input)
    }

    fn tool_bin_args(&self, package: &str, bin: &str, args: &[&str]) -> Vec<String> {
        let mut all = self.base();
        all.extend([
            "shell".to_string(),
            "--inputs-from".to_string(),
            self.flake(),
            format!("{}#{package}", self.input()),
            "-c".to_string(),
            bin.to_string(),
        ]);
        all.extend(args.iter().map(|arg| arg.to_string()));
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn flake_refs_use_the_path_accessor() {
        let ui = Ui::new(true, true);
        let nix = Nix::new(&ui, Path::new("/tmp/repo"), "anix");
        assert_eq!(nix.flake(), "path:/tmp/repo");
        assert_eq!(nix.input(), "nixpkgs");
    }

    #[test]
    fn mac_uses_the_pinned_channel() {
        let ui = Ui::new(true, true);
        let nix = Nix::new(&ui, Path::new("/tmp/repo"), "amac");
        assert_eq!(nix.input(), "nixpkgs-2605");
    }
}
