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
//! `docs/ios-rescope-plan.md`. Metadata operations ([`Vfs::renameat2`],
//! [`Vfs::statat`], extended attributes and advisory locks) go through a
//! runtime-owned metadata layer: the guest sees one user and group, xattrs
//! and locks are keyed by guest inode rather than stored in the host
//! filesystem, and every path is still resolved and contained by
//! [`Vfs::resolve`] before a host call happens.

mod dev;
mod metadata;
mod procfs;

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, FileTimes, Metadata as HostMetadata, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::syscall::errno;

pub use metadata::{LockKind, LockRange, GUEST_GID, GUEST_UID, MAX_XATTR_NAME, MAX_XATTR_VALUE};
use dev::DevState;
use metadata::{InodeKey, LockError, Metadata, XattrError};
pub(crate) use procfs::{ProcFdTarget, ProcMount, ProcSnapshot, ProcSystem};
use procfs::{is_proc_path, ProcState};

/// Maximum number of symlinks followed while resolving one path.
pub const MAX_SYMLINKS: u32 = 40;

/// `LOCK_SH` for [`OpenFile::flock`].
pub const LOCK_SH: i32 = 1;
/// `LOCK_EX` for [`OpenFile::flock`].
pub const LOCK_EX: i32 = 2;
/// `LOCK_NB` for [`OpenFile::flock`].
pub const LOCK_NB: i32 = 4;
/// `LOCK_UN` for [`OpenFile::flock`].
pub const LOCK_UN: i32 = 8;

/// `F_GETLK` for [`OpenFile::fcntl_lock`].
pub const F_GETLK: i32 = 5;
/// `F_SETLK` for [`OpenFile::fcntl_lock`].
pub const F_SETLK: i32 = 6;
/// `F_SETLKW` for [`OpenFile::fcntl_lock`].
pub const F_SETLKW: i32 = 7;

/// `XATTR_CREATE`: fail if the attribute already exists.
pub const XATTR_CREATE: i32 = 1;
/// `XATTR_REPLACE`: fail if the attribute does not exist.
pub const XATTR_REPLACE: i32 = 2;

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
    shared: Arc<Mutex<Metadata>>,
    proc: Mutex<ProcState>,
    dev: Mutex<DevState>,
}

impl Vfs {
    /// Creates a VFS rooted at `root`, creating the directory if needed.
    pub fn new(root: impl Into<PathBuf>) -> io::Result<Self> {
        let root = root.into();
        fs::create_dir_all(&root)?;
        let root = fs::canonicalize(root)?;
        let vfs = Self {
            root: root.clone(),
            mounts: vec![Mount {
                guest: PathBuf::from("/"),
                host: root,
                read_only: false,
            }],
            shared: Arc::new(Mutex::new(Metadata::default())),
            proc: Mutex::new(ProcState::default()),
            dev: Mutex::new(DevState::default()),
        };
        vfs.sync_proc_mounts();
        Ok(vfs)
    }

    /// Records one process snapshot for the synthetic `/proc`.
    pub(crate) fn update_proc(&self, snapshot: ProcSnapshot) {
        self.proc().update(snapshot);
    }

    /// Records the current guest pid named by `/proc/self`.
    pub(crate) fn set_proc_current(&self, pid: u32) {
        self.proc().set_current(pid);
    }

    /// Refreshes the synthetic `/proc/<pid>/maps` text for one process.
    pub(crate) fn update_proc_maps(&self, pid: u32, maps: String) {
        self.proc().update_maps(pid, maps);
    }

    /// Refreshes the synthetic guest-wide `/proc` system values.
    pub(crate) fn update_proc_system(&self, system: ProcSystem) {
        self.proc().update_system(system);
    }

    /// Mirrors the VFS mount table into the synthetic `/proc/mounts`.
    fn sync_proc_mounts(&self) {
        let mounts = self
            .mounts
            .iter()
            .map(|mount| ProcMount {
                guest: mount.guest.clone(),
                read_only: mount.read_only,
            })
            .collect();
        self.proc().set_mounts(mounts);
    }

    /// Forgets a process after the kernel reaps it.
    pub(crate) fn remove_proc(&self, pid: u32) {
        self.proc().remove(pid);
    }

