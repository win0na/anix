//! Memory-mapping syscalls: `mmap`, `munmap`, `mprotect`, `msync`, `madvise`.
//!
//! Anonymous mappings and file-backed mappings with `MAP_PRIVATE` or
//! `MAP_SHARED` are supported. A private file mapping copies the file
//! contents and never writes back; a shared file mapping writes changed pages
//! back to the file on `msync` and unmap. There is no shared page cache, so a
//! mapping does not observe later writes to the file and separate mappings of
//! one file do not share pages. `mremap` supports in-place resizing and
//! `MREMAP_MAYMOVE` relocation; `MREMAP_DONTUNMAP` is not implemented. Shared
//! anonymous mappings fail with a typed errno instead of pretending.
//!
//! Every mapping is page aligned, bounded by
//! [`crate::memory::MAX_MAPPED_PAGES`], and never writable and executable at
//! the same time: the runtime's W^X policy (see [`crate::jit`]) rejects
//! `PROT_WRITE | PROT_EXEC` for both `mmap` and `mprotect` with `EACCES`.
//!
//! Anonymous `MAP_NORESERVE` mappings reserve sparse address space without
//! host pages. Pages enter the eager-host-memory budget only when a guest
//! write materializes them, so gigabyte-scale reservations succeed.
//!
//! `msync` writes dirty shared pages back through the VFS; `MS_SYNC`,
//! `MS_ASYNC` and `MS_INVALIDATE` behave the same because there is no page
//! cache to keep the write asynchronous or to invalidate. `madvise` supports
//! the advisory hints as no-ops and `MADV_DONTNEED` by discarding pages
//! (anonymous pages are zeroed, file pages reload from their file).

use std::io;
use std::sync::{Arc, MutexGuard};

use crate::host::Host;
use crate::memory::{
    FileBacking, MemoryError, Permissions, MAX_GUEST_ADDR, MAX_MAPPED_PAGES, PAGE_SIZE,
};
use crate::process::{FileDescriptor, Process, SharedFile};
use crate::vfs::OpenFile;

use super::{errno, lock_file, Kernel};

/// `PROT_NONE`.
pub const PROT_NONE: i32 = 0;
/// `PROT_READ`.
pub const PROT_READ: i32 = 1;
/// `PROT_WRITE`.
pub const PROT_WRITE: i32 = 2;
/// `PROT_EXEC`.
pub const PROT_EXEC: i32 = 4;

/// `MAP_SHARED`.
pub const MAP_SHARED: i32 = 0x01;
/// `MAP_PRIVATE`.
pub const MAP_PRIVATE: i32 = 0x02;
/// `MAP_FIXED`.
pub const MAP_FIXED: i32 = 0x10;
/// `MAP_ANONYMOUS`.
pub const MAP_ANONYMOUS: i32 = 0x20;
/// `MAP_NORESERVE`.
pub const MAP_NORESERVE: i32 = 0x4000;
/// `MAP_POPULATE`.
pub const MAP_POPULATE: i32 = 0x8000;
/// `MAP_STACK`.
pub const MAP_STACK: i32 = 0x20000;
/// `MAP_FIXED_NOREPLACE`.
pub const MAP_FIXED_NOREPLACE: i32 = 0x100000;

/// `MREMAP_MAYMOVE`: the mapping may move to a new address.
pub const MREMAP_MAYMOVE: i32 = 1;
/// `MREMAP_FIXED`: move the mapping to the requested new address.
pub const MREMAP_FIXED: i32 = 2;
/// `MREMAP_DONTUNMAP`: leave the old mapping in place (unsupported).
pub const MREMAP_DONTUNMAP: i32 = 4;

/// `MADV_NORMAL`.
pub const MADV_NORMAL: i32 = 0;
/// `MADV_RANDOM`.
pub const MADV_RANDOM: i32 = 1;
/// `MADV_SEQUENTIAL`.
pub const MADV_SEQUENTIAL: i32 = 2;
/// `MADV_WILLNEED`.
pub const MADV_WILLNEED: i32 = 3;
/// `MADV_DONTNEED`.
pub const MADV_DONTNEED: i32 = 4;
/// `MADV_FREE`.
pub const MADV_FREE: i32 = 8;
/// `MADV_DONTFORK`.
pub const MADV_DONTFORK: i32 = 10;
/// `MADV_HUGEPAGE`.
pub const MADV_HUGEPAGE: i32 = 14;
/// `MADV_NOHUGEPAGE`.
pub const MADV_NOHUGEPAGE: i32 = 15;
/// `MADV_COLD`.
pub const MADV_COLD: i32 = 20;

/// `MS_ASYNC`.
pub const MS_ASYNC: i32 = 1;
/// `MS_INVALIDATE`.
pub const MS_INVALIDATE: i32 = 2;
/// `MS_SYNC`.
pub const MS_SYNC: i32 = 4;

impl<H: Host> Kernel<H> {
    /// `mmap(addr, len, prot, flags, fd, offset)`.
    pub(super) fn sys_mmap(
        &mut self,
        process: &mut Process,
        addr: u64,
        len: u64,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: u64,
    ) -> i64 {
        match map_region(self, process, addr, len, prot, flags, fd, offset) {
            Ok(mapped) => mapped as i64,
            Err(errno) => -(errno) as i64,
        }
    }

