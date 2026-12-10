use std::ffi::CString;
use std::fs;
use std::io::Write;
use std::os::raw::{c_char, c_int};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::thread::sleep;
use std::time::Duration;

use anyhow::{bail, Context, Result};

use crate::proc::{self, Output};
use crate::secrets;
use crate::ui::{Ran, Ui};

/// A password helper for the first login, when the builder key is not
/// authorized yet. The password lives in a 0600 file inside a 0700 directory.
pub struct Askpass {
    dir: PathBuf,
    password_file: PathBuf,
    helper: PathBuf,
    dir_ptr: *mut c_char,
    password_ptr: *mut c_char,
    helper_ptr: *mut c_char,
}

static ASKPASS_DIR: AtomicPtr<c_char> = AtomicPtr::new(ptr::null_mut());
static ASKPASS_PASSWORD: AtomicPtr<c_char> = AtomicPtr::new(ptr::null_mut());
static ASKPASS_HELPER: AtomicPtr<c_char> = AtomicPtr::new(ptr::null_mut());
static ASKPASS_HOOK: AtomicBool = AtomicBool::new(false);

extern "C" fn cleanup_askpass(signal: c_int) {
    unsafe {
        let password = ASKPASS_PASSWORD.load(Ordering::SeqCst);
        if !password.is_null() {
            libc::unlink(password);
        }
        let helper = ASKPASS_HELPER.load(Ordering::SeqCst);
        if !helper.is_null() {
            libc::unlink(helper);
        }
        let dir = ASKPASS_DIR.load(Ordering::SeqCst);
        if !dir.is_null() {
            libc::rmdir(dir);
        }
        // The handler is installed process-wide and is never removed. Return
        // normally and every later Ctrl-C during the Mac waits would be
        // swallowed. Exit as the shell convention requires.
        libc::_exit(128 + signal);
    }
}

fn install_askpass_cleanup() {
    if ASKPASS_HOOK.swap(true, Ordering::SeqCst) {
        return;
    }
    unsafe {
        libc::signal(libc::SIGINT, cleanup_askpass as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, cleanup_askpass as *const () as libc::sighandler_t);
        libc::signal(libc::SIGHUP, cleanup_askpass as *const () as libc::sighandler_t);
    }
}

fn c_path(path: &Path) -> Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .with_context(|| format!("path contains a NUL: {}", path.display()))
}

fn publish(slot: &AtomicPtr<c_char>, path: &Path) -> Result<*mut c_char> {
    let pointer = c_path(path)?.into_raw();
    let old = slot.swap(pointer, Ordering::SeqCst);
    if !old.is_null() {
        unsafe {
            drop(CString::from_raw(old));
        }
    }
    Ok(pointer)
}

fn clear(slot: &AtomicPtr<c_char>, pointer: *mut c_char) {
    if slot.load(Ordering::SeqCst) != pointer {
        return;
    }
    slot.store(ptr::null_mut(), Ordering::SeqCst);
    unsafe {
        drop(CString::from_raw(pointer));
    }
}

pub(crate) fn suffix() -> String {
    use std::io::Read as _;
    if let Ok(mut file) = fs::File::open("/dev/urandom") {
        let mut bytes = [0u8; 16];
        if file.read_exact(&mut bytes).is_ok() {
            return bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        }
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("{}-{nanos}", std::process::id())
}

impl Askpass {
    pub fn new(password: &str) -> Result<Self> {
        let dir = {
            let mut created = None;
            for _ in 0..8 {
                let candidate = std::env::temp_dir().join(format!("anix-askpass-{}", suffix()));
                match fs::DirBuilder::new().mode(0o700).create(&candidate) {
                    Ok(()) => {
                        created = Some(candidate);
                        break;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => {
                        return Err(error)
                            .with_context(|| format!("could not create {}", candidate.display()));
                    }
                }
            }
            created.context("could not create a private askpass directory")?
        };

        let password_file = dir.join("password");
        let helper = dir.join("askpass");
        // Publish the paths before any secret is written, so a signal in the
        // window still removes the files and directory.
        let dir_ptr = publish(&ASKPASS_DIR, &dir)?;
        let password_ptr = publish(&ASKPASS_PASSWORD, &password_file)?;
        let helper_ptr = publish(&ASKPASS_HELPER, &helper)?;
        let value = Self {
            dir,
            password_file,
            helper,
            dir_ptr,
            password_ptr,
            helper_ptr,
        };
        install_askpass_cleanup();

        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&value.password_file)
            .with_context(|| format!("could not create {}", value.password_file.display()))?;
        file.write_all(format!("{password}\n").as_bytes())?;
        file.sync_all()?;
        fs::write(
            &value.helper,
            "#!/bin/sh\nexec cat \"$(dirname \"$0\")/password\"\n",
        )?;
        fs::set_permissions(&value.helper, fs::Permissions::from_mode(0o700))?;
        Ok(value)
    }

    fn env(&self) -> Vec<(String, String)> {
        vec![
            (
                "SSH_ASKPASS".to_string(),
                self.dir.join("askpass").display().to_string(),
            ),
            ("SSH_ASKPASS_REQUIRE".to_string(), "force".to_string()),
            (
                "DISPLAY".to_string(),
                std::env::var("DISPLAY").unwrap_or_else(|_| ":0".to_string()),
            ),
        ]
    }
}

impl Drop for Askpass {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
        clear(&ASKPASS_DIR, self.dir_ptr);
        clear(&ASKPASS_PASSWORD, self.password_ptr);
        clear(&ASKPASS_HELPER, self.helper_ptr);
    }
}