    fn proc(&self) -> MutexGuard<'_, ProcState> {
        self.proc.lock().unwrap_or_else(|poison| poison.into_inner())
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
        self.sync_proc_mounts();
        Ok(())
    }

    /// Resolves `path` relative to the guest directory `base` and verifies that
    /// the result stays inside the mounted host directory.
    pub fn resolve(&self, base: &Path, path: &Path) -> Result<ResolvedPath, VfsError> {
        self.resolve_inner(base, path, true)
    }

    /// Resolves `path` without following a symlink in its final component.
    ///
    /// Intermediate symlinks are still resolved in the guest namespace, and
    /// the parent directory is still checked to stay inside the mount, so the
    /// returned host path can only name an entry of the guest tree. This is
    /// what `unlink`, `rename`, `readlink`, `symlink` and the `l*` metadata
    /// calls need: they act on the link itself, not on its target.
    pub fn resolve_nofollow(&self, base: &Path, path: &Path) -> Result<ResolvedPath, VfsError> {
        self.resolve_inner(base, path, false)
    }

    fn resolve_inner(
        &self,
        base: &Path,
        path: &Path,
        follow_final: bool,
    ) -> Result<ResolvedPath, VfsError> {
        // An empty path names no entry; AT_EMPTY_PATH is handled by the
        // syscall layer before it calls here.
        if path.as_os_str().is_empty() {
            return Err(VfsError::NotFound);
        }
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
                    if dev::is_dev_path(&candidate) {
                        let node = self.dev_node(&candidate).ok_or(VfsError::NotFound)?;
                        if let Some(target) = dev::readlink(node) {
                            if queue.is_empty() && !follow_final {
                                resolved = candidate;
                                continue;
                            }
                            links += 1;
                            if links > MAX_SYMLINKS {
                                return Err(VfsError::SymlinkLoop);
                            }
                            if target.is_absolute() {
                                resolved = PathBuf::from("/");
                            }
                            let mut target_components = pending_components(&target);
                            target_components.append(&mut queue);
                            queue = target_components;
                        } else {
                            if !queue.is_empty() && !matches!(node, dev::DevNode::Root | dev::DevNode::Pts) {
                                return Err(VfsError::NotADirectory);
                            }
                            resolved = candidate;
                        }
                        continue;
                    }
                    if is_proc_path(&candidate) {
                        let node = self.proc().node(&candidate).ok_or(VfsError::NotFound)?;
                        if node.is_symlink() {
                            if queue.is_empty() && !follow_final {
                                resolved = candidate;
                                continue;
                            }
                            links += 1;
                            if links > MAX_SYMLINKS {
                                return Err(VfsError::SymlinkLoop);
                            }
                            let target = self
                                .proc()
                                .readlink(&node)
                                .ok_or(VfsError::NotFound)?;
                            if target.is_absolute() {
                                resolved = PathBuf::from("/");
                            }
                            let mut target_components = pending_components(&target);
                            target_components.append(&mut queue);
                            queue = target_components;
                        } else {
                            if !queue.is_empty() && !node.is_directory() {
                                return Err(VfsError::NotADirectory);
                            }
                            resolved = candidate;
                        }
                        continue;
                    }
                    if queue.is_empty() && !follow_final {
                        resolved.push(name);
                        continue;
                    }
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

        if is_proc_path(&resolved) {
            let state = self.proc();
            if state.node(&resolved).is_none() {
                return Err(VfsError::NotFound);
            }
            return Ok(ResolvedPath {
                guest: resolved,
                host: PathBuf::new(),
                read_only: true,
            });
        }
        if dev::is_dev_path(&resolved) {
            if self.dev_node(&resolved).is_none() {
                return Err(VfsError::NotFound);
            }
            return Ok(ResolvedPath {
                guest: resolved,
                host: PathBuf::new(),
                read_only: true,
            });
        }

        let mount = self.mount_for(&resolved)?;
        let relative = resolved.strip_prefix(&mount.guest).unwrap_or(Path::new(""));
        let host = mount.host.join(relative);
        if !host.starts_with(&mount.host) {
            return Err(VfsError::AccessDenied);
        }
        // Defense in depth: even after component-wise guest resolution, the
        // final host path must canonicalize inside the mount. With a
        // no-follow final component, canonicalize its parent instead: the
        // final entry may legitimately be a symlink pointing anywhere, since
        // the caller only removes or renames the link itself.
        let anchor = if !follow_final && host != mount.host {
            host.parent().unwrap_or(&mount.host).to_path_buf()
        } else if host.exists() {
            host.clone()
        } else {
            match host.parent() {
                Some(parent) => parent.to_path_buf(),
                None => return Err(VfsError::AccessDenied),
            }
        };
        let canonical = fs::canonicalize(&anchor).map_err(io_to_vfs)?;
        if !canonical.starts_with(&mount.host) {
            return Err(VfsError::AccessDenied);
        }
        Ok(ResolvedPath {
            guest: resolved,
            host,
            read_only: mount.read_only,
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

    fn shared(&self) -> MutexGuard<'_, Metadata> {
        self.shared
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn require_writable(resolved: &ResolvedPath) -> Result<(), VfsError> {
        if resolved.read_only {
            Err(VfsError::ReadOnlyFilesystem)
        } else {
            Ok(())
        }
    }

    /// Opens a guest file with Linux `open`/`openat` flags.
    pub fn open(&self, base: &Path, path: &Path, flags: i32) -> Result<OpenFile, VfsError> {
        let options = OpenFlags::from_linux(flags)?;
        let resolved = if options.no_follow {
            self.resolve_nofollow(base, path)?
        } else {
            self.resolve(base, path)?
        };
        if is_proc_path(&resolved.guest) {
            if options.writes() {
                return Err(VfsError::ReadOnlyFilesystem);
            }
            let (node, metadata, entries, content) = {
                let state = self.proc();
                let node = state.node(&resolved.guest).ok_or(VfsError::NotFound)?;
                let metadata = state.metadata(&node).ok_or(VfsError::NotFound)?;
                if options.directory && !node.is_directory() {
                    return Err(VfsError::NotADirectory);
                }
                let entries = if node.is_directory() {
                    Some(state.entries(&node).ok_or(VfsError::NotADirectory)?)
                } else {
                    None
                };
                let content = if node.is_file() {
                    Some(state.contents(&node).ok_or(VfsError::InvalidArgument)?)
                } else {
                    None
                };
                (node, metadata, entries, content)
            };
            let backing = if node.is_directory() {
                OpenBacking::SyntheticDirectory
            } else {
                OpenBacking::Memory {
                    data: content.expect("proc file has contents"),
                    offset: 0,
                }
            };
            let description = self.shared().new_description();
            return Ok(OpenFile {
                backing,
                guest_path: resolved.guest,
                host_path: PathBuf::new(),
                read_only: true,
                writable: false,
                status_flags: flags & OPEN_FILE_STATUS_MASK,
                description,
                shared: Arc::clone(&self.shared),
                dir_cache: entries,
                dir_offset: 0,
                synthetic_metadata: Some(metadata),
            });
        }
        if dev::is_dev_path(&resolved.guest) {
            return self.open_dev(&resolved, options, flags);
        }
        if options.writes() {
            Self::require_writable(&resolved)?;
        }
        let file = open_with_options(&resolved.host, options)?;
        if options.directory && !file.metadata().map_err(io_to_vfs)?.is_dir() {
            return Err(VfsError::NotADirectory);
        }
        let description = self.shared().new_description();
        Ok(OpenFile {
            backing: OpenBacking::Host(file),
            guest_path: resolved.guest,
            host_path: resolved.host,
            read_only: resolved.read_only,
            writable: options.write,
            status_flags: flags & OPEN_FILE_STATUS_MASK,
            description,
            shared: Arc::clone(&self.shared),
            dir_cache: None,
            dir_offset: 0,
            synthetic_metadata: None,
        })
    }

    // -- Directories and links ------------------------------------------------

    /// Creates a directory at `path` relative to `base`.
    ///
    /// `mode` is masked to permission bits; setuid and setgid are always
    /// cleared because the guest has no privilege model.
    pub fn mkdirat(&self, base: &Path, path: &Path, mode: u32) -> Result<(), VfsError> {
        let resolved = self.resolve_nofollow(base, path)?;
        Self::require_writable(&resolved)?;
        fs::create_dir(&resolved.host).map_err(io_to_vfs)?;
        set_mode(&resolved.host, mode)
    }

    /// [`Vfs::mkdirat`] from the guest root.
    pub fn mkdir(&self, path: &Path, mode: u32) -> Result<(), VfsError> {
        self.mkdirat(Path::new("/"), path, mode)
    }

    /// Removes a non-directory entry at `path` relative to `base`.
    ///
    /// A symlink is removed itself, never followed.
    pub fn unlinkat(&self, base: &Path, path: &Path) -> Result<(), VfsError> {
        let resolved = self.resolve_nofollow(base, path)?;
        Self::require_writable(&resolved)?;
        let host_meta = fs::symlink_metadata(&resolved.host).map_err(io_to_vfs)?;
        if host_meta.is_dir() {
            return Err(VfsError::IsADirectory);
        }
        fs::remove_file(&resolved.host).map_err(io_to_vfs)?;
        self.prune_inode(&host_meta);
        Ok(())
    }

    /// [`Vfs::unlinkat`] from the guest root.
    pub fn unlink(&self, path: &Path) -> Result<(), VfsError> {
        self.unlinkat(Path::new("/"), path)
    }

    /// Removes an empty directory at `path` relative to `base`.
    pub fn rmdirat(&self, base: &Path, path: &Path) -> Result<(), VfsError> {
        let resolved = self.resolve_nofollow(base, path)?;
        Self::require_writable(&resolved)?;
        let host_meta = fs::symlink_metadata(&resolved.host).map_err(io_to_vfs)?;
        if !host_meta.is_dir() {
            return Err(VfsError::NotADirectory);
        }
        fs::remove_dir(&resolved.host).map_err(io_to_vfs)?;
        // A removed directory has no remaining links.
        if let Ok(inode) = inode_key(&resolved.host, false) {
            self.shared().drop_inode(inode);
        }
        Ok(())
    }

    /// [`Vfs::rmdirat`] from the guest root.
    pub fn rmdir(&self, path: &Path) -> Result<(), VfsError> {
        self.rmdirat(Path::new("/"), path)
    }

    /// Renames `old` to `new`, replacing an existing destination.
    pub fn renameat(
        &self,
        old_base: &Path,
        old: &Path,
        new_base: &Path,
        new: &Path,
    ) -> Result<(), VfsError> {
        self.renameat2(old_base, old, new_base, new, RenameFlags::default())
    }

    /// [`Vfs::renameat`] from the guest root.
    pub fn rename(&self, old: &Path, new: &Path) -> Result<(), VfsError> {
        self.renameat(Path::new("/"), old, Path::new("/"), new)
    }

    /// Renames or exchanges two guest paths with Linux `renameat2` flags.
    ///
    /// Both paths are resolved without following their final component and
    /// both mounts must be writable.
    ///
    /// `RENAME_EXCHANGE` uses the host's atomic `renameat2` on Linux. On hosts
    /// without it (or filesystems that reject it with `ENOSYS`/`EINVAL`), it
    /// falls back to three renames (`a -> tmp`, `b -> a`, `tmp -> b`) while
    /// holding the metadata lock, so no other VFS operation observes the
    /// intermediate state. A crash in the middle of the fallback can leave a
    /// `.anix-exchange-*` file next to the source; the store's orphan cleanup
    /// removes it on the next run.
    pub fn renameat2(
        &self,
        old_base: &Path,
        old: &Path,
        new_base: &Path,
        new: &Path,
        flags: RenameFlags,
    ) -> Result<(), VfsError> {
        let source = self.resolve_nofollow(old_base, old)?;
        let dest = self.resolve_nofollow(new_base, new)?;
        Self::require_writable(&source)?;
        Self::require_writable(&dest)?;
        if source.host == dest.host {
            return Ok(());
        }
        // Serialize rename against the exchange fallback and metadata updates.
        let _guard = self.shared();
        if flags.exchange {
            return exchange_paths(&source.host, &dest.host);
        }
        if flags.no_replace && fs::symlink_metadata(&dest.host).is_ok() {
            return Err(VfsError::AlreadyExists);
        }
        fs::rename(&source.host, &dest.host).map_err(io_to_vfs)
    }

    /// Creates a hard link.
    ///
    /// `follow` is `AT_SYMLINK_FOLLOW`: without it a symlink source is linked
    /// itself, with it the resolved target is linked. Both paths stay inside
    /// the guest namespace and the destination mount must be writable.
    pub fn linkat(
        &self,
        old_base: &Path,
        old: &Path,
        new_base: &Path,
        new: &Path,
        follow: bool,
    ) -> Result<(), VfsError> {
        let source = if follow {
            self.resolve(old_base, old)?
        } else {
            self.resolve_nofollow(old_base, old)?
        };
        if is_proc_path(&source.guest) || dev::is_dev_path(&source.guest) {
            return Err(VfsError::ReadOnlyFilesystem);
        }
        let dest = self.resolve_nofollow(new_base, new)?;
        Self::require_writable(&dest)?;
        fs::hard_link(&source.host, &dest.host).map_err(io_to_vfs)
    }

    /// [`Vfs::linkat`] from the guest root.
    pub fn link(&self, old: &Path, new: &Path) -> Result<(), VfsError> {
        self.linkat(Path::new("/"), old, Path::new("/"), new, false)
    }

    /// Creates a symlink at `path` pointing at `target`.
    ///
    /// `target` is stored verbatim. Containment is enforced when the link is
    /// followed, so a guest may create a link to a host-looking path but can
    /// never resolve it outside the guest root.
    pub fn symlinkat(&self, target: &Path, base: &Path, path: &Path) -> Result<(), VfsError> {
        let dest = self.resolve_nofollow(base, path)?;
        Self::require_writable(&dest)?;
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, &dest.host).map_err(io_to_vfs)
        }
        #[cfg(not(unix))]
        {
            let _ = target;
            Err(VfsError::NotSupported)
        }
    }

    /// [`Vfs::symlinkat`] from the guest root.
    pub fn symlink(&self, target: &Path, path: &Path) -> Result<(), VfsError> {
        self.symlinkat(target, Path::new("/"), path)
    }

    /// Reads a symlink at `path` relative to `base` without following it.
    pub fn readlinkat(&self, base: &Path, path: &Path) -> Result<PathBuf, VfsError> {
        let resolved = self.resolve_nofollow(base, path)?;
        if is_proc_path(&resolved.guest) {
            let state = self.proc();
            let node = state.node(&resolved.guest).ok_or(VfsError::NotFound)?;
            return state.readlink(&node).ok_or(VfsError::InvalidArgument);
        }
        if dev::is_dev_path(&resolved.guest) {
            let node = self.dev_node(&resolved.guest).ok_or(VfsError::NotFound)?;
            return dev::readlink(node).ok_or(VfsError::InvalidArgument);
        }
        fs::read_link(&resolved.host).map_err(io_to_vfs)
    }

    /// [`Vfs::readlinkat`] from the guest root.
    pub fn readlink(&self, path: &Path) -> Result<PathBuf, VfsError> {
        self.readlinkat(Path::new("/"), path)
    }

    // -- Ownership, mode and times -------------------------------------------

    /// Changes permission bits, clearing setuid and setgid.
    pub fn chmodat(&self, base: &Path, path: &Path, mode: u32) -> Result<(), VfsError> {
        let resolved = self.resolve(base, path)?;
        Self::require_writable(&resolved)?;
        set_mode(&resolved.host, mode)
    }

    /// [`Vfs::chmodat`] from the guest root.
    pub fn chmod(&self, path: &Path, mode: u32) -> Result<(), VfsError> {
        self.chmodat(Path::new("/"), path, mode)
    }

    /// Changes ownership.
    ///
    /// The guest has exactly one user and group, so the ids are accepted but
    /// never change host ownership or grant privilege: the only effect is
    /// clearing setuid and setgid. `None` means "leave unchanged", like
    /// `(uid_t)-1`/`(gid_t)-1`.
    pub fn chownat(
        &self,
        base: &Path,
        path: &Path,
        uid: Option<u32>,
        gid: Option<u32>,
        nofollow: bool,
    ) -> Result<(), VfsError> {
        let resolved = if nofollow {
            self.resolve_nofollow(base, path)?
        } else {
            self.resolve(base, path)?
        };
        Self::require_writable(&resolved)?;
        let _ = (uid, gid);
        if nofollow && is_symlink(&resolved.host) {
            // A symlink carries no privilege bits; existence is the whole
            // effect of chown on it.
            return fs::symlink_metadata(&resolved.host)
                .map(|_| ())
                .map_err(io_to_vfs);
        }
        clear_setid(&resolved.host)
    }

    /// [`Vfs::chownat`] from the guest root, following symlinks.
    pub fn chown(&self, path: &Path, uid: Option<u32>, gid: Option<u32>) -> Result<(), VfsError> {
        self.chownat(Path::new("/"), path, uid, gid, false)
    }

    /// Sets access and modification times.
    ///
    /// `AT_SYMLINK_NOFOLLOW` is honored for resolution; setting the times of a
    /// symlink itself is not supported and returns [`VfsError::NotSupported`]
    /// instead of silently following the link.
    pub fn utimensat(
        &self,
        base: &Path,
        path: &Path,
        atime: SetTime,
        mtime: SetTime,
        nofollow: bool,
    ) -> Result<(), VfsError> {
        let resolved = if nofollow {
            self.resolve_nofollow(base, path)?
        } else {
            self.resolve(base, path)?
        };
        Self::require_writable(&resolved)?;
        if nofollow && is_symlink(&resolved.host) {
            return Err(VfsError::NotSupported);
        }
        let host_meta = fs::metadata(&resolved.host).map_err(io_to_vfs)?;
        let times = file_times(&host_meta, atime, mtime);
        File::open(&resolved.host)
            .and_then(|file| file.set_times(times))
            .map_err(io_to_vfs)
    }

    /// [`Vfs::utimensat`] from the guest root, following symlinks.
    pub fn utimens(&self, path: &Path, atime: SetTime, mtime: SetTime) -> Result<(), VfsError> {
        self.utimensat(Path::new("/"), path, atime, mtime, false)
    }

    // -- Stat -----------------------------------------------------------------

    /// Metadata of `path` relative to `base`, following symlinks unless
    /// `nofollow`.
    pub fn statat(
        &self,
        base: &Path,
        path: &Path,
        nofollow: bool,
    ) -> Result<GuestMetadata, VfsError> {
        let resolved = if nofollow {
            self.resolve_nofollow(base, path)?
        } else {
            self.resolve(base, path)?
        };
        if is_proc_path(&resolved.guest) {
            let state = self.proc();
            let node = state.node(&resolved.guest).ok_or(VfsError::NotFound)?;
            return state.metadata(&node).ok_or(VfsError::NotFound);
        }
        if dev::is_dev_path(&resolved.guest) {
            let node = self.dev_node(&resolved.guest).ok_or(VfsError::NotFound)?;
            return Ok(dev::metadata(node));
        }
        let host_meta = if nofollow {
            fs::symlink_metadata(&resolved.host)
        } else {
            fs::metadata(&resolved.host)
        }
        .map_err(io_to_vfs)?;
        Ok(guest_metadata(&host_meta))
    }

    /// [`Vfs::statat`] from the guest root, following symlinks.
    pub fn stat(&self, path: &Path) -> Result<GuestMetadata, VfsError> {
        self.statat(Path::new("/"), path, false)
    }

    /// [`Vfs::statat`] from the guest root, not following the final symlink.
    pub fn lstat(&self, path: &Path) -> Result<GuestMetadata, VfsError> {
        self.statat(Path::new("/"), path, true)
    }

    // -- Extended attributes --------------------------------------------------

    /// Stores an extended attribute in the `user.` namespace.
    pub fn setxattr(
        &self,
        base: &Path,
        path: &Path,
        name: &[u8],
        value: &[u8],
        flags: XattrFlags,
    ) -> Result<(), VfsError> {
        self.setxattr_impl(base, path, name, value, flags, true)
    }

    /// Like [`Vfs::setxattr`] but never follows the final symlink.
    pub fn lsetxattr(
        &self,
        base: &Path,
        path: &Path,
        name: &[u8],
        value: &[u8],
        flags: XattrFlags,
    ) -> Result<(), VfsError> {
        self.setxattr_impl(base, path, name, value, flags, false)
    }

    fn setxattr_impl(
        &self,
        base: &Path,
        path: &Path,
        name: &[u8],
        value: &[u8],
        flags: XattrFlags,
        follow: bool,
    ) -> Result<(), VfsError> {
        let resolved = if follow {
            self.resolve(base, path)?
        } else {
            self.resolve_nofollow(base, path)?
        };
        Self::require_writable(&resolved)?;
        validate_xattr_name(name)?;
        validate_xattr_value(value)?;
        let inode = inode_key(&resolved.host, follow)?;
        self.shared()
            .set_xattr(inode, name.to_vec(), value.to_vec(), flags.create, flags.replace)
            .map_err(xattr_error)
    }

    /// Reads an extended attribute, following symlinks.
    pub fn getxattr(&self, base: &Path, path: &Path, name: &[u8]) -> Result<Vec<u8>, VfsError> {
        self.getxattr_impl(base, path, name, true)
    }

    /// Like [`Vfs::getxattr`] but never follows the final symlink.
    pub fn lgetxattr(&self, base: &Path, path: &Path, name: &[u8]) -> Result<Vec<u8>, VfsError> {
        self.getxattr_impl(base, path, name, false)
    }

    fn getxattr_impl(
        &self,
        base: &Path,
        path: &Path,
        name: &[u8],
        follow: bool,
    ) -> Result<Vec<u8>, VfsError> {
        validate_xattr_name(name)?;
        let resolved = if follow {
            self.resolve(base, path)?
        } else {
            self.resolve_nofollow(base, path)?
        };
        if is_proc_path(&resolved.guest) || dev::is_dev_path(&resolved.guest) {
            return Err(VfsError::NoData);
        }
        let inode = inode_key(&resolved.host, follow)?;
        self.shared()
            .get_xattr(inode, name)
            .map(ToOwned::to_owned)
            .ok_or(VfsError::NoData)
    }

    /// Lists extended attribute names, following symlinks.
    pub fn listxattr(&self, base: &Path, path: &Path) -> Result<Vec<Vec<u8>>, VfsError> {
        self.listxattr_impl(base, path, true)
    }

    /// Like [`Vfs::listxattr`] but never follows the final symlink.
    pub fn llistxattr(&self, base: &Path, path: &Path) -> Result<Vec<Vec<u8>>, VfsError> {
        self.listxattr_impl(base, path, false)
    }

    fn listxattr_impl(
        &self,
        base: &Path,
        path: &Path,
        follow: bool,
    ) -> Result<Vec<Vec<u8>>, VfsError> {
        let resolved = if follow {
            self.resolve(base, path)?
        } else {
            self.resolve_nofollow(base, path)?
        };
        if is_proc_path(&resolved.guest) || dev::is_dev_path(&resolved.guest) {
            return Ok(Vec::new());
        }
        let inode = inode_key(&resolved.host, follow)?;
        Ok(self.shared().list_xattrs(inode))
    }

    /// Removes an extended attribute, following symlinks.
    pub fn removexattr(&self, base: &Path, path: &Path, name: &[u8]) -> Result<(), VfsError> {
        self.removexattr_impl(base, path, name, true)
    }

    /// Like [`Vfs::removexattr`] but never follows the final symlink.
    pub fn lremovexattr(&self, base: &Path, path: &Path, name: &[u8]) -> Result<(), VfsError> {
        self.removexattr_impl(base, path, name, false)
    }

    fn removexattr_impl(
        &self,
        base: &Path,
        path: &Path,
        name: &[u8],
        follow: bool,
    ) -> Result<(), VfsError> {
        validate_xattr_name(name)?;
        let resolved = if follow {
            self.resolve(base, path)?
        } else {
            self.resolve_nofollow(base, path)?
        };
        Self::require_writable(&resolved)?;
        let inode = inode_key(&resolved.host, follow)?;
        if self.shared().remove_xattr(inode, name) {
            Ok(())
        } else {
            Err(VfsError::NoData)
        }
    }

    /// Drops metadata of an inode that lost its last link.
    fn prune_inode(&self, host_meta: &HostMetadata) {
        if host_nlink(host_meta) <= 1 {
            self.shared().drop_inode(inode_key_of(host_meta));
        }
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

fn open_with_options(path: &Path, options: OpenFlags) -> Result<File, VfsError> {
    if options.path_only {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut open = OpenOptions::new();
            open.read(true);
            let mut flags = libc::O_PATH;
            if options.no_follow {
                flags |= libc::O_NOFOLLOW;
            }
            open.custom_flags(flags);
            return open.open(path).map_err(io_to_vfs);
        }
    }
    let mut open = OpenOptions::new();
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

/// Access mode plus status bits returned by `fcntl(F_GETFL)`.
const OPEN_FILE_STATUS_MASK: i32 = 0o1066003;
/// `O_APPEND` bit in [`OpenFile::status_flags`].
const OPEN_FILE_APPEND: i32 = 0o2000;
/// `O_NONBLOCK` bit in [`OpenFile::status_flags`].
const OPEN_FILE_NONBLOCK: i32 = 0o4000;
/// Status bits that `fcntl(F_SETFL)` may change.
const STATUS_FLAGS_SETTABLE: i32 = 0o1066000;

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
    /// `O_PATH`: open only a descriptor to the resolved path.
    pub path_only: bool,
    /// `O_NOFOLLOW`: do not follow a symlink in the final component.
    pub no_follow: bool,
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
            path_only: flags & 0o10000000 != 0,
            no_follow: flags & 0o400000 != 0,
        })
    }

    /// True when the operation needs write access to the mount.
    pub fn writes(&self) -> bool {
        self.write || self.create || self.truncate
    }
}

