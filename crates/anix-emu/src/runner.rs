//! Standalone guest runner.
//!
//! [`run_image`] boots one static aarch64 ELF image through the same loader,
//! process, kernel and VFS pieces the rest of the runtime uses, runs it to
//! exit or instruction-budget exhaustion, and returns the guest exit status,
//! fault information, instruction count and captured terminal output.
//!
//! [`RunnerOptions`] carries the guest root, `argv`, `envp`, optional
//! instruction budget and `ET_DYN` load bias. The host side is
//! [`HeadlessHost`], so guest writes to descriptors 1 and 2 are captured for
//! the caller and guest reads from standard input see end of file.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use crate::host::HeadlessHost;
use crate::loader::{self, LoadError, DEFAULT_STACK_SIZE, DEFAULT_STACK_TOP};
use crate::memory::{AddressSpace, PAGE_SIZE};
use crate::process::{Process, RunOutcome};
use crate::syscall::Kernel;
use crate::vfs::Vfs;

/// Default load bias applied to `ET_DYN` images.
///
/// A non-zero bias keeps position-independent images away from address zero,
/// so a guest null pointer is never a valid mapping.
pub const DEFAULT_LOAD_BIAS: u64 = 0x0040_0000;

/// Process id the guest sees from `getpid`.
const GUEST_PID: u32 = 1;

/// Default initial heap size mapped for the program break.
pub const DEFAULT_HEAP_SIZE: u64 = 16 * 1024 * 1024;

/// Configuration for a standalone guest run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunnerOptions {
    /// Host directory backing the guest filesystem root.
    pub root: PathBuf,
    /// Guest `argv`, including `argv[0]`.
    pub argv: Vec<String>,
    /// Guest `envp` entries, each formatted as `KEY=VALUE`.
    pub env: Vec<String>,
    /// Stop after this many guest instructions when set.
    pub max_instructions: Option<u64>,
    /// Load bias added to `ET_DYN` images; ignored for `ET_EXEC`.
    pub load_bias: u64,
    /// Initial heap bytes mapped for `brk` after the loaded image.
    pub heap_size: u64,
}

impl RunnerOptions {
    /// Creates options rooted at `root` with the default load bias.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            argv: Vec::new(),
            env: Vec::new(),
            max_instructions: None,
            load_bias: DEFAULT_LOAD_BIAS,
            heap_size: DEFAULT_HEAP_SIZE,
        }
    }
}

impl Default for RunnerOptions {
    fn default() -> Self {
        Self::new(".")
    }
}

/// Outcome of a completed standalone run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunResult {
    /// Guest exit status, or zero when the guest did not exit (budget
    /// exhaustion).
    pub exit_status: i32,
    /// Whether the guest stopped because of a CPU or memory fault.
    pub faulted: bool,
    /// Human-readable fault description when `faulted` is true.
    pub fault: Option<String>,
    /// Number of guest instructions executed.
    pub instructions: u64,
    /// Whether the instruction budget ran out before the guest exited.
    pub budget_exhausted: bool,
    /// Bytes the guest wrote to standard output.
    pub stdout: Vec<u8>,
    /// Bytes the guest wrote to standard error.
    pub stderr: Vec<u8>,
}

/// A failed standalone run before the guest could be executed.
#[derive(Debug)]
pub enum RunError {
    /// The guest root or program image could not be read.
    Io(io::Error),
    /// The ELF image, its segments, or the initial stack were rejected.
    Load(LoadError),
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::Load(err) => write!(f, "load error: {err}"),
        }
    }
}

impl std::error::Error for RunError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Load(err) => Some(err),
        }
    }
}

impl From<io::Error> for RunError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<LoadError> for RunError {
    fn from(err: LoadError) -> Self {
        Self::Load(err)
    }
}

/// Loads and runs `image` as a static aarch64 Linux ELF.
///
/// The image is loaded into a fresh address space with `options.load_bias`
/// applied to `ET_DYN` images, the initial stack is built from
/// `options.argv`, `options.env` and the image's auxiliary vector, and the
/// guest runs until it exits, faults, or reaches `options.max_instructions`.
pub fn run_image(image: &[u8], options: &RunnerOptions) -> Result<RunResult, RunError> {
    run_image_with_exe(image, options, None)
}