    /// `mremap(old_addr, old_len, new_len, flags, new_addr)`.
    ///
    /// Resizes a mapping in place or relocates it when `MREMAP_MAYMOVE` is
    /// set, preserving contents, permissions and file backing. `MREMAP_FIXED`
    /// moves to `new_addr` and replaces mappings there. `MREMAP_DONTUNMAP`
    /// is not supported and returns `ENOTSUP`.
    pub(super) fn sys_mremap(
        &mut self,
        process: &mut Process,
        old_addr: u64,
        old_size: u64,
        new_size: u64,
        flags: i32,
        new_addr: u64,
    ) -> i64 {
        let known = MREMAP_MAYMOVE | MREMAP_FIXED | MREMAP_DONTUNMAP;
        if flags & !known != 0 {
            return -(errno::EINVAL) as i64;
        }
        let fixed = flags & MREMAP_FIXED != 0;
        let may_move = flags & MREMAP_MAYMOVE != 0;
        if flags & MREMAP_DONTUNMAP != 0 {
            return if fixed {
                -(errno::EINVAL) as i64
            } else {
                -(errno::ENOTSUP) as i64
            };
        }
        if old_addr % PAGE_SIZE != 0 || old_size == 0 || new_size == 0 {
            return -(errno::EINVAL) as i64;
        }
        if fixed && !may_move {
            return -(errno::EINVAL) as i64;
        }
        let Some(old_len) = round_up(old_size) else {
            return -(errno::EINVAL) as i64;
        };
        let Some(new_len) = round_up(new_size) else {
            return -(errno::EINVAL) as i64;
        };
        let old_end = match old_addr.checked_add(old_len) {
            Some(end) if end <= MAX_GUEST_ADDR => end,
            _ => return -(errno::EFAULT) as i64,
        };
        let target = if fixed {
            if new_addr % PAGE_SIZE != 0 {
                return -(errno::EINVAL) as i64;
            }
            if new_addr < PAGE_SIZE {
                return -(errno::EPERM) as i64;
            }
            let target_end = match new_addr.checked_add(new_len) {
                Some(end) if end <= MAX_GUEST_ADDR => end,
                _ => return -(errno::ENOMEM) as i64,
            };
            if old_addr < target_end && new_addr < old_end {
                return -(errno::EINVAL) as i64;
            }
            Some(new_addr)
        } else {
            None
        };
        match process
            .memory
            .remap(old_addr, old_len, new_len, target, may_move)
        {
            Ok(addr) => addr as i64,
            Err(err) => -(remap_errno(&err)) as i64,
        }
    }

    /// `munmap(addr, len)`: unmapping already-unmapped pages succeeds.
    ///
    /// Dirty shared file pages are written back before they are dropped, so a
    /// write-back failure is reported as `EIO` after the range is unmapped.
    pub(super) fn sys_munmap(&mut self, process: &mut Process, addr: u64, len: u64) -> i64 {
        if addr % PAGE_SIZE != 0 || len == 0 {
            return -(errno::EINVAL) as i64;
        }
        let Some(len) = round_up(len) else {
            return -(errno::EINVAL) as i64;
        };
        match process.memory.unmap_loose(addr, len) {
            Ok(()) => 0,
            Err(MemoryError::BackingFailed { .. }) => -(errno::EIO) as i64,
            Err(_) => -(errno::EINVAL) as i64,
        }
    }

    /// `mprotect(addr, len, prot)`.
    pub(super) fn sys_mprotect(
        &mut self,
        process: &mut Process,
        addr: u64,
        len: u64,
        prot: i32,
    ) -> i64 {
        if addr % PAGE_SIZE != 0 {
            return -(errno::EINVAL) as i64;
        }
        let permissions = match permissions(prot) {
            Ok(permissions) => permissions,
            Err(errno) => return -(errno) as i64,
        };
        if len == 0 {
            return 0;
        }
        let Some(len) = round_up(len) else {
            return -(errno::ENOMEM) as i64;
        };
        match process.memory.protect(addr, len, permissions) {
            Ok(()) => 0,
            Err(MemoryError::Unmapped { .. } | MemoryError::OutOfRange { .. }) => {
                -(errno::ENOMEM) as i64
            }
            Err(MemoryError::BackingNotWritable { .. }) => -(errno::EACCES) as i64,
            Err(_) => -(errno::EINVAL) as i64,
        }
    }

    /// `msync(addr, len, flags)`.
    ///
    /// Writes dirty pages of shared file mappings back to their files. The
    /// whole range must be mapped; anonymous and private pages are ignored.
    /// `MS_SYNC`, `MS_ASYNC` and `MS_INVALIDATE` behave the same because the
    /// runtime has no page cache.
    pub(super) fn sys_msync(
        &mut self,
        process: &mut Process,
        addr: u64,
        len: u64,
        flags: i32,
    ) -> i64 {
        if addr % PAGE_SIZE != 0 {
            return -(errno::EINVAL) as i64;
        }
        let known = MS_ASYNC | MS_INVALIDATE | MS_SYNC;
        if flags & !known != 0 || flags & MS_ASYNC != 0 && flags & MS_SYNC != 0 {
            return -(errno::EINVAL) as i64;
        }
        if len == 0 {
            return 0;
        }
        let Some(len) = round_up(len) else {
            return -(errno::ENOMEM) as i64;
        };
        match process.memory.msync(addr, len) {
            Ok(()) => 0,
            Err(MemoryError::BackingFailed { .. }) => -(errno::EIO) as i64,
            Err(MemoryError::OutOfRange { .. } | MemoryError::Unmapped { .. }) => {
                -(errno::ENOMEM) as i64
            }
            Err(_) => -(errno::EINVAL) as i64,
        }
    }

    /// `madvise(addr, len, advice)`.
    ///
    /// Advisory hints are accepted and ignored; `MADV_DONTNEED` drops the
    /// contents of mapped anonymous pages. Anything else is `EINVAL`.
    pub(super) fn sys_madvise(
        &mut self,
        process: &mut Process,
        addr: u64,
        len: u64,
        advice: i32,
    ) -> i64 {
        if addr % PAGE_SIZE != 0 || len == 0 {
            return -(errno::EINVAL) as i64;
        }
        let Some(len) = round_up(len) else {
            return -(errno::EINVAL) as i64;
        };
        match advice {
            MADV_DONTNEED => match process.memory.discard(addr, len) {
                Ok(()) => 0,
                Err(MemoryError::OutOfRange { .. }) => -(errno::ENOMEM) as i64,
                Err(_) => -(errno::ENOMEM) as i64,
            },
            MADV_NORMAL | MADV_RANDOM | MADV_SEQUENTIAL | MADV_WILLNEED | MADV_FREE
            | MADV_DONTFORK | MADV_HUGEPAGE | MADV_NOHUGEPAGE | MADV_COLD => {
                match process.memory.check_access(addr, len, Permissions::NONE) {
                    Ok(()) => 0,
                    Err(_) => -(errno::ENOMEM) as i64,
                }
            }
            _ => -(errno::EINVAL) as i64,
        }
    }
}