#[derive(Debug)]
enum OpenBacking {
    Host(File),
    Memory { data: Vec<u8>, offset: u64 },
    SyntheticDirectory,
    Device(dev::DeviceFile),
}

/// An open file inside the guest root.
///
/// The open file description owns the guest's advisory locks: dropping it
/// (`close`, process exit or a crashed guest) releases them all.
#[derive(Debug)]
pub struct OpenFile {
    backing: OpenBacking,
    guest_path: PathBuf,
    /// Host path for host-backed files; empty for synthesized files.
    host_path: PathBuf,
    read_only: bool,
    writable: bool,
    /// Linux status flags reported by `fcntl(F_GETFL)`.
    status_flags: i32,
    description: u64,
    shared: Arc<Mutex<Metadata>>,
    /// Cached directory listing for `getdents64`.
    dir_cache: Option<Vec<GuestDirEntry>>,
    /// Current entry index in `dir_cache`, moved by `lseek` on a directory.
    dir_offset: u64,
    /// Metadata snapshot for a synthesized proc file or directory.
    synthetic_metadata: Option<GuestMetadata>,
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

    /// Unique id of this open file description.
    pub fn description(&self) -> u64 {
        self.description
    }

    /// Whether this descriptor names a directory.
    pub fn is_directory(&self) -> io::Result<bool> {
        match &self.backing {
            OpenBacking::Host(file) => file.metadata().map(|meta| meta.is_dir()),
            OpenBacking::Memory { .. } | OpenBacking::Device(_) => Ok(false),
            OpenBacking::SyntheticDirectory => Ok(true),
        }
    }

    /// Whether the file was opened with write access (`O_WRONLY`/`O_RDWR`).
    pub fn writable(&self) -> bool {
        self.writable
    }

    /// Whether this descriptor is the synthetic guest PCM audio device.
    pub(crate) fn is_audio_device(&self) -> bool {
        matches!(&self.backing, OpenBacking::Device(dev::DeviceFile::Audio))
    }

    /// Whether the open access mode permits reads (`O_RDONLY` or `O_RDWR`).
    pub(crate) fn readable(&self) -> bool {
        self.status_flags & 0o3 != 1
    }

    /// Linux file status flags (`fcntl` `F_GETFL`).
    pub fn status_flags(&self) -> i32 {
        self.status_flags
    }

