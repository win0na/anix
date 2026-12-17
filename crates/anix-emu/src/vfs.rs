//! Guest-rooted virtual filesystem.
//!
//! [`Vfs`] owns a guest root and a mount table. Every guest path resolves
//! inside that namespace: absolute guest paths start at the guest root, `..`
//! never climbs above it, and symlinks are resolved component by component in
//! the guest namespace (an absolute link target restarts at the guest root).
//! The host filesystem is reached only through a mount, and the final host
//! path is canonicalized and checked to stay under the mount's host directory,
//! so no guest path can address an arbitrary host file.
//!
//! This is the "Isolation boundary" and "Store, VFS, and bootstrap" slice of
//! `docs/ios-rescope-plan.md`. The metadata layer (hardlinks, xattrs, locks,
//! immutable store paths) is not implemented yet.
//!
//! TODO(docs/ios-rescope-plan.md "Store, VFS, and bootstrap"): add the store
//! metadata layer, `/nix/store` immutability, `renameat2`, `statx`, extended
//! attributes and file locks.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use crate::syscall::errno;

/// Maximum number of symlinks followed while resolving one path.
pub const MAX_SYMLINKS: u32 = 40;

/// A host directory mounted at a guest path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    /// Absolute guest path of the mount point.
    pub guest: PathBuf,
    /// Canonical host directory backing it.
    pub host: PathBuf,
    /// Whether writes are rejected.
    pub read_only: bool,
}

/// A resolved guest path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedPath {
    /// Normalized absolute guest path.
    pub guest: PathBuf,
    /// Host path inside the mount.
    pub host: PathBuf,
    /// Whether the mount is read-only.
    pub read_only: bool,
}

/// The guest virtual filesystem.
#[derive(Debug)]
pub struct Vfs {
    root: PathBuf,
    mounts: Vec<Mount>,
}

impl Vfs {
    /// Creates a VFS rooted at `root`, creating the directory if needed.
    pub fn new(root: impl Into<PathBuf>) -> io::Result<Self> {
        let root = root.into();
        fs::create_dir_all(&root)?;
        let root = fs::canonicalize(root)?;
        Ok(Self {
            root: root.clone(),
            mounts: vec![Mount {
                guest: PathBuf::from("/"),
                host: root,
                read_only: false,
            }],
        })
    }

    /// Canonical guest root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The mount table, longest guest prefix first.
    pub fn mounts(&self) -> &[Mount] {
        &self.mounts
    }

    /// Mounts `host` at `guest`, replacing any mount with the same guest path.
    pub fn mount(
        &mut self,
        guest: impl AsRef<Path>,
        host: impl Into<PathBuf>,
        read_only: bool,
    ) -> io::Result<()> {
        let guest = self.normalize_guest(guest.as_ref()).map_err(vfs_to_io)?;
        let host = host.into();
        fs::create_dir_all(&host)?;
        let host = fs::canonicalize(host)?;
        self.mounts.retain(|mount| mount.guest != guest);
        self.mounts.push(Mount {
            guest,
            host,
            read_only,
        });
        self.mounts
            .sort_by_key(|mount| std::cmp::Reverse(mount.guest.components().count()));
        Ok(())
    }