/// SSH to one Mac, with key-only and password-capable helpers.
pub struct Remote<'a> {
    ui: &'a Ui,
    pub host: String,
    pub user: String,
    key: Option<PathBuf>,
}

impl<'a> Remote<'a> {
    pub fn new(ui: &'a Ui, host: &str, user: &str) -> Result<Self> {
        Self::with_key(ui, host, user, Some(secrets::builder_key()?))
    }

    pub fn with_key(
        ui: &'a Ui,
        host: &str,
        user: &str,
        key: Option<PathBuf>,
    ) -> Result<Self> {
        Ok(Self {
            ui,
            host: host.to_string(),
            user: user.to_string(),
            key,
        })
    }

    pub fn target(&self) -> String {
        format!("{}@{}", self.user, self.host)
    }

    fn key_args(&self, tty: bool) -> Vec<String> {
        let mut args: Vec<String> = [
            ("-o", "BatchMode=yes"),
            ("-o", "ConnectTimeout=8"),
            ("-o", "StrictHostKeyChecking=accept-new"),
            ("-o", "ControlPath=none"),
            ("-o", "PasswordAuthentication=no"),
            ("-o", "KbdInteractiveAuthentication=no"),
            ("-o", "PreferredAuthentications=publickey"),
        ]
        .iter()
        .flat_map(|(flag, value)| [flag.to_string(), value.to_string()])
        .collect();
        if let Some(key) = &self.key {
            args.push("-i".to_string());
            args.push(key.display().to_string());
        }
        if tty {
            args.push("-tt".to_string());
        }
        args.push(self.target());
        args
    }

    fn password_args(&self) -> Vec<String> {
        let mut args: Vec<String> = vec![
            "-o".to_string(),
            "BatchMode=no".to_string(),
            "-o".to_string(),
            "ConnectTimeout=8".to_string(),
            "-o".to_string(),
            "StrictHostKeyChecking=accept-new".to_string(),
            "-o".to_string(),
            "NumberOfPasswordPrompts=1".to_string(),
            "-o".to_string(),
            "PreferredAuthentications=password,keyboard-interactive,publickey".to_string(),
        ];
        if let Some(key) = &self.key {
            args.push("-i".to_string());
            args.push(key.display().to_string());
        }
        args.push(self.target());
        args
    }

    /// Run a remote command on a tty so its `sudo` can prompt.
    pub fn key_run_tty<S: AsRef<str>>(&self, command: &[S]) -> Result<Ran> {
        let mut args = self.key_args(true);
        args.extend(command.iter().map(|part| part.as_ref().to_string()));
        self.ui.run("ssh", &args)
    }

    /// True when key-only SSH works.
    pub fn key_ok(&self) -> bool {
        self.key_capture(&["true"])
            .map(|output| output.success())
            .unwrap_or(false)
    }

    pub fn key_run<S: AsRef<str>>(&self, command: &[S]) -> Result<Ran> {
        let mut args = self.key_args(false);
        args.extend(command.iter().map(|part| part.as_ref().to_string()));
        self.ui.run("ssh", &args)
    }

    pub fn key_capture<S: AsRef<str>>(&self, command: &[S]) -> Result<Output> {
        let mut args = self.key_args(false);
        args.extend(command.iter().map(|part| part.as_ref().to_string()));
        self.ui.capture("ssh", &args)
    }

