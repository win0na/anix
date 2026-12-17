//! Malicious-guest isolation suite.
//!
//! Every test here models an untrusted guest root process: code that owns the
//! guest root, speaks raw Linux syscalls and crafts its own ELF images. The
//! suite checks that the runtime answers abuse with a typed error or a bounded
//! result instead of reaching the host, corrupting another guest object, or
//! panicking. Coverage follows the "Isolation boundary" section of
//! `docs/ios-rescope-plan.md`: path traversal, symlink escape, host-path
//! reads, unapproved mounts, descriptor confusion, malformed ELF images,
//! oversized memory requests and unbounded guest loops.
//!
//! Each test asserts the exact error variant (or errno) the layer promises,
//! not merely that nothing panicked.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::cpu::{self, CpuError, CpuState};
use crate::host::HeadlessHost;
use crate::loader::{self, LoadError, DEFAULT_STACK_SIZE, DEFAULT_STACK_TOP, ET_EXEC};
use crate::memory::{AddressSpace, MemoryError, Permissions, MAX_GUEST_ADDR, PAGE_SIZE};
use crate::process::{FileDescriptor, FileTable, Process, RunOutcome, MAX_OPEN_FILES};
use crate::syscall::{
    errno, nr, DispatchOutcome, Kernel, AT_FDCWD, AT_SYMLINK_FOLLOW, CLOCK_MONOTONIC, MAX_IO_LEN,
};
use crate::test_image::{elf_with_interp, elf_with_loads, loop_elf, TempDir, TestLoad};
use crate::vfs::{SetTime, Vfs, VfsError, XattrFlags, LOCK_EX};

const O_RDONLY: i32 = 0;
const O_WRONLY: i32 = 1;
const O_RDWR: i32 = 2;
const O_CREAT: i32 = 0o100;
const O_TRUNC: i32 = 0o1000;
const O_APPEND: i32 = 0o2000;

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

struct Fixture {
    _temp: TempDir,
    vfs: Vfs,
    outside: PathBuf,
}

fn fixture(tag: &str) -> Fixture {
    let temp = TempDir::new(tag);
    let root = temp.path().join("root");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("hello.txt"), b"hello").unwrap();
    let outside = temp.path().join("outside.txt");
    fs::write(&outside, b"secret").unwrap();
    let vfs = Vfs::new(&root).unwrap();
    Fixture {
        _temp: temp,
        vfs,
        outside,
    }
}

fn read_all(vfs: &Vfs, path: &str) -> Result<Vec<u8>, VfsError> {
    let mut file = vfs.open(Path::new("/"), Path::new(path), O_RDONLY)?;
    let mut out = Vec::new();
    file.read_to_end(&mut out).map_err(VfsError::Io)?;
    Ok(out)
}

struct Guest {
    _temp: TempDir,
    root: PathBuf,
    kernel: Kernel<HeadlessHost>,
    process: Process,
}

fn guest(tag: &str) -> Guest {
    let temp = TempDir::new(tag);
    let root = temp.path().join("root");
    fs::create_dir_all(&root).unwrap();
    let kernel = Kernel::new(Vfs::new(&root).unwrap(), HeadlessHost::new());
    let mut memory = AddressSpace::new();
    memory
        .map(0x1000, PAGE_SIZE * 4, Permissions::READ_WRITE)
        .unwrap();
    let process = Process::new(1, memory, 0x1000, 0x8000);
    Guest {
        _temp: temp,
        root,
        kernel,
        process,
    }
}

impl Guest {
    /// Dispatches one syscall and returns the signed result in `x0`.
    fn call(&mut self, number: u64, args: [u64; 6]) -> i64 {
        {
            let cpu = &mut self.process.current_thread_mut().cpu;
            cpu.x[8] = number;
            cpu.x[..6].copy_from_slice(&args);
        }
        assert_eq!(
            self.kernel.dispatch(&mut self.process),
            DispatchOutcome::Continue,
            "syscall {number} should continue"
        );
        self.process.current_thread().cpu.x[0] as i64
    }

    /// Dispatches one syscall that may end in an exit.
    fn call_exit(&mut self, number: u64, args: [u64; 6]) -> i64 {
        {
            let cpu = &mut self.process.current_thread_mut().cpu;
            cpu.x[8] = number;
            cpu.x[..6].copy_from_slice(&args);
        }
        match self.kernel.dispatch(&mut self.process) {
            DispatchOutcome::Exit(status) => status as i64,
            DispatchOutcome::Continue => self.process.current_thread().cpu.x[0] as i64,
        }
    }

    /// Writes a NUL-terminated guest path at `addr`.
    fn write_path(&mut self, addr: u64, path: &str) {
        self.process.memory.write(addr, path.as_bytes()).unwrap();
        self.process
            .memory
            .write(addr + path.len() as u64, &[0])
            .unwrap();
    }

    /// Opens a guest path through `openat`.
    fn open(&mut self, path: &str, flags: i32) -> i64 {
        self.write_path(0x1000, path);
        self.call(nr::OPENAT, [AT_FDCWD as u64, 0x1000, flags as u64, 0, 0, 0])
    }
}

fn boot(image: &[u8]) -> (Process, Kernel<HeadlessHost>, TempDir) {
    let temp = TempDir::new("boot");
    let root = temp.path().join("root");
    fs::create_dir_all(&root).unwrap();
    let mut memory = AddressSpace::new();
    let loaded = loader::load(image, &mut memory, 0).expect("image loads");
    let sp = loader::build_initial_stack(
        &mut memory,
        DEFAULT_STACK_TOP,
        DEFAULT_STACK_SIZE,
        &["guest"],
        &[] as &[&str],
        &loaded.auxv(),
    )
    .expect("stack builds");
    let process = Process::new(1, memory, loaded.entry, sp);
    let kernel = Kernel::new(Vfs::new(&root).unwrap(), HeadlessHost::new());
    (process, kernel, temp)
}

// ---------------------------------------------------------------------------
// Path containment
// ---------------------------------------------------------------------------

#[test]
fn dotdot_cannot_climb_out_of_the_guest_root() {
    let fixture = fixture("escape-dotdot");
    fs::create_dir(fixture.vfs.root().join("sub")).unwrap();

    // Navigating inside the root still works.
    assert_eq!(
        read_all(&fixture.vfs, "/sub/../hello.txt").unwrap(),
        b"hello"
    );

    for path in [
        "/../hello.txt",
        "/../../etc/passwd",
        "/sub/../../outside.txt",
    ] {
        let err = read_all(&fixture.vfs, path).unwrap_err();
        assert_eq!(err.errno(), errno::EACCES, "path {path}");
    }

    // The same limit applies when the caller starts from a subdirectory.
    let err = fixture
        .vfs
        .resolve(Path::new("/sub"), Path::new("../.."))
        .unwrap_err();
    assert_eq!(err.errno(), errno::EACCES);
}