    /// Replaces the mutable status flags while preserving the access mode.
    pub fn set_status_flags(&mut self, flags: i32) -> io::Result<()> {
        let updated = (self.status_flags & !STATUS_FLAGS_SETTABLE) | (flags & STATUS_FLAGS_SETTABLE);
        if let OpenBacking::Host(file) = &self.backing {
            #[cfg(unix)]
            {
                use std::os::unix::io::AsRawFd;
                let fd = file.as_raw_fd();
                let current = unsafe { libc::fcntl(fd, libc::F_GETFL) };
                if current < 0 {
                    return Err(io::Error::last_os_error());
                }
                let mut host_flags = current & !(libc::O_APPEND | libc::O_NONBLOCK);
                if updated & OPEN_FILE_APPEND != 0 {
                    host_flags |= libc::O_APPEND;
                }
                if updated & OPEN_FILE_NONBLOCK != 0 {
                    host_flags |= libc::O_NONBLOCK;
                }
                if unsafe { libc::fcntl(fd, libc::F_SETFL, host_flags) } < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            #[cfg(not(unix))]
            let _ = file;
        }
        self.status_flags = updated;
        Ok(())
    }

    /// Extends the file for `fallocate` without shrinking it.
    pub fn allocate(&mut self, offset: u64, len: u64) -> Result<(), VfsError> {
        if self.read_only {
            return Err(VfsError::ReadOnlyFilesystem);
        }
        let OpenBacking::Host(file) = &mut self.backing else {
            return Err(VfsError::NotSupported);
        };
        let end = offset
            .checked_add(len)
            .ok_or(VfsError::InvalidArgument)?;
        let current = file.metadata().map_err(io_to_vfs)?.len();
        if end > current {
            file.set_len(end).map_err(io_to_vfs)?;
        }
        Ok(())
    }

    /// Resizes the open file for `ftruncate`, preserving the file offset.
    pub fn truncate(&mut self, len: u64) -> Result<(), VfsError> {
        if self.read_only {
            return Err(VfsError::ReadOnlyFilesystem);
        }
        let OpenBacking::Host(file) = &mut self.backing else {
            return Err(VfsError::NotSupported);
        };
        file.set_len(len).map_err(io_to_vfs)
    }

    /// Current length of the open file in bytes.
    pub fn size(&self) -> io::Result<u64> {
        match &self.backing {
            OpenBacking::Host(file) => file.metadata().map(|meta| meta.len()),
            OpenBacking::Memory { data, .. } => Ok(data.len() as u64),
            OpenBacking::SyntheticDirectory | OpenBacking::Device(_) => Ok(0),
        }
    }

    /// Metadata of the open file.
    pub fn metadata(&self) -> Result<GuestMetadata, VfsError> {
        if let Some(metadata) = self.synthetic_metadata {
            return Ok(metadata);
        }
        match &self.backing {
            OpenBacking::Host(file) => file
                .metadata()
                .map(|meta| guest_metadata(&meta))
                .map_err(io_to_vfs),
            _ => Err(VfsError::NotSupported),
        }
    }

    /// Reads into `buf`, returning the byte count.
    pub fn read_bytes(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if matches!(self.backing, OpenBacking::Device(_)) && self.status_flags & 0o3 == 1 {
            return Err(io::Error::from_raw_os_error(libc::EBADF));
        }
        match &mut self.backing {
            OpenBacking::Host(file) => file.read(buf),
            OpenBacking::Device(device) => device.read(buf),
            OpenBacking::Memory { data, offset } => {
                let start = (*offset).min(data.len() as u64) as usize;
                let count = (data.len() - start).min(buf.len());
                buf[..count].copy_from_slice(&data[start..start + count]);
                *offset += count as u64;
                Ok(count)
            }
            OpenBacking::SyntheticDirectory => Err(io::Error::from_raw_os_error(libc::EISDIR)),
        }
    }

    /// Writes `data`, returning the byte count.
    pub fn write_bytes(&mut self, data: &[u8]) -> io::Result<usize> {
        if matches!(self.backing, OpenBacking::Device(_)) {
            if !self.writable {
                return Err(io::Error::from_raw_os_error(libc::EBADF));
            }
            if let OpenBacking::Device(device) = &mut self.backing {
                return device.write(data);
            }
        }
        match &mut self.backing {
            OpenBacking::Host(file) => file.write(data),
            OpenBacking::Device(_) => unreachable!(),
            OpenBacking::Memory { .. } | OpenBacking::SyntheticDirectory => {
                if !self.writable {
                    Err(io::Error::from_raw_os_error(libc::EBADF))
                } else {
                    Err(io::Error::from_raw_os_error(libc::EROFS))
                }
            }
        }
    }

    /// Reads at `offset` without moving the file position (`pread64`).
    pub fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        match &mut self.backing {
            OpenBacking::Host(file) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::FileExt;
                    file.read_at(buf, offset)
                }
                #[cfg(not(unix))]
                {
                    use std::io::{Read, Seek, SeekFrom};
                    let position = file.stream_position()?;
                    file.seek(SeekFrom::Start(offset))?;
                    let result = file.read(buf);
                    file.seek(SeekFrom::Start(position))?;
                    result
                }
            }
            OpenBacking::Memory { data, .. } => {
                let start = offset.min(data.len() as u64) as usize;
                let count = (data.len() - start).min(buf.len());
                buf[..count].copy_from_slice(&data[start..start + count]);
                Ok(count)
            }
            OpenBacking::SyntheticDirectory => Err(io::Error::from_raw_os_error(libc::EISDIR)),
            OpenBacking::Device(_) => Err(io::Error::from_raw_os_error(libc::ESPIPE)),
        }
    }

    /// Writes at `offset` without moving the file position (`pwrite64`).
    pub fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<usize> {
        match &mut self.backing {
            OpenBacking::Host(file) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::FileExt;
                    file.write_at(data, offset)
                }
                #[cfg(not(unix))]
                {
                    use std::io::{Seek, SeekFrom, Write};
                    let position = file.stream_position()?;
                    file.seek(SeekFrom::Start(offset))?;
                    let result = file.write(data);
                    file.seek(SeekFrom::Start(position))?;
                    result
                }
            }
            OpenBacking::Memory { .. } | OpenBacking::SyntheticDirectory => {
                if !self.writable {
                    Err(io::Error::from_raw_os_error(libc::EBADF))
                } else {
                    Err(io::Error::from_raw_os_error(libc::EROFS))
                }
            }
            OpenBacking::Device(_) => Err(io::Error::from_raw_os_error(libc::ESPIPE)),
        }
    }

    /// Repositions the descriptor (`lseek`), returning the new offset.
    ///
    /// On a directory only the `getdents64` entry cursor moves; `SEEK_END` is
    /// not meaningful there and fails with `EINVAL`.
    pub fn seek(&mut self, offset: i64, whence: i32) -> io::Result<u64> {
        let invalid = || io::Error::from_raw_os_error(libc::EINVAL);
        if self.is_directory().unwrap_or(false) {
            let next = match whence {
                0 => offset,
                1 => (self.dir_offset as i64).checked_add(offset).ok_or_else(invalid)?,
                _ => return Err(invalid()),
            };
            if next < 0 {
                return Err(invalid());
            }
            self.dir_offset = next as u64;
            return Ok(next as u64);
        }
        match &mut self.backing {
            OpenBacking::Host(file) => {
                use std::io::{Seek, SeekFrom};
                let from = match whence {
                    0 if offset >= 0 => SeekFrom::Start(offset as u64),
                    0 => return Err(invalid()),
                    1 => SeekFrom::Current(offset),
                    2 => SeekFrom::End(offset),
                    _ => return Err(invalid()),
                };
                file.seek(from)
            }
            OpenBacking::Memory { data, offset: pos } => {
                let end = data.len() as i64;
                let next = match whence {
                    0 if offset >= 0 => offset,
                    0 => return Err(invalid()),
                    1 => (*pos as i64).checked_add(offset).ok_or_else(invalid)?,
                    2 => end.checked_add(offset).ok_or_else(invalid)?,
                    _ => return Err(invalid()),
                };
                if next < 0 {
                    return Err(invalid());
                }
                *pos = next as u64;
                Ok(next as u64)
            }
            OpenBacking::SyntheticDirectory => Err(invalid()),
            OpenBacking::Device(_) => Err(io::Error::from_raw_os_error(libc::ESPIPE)),
        }
    }

    /// Reads the next `getdents64` records, at most `max_bytes` of them.
    ///
    /// The listing is cached on first use so repeated calls see a stable
    /// order; the cursor advances exactly past the records returned and is
    /// moved by [`OpenFile::seek`]. `.` and `..` are not synthesized.
    pub fn read_directory(&mut self, max_bytes: usize) -> Result<Vec<u8>, VfsError> {
        if !self.is_directory().map_err(io_to_vfs)? {
            return Err(VfsError::NotADirectory);
        }
        if self.dir_cache.is_none() {
            match &self.backing {
                OpenBacking::Host(_) => {
                    self.dir_cache = Some(read_directory_entries(&self.host_path)?);
                }
                _ => self.dir_cache = Some(Vec::new()),
            }
        }
        let entries = self.dir_cache.as_ref().expect("directory listing cached");
        let mut out = Vec::new();
        let mut index = self.dir_offset as usize;
        while index < entries.len() {
            let record = entries[index].encode(index as u64 + 1);
            if out.len() + record.len() > max_bytes {
                break;
            }
            out.extend_from_slice(&record);
            index += 1;
        }
        self.dir_offset = index as u64;
        Ok(out)
    }

    /// Applies `fchmod`: permission bits only, setuid and setgid cleared.
    pub fn set_mode(&self, mode: u32) -> Result<(), VfsError> {
        if self.read_only {
            return Err(VfsError::ReadOnlyFilesystem);
        }
        let OpenBacking::Host(file) = &self.backing else {
            return Err(VfsError::NotSupported);
        };
        set_file_mode(file, mode)
    }

    /// Applies `fchown`: only clears setuid and setgid.
    pub fn clear_setid(&self) -> Result<(), VfsError> {
        if self.read_only {
            return Err(VfsError::ReadOnlyFilesystem);
        }
        let OpenBacking::Host(file) = &self.backing else {
            return Err(VfsError::NotSupported);
        };
        clear_file_setid(file)
    }

    /// Applies `futimens`.
    pub fn set_times(&self, atime: SetTime, mtime: SetTime) -> Result<(), VfsError> {
        if self.read_only {
            return Err(VfsError::ReadOnlyFilesystem);
        }
        let OpenBacking::Host(file) = &self.backing else {
            return Err(VfsError::NotSupported);
        };
        let host_meta = file.metadata().map_err(io_to_vfs)?;
        let times = file_times(&host_meta, atime, mtime);
        file.set_times(times).map_err(io_to_vfs)
    }

    fn inode(&self) -> Result<InodeKey, VfsError> {
        if let Some(metadata) = &self.synthetic_metadata {
            return Ok(InodeKey {
                device: metadata.device,
                inode: metadata.inode,
            });
        }
        let OpenBacking::Host(file) = &self.backing else {
            return Err(VfsError::NotSupported);
        };
        let host_meta = file.metadata().map_err(io_to_vfs)?;
        Ok(inode_key_of(&host_meta))
    }

    fn shared(&self) -> MutexGuard<'_, Metadata> {
        self.shared
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Stores an extended attribute on this descriptor.
    pub fn setxattr(
        &self,
        name: &[u8],
        value: &[u8],
        flags: XattrFlags,
    ) -> Result<(), VfsError> {
        if self.read_only {
            return Err(VfsError::ReadOnlyFilesystem);
        }
        validate_xattr_name(name)?;
        validate_xattr_value(value)?;
        let inode = self.inode()?;
        self.shared()
            .set_xattr(inode, name.to_vec(), value.to_vec(), flags.create, flags.replace)
            .map_err(xattr_error)
    }

    /// Reads an extended attribute from this descriptor.
    pub fn getxattr(&self, name: &[u8]) -> Result<Vec<u8>, VfsError> {
        validate_xattr_name(name)?;
        let inode = self.inode()?;
        self.shared()
            .get_xattr(inode, name)
            .map(ToOwned::to_owned)
            .ok_or(VfsError::NoData)
    }

    /// Lists extended attribute names on this descriptor.
    pub fn listxattr(&self) -> Result<Vec<Vec<u8>>, VfsError> {
        let inode = self.inode()?;
        Ok(self.shared().list_xattrs(inode))
    }

    /// Removes an extended attribute from this descriptor.
    pub fn removexattr(&self, name: &[u8]) -> Result<(), VfsError> {
        if self.read_only {
            return Err(VfsError::ReadOnlyFilesystem);
        }
        validate_xattr_name(name)?;
        let inode = self.inode()?;
        if self.shared().remove_xattr(inode, name) {
            Ok(())
        } else {
            Err(VfsError::NoData)
        }
    }

    /// Applies a `flock` operation.
    ///
    /// The runtime has no blocking primitive, so a contended request fails
    /// with [`VfsError::WouldBlock`] whether or not `LOCK_NB` is set.
    pub fn flock(&self, operation: i32) -> Result<(), VfsError> {
        let known = LOCK_SH | LOCK_EX | LOCK_NB | LOCK_UN;
        if operation & !known != 0
            || operation & (LOCK_SH | LOCK_EX | LOCK_UN) == 0
            || operation & LOCK_SH != 0 && operation & LOCK_EX != 0
        {
            return Err(VfsError::InvalidArgument);
        }
        let kind = if operation & LOCK_UN != 0 {
            None
        } else if operation & LOCK_EX != 0 {
            Some(LockKind::Write)
        } else {
            Some(LockKind::Read)
        };
        let inode = self.inode()?;
        self.shared()
            .flock(self.description, inode, kind)
            .map_err(lock_error)
    }

    /// Applies a `fcntl` `F_GETLK`, `F_SETLK` or `F_SETLKW` command.
    ///
    /// Locks are scoped to this open file description. `F_GETLK` reports the
    /// first conflicting lock; `F_SETLK` and `F_SETLKW` take or release
    /// `range`, and a contended `F_SETLKW` fails with `EAGAIN` instead of
    /// blocking because the runtime has no blocking primitive yet.
    pub fn fcntl_lock(
        &self,
        pid: u32,
        command: i32,
        spec: LockSpec,
    ) -> Result<Option<LockConflict>, VfsError> {
        if spec.start < 0 {
            return Err(VfsError::InvalidArgument);
        }
        let inode = self.inode()?;
        let mut shared = self.shared();
        match command {
            F_GETLK => {
                let range = LockRange::new(
                    spec.start,
                    spec.length,
                    spec.kind.unwrap_or(LockKind::Read),
                );
                Ok(shared
                    .test_lock(self.description, inode, range)
                    .map(|(range, pid)| LockConflict {
                        start: range.start,
                        length: if range.end == i64::MAX {
                            0
                        } else {
                            range.end - range.start
                        },
                        kind: range.kind,
                        pid,
                    }))
            }
            F_SETLK | F_SETLKW => {
                let unlock = spec.kind.is_none();
                let range =
                    LockRange::new(spec.start, spec.length, spec.kind.unwrap_or(LockKind::Read));
                shared
                    .set_lock(self.description, inode, range, pid, unlock)
                    .map_err(lock_error)?;
                Ok(None)
            }
            _ => Err(VfsError::InvalidArgument),
        }
    }
}