    /// Run a remote command with `input` on stdin, key-only.
    pub fn key_run_stdin(&self, command: &str, input: &[u8]) -> Result<Ran> {
        if self.ui.dry_run {
            self.ui
                .would(&format!("run on {}: {command}", self.host));
            return Ok(Ran::Skipped);
        }
        let args = self.args_with_command(&self.key_args(false), command);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let output = proc::run_with_stdin("ssh", &refs, &[], input)?;
        Ok(Ran::Status(output.status))
    }

    /// Try one password login. The password must already be in `askpass`.
    pub fn password_run(&self, askpass: &Askpass, command: &str) -> Result<Output> {
        let args = self.args_with_command(&self.password_args(), command);
        let env_owned = askpass.env();
        let env: Vec<(&str, &str)> = env_owned
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        proc::run_with("ssh", &refs, proc::Mode::Capture, &env)
    }

    pub fn password_run_stdin(
        &self,
        askpass: &Askpass,
        command: &str,
        input: &[u8],
    ) -> Result<Output> {
        let args = self.args_with_command(&self.password_args(), command);
        let env_owned = askpass.env();
        let env: Vec<(&str, &str)> = env_owned
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        proc::run_capture_stdin("ssh", &refs, &env, input)
    }

    /// One sudo phase: authenticate once, then run `script` with sudo cached.
    pub fn sudo(&self, password: &str, script: &str) -> Result<Ran> {
        let command = sudo_phase_command();
        self.tty_phase(password, command, Some(script))
    }

    /// Like `sudo`, but keep the script's output for verification.
    pub fn sudo_capture(&self, password: &str, script: &str) -> Result<Output> {
        let command = sudo_phase_command();
        self.tty_phase_capture(password, command, script)
    }

    /// Auto-login needs the password twice: sudo, then sysadminctl's stdin.
    pub fn autologin(&self, password: &str) -> Result<Ran> {
        let command = format!(
            "set -eu; stty -echo 2>/dev/null || true; \
             IFS= read -r anix_mac_ignored || true; \
             IFS= read -r anix_mac_password || {{ printf \"error: could not read mac-login-password\\n\" >&2; exit 1; }}; \
             stty echo 2>/dev/null || true; printf \"\\n\"; \
             printf \"%s\\n\" \"$anix_mac_password\" | sudo -S -v >/dev/null || {{ printf \"error: sudo rejected mac-login-password\\n\" >&2; exit 1; }}; \
             printf \"%s\\n\" \"$anix_mac_password\" | sudo sysadminctl -autologin set -userName {} -password -; \
             rc=$?; unset anix_mac_ignored anix_mac_password; exit $rc",
            shell_word(&self.user)
        );
        self.tty_phase(password, &command, None)
    }

    /// Copy repository members into a remote directory over one tar pipe.
    pub fn copy(&self, root: &Path, members: &[&str], remote: &str) -> Result<()> {
        self.copy_excluding(root, members, &[], remote)
    }

    /// Like `copy`, but tar leaves out `excludes` (archive-root relative).
    pub fn copy_excluding(
        &self,
        root: &Path,
        members: &[&str],
        excludes: &[&str],
        remote: &str,
    ) -> Result<()> {
        if self.ui.dry_run {
            self.ui.would(&format!(
                "copy {} to {remote} on {}",
                members.join(" "),
                self.host
            ));
            return Ok(());
        }
        let mut tar = Command::new("tar");
        tar.arg("-C").arg(root).arg("-cf").arg("-");
        for exclude in excludes {
            tar.arg(format!("--exclude={exclude}"));
        }
        tar.args(members).stdout(Stdio::piped());
        let mut tar = tar.spawn().context("could not start tar")?;
        let stdout = tar.stdout.take().context("tar produced no stdout")?;

        let mut args = self.key_args(false);
        args.push(remote.to_string());
        let mut ssh = Command::new("ssh");
        ssh.args(&args)
            .stdin(Stdio::from(stdout))
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        let ssh_status = ssh.status().context("could not run ssh")?;
        let tar_status = tar.wait().context("could not wait for tar")?;
        if !tar_status.success() || !ssh_status.success() {
            bail!("copying {} to {} failed", members.join(" "), self.host);
        }
        Ok(())
    }

    fn args_with_command(&self, base: &[String], command: &str) -> Vec<String> {
        let mut args = base.to_vec();
        args.push(command.to_string());
        args
    }