fn run_image_with_exe(
    image: &[u8],
    options: &RunnerOptions,
    guest_exe: Option<&Path>,
) -> Result<RunResult, RunError> {
    let vfs = Vfs::new(&options.root)?;
    let mut memory = AddressSpace::new();
    let loaded = loader::load(image, &mut memory, options.load_bias)?;
    let sp = loader::build_initial_stack(
        &mut memory,
        DEFAULT_STACK_TOP,
        DEFAULT_STACK_SIZE,
        &options.argv,
        &options.env,
        &loaded.auxv(),
    )?;

    let heap_base = loaded
        .end
        .checked_add(PAGE_SIZE - 1)
        .map(|end| end & !(PAGE_SIZE - 1))
        .ok_or(LoadError::Memory(crate::memory::MemoryError::OutOfRange {
            addr: loaded.end,
            len: PAGE_SIZE,
        }))?;
    let mut process = Process::new(GUEST_PID, memory, loaded.entry, sp);
    if let Some(guest_exe) = guest_exe {
        process.set_exe_path(guest_exe);
    }
    process.set_argv(
        options
            .argv
            .iter()
            .map(|arg| arg.as_bytes().to_vec())
            .collect(),
    );
    process.set_environment(
        options
            .env
            .iter()
            .map(|entry| entry.as_bytes().to_vec())
            .collect(),
    );
    process
        .enable_heap(heap_base, options.heap_size)
        .map_err(LoadError::Memory)?;
    let mut kernel = Kernel::new(vfs, HeadlessHost::new());

    let mut instructions = 0u64;
    let mut exit_status = 0i32;
    let mut budget_exhausted = false;
    loop {
        if let Some(limit) = options.max_instructions {
            if instructions >= limit {
                budget_exhausted = true;
                break;
            }
        }
        match process.run_slice(1, &mut kernel) {
            RunOutcome::Running => {
                // Every thread is parked. Nothing external can wake the guest
                // except a futex timeout, so pause briefly before trying again
                // instead of spinning.
                thread::sleep(Duration::from_millis(1));
            }
            RunOutcome::BudgetExhausted => {
                instructions = instructions.saturating_add(1);
            }
            RunOutcome::Exited(status) => {
                instructions = instructions.saturating_add(1);
                exit_status = status;
                break;
            }
        }
    }

    let fault = process.fault().map(|err| err.to_string());
    let faulted = fault.is_some();
    let host = kernel.host;
    Ok(RunResult {
        exit_status,
        faulted,
        fault,
        instructions,
        budget_exhausted,
        stdout: host.stdout,
        stderr: host.stderr,
    })
}

/// Reads the guest ELF at `path` and runs it with `options`.
///
/// `path` is first resolved as a guest path under `options.root`, so an
/// absolute guest path starts at the guest root and symlinks stay inside it.
/// If the guest path does not exist, an absolute host path to an existing
/// file is accepted as the program image; the guest still sees
/// `options.root` as its filesystem. When `options.argv` is empty, `argv[0]`
/// defaults to `path`.
pub fn run_file(path: impl AsRef<Path>, options: &RunnerOptions) -> Result<RunResult, RunError> {
    let path = path.as_ref();
    let vfs = Vfs::new(&options.root)?;
    let image = resolve_image_path(&vfs, path)?;
    let bytes = fs::read(&image.host)?;

    if options.argv.is_empty() {
        let mut effective = options.clone();
        effective.argv.push(path.to_string_lossy().into_owned());
        run_image_with_exe(&bytes, &effective, Some(&image.guest))
    } else {
        run_image_with_exe(&bytes, options, Some(&image.guest))
    }
}

struct ResolvedImage {
    host: PathBuf,
    guest: PathBuf,
}