impl Drop for OpenFile {
    fn drop(&mut self) {
        self.shared().release_description(self.description);
    }
}

impl Read for OpenFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.read_bytes(buf)
    }
}

impl Write for OpenFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.write_bytes(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.backing {
            OpenBacking::Host(file) => file.flush(),
            _ => Ok(()),
        }
    }
}

/// One directory entry served by `getdents64`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestDirEntry {
    /// Inode number.
    pub inode: u64,
    /// `DT_*` entry type.
    pub kind: u8,
    /// Entry name without a trailing NUL.
    pub name: Vec<u8>,
}

impl GuestDirEntry {
    /// Encodes the entry as one `linux_dirent64` record.
    ///
    /// `next_offset` is the directory offset of the following entry, as the
    /// guest passes it back through the file position.
    pub fn encode(&self, next_offset: u64) -> Vec<u8> {
        // Header (8 + 8 + 2 + 1) plus the name and its NUL, padded to 8.
        let len = (19 + self.name.len() + 1 + 7) & !7;
        let mut out = vec![0u8; len];
        out[0..8].copy_from_slice(&self.inode.to_le_bytes());
        out[8..16].copy_from_slice(&next_offset.to_le_bytes());
        out[16..18].copy_from_slice(&(len as u16).to_le_bytes());
        out[18] = self.kind;
        out[19..19 + self.name.len()].copy_from_slice(&self.name);
        out
    }
}

const DT_UNKNOWN: u8 = 0;
const DT_DIR: u8 = 4;
const DT_REG: u8 = 8;
const DT_LNK: u8 = 10;

fn read_directory_entries(path: &Path) -> Result<Vec<GuestDirEntry>, VfsError> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(path).map_err(io_to_vfs)? {
        let entry = entry.map_err(io_to_vfs)?;
        let metadata = fs::symlink_metadata(entry.path()).map_err(io_to_vfs)?;
        entries.push(GuestDirEntry {
            inode: guest_metadata(&metadata).inode,
            kind: dir_type(&metadata),
            name: os_string_bytes(&entry.file_name()),
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(entries)
}

fn dir_type(metadata: &HostMetadata) -> u8 {
    let file_type = metadata.file_type();
    if file_type.is_dir() {
        DT_DIR
    } else if file_type.is_file() {
        DT_REG
    } else if file_type.is_symlink() {
        DT_LNK
    } else {
        DT_UNKNOWN
    }
}

fn os_string_bytes(name: &OsString) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        name.clone().into_vec()
    }
    #[cfg(not(unix))]
    {
        name.to_string_lossy().as_bytes().to_vec()
    }
}

/// Flags for [`Vfs::renameat2`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RenameFlags {
    /// Fail with `EEXIST` instead of replacing the destination.
    pub no_replace: bool,
    /// Swap source and destination instead of renaming.
    pub exchange: bool,
}

impl RenameFlags {
    /// `RENAME_NOREPLACE`.
    pub const NOREPLACE: i32 = 1;
    /// `RENAME_EXCHANGE`.
    pub const EXCHANGE: i32 = 2;

    /// Decodes Linux `renameat2` flags.
    pub fn from_linux(flags: i32) -> Result<Self, VfsError> {
        let known = Self::NOREPLACE | Self::EXCHANGE;
        if flags & !known != 0 || flags & known == known {
            return Err(VfsError::InvalidArgument);
        }
        Ok(Self {
            no_replace: flags & Self::NOREPLACE != 0,
            exchange: flags & Self::EXCHANGE != 0,
        })
    }
}

/// Flags for [`Vfs::setxattr`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct XattrFlags {
    /// Fail with `EEXIST` if the attribute already exists.
    pub create: bool,
    /// Fail with `ENODATA` if the attribute does not exist.
    pub replace: bool,
}

/// One timestamp argument of `utimensat`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SetTime {
    /// `UTIME_NOW`: the current time.
    Now,
    /// `UTIME_OMIT`: leave the timestamp unchanged.
    #[default]
    Omit,
    /// An explicit timestamp.
    At(GuestTimestamp),
}

/// A guest timestamp: seconds since the Unix epoch and nanoseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GuestTimestamp {
    /// Seconds since the Unix epoch; negative before it.
    pub seconds: i64,
    /// Nanoseconds within the second.
    pub nanoseconds: u32,
}

/// Metadata of a guest path, as `stat`/`statx` report it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestMetadata {
    /// Full `st_mode`: file type and permission bits.
    pub mode: u32,
    /// File size in bytes.
    pub size: u64,
    /// Inode number.
    pub inode: u64,
    /// Device number.
    pub device: u64,
    /// Hard link count.
    pub nlink: u64,
    /// Guest user id ([`GUEST_UID`]).
    pub uid: u32,
    /// Guest group id ([`GUEST_GID`]).
    pub gid: u32,
    /// Last access time.
    pub atime: GuestTimestamp,
    /// Last modification time.
    pub mtime: GuestTimestamp,
    /// Last status change time.
    pub ctime: GuestTimestamp,
    /// Allocated 512-byte blocks.
    pub blocks: u64,
    /// Preferred I/O block size.
    pub blksize: u32,
    /// Device id for special files.
    pub rdev: u64,
}

/// A POSIX byte-range lock request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LockSpec {
    /// First byte of the range.
    pub start: i64,
    /// Length; zero means to end of file, negative extends below `start`.
    pub length: i64,
    /// Lock kind, or `None` to unlock.
    pub kind: Option<LockKind>,
}

impl LockSpec {
    /// Creates a lock request.
    pub fn new(start: i64, length: i64, kind: Option<LockKind>) -> Self {
        Self {
            start,
            length,
            kind,
        }
    }
}

/// A lock that conflicts with a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LockConflict {
    /// First byte of the conflicting range.
    pub start: i64,
    /// Length; zero means to end of file.
    pub length: i64,
    /// Kind of the conflicting lock.
    pub kind: LockKind,
    /// Pid holding it.
    pub pid: u32,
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
    /// The destination already exists.
    AlreadyExists,
    /// The directory is not empty.
    NotEmpty,
    /// The operation crosses filesystem boundaries.
    CrossDevice,
    /// The requested extended attribute does not exist.
    NoData,
    /// The value or name does not fit the requested buffer.
    Range,
    /// The value is larger than the metadata layer accepts.
    TooBig,
    /// The operation is not supported on this host.
    NotSupported,
    /// The operation is not permitted for this guest identity.
    PermissionDenied,
    /// Another open file description holds a conflicting lock.
    WouldBlock,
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
            Self::AlreadyExists => errno::EEXIST,
            Self::NotEmpty => errno::ENOTEMPTY,
            Self::CrossDevice => errno::EXDEV,
            Self::NoData => errno::ENODATA,
            Self::Range => errno::ERANGE,
            Self::TooBig => errno::E2BIG,
            Self::NotSupported => errno::ENOTSUP,
            Self::PermissionDenied => errno::EPERM,
            Self::WouldBlock => errno::EAGAIN,
            Self::Io(err) => err.raw_os_error().map(errno::from_host).unwrap_or(errno::EIO),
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
            Self::AlreadyExists => write!(f, "file exists"),
            Self::NotEmpty => write!(f, "directory not empty"),
            Self::CrossDevice => write!(f, "invalid cross-device link"),
            Self::NoData => write!(f, "no data available"),
            Self::Range => write!(f, "numerical result out of range"),
            Self::TooBig => write!(f, "argument list too long"),
            Self::NotSupported => write!(f, "operation not supported"),
            Self::PermissionDenied => write!(f, "operation not permitted"),
            Self::WouldBlock => write!(f, "resource temporarily unavailable"),
            Self::Io(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for VfsError {}

fn io_to_vfs(err: io::Error) -> VfsError {
    #[cfg(unix)]
    if let Some(code) = err.raw_os_error() {
        match code {
            libc::ENOENT => return VfsError::NotFound,
            libc::EACCES => return VfsError::AccessDenied,
            libc::EPERM => return VfsError::PermissionDenied,
            libc::EEXIST => return VfsError::AlreadyExists,
            libc::ENOTDIR => return VfsError::NotADirectory,
            libc::EISDIR => return VfsError::IsADirectory,
            libc::ENOTEMPTY => return VfsError::NotEmpty,
            libc::EXDEV => return VfsError::CrossDevice,
            _ => {}
        }
    }
    match err.kind() {
        io::ErrorKind::NotFound => VfsError::NotFound,
        io::ErrorKind::PermissionDenied => VfsError::AccessDenied,
        io::ErrorKind::AlreadyExists => VfsError::AlreadyExists,
        _ => VfsError::Io(err),
    }
}

fn vfs_to_io(err: VfsError) -> io::Error {
    match err {
        VfsError::Io(err) => err,
        other => io::Error::new(io::ErrorKind::InvalidInput, other.to_string()),
    }
}

fn lock_error(err: LockError) -> VfsError {
    match err {
        LockError::WouldBlock => VfsError::WouldBlock,
    }
}

fn xattr_error(err: XattrError) -> VfsError {
    match err {
        XattrError::Exists => VfsError::AlreadyExists,
        XattrError::NoData => VfsError::NoData,
    }
}

fn validate_xattr_name(name: &[u8]) -> Result<(), VfsError> {
    if name.is_empty() {
        return Err(VfsError::InvalidArgument);
    }
    if name.len() > MAX_XATTR_NAME {
        return Err(VfsError::Range);
    }
    // Only the user namespace exists in the guest: there is no capability
    // model to justify trusted/security attributes.
    if !name.starts_with(b"user.") {
        return Err(VfsError::PermissionDenied);
    }
    Ok(())
}

fn validate_xattr_value(value: &[u8]) -> Result<(), VfsError> {
    if value.len() > MAX_XATTR_VALUE {
        return Err(VfsError::TooBig);
    }
    Ok(())
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
}

fn set_mode(path: &Path, mode: u32) -> Result<(), VfsError> {
    let mode = mode & 0o7777 & !0o6000;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(io_to_vfs)
    }
    #[cfg(not(unix))]
    {
        let mut permissions = fs::metadata(path).map_err(io_to_vfs)?.permissions();
        permissions.set_readonly(mode & 0o222 == 0);
        fs::set_permissions(path, permissions).map_err(io_to_vfs)
    }
}