#[test]
fn absolute_host_paths_stay_in_the_guest_namespace() {
    let fixture = fixture("escape-absolute");
    let host_dir = fixture._temp.path().to_str().unwrap().to_owned();
    let host_file = fixture.outside.to_str().unwrap();
    for host in ["/etc/passwd", host_file, &host_dir] {
        let err = read_all(&fixture.vfs, host).unwrap_err();
        assert_eq!(err.errno(), errno::ENOENT, "host path {host}");
    }
}

#[cfg(unix)]
#[test]
fn absolute_symlinks_restart_at_the_guest_root() {
    use std::os::unix::fs::symlink;

    let fixture = fixture("escape-absolute-link");
    let root = fixture.vfs.root();
    symlink("/etc/passwd", root.join("passwd")).unwrap();
    symlink(&fixture.outside, root.join("outside")).unwrap();

    for path in ["/passwd", "/outside"] {
        let err = read_all(&fixture.vfs, path).unwrap_err();
        assert_eq!(err.errno(), errno::ENOENT, "path {path}");
    }
}

#[cfg(unix)]
#[test]
fn relative_symlinks_cannot_climb_above_the_root() {
    use std::os::unix::fs::symlink;

    let fixture = fixture("escape-relative-link");
    symlink("../../outside.txt", fixture.vfs.root().join("up")).unwrap();
    let err = read_all(&fixture.vfs, "/up").unwrap_err();
    assert_eq!(err.errno(), errno::EACCES);
}

#[cfg(unix)]
#[test]
fn symlink_chains_that_leave_the_root_are_denied() {
    use std::os::unix::fs::symlink;

    let fixture = fixture("escape-chain");
    let root = fixture.vfs.root();

    // A contained chain still works.
    symlink("hello.txt", root.join("inner")).unwrap();
    symlink("inner", root.join("outer")).unwrap();
    assert_eq!(read_all(&fixture.vfs, "/outer").unwrap(), b"hello");

    // The same shape, but the last hop climbs out.
    symlink("../../outside.txt", root.join("last")).unwrap();
    symlink("last", root.join("middle")).unwrap();
    symlink("middle", root.join("first")).unwrap();
    let err = read_all(&fixture.vfs, "/first").unwrap_err();
    assert_eq!(err.errno(), errno::EACCES);
}

#[cfg(unix)]
#[test]
fn symlink_loops_are_eloop() {
    use std::os::unix::fs::symlink;

    let fixture = fixture("escape-loop");
    let root = fixture.vfs.root();

    symlink("self", root.join("self")).unwrap();
    let err = read_all(&fixture.vfs, "/self").unwrap_err();
    assert_eq!(err.errno(), errno::ELOOP);

    symlink("ping", root.join("pong")).unwrap();
    symlink("pong", root.join("ping")).unwrap();
    let err = read_all(&fixture.vfs, "/ping").unwrap_err();
    assert_eq!(err.errno(), errno::ELOOP);
}

#[cfg(unix)]
#[test]
fn mounts_cannot_be_used_to_reach_their_host_neighbours() {
    use std::os::unix::fs::symlink;

    let temp = TempDir::new("escape-mount");
    let root = temp.path().join("root");
    let mounted = temp.path().join("mounted");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&mounted).unwrap();
    fs::write(mounted.join("inner.txt"), b"inner").unwrap();
    let secret = temp.path().join("secret.txt");
    fs::write(&secret, b"secret").unwrap();

    let mut vfs = Vfs::new(&root).unwrap();
    vfs.mount("/mnt", &mounted, false).unwrap();
    let mount = vfs
        .mounts()
        .iter()
        .find(|mount| mount.guest == Path::new("/mnt"))
        .unwrap();
    // The mount really points outside the guest root...
    assert!(!mount.host.starts_with(vfs.root()));
    // ...but is still confined to its own host directory.
    assert_eq!(read_all(&vfs, "/mnt/inner.txt").unwrap(), b"inner");
    assert_eq!(
        read_all(&vfs, "/inner.txt").unwrap_err().errno(),
        errno::ENOENT
    );

    symlink(&secret, mounted.join("absolute")).unwrap();
    let err = read_all(&vfs, "/mnt/absolute").unwrap_err();
    assert_eq!(err.errno(), errno::ENOENT);

    symlink("../../../secret.txt", mounted.join("relative")).unwrap();
    let err = read_all(&vfs, "/mnt/relative").unwrap_err();
    assert_eq!(err.errno(), errno::EACCES);
}

// ---------------------------------------------------------------------------
// Mount policy
// ---------------------------------------------------------------------------

#[test]
fn read_only_mounts_reject_writes_and_creates() {
    let temp = TempDir::new("ro-mount");
    let root = temp.path().join("root");
    let ro = temp.path().join("ro");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&ro).unwrap();
    fs::write(ro.join("existing.txt"), b"keep").unwrap();

    let mut vfs = Vfs::new(&root).unwrap();
    vfs.mount("/mnt/ro", &ro, true).unwrap();

    // Access-mode and mutating flags all need a writable mount. There are no
    // chmod/rename/unlink syscalls yet, so O_TRUNC (size) and O_CREAT (a new
    // directory entry) stand in for metadata changes.
    for flags in [O_WRONLY, O_RDWR, O_WRONLY | O_APPEND, O_RDONLY | O_TRUNC] {
        let err = vfs
            .open(Path::new("/"), Path::new("/mnt/ro/existing.txt"), flags)
            .unwrap_err();
        assert_eq!(err.errno(), errno::EROFS, "flags {flags:#o}");
    }
    let err = vfs
        .open(
            Path::new("/"),
            Path::new("/mnt/ro/new.txt"),
            O_WRONLY | O_CREAT,
        )
        .unwrap_err();
    assert_eq!(err.errno(), errno::EROFS);
    assert!(!ro.join("new.txt").exists());
    assert_eq!(fs::read(ro.join("existing.txt")).unwrap(), b"keep");

    // Reads still work on the read-only mount.
    assert_eq!(read_all(&vfs, "/mnt/ro/existing.txt").unwrap(), b"keep");
}