fn resolve_image_path(vfs: &Vfs, path: &Path) -> Result<ResolvedImage, RunError> {
    let resolved = vfs.resolve(Path::new("/"), path);
    if let Ok(resolved) = &resolved {
        if resolved.host.exists() || !path.is_absolute() {
            return Ok(ResolvedImage {
                host: resolved.host.clone(),
                guest: resolved.guest.clone(),
            });
        }
    }
    if path.is_absolute() && path.is_file() {
        return Ok(ResolvedImage {
            host: path.to_path_buf(),
            guest: resolved
                .as_ref()
                .map(|resolved| resolved.guest.clone())
                .unwrap_or_else(|_| path.to_path_buf()),
        });
    }
    match resolved {
        Ok(resolved) => Ok(ResolvedImage {
            host: resolved.host,
            guest: resolved.guest,
        }),
        Err(_) => Err(RunError::Io(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "guest program {} was not found under {}",
                path.display(),
                vfs.root().display()
            ),
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loader::ET_EXEC;
    use crate::test_image::{loop_elf, tiny_elf, TempDir};

    const ET_DYN: u16 = 3;

    fn options(root: &Path) -> RunnerOptions {
        let mut options = RunnerOptions::new(root);
        options.argv = vec!["tiny".to_owned()];
        options
    }

    fn temp_root(tag: &str) -> (TempDir, PathBuf) {
        let temp = TempDir::new(tag);
        let root = temp.path().join("root");
        fs::create_dir_all(&root).unwrap();
        (temp, root)
    }

    #[test]
    fn runs_write_and_exit_vertical_slice() {
        let (_temp, root) = temp_root("runner");
        let mut options = options(&root);
        options.env = vec!["A=B".to_owned()];
        let result = run_image(&tiny_elf(ET_EXEC), &options).unwrap();
        assert_eq!(result.exit_status, 3);
        assert!(!result.faulted);
        assert_eq!(result.fault, None);
        assert!(!result.budget_exhausted);
        assert_eq!(result.instructions, 8);
        assert_eq!(result.stdout, b"ok\n");
        assert!(result.stderr.is_empty());
    }

    #[test]
    fn runs_position_independent_image_with_configured_bias() {
        let (_temp, root) = temp_root("runner-dyn");
        let mut options = options(&root);
        options.load_bias = 0x0020_0000;
        let result = run_image(&tiny_elf(ET_DYN), &options).unwrap();
        assert_eq!(result.exit_status, 3);
        assert_eq!(result.stdout, b"ok\n");
        assert_eq!(result.instructions, 8);
    }

    #[test]
    fn invalid_elf_returns_a_typed_error() {
        let (_temp, root) = temp_root("runner-invalid");
        let options = options(&root);
        let image = b"this is definitely not an ELF image";
        let err = run_image(image, &options).unwrap_err();
        assert!(matches!(err, RunError::Load(LoadError::BadMagic)));
    }

    #[test]
    fn truncated_elf_returns_a_typed_error() {
        let (_temp, root) = temp_root("runner-truncated");
        let options = options(&root);
        let err = run_image(b"short", &options).unwrap_err();
        assert!(matches!(
            err,
            RunError::Load(LoadError::Truncated { needed: 16, len: 5 })
        ));
    }

    #[test]
    fn budget_exhaustion_stops_an_infinite_loop() {
        let (_temp, root) = temp_root("runner-budget");
        let mut options = options(&root);
        options.max_instructions = Some(10);
        let result = run_image(&loop_elf(), &options).unwrap();
        assert!(result.budget_exhausted);
        assert!(!result.faulted);
        assert_eq!(result.instructions, 10);
        assert_eq!(result.exit_status, 0);
        assert!(result.stdout.is_empty());
    }

    #[test]
    fn zero_budget_executes_no_instructions() {
        let (_temp, root) = temp_root("runner-zero-budget");
        let mut options = options(&root);
        options.max_instructions = Some(0);
        let result = run_image(&tiny_elf(ET_EXEC), &options).unwrap();
        assert!(result.budget_exhausted);
        assert_eq!(result.instructions, 0);
        assert!(result.stdout.is_empty());
    }

    #[test]
    fn budget_allows_an_exit_on_the_last_instruction() {
        let (_temp, root) = temp_root("runner-exact-budget");
        let mut options = options(&root);
        options.max_instructions = Some(8);
        let result = run_image(&tiny_elf(ET_EXEC), &options).unwrap();
        assert!(!result.budget_exhausted);
        assert_eq!(result.exit_status, 3);
        assert_eq!(result.instructions, 8);
        assert_eq!(result.stdout, b"ok\n");
    }

    #[test]
    fn run_file_reads_a_guest_path() {
        let (temp, root) = temp_root("runner-file-guest");
        let guest_bin = root.join("bin");
        fs::create_dir_all(&guest_bin).unwrap();
        fs::write(guest_bin.join("tiny"), tiny_elf(ET_EXEC)).unwrap();
        let options = options(&root);
        let result = run_file("/bin/tiny", &options).unwrap();
        assert_eq!(result.exit_status, 3);
        assert_eq!(result.stdout, b"ok\n");
        drop(temp);
    }

    #[test]
    fn run_file_accepts_an_absolute_host_path() {
        let (temp, root) = temp_root("runner-file-host");
        let host_bin = temp.path().join("tiny.elf");
        fs::write(&host_bin, tiny_elf(ET_EXEC)).unwrap();
        let mut options = RunnerOptions::new(&root);
        let result = run_file(&host_bin, &options).unwrap();
        assert_eq!(result.exit_status, 3);
        assert_eq!(result.stdout, b"ok\n");
        options.argv = vec!["custom".to_owned()];
        assert_eq!(run_file(&host_bin, &options).unwrap().exit_status, 3);
    }

    #[test]
    fn run_file_rejects_a_missing_guest_path() {
        let (_temp, root) = temp_root("runner-file-missing");
        let options = options(&root);
        let err = run_file("/bin/missing", &options).unwrap_err();
        assert!(matches!(err, RunError::Io(_)));
        let err = run_file("missing", &options).unwrap_err();
        assert!(matches!(err, RunError::Io(_)));
    }
}
