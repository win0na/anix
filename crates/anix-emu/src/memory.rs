//! Guest address spaces.
//!
//! A guest address space is a page-granular map of regions. Each mapped page
//! carries its own permissions, so map, unmap and protect operate on whole
//! pages. Every access is validated against [`MAX_GUEST_ADDR`] and the mapped
//! pages before any byte is read or written. Each guest process owns its own
//! [`AddressSpace`], so two processes never share memory unless a future guest
//! `clone` explicitly asks for it.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::sync::Arc;

/// Guest page size in bytes.
pub const PAGE_SIZE: u64 = 4096;
/// log2 of [`PAGE_SIZE`].
pub const PAGE_SHIFT: u32 = 12;
/// Highest guest address the runtime accepts (48-bit user space).
pub const MAX_GUEST_ADDR: u64 = 1 << 48;
/// Most guest pages one address space may map at once.
///
/// Pages are eagerly backed by host heap allocations, so this is an
/// intentional per-process host memory safety cap: 32768 pages is 128 MiB.
/// `mmap`, `mremap`, the loader and heap growth all go through
/// [`AddressSpace::map`], which enforces it. Requests past the cap fail with
/// `ENOMEM`, including `MAP_NORESERVE` requests: the runtime does not lazily
/// reserve address space, so it cannot accept a mapping it cannot back.
pub const MAX_MAPPED_PAGES: usize = 1 << 15;
/// First address automatic `mmap` placement considers.
pub const MMAP_BASE: u64 = 0x2000_0000;

/// Access rights of a mapped guest page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Permissions {
    /// The page can be read.
    pub read: bool,
    /// The page can be written.
    pub write: bool,
    /// The page can be executed.
    pub execute: bool,
}

impl Permissions {
    /// No access.
    pub const NONE: Self = Self {
        read: false,
        write: false,
        execute: false,
    };
    /// Execute only.
    pub const EXECUTE: Self = Self {
        read: false,
        write: false,
        execute: true,
    };
    /// Read only.
    pub const READ: Self = Self {
        read: true,
        write: false,
        execute: false,
    };
    /// Write only.
    pub const WRITE: Self = Self {
        read: false,
        write: true,
        execute: false,
    };
    /// Read and write.
    pub const READ_WRITE: Self = Self {
        read: true,
        write: true,
        execute: false,
    };
    /// Read and execute.
    pub const READ_EXECUTE: Self = Self {
        read: true,
        write: false,
        execute: true,
    };
    /// Read, write and execute.
    pub const READ_WRITE_EXECUTE: Self = Self {
        read: true,
        write: true,
        execute: true,
    };

    /// Returns true when every right in `required` is granted.
    pub const fn contains(self, required: Self) -> bool {
        (self.read || !required.read)
            && (self.write || !required.write)
            && (self.execute || !required.execute)
    }

    /// The union of two permission sets.
    pub const fn union(self, other: Self) -> Self {
        Self {
            read: self.read || other.read,
            write: self.write || other.write,
            execute: self.execute || other.execute,
        }
    }
}

/// A failed guest memory operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemoryError {
    /// The range lies outside the guest address limit.
    OutOfRange {
        /// First address of the range.
        addr: u64,
        /// Length of the range in bytes.
        len: u64,
    },
    /// A page in the range is not mapped.
    Unmapped {
        /// Address of the first unmapped page.
        addr: u64,
    },
    /// A page in the range lacks a required permission.
    PermissionDenied {
        /// Address of the first page that denied access.
        addr: u64,
        /// Rights the access needed.
        required: Permissions,
        /// Rights the page actually has.
        actual: Permissions,
    },
    /// A page in the range is already mapped.
    AlreadyMapped {
        /// Address of the conflicting page.
        addr: u64,
    },
    /// The range is empty or its length overflows.
    InvalidRange {
        /// First address of the range.
        addr: u64,
        /// Length of the range in bytes.
        len: u64,
    },
    /// The address is not page aligned.
    Misaligned {
        /// The offending address.
        addr: u64,
    },
    /// The address space already maps its page limit.
    AddressSpaceFull {
        /// Maximum number of mapped pages ([`MAX_MAPPED_PAGES`]).
        limit: usize,
    },
    /// A file-backed page could not be read or written.
    BackingFailed {
        /// Address of the page.
        addr: u64,
    },
    /// The backing file is not open for writing.
    BackingNotWritable {
        /// Address of the page.
        addr: u64,
    },
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutOfRange { addr, len } => {
                write!(f, "guest range {addr:#x}+{len:#x} is out of range")
            }
            Self::Unmapped { addr } => write!(f, "guest page at {addr:#x} is not mapped"),
            Self::PermissionDenied {
                addr,
                required,
                actual,
            } => write!(
                f,
                "guest page at {addr:#x} has {actual:?} permissions, access needs {required:?}"
            ),
            Self::AlreadyMapped { addr } => {
                write!(f, "guest page at {addr:#x} is already mapped")
            }
            Self::InvalidRange { addr, len } => {
                write!(f, "guest range {addr:#x}+{len:#x} is invalid")
            }
            Self::Misaligned { addr } => {
                write!(f, "guest address {addr:#x} is not page aligned")
            }
            Self::AddressSpaceFull { limit } => {
                write!(f, "guest address space page limit reached ({limit} pages)")
            }
            Self::BackingFailed { addr } => {
                write!(f, "file backing of the page at {addr:#x} failed")
            }
            Self::BackingNotWritable { addr } => {
                write!(f, "file backing of the page at {addr:#x} is not writable")
            }
        }
    }
}

impl std::error::Error for MemoryError {}

/// A file that backs mapped guest pages.
///
/// One backing is shared by every page mapped from the same open file, so a
/// mapping keeps the file alive after the guest closes its descriptor. The
/// runtime copies file contents into guest pages eagerly: there is no shared
/// page cache, and a `MAP_SHARED` mapping writes changed pages back through
/// this trait instead.
pub trait FileBacking: fmt::Debug {
    /// Reads at `offset` into `buf`, returning the byte count (0 at EOF).
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize>;
    /// Writes `data` at `offset`, returning the byte count.
    fn write_at(&self, offset: u64, data: &[u8]) -> io::Result<usize>;
    /// Current length of the backing file in bytes.
    fn file_len(&self) -> io::Result<u64>;
    /// Whether writes may reach the backing file.
    ///
    /// A shared writable mapping is refused when this is false. Backings that
    /// are always writable keep the default.
    fn writable(&self) -> bool {
        true
    }
}

/// File backing of one mapped page.
#[derive(Clone)]
struct FilePage {
    /// The backing file, shared with every page mapped from it.
    file: Arc<dyn FileBacking>,
    /// File offset of the first byte of this page.
    offset: u64,
    /// `MAP_SHARED`: dirty bytes belong in the file.
    shared: bool,
    /// The page changed since it was mapped or last written back.
    dirty: bool,
}

#[derive(Clone)]
struct Page {
    data: Box<[u8; PAGE_SIZE as usize]>,
    perms: Permissions,
    /// File backing, when the page came from a file mapping.
    backing: Option<FilePage>,
}

impl Page {
    fn new(perms: Permissions) -> Self {
        Self {
            data: Box::new([0u8; PAGE_SIZE as usize]),
            perms,
            backing: None,
        }
    }

    /// Marks a shared file page dirty after it was written.
    fn mark_dirty(&mut self) {
        if let Some(backing) = &mut self.backing {
            if backing.shared {
                backing.dirty = true;
            }
        }
    }

    /// Writes a dirty shared page back to its file.
    ///
    /// Only bytes inside the file's current length are written, like kernel
    /// page writeback: bytes past EOF never extend the file. `addr` is only
    /// used to report failures.
    fn write_back(&mut self, addr: u64) -> Result<(), MemoryError> {
        let Some(backing) = &self.backing else {
            return Ok(());
        };
        if !backing.shared || !backing.dirty {
            return Ok(());
        }
        let file = Arc::clone(&backing.file);
        let offset = backing.offset;
        let size = file
            .file_len()
            .map_err(|_| MemoryError::BackingFailed { addr })?;
        let end = offset.saturating_add(PAGE_SIZE).min(size);
        let mut position = offset;
        while position < end {
            let index = (position - offset) as usize;
            let want = (end - position) as usize;
            match file.write_at(position, &self.data[index..index + want]) {
                Ok(0) => return Err(MemoryError::BackingFailed { addr }),
                Ok(count) => position += count as u64,
                Err(_) => return Err(MemoryError::BackingFailed { addr }),
            }
        }
        if let Some(backing) = &mut self.backing {
            backing.dirty = false;
        }
        Ok(())
    }