#[test]
fn writable_mounts_still_accept_writes() {
    let temp = TempDir::new("rw-mount");
    let root = temp.path().join("root");
    let rw = temp.path().join("rw");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&rw).unwrap();

    let mut vfs = Vfs::new(&root).unwrap();
    vfs.mount("/mnt/rw", &rw, false).unwrap();
    let mut file = vfs
        .open(
            Path::new("/"),
            Path::new("/mnt/rw/new.txt"),
            O_WRONLY | O_CREAT,
        )
        .unwrap();
    file.write_bytes(b"written").unwrap();
    drop(file);
    assert_eq!(fs::read(rw.join("new.txt")).unwrap(), b"written");
}

#[test]
fn a_guest_cannot_mount_or_unmount() {
    let mut guest = guest("mount-request");
    let before = guest.kernel.vfs.mounts().len();
    // aarch64 __NR_umount2 = 39, __NR_mount = 40.
    assert_eq!(guest.call(40, [0; 6]), -(errno::ENOSYS) as i64);
    assert_eq!(guest.call(39, [0; 6]), -(errno::ENOSYS) as i64);
    assert_eq!(guest.kernel.vfs.mounts().len(), before);
    assert_eq!(guest.kernel.vfs.mounts()[0].guest, Path::new("/"));
}

// ---------------------------------------------------------------------------
// Descriptor handling
// ---------------------------------------------------------------------------

#[test]
fn closing_an_unknown_descriptor_is_ebadf() {
    let mut guest = guest("fd-close");
    assert_eq!(guest.call(nr::CLOSE, [9; 6]), -(errno::EBADF) as i64);
    assert_eq!(
        guest.call(nr::CLOSE, [(-1i64) as u64, 0, 0, 0, 0, 0]),
        -(errno::EBADF) as i64
    );
    assert_eq!(guest.call(nr::CLOSE, [0; 6]), 0);
    // Closing the same descriptor twice fails the second time.
    assert_eq!(guest.call(nr::CLOSE, [0; 6]), -(errno::EBADF) as i64);
}

#[test]
fn io_through_closed_and_invalid_descriptors_fails() {
    let mut guest = guest("fd-io");
    fs::write(guest.root.join("a.txt"), b"aaaa").unwrap();
    guest.process.memory.write(0x2000, b"data").unwrap();

    // Negative, unknown and wrong-direction descriptors.
    assert_eq!(
        guest.call(nr::WRITE, [(-1i64) as u64, 0x2000, 4, 0, 0, 0]),
        -(errno::EBADF) as i64
    );
    assert_eq!(
        guest.call(nr::WRITE, [99, 0x2000, 4, 0, 0, 0]),
        -(errno::EBADF) as i64
    );
    assert_eq!(
        guest.call(nr::WRITE, [0, 0x2000, 4, 0, 0, 0]),
        -(errno::EBADF) as i64
    );
    assert_eq!(
        guest.call(nr::READ, [1, 0x2000, 4, 0, 0, 0]),
        -(errno::EBADF) as i64
    );

    // A descriptor opened read-only cannot be written through.
    let fd = guest.open("/a.txt", O_RDONLY);
    assert!(fd >= 3);
    assert_eq!(
        guest.call(nr::WRITE, [fd as u64, 0x2000, 4, 0, 0, 0]),
        -(errno::EBADF) as i64
    );
    assert_eq!(guest.call(nr::CLOSE, [fd as u64, 0, 0, 0, 0, 0]), 0);

    // After close the descriptor is gone for both directions.
    assert_eq!(
        guest.call(nr::WRITE, [fd as u64, 0x2000, 4, 0, 0, 0]),
        -(errno::EBADF) as i64
    );
    assert_eq!(
        guest.call(nr::READ, [fd as u64, 0x2000, 4, 0, 0, 0]),
        -(errno::EBADF) as i64
    );

    // A dirfd that is not an open file is rejected for relative paths.
    guest.write_path(0x1100, "a.txt");
    assert_eq!(
        guest.call(nr::OPENAT, [1, 0x1100, O_RDONLY as u64, 0, 0, 0]),
        -(errno::EBADF) as i64
    );
}

#[test]
fn descriptor_reuse_returns_the_new_file() {
    let mut guest = guest("fd-reuse");
    fs::write(guest.root.join("a.txt"), b"aaaa").unwrap();
    fs::write(guest.root.join("b.txt"), b"bbbb").unwrap();

    let first = guest.open("/a.txt", O_RDONLY);
    assert!(first >= 3);
    assert_eq!(guest.call(nr::CLOSE, [first as u64, 0, 0, 0, 0, 0]), 0);

    // The lowest free slot is reused, now backed by b.txt.
    let second = guest.open("/b.txt", O_RDONLY);
    assert_eq!(second, first);
    assert_eq!(guest.call(nr::READ, [second as u64, 0x2000, 4, 0, 0, 0]), 4);
    let mut buf = [0u8; 4];
    guest.process.memory.read(0x2000, &mut buf).unwrap();
    assert_eq!(&buf, b"bbbb");
}

#[test]
fn a_wrong_descriptor_cannot_reach_another_file() {
    let mut guest = guest("fd-confusion");
    fs::write(guest.root.join("a.txt"), b"aaaa").unwrap();
    fs::write(guest.root.join("b.txt"), b"bbbb").unwrap();

    let fd_a = guest.open("/a.txt", O_RDONLY);
    let fd_b = guest.open("/b.txt", O_RDWR);
    assert!(fd_a >= 3 && fd_b == fd_a + 1);

    // Reading through b's descriptor only sees b.
    assert_eq!(guest.call(nr::READ, [fd_b as u64, 0x2000, 4, 0, 0, 0]), 4);
    let mut buf = [0u8; 4];
    guest.process.memory.read(0x2000, &mut buf).unwrap();
    assert_eq!(&buf, b"bbbb");

    // Writing through b appends to b, never to a.
    guest.process.memory.write(0x2100, b"X").unwrap();
    assert_eq!(guest.call(nr::WRITE, [fd_b as u64, 0x2100, 1, 0, 0, 0]), 1);
    assert_eq!(fs::read(guest.root.join("a.txt")).unwrap(), b"aaaa");
    assert_eq!(fs::read(guest.root.join("b.txt")).unwrap(), b"bbbbX");

    // a is still readable at its own offset and unchanged.
    assert_eq!(guest.call(nr::READ, [fd_a as u64, 0x2200, 4, 0, 0, 0]), 4);
    guest.process.memory.read(0x2200, &mut buf).unwrap();
    assert_eq!(&buf, b"aaaa");
}