    /// Resolves `path` relative to the guest directory `base` and verifies that
    /// the result stays inside the mounted host directory.
    pub fn resolve(&self, base: &Path, path: &Path) -> Result<ResolvedPath, VfsError> {
        let mut resolved = if path.is_absolute() {
            PathBuf::from("/")
        } else {
            self.normalize_guest(base)?
        };
        let mut queue = pending_components(path);
        let mut links = 0;

        while let Some(component) = queue.pop_front() {
            match component {
                Pending::Invalid => return Err(VfsError::AccessDenied),
                Pending::Root => resolved = PathBuf::from("/"),
                Pending::Current => {}
                Pending::Parent => {
                    if !resolved.pop() {
                        return Err(VfsError::AccessDenied);
                    }
                }
                Pending::Normal(name) => {
                    let candidate = resolved.join(&name);
                    let host = self.host_path(&candidate)?;
                    let is_link = fs::symlink_metadata(&host)
                        .map(|meta| meta.file_type().is_symlink())
                        .unwrap_or(false);
                    if is_link {
                        links += 1;
                        if links > MAX_SYMLINKS {
                            return Err(VfsError::SymlinkLoop);
                        }
                        let target = fs::read_link(&host).map_err(io_to_vfs)?;
                        if target.is_absolute() {
                            resolved = PathBuf::from("/");
                        }
                        let mut target_components = pending_components(&target);
                        target_components.append(&mut queue);
                        queue = target_components;
                    } else {
                        resolved = candidate;
                    }
                }
            }
        }

        let mount = self.mount_for(&resolved)?;
        let relative = resolved.strip_prefix(&mount.guest).unwrap_or(Path::new(""));
        let host = mount.host.join(relative);
        if !host.starts_with(&mount.host) {
            return Err(VfsError::AccessDenied);
        }
        // Defense in depth: even after component-wise guest resolution, the
        // final host path must canonicalize inside the mount.
        let anchor = if host.exists() {
            Some(host.clone())
        } else {
            host.parent().map(Path::to_path_buf)
        };
        if let Some(anchor) = anchor {
            let canonical = fs::canonicalize(&anchor).map_err(io_to_vfs)?;
            if !canonical.starts_with(&mount.host) {
                return Err(VfsError::AccessDenied);
            }
        }
        Ok(ResolvedPath {
            guest: resolved,
            host,
            read_only: mount.read_only,
        })
    }

    /// Opens a guest file with Linux `open`/`openat` flags.
    pub fn open(&self, base: &Path, path: &Path, flags: i32) -> Result<OpenFile, VfsError> {
        let options = OpenFlags::from_linux(flags)?;
        let resolved = self.resolve(base, path)?;
        if options.writes() && resolved.read_only {
            return Err(VfsError::ReadOnlyFilesystem);
        }
        let file = open_with_options(&resolved.host, options)?;
        if options.directory && !file.metadata().map_err(io_to_vfs)?.is_dir() {
            return Err(VfsError::NotADirectory);
        }
        Ok(OpenFile {
            file,
            guest_path: resolved.guest,
            host_path: resolved.host,
        })
    }

    fn normalize_guest(&self, path: &Path) -> Result<PathBuf, VfsError> {
        if !path.is_absolute() {
            return Err(VfsError::InvalidArgument);
        }
        let mut out = PathBuf::from("/");
        for component in path.components() {
            match component {
                Component::RootDir | Component::CurDir => {}
                Component::ParentDir => {
                    if !out.pop() {
                        return Err(VfsError::AccessDenied);
                    }
                }
                Component::Normal(name) => out.push(name),
                Component::Prefix(_) => return Err(VfsError::AccessDenied),
            }
        }
        Ok(out)
    }

    fn mount_for(&self, guest: &Path) -> Result<&Mount, VfsError> {
        self.mounts
            .iter()
            .find(|mount| guest == mount.guest || guest.starts_with(&mount.guest))
            .ok_or(VfsError::AccessDenied)
    }

    fn host_path(&self, guest: &Path) -> Result<PathBuf, VfsError> {
        let mount = self.mount_for(guest)?;
        let relative = guest.strip_prefix(&mount.guest).unwrap_or(Path::new(""));
        Ok(mount.host.join(relative))
    }
}

/// Owned path component, so symlink targets can be queued without borrowing.
enum Pending {
    Root,
    Parent,
    Current,
    Normal(OsString),
    Invalid,
}

fn pending_components(path: &Path) -> VecDeque<Pending> {
    path.components()
        .map(|component| match component {
            Component::Prefix(_) => Pending::Invalid,
            Component::RootDir => Pending::Root,
            Component::CurDir => Pending::Current,
            Component::ParentDir => Pending::Parent,
            Component::Normal(name) => Pending::Normal(name.to_owned()),
        })
        .collect()
}

fn open_with_options(path: &Path, options: OpenFlags) -> Result<File, VfsError> {    let mut open = OpenOptions::new();
    open.read(options.read);
    open.write(options.write);
    open.truncate(options.truncate);
    open.append(options.append);
    if options.exclusive {
        open.create_new(true);
    } else if options.create {
        open.create(true);
    }

    if options.create && !options.write && !options.append {
        // std refuses create without write access. Create the file first, then
        // reopen it with the access mode the guest asked for.
        OpenOptions::new()
            .write(true)
            .create(true)
            .open(path)
            .map_err(io_to_vfs)?;
        let mut read = OpenOptions::new();
        read.read(options.read);
        return read.open(path).map_err(io_to_vfs);
    }
    open.open(path).map_err(io_to_vfs)
}