    /// Reloads a file page from its file, dropping its in-memory changes.
    fn reload(&mut self, addr: u64) -> Result<(), MemoryError> {
        let Some(backing) = &self.backing else {
            return Ok(());
        };
        let file = Arc::clone(&backing.file);
        let offset = backing.offset;
        let size = file
            .file_len()
            .map_err(|_| MemoryError::BackingFailed { addr })?;
        self.data.fill(0);
        let end = offset.saturating_add(PAGE_SIZE).min(size);
        let mut position = offset;
        while position < end {
            let index = (position - offset) as usize;
            let want = (end - position) as usize;
            match file.read_at(position, &mut self.data[index..index + want]) {
                Ok(0) => break,
                Ok(count) => position += count as u64,
                Err(_) => return Err(MemoryError::BackingFailed { addr }),
            }
        }
        if let Some(backing) = &mut self.backing {
            backing.dirty = false;
        }
        Ok(())
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        // Process exit and AddressSpace::clear drop mappings without an
        // explicit unmap; flush shared pages there too. There is no caller to
        // report a failure to.
        let _ = self.write_back(0);
    }
}

/// Unpopulated pages of a sparse `MAP_NORESERVE` anonymous mapping.
///
/// Reservations carry permissions and zero contents but no host page until a
/// guest write touches them. This mirrors overcommitted Linux mappings and
/// keeps gigabyte-scale address reservations cheap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Reservation {
    /// Exclusive end address in pages.
    end: u64,
    perms: Permissions,
}

/// A page-granular guest address space.
#[derive(Default)]
pub struct AddressSpace {
    pages: BTreeMap<u64, Page>,
    reservations: BTreeMap<u64, Reservation>,
}

impl Clone for AddressSpace {
    /// Deep-copies every mapped page, for `fork`-style process creation.
    ///
    /// Anonymous and private pages get independent copies. File-backed pages
    /// keep a reference to the same backing file, with their current contents
    /// and dirty state copied into the new page.
    fn clone(&self) -> Self {
        Self {
            pages: self.pages.clone(),
            reservations: self.reservations.clone(),
        }
    }
}

impl AddressSpace {
    /// Creates an empty address space.
    pub fn new() -> Self {
        Self::default()
    }

    fn reservation_at(&self, page: u64) -> Option<(u64, Reservation)> {
        let (&start, reservation) = self.reservations.range(..=page).next_back()?;
        (page < reservation.end).then_some((start, *reservation))
    }

    fn reservation_conflict(&self, first: u64, end: u64) -> Option<(u64, u64)> {
        if let Some((_, reservation)) = self.reservations.range(..first).next_back() {
            if reservation.end > first {
                return Some((first, reservation.end));
            }
        }
        self.reservations
            .range(first..end)
            .next()
            .map(|(&start, reservation)| (start, reservation.end))
    }

    fn page_conflict(&self, first: u64, end: u64) -> Option<u64> {
        self.pages.range(first..end).next().map(|(&page, _)| page)
    }