    fn tty_phase(&self, password: &str, command: &str, script: Option<&str>) -> Result<Ran> {
        if self.ui.dry_run {
            self.ui
                .would(&format!("run a sudo phase on {}", self.host));
            return Ok(Ran::Skipped);
        }
        let args = self.args_with_command(&self.key_args(true), command);
        let mut child = Command::new("ssh")
            .args(&args)
            .stdin(Stdio::piped())
            .spawn()
            .context("could not run ssh")?;
        write_phase_input(&mut child, password, script)?;
        let status = child.wait().context("could not wait for ssh")?;
        Ok(Ran::Status(status))
    }

    fn tty_phase_capture(&self, password: &str, command: &str, script: &str) -> Result<Output> {
        if self.ui.dry_run {
            self.ui
                .would(&format!("run a sudo phase on {}", self.host));
            return Ok(Output {
                status: success_status(),
                stdout: String::new(),
                stderr: String::new(),
            });
        }
        let args = self.args_with_command(&self.key_args(true), command);
        let mut child = Command::new("ssh")
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("could not run ssh")?;
        write_phase_input(&mut child, password, Some(script))?;
        let output = child.wait_with_output().context("could not wait for ssh")?;
        Ok(Output {
            status: output.status,
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

fn sudo_phase_command() -> &'static str {
    "set -eu; stty -echo 2>/dev/null || true; \
     IFS= read -r anix_mac_ignored || true; \
     IFS= read -r anix_mac_password || { printf \"error: could not read mac-login-password\\n\" >&2; exit 1; }; \
     stty echo 2>/dev/null || true; printf \"\\n\"; \
     export ANIX_MAC_SUDO_PASSWORD=\"$anix_mac_password\"; \
     unset anix_mac_ignored anix_mac_password; exec bash -s"
}

/// The remote stty needs a moment before the password arrives; the leading
/// blank line is consumed while echo may still be on.
fn write_phase_input(
    child: &mut std::process::Child,
    password: &str,
    script: Option<&str>,
) -> Result<()> {
    // `sudo_phase_command` ends in `exec bash -s`, so bash reads the script
    // from stdin and then waits for EOF. Keep the handle until the script is
    // written, then close it; otherwise the SSH phase hangs at a bash prompt
    // after the script has already run.
    let mut stdin = child.stdin.take().context("ssh has no stdin")?;
    stdin.write_all(b"\n")?;
    stdin.flush()?;
    sleep(Duration::from_secs(1));
    stdin.write_all(password.as_bytes())?;
    stdin.write_all(b"\n")?;
    if let Some(script) = script {
        // macOS sudo timestamps are per-tty, and `sudo -S -v` here runs on a
        // pipe, so a later `sudo` on the tty still prompts. Make every sudo
        // in the script read the password from the environment instead.
        stdin.write_all(
            b"sudo() { printf '%s\\n' \"$ANIX_MAC_SUDO_PASSWORD\" | command sudo -S \"$@\"; }\n",
        )?;
        stdin.write_all(script.as_bytes())?;
        if !script.ends_with('\n') {
            stdin.write_all(b"\n")?;
        }
        // `ssh -tt` keeps a pty on stdin, so `bash -s` stays interactive after
        // the script instead of seeing EOF. Make it leave.
        stdin.write_all(b"unset ANIX_MAC_SUDO_PASSWORD\nexit\n")?;
    }
    stdin.flush()?;
    drop(stdin);
    Ok(())
}

pub(crate) fn shell_word(value: &str) -> String {
    if value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

fn success_status() -> std::process::ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    std::process::ExitStatus::from_raw(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn askpass_files_are_private() {
        let askpass = Askpass::new("secret value").unwrap();
        let dir_mode = fs::metadata(askpass.dir.as_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let password_mode = fs::metadata(askpass.dir.join("password"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(password_mode, 0o600);
        assert_eq!(
            fs::read_to_string(askpass.dir.join("password")).unwrap(),
            "secret value\n"
        );
    }

    #[test]
    fn askpass_directory_is_removed_on_drop() {
        let path = {
            let askpass = Askpass::new("x").unwrap();
            askpass.dir.clone()
        };
        assert!(!path.exists());
    }

    #[test]
    fn targets_and_words_are_built_safely() {
        let ui = Ui::new(true, true);
        let remote = Remote::new(&ui, "amac", "winona").unwrap();
        assert_eq!(remote.target(), "winona@amac");
        assert_eq!(shell_word("winona"), "winona");
        assert_eq!(shell_word("two words"), "'two words'");
    }
}