/// Linux `open` flags understood by [`Vfs::open`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenFlags {
    /// `O_RDONLY` half of the access mode.
    pub read: bool,
    /// `O_WRONLY`/`O_RDWR` half of the access mode.
    pub write: bool,
    /// `O_CREAT`.
    pub create: bool,
    /// `O_EXCL`.
    pub exclusive: bool,
    /// `O_TRUNC`.
    pub truncate: bool,
    /// `O_APPEND`.
    pub append: bool,
    /// `O_DIRECTORY`.
    pub directory: bool,
}

impl OpenFlags {
    /// Decodes aarch64 Linux `openat` flags.
    pub fn from_linux(flags: i32) -> Result<Self, VfsError> {
        let (read, write) = match flags & 0o3 {
            0 => (true, false),
            1 => (false, true),
            2 => (true, true),
            _ => return Err(VfsError::InvalidArgument),
        };
        Ok(Self {
            read,
            write,
            create: flags & 0o100 != 0,
            exclusive: flags & 0o200 != 0,
            truncate: flags & 0o1000 != 0,
            append: flags & 0o2000 != 0,
            directory: flags & 0o200000 != 0,
        })
    }

    /// True when the operation needs write access to the mount.
    pub fn writes(&self) -> bool {
        self.write || self.create || self.truncate
    }
}

/// An open file inside the guest root.
#[derive(Debug)]
pub struct OpenFile {
    file: File,
    guest_path: PathBuf,
    host_path: PathBuf,
}

impl OpenFile {
    /// Guest path this file was opened as.
    pub fn guest_path(&self) -> &Path {
        &self.guest_path
    }

    /// Host path this file is backed by.
    pub fn host_path(&self) -> &Path {
        &self.host_path
    }

    /// Reads into `buf`, returning the byte count.
    pub fn read_bytes(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.file.read(buf)
    }

    /// Writes `data`, returning the byte count.
    pub fn write_bytes(&mut self, data: &[u8]) -> io::Result<usize> {
        self.file.write(data)
    }
}

impl Read for OpenFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.file.read(buf)
    }
}

impl Write for OpenFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// A failed VFS operation.
#[derive(Debug)]
pub enum VfsError {
    /// The path does not exist.
    NotFound,
    /// The path leaves the guest root or is not permitted.
    AccessDenied,
    /// A path component is not a directory.
    NotADirectory,
    /// The path is a directory where a file was expected.
    IsADirectory,
    /// The mount is read-only.
    ReadOnlyFilesystem,
    /// The flags or path are not valid.
    InvalidArgument,
    /// Too many symlinks.
    SymlinkLoop,
    /// A host I/O failure.
    Io(io::Error),
}

impl VfsError {
    /// Linux errno for this failure.
    pub fn errno(&self) -> i32 {
        match self {
            Self::NotFound => errno::ENOENT,
            Self::AccessDenied => errno::EACCES,
            Self::NotADirectory => errno::ENOTDIR,
            Self::IsADirectory => errno::EISDIR,
            Self::ReadOnlyFilesystem => errno::EROFS,
            Self::InvalidArgument => errno::EINVAL,
            Self::SymlinkLoop => errno::ELOOP,
            Self::Io(err) => err.raw_os_error().unwrap_or(errno::EIO),
        }
    }
}