fn map_region<H: Host>(
    _kernel: &mut Kernel<H>,
    process: &mut Process,
    addr: u64,
    len: u64,
    prot: i32,
    flags: i32,
    fd: i32,
    offset: u64,
) -> Result<u64, i32> {
    let permissions = permissions(prot)?;
    if len == 0 {
        return Err(errno::EINVAL);
    }
    let len = round_up(len).ok_or(errno::EINVAL)?;

    let known = MAP_SHARED
        | MAP_PRIVATE
        | MAP_FIXED
        | MAP_ANONYMOUS
        | MAP_NORESERVE
        | MAP_POPULATE
        | MAP_STACK
        | MAP_FIXED_NOREPLACE;
    if flags & !known != 0 {
        return Err(errno::EINVAL);
    }
    // `MAP_SHARED_VALIDATE` is both bits; one of the two must be set.
    let shared = flags & MAP_SHARED != 0;
    if !shared && flags & MAP_PRIVATE == 0 {
        return Err(errno::EINVAL);
    }
    if shared && flags & MAP_ANONYMOUS != 0 {
        // Sharing anonymous memory needs a shared page cache or fork, which
        // the runtime does not have.
        return Err(errno::ENOTSUP);
    }
    let fixed = flags & MAP_FIXED != 0;
    let no_replace = flags & MAP_FIXED_NOREPLACE != 0;
    if fixed && no_replace {
        return Err(errno::EINVAL);
    }
    if (fixed || no_replace) && addr % PAGE_SIZE != 0 {
        return Err(errno::EINVAL);
    }
    // Never let a guest map the null page and turn a null-pointer bug into a
    // silent read.
    if (fixed || no_replace) && addr < PAGE_SIZE {
        return Err(errno::EPERM);
    }
    // Bound fixed ranges before constructing them, so a wrapping end is a
    // typed error instead of a panic.
    if (fixed || no_replace)
        && addr
            .checked_add(len)
            .is_none_or(|end| end > crate::memory::MAX_GUEST_ADDR)
    {
        return Err(errno::ENOMEM);
    }

    let file = if flags & MAP_ANONYMOUS != 0 {
        None
    } else {
        if offset % PAGE_SIZE != 0 || offset.checked_add(len).is_none() {
            return Err(errno::EINVAL);
        }
        match process.fds.get(fd) {
            Some(FileDescriptor::File(file)) => Some(file.clone()),
            _ => return Err(errno::EBADF),
        }
    };

    // Anonymous `MAP_NORESERVE` mappings reserve sparse address space and
    // back pages only when the guest writes them, like Linux overcommit.
    let sparse = flags & MAP_NORESERVE != 0
        && flags & MAP_ANONYMOUS != 0
        && !fixed
        && !no_replace;

    // Check the page budget before choosing an address or allocating.
    if !sparse {
        let pages = len / PAGE_SIZE;
        let available = MAX_MAPPED_PAGES.saturating_sub(process.memory.mapped_pages()) as u64;
        if pages > available {
            return Err(errno::ENOMEM);
        }
    }

    let target = if fixed || no_replace {
        if no_replace
            && (addr..addr + len)
                .step_by(PAGE_SIZE as usize)
                .any(|page| process.memory.is_mapped(page))
        {
            return Err(errno::EEXIST);
        }
        addr
    } else {
        process
            .memory
            .find_free_range(addr, len)
            .map_err(|err| memory_errno(&err))?
    };

    if fixed {
        process
            .memory
            .unmap_loose(target, len)
            .map_err(|err| memory_errno(&err))?;
    }

    match file {
        None if sparse => process
            .memory
            .reserve(target, len, permissions)
            .map_err(|err| memory_errno(&err))?,
        None => process
            .memory
            .map(target, len, permissions)
            .map_err(|err| memory_errno(&err))?,
        Some(file) => {
            // Validate the descriptor before touching the address space, and
            // release the lock: reading the file goes through the backing.
            {
                let guard = lock_file(&file);
                if guard.is_directory().unwrap_or(false) {
                    return Err(errno::EISDIR);
                }
                if permissions.execute {
                    let mode = guard.metadata().map_err(|err| err.errno())?.mode;
                    if mode & 0o100 == 0 {
                        return Err(errno::EACCES);
                    }
                }
            }
            let backing: Arc<dyn FileBacking> = Arc::new(DescriptorBacking { file });
            process
                .memory
                .map_file(target, len, permissions, backing, offset, shared)
                .map_err(|err| memory_errno(&err))?;
        }
    }
    Ok(target)
}

/// A [`FileBacking`] over a guest open file description.
///
/// Holding the shared descriptor keeps the file open after the guest closes
/// it, like a mapping does on Linux.
#[derive(Debug)]
struct DescriptorBacking {
    file: SharedFile,
}

impl DescriptorBacking {
    fn lock(&self) -> MutexGuard<'_, OpenFile> {
        lock_file(&self.file)
    }
}

impl FileBacking for DescriptorBacking {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.lock().read_at(offset, buf)
    }

    fn write_at(&self, offset: u64, data: &[u8]) -> io::Result<usize> {
        self.lock().write_at(offset, data)
    }

    fn file_len(&self) -> io::Result<u64> {
        self.lock().size()
    }

    fn writable(&self) -> bool {
        self.lock().writable()
    }
}

fn permissions(prot: i32) -> Result<Permissions, i32> {
    if prot & !(PROT_READ | PROT_WRITE | PROT_EXEC) != 0 {
        return Err(errno::EINVAL);
    }
    if prot & PROT_WRITE != 0 && prot & PROT_EXEC != 0 {
        // W^X: the host bridge never permits writable executable memory.
        return Err(errno::EACCES);
    }
    Ok(Permissions {
        read: prot & PROT_READ != 0,
        write: prot & PROT_WRITE != 0,
        execute: prot & PROT_EXEC != 0,
    })
}

fn round_up(len: u64) -> Option<u64> {
    len.checked_add(PAGE_SIZE - 1)
        .map(|value| value & !(PAGE_SIZE - 1))
}

fn remap_errno(err: &MemoryError) -> i32 {
    match err {
        MemoryError::Misaligned { .. } | MemoryError::InvalidRange { .. } => errno::EINVAL,
        MemoryError::Unmapped { .. } => errno::EFAULT,
        MemoryError::OutOfRange { .. }
        | MemoryError::AlreadyMapped { .. }
        | MemoryError::AddressSpaceFull { .. } => errno::ENOMEM,
        MemoryError::BackingFailed { .. } => errno::EIO,
        MemoryError::PermissionDenied { .. } | MemoryError::BackingNotWritable { .. } => {
            errno::EACCES
        }
    }
}