fn set_file_mode(file: &File, mode: u32) -> Result<(), VfsError> {
    let mode = mode & 0o7777 & !0o6000;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(mode))
            .map_err(io_to_vfs)
    }
    #[cfg(not(unix))]
    {
        let mut permissions = file.metadata().map_err(io_to_vfs)?.permissions();
        permissions.set_readonly(mode & 0o222 == 0);
        file.set_permissions(permissions).map_err(io_to_vfs)
    }
}

fn clear_setid(path: &Path) -> Result<(), VfsError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let host_meta = fs::metadata(path).map_err(io_to_vfs)?;
        let mode = host_meta.permissions().mode() & !0o6000;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(io_to_vfs)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

fn clear_file_setid(file: &File) -> Result<(), VfsError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let host_meta = file.metadata().map_err(io_to_vfs)?;
        let mode = host_meta.permissions().mode() & !0o6000;
        file.set_permissions(fs::Permissions::from_mode(mode))
            .map_err(io_to_vfs)
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        Ok(())
    }
}

fn file_times(host_meta: &HostMetadata, atime: SetTime, mtime: SetTime) -> FileTimes {
    let mut times = FileTimes::new();
    if let Some(time) = resolve_time(atime, host_meta.accessed().ok()) {
        times = times.set_accessed(time);
    }
    if let Some(time) = resolve_time(mtime, host_meta.modified().ok()) {
        times = times.set_modified(time);
    }
    times
}

fn resolve_time(time: SetTime, current: Option<SystemTime>) -> Option<SystemTime> {
    match time {
        SetTime::Now => Some(SystemTime::now()),
        SetTime::Omit => current,
        SetTime::At(timestamp) => Some(system_time(timestamp)),
    }
}

fn system_time(timestamp: GuestTimestamp) -> SystemTime {
    let nanos = u64::from(timestamp.nanoseconds.min(999_999_999));
    if timestamp.seconds >= 0 {
        UNIX_EPOCH + Duration::new(timestamp.seconds as u64, nanos as u32)
    } else {
        UNIX_EPOCH - Duration::from_secs(timestamp.seconds.unsigned_abs())
            + Duration::from_nanos(nanos)
    }
}

#[cfg(not(unix))]
fn guest_timestamp(time: Option<SystemTime>) -> GuestTimestamp {
    match time.and_then(|time| time.duration_since(UNIX_EPOCH).ok()) {
        Some(duration) => GuestTimestamp {
            seconds: duration.as_secs() as i64,
            nanoseconds: duration.subsec_nanos(),
        },
        None => GuestTimestamp::default(),
    }
}

#[cfg(unix)]
fn inode_key(path: &Path, follow: bool) -> Result<InodeKey, VfsError> {
    let host_meta = if follow {
        fs::metadata(path)
    } else {
        fs::symlink_metadata(path)
    }
    .map_err(io_to_vfs)?;
    Ok(inode_key_of(&host_meta))
}

#[cfg(not(unix))]
fn inode_key(_path: &Path, _follow: bool) -> Result<InodeKey, VfsError> {
    // Without inode numbers the metadata layer cannot tell files apart; the
    // real targets are all unix.
    Ok(InodeKey {
        device: 0,
        inode: 0,
    })
}

#[cfg(unix)]
fn inode_key_of(host_meta: &HostMetadata) -> InodeKey {
    use std::os::unix::fs::MetadataExt;
    InodeKey {
        device: host_meta.dev(),
        inode: host_meta.ino(),
    }
}

#[cfg(not(unix))]
fn inode_key_of(_host_meta: &HostMetadata) -> InodeKey {
    InodeKey {
        device: 0,
        inode: 0,
    }
}

#[cfg(unix)]
fn host_nlink(host_meta: &HostMetadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    host_meta.nlink()
}

#[cfg(not(unix))]
fn host_nlink(_host_meta: &HostMetadata) -> u64 {
    1
}

fn guest_metadata(host_meta: &HostMetadata) -> GuestMetadata {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        GuestMetadata {
            mode: host_meta.mode(),
            size: host_meta.size(),
            inode: host_meta.ino(),
            device: host_meta.dev(),
            nlink: host_meta.nlink(),
            uid: GUEST_UID,
            gid: GUEST_GID,
            atime: GuestTimestamp {
                seconds: host_meta.atime(),
                nanoseconds: host_meta.atime_nsec().clamp(0, 999_999_999) as u32,
            },
            mtime: GuestTimestamp {
                seconds: host_meta.mtime(),
                nanoseconds: host_meta.mtime_nsec().clamp(0, 999_999_999) as u32,
            },
            ctime: GuestTimestamp {
                seconds: host_meta.ctime(),
                nanoseconds: host_meta.ctime_nsec().clamp(0, 999_999_999) as u32,
            },
            blocks: host_meta.blocks(),
            blksize: host_meta.blksize().min(u64::from(u32::MAX)) as u32,
            rdev: host_meta.rdev(),
        }
    }
    #[cfg(not(unix))]
    {
        let mode = if host_meta.is_dir() {
            0o040755
        } else if host_meta.is_symlink() {
            0o120777
        } else {
            0o100644
        };
        GuestMetadata {
            mode,
            size: host_meta.len(),
            inode: 0,
            device: 0,
            nlink: 1,
            uid: GUEST_UID,
            gid: GUEST_GID,
            atime: guest_timestamp(host_meta.accessed().ok()),
            mtime: guest_timestamp(host_meta.modified().ok()),
            ctime: guest_timestamp(host_meta.created().ok()),
            blocks: host_meta.len().div_ceil(512),
            blksize: 4096,
            rdev: 0,
        }
    }
}

/// Exchanges two paths, atomically where the host allows it.
fn exchange_paths(a: &Path, b: &Path) -> Result<(), VfsError> {
    #[cfg(target_os = "linux")]
    {
        match rename_exchange_linux(a, b) {
            Ok(()) => return Ok(()),
            Err(err)
                if matches!(
                    err.raw_os_error(),
                    Some(libc::ENOSYS) | Some(libc::EINVAL) | Some(libc::EOPNOTSUPP)
                ) => {}
            Err(err) => return Err(io_to_vfs(err)),
        }
    }
    exchange_fallback(a, b)
}