impl fmt::Display for VfsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => write!(f, "no such file or directory"),
            Self::AccessDenied => write!(f, "access denied"),
            Self::NotADirectory => write!(f, "not a directory"),
            Self::IsADirectory => write!(f, "is a directory"),
            Self::ReadOnlyFilesystem => write!(f, "read-only filesystem"),
            Self::InvalidArgument => write!(f, "invalid argument"),
            Self::SymlinkLoop => write!(f, "too many symlinks"),
            Self::Io(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for VfsError {}

fn io_to_vfs(err: io::Error) -> VfsError {
    match err.kind() {
        io::ErrorKind::NotFound => VfsError::NotFound,
        io::ErrorKind::PermissionDenied => VfsError::AccessDenied,
        _ => VfsError::Io(err),
    }
}

fn vfs_to_io(err: VfsError) -> io::Error {
    match err {
        VfsError::Io(err) => err,
        other => io::Error::new(io::ErrorKind::InvalidInput, other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_image::TempDir;

    const O_RDONLY: i32 = 0;
    const O_WRONLY: i32 = 1;
    const O_CREAT: i32 = 0o100;

    struct Fixture {
        _temp: TempDir,
        vfs: Vfs,
        outside: PathBuf,
    }

    fn fixture() -> Fixture {
        let temp = TempDir::new("vfs");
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

    #[test]
    fn reads_a_file_inside_the_root() {
        let fixture = fixture();
        assert_eq!(read_all(&fixture.vfs, "/hello.txt").unwrap(), b"hello");
    }

    #[test]
    fn rejects_parent_traversal() {
        let fixture = fixture();
        let err = read_all(&fixture.vfs, "../../etc/passwd").unwrap_err();
        assert_eq!(err.errno(), errno::EACCES);
    }

    #[test]
    fn rejects_absolute_host_paths() {
        let fixture = fixture();
        // A guest absolute path resolves under the guest root, never the host
        // root, so the host /etc/passwd is unreachable.
        let err = read_all(&fixture.vfs, "/etc/passwd").unwrap_err();
        assert_eq!(err.errno(), errno::ENOENT);

        // The same holds for an absolute path to an existing host file.
        let host_path = fixture.outside.to_str().unwrap();
        let err = read_all(&fixture.vfs, host_path).unwrap_err();
        assert_eq!(err.errno(), errno::ENOENT);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escapes() {
        use std::os::unix::fs::symlink;

        let fixture = fixture();
        let root = fixture.vfs.root();

        // Absolute host target: still a guest path, so it cannot reach the
        // host file.
        symlink("/etc/passwd", root.join("absolute")).unwrap();
        let err = read_all(&fixture.vfs, "/absolute").unwrap_err();
        assert_eq!(err.errno(), errno::ENOENT);

        // Relative target climbing above the root is rejected.
        symlink("../../../../etc/passwd", root.join("up")).unwrap();
        let err = read_all(&fixture.vfs, "/up").unwrap_err();
        assert_eq!(err.errno(), errno::EACCES);
    }

    #[cfg(unix)]
    #[test]
    fn follows_contained_symlinks() {
        use std::os::unix::fs::symlink;

        let fixture = fixture();
        let root = fixture.vfs.root();
        symlink("hello.txt", root.join("relative")).unwrap();
        symlink("/hello.txt", root.join("absolute")).unwrap();
        assert_eq!(read_all(&fixture.vfs, "/relative").unwrap(), b"hello");
        assert_eq!(read_all(&fixture.vfs, "/absolute").unwrap(), b"hello");
    }

    #[test]
    fn creates_writes_and_reopens_files() {
        let fixture = fixture();
        let mut file = fixture
            .vfs
            .open(Path::new("/"), Path::new("/new.txt"), O_WRONLY | O_CREAT)
            .unwrap();
        file.write_all(b"written").unwrap();
        drop(file);
        assert_eq!(read_all(&fixture.vfs, "/new.txt").unwrap(), b"written");
    }

    #[test]
    fn read_only_mounts_reject_writes() {
        let temp = TempDir::new("vfs-ro");
        let root = temp.path().join("root");
        let ro = temp.path().join("ro");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&ro).unwrap();
        let mut vfs = Vfs::new(&root).unwrap();
        vfs.mount("/mnt/ro", &ro, true).unwrap();
        let err = vfs
            .open(
                Path::new("/"),
                Path::new("/mnt/ro/file.txt"),
                O_WRONLY | O_CREAT,
            )
            .unwrap_err();
        assert_eq!(err.errno(), errno::EROFS);
    }

    #[test]
    fn invalid_access_mode_is_einval() {
        let err = OpenFlags::from_linux(3).unwrap_err();
        assert_eq!(err.errno(), errno::EINVAL);
    }
}