fn memory_errno(err: &MemoryError) -> i32 {
    match err {
        MemoryError::AlreadyMapped { .. } => errno::EEXIST,
        MemoryError::PermissionDenied { .. } | MemoryError::BackingNotWritable { .. } => {
            errno::EACCES
        }
        MemoryError::Misaligned { .. } | MemoryError::InvalidRange { .. } => errno::EINVAL,
        MemoryError::BackingFailed { .. } => errno::EIO,
        MemoryError::OutOfRange { .. }
        | MemoryError::Unmapped { .. }
        | MemoryError::AddressSpaceFull { .. } => errno::ENOMEM,
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{call, setup, write_path};
    use super::*;
    use crate::memory::MAX_GUEST_ADDR;

    const O_RDONLY: i32 = 0;
    const O_RDWR: i32 = 2;
    const AT_FDCWD: i32 = -100;
    /// Scratch address for guest paths (inside the test scratch pages).
    const PATH: u64 = 0x1000;

    fn mmap(
        kernel: &mut Kernel<crate::host::HeadlessHost>,
        process: &mut Process,
        addr: u64,
        len: u64,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: u64,
    ) -> i64 {
        call(
            kernel,
            process,
            super::super::nr::MMAP,
            [addr, len, prot as u64, flags as u64, fd as u64, offset],
        )
    }

    fn munmap(
        kernel: &mut Kernel<crate::host::HeadlessHost>,
        process: &mut Process,
        addr: u64,
        len: u64,
    ) -> i64 {
        call(
            kernel,
            process,
            super::super::nr::MUNMAP,
            [addr, len, 0, 0, 0, 0],
        )
    }

    fn mremap(
        kernel: &mut Kernel<crate::host::HeadlessHost>,
        process: &mut Process,
        old_addr: u64,
        old_len: u64,
        new_len: u64,
        flags: i32,
        new_addr: u64,
    ) -> i64 {
        call(
            kernel,
            process,
            super::super::nr::MREMAP,
            [old_addr, old_len, new_len, flags as u64, new_addr, 0],
        )
    }

    fn mprotect(
        kernel: &mut Kernel<crate::host::HeadlessHost>,
        process: &mut Process,
        addr: u64,
        len: u64,
        prot: i32,
    ) -> i64 {
        call(
            kernel,
            process,
            super::super::nr::MPROTECT,
            [addr, len, prot as u64, 0, 0, 0],
        )
    }

    fn msync(
        kernel: &mut Kernel<crate::host::HeadlessHost>,
        process: &mut Process,
        addr: u64,
        len: u64,
        flags: i32,
    ) -> i64 {
        call(
            kernel,
            process,
            super::super::nr::MSYNC,
            [addr, len, flags as u64, 0, 0, 0],
        )
    }

    /// Opens `path` in the guest VFS and returns its descriptor.
    fn open(
        kernel: &mut Kernel<crate::host::HeadlessHost>,
        process: &mut Process,
        path: &str,
        flags: i32,
    ) -> i32 {
        write_path(process, PATH, path);
        let fd = call(
            kernel,
            process,
            super::super::nr::OPENAT,
            [AT_FDCWD as u64, PATH, flags as u64, 0, 0, 0],
        );
        assert!(fd >= 3, "open failed: {fd}");
        fd as i32
    }

    #[test]
    fn anonymous_mapping_roundtrips() {
        let (_temp, mut kernel, mut process) = setup("mmap");
        assert_eq!(permissions(PROT_NONE), Ok(Permissions::NONE));
        let anonymous = MAP_PRIVATE | MAP_ANONYMOUS;
        let addr = mmap(
            &mut kernel,
            &mut process,
            0,
            PAGE_SIZE,
            PROT_READ | PROT_WRITE,
            anonymous,
            -1,
            0,
        );
        assert!(addr > 0, "mmap failed: {addr}");
        let addr = addr as u64;
        assert_eq!(addr % PAGE_SIZE, 0);
        process.memory.write(addr, b"hello").unwrap();
        let mut buf = [0u8; 5];
        process.memory.read(addr, &mut buf).unwrap();
        assert_eq!(&buf, b"hello");

        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                super::super::nr::MUNMAP,
                [addr, PAGE_SIZE, 0, 0, 0, 0]
            ),
            0
        );
        assert!(!process.memory.is_mapped(addr));
        // Unmapping the same range again succeeds, like Linux.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                super::super::nr::MUNMAP,
                [addr, PAGE_SIZE, 0, 0, 0, 0]
            ),
            0
        );
    }

    #[test]
    fn invalid_mapping_arguments_are_typed() {
        let (_temp, mut kernel, mut process) = setup("mmap-invalid");
        let anonymous = MAP_PRIVATE | MAP_ANONYMOUS;
        // Zero length.
        assert_eq!(
            mmap(&mut kernel, &mut process, 0, 0, PROT_READ, anonymous, -1, 0),
            -(errno::EINVAL) as i64
        );
        // W+X is denied by the host bridge policy.
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                0,
                PAGE_SIZE,
                PROT_READ | PROT_WRITE | PROT_EXEC,
                anonymous,
                -1,
                0
            ),
            -(errno::EACCES) as i64
        );
        // Unknown protection and flag bits.
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                0,
                PAGE_SIZE,
                0x8,
                anonymous,
                -1,
                0
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                0,
                PAGE_SIZE,
                PROT_READ,
                MAP_PRIVATE | MAP_ANONYMOUS | 0x4000_0000,
                -1,
                0
            ),
            -(errno::EINVAL) as i64
        );
        // Shared mappings are unsupported.
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                0,
                PAGE_SIZE,
                PROT_READ,
                MAP_SHARED | MAP_ANONYMOUS,
                -1,
                0
            ),
            -(errno::ENOTSUP) as i64
        );
        // The null page cannot be mapped.
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                0,
                PAGE_SIZE,
                PROT_READ,
                MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED,
                -1,
                0
            ),
            -(errno::EPERM) as i64
        );
        // The address-space limit rejects oversized requests.
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                0,
                MAX_GUEST_ADDR,
                PROT_READ,
                anonymous,
                -1,
                0
            ),
            -(errno::ENOMEM) as i64
        );
    }

    #[test]
    fn fixed_mapping_replaces_the_range() {
        let (_temp, mut kernel, mut process) = setup("mmap-fixed");
        let at = 0x1000_0000u64;
        let flags = MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED;
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                at,
                PAGE_SIZE,
                PROT_READ,
                flags,
                -1,
                0
            ),
            at as i64
        );
        assert!(process.memory.is_mapped(at));
        // A second fixed mapping over the same page succeeds by replacing it.
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                at,
                PAGE_SIZE * 2,
                PROT_READ | PROT_WRITE,
                flags,
                -1,
                0
            ),
            at as i64
        );
        // MAP_FIXED_NOREPLACE refuses an occupied range.
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                at,
                PAGE_SIZE,
                PROT_READ,
                MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE,
                -1,
                0
            ),
            -(errno::EEXIST) as i64
        );
    }

    #[test]
    fn file_backed_mapping_reads_the_file() {
        let (temp, mut kernel, mut process) = setup("mmap-file");
        std::fs::write(temp.path().join("root").join("data"), b"file contents").unwrap();
        let fd = open(&mut kernel, &mut process, "/data", O_RDONLY);

        let addr = mmap(
            &mut kernel,
            &mut process,
            0,
            PAGE_SIZE,
            PROT_READ,
            MAP_PRIVATE,
            fd,
            0,
        );
        assert!(addr > 0, "mmap failed: {addr}");
        let addr = addr as u64;
        let mut buf = [0u8; 13];
        process.memory.read(addr, &mut buf).unwrap();
        assert_eq!(&buf, b"file contents");
        // The guest cannot write through a read-only mapping.
        assert!(process.memory.write(addr, b"x").is_err());

        // A misaligned file offset is invalid.
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                0,
                PAGE_SIZE,
                PROT_READ,
                MAP_PRIVATE,
                fd,
                1
            ),
            -(errno::EINVAL) as i64
        );
        // A non-file descriptor is refused.
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                0,
                PAGE_SIZE,
                PROT_READ,
                MAP_PRIVATE,
                0,
                0
            ),
            -(errno::EBADF) as i64
        );
        // Neither MAP_SHARED nor MAP_PRIVATE is invalid.
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                0,
                PAGE_SIZE,
                PROT_READ,
                MAP_ANONYMOUS,
                -1,
                0
            ),
            -(errno::EINVAL) as i64
        );
    }

    #[test]
    fn private_writable_mapping_never_writes_the_file() {
        let (temp, mut kernel, mut process) = setup("mmap-private-write");
        let path = temp.path().join("root").join("data");
        std::fs::write(&path, b"file contents").unwrap();
        // A private writable mapping only needs read access to the file.
        let fd = open(&mut kernel, &mut process, "/data", O_RDONLY);
        let addr = mmap(
            &mut kernel,
            &mut process,
            0,
            PAGE_SIZE,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE,
            fd,
            0,
        );
        assert!(addr > 0, "mmap failed: {addr}");
        let addr = addr as u64;
        process.memory.write(addr, b"HELLO").unwrap();
        let mut buf = [0u8; 5];
        process.memory.read(addr, &mut buf).unwrap();
        assert_eq!(&buf, b"HELLO");
        // Neither msync nor unmap leaks the private change into the file.
        assert_eq!(
            msync(&mut kernel, &mut process, addr, PAGE_SIZE, MS_SYNC),
            0
        );
        assert_eq!(munmap(&mut kernel, &mut process, addr, PAGE_SIZE), 0);
        assert_eq!(std::fs::read(&path).unwrap(), b"file contents");
    }

    #[test]
    fn shared_mapping_writes_back_on_msync_and_unmap() {
        let (temp, mut kernel, mut process) = setup("mmap-shared-write");
        let path = temp.path().join("root").join("data");
        std::fs::write(&path, b"file contents").unwrap();
        let fd = open(&mut kernel, &mut process, "/data", O_RDWR);
        let addr = mmap(
            &mut kernel,
            &mut process,
            0,
            PAGE_SIZE,
            PROT_READ | PROT_WRITE,
            MAP_SHARED,
            fd,
            0,
        );
        assert!(addr > 0, "mmap failed: {addr}");
        let addr = addr as u64;
        process.memory.write(addr, b"HELLO").unwrap();
        // Dirty data is not in the file until msync.
        assert_eq!(std::fs::read(&path).unwrap(), b"file contents");
        assert_eq!(
            msync(&mut kernel, &mut process, addr, PAGE_SIZE, MS_SYNC),
            0
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"HELLOcontents");
        // MS_ASYNC and MS_INVALIDATE flush the same way.
        process.memory.write(addr, b"ASYNC").unwrap();
        assert_eq!(
            msync(&mut kernel, &mut process, addr, PAGE_SIZE, MS_ASYNC),
            0
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"ASYNCcontents");
        assert_eq!(
            msync(&mut kernel, &mut process, addr, PAGE_SIZE, MS_INVALIDATE),
            0
        );
        // A later write is flushed by munmap.
        process.memory.write(addr + 5, b"WORLD").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"ASYNCcontents");
        assert_eq!(munmap(&mut kernel, &mut process, addr, PAGE_SIZE), 0);
        assert_eq!(std::fs::read(&path).unwrap(), b"ASYNCWORLDnts");
    }

    #[test]
    fn mprotect_adds_and_removes_write_on_file_mappings() {
        let (temp, mut kernel, mut process) = setup("mmap-mprotect-file");
        let path = temp.path().join("root").join("data");
        std::fs::write(&path, b"file contents").unwrap();
        let fd = open(&mut kernel, &mut process, "/data", O_RDWR);
        let addr = mmap(
            &mut kernel,
            &mut process,
            0,
            PAGE_SIZE,
            PROT_READ,
            MAP_SHARED,
            fd,
            0,
        ) as u64;
        assert!(addr > 0, "mmap failed");
        // Read-only: the guest cannot write.
        assert!(process.memory.write(addr, b"x").is_err());
        // Adding write allows the store and keeps shared write-back.
        assert_eq!(
            mprotect(
                &mut kernel,
                &mut process,
                addr,
                PAGE_SIZE,
                PROT_READ | PROT_WRITE
            ),
            0
        );
        process.memory.write(addr, b"HELLO").unwrap();
        assert_eq!(
            msync(&mut kernel, &mut process, addr, PAGE_SIZE, MS_SYNC),
            0
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"HELLOcontents");
        // Removing write blocks stores again, but a dirty page made before
        // still flushes on unmap.
        assert_eq!(
            mprotect(&mut kernel, &mut process, addr, PAGE_SIZE, PROT_READ),
            0
        );
        assert!(process.memory.write(addr, b"x").is_err());
        assert_eq!(
            mprotect(
                &mut kernel,
                &mut process,
                addr,
                PAGE_SIZE,
                PROT_READ | PROT_WRITE
            ),
            0
        );
        process.memory.write(addr + 5, b"WORLD").unwrap();
        assert_eq!(
            mprotect(&mut kernel, &mut process, addr, PAGE_SIZE, PROT_READ),
            0
        );
        assert_eq!(munmap(&mut kernel, &mut process, addr, PAGE_SIZE), 0);
        assert_eq!(std::fs::read(&path).unwrap(), b"HELLOWORLDnts");

        // A private page stays private when write is added.
        let addr = mmap(
            &mut kernel,
            &mut process,
            0,
            PAGE_SIZE,
            PROT_READ,
            MAP_PRIVATE,
            fd,
            0,
        ) as u64;
        assert_eq!(
            mprotect(
                &mut kernel,
                &mut process,
                addr,
                PAGE_SIZE,
                PROT_READ | PROT_WRITE
            ),
            0
        );
        process.memory.write(addr, b"PRIVATE").unwrap();
        assert_eq!(munmap(&mut kernel, &mut process, addr, PAGE_SIZE), 0);
        assert_eq!(std::fs::read(&path).unwrap(), b"HELLOWORLDnts");
    }

    #[test]
    fn shared_write_needs_a_writable_descriptor() {
        let (temp, mut kernel, mut process) = setup("mmap-shared-access");
        std::fs::write(temp.path().join("root").join("data"), b"file contents").unwrap();
        let fd = open(&mut kernel, &mut process, "/data", O_RDONLY);
        // A shared writable mapping needs the file open for writing.
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                0,
                PAGE_SIZE,
                PROT_READ | PROT_WRITE,
                MAP_SHARED,
                fd,
                0
            ),
            -(errno::EACCES) as i64
        );
        // A private writable mapping does not.
        let private = mmap(
            &mut kernel,
            &mut process,
            0,
            PAGE_SIZE,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE,
            fd,
            0,
        );
        assert!(private > 0, "mmap failed: {private}");
        // Adding write to a shared mapping needs the same access.
        let shared = mmap(
            &mut kernel,
            &mut process,
            0,
            PAGE_SIZE,
            PROT_READ,
            MAP_SHARED,
            fd,
            0,
        ) as u64;
        assert!(shared > 0, "mmap failed");
        assert_eq!(
            mprotect(&mut kernel, &mut process, shared, PAGE_SIZE, PROT_WRITE),
            -(errno::EACCES) as i64
        );
        // The failed mprotect changed nothing.
        assert!(process.memory.write(shared, b"x").is_err());
    }

    #[test]
    fn only_dirty_pages_reach_the_file() {
        let (temp, mut kernel, mut process) = setup("mmap-dirty");
        let path = temp.path().join("root").join("data");
        std::fs::write(&path, vec![0xAAu8; PAGE_SIZE as usize * 2]).unwrap();
        let fd = open(&mut kernel, &mut process, "/data", O_RDWR);
        let addr = mmap(
            &mut kernel,
            &mut process,
            0,
            PAGE_SIZE * 2,
            PROT_READ | PROT_WRITE,
            MAP_SHARED,
            fd,
            0,
        ) as u64;
        assert!(addr > 0, "mmap failed");
        process.memory.write(addr, b"changed").unwrap();
        // Change the second page behind the mapping's back: it is clean in the
        // mapping, so msync must not write the stale copy over it.
        {
            use std::io::{Seek, SeekFrom, Write};
            let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            file.seek(SeekFrom::Start(PAGE_SIZE)).unwrap();
            file.write_all(&[0xBB; 16]).unwrap();
        }
        assert_eq!(
            msync(&mut kernel, &mut process, addr, PAGE_SIZE * 2, MS_SYNC),
            0
        );
        let contents = std::fs::read(&path).unwrap();
        assert_eq!(&contents[..7], b"changed");
        let second = PAGE_SIZE as usize;
        assert_eq!(&contents[second..second + 16], &[0xBB; 16]);
        assert_eq!(contents[second + 16], 0xAA);
    }

    #[test]
    fn writes_do_not_leak_between_mappings() {
        let (temp, mut kernel, mut process) = setup("mmap-isolation");
        let path = temp.path().join("root").join("data");
        std::fs::write(&path, b"original").unwrap();
        let fd = open(&mut kernel, &mut process, "/data", O_RDWR);
        let first = mmap(
            &mut kernel,
            &mut process,
            0,
            PAGE_SIZE,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE,
            fd,
            0,
        ) as u64;
        let second = mmap(
            &mut kernel,
            &mut process,
            0,
            PAGE_SIZE,
            PROT_READ,
            MAP_PRIVATE,
            fd,
            0,
        ) as u64;
        assert!(first > 0 && second > 0 && first != second);
        process.memory.write(first, b"CHANGED").unwrap();
        assert_eq!(munmap(&mut kernel, &mut process, first, PAGE_SIZE), 0);
        // The private change reached neither the file nor the other mapping.
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        let mut buf = [0u8; 8];
        process.memory.read(second, &mut buf).unwrap();
        assert_eq!(&buf, b"original");

        // A shared mapping reaches the file, so a later mapping sees it.
        let shared = mmap(
            &mut kernel,
            &mut process,
            0,
            PAGE_SIZE,
            PROT_READ | PROT_WRITE,
            MAP_SHARED,
            fd,
            0,
        ) as u64;
        process.memory.write(shared, b"SHARED").unwrap();
        assert_eq!(
            msync(&mut kernel, &mut process, shared, PAGE_SIZE, MS_SYNC),
            0
        );
        let after = mmap(
            &mut kernel,
            &mut process,
            0,
            PAGE_SIZE,
            PROT_READ,
            MAP_PRIVATE,
            fd,
            0,
        ) as u64;
        let mut buf = [0u8; 8];
        process.memory.read(after, &mut buf).unwrap();
        assert_eq!(&buf, b"SHAREDal");
    }

    #[test]
    fn mprotect_and_msync_validate_ranges() {
        let (_temp, mut kernel, mut process) = setup("mprotect");
        let addr = mmap(
            &mut kernel,
            &mut process,
            0,
            PAGE_SIZE,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
            -1,
            0,
        ) as u64;
        assert!(addr > 0);

        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                super::super::nr::MPROTECT,
                [addr, PAGE_SIZE, PROT_READ as u64, 0, 0, 0]
            ),
            0
        );
        assert!(process.memory.write(addr, b"x").is_err());
        // W+X is rejected.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                super::super::nr::MPROTECT,
                [addr, PAGE_SIZE, (PROT_WRITE | PROT_EXEC) as u64, 0, 0, 0]
            ),
            -(errno::EACCES) as i64
        );
        // Protecting an unmapped range is ENOMEM.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                super::super::nr::MPROTECT,
                [0x3000_0000, PAGE_SIZE, PROT_READ as u64, 0, 0, 0]
            ),
            -(errno::ENOMEM) as i64
        );
        // msync on a mapped range is a successful no-op for anonymous pages.
        assert_eq!(
            msync(&mut kernel, &mut process, addr, PAGE_SIZE, MS_SYNC),
            0
        );
        assert_eq!(
            msync(&mut kernel, &mut process, addr, PAGE_SIZE, MS_INVALIDATE),
            0
        );
        // Zero length only validates the address.
        assert_eq!(msync(&mut kernel, &mut process, addr, 0, MS_SYNC), 0);
        // A misaligned address is invalid.
        assert_eq!(
            msync(&mut kernel, &mut process, addr + 1, PAGE_SIZE, MS_SYNC),
            -(errno::EINVAL) as i64
        );
        // An unmapped range is ENOMEM.
        assert_eq!(
            msync(&mut kernel, &mut process, 0x3000_0000, PAGE_SIZE, MS_SYNC),
            -(errno::ENOMEM) as i64
        );
        // Undefined flag combinations are invalid.
        assert_eq!(
            msync(
                &mut kernel,
                &mut process,
                addr,
                PAGE_SIZE,
                MS_SYNC | MS_ASYNC
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            msync(&mut kernel, &mut process, addr, PAGE_SIZE, 8),
            -(errno::EINVAL) as i64
        );
    }

    #[test]
    fn mremap_resizes_relocates_and_validates() {
        let (_temp, mut kernel, mut process) = setup("mremap");
        let anon = MAP_PRIVATE | MAP_ANONYMOUS;
        let addr = mmap(
            &mut kernel,
            &mut process,
            0,
            PAGE_SIZE * 2,
            PROT_READ | PROT_WRITE,
            anon,
            -1,
            0,
        ) as u64;
        assert!(addr > 0);
        process.memory.write(addr, b"hello").unwrap();

        // Free space follows the mapping, so a plain grow stays in place.
        assert_eq!(
            mremap(&mut kernel, &mut process, addr, PAGE_SIZE * 2, PAGE_SIZE * 3, 0, 0),
            addr as i64
        );
        assert_eq!(
            process.memory.permissions(addr + PAGE_SIZE * 2),
            Some(Permissions::READ_WRITE)
        );
        let mut data = [0u8; 5];
        process.memory.read(addr, &mut data).unwrap();
        assert_eq!(&data, b"hello");
        let mut zero = [1u8; 8];
        process.memory.read(addr + PAGE_SIZE * 2, &mut zero).unwrap();
        assert_eq!(zero, [0u8; 8]);

        // A fixed mapping right after it blocks growth without moving.
        let blocker = addr + PAGE_SIZE * 3;
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                blocker,
                PAGE_SIZE,
                PROT_READ,
                anon | MAP_FIXED,
                -1,
                0,
            ) as u64,
            blocker
        );
        assert_eq!(
            mremap(&mut kernel, &mut process, addr, PAGE_SIZE * 3, PAGE_SIZE * 4, 0, 0),
            -(errno::ENOMEM) as i64
        );
        let moved = mremap(
            &mut kernel,
            &mut process,
            addr,
            PAGE_SIZE * 3,
            PAGE_SIZE * 4,
            MREMAP_MAYMOVE,
            0,
        ) as u64;
        assert!(moved > 0 && moved != addr);
        assert!(!process.memory.is_mapped(addr));
        assert!(process.memory.is_mapped(blocker));
        let mut data = [0u8; 5];
        process.memory.read(moved, &mut data).unwrap();
        assert_eq!(&data, b"hello");
        assert_eq!(
            process.memory.permissions(moved + PAGE_SIZE * 3),
            Some(Permissions::READ_WRITE)
        );

        // Shrinking drops the tail in place.
        assert_eq!(
            mremap(&mut kernel, &mut process, moved, PAGE_SIZE * 4, PAGE_SIZE, 0, 0),
            moved as i64
        );
        assert!(process.memory.is_mapped(moved));
        assert!(!process.memory.is_mapped(moved + PAGE_SIZE));

        assert_eq!(
            mremap(&mut kernel, &mut process, moved + 1, PAGE_SIZE, PAGE_SIZE, 0, 0),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            mremap(&mut kernel, &mut process, moved, 0, PAGE_SIZE, 0, 0),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            mremap(&mut kernel, &mut process, moved, PAGE_SIZE, 0, 0, 0),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            mremap(&mut kernel, &mut process, moved, PAGE_SIZE, PAGE_SIZE, 8, 0),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            mremap(
                &mut kernel,
                &mut process,
                moved,
                PAGE_SIZE,
                PAGE_SIZE,
                MREMAP_DONTUNMAP,
                0
            ),
            -(errno::ENOTSUP) as i64
        );
        assert_eq!(
            mremap(
                &mut kernel,
                &mut process,
                moved,
                PAGE_SIZE,
                PAGE_SIZE,
                MREMAP_DONTUNMAP | MREMAP_FIXED,
                0x3000_0000
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            mremap(
                &mut kernel,
                &mut process,
                moved,
                PAGE_SIZE,
                PAGE_SIZE,
                MREMAP_FIXED,
                0x3000_0000
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            mremap(
                &mut kernel,
                &mut process,
                moved,
                PAGE_SIZE,
                PAGE_SIZE,
                MREMAP_FIXED | MREMAP_MAYMOVE,
                0x3000_0001
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            mremap(
                &mut kernel,
                &mut process,
                moved,
                PAGE_SIZE,
                PAGE_SIZE,
                MREMAP_FIXED | MREMAP_MAYMOVE,
                0
            ),
            -(errno::EPERM) as i64
        );
        assert_eq!(
            mremap(
                &mut kernel,
                &mut process,
                moved,
                PAGE_SIZE,
                PAGE_SIZE,
                MREMAP_FIXED | MREMAP_MAYMOVE,
                MAX_GUEST_ADDR
            ),
            -(errno::ENOMEM) as i64
        );
        assert_eq!(
            mremap(
                &mut kernel,
                &mut process,
                moved,
                PAGE_SIZE,
                PAGE_SIZE,
                MREMAP_FIXED | MREMAP_MAYMOVE,
                moved
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            mremap(&mut kernel, &mut process, 0x3000_0000, PAGE_SIZE, PAGE_SIZE, 0, 0),
            -(errno::EFAULT) as i64
        );
        assert_eq!(
            mremap(&mut kernel, &mut process, MAX_GUEST_ADDR, PAGE_SIZE, PAGE_SIZE, 0, 0),
            -(errno::EFAULT) as i64
        );

        // MREMAP_FIXED moves to the target and replaces what was there.
        let target = 0x3000_0000u64;
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                target,
                PAGE_SIZE * 2,
                PROT_READ | PROT_WRITE,
                anon | MAP_FIXED,
                -1,
                0,
            ) as u64,
            target
        );
        assert_eq!(
            mremap(
                &mut kernel,
                &mut process,
                moved,
                PAGE_SIZE,
                PAGE_SIZE * 2,
                MREMAP_FIXED | MREMAP_MAYMOVE,
                target
            ),
            target as i64
        );
        assert!(!process.memory.is_mapped(moved));
        let mut data = [0u8; 5];
        process.memory.read(target, &mut data).unwrap();
        assert_eq!(&data, b"hello");
        assert_eq!(
            process.memory.permissions(target + PAGE_SIZE),
            Some(Permissions::READ_WRITE)
        );
    }

    #[test]
    fn noreverse_mappings_reserve_sparse_address_space() {
        let (_temp, mut kernel, mut process) = setup("mmap-noreverse");
        let before = process.memory.mapped_pages();
        let flags = MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE;
        let huge = (MAX_MAPPED_PAGES as u64 + 1) * PAGE_SIZE;
        let mapping = mmap(
            &mut kernel,
            &mut process,
            0,
            huge,
            PROT_READ | PROT_WRITE,
            flags,
            -1,
            0,
        );
        assert!(mapping > 0);
        let addr = mapping as u64;
        assert_eq!(process.memory.mapped_pages(), before);
        assert!(process.memory.is_mapped(addr));
        assert!(process.memory.is_mapped(addr + huge - PAGE_SIZE));
        assert_eq!(
            process.memory.permissions(addr),
            Some(Permissions::READ_WRITE)
        );
        let mut buf = [0xFFu8; 8];
        process.memory.read(addr, &mut buf).unwrap();
        assert_eq!(buf, [0u8; 8]);

        // Touching one page materializes only that page.
        let tail = addr + huge - PAGE_SIZE;
        process.memory.write(tail, b"tail").unwrap();
        assert_eq!(process.memory.mapped_pages(), before + 1);
        let mut got = [0u8; 4];
        process.memory.read(tail, &mut got).unwrap();
        assert_eq!(&got, b"tail");

        // Nix's allocator reserves gigabyte PROT_NONE holes, then commits
        // subranges with mprotect.
        let gigabyte = mmap(
            &mut kernel,
            &mut process,
            0,
            0x4000_0000,
            PROT_NONE,
            flags,
            -1,
            0,
        );
        assert!(gigabyte > 0);
        let gigabyte = gigabyte as u64;
        assert_eq!(process.memory.mapped_pages(), before + 1);
        assert!(matches!(
            process.memory.read(gigabyte, &mut buf[..4]),
            Err(MemoryError::PermissionDenied { .. })
        ));
        assert_eq!(
            mprotect(
                &mut kernel,
                &mut process,
                gigabyte,
                PAGE_SIZE * 2,
                PROT_READ | PROT_WRITE
            ),
            0
        );
        assert_eq!(process.memory.mapped_pages(), before + 1);
        process.memory.write(gigabyte + PAGE_SIZE, b"ok").unwrap();
        assert_eq!(process.memory.mapped_pages(), before + 2);
        assert_eq!(
            munmap(&mut kernel, &mut process, gigabyte, 0x4000_0000),
            0
        );
        assert!(!process.memory.is_mapped(gigabyte));
        assert_eq!(process.memory.mapped_pages(), before + 1);
        assert_eq!(munmap(&mut kernel, &mut process, addr, huge), 0);
        assert_eq!(process.memory.mapped_pages(), before);
        assert!(!process.memory.is_mapped(addr));
    }

    #[test]
    fn madvise_dontneed_discards_and_hints_are_noops() {
        let (_temp, mut kernel, mut process) = setup("madvise");
        let addr = mmap(
            &mut kernel,
            &mut process,
            0,
            PAGE_SIZE,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
            -1,
            0,
        ) as u64;
        process.memory.write(addr, b"data").unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                super::super::nr::MADVISE,
                [addr, PAGE_SIZE, MADV_DONTNEED as u64, 0, 0, 0]
            ),
            0
        );
        let mut buf = [1u8; 4];
        process.memory.read(addr, &mut buf).unwrap();
        assert_eq!(buf, [0; 4]);
        // Permissions survive DONTNEED.
        process.memory.write(addr, b"x").unwrap();

        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                super::super::nr::MADVISE,
                [addr, PAGE_SIZE, MADV_WILLNEED as u64, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                super::super::nr::MADVISE,
                [addr, PAGE_SIZE, 99, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        // Zero length is invalid.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                super::super::nr::MADVISE,
                [addr, 0, MADV_NORMAL as u64, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
    }
}