#[cfg(target_os = "linux")]
fn rename_exchange_linux(a: &Path, b: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let a = CString::new(a.as_os_str().as_bytes())
        .map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
    let b = CString::new(b.as_os_str().as_bytes())
        .map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
    // renameat2 with RENAME_EXCHANGE (2); libc exposes it only through the
    // raw syscall on some targets.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            2u32,
        )
    };
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Portable exchange: three renames under the caller's metadata lock.
fn exchange_fallback(a: &Path, b: &Path) -> Result<(), VfsError> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let parent = a.parent().ok_or(VfsError::InvalidArgument)?;
    let temp = parent.join(format!(
        ".anix-exchange-{}",
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::rename(a, &temp).map_err(io_to_vfs)?;
    if let Err(err) = fs::rename(b, a) {
        let _ = fs::rename(&temp, a);
        return Err(io_to_vfs(err));
    }
    fs::rename(&temp, b).map_err(io_to_vfs)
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

    #[test]
    fn mkdir_and_rmdir_roundtrip() {
        let fixture = fixture();
        fixture.vfs.mkdir(Path::new("/dir"), 0o755).unwrap();
        assert!(fixture.vfs.root().join("dir").is_dir());
        fixture.vfs.rmdir(Path::new("/dir")).unwrap();
        assert!(!fixture.vfs.root().join("dir").exists());
        // Removing it twice is ENOENT.
        assert_eq!(
            fixture.vfs.rmdir(Path::new("/dir")).unwrap_err().errno(),
            errno::ENOENT
        );
        // A non-empty directory is not removed.
        fixture.vfs.mkdir(Path::new("/full"), 0o755).unwrap();
        fs::write(fixture.vfs.root().join("full/file"), b"x").unwrap();
        assert_eq!(
            fixture.vfs.rmdir(Path::new("/full")).unwrap_err().errno(),
            errno::ENOTEMPTY
        );
    }

    #[cfg(unix)]
    #[test]
    fn unlink_removes_the_link_not_its_target() {
        use std::os::unix::fs::symlink;

        let fixture = fixture();
        symlink("hello.txt", fixture.vfs.root().join("link")).unwrap();
        fixture.vfs.unlink(Path::new("/link")).unwrap();
        assert!(!fixture.vfs.root().join("link").exists());
        // The target survives.
        assert_eq!(read_all(&fixture.vfs, "/hello.txt").unwrap(), b"hello");
        // Unlinking a directory needs rmdir.
        fixture.vfs.mkdir(Path::new("/dir"), 0o755).unwrap();
        assert_eq!(
            fixture.vfs.unlink(Path::new("/dir")).unwrap_err().errno(),
            errno::EISDIR
        );
    }

    #[test]
    fn rename_moves_and_replaces() {
        let fixture = fixture();
        fixture.vfs.rename(Path::new("/hello.txt"), Path::new("/moved.txt")).unwrap();
        assert_eq!(read_all(&fixture.vfs, "/moved.txt").unwrap(), b"hello");
        fs::write(fixture.vfs.root().join("other.txt"), b"other").unwrap();
        fixture
            .vfs
            .rename(Path::new("/moved.txt"), Path::new("/other.txt"))
            .unwrap();
        assert_eq!(read_all(&fixture.vfs, "/other.txt").unwrap(), b"hello");
    }

    #[test]
    fn rename_noreplace_refuses_an_existing_destination() {
        let fixture = fixture();
        fs::write(fixture.vfs.root().join("dest.txt"), b"dest").unwrap();
        let flags = RenameFlags {
            no_replace: true,
            exchange: false,
        };
        let err = fixture
            .vfs
            .renameat2(Path::new("/"), Path::new("/hello.txt"), Path::new("/"), Path::new("/dest.txt"), flags)
            .unwrap_err();
        assert_eq!(err.errno(), errno::EEXIST);
        assert_eq!(read_all(&fixture.vfs, "/hello.txt").unwrap(), b"hello");
        assert_eq!(read_all(&fixture.vfs, "/dest.txt").unwrap(), b"dest");
    }

    #[test]
    fn rename_exchange_swaps_both_entries() {
        let fixture = fixture();
        fs::write(fixture.vfs.root().join("a.txt"), b"a").unwrap();
        fs::write(fixture.vfs.root().join("b.txt"), b"b").unwrap();
        let flags = RenameFlags {
            no_replace: false,
            exchange: true,
        };
        fixture
            .vfs
            .renameat2(Path::new("/"), Path::new("/a.txt"), Path::new("/"), Path::new("/b.txt"), flags)
            .unwrap();
        assert_eq!(read_all(&fixture.vfs, "/a.txt").unwrap(), b"b");
        assert_eq!(read_all(&fixture.vfs, "/b.txt").unwrap(), b"a");
    }

    #[test]
    fn rename_flags_decode_like_linux() {
        assert!(RenameFlags::from_linux(0).unwrap() == RenameFlags::default());
        assert_eq!(
            RenameFlags::from_linux(RenameFlags::EXCHANGE).unwrap(),
            RenameFlags {
                no_replace: false,
                exchange: true
            }
        );
        // Unknown flags, and the conflicting pair, are EINVAL.
        for flags in [4, RenameFlags::NOREPLACE | RenameFlags::EXCHANGE, -1] {
            assert_eq!(
                RenameFlags::from_linux(flags).unwrap_err().errno(),
                errno::EINVAL
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn chmod_masks_setuid_and_setgid() {
        use std::os::unix::fs::PermissionsExt;

        let fixture = fixture();
        fixture.vfs.chmod(Path::new("/hello.txt"), 0o6755).unwrap();
        let mode = fs::metadata(fixture.vfs.root().join("hello.txt"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o7777, 0o755);
    }

    #[cfg(unix)]
    #[test]
    fn chown_clears_setid_without_changing_ownership() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let fixture = fixture();
        let path = fixture.vfs.root().join("hello.txt");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o6755)).unwrap();
        let before = fs::metadata(&path).unwrap();
        fixture.vfs.chown(Path::new("/hello.txt"), Some(0), Some(0)).unwrap();
        let after = fs::metadata(&path).unwrap();
        assert_eq!(after.permissions().mode() & 0o7777, 0o755);
        assert_eq!(after.uid(), before.uid());
        assert_eq!(after.gid(), before.gid());
        // The guest always sees its single identity.
        let stat = fixture.vfs.stat(Path::new("/hello.txt")).unwrap();
        assert_eq!(stat.uid, GUEST_UID);
        assert_eq!(stat.gid, GUEST_GID);
    }

    #[test]
    fn utimens_sets_explicit_times() {
        let fixture = fixture();
        let atime = SetTime::At(GuestTimestamp {
            seconds: 1_000,
            nanoseconds: 123,
        });
        let mtime = SetTime::At(GuestTimestamp {
            seconds: 2_000,
            nanoseconds: 456,
        });
        fixture.vfs.utimens(Path::new("/hello.txt"), atime, mtime).unwrap();
        let stat = fixture.vfs.stat(Path::new("/hello.txt")).unwrap();
        assert_eq!(stat.atime.seconds, 1_000);
        assert_eq!(stat.atime.nanoseconds, 123);
        assert_eq!(stat.mtime.seconds, 2_000);
        assert_eq!(stat.mtime.nanoseconds, 456);
    }

    #[test]
    fn stat_reports_the_fields_the_runtime_needs() {
        let fixture = fixture();
        let stat = fixture.vfs.stat(Path::new("/hello.txt")).unwrap();
        assert_eq!(stat.size, 5);
        assert_eq!(stat.mode & 0o170000, 0o100000);
        assert_eq!(stat.nlink, 1);
        #[cfg(unix)]
        assert_ne!(stat.inode, 0);
        let dir = fixture.vfs.stat(Path::new("/")).unwrap();
        assert_eq!(dir.mode & 0o170000, 0o040000);
    }

    #[cfg(unix)]
    #[test]
    fn hard_links_share_inode_and_xattrs() {
        let fixture = fixture();
        fixture.vfs.link(Path::new("/hello.txt"), Path::new("/hard")).unwrap();
        let original = fixture.vfs.stat(Path::new("/hello.txt")).unwrap();
        let linked = fixture.vfs.stat(Path::new("/hard")).unwrap();
        assert_eq!(original.inode, linked.inode);
        assert_eq!(original.nlink, 2);

        fixture
            .vfs
            .setxattr(
                Path::new("/"),
                Path::new("/hello.txt"),
                b"user.shared",
                b"value",
                XattrFlags::default(),
            )
            .unwrap();
        assert_eq!(
            fixture.vfs.getxattr(Path::new("/"), Path::new("/hard"), b"user.shared").unwrap(),
            b"value"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlink_and_readlink_roundtrip() {
        let fixture = fixture();
        fixture.vfs.symlink(Path::new("hello.txt"), Path::new("/link")).unwrap();
        assert_eq!(fixture.vfs.readlink(Path::new("/link")).unwrap(), Path::new("hello.txt"));
        assert_eq!(read_all(&fixture.vfs, "/link").unwrap(), b"hello");
        // A host-looking target is stored verbatim but stays confined.
        fixture.vfs.symlink(&fixture.outside, Path::new("/host")).unwrap();
        let err = read_all(&fixture.vfs, "/host").unwrap_err();
        assert_eq!(err.errno(), errno::ENOENT);
    }

    #[cfg(unix)]
    #[test]
    fn xattrs_roundtrip_in_the_user_namespace() {
        let fixture = fixture();
        let base = Path::new("/");
        let path = Path::new("/hello.txt");
        fixture.vfs.setxattr(base, path, b"user.one", b"1", XattrFlags::default()).unwrap();
        fixture.vfs.setxattr(base, path, b"user.two", b"22", XattrFlags::default()).unwrap();
        assert_eq!(fixture.vfs.getxattr(base, path, b"user.one").unwrap(), b"1");
        assert_eq!(
            fixture.vfs.listxattr(base, path).unwrap(),
            vec![b"user.one".to_vec(), b"user.two".to_vec()]
        );
        fixture.vfs.removexattr(base, path, b"user.one").unwrap();
        assert_eq!(
            fixture.vfs.getxattr(base, path, b"user.one").unwrap_err().errno(),
            errno::ENODATA
        );
        assert_eq!(
            fixture.vfs.removexattr(base, path, b"user.one").unwrap_err().errno(),
            errno::ENODATA
        );
    }

    #[cfg(unix)]
    #[test]
    fn xattr_flags_create_and_replace() {
        let fixture = fixture();
        let base = Path::new("/");
        let path = Path::new("/hello.txt");
        let create = XattrFlags { create: true, replace: false };
        let replace = XattrFlags { create: false, replace: true };
        fixture.vfs.setxattr(base, path, b"user.flag", b"1", create).unwrap();
        assert_eq!(
            fixture.vfs.setxattr(base, path, b"user.flag", b"2", create).unwrap_err().errno(),
            errno::EEXIST
        );
        fixture.vfs.setxattr(base, path, b"user.flag", b"2", replace).unwrap();
        assert_eq!(fixture.vfs.getxattr(base, path, b"user.flag").unwrap(), b"2");
        assert_eq!(
            fixture.vfs.setxattr(base, path, b"user.missing", b"2", replace).unwrap_err().errno(),
            errno::ENODATA
        );
    }

    #[cfg(unix)]
    #[test]
    fn xattr_names_outside_the_user_namespace_are_rejected() {
        let fixture = fixture();
        let base = Path::new("/");
        let path = Path::new("/hello.txt");
        for name in [&b"trusted.x"[..], b"security.x", b"system.x", b"x"] {
            assert_eq!(
                fixture
                    .vfs
                    .setxattr(base, path, name, b"v", XattrFlags::default())
                    .unwrap_err()
                    .errno(),
                errno::EPERM,
                "name {:?}",
                String::from_utf8_lossy(name)
            );
        }
        assert_eq!(
            fixture.vfs.getxattr(base, path, b"user.missing").unwrap_err().errno(),
            errno::ENODATA
        );
    }

    #[test]
    fn flock_conflicts_between_open_file_descriptions() {
        let fixture = fixture();
        let first = fixture.vfs.open(Path::new("/"), Path::new("/hello.txt"), O_RDONLY).unwrap();
        let second = fixture.vfs.open(Path::new("/"), Path::new("/hello.txt"), O_RDONLY).unwrap();

        first.flock(LOCK_EX).unwrap();
        assert_eq!(second.flock(LOCK_EX).unwrap_err().errno(), errno::EAGAIN);
        assert_eq!(second.flock(LOCK_SH).unwrap_err().errno(), errno::EAGAIN);
        first.flock(LOCK_UN).unwrap();
        second.flock(LOCK_EX).unwrap();
        // Dropping the description releases its lock.
        drop(second);
        first.flock(LOCK_EX).unwrap();
        // Invalid operations are EINVAL, not a lock conflict.
        assert_eq!(first.flock(LOCK_SH | LOCK_EX).unwrap_err().errno(), errno::EINVAL);
        assert_eq!(first.flock(0).unwrap_err().errno(), errno::EINVAL);
    }

    #[test]
    fn fcntl_locks_split_and_release() {
        let fixture = fixture();
        let first = fixture.vfs.open(Path::new("/"), Path::new("/hello.txt"), O_RDONLY).unwrap();
        let second = fixture.vfs.open(Path::new("/"), Path::new("/hello.txt"), O_RDONLY).unwrap();

        first
            .fcntl_lock(1, F_SETLK, LockSpec::new(0, 10, Some(LockKind::Write)))
            .unwrap();
        let conflict = second
            .fcntl_lock(2, F_GETLK, LockSpec::new(5, 10, Some(LockKind::Read)))
            .unwrap()
            .unwrap();
        assert_eq!(conflict.start, 0);
        assert_eq!(conflict.length, 10);
        assert_eq!(conflict.kind, LockKind::Write);
        assert_eq!(conflict.pid, 1);
        assert_eq!(
            second
                .fcntl_lock(2, F_SETLK, LockSpec::new(5, 10, Some(LockKind::Write)))
                .unwrap_err()
                .errno(),
            errno::EAGAIN
        );

        // Release the middle: the two edges stay locked.
        first
            .fcntl_lock(1, F_SETLK, LockSpec::new(3, 4, None))
            .unwrap();
        assert!(second
            .fcntl_lock(2, F_GETLK, LockSpec::new(4, 1, Some(LockKind::Read)))
            .unwrap()
            .is_none());
        assert!(second
            .fcntl_lock(2, F_GETLK, LockSpec::new(0, 1, Some(LockKind::Read)))
            .unwrap()
            .is_some());
        assert!(second
            .fcntl_lock(2, F_GETLK, LockSpec::new(8, 1, Some(LockKind::Read)))
            .unwrap()
            .is_some());

        // Dropping the holder releases the rest.
        drop(first);
        second
            .fcntl_lock(2, F_SETLK, LockSpec::new(0, 10, Some(LockKind::Write)))
            .unwrap();
    }

    fn proc_snapshot(pid: u32, exe: &str) -> ProcSnapshot {
        let mut snapshot = ProcSnapshot::default();
        snapshot.pid = pid;
        snapshot.pgrp = pid;
        snapshot.session = pid;
        snapshot.comm = b"nix".to_vec();
        snapshot.exe = PathBuf::from(exe);
        snapshot.cwd = PathBuf::from("/work");
        snapshot.argv = vec![exe.as_bytes().to_vec(), b"--version".to_vec()];
        snapshot.env = vec![b"HOME=/root".to_vec()];
        snapshot.maps = "00400000-00401000 r-xp 00000000 00:00 0\n".to_owned();
        snapshot
            .fds
            .insert(3, ProcFdTarget::Path(PathBuf::from("/hello.txt")));
        snapshot
    }

    #[test]
    fn proc_self_and_pid_links_resolve_and_readlink() {
        let fixture = fixture();
        let mut snapshot = proc_snapshot(1, "/nix/bin/nix");
        snapshot
            .fds
            .insert(4, ProcFdTarget::Path(PathBuf::from("/hello.txt")));
        fixture.vfs.update_proc(snapshot);
        fixture.vfs.set_proc_current(1);

        assert_eq!(
            fixture.vfs.readlink(Path::new("/proc/self")).unwrap(),
            Path::new("1")
        );
        assert_eq!(
            fixture.vfs.readlink(Path::new("/proc/self/exe")).unwrap(),
            Path::new("/nix/bin/nix")
        );
        assert_eq!(
            fixture.vfs.readlink(Path::new("/proc/1/exe")).unwrap(),
            Path::new("/nix/bin/nix")
        );
        assert_eq!(
            fixture.vfs.readlink(Path::new("/proc/self/cwd")).unwrap(),
            Path::new("/work")
        );
        assert_eq!(
            fixture.vfs.stat(Path::new("/proc/self")).unwrap().mode & 0o170000,
            0o040000
        );
        let link = fixture.vfs.lstat(Path::new("/proc/self/exe")).unwrap();
        assert_eq!(link.mode & 0o170000, 0o120000);

        // A second process is visible by pid; an unknown pid is ENOENT.
        fixture.vfs.update_proc(proc_snapshot(42, "/bin/busybox"));
        assert_eq!(
            fixture.vfs.readlink(Path::new("/proc/42/exe")).unwrap(),
            Path::new("/bin/busybox")
        );
        assert_eq!(
            fixture
                .vfs
                .readlink(Path::new("/proc/999/exe"))
                .unwrap_err()
                .errno(),
            errno::ENOENT
        );
        assert_eq!(
            fixture.vfs.stat(Path::new("/proc/999")).unwrap_err().errno(),
            errno::ENOENT
        );
    }

    #[test]
    fn proc_exe_symlink_follows_into_the_guest_root() {
        let fixture = fixture();
        let guest_exe = fixture.vfs.root().join("nix/bin/nix");
        fs::create_dir_all(guest_exe.parent().unwrap()).unwrap();
        fs::write(&guest_exe, b"nix-binary").unwrap();
        fixture.vfs.update_proc(proc_snapshot(1, "/nix/bin/nix"));
        fixture.vfs.set_proc_current(1);

        assert_eq!(read_all(&fixture.vfs, "/proc/self/exe").unwrap(), b"nix-binary");
        let stat = fixture.vfs.stat(Path::new("/proc/self/exe")).unwrap();
        assert_eq!(stat.mode & 0o170000, 0o100000);
        assert_eq!(stat.size, 10);
    }

    #[test]
    fn proc_files_are_synthesized_and_read_only() {
        let fixture = fixture();
        fixture.vfs.update_proc(proc_snapshot(1, "/nix/bin/nix"));
        fixture.vfs.set_proc_current(1);

        let cmdline = read_all(&fixture.vfs, "/proc/self/cmdline").unwrap();
        assert_eq!(cmdline, b"/nix/bin/nix\0--version\0");
        let status = String::from_utf8(read_all(&fixture.vfs, "/proc/self/status").unwrap()).unwrap();
        assert!(status.contains("Name:\tnix\n"));
        assert!(status.contains("Pid:\t1\n"));
        assert!(status.contains("PPid:\t0\n"));
        assert_eq!(
            read_all(&fixture.vfs, "/proc/1/maps").unwrap(),
            b"00400000-00401000 r-xp 00000000 00:00 0\n"
        );
        assert_eq!(
            read_all(&fixture.vfs, "/proc/1/comm").unwrap(),
            b"nix\n"
        );

        let err = fixture
            .vfs
            .open(Path::new("/"), Path::new("/proc/self/cmdline"), O_WRONLY)
            .unwrap_err();
        assert_eq!(err.errno(), errno::EROFS);
        assert_eq!(
            fixture
                .vfs
                .readlink(Path::new("/proc/self/cmdline"))
                .unwrap_err()
                .errno(),
            errno::EINVAL
        );
        assert_eq!(
            fixture
                .vfs
                .mkdir(Path::new("/proc/1/new"), 0o755)
                .unwrap_err()
                .errno(),
            errno::ENOENT
        );
    }

    #[test]
    fn proc_global_files_are_deterministic_guest_views() {
        let mut fixture = fixture();
        let extra = fixture._temp.path().join("extra-ro");
        fs::create_dir_all(&extra).unwrap();
        fixture
            .vfs
            .mount("/mnt/with space", &extra, true)
            .unwrap();
        fixture.vfs.update_proc(proc_snapshot(1, "/nix/bin/nix"));
        fixture.vfs.set_proc_current(1);
        fixture.vfs.update_proc_system(ProcSystem {
            mem_total_bytes: 64 * 1024 * 1024,
            mem_free_bytes: 48 * 1024 * 1024,
            mem_available_bytes: 56 * 1024 * 1024,
            uptime_secs: 42,
            boot_epoch_secs: 1_700_000_000,
            processes: 3,
        });

        let stat = String::from_utf8(read_all(&fixture.vfs, "/proc/stat").unwrap()).unwrap();
        assert!(stat.contains("cpu  0 0 0 0 0 0 0 0 0 0\n"));
        assert!(stat.contains("cpu0 0 0 0 0 0 0 0 0 0 0\n"));
        assert!(stat.contains("ctxt 0\n"));
        assert!(stat.contains("btime 1700000000\n"));
        assert!(stat.contains("processes 3\n"));
        assert!(stat.contains("procs_running 1\n"));

        let cpuinfo = String::from_utf8(read_all(&fixture.vfs, "/proc/cpuinfo").unwrap()).unwrap();
        assert!(cpuinfo.contains("processor\t: 0\n"));
        assert!(cpuinfo.contains("Features\t: fp asimd\n"));
        assert!(cpuinfo.contains("CPU architecture: 8\n"));
        assert!(cpuinfo.contains("Hardware\t: anix aarch64\n"));

        let meminfo = String::from_utf8(read_all(&fixture.vfs, "/proc/meminfo").unwrap()).unwrap();
        assert!(meminfo
            .lines()
            .any(|line| line.starts_with("MemTotal:") && line.ends_with("65536 kB")));
        assert!(meminfo
            .lines()
            .any(|line| line.starts_with("MemFree:") && line.ends_with("49152 kB")));
        assert!(meminfo
            .lines()
            .any(|line| line.starts_with("MemAvailable:") && line.ends_with("57344 kB")));
        assert!(meminfo
            .lines()
            .any(|line| line.starts_with("SwapTotal:") && line.ends_with("0 kB")));

        let mounts = String::from_utf8(read_all(&fixture.vfs, "/proc/mounts").unwrap()).unwrap();
        assert_eq!(
            mounts,
            "rootfs / rootfs rw 0 0\nanix /mnt/with\\040space anix ro 0 0\nproc /proc proc ro 0 0\n"
        );
        assert!(!mounts.contains(fixture.vfs.root().to_str().unwrap()));

        for path in ["/proc/stat", "/proc/cpuinfo", "/proc/meminfo", "/proc/mounts"] {
            let err = fixture
                .vfs
                .open(Path::new("/"), Path::new(path), O_WRONLY)
                .unwrap_err();
            assert_eq!(err.errno(), errno::EROFS, "{path}");
        }
        let mut root = fixture
            .vfs
            .open(Path::new("/"), Path::new("/proc"), O_RDONLY)
            .unwrap();
        let entries = root.read_directory(4096).unwrap();
        for name in [
            b"cpuinfo\0".as_slice(),
            b"meminfo\0",
            b"mounts\0",
            b"stat\0",
        ] {
            assert!(entries.windows(name.len()).any(|window| window == name));
        }
    }

    #[test]
    fn proc_self_fd_exposes_guest_paths_and_directory_entries() {
        let fixture = fixture();
        fixture.vfs.update_proc(proc_snapshot(1, "/bin/busybox"));
        fixture.vfs.set_proc_current(1);

        assert_eq!(
            fixture.vfs.readlink(Path::new("/proc/self/fd/3")).unwrap(),
            Path::new("/hello.txt")
        );
        assert_eq!(
            read_all(&fixture.vfs, "/proc/self/fd/3").unwrap(),
            b"hello"
        );
        assert_eq!(
            fixture
                .vfs
                .readlink(Path::new("/proc/self/fd/99"))
                .unwrap_err()
                .errno(),
            errno::ENOENT
        );

        let mut dir = fixture.vfs.open(Path::new("/"), Path::new("/proc/self/fd"), O_RDONLY).unwrap();
        let bytes = dir.read_directory(4096).unwrap();
        assert!(bytes.windows(2).any(|window| window == b"3\0"));
        // Reopen a fresh synthetic directory to check the entries are stable.
        let mut dir = fixture.vfs.open(Path::new("/"), Path::new("/proc/1/fd"), O_RDONLY).unwrap();
        let entries = dir.read_directory(4096).unwrap();
        assert!(!entries.is_empty());
    }

    #[test]
    fn proc_never_traverses_host_paths_and_rejects_parent_escapes() {
        let fixture = fixture();
        // Even if the host root has a proc directory with misleading files,
        // the synthetic proc layer wins.
        let host_proc = fixture.vfs.root().join("proc");
        fs::create_dir_all(host_proc.join("self")).unwrap();
        fs::write(host_proc.join("self/exe"), b"host").unwrap();
        fs::write(host_proc.join("leak"), b"host").unwrap();
        fixture.vfs.update_proc(proc_snapshot(1, "/bin/busybox"));
        fixture.vfs.set_proc_current(1);

        assert_eq!(
            fixture.vfs.readlink(Path::new("/proc/self/exe")).unwrap(),
            Path::new("/bin/busybox")
        );
        assert_eq!(
            fixture.vfs.stat(Path::new("/proc/leak")).unwrap_err().errno(),
            errno::ENOENT
        );
        assert_eq!(
            fixture
                .vfs
                .open(Path::new("/"), Path::new("/proc/../outside.txt"), O_RDONLY)
                .unwrap_err()
                .errno(),
            errno::ENOENT
        );
        for path in ["/proc/../../outside.txt", "/proc/self/../../../outside.txt"] {
            assert_eq!(
                fixture.vfs.readlink(Path::new(path)).unwrap_err().errno(),
                errno::EACCES,
                "{path}"
            );
            assert_eq!(
                read_all(&fixture.vfs, path).unwrap_err().errno(),
                errno::EACCES,
                "{path}"
            );
        }
        // Unknown pid components stay ENOENT rather than falling through.
        for path in ["/proc/12345", "/proc/12345/exe", "/proc/notapid/status"] {
            assert_eq!(
                fixture.vfs.stat(Path::new(path)).unwrap_err().errno(),
                errno::ENOENT,
                "{path}"
            );
        }
    }

    #[test]
    fn exchange_fallback_swaps_or_leaves_both_untouched() {
        let fixture = fixture();
        let root = fixture.vfs.root();
        fs::write(root.join("a"), b"a").unwrap();
        fs::write(root.join("b"), b"b").unwrap();

        exchange_fallback(&root.join("a"), &root.join("b")).unwrap();
        assert_eq!(fs::read(root.join("a")).unwrap(), b"b");
        assert_eq!(fs::read(root.join("b")).unwrap(), b"a");

        // A missing source fails before anything moves.
        let err = exchange_fallback(&root.join("missing"), &root.join("b")).unwrap_err();
        assert_eq!(err.errno(), errno::ENOENT);
        assert_eq!(fs::read(root.join("a")).unwrap(), b"b");
        assert_eq!(fs::read(root.join("b")).unwrap(), b"a");
    }
}
