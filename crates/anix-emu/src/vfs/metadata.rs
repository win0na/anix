//! Runtime-owned metadata for the guest VFS.
//!
//! The guest sees a single user and group ([`GUEST_UID`] and [`GUEST_GID`]),
//! so ownership changes never grant or revoke host privilege: they only clear
//! setuid and setgid. Extended attributes and advisory locks live here, keyed
//! by guest inode identity, instead of in the host filesystem, so they behave
//! the same on every mount and never leak into the host's own metadata.
//!
//! One [`Metadata`] instance is shared by a [`Vfs`](super::Vfs) and every
//! [`OpenFile`](super::OpenFile) it creates, behind a mutex. An open file
//! description releases its locks when it is dropped, which covers `close`,
//! process exit and a crashed guest.

use std::collections::{BTreeMap, HashMap};

/// The one guest user id reported by `stat` and `statx`.
pub const GUEST_UID: u32 = 1000;
/// The one guest group id reported by `stat` and `statx`.
pub const GUEST_GID: u32 = 1000;

/// Longest accepted extended attribute name.
pub const MAX_XATTR_NAME: usize = 255;
/// Largest accepted extended attribute value.
pub const MAX_XATTR_VALUE: usize = 64 * 1024;

/// Identity of a guest file: host device and inode numbers.
///
/// Hard links share an identity, so they also share extended attributes and
/// see each other's locks, exactly like one inode on Linux.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct InodeKey {
    /// Host device number.
    pub device: u64,
    /// Host inode number.
    pub inode: u64,
}

/// Kind of an advisory lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockKind {
    /// Shared (read) lock.
    Read,
    /// Exclusive (write) lock.
    Write,
}

/// A normalized byte range held by a POSIX (`fcntl`) lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LockRange {
    /// First locked byte.
    pub start: i64,
    /// One past the last locked byte.
    pub end: i64,
    /// Read or write lock.
    pub kind: LockKind,
}

impl LockRange {
    /// Normalizes a `struct flock` range.
    ///
    /// A zero length means "to end of file" and a negative length covers the
    /// bytes below `start`, matching Linux.
    pub fn new(start: i64, length: i64, kind: LockKind) -> Self {
        let (start, end) = if length == 0 {
            (start, i64::MAX)
        } else if length > 0 {
            (start, start.saturating_add(length))
        } else {
            (start.saturating_add(length), start)
        };
        Self { start, end, kind }
    }

    fn overlaps(&self, other: &Self) -> bool {
        self.start < other.end && other.start < self.end
    }
}

#[derive(Clone, Debug)]
struct FlockRecord {
    description: u64,
    inode: InodeKey,
    kind: LockKind,
}

#[derive(Clone, Debug)]
struct PosixRecord {
    description: u64,
    inode: InodeKey,
    range: LockRange,
    pid: u32,
}

/// Why a lock request failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LockError {
    /// Another open file description holds a conflicting lock.
    WouldBlock,
}

/// Why an extended attribute update failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum XattrError {
    /// `XATTR_CREATE` and the attribute already exists.
    Exists,
    /// `XATTR_REPLACE` and the attribute does not exist.
    NoData,
}

/// Runtime-owned metadata shared by a VFS and its open files.
#[derive(Debug, Default)]
pub(crate) struct Metadata {
    xattrs: HashMap<InodeKey, BTreeMap<Vec<u8>, Vec<u8>>>,
    flock: Vec<FlockRecord>,
    posix: Vec<PosixRecord>,
    next_description: u64,
}

impl Metadata {
    /// Allocates a unique open file description id.
    pub fn new_description(&mut self) -> u64 {
        self.next_description += 1;
        self.next_description
    }

    /// Releases every lock held by an open file description.
    pub fn release_description(&mut self, description: u64) {
        self.flock
            .retain(|record| record.description != description);
        self.posix
            .retain(|record| record.description != description);
    }

    /// Stores an extended attribute.
    ///
    /// `create` fails when the attribute exists; `replace` fails when it does
    /// not, matching `XATTR_CREATE` and `XATTR_REPLACE`.
    pub fn set_xattr(
        &mut self,
        inode: InodeKey,
        name: Vec<u8>,
        value: Vec<u8>,
        create: bool,
        replace: bool,
    ) -> Result<(), XattrError> {
        let exists = self
            .xattrs
            .get(&inode)
            .map(|map| map.contains_key(&name))
            .unwrap_or(false);
        if create && exists {
            return Err(XattrError::Exists);
        }
        if replace && !exists {
            return Err(XattrError::NoData);
        }
        self.xattrs.entry(inode).or_default().insert(name, value);
        Ok(())
    }