    fn first_conflict(&self, first: u64, end: u64) -> Option<u64> {
        let page = self.page_conflict(first, end);
        let reserved = self
            .reservation_conflict(first, end)
            .map(|(start, _)| start);
        match (page, reserved) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    fn insert_reservation(&mut self, start: u64, end: u64, perms: Permissions) {
        let mut first = start;
        let mut last = end;
        if let Some((&previous, reservation)) = self.reservations.range(..start).next_back() {
            if reservation.end == start && reservation.perms == perms {
                self.reservations.remove(&previous);
                first = previous;
            }
        }
        if let Some((&next, reservation)) = self.reservations.range(end..).next() {
            if next == end && reservation.perms == perms {
                last = reservation.end;
                self.reservations.remove(&next);
            }
        }
        self.reservations.insert(
            first,
            Reservation {
                end: last,
                perms,
            },
        );
    }

    fn remove_reservations(&mut self, first: u64, end: u64) {
        let keys: Vec<u64> = self
            .reservations
            .range(..end)
            .filter(|(_, reservation)| reservation.end > first)
            .map(|(&start, _)| start)
            .collect();
        for start in keys {
            let reservation = self
                .reservations
                .remove(&start)
                .expect("collected reservation exists");
            if start < first {
                self.insert_reservation(start, first, reservation.perms);
            }
            if reservation.end > end {
                self.insert_reservation(end, reservation.end, reservation.perms);
            }
        }
    }

    fn protect_reservations(&mut self, first: u64, end: u64, perms: Permissions) {
        let keys: Vec<u64> = self
            .reservations
            .range(..end)
            .filter(|(_, reservation)| reservation.end > first)
            .map(|(&start, _)| start)
            .collect();
        for start in keys {
            let reservation = self
                .reservations
                .remove(&start)
                .expect("collected reservation exists");
            let overlap_start = start.max(first);
            let overlap_end = reservation.end.min(end);
            if start < first {
                self.insert_reservation(start, first, reservation.perms);
            }
            self.insert_reservation(overlap_start, overlap_end, perms);
            if reservation.end > end {
                self.insert_reservation(end, reservation.end, reservation.perms);
            }
        }
    }

    /// Reserves anonymous pages without backing them yet.
    ///
    /// Used for `MAP_NORESERVE` mappings: the range behaves like a mapped
    /// zero-filled region for permission checks and reads, while writes
    /// materialize only the touched pages. Reservations are not charged
    /// against [`MAX_MAPPED_PAGES`] until their pages are touched.
    pub fn reserve(
        &mut self,
        addr: u64,
        len: u64,
        perms: Permissions,
    ) -> Result<(), MemoryError> {
        let (first, last) = checked_page_range(addr, len)?;
        let end = last
            .checked_add(PAGE_SIZE)
            .ok_or(MemoryError::OutOfRange { addr, len })?;
        if let Some(conflict) = self.first_conflict(first, end) {
            return Err(MemoryError::AlreadyMapped { addr: conflict });
        }
        self.insert_reservation(first, end, perms);
        Ok(())
    }

    /// Maps `len` bytes starting at `addr` with `perms`.
    ///
    /// `addr` must be page aligned and no page in the range may be mapped.
    /// The map fails with [`MemoryError::AddressSpaceFull`] when it would
    /// exceed [`MAX_MAPPED_PAGES`], before any page is allocated.
    pub fn map(&mut self, addr: u64, len: u64, perms: Permissions) -> Result<(), MemoryError> {
        let (first, last) = checked_page_range(addr, len)?;
        let count = ((last - first) / PAGE_SIZE + 1) as usize;
        if self.pages.len().saturating_add(count) > MAX_MAPPED_PAGES {
            return Err(MemoryError::AddressSpaceFull {
                limit: MAX_MAPPED_PAGES,
            });
        }
        let end = last
            .checked_add(PAGE_SIZE)
            .ok_or(MemoryError::OutOfRange { addr, len })?;
        if let Some(conflict) = self.first_conflict(first, end) {
            return Err(MemoryError::AlreadyMapped { addr: conflict });
        }
        for page in pages(first, last) {
            self.pages.insert(page, Page::new(perms));
        }
        Ok(())
    }

    /// Maps `data` at `addr` with `perms` and copies it in.
    pub fn map_data(
        &mut self,
        addr: u64,
        data: &[u8],
        perms: Permissions,
    ) -> Result<(), MemoryError> {
        if data.is_empty() {
            return Ok(());
        }
        self.map(addr, data.len() as u64, perms)?;
        self.write(addr, data)
    }

    /// Maps `len` bytes backed by `file`, starting at file offset `offset`.
    ///
    /// With `shared` set this is `MAP_SHARED`: dirty pages are written back to
    /// the file by [`AddressSpace::msync`] and unmap. Without it this is
    /// `MAP_PRIVATE`: the file is only read and changes stay in memory. File
    /// contents are copied in eagerly, so a mapping does not observe later
    /// writes to the file and separate mappings of one file do not share
    /// pages. `addr` must be page aligned and no page in the range may be
    /// mapped.
    pub fn map_file(
        &mut self,
        addr: u64,
        len: u64,
        perms: Permissions,
        file: Arc<dyn FileBacking>,
        offset: u64,
        shared: bool,
    ) -> Result<(), MemoryError> {
        let (first, last) = checked_page_range(addr, len)?;
        let count = ((last - first) / PAGE_SIZE + 1) as usize;
        if self.pages.len().saturating_add(count) > MAX_MAPPED_PAGES {
            return Err(MemoryError::AddressSpaceFull {
                limit: MAX_MAPPED_PAGES,
            });
        }
        let end = last
            .checked_add(PAGE_SIZE)
            .ok_or(MemoryError::OutOfRange { addr, len })?;
        if let Some(conflict) = self.first_conflict(first, end) {
            return Err(MemoryError::AlreadyMapped { addr: conflict });
        }
        if shared && perms.write && !file.writable() {
            return Err(MemoryError::BackingNotWritable { addr: first });
        }
        let mut built = Vec::with_capacity(count);
        for page in pages(first, last) {
            let page_offset = offset
                .checked_add(page - first)
                .ok_or(MemoryError::InvalidRange { addr: offset, len })?;
            let mut entry = Page::new(perms);
            entry.backing = Some(FilePage {
                file: Arc::clone(&file),
                offset: page_offset,
                shared,
                dirty: false,
            });
            entry.reload(page)?;
            built.push((page, entry));
        }
        for (page, entry) in built {
            self.pages.insert(page, entry);
        }
        Ok(())
    }

    /// Writes dirty shared file pages in the range back to their files.
    ///
    /// Every page in the range must be mapped. Anonymous pages, private pages
    /// and clean pages are left alone. Every page is attempted and the first
    /// failure is returned.
    pub fn msync(&mut self, addr: u64, len: u64) -> Result<(), MemoryError> {
        let (first, last) = checked_page_range(addr, len)?;
        for page in pages(first, last) {
            if !self.pages.contains_key(&page) {
                return Err(MemoryError::Unmapped { addr: page });
            }
        }
        let mut failure = None;
        for page in pages(first, last) {
            if let Some(entry) = self.pages.get_mut(&page) {
                if let Err(err) = entry.write_back(page) {
                    failure.get_or_insert(err);
                }
            }
        }
        match failure {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Unmaps `len` bytes starting at `addr`. Every page must be mapped.
    pub fn unmap(&mut self, addr: u64, len: u64) -> Result<(), MemoryError> {
        let (first, last) = checked_page_range(addr, len)?;
        for page in pages(first, last) {
            if !self.pages.contains_key(&page) {
                return Err(MemoryError::Unmapped { addr: page });
            }
        }
        self.unmap_loose(addr, len)
    }

    /// Changes the permissions of `len` bytes starting at `addr`.
    ///
    /// File backing is unchanged: a private page stays private and a shared
    /// page stays shared. Adding write permission to a shared page needs its
    /// file open for writing. A failed call changes no page.
    pub fn protect(&mut self, addr: u64, len: u64, perms: Permissions) -> Result<(), MemoryError> {
        let (first, last) = checked_page_range(addr, len)?;
        let end = last + PAGE_SIZE;
        let mut cursor = first;
        while cursor < end {
            if let Some(entry) = self.pages.get(&cursor) {
                if perms.write {
                    if let Some(backing) = &entry.backing {
                        if backing.shared && !backing.file.writable() {
                            return Err(MemoryError::BackingNotWritable { addr: cursor });
                        }
                    }
                }
                cursor += PAGE_SIZE;
            } else if let Some((_, reservation)) = self.reservation_at(cursor) {
                cursor = reservation.end;
            } else {
                return Err(MemoryError::Unmapped { addr: cursor });
            }
        }
        for (_, entry) in self.pages.range_mut(first..end) {
            entry.perms = perms;
        }
        self.protect_reservations(first, end, perms);
        Ok(())
    }

    /// Unmaps `len` bytes starting at `addr`, ignoring already-unmapped pages.
    ///
    /// This matches `munmap`: unlike [`AddressSpace::unmap`], holes in the
    /// range are not an error. Dirty shared file pages are written back before
    /// they are dropped; the first write-back failure is returned after the
    /// whole range is unmapped. The work is proportional to the number of
    /// mapped pages, not to the length.
    pub fn unmap_loose(&mut self, addr: u64, len: u64) -> Result<(), MemoryError> {
        let (first, last) = checked_page_range(addr, len)?;
        let targets: Vec<u64> = self
            .pages
            .range(first..=last)
            .map(|(&page, _)| page)
            .collect();
        let mut failure = None;
        for page in targets {
            if let Some(entry) = self.pages.get_mut(&page) {
                if let Err(err) = entry.write_back(page) {
                    failure.get_or_insert(err);
                }
            }
            self.pages.remove(&page);
        }
        self.remove_reservations(first, last + PAGE_SIZE);
        match failure {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// Resizes or moves a mapped range, matching `mremap` semantics.
    ///
    /// Every page of the old range must be mapped. A shrink unmaps the tail.
    /// A grow extends in place when the following address space is free;
    /// otherwise, with `may_move`, the existing pages move to `new_addr` when
    /// given or to an address chosen by [`AddressSpace::find_free_range`].
    /// Moving preserves page contents, permissions, file backing and dirty
    /// state; new pages are anonymous and inherit the last page's permissions.
    /// A fixed target replaces any existing pages there, like `MAP_FIXED`.
    pub fn remap(
        &mut self,
        old_addr: u64,
        old_len: u64,
        new_len: u64,
        new_addr: Option<u64>,
        may_move: bool,
    ) -> Result<u64, MemoryError> {
        let (first, last) = checked_page_range(old_addr, old_len)?;
        if new_len == 0 {
            return Err(MemoryError::InvalidRange {
                addr: old_addr,
                len: new_len,
            });
        }
        let new_bytes = new_len
            .checked_add(PAGE_SIZE - 1)
            .map(|value| value & !(PAGE_SIZE - 1))
            .ok_or(MemoryError::InvalidRange {
                addr: old_addr,
                len: new_len,
            })?;
        if new_bytes == 0 || new_bytes > MAX_GUEST_ADDR {
            return Err(MemoryError::OutOfRange {
                addr: old_addr,
                len: new_len,
            });
        }
        let old_bytes = (last - first) + PAGE_SIZE;
        let old_count = (old_bytes / PAGE_SIZE) as usize;
        let new_count = (new_bytes / PAGE_SIZE) as usize;
        for page in pages(first, last) {
            if !self.pages.contains_key(&page) {
                return Err(MemoryError::Unmapped { addr: page });
            }
        }
        let extension_perms = self
            .pages
            .get(&last)
            .map(|page| page.perms)
            .unwrap_or(Permissions::NONE);
        let old_end = old_addr + old_bytes;

        let Some(target) = new_addr else {
            if new_count <= old_count {
                if new_count < old_count {
                    self.unmap_loose(old_addr + new_bytes, old_bytes - new_bytes)?;
                }
                return Ok(old_addr);
            }
            let new_end = old_addr.checked_add(new_bytes).ok_or(MemoryError::OutOfRange {
                addr: old_addr,
                len: new_len,
            })?;
            if new_end > MAX_GUEST_ADDR {
                return Err(MemoryError::OutOfRange {
                    addr: old_addr,
                    len: new_len,
                });
            }
            let extra = new_count - old_count;
            let conflict = self.first_conflict(old_end, new_end);
            if conflict.is_none() {
                if self.pages.len().saturating_add(extra) > MAX_MAPPED_PAGES {
                    return Err(MemoryError::AddressSpaceFull {
                        limit: MAX_MAPPED_PAGES,
                    });
                }
                self.map(old_end, new_bytes - old_bytes, extension_perms)?;
                return Ok(old_addr);
            }
            if !may_move {
                return Err(MemoryError::AlreadyMapped {
                    addr: conflict.unwrap_or(old_end),
                });
            }
            if self.pages.len().saturating_add(extra) > MAX_MAPPED_PAGES {
                return Err(MemoryError::AddressSpaceFull {
                    limit: MAX_MAPPED_PAGES,
                });
            }
            let destination = self.find_free_range(0, new_bytes)?;
            let mut moved = Vec::with_capacity(old_count);
            for page in pages(first, last) {
                moved.push(
                    self.pages
                        .remove(&page)
                        .ok_or(MemoryError::Unmapped { addr: page })?,
                );
            }
            for (index, entry) in moved.into_iter().enumerate() {
                self.pages
                    .insert(destination + index as u64 * PAGE_SIZE, entry);
            }
            for index in old_count..new_count {
                self.pages.insert(
                    destination + index as u64 * PAGE_SIZE,
                    Page::new(extension_perms),
                );
            }
            return Ok(destination);
        };

        if !may_move {
            return Err(MemoryError::InvalidRange {
                addr: target,
                len: new_bytes,
            });
        }
        if target % PAGE_SIZE != 0 {
            return Err(MemoryError::Misaligned { addr: target });
        }
        if target < PAGE_SIZE {
            return Err(MemoryError::OutOfRange {
                addr: target,
                len: new_bytes,
            });
        }
        let (_, target_last) = checked_page_range(target, new_bytes)?;
        let target_end = target_last + PAGE_SIZE;
        if target < old_end && old_addr < target_end {
            return Err(MemoryError::InvalidRange {
                addr: target,
                len: new_bytes,
            });
        }
        let target_mapped = self.pages.range(target..target_end).count();
        let remaining_pages = self
            .pages
            .len()
            .saturating_sub(old_count)
            .saturating_sub(target_mapped);
        if remaining_pages.saturating_add(new_count) > MAX_MAPPED_PAGES {
            return Err(MemoryError::AddressSpaceFull {
                limit: MAX_MAPPED_PAGES,
            });
        }
        if self.first_conflict(target, target_end).is_some() {
            self.unmap_loose(target, new_bytes)?;
        }
        if new_count < old_count {
            self.unmap_loose(old_addr + new_bytes, old_bytes - new_bytes)?;
        }
        let moved_count = old_count.min(new_count);
        let mut moved = Vec::with_capacity(moved_count);
        if moved_count > 0 {
            let last_moved = old_addr + (moved_count as u64 - 1) * PAGE_SIZE;
            for page in pages(old_addr, last_moved) {
                moved.push(
                    self.pages
                        .remove(&page)
                        .ok_or(MemoryError::Unmapped { addr: page })?,
                );
            }
        }
        for (index, entry) in moved.into_iter().enumerate() {
            self.pages
                .insert(target + index as u64 * PAGE_SIZE, entry);
        }
        for index in moved_count..new_count {
            self.pages.insert(
                target + index as u64 * PAGE_SIZE,
                Page::new(extension_perms),
            );
        }
        Ok(target)
    }

    /// Drops mapped pages in the range without changing their permissions.
    ///
    /// This backs `madvise(MADV_DONTNEED)`: an anonymous page is zeroed, and a
    /// file-backed page reloads from its file. Shared pages are written back
    /// first so unflushed changes are not lost. Every page in the range must
    /// be mapped.
    pub fn discard(&mut self, addr: u64, len: u64) -> Result<(), MemoryError> {
        let (first, last) = checked_page_range(addr, len)?;
        let end = last + PAGE_SIZE;
        let mut cursor = first;
        while cursor < end {
            if self.pages.contains_key(&cursor) {
                cursor += PAGE_SIZE;
            } else if let Some((_, reservation)) = self.reservation_at(cursor) {
                cursor = reservation.end;
            } else {
                return Err(MemoryError::Unmapped { addr: cursor });
            }
        }
        for (page, entry) in self.pages.range_mut(first..end) {
            if entry.backing.is_some() {
                entry.write_back(*page)?;
                entry.reload(*page)?;
            } else {
                entry.data.fill(0);
            }
        }
        Ok(())
    }

    /// Finds `len` bytes of unused address space at or after `hint`.
    ///
    /// The scan skips mapped pages one page at a time, so it costs at most one
    /// step per mapped page, and honors [`MAX_GUEST_ADDR`]. The returned
    /// address is page aligned; mapping it is still the caller's job.
    pub fn find_free_range(&self, hint: u64, len: u64) -> Result<u64, MemoryError> {
        if len == 0 {
            return Err(MemoryError::InvalidRange { addr: hint, len });
        }
        let aligned = hint.max(MMAP_BASE);
        let mut candidate = aligned
            .checked_add(PAGE_SIZE - 1)
            .map(|value| value & !(PAGE_SIZE - 1))
            .unwrap_or(aligned);
        loop {
            let end = candidate
                .checked_add(len)
                .ok_or(MemoryError::OutOfRange { addr: hint, len })?;
            if end > MAX_GUEST_ADDR {
                return Err(MemoryError::OutOfRange { addr: hint, len });
            }
            let page_conflict = self
                .pages
                .range(candidate..end)
                .next()
                .map(|(&page, _)| page + PAGE_SIZE);
            let reservation_conflict = self
                .reservation_conflict(candidate, end)
                .map(|(_, reservation_end)| reservation_end);
            match (page_conflict, reservation_conflict) {
                (Some(page), Some(reserved)) => candidate = page.min(reserved),
                (Some(page), None) => candidate = page,
                (None, Some(reserved)) => candidate = reserved,
                (None, None) => return Ok(candidate),
            }
        }
    }

    /// Validates that `len` bytes at `addr` are mapped with `required` rights.
    ///
    /// A zero-length access only validates the address limit.
    pub fn check_access(
        &self,
        addr: u64,
        len: u64,
        required: Permissions,
    ) -> Result<(), MemoryError> {
        if len == 0 {
            if addr > MAX_GUEST_ADDR {
                return Err(MemoryError::OutOfRange { addr, len });
            }
            return Ok(());
        }
        let end = addr
            .checked_add(len)
            .ok_or(MemoryError::OutOfRange { addr, len })?;
        if end > MAX_GUEST_ADDR {
            return Err(MemoryError::OutOfRange { addr, len });
        }
        let mut current = addr;
        while current < end {
            let page_addr = current & !(PAGE_SIZE - 1);
            let actual = if let Some(page) = self.pages.get(&page_addr) {
                page.perms
            } else if let Some((_, reservation)) = self.reservation_at(page_addr) {
                reservation.perms
            } else {
                return Err(MemoryError::Unmapped { addr: current });
            };
            if !actual.contains(required) {
                return Err(MemoryError::PermissionDenied {
                    addr: current,
                    required,
                    actual,
                });
            }
            current = (page_addr + PAGE_SIZE).min(end);
        }
        Ok(())
    }

    /// Copies `buf.len()` bytes from the guest at `addr`.
    pub fn read(&self, addr: u64, buf: &mut [u8]) -> Result<(), MemoryError> {
        self.check_access(addr, buf.len() as u64, Permissions::READ)?;
        let mut done = 0;
        while done < buf.len() {
            let current = addr + done as u64;
            let page_addr = current & !(PAGE_SIZE - 1);
            let offset = (current - page_addr) as usize;
            let count = (PAGE_SIZE as usize - offset).min(buf.len() - done);
            if let Some(page) = self.pages.get(&page_addr) {
                buf[done..done + count].copy_from_slice(&page.data[offset..offset + count]);
            } else if self.reservation_at(page_addr).is_some() {
                buf[done..done + count].fill(0);
            } else {
                return Err(MemoryError::Unmapped { addr: current });
            }
            done += count;
        }
        Ok(())
    }

    /// Copies `data` into the guest at `addr`.
    pub fn write(&mut self, addr: u64, data: &[u8]) -> Result<(), MemoryError> {
        self.check_access(addr, data.len() as u64, Permissions::WRITE)?;
        if !data.is_empty() {
            let end = addr
                .checked_add(data.len() as u64)
                .ok_or(MemoryError::OutOfRange {
                    addr,
                    len: data.len() as u64,
                })?;
            let mut fresh = 0usize;
            let mut page = addr & !(PAGE_SIZE - 1);
            while page < end {
                if !self.pages.contains_key(&page) {
                    fresh += 1;
                }
                page += PAGE_SIZE;
            }
            if self.pages.len().saturating_add(fresh) > MAX_MAPPED_PAGES {
                return Err(MemoryError::AddressSpaceFull {
                    limit: MAX_MAPPED_PAGES,
                });
            }
        }
        let mut done = 0;
        while done < data.len() {
            let current = addr + done as u64;
            let page_addr = current & !(PAGE_SIZE - 1);
            if !self.pages.contains_key(&page_addr) {
                self.materialize_reserved_page(page_addr)?;
            }
            let page = self
                .pages
                .get_mut(&page_addr)
                .ok_or(MemoryError::Unmapped { addr: current })?;
            let offset = (current - page_addr) as usize;
            let count = (PAGE_SIZE as usize - offset).min(data.len() - done);
            page.data[offset..offset + count].copy_from_slice(&data[done..done + count]);
            page.mark_dirty();
            done += count;
        }
        Ok(())
    }

    fn materialize_reserved_page(&mut self, page: u64) -> Result<(), MemoryError> {
        let Some((start, reservation)) = self.reservation_at(page) else {
            return Err(MemoryError::Unmapped { addr: page });
        };
        let page_end = page + PAGE_SIZE;
        self.reservations.remove(&start);
        if start < page {
            self.insert_reservation(start, page, reservation.perms);
        }
        if reservation.end > page_end {
            self.insert_reservation(page_end, reservation.end, reservation.perms);
        }
        self.pages.insert(page, Page::new(reservation.perms));
        Ok(())
    }

    /// Reads a little-endian `u32`.
    pub fn read_u32(&self, addr: u64) -> Result<u32, MemoryError> {
        let mut bytes = [0u8; 4];
        self.read(addr, &mut bytes)?;
        Ok(u32::from_le_bytes(bytes))
    }

    /// Reads a little-endian `u64`.
    pub fn read_u64(&self, addr: u64) -> Result<u64, MemoryError> {
        let mut bytes = [0u8; 8];
        self.read(addr, &mut bytes)?;
        Ok(u64::from_le_bytes(bytes))
    }

    /// Writes a little-endian `u32`.
    pub fn write_u32(&mut self, addr: u64, value: u32) -> Result<(), MemoryError> {
        self.write(addr, &value.to_le_bytes())
    }

    /// Writes a little-endian `u64`.
    pub fn write_u64(&mut self, addr: u64, value: u64) -> Result<(), MemoryError> {
        self.write(addr, &value.to_le_bytes())
    }

    /// Reads a NUL-terminated string of at most `max_len` bytes.
    pub fn read_c_string(&self, addr: u64, max_len: usize) -> Result<Vec<u8>, MemoryError> {
        let mut out = Vec::new();
        for index in 0..max_len {
            let mut byte = [0u8; 1];
            self.read(addr + index as u64, &mut byte)?;
            if byte[0] == 0 {
                return Ok(out);
            }
            out.push(byte[0]);
        }
        Err(MemoryError::InvalidRange {
            addr,
            len: max_len as u64,
        })
    }

    /// Permissions of the page containing `addr`, if it is mapped.
    pub fn permissions(&self, addr: u64) -> Option<Permissions> {
        let page = addr & !(PAGE_SIZE - 1);
        self.pages
            .get(&page)
            .map(|page| page.perms)
            .or_else(|| self.reservation_at(page).map(|(_, reservation)| reservation.perms))
    }

    /// Formats the mapped regions in Linux `/proc/<pid>/maps` style.
    pub fn maps_text(&self) -> String {
        use std::fmt::Write as _;

        let mut out = String::new();
        let mut pages = self.pages.iter().peekable();
        while let Some((&first, page)) = pages.next() {
            let perms = page.perms;
            let mut last = first + PAGE_SIZE;
            while let Some((&next, next_page)) = pages.peek() {
                if next != last || next_page.perms != perms {
                    break;
                }
                last = next + PAGE_SIZE;
                pages.next();
            }
            let read = if perms.read { 'r' } else { '-' };
            let write = if perms.write { 'w' } else { '-' };
            let execute = if perms.execute { 'x' } else { '-' };
            let _ = writeln!(out, "{first:08x}-{last:08x} {read}{write}{execute}p 00000000 00:00 0");
        }
        out
    }

    /// Returns true when the page containing `addr` is mapped.
    pub fn is_mapped(&self, addr: u64) -> bool {
        let page = addr & !(PAGE_SIZE - 1);
        self.pages.contains_key(&page) || self.reservation_at(page).is_some()
    }

    /// Number of mapped pages.
    pub fn mapped_pages(&self) -> usize {
        self.pages.len()
    }

    /// Drops every mapping.
    ///
    /// Dirty shared file pages are written back as they are dropped, on a
    /// best-effort basis: there is no caller to report a failure to. Use
    /// [`AddressSpace::msync`] or [`AddressSpace::unmap_loose`] to observe
    /// write-back errors.
    pub fn clear(&mut self) {
        self.pages.clear();
        self.reservations.clear();
    }
}

impl fmt::Debug for AddressSpace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AddressSpace")
            .field("mapped_pages", &self.pages.len())
            .finish()
    }
}

fn checked_page_range(addr: u64, len: u64) -> Result<(u64, u64), MemoryError> {
    if addr % PAGE_SIZE != 0 {
        return Err(MemoryError::Misaligned { addr });
    }
    if len == 0 {
        return Err(MemoryError::InvalidRange { addr, len });
    }
    let end = addr
        .checked_add(len)
        .ok_or(MemoryError::OutOfRange { addr, len })?;
    if end > MAX_GUEST_ADDR {
        return Err(MemoryError::OutOfRange { addr, len });
    }
    Ok((addr, (end - 1) & !(PAGE_SIZE - 1)))
}

fn pages(first: u64, last: u64) -> impl Iterator<Item = u64> {
    (first..=last).step_by(PAGE_SIZE as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_reads_and_writes() {
        let mut space = AddressSpace::new();
        space
            .map(0x1000, PAGE_SIZE, Permissions::READ_WRITE)
            .unwrap();
        space.write(0x1000, b"hello").unwrap();
        let mut buf = [0u8; 5];
        space.read(0x1000, &mut buf).unwrap();
        assert_eq!(&buf, b"hello");
        space.write_u64(0x2000 - 8, 0xdead_beef).unwrap();
        assert_eq!(space.read_u64(0x2000 - 8).unwrap(), 0xdead_beef);
    }

    #[test]
    fn rejects_unmapped_access() {
        let space = AddressSpace::new();
        let mut buf = [0u8; 4];
        assert_eq!(
            space.read(0x4000, &mut buf),
            Err(MemoryError::Unmapped { addr: 0x4000 })
        );
    }

    #[test]
    fn rejects_out_of_range_access() {
        let space = AddressSpace::new();
        let mut buf = [0u8; 4];
        assert!(matches!(
            space.read(MAX_GUEST_ADDR - 2, &mut buf),
            Err(MemoryError::OutOfRange { .. })
        ));
    }

    #[test]
    fn enforces_permissions() {
        let mut space = AddressSpace::new();
        space.map(0x1000, PAGE_SIZE, Permissions::READ).unwrap();
        assert!(matches!(
            space.write(0x1000, b"x"),
            Err(MemoryError::PermissionDenied { .. })
        ));
        space
            .protect(0x1000, PAGE_SIZE, Permissions::READ_WRITE)
            .unwrap();
        space.write(0x1000, b"x").unwrap();
    }

    #[test]
    fn unmap_removes_pages() {
        let mut space = AddressSpace::new();
        space.map(0x1000, PAGE_SIZE * 2, Permissions::READ).unwrap();
        assert_eq!(space.mapped_pages(), 2);
        space.unmap(0x1000, PAGE_SIZE).unwrap();
        assert!(!space.is_mapped(0x1000));
        assert!(space.is_mapped(0x2000));
        assert_eq!(
            space.unmap(0x1000, PAGE_SIZE),
            Err(MemoryError::Unmapped { addr: 0x1000 })
        );
    }

    #[test]
    fn rejects_misaligned_and_overlapping_maps() {
        let mut space = AddressSpace::new();
        assert_eq!(
            space.map(0x1001, PAGE_SIZE, Permissions::READ),
            Err(MemoryError::Misaligned { addr: 0x1001 })
        );
        space.map(0x1000, PAGE_SIZE, Permissions::READ).unwrap();
        assert_eq!(
            space.map(0x1000, PAGE_SIZE, Permissions::READ),
            Err(MemoryError::AlreadyMapped { addr: 0x1000 })
        );
    }

    #[test]
    fn address_spaces_are_independent() {
        let mut first = AddressSpace::new();
        let mut second = AddressSpace::new();
        first
            .map(0x1000, PAGE_SIZE, Permissions::READ_WRITE)
            .unwrap();
        second
            .map(0x1000, PAGE_SIZE, Permissions::READ_WRITE)
            .unwrap();
        first.write(0x1000, b"first").unwrap();
        let mut buf = [0u8; 5];
        second.read(0x1000, &mut buf).unwrap();
        assert_eq!(&buf, b"\0\0\0\0\0");
    }

    #[test]
    fn cross_page_access() {
        let mut space = AddressSpace::new();
        space
            .map(0x1000, PAGE_SIZE * 2, Permissions::READ_WRITE)
            .unwrap();
        let data: Vec<u8> = (0..PAGE_SIZE as usize + 16).map(|i| i as u8).collect();
        space.write(0x1000, &data).unwrap();
        let mut out = vec![0u8; data.len()];
        space.read(0x1000, &mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn sparse_reservations_back_pages_on_write() {
        let mut space = AddressSpace::new();
        let base = 0x4000_0000;
        let len = 1u64 << 30;
        space
            .reserve(base, len, Permissions::READ_WRITE)
            .unwrap();
        assert_eq!(space.mapped_pages(), 0);
        assert!(space.is_mapped(base));
        assert!(space.is_mapped(base + len - PAGE_SIZE));
        assert_eq!(
            space.permissions(base + 123 * PAGE_SIZE),
            Some(Permissions::READ_WRITE)
        );
        let mut buf = [0xFFu8; 8];
        space.read(base + 99 * PAGE_SIZE + 7, &mut buf).unwrap();
        assert_eq!(buf, [0u8; 8]);
        assert_eq!(
            space.find_free_range(base, PAGE_SIZE).unwrap(),
            base + len
        );

        space.write(base + PAGE_SIZE, b"abc").unwrap();
        assert_eq!(space.mapped_pages(), 1);
        let mut got = [0u8; 4];
        space.read(base + PAGE_SIZE, &mut got).unwrap();
        assert_eq!(&got[..3], b"abc");
        assert_eq!(got[3], 0);
        assert_eq!(space.read_u64(base + 2 * PAGE_SIZE).unwrap(), 0);
        assert_eq!(space.mapped_pages(), 1);

        assert_eq!(
            space.map(base, PAGE_SIZE, Permissions::READ),
            Err(MemoryError::AlreadyMapped { addr: base })
        );
        assert_eq!(
            space.reserve(base + PAGE_SIZE, PAGE_SIZE, Permissions::READ),
            Err(MemoryError::AlreadyMapped {
                addr: base + PAGE_SIZE
            })
        );

        space.unmap_loose(base, len).unwrap();
        assert_eq!(space.mapped_pages(), 0);
        assert!(!space.is_mapped(base));
        assert_eq!(space.permissions(base), None);
        space.map(base, PAGE_SIZE, Permissions::READ).unwrap();
        assert_eq!(space.mapped_pages(), 1);
    }

    #[test]
    fn sparse_reservations_split_on_protect_and_clone() {
        let mut space = AddressSpace::new();
        let base = 0x5000_0000;
        space.reserve(base, PAGE_SIZE * 4, Permissions::NONE).unwrap();
        assert_eq!(space.mapped_pages(), 0);
        let mut buf = [0u8; 4];
        assert!(matches!(
            space.read(base, &mut buf),
            Err(MemoryError::PermissionDenied { .. })
        ));
        assert!(matches!(
            space.write(base, b"x"),
            Err(MemoryError::PermissionDenied { .. })
        ));
        assert_eq!(space.mapped_pages(), 0);

        space
            .protect(base + PAGE_SIZE, PAGE_SIZE * 2, Permissions::READ_WRITE)
            .unwrap();
        assert_eq!(space.permissions(base), Some(Permissions::NONE));
        assert_eq!(
            space.permissions(base + PAGE_SIZE),
            Some(Permissions::READ_WRITE)
        );
        assert_eq!(
            space.permissions(base + PAGE_SIZE * 3),
            Some(Permissions::NONE)
        );
        space.write(base + PAGE_SIZE * 2, b"ok").unwrap();
        assert_eq!(space.mapped_pages(), 1);

        let mut other = space.clone();
        assert_eq!(other.mapped_pages(), 1);
        assert_eq!(
            other.permissions(base + PAGE_SIZE),
            Some(Permissions::READ_WRITE)
        );
        assert_eq!(other.permissions(base), Some(Permissions::NONE));
        let mut got = [0u8; 2];
        other.read(base + PAGE_SIZE * 2, &mut got).unwrap();
        assert_eq!(&got, b"ok");
        other.write(base + PAGE_SIZE, b"z").unwrap();
        assert_eq!(other.mapped_pages(), 2);
        assert_eq!(space.mapped_pages(), 1);

        space
            .protect(base + PAGE_SIZE * 2, PAGE_SIZE, Permissions::READ)
            .unwrap();
        assert_eq!(
            space.permissions(base + PAGE_SIZE * 2),
            Some(Permissions::READ)
        );
        assert!(matches!(
            space.write(base + PAGE_SIZE * 2, b"x"),
            Err(MemoryError::PermissionDenied { .. })
        ));

        space.unmap_loose(base, PAGE_SIZE).unwrap();
        assert_eq!(space.permissions(base), None);
        assert!(!space.is_mapped(base));
        assert!(space.is_mapped(base + PAGE_SIZE));
        assert_eq!(
            space.protect(base, PAGE_SIZE, Permissions::READ),
            Err(MemoryError::Unmapped { addr: base })
        );
        space
            .protect(base + PAGE_SIZE, PAGE_SIZE * 2, Permissions::READ_WRITE)
            .unwrap();
        assert_eq!(
            space.permissions(base + PAGE_SIZE * 2),
            Some(Permissions::READ_WRITE)
        );
    }

    #[test]
    fn map_enforces_the_page_limit() {
        let mut space = AddressSpace::new();
        let at = MMAP_BASE;
        space
            .map(at, PAGE_SIZE * MAX_MAPPED_PAGES as u64, Permissions::READ)
            .unwrap();
        assert_eq!(
            space.map(at + PAGE_SIZE * MAX_MAPPED_PAGES as u64, PAGE_SIZE, Permissions::READ),
            Err(MemoryError::AddressSpaceFull {
                limit: MAX_MAPPED_PAGES
            })
        );
        // An oversized request is rejected before any page is allocated.
        assert_eq!(
            space.map(MMAP_BASE, MAX_GUEST_ADDR - MMAP_BASE, Permissions::READ),
            Err(MemoryError::AddressSpaceFull {
                limit: MAX_MAPPED_PAGES
            })
        );
        // A remap that needs an extra page is held to the same budget.
        assert_eq!(
            space.remap(MMAP_BASE, PAGE_SIZE, PAGE_SIZE * 2, None, true),
            Err(MemoryError::AddressSpaceFull {
                limit: MAX_MAPPED_PAGES
            })
        );
    }

    #[test]
    fn loose_unmap_ignores_holes() {
        let mut space = AddressSpace::new();
        space
            .map(0x2000, PAGE_SIZE, Permissions::READ)
            .unwrap();
        space
            .unmap_loose(0x1000, PAGE_SIZE * 3)
            .expect("holes are not an error");
        assert_eq!(space.mapped_pages(), 0);
        assert_eq!(
            space.unmap_loose(0x1001, PAGE_SIZE),
            Err(MemoryError::Misaligned { addr: 0x1001 })
        );
    }

    #[test]
    fn find_free_range_skips_mapped_pages() {
        let mut space = AddressSpace::new();
        space
            .map(MMAP_BASE, PAGE_SIZE * 2, Permissions::READ)
            .unwrap();
        assert_eq!(
            space.find_free_range(MMAP_BASE, PAGE_SIZE).unwrap(),
            MMAP_BASE + PAGE_SIZE * 2
        );
        // A hint below the automatic base is raised to it.
        assert_eq!(space.find_free_range(0x1000, PAGE_SIZE).unwrap(), MMAP_BASE + PAGE_SIZE * 2);
        // A range that cannot fit below the address limit is out of range.
        assert!(matches!(
            space.find_free_range(MAX_GUEST_ADDR - PAGE_SIZE, PAGE_SIZE * 2),
            Err(MemoryError::OutOfRange { .. })
        ));
    }

    #[test]
    fn discard_zeroes_but_keeps_permissions() {
        let mut space = AddressSpace::new();
        space
            .map(0x1000, PAGE_SIZE, Permissions::READ_WRITE)
            .unwrap();
        space.write(0x1000, b"data").unwrap();
        space.discard(0x1000, PAGE_SIZE).unwrap();
        let mut buf = [1u8; 4];
        space.read(0x1000, &mut buf).unwrap();
        assert_eq!(buf, [0; 4]);
        assert_eq!(space.permissions(0x1000), Some(Permissions::READ_WRITE));
        assert_eq!(
            space.discard(0x2000, PAGE_SIZE),
            Err(MemoryError::Unmapped { addr: 0x2000 })
        );
    }

    #[test]
    fn remap_resizes_in_place_and_relocates_preserving_pages() {
        let mut space = AddressSpace::new();
        space
            .map(0x1000, PAGE_SIZE, Permissions::READ_WRITE)
            .unwrap();
        space.write(0x1000, b"hello").unwrap();

        // Growing into free address space stays in place.
        assert_eq!(
            space.remap(0x1000, PAGE_SIZE, PAGE_SIZE * 2, None, false),
            Ok(0x1000)
        );
        assert_eq!(space.mapped_pages(), 2);
        assert_eq!(space.permissions(0x2000), Some(Permissions::READ_WRITE));
        let mut data = [0u8; 8];
        space.read(0x1000, &mut data).unwrap();
        assert_eq!(&data[..5], b"hello");
        space.read(0x2000, &mut data).unwrap();
        assert_eq!(data, [0u8; 8]);

        // A page right after the mapping blocks in-place growth.
        space.map(0x3000, PAGE_SIZE, Permissions::READ).unwrap();
        assert_eq!(
            space.remap(0x1000, PAGE_SIZE * 2, PAGE_SIZE * 3, None, false),
            Err(MemoryError::AlreadyMapped { addr: 0x3000 })
        );

        // MREMAP_MAYMOVE copies the pages and their permissions elsewhere.
        let moved = space
            .remap(0x1000, PAGE_SIZE * 2, PAGE_SIZE * 3, None, true)
            .unwrap();
        assert_ne!(moved, 0x1000);
        assert!(!space.is_mapped(0x1000));
        assert!(!space.is_mapped(0x2000));
        assert!(space.is_mapped(0x3000));
        assert_eq!(space.permissions(moved), Some(Permissions::READ_WRITE));
        assert_eq!(
            space.permissions(moved + PAGE_SIZE * 2),
            Some(Permissions::READ_WRITE)
        );
        let mut data = [0u8; 5];
        space.read(moved, &mut data).unwrap();
        assert_eq!(&data, b"hello");

        // Shrinking drops the tail pages in place.
        assert_eq!(
            space.remap(moved, PAGE_SIZE * 3, PAGE_SIZE, None, false),
            Ok(moved)
        );
        assert_eq!(space.mapped_pages(), 2);
        assert!(!space.is_mapped(moved + PAGE_SIZE));
        assert!(space.is_mapped(moved));
        assert!(space.is_mapped(0x3000));
    }

    #[test]
    fn remap_fixed_replaces_target_and_reports_errors() {
        let mut space = AddressSpace::new();
        space
            .map(0x1000, PAGE_SIZE, Permissions::READ_WRITE)
            .unwrap();
        space.write(0x1000, b"abc").unwrap();
        space
            .map(0x3000, PAGE_SIZE * 2, Permissions::READ_WRITE)
            .unwrap();
        space.write(0x3000, b"old").unwrap();

        assert_eq!(
            space.remap(0x1000, PAGE_SIZE, PAGE_SIZE * 2, Some(0x3000), true),
            Ok(0x3000)
        );
        assert!(!space.is_mapped(0x1000));
        assert_eq!(space.mapped_pages(), 2);
        assert_eq!(space.permissions(0x4000), Some(Permissions::READ_WRITE));
        let mut data = [0u8; 3];
        space.read(0x3000, &mut data).unwrap();
        assert_eq!(&data, b"abc");
        let mut buffer = [1u8; 8];
        space.read(0x4000, &mut buffer).unwrap();
        assert_eq!(buffer, [0u8; 8]);

        space.map(0x5000, PAGE_SIZE, Permissions::READ).unwrap();
        assert_eq!(
            space.remap(0x5000, PAGE_SIZE, PAGE_SIZE, Some(0x5000), true),
            Err(MemoryError::InvalidRange {
                addr: 0x5000,
                len: PAGE_SIZE
            })
        );
        assert_eq!(
            space.remap(0x5000, PAGE_SIZE, PAGE_SIZE, Some(0x6000), false),
            Err(MemoryError::InvalidRange {
                addr: 0x6000,
                len: PAGE_SIZE
            })
        );
        assert_eq!(
            space.remap(0x7000, PAGE_SIZE, PAGE_SIZE, None, false),
            Err(MemoryError::Unmapped { addr: 0x7000 })
        );
        assert_eq!(
            space.remap(0x5001, PAGE_SIZE, PAGE_SIZE, None, false),
            Err(MemoryError::Misaligned { addr: 0x5001 })
        );
    }

    /// In-memory [`FileBacking`] for mapping tests.
    #[derive(Debug)]
    struct MemoryFile {
        data: std::sync::Mutex<Vec<u8>>,
        writable: bool,
    }

    impl MemoryFile {
        fn new(data: &[u8]) -> Arc<Self> {
            Arc::new(Self {
                data: std::sync::Mutex::new(data.to_vec()),
                writable: true,
            })
        }

        fn read_only(data: &[u8]) -> Arc<Self> {
            Arc::new(Self {
                data: std::sync::Mutex::new(data.to_vec()),
                writable: false,
            })
        }

        fn contents(&self) -> Vec<u8> {
            self.data.lock().unwrap().clone()
        }

        fn write_contents(&self, offset: usize, data: &[u8]) {
            let mut contents = self.data.lock().unwrap();
            if contents.len() < offset + data.len() {
                contents.resize(offset + data.len(), 0);
            }
            contents[offset..offset + data.len()].copy_from_slice(data);
        }
    }

    impl FileBacking for MemoryFile {
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
            let contents = self.data.lock().unwrap();
            let start = (offset as usize).min(contents.len());
            let count = buf.len().min(contents.len() - start);
            buf[..count].copy_from_slice(&contents[start..start + count]);
            Ok(count)
        }

        fn write_at(&self, offset: u64, data: &[u8]) -> io::Result<usize> {
            self.write_contents(offset as usize, data);
            Ok(data.len())
        }

        fn file_len(&self) -> io::Result<u64> {
            Ok(self.data.lock().unwrap().len() as u64)
        }

        fn writable(&self) -> bool {
            self.writable
        }
    }

    fn map_memory_file(
        space: &mut AddressSpace,
        file: &Arc<MemoryFile>,
        addr: u64,
        len: u64,
        perms: Permissions,
        offset: u64,
        shared: bool,
    ) {
        let backing: Arc<dyn FileBacking> = file.clone();
        space
            .map_file(addr, len, perms, backing, offset, shared)
            .unwrap();
    }

    #[test]
    fn remap_preserves_file_backing_and_shrink_writeback() {
        let mut space = AddressSpace::new();
        let file = MemoryFile::new(b"file contents");
        map_memory_file(
            &mut space,
            &file,
            0x1000,
            PAGE_SIZE,
            Permissions::READ_WRITE,
            0,
            true,
        );
        space.write(0x1000, b"HELLO").unwrap();
        let moved = space
            .remap(0x1000, PAGE_SIZE, PAGE_SIZE * 2, Some(0x3000), true)
            .unwrap();
        assert_eq!(moved, 0x3000);
        assert_eq!(space.permissions(0x4000), Some(Permissions::READ_WRITE));
        space.unmap_loose(0x3000, PAGE_SIZE * 2).unwrap();
        assert_eq!(file.contents(), b"HELLOcontents".to_vec());

        let data = vec![b'a'; PAGE_SIZE as usize * 2];
        let two_pages = MemoryFile::new(&data);
        map_memory_file(
            &mut space,
            &two_pages,
            0x8000,
            PAGE_SIZE * 2,
            Permissions::READ_WRITE,
            0,
            true,
        );
        space.write(0x9000, b"TAIL").unwrap();
        assert_eq!(
            space.remap(0x8000, PAGE_SIZE * 2, PAGE_SIZE, None, false),
            Ok(0x8000)
        );
        assert!(!space.is_mapped(0x9000));
        let contents = two_pages.contents();
        assert_eq!(&contents[PAGE_SIZE as usize..PAGE_SIZE as usize + 4], b"TAIL");
    }

    #[test]
    fn shared_file_pages_write_back_on_msync() {
        let mut space = AddressSpace::new();
        let file = MemoryFile::new(b"file contents");
        map_memory_file(
            &mut space,
            &file,
            0x1000,
            PAGE_SIZE,
            Permissions::READ_WRITE,
            0,
            true,
        );
        space.write(0x1000, b"HELLO").unwrap();
        // Nothing reaches the file until msync.
        assert_eq!(file.contents(), b"file contents".to_vec());
        space.msync(0x1000, PAGE_SIZE).unwrap();
        assert_eq!(file.contents(), b"HELLOcontents".to_vec());
    }

    #[test]
    fn private_file_pages_never_write_back() {
        let mut space = AddressSpace::new();
        let file = MemoryFile::new(b"file contents");
        map_memory_file(
            &mut space,
            &file,
            0x1000,
            PAGE_SIZE,
            Permissions::READ_WRITE,
            0,
            false,
        );
        space.write(0x1000, b"HELLO").unwrap();
        space.msync(0x1000, PAGE_SIZE).unwrap();
        space.unmap_loose(0x1000, PAGE_SIZE).unwrap();
        assert_eq!(file.contents(), b"file contents".to_vec());
    }

    #[test]
    fn unmap_writes_back_shared_pages() {
        let mut space = AddressSpace::new();
        let file = MemoryFile::new(b"file contents");
        map_memory_file(
            &mut space,
            &file,
            0x1000,
            PAGE_SIZE,
            Permissions::READ_WRITE,
            0,
            true,
        );
        space.write(0x1000, b"HELLO").unwrap();
        space.unmap_loose(0x1000, PAGE_SIZE).unwrap();
        assert!(!space.is_mapped(0x1000));
        assert_eq!(file.contents(), b"HELLOcontents".to_vec());
    }

    #[test]
    fn only_dirty_pages_write_back() {
        let mut space = AddressSpace::new();
        let file = MemoryFile::new(&[0xAA; PAGE_SIZE as usize * 2]);
        map_memory_file(
            &mut space,
            &file,
            0x1000,
            PAGE_SIZE * 2,
            Permissions::READ_WRITE,
            0,
            true,
        );
        space.write(0x1000, b"changed").unwrap();
        // Change the second page behind the mapping's back: a clean page must
        // not be written back over it.
        file.write_contents(PAGE_SIZE as usize, &[0xBB; 16]);
        space.msync(0x1000, PAGE_SIZE * 2).unwrap();
        let contents = file.contents();
        assert_eq!(&contents[..7], b"changed".as_slice());
        let second = PAGE_SIZE as usize;
        assert_eq!(&contents[second..second + 16], [0xBB; 16].as_slice());
        assert_eq!(contents[second + 16], 0xAA);
    }

    #[test]
    fn msync_requires_mapped_pages() {
        let mut space = AddressSpace::new();
        let file = MemoryFile::new(b"data");
        map_memory_file(
            &mut space,
            &file,
            0x1000,
            PAGE_SIZE,
            Permissions::READ_WRITE,
            0,
            true,
        );
        assert_eq!(
            space.msync(0x1000, PAGE_SIZE * 2),
            Err(MemoryError::Unmapped { addr: 0x2000 })
        );
        assert_eq!(
            space.msync(0x1001, PAGE_SIZE),
            Err(MemoryError::Misaligned { addr: 0x1001 })
        );
    }

    #[test]
    fn shared_writable_mapping_needs_a_writable_file() {
        let mut space = AddressSpace::new();
        let file = MemoryFile::read_only(b"data");
        let backing: Arc<dyn FileBacking> = file.clone();
        assert_eq!(
            space.map_file(0x1000, PAGE_SIZE, Permissions::READ_WRITE, backing, 0, true),
            Err(MemoryError::BackingNotWritable { addr: 0x1000 })
        );
        // A private writable mapping only reads the file.
        let backing: Arc<dyn FileBacking> = file.clone();
        space
            .map_file(
                0x1000,
                PAGE_SIZE,
                Permissions::READ_WRITE,
                backing,
                0,
                false,
            )
            .unwrap();
        // Adding write to a shared page needs the same access.
        let backing: Arc<dyn FileBacking> = file.clone();
        space
            .map_file(0x2000, PAGE_SIZE, Permissions::READ, backing, 0, true)
            .unwrap();
        assert_eq!(
            space.protect(0x2000, PAGE_SIZE, Permissions::READ_WRITE),
            Err(MemoryError::BackingNotWritable { addr: 0x2000 })
        );
        // The failed protect changed nothing.
        assert_eq!(space.permissions(0x2000), Some(Permissions::READ));
    }

    #[test]
    fn protect_keeps_backing_semantics() {
        let mut space = AddressSpace::new();
        let file = MemoryFile::new(b"file contents");
        map_memory_file(
            &mut space,
            &file,
            0x1000,
            PAGE_SIZE,
            Permissions::READ,
            0,
            true,
        );
        assert!(space.write(0x1000, b"x").is_err());
        space
            .protect(0x1000, PAGE_SIZE, Permissions::READ_WRITE)
            .unwrap();
        space.write(0x1000, b"HELLO").unwrap();
        space.unmap_loose(0x1000, PAGE_SIZE).unwrap();
        assert_eq!(file.contents(), b"HELLOcontents".to_vec());

        // A private page stays private when write is added.
        let file = MemoryFile::new(b"file contents");
        map_memory_file(
            &mut space,
            &file,
            0x2000,
            PAGE_SIZE,
            Permissions::READ,
            0,
            false,
        );
        space
            .protect(0x2000, PAGE_SIZE, Permissions::READ_WRITE)
            .unwrap();
        space.write(0x2000, b"HELLO").unwrap();
        space.unmap_loose(0x2000, PAGE_SIZE).unwrap();
        assert_eq!(file.contents(), b"file contents".to_vec());
    }

    #[test]
    fn discard_reloads_file_pages() {
        let mut space = AddressSpace::new();
        let file = MemoryFile::new(b"file contents");
        map_memory_file(
            &mut space,
            &file,
            0x1000,
            PAGE_SIZE,
            Permissions::READ_WRITE,
            0,
            true,
        );
        space.write(0x1000, b"HELLO").unwrap();
        space.discard(0x1000, PAGE_SIZE).unwrap();
        let mut buf = [0u8; 13];
        space.read(0x1000, &mut buf).unwrap();
        assert_eq!(&buf, b"HELLOcontents");
        // The page is clean after the reload, so unmapping writes nothing new.
        space.unmap_loose(0x1000, PAGE_SIZE).unwrap();
        assert_eq!(file.contents(), b"HELLOcontents".to_vec());
    }
}