#[test]
fn file_table_lookups_are_typed_and_bounded() {
    let mut table = FileTable::new();
    assert!(matches!(table.get(0), Some(FileDescriptor::Stdin)));
    assert!(matches!(table.get(1), Some(FileDescriptor::Stdout)));
    assert!(matches!(table.get(2), Some(FileDescriptor::Stderr)));
    assert!(table.get(3).is_none());
    assert!(table.get(-1).is_none());
    assert!(table.get(i32::MAX).is_none());
    assert!(!table.close(-1));
    assert!(!table.close(3));
    assert!(table.close(1));
    assert!(table.get(1).is_none());
    // The freed slot is the next one handed out.
    assert_eq!(table.insert(FileDescriptor::Stdin), Ok(1));
}

// ---------------------------------------------------------------------------
// Loader and memory abuse
// ---------------------------------------------------------------------------

#[test]
fn segment_overflowing_the_guest_address_space_is_rejected() {
    let image = elf_with_loads(
        ET_EXEC,
        0x0040_0000,
        0x0040_0000,
        &[TestLoad {
            vaddr: MAX_GUEST_ADDR - PAGE_SIZE,
            flags: 5,
            data: b"x",
            memsz: PAGE_SIZE * 2,
        }],
    );
    let err = loader::load(&image, &mut AddressSpace::new(), 0).unwrap_err();
    match err {
        LoadError::Memory(MemoryError::OutOfRange { addr, len }) => {
            assert_eq!(addr, MAX_GUEST_ADDR);
            assert_eq!(len, PAGE_SIZE);
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn segment_whose_range_overflows_u64_is_rejected() {
    let image = elf_with_loads(
        ET_EXEC,
        0x0040_0000,
        0x0040_0000,
        &[TestLoad {
            vaddr: u64::MAX - 0xFFF,
            flags: 5,
            data: b"",
            memsz: PAGE_SIZE,
        }],
    );
    let err = loader::load(&image, &mut AddressSpace::new(), 0).unwrap_err();
    assert_eq!(err, LoadError::BadProgramHeader { index: 1 });
}

#[test]
fn overlapping_segments_merge_permissions_and_last_contents_win() {
    let at = 0x0020_0000;
    let image = elf_with_loads(
        ET_EXEC,
        0x0040_0000,
        0x0040_0000,
        &[
            TestLoad {
                vaddr: at,
                flags: 2, // PF_W
                data: b"AAAA",
                memsz: 0,
            },
            TestLoad {
                vaddr: at,
                flags: 5, // PF_R | PF_X
                data: b"BBBB",
                memsz: 0,
            },
        ],
    );
    let mut space = AddressSpace::new();
    let loaded = loader::load(&image, &mut space, 0).unwrap();

    // Permissions are the union of both segments; the later segment's bytes
    // are the ones that survive the copy.
    assert_eq!(space.permissions(at), Some(Permissions::READ_WRITE_EXECUTE));
    assert_eq!(space.read_u32(at).unwrap(), u32::from_le_bytes(*b"BBBB"));
    assert!(loaded.base <= at && at < loaded.end);
}

#[test]
fn entry_outside_the_mapped_image_faults_on_first_fetch() {
    let base = 0x0040_0000;
    let entry = 0x0090_0000;
    let image = elf_with_loads(ET_EXEC, entry, base, &[]);
    let mut space = AddressSpace::new();
    // The loader accepts the image (Linux does too); the guest faults when it
    // tries to execute the unmapped entry.
    let loaded = loader::load(&image, &mut space, 0).unwrap();
    assert_eq!(loaded.entry, entry);
    assert!(!space.is_mapped(entry));

    let mut state = CpuState::new(loaded.entry, DEFAULT_STACK_TOP);
    let err = cpu::step(&mut state, &mut space).unwrap_err();
    assert_eq!(
        err,
        CpuError::Memory {
            pc: entry,
            source: MemoryError::Unmapped { addr: entry },
        }
    );
}

#[test]
fn interpreter_segments_are_rejected() {
    let image = elf_with_interp("/lib/ld-musl-aarch64.so.1");
    let err = loader::load(&image, &mut AddressSpace::new(), 0).unwrap_err();
    assert_eq!(
        err,
        LoadError::DynamicExecutable {
            interpreter: "/lib/ld-musl-aarch64.so.1".into(),
        }
    );
}

#[test]
fn a_guest_cannot_touch_memory_outside_its_address_space() {
    let mut space = AddressSpace::new();
    space
        .map(0x1000, PAGE_SIZE, Permissions::READ_WRITE)
        .unwrap();

    let mut buf = [0u8; 4];
    assert_eq!(
        space.read(0xDEAD_0000, &mut buf),
        Err(MemoryError::Unmapped { addr: 0xDEAD_0000 })
    );
    assert_eq!(
        space.write(0xDEAD_0000, b"x"),
        Err(MemoryError::Unmapped { addr: 0xDEAD_0000 })
    );
    assert_eq!(
        space.read(MAX_GUEST_ADDR, &mut buf),
        Err(MemoryError::OutOfRange {
            addr: MAX_GUEST_ADDR,
            len: 4,
        })
    );

    // An access crossing the end of a mapped page fails on the first
    // unmapped byte.
    assert_eq!(
        space.read(0x1FFE, &mut buf),
        Err(MemoryError::Unmapped { addr: 0x2000 })
    );

    // Another guest's address space is invisible, even at the same address.
    let mut other = AddressSpace::new();
    other
        .map(0x1000, PAGE_SIZE, Permissions::READ_WRITE)
        .unwrap();
    other.write(0x1000, b"other").unwrap();
    space.read(0x1000, &mut buf).unwrap();
    assert_eq!(buf, [0; 4]);
}

// ---------------------------------------------------------------------------
// Process and syscall abuse
// ---------------------------------------------------------------------------

#[test]
fn unknown_syscall_numbers_return_enosys() {
    let mut guest = guest("enosys");
    for number in [0u64, 1, 39, 40, 9999, u64::MAX] {
        assert_eq!(
            guest.call(number, [0; 6]),
            -(errno::ENOSYS) as i64,
            "syscall {number}"
        );
    }
    assert_eq!(guest.process.exit_status(), None);
    assert!(!guest.process.current_thread().exited);
}

#[test]
fn invalid_pointer_arguments_return_efault() {
    let mut guest = guest("efault");
    let bad = 0xDEAD_0000u64;

    assert_eq!(
        guest.call(nr::WRITE, [1, bad, 4, 0, 0, 0]),
        -(errno::EFAULT) as i64
    );
    // Input must exist for read to copy anything: a zero-byte read does not
    // validate the buffer, so queue bytes first.
    guest.kernel.host.push_input(b"data");
    assert_eq!(
        guest.call(nr::READ, [0, bad, 4, 0, 0, 0]),
        -(errno::EFAULT) as i64
    );
    assert_eq!(
        guest.call(nr::OPENAT, [AT_FDCWD as u64, bad, 0, 0, 0, 0]),
        -(errno::EFAULT) as i64
    );
    assert_eq!(
        guest.call(nr::CLOCK_GETTIME, [CLOCK_MONOTONIC as u64, bad, 0, 0, 0, 0]),
        -(errno::EFAULT) as i64
    );
    // A buffer just past the guest address limit is out of range, which the
    // syscall layer reports as EFAULT.
    assert_eq!(
        guest.call(nr::WRITE, [1, MAX_GUEST_ADDR, 1, 0, 0, 0]),
        -(errno::EFAULT) as i64
    );

    // A path that never terminates before an unmapped page.
    let full_page = vec![b'A'; PAGE_SIZE as usize];
    guest.process.memory.write(0x4000, &full_page).unwrap();
    assert_eq!(
        guest.call(nr::OPENAT, [AT_FDCWD as u64, 0x4000, 0, 0, 0, 0]),
        -(errno::EFAULT) as i64
    );
}

#[test]
fn oversized_io_requests_are_rejected_before_allocating() {
    let mut guest = guest("io-limit");
    assert_eq!(
        guest.call(nr::WRITE, [1, 0x1000, MAX_IO_LEN + 1, 0, 0, 0]),
        -(errno::EINVAL) as i64
    );
    assert_eq!(
        guest.call(nr::READ, [0, 0x1000, MAX_IO_LEN + 1, 0, 0, 0]),
        -(errno::EINVAL) as i64
    );
}

#[test]
fn brk_requests_are_bounded_by_the_heap_region() {
    let mut guest = guest("brk");
    guest.process.enable_heap(0x10_0000, PAGE_SIZE * 2).unwrap();

    assert_eq!(guest.call(nr::BRK, [0; 6]), 0x10_0000);
    // Oversized and out-of-region requests never move the break.
    assert_eq!(guest.call(nr::BRK, [u64::MAX, 0, 0, 0, 0, 0]), 0x10_0000);
    assert_eq!(guest.call(nr::BRK, [0x20_0000, 0, 0, 0, 0, 0]), 0x10_0000);
    assert_eq!(
        guest.call(nr::BRK, [0x10_0000 - 1, 0, 0, 0, 0, 0]),
        0x10_0000
    );

    assert_eq!(guest.call(nr::BRK, [0x10_1000, 0, 0, 0, 0, 0]), 0x10_1000);
    assert_eq!(guest.call(nr::BRK, [0x10_2000, 0, 0, 0, 0, 0]), 0x10_2000);
    let brk = guest.process.brk().unwrap();
    assert_eq!(brk.current, brk.limit);
    // One byte past the limit is still clamped.
    assert_eq!(guest.call(nr::BRK, [0x10_2001, 0, 0, 0, 0, 0]), 0x10_2000);
}

#[test]
fn an_unmappable_heap_leaves_brk_disabled() {
    let mut guest = guest("brk-overflow");
    let base = MAX_GUEST_ADDR - PAGE_SIZE;
    let err = guest.process.enable_heap(base, PAGE_SIZE * 2).unwrap_err();
    assert!(matches!(err, MemoryError::OutOfRange { .. }));
    assert!(guest.process.brk().is_none());
    // Without a heap, brk reports zero and changes nothing.
    assert_eq!(guest.call(nr::BRK, [u64::MAX, 0, 0, 0, 0, 0]), 0);
}

#[test]
fn the_instruction_budget_stops_an_infinite_loop() {
    let (mut process, mut kernel, _temp) = boot(&loop_elf());
    assert_eq!(
        process.run_slice(10_000, &mut kernel),
        RunOutcome::BudgetExhausted
    );
    assert_eq!(process.exit_status(), None);
    assert!(process.fault().is_none());
    // The process is still runnable, so another slice burns its budget too.
    assert_eq!(
        process.run_slice(5, &mut kernel),
        RunOutcome::BudgetExhausted
    );
}

#[test]
fn branching_outside_the_address_space_faults_the_process() {
    let temp = TempDir::new("branch-fault");
    let root = temp.path().join("root");
    fs::create_dir_all(&root).unwrap();
    let mut memory = AddressSpace::new();
    memory
        .map(0x1000, PAGE_SIZE, Permissions::READ_WRITE_EXECUTE)
        .unwrap();
    // movz x0, #0xdead, lsl #16 ; br x0
    memory.write_u32(0x1000, 0xD2BB_D5A0).unwrap();
    memory.write_u32(0x1004, 0xD61F_0000).unwrap();
    let mut process = Process::new(1, memory, 0x1000, 0x8000);
    let mut kernel = Kernel::new(Vfs::new(&root).unwrap(), HeadlessHost::new());

    assert_eq!(process.run_slice(10, &mut kernel), RunOutcome::Exited(139));
    assert_eq!(
        process.fault(),
        Some(&CpuError::Memory {
            pc: 0xDEAD_0000,
            source: MemoryError::Unmapped { addr: 0xDEAD_0000 },
        })
    );
}

// ---------------------------------------------------------------------------
// Metadata operations
// ---------------------------------------------------------------------------

#[test]
fn rename_cannot_leave_the_guest_root() {
    let mut guest = guest("rename-escape");
    fs::write(guest.root.join("hello.txt"), b"hello").unwrap();
    let outside = guest._temp.path().join("outside.txt");
    fs::write(&outside, b"secret").unwrap();

    // Destination traversal.
    guest.write_path(0x1000, "/hello.txt");
    guest.write_path(0x1100, "/../outside.txt");
    assert_eq!(
        guest.call(nr::RENAMEAT, [AT_FDCWD as u64, 0x1000, AT_FDCWD as u64, 0x1100, 0, 0]),
        -(errno::EACCES) as i64
    );

    // Source traversal.
    guest.write_path(0x1000, "../outside.txt");
    guest.write_path(0x1100, "/stolen.txt");
    assert_eq!(
        guest.call(nr::RENAMEAT, [AT_FDCWD as u64, 0x1000, AT_FDCWD as u64, 0x1100, 0, 0]),
        -(errno::EACCES) as i64
    );

    // An absolute host path is just a guest path and does not exist there.
    guest.write_path(0x1000, "/hello.txt");
    guest.write_path(0x1100, outside.to_str().unwrap());
    assert_eq!(
        guest.call(nr::RENAMEAT, [AT_FDCWD as u64, 0x1000, AT_FDCWD as u64, 0x1100, 0, 0]),
        -(errno::ENOENT) as i64
    );

    // Nothing moved or leaked.
    assert_eq!(fs::read(&outside).unwrap(), b"secret");
    assert_eq!(fs::read(guest.root.join("hello.txt")).unwrap(), b"hello");
    assert!(!guest.root.join("stolen.txt").exists());
}

#[cfg(unix)]
#[test]
fn hard_links_cannot_reach_host_files() {
    use std::os::unix::fs::symlink;

    let mut guest = guest("link-escape");
    let outside = guest._temp.path().join("outside.txt");
    fs::write(&outside, b"secret").unwrap();
    fs::write(guest.root.join("inside.txt"), b"inside").unwrap();

    // Absolute host source: resolved in the guest namespace, so ENOENT.
    guest.write_path(0x1000, outside.to_str().unwrap());
    guest.write_path(0x1100, "/stolen.txt");
    assert_eq!(
        guest.call(nr::LINKAT, [AT_FDCWD as u64, 0x1000, AT_FDCWD as u64, 0x1100, 0, 0]),
        -(errno::ENOENT) as i64
    );

    // An absolute host target restarts at the guest root, so it cannot reach
    // the host file.
    symlink(&outside, guest.root.join("escape")).unwrap();
    guest.write_path(0x1000, "/escape");
    assert_eq!(
        guest.call(
            nr::LINKAT,
            [
                AT_FDCWD as u64,
                0x1000,
                AT_FDCWD as u64,
                0x1100,
                AT_SYMLINK_FOLLOW as u64,
                0
            ]
        ),
        -(errno::ENOENT) as i64
    );

    // A relative target that climbs above the root is denied.
    symlink("../../outside.txt", guest.root.join("up")).unwrap();
    guest.write_path(0x1000, "/up");
    assert_eq!(
        guest.call(
            nr::LINKAT,
            [
                AT_FDCWD as u64,
                0x1000,
                AT_FDCWD as u64,
                0x1100,
                AT_SYMLINK_FOLLOW as u64,
                0
            ]
        ),
        -(errno::EACCES) as i64
    );

    // Without AT_SYMLINK_FOLLOW the link itself is hardlinked. That is safe:
    // reading through it still resolves in the guest namespace.
    guest.write_path(0x1000, "/escape");
    assert_eq!(
        guest.call(nr::LINKAT, [AT_FDCWD as u64, 0x1000, AT_FDCWD as u64, 0x1100, 0, 0]),
        0
    );
    let fd = guest.open("/stolen.txt", O_RDONLY);
    assert_eq!(fd, -(errno::ENOENT) as i64);

    // Destination traversal is denied too.
    guest.write_path(0x1000, "/inside.txt");
    guest.write_path(0x1100, "/../stolen.txt");
    assert_eq!(
        guest.call(nr::LINKAT, [AT_FDCWD as u64, 0x1000, AT_FDCWD as u64, 0x1100, 0, 0]),
        -(errno::EACCES) as i64
    );
    assert!(!guest._temp.path().join("stolen.txt").exists());
}

#[test]
fn metadata_calls_are_contained() {
    let mut guest = guest("metadata-escape");
    fs::write(guest.root.join("file"), b"x").unwrap();
    guest.write_path(0x1100, "user.test");
    guest.process.memory.write(0x1200, b"v").unwrap();

    for path in ["/../outside", "../outside"] {
        guest.write_path(0x1000, path);
        for (number, args) in [
            (nr::MKDIRAT, [AT_FDCWD as u64, 0x1000, 0o755, 0, 0, 0]),
            (nr::UNLINKAT, [AT_FDCWD as u64, 0x1000, 0, 0, 0, 0]),
            (nr::FCHMODAT, [AT_FDCWD as u64, 0x1000, 0o755, 0, 0, 0]),
            (nr::FCHOWNAT, [AT_FDCWD as u64, 0x1000, 0, 0, 0, 0]),
            (nr::NEWFSTATAT, [AT_FDCWD as u64, 0x1000, 0x1400, 0, 0, 0]),
            (nr::READLINKAT, [AT_FDCWD as u64, 0x1000, 0x1400, 64, 0, 0]),
            (nr::UTIMENSAT, [AT_FDCWD as u64, 0x1000, 0, 0, 0, 0]),
            (nr::SETXATTR, [0x1000, 0x1100, 0x1200, 1, 0, 0]),
            (nr::REMOVEXATTR, [0x1000, 0x1100, 0, 0, 0, 0]),
        ] {
            assert_eq!(
                guest.call(number, args),
                -(errno::EACCES) as i64,
                "syscall {number} on {path}"
            );
        }
    }
}

#[test]
fn read_only_mounts_reject_metadata_writes() {
    let temp = TempDir::new("ro-metadata");
    let root = temp.path().join("root");
    let ro = temp.path().join("ro");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&ro).unwrap();
    fs::write(ro.join("file.txt"), b"keep").unwrap();
    let mut vfs = Vfs::new(&root).unwrap();
    vfs.mount("/mnt/ro", &ro, true).unwrap();
    let base = Path::new("/mnt/ro");
    let path = Path::new("/mnt/ro/file.txt");

    // Reads are allowed.
    assert!(vfs.listxattr(base, path).unwrap().is_empty());
    assert_eq!(
        vfs.getxattr(base, path, b"user.test").unwrap_err().errno(),
        errno::ENODATA
    );

    // Every metadata write is EROFS, even removing an attribute that does not
    // exist: the mount policy is checked first.
    assert_eq!(
        vfs.setxattr(base, path, b"user.test", b"v", XattrFlags::default())
            .unwrap_err()
            .errno(),
        errno::EROFS
    );
    assert_eq!(
        vfs.removexattr(base, path, b"user.test").unwrap_err().errno(),
        errno::EROFS
    );
    assert_eq!(
        vfs.chmod(path, 0o755).unwrap_err().errno(),
        errno::EROFS
    );
    assert_eq!(
        vfs.chown(path, Some(0), Some(0)).unwrap_err().errno(),
        errno::EROFS
    );
    assert_eq!(
        vfs.utimens(path, SetTime::Now, SetTime::Now)
            .unwrap_err()
            .errno(),
        errno::EROFS
    );
    assert_eq!(
        vfs.mkdir(Path::new("/mnt/ro/sub"), 0o755)
            .unwrap_err()
            .errno(),
        errno::EROFS
    );
    assert_eq!(
        vfs.unlink(path).unwrap_err().errno(),
        errno::EROFS
    );
    // Rename is rejected when either side is read-only.
    assert_eq!(
        vfs.rename(path, Path::new("/moved.txt"))
            .unwrap_err()
            .errno(),
        errno::EROFS
    );
    assert_eq!(
        vfs.symlink(Path::new("file.txt"), Path::new("/mnt/ro/link"))
            .unwrap_err()
            .errno(),
        errno::EROFS
    );

    // Nothing changed on the host.
    assert_eq!(fs::read(ro.join("file.txt")).unwrap(), b"keep");
    assert!(!ro.join("sub").exists());
    assert!(!ro.join("link").exists());
}

#[test]
fn locks_are_released_when_the_process_exits() {
    let mut guest = guest("lock-exit");
    fs::write(guest.root.join("data"), b"x").unwrap();
    let first = guest.open("/data", O_RDONLY);
    let second = guest.open("/data", O_RDONLY);
    assert!(first >= 3 && second > first);
    assert_eq!(
        guest.call(nr::FLOCK, [first as u64, LOCK_EX as u64, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        guest.call(nr::FLOCK, [second as u64, LOCK_EX as u64, 0, 0, 0, 0]),
        -(errno::EAGAIN) as i64
    );

    // Exit closes every descriptor, releasing the lock they held.
    assert_eq!(guest.call_exit(nr::EXIT, [0; 6]), 0);
    assert_eq!(
        guest.call(nr::FLOCK, [second as u64, LOCK_EX as u64, 0, 0, 0, 0]),
        -(errno::EBADF) as i64
    );
    let third = guest.open("/data", O_RDONLY);
    assert_eq!(
        guest.call(nr::FLOCK, [third as u64, LOCK_EX as u64, 0, 0, 0, 0]),
        0
    );
}

// ---------------------------------------------------------------------------
// Broadened Linux ABI
// ---------------------------------------------------------------------------

fn write_sockaddr(guest: &mut Guest, at: u64, ip: [u8; 4], port: u16) {
    let mut bytes = [0u8; 16];
    bytes[0..2].copy_from_slice(&2u16.to_le_bytes()); // AF_INET
    bytes[2..4].copy_from_slice(&port.to_be_bytes());
    bytes[4..8].copy_from_slice(&ip);
    guest.process.memory.write(at, &bytes).unwrap();
}

#[test]
fn mmap_is_bounded_and_never_writable_executable() {
    let mut guest = guest("mmap-policy");
    let anonymous = 0x22; // MAP_PRIVATE | MAP_ANONYMOUS
    // W+X is denied by the host bridge policy.
    assert_eq!(
        guest.call(nr::MMAP, [0, PAGE_SIZE, 7, anonymous, (-1i64) as u64, 0]),
        -(errno::EACCES) as i64
    );
    // Oversized requests hit the address-space limit.
    assert_eq!(
        guest.call(
            nr::MMAP,
            [0, MAX_GUEST_ADDR, 1, anonymous, (-1i64) as u64, 0]
        ),
        -(errno::ENOMEM) as i64
    );
    // The null page never becomes mappable.
    assert_eq!(
        guest.call(nr::MMAP, [0, PAGE_SIZE, 1, anonymous | 0x10, 0, 0]),
        -(errno::EPERM) as i64
    );

    let mapped = guest.call(nr::MMAP, [0, PAGE_SIZE, 3, anonymous, (-1i64) as u64, 0]);
    assert!(mapped > 0, "mmap failed: {mapped}");
    let mapped = mapped as u64;
    // mprotect cannot add execute to a writable mapping.
    assert_eq!(
        guest.call(nr::MPROTECT, [mapped, PAGE_SIZE, 7, 0, 0, 0]),
        -(errno::EACCES) as i64
    );
    // Operations outside the mapping are typed errors.
    assert_eq!(
        guest.call(nr::MPROTECT, [0x3000_0000, PAGE_SIZE, 1, 0, 0, 0]),
        -(errno::ENOMEM) as i64
    );
    assert_eq!(
        guest.call(nr::MADVISE, [0x3000_0000, PAGE_SIZE, 4, 0, 0, 0]),
        -(errno::ENOMEM) as i64
    );
    assert_eq!(guest.call(nr::MUNMAP, [mapped, 0, 0, 0, 0, 0]), -(errno::EINVAL) as i64);
    assert_eq!(guest.call(nr::MUNMAP, [mapped, PAGE_SIZE, 0, 0, 0, 0]), 0);
}

#[test]
fn futex_rejects_invalid_addresses() {
    let mut guest = guest("futex-abuse");
    assert_eq!(
        guest.call(nr::FUTEX, [0xDEAD_0000, 0, 0, 0, 0, 0]),
        -(errno::EFAULT) as i64
    );
    assert_eq!(
        guest.call(nr::FUTEX, [0x1001, 0, 0, 0, 0, 0]),
        -(errno::EINVAL) as i64
    );
    guest.process.memory.write_u32(0x1000, 1).unwrap();
    assert_eq!(
        guest.call(nr::FUTEX, [0x1000, 0, 1, 0xDEAD_0000, 0, 0]),
        -(errno::EFAULT) as i64
    );
    // A matching wait parks the thread instead of blocking the host.
    assert_eq!(guest.call(nr::FUTEX, [0x1000, 0, 1, 0, 0, 0]), 0);
    assert!(guest.process.has_blocked_threads());
    // Unknown futex operations are not implemented.
    assert_eq!(
        guest.call(nr::FUTEX, [0x1000, 3, 1, 0, 0, 0]),
        -(errno::ENOSYS) as i64
    );
}

#[test]
fn descriptor_exhaustion_is_bounded() {
    let mut guest = guest("fd-exhaustion");
    let last = loop {
        let result = guest.call(nr::DUP, [1, 0, 0, 0, 0, 0]);
        if result < 0 {
            break result;
        }
    };
    assert_eq!(last, -(errno::EMFILE) as i64);
    assert_eq!(guest.process.fds.open_count(), MAX_OPEN_FILES);
}

#[test]
fn socket_paths_stay_on_loopback() {
    let mut guest = guest("socket-abuse");
    let fd = guest.call(nr::SOCKET, [2, 1, 0, 0, 0, 0]);
    assert!(fd >= 3);

    // The wildcard and external addresses are refused before any host call.
    write_sockaddr(&mut guest, 0x1000, [0, 0, 0, 0], 0);
    assert_eq!(
        guest.call(nr::BIND, [fd as u64, 0x1000, 16, 0, 0, 0]),
        -(errno::EACCES) as i64
    );
    write_sockaddr(&mut guest, 0x1000, [192, 0, 2, 1], 80);
    assert_eq!(
        guest.call(nr::CONNECT, [fd as u64, 0x1000, 16, 0, 0, 0]),
        -(errno::EACCES) as i64
    );
    // Bad sockaddr pointers are typed, and non-sockets are rejected.
    assert_eq!(
        guest.call(nr::BIND, [fd as u64, 0xDEAD_0000, 16, 0, 0, 0]),
        -(errno::EFAULT) as i64
    );
    assert_eq!(
        guest.call(nr::BIND, [1, 0x1000, 16, 0, 0, 0]),
        -(errno::ENOTSOCK) as i64
    );
    // Other address families are not translated.
    assert_eq!(
        guest.call(nr::SOCKET, [10, 1, 0, 0, 0, 0]),
        -(errno::EAFNOSUPPORT) as i64
    );

    // Loopback is allowed: bind, listen and a non-blocking accept.
    write_sockaddr(&mut guest, 0x1000, [127, 0, 0, 1], 0);
    assert_eq!(guest.call(nr::BIND, [fd as u64, 0x1000, 16, 0, 0, 0]), 0);
    assert_eq!(guest.call(nr::LISTEN, [fd as u64, 1, 0, 0, 0, 0]), 0);
    assert_eq!(
        guest.call(nr::ACCEPT, [fd as u64, 0, 0, 0, 0, 0]),
        -(errno::EAGAIN) as i64
    );
}

#[test]
fn invalid_pointers_are_typed_for_the_new_calls() {
    let mut guest = guest("new-efault");
    let bad = 0xDEAD_0000u64;
    assert_eq!(guest.call(nr::PIPE2, [bad, 0, 0, 0, 0, 0]), -(errno::EFAULT) as i64);
    assert_eq!(guest.call(nr::GETRANDOM, [bad, 8, 0, 0, 0, 0]), -(errno::EFAULT) as i64);
    assert_eq!(guest.call(nr::PPOLL, [bad, 1, 0, 0, 0, 0]), -(errno::EFAULT) as i64);
    assert_eq!(
        guest.call(nr::RT_SIGACTION, [2, bad, 0, 8, 0, 0]),
        -(errno::EFAULT) as i64
    );
    assert_eq!(guest.call(nr::NANOSLEEP, [bad, 0, 0, 0, 0, 0]), -(errno::EFAULT) as i64);
    assert_eq!(
        guest.call(nr::CLONE, [0x11_0900u64, 0, bad, 0, 0, 0]),
        -(errno::EFAULT) as i64
    );

    fs::write(guest.root.join("data"), b"x").unwrap();
    let file = guest.open("/data", O_RDONLY);
    assert!(file >= 3);
    assert_eq!(
        guest.call(nr::PREAD64, [file as u64, bad, 1, 0, 0, 0]),
        -(errno::EFAULT) as i64
    );
    let dir = guest.open("/", O_RDONLY | 0o200000);
    assert!(dir >= 3);
    assert_eq!(
        guest.call(nr::GETDENTS64, [dir as u64, bad, 4096, 0, 0, 0]),
        -(errno::EFAULT) as i64
    );
}

#[test]
fn thread_and_signal_subsets_are_bounded() {
    let mut guest = guest("thread-signal");
    // CLONE_VM | CLONE_SIGHAND | CLONE_THREAD.
    let tid = guest.call(nr::CLONE, [0x1_0900, 0x8000, 0, 0, 0, 0]);
    assert!(tid > 0, "clone failed: {tid}");
    assert_eq!(guest.process.threads().len(), 2);
    assert_eq!(guest.call(nr::GETTID, [0; 6]), guest.process.current_tid() as i64);
    // Process creation stays unsupported.
    assert_eq!(
        guest.call(nr::CLONE, [0x900, 0, 0, 0, 0, 0]),
        -(errno::EINVAL) as i64
    );
    // No children exist, and threads are not waitable.
    assert_eq!(
        guest.call(nr::WAIT4, [(-1i64) as u64, 0, 0, 0, 0, 0]),
        -(errno::ECHILD) as i64
    );

    // One thread can exit while the process keeps running. `exit` does not
    // return, so its result register is not meaningful; the process state is.
    let _ = guest.call_exit(nr::EXIT, [5, 0, 0, 0, 0, 0]);
    assert_eq!(guest.process.exit_status(), None);
    assert!(guest.process.threads().iter().any(|thread| !thread.exited));
    assert_eq!(guest.call_exit(nr::EXIT_GROUP, [7, 0, 0, 0, 0, 0]), 7);
    assert_eq!(guest.process.exit_status(), Some(7));
}

#[test]
fn signal_syscalls_are_a_documented_subset() {
    let mut guest = guest("signal-subset");
    // SIGKILL cannot be caught; there is no signal frame to return from.
    assert_eq!(
        guest.call(nr::RT_SIGACTION, [9, 0, 0, 8, 0, 0]),
        -(errno::EINVAL) as i64
    );
    assert_eq!(guest.call(nr::RT_SIGRETURN, [0; 6]), -(errno::EINVAL) as i64);
    // Only this process can be signalled.
    assert_eq!(
        guest.call(nr::KILL, [99_999, 0, 0, 0, 0, 0]),
        -(errno::ESRCH) as i64
    );
    let pid = guest.process.pid();
    assert_eq!(guest.call(nr::KILL, [pid as u64, 0, 0, 0, 0, 0]), 0);
    // SIGWINCH has no effect and is dropped.
    assert_eq!(guest.call(nr::KILL, [pid as u64, 28, 0, 0, 0, 0]), 0);
    assert_eq!(guest.process.exit_status(), None);
}