    /// Looks up an extended attribute.
    pub fn get_xattr(&self, inode: InodeKey, name: &[u8]) -> Option<&[u8]> {
        self.xattrs.get(&inode)?.get(name).map(Vec::as_slice)
    }

    /// Lists the extended attribute names of an inode, sorted.
    pub fn list_xattrs(&self, inode: InodeKey) -> Vec<Vec<u8>> {
        self.xattrs
            .get(&inode)
            .map(|map| map.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Removes one extended attribute, returning whether it existed.
    pub fn remove_xattr(&mut self, inode: InodeKey, name: &[u8]) -> bool {
        let Some(map) = self.xattrs.get_mut(&inode) else {
            return false;
        };
        let removed = map.remove(name).is_some();
        if map.is_empty() {
            self.xattrs.remove(&inode);
        }
        removed
    }

    /// Drops every extended attribute of an inode with no remaining links.
    pub fn drop_inode(&mut self, inode: InodeKey) {
        self.xattrs.remove(&inode);
    }

    /// Applies a `flock` request; `None` releases the lock.
    ///
    /// The runtime has no blocking primitive, so a contended request fails
    /// with [`LockError::WouldBlock`] whether or not `LOCK_NB` was set.
    pub fn flock(
        &mut self,
        description: u64,
        inode: InodeKey,
        kind: Option<LockKind>,
    ) -> Result<(), LockError> {
        let Some(kind) = kind else {
            self.flock
                .retain(|record| !(record.description == description && record.inode == inode));
            return Ok(());
        };
        let conflict = self.flock.iter().any(|record| {
            record.inode == inode
                && record.description != description
                && (kind == LockKind::Write || record.kind == LockKind::Write)
        });
        if conflict {
            return Err(LockError::WouldBlock);
        }
        self.flock
            .retain(|record| !(record.description == description && record.inode == inode));
        self.flock.push(FlockRecord {
            description,
            inode,
            kind,
        });
        Ok(())
    }

    /// Finds a `fcntl` lock that conflicts with `range`, ignoring `description`.
    ///
    /// Returns the conflicting range and the pid that holds it.
    pub fn test_lock(
        &self,
        description: u64,
        inode: InodeKey,
        range: LockRange,
    ) -> Option<(LockRange, u32)> {
        self.posix
            .iter()
            .filter(|record| record.description != description && record.inode == inode)
            .filter(|record| record.range.overlaps(&range))
            .filter(|record| record.range.kind == LockKind::Write || range.kind == LockKind::Write)
            .map(|record| (record.range, record.pid))
            .next()
    }

    /// Applies a `fcntl` lock or unlock request for one open file description.
    ///
    /// Existing locks of the same description are split around the requested
    /// range, matching POSIX byte-range semantics.
    pub fn set_lock(
        &mut self,
        description: u64,
        inode: InodeKey,
        range: LockRange,
        pid: u32,
        unlock: bool,
    ) -> Result<(), LockError> {
        if !unlock && self.test_lock(description, inode, range).is_some() {
            return Err(LockError::WouldBlock);
        }
        let mut kept = Vec::with_capacity(self.posix.len() + 1);
        for record in self.posix.drain(..) {
            let same = record.description == description
                && record.inode == inode
                && record.range.overlaps(&range);
            if !same {
                kept.push(record);
                continue;
            }
            if record.range.start < range.start {
                kept.push(PosixRecord {
                    range: LockRange {
                        start: record.range.start,
                        end: range.start,
                        kind: record.range.kind,
                    },
                    ..record.clone()
                });
            }
            if record.range.end > range.end {
                kept.push(PosixRecord {
                    range: LockRange {
                        start: range.end,
                        end: record.range.end,
                        kind: record.range.kind,
                    },
                    ..record
                });
            }
        }
        self.posix = kept;
        if !unlock {
            self.posix.push(PosixRecord {
                description,
                inode,
                range,
                pid,
            });
        }
        Ok(())
    }
}
