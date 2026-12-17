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

/// Guest page size in bytes.
pub const PAGE_SIZE: u64 = 4096;
/// log2 of [`PAGE_SIZE`].
pub const PAGE_SHIFT: u32 = 12;
/// Highest guest address the runtime accepts (48-bit user space).
pub const MAX_GUEST_ADDR: u64 = 1 << 48;
/// Most guest pages one address space may map at once.
///
/// Pages are backed by host heap allocations, so this is the per-process
/// memory limit: 32768 pages is 128 MiB. `mmap`, the loader and heap growth
/// all go through [`AddressSpace::map`], which enforces it.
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
                write!(f, "guest address space already maps {limit} pages")
            }
        }
    }
}

impl std::error::Error for MemoryError {}

struct Page {
    data: Box<[u8; PAGE_SIZE as usize]>,
    perms: Permissions,
}

impl Page {
    fn new(perms: Permissions) -> Self {
        Self {
            data: Box::new([0u8; PAGE_SIZE as usize]),
            perms,
        }
    }
}

/// A page-granular guest address space.
#[derive(Default)]
pub struct AddressSpace {
    pages: BTreeMap<u64, Page>,
}

impl AddressSpace {
    /// Creates an empty address space.
    pub fn new() -> Self {
        Self::default()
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
        for page in pages(first, last) {
            if self.pages.contains_key(&page) {
                return Err(MemoryError::AlreadyMapped { addr: page });
            }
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

    /// Unmaps `len` bytes starting at `addr`. Every page must be mapped.
    pub fn unmap(&mut self, addr: u64, len: u64) -> Result<(), MemoryError> {
        let (first, last) = checked_page_range(addr, len)?;
        for page in pages(first, last) {
            if !self.pages.contains_key(&page) {
                return Err(MemoryError::Unmapped { addr: page });
            }
        }
        for page in pages(first, last) {
            self.pages.remove(&page);
        }
        Ok(())
    }

    /// Changes the permissions of `len` bytes starting at `addr`.
    pub fn protect(&mut self, addr: u64, len: u64, perms: Permissions) -> Result<(), MemoryError> {
        let (first, last) = checked_page_range(addr, len)?;
        for page in pages(first, last) {
            let entry = self
                .pages
                .get_mut(&page)
                .ok_or(MemoryError::Unmapped { addr: page })?;
            entry.perms = perms;
        }
        Ok(())
    }

    /// Unmaps `len` bytes starting at `addr`, ignoring already-unmapped pages.
    ///
    /// This matches `munmap`: unlike [`AddressSpace::unmap`], holes in the
    /// range are not an error. The work is proportional to the number of
    /// mapped pages, not to the length.
    pub fn unmap_loose(&mut self, addr: u64, len: u64) -> Result<(), MemoryError> {
        let (first, last) = checked_page_range(addr, len)?;
        self.pages.retain(|&page, _| page < first || page > last);
        Ok(())
    }

    /// Zeroes mapped pages in the range without changing their permissions.
    ///
    /// This backs `madvise(MADV_DONTNEED)` for anonymous memory: every page in
    /// the range must be mapped, and its contents are dropped. File-backed
    /// contents are not reloaded from the file.
    pub fn discard(&mut self, addr: u64, len: u64) -> Result<(), MemoryError> {
        let (first, last) = checked_page_range(addr, len)?;
        for page in pages(first, last) {
            let entry = self
                .pages
                .get_mut(&page)
                .ok_or(MemoryError::Unmapped { addr: page })?;
            entry.data.fill(0);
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
            match self.pages.range(candidate..end).next() {
                Some((&page, _)) => {
                    candidate = page + PAGE_SIZE;
                }
                None => return Ok(candidate),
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
            let page = self
                .pages
                .get(&page_addr)
                .ok_or(MemoryError::Unmapped { addr: current })?;
            if !page.perms.contains(required) {
                return Err(MemoryError::PermissionDenied {
                    addr: current,
                    required,
                    actual: page.perms,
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
            let page = self
                .pages
                .get(&page_addr)
                .ok_or(MemoryError::Unmapped { addr: current })?;
            let offset = (current - page_addr) as usize;
            let count = (PAGE_SIZE as usize - offset).min(buf.len() - done);
            buf[done..done + count].copy_from_slice(&page.data[offset..offset + count]);
            done += count;
        }
        Ok(())
    }

    /// Copies `data` into the guest at `addr`.
    pub fn write(&mut self, addr: u64, data: &[u8]) -> Result<(), MemoryError> {
        self.check_access(addr, data.len() as u64, Permissions::WRITE)?;
        let mut done = 0;
        while done < data.len() {
            let current = addr + done as u64;
            let page_addr = current & !(PAGE_SIZE - 1);
            let page = self
                .pages
                .get_mut(&page_addr)
                .ok_or(MemoryError::Unmapped { addr: current })?;
            let offset = (current - page_addr) as usize;
            let count = (PAGE_SIZE as usize - offset).min(data.len() - done);
            page.data[offset..offset + count].copy_from_slice(&data[done..done + count]);
            done += count;
        }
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
        self.pages.get(&(addr & !(PAGE_SIZE - 1))).map(|p| p.perms)
    }

    /// Returns true when the page containing `addr` is mapped.
    pub fn is_mapped(&self, addr: u64) -> bool {
        self.pages.contains_key(&(addr & !(PAGE_SIZE - 1)))
    }

    /// Number of mapped pages.
    pub fn mapped_pages(&self) -> usize {
        self.pages.len()
    }

    /// Drops every mapping.
    pub fn clear(&mut self) {
        self.pages.clear();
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
}
