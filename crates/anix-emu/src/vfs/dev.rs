//! Synthetic `/dev` entries and in-memory pseudo-terminals.
//!
//! The bootstrap root has no device tree, and the runtime must not expose the
//! host's `/dev` to the guest. This module supplies the small device subset a
//! static Nix build needs: `/dev/null`, zero/random/full character devices, a
//! pseudo-terminal multiplexer (`/dev/ptmx` plus `/dev/pts/N`), and the fixed
//! stereo S16LE PCM transport at `/dev/anix-audio` wired to the host audio
//! bridge.
//!
//! Pseudo-terminals are byte queues rather than host PTYs. That keeps device
//! state inside the guest isolation boundary and works on platforms without
//! `/dev/ptmx`. Reads and writes never block: an empty queue reports `EAGAIN`
//! and poll reports readiness, matching the runtime's descriptor contract.

use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use super::{
    GuestDirEntry, GuestMetadata, GuestTimestamp, OpenBacking, OpenFile, OpenFlags, ResolvedPath,
    Vfs, VfsError, GUEST_GID, GUEST_UID,
};

const DEVICE_ID: u64 = 0x0410;
const MODE_DIR: u32 = 0o040755;
const MODE_CHAR: u32 = 0o020666;
const MODE_LINK: u32 = 0o120777;
const DT_DIR: u8 = 4;
const DT_CHR: u8 = 2;
const DT_LNK: u8 = 10;

/// Size of a guest `struct termios` on asm-generic 64-bit.
pub(crate) const TERMIOS_SIZE: usize = 36;
/// Size of a guest `struct winsize`.
pub(crate) const WINSIZE_SIZE: usize = 8;
/// Maximum bytes buffered in one direction of a pseudo-terminal.
const PTY_CAPACITY: usize = 65_536;
/// Maximum live pseudo-terminals in one guest kernel.
const MAX_PTYS: usize = 1024;

/// A synthetic node in the guest `/dev` tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DevNode {
    Root,
    Pts,
    Ptmx,
    PtsSlave(u32),
    Null,
    Zero,
    Random,
    Full,
    Fd,
    Stdin,
    Stdout,
    Stderr,
    Audio,
}

/// A descriptor backed by a synthetic character device or pseudo-terminal end.
#[derive(Debug)]
pub(crate) enum DeviceFile {
    Null,
    Zero,
    Random,
    Full,
    Audio,
    PtyMaster(PtyEnd),
    PtySlave(PtyEnd),
}

/// The state of one pseudo-terminal pair.
#[derive(Debug)]
struct PtyState {
    to_master: VecDeque<u8>,
    to_slave: VecDeque<u8>,
    masters: usize,
    slaves: usize,
    slave_opened: bool,
    termios: [u8; TERMIOS_SIZE],
    winsize: [u8; WINSIZE_SIZE],
    locked: bool,
}

/// One open end of a pseudo-terminal.
#[derive(Debug)]
pub(crate) struct PtyEnd {
    state: Arc<Mutex<PtyState>>,
    master: bool,
    number: u32,
}

/// Kernel-owned registry of active pseudo-terminals.
#[derive(Debug)]
pub(crate) struct DevState {
    next_pts: u32,
    ptys: BTreeMap<u32, Weak<Mutex<PtyState>>>,
}

impl Default for DevState {
    fn default() -> Self {
        Self {
            next_pts: 0,
            ptys: BTreeMap::new(),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

fn initial_termios() -> [u8; TERMIOS_SIZE] {
    let mut buffer = [0u8; TERMIOS_SIZE];
    buffer[0..4].copy_from_slice(&0x500u32.to_le_bytes());
    buffer[4..8].copy_from_slice(&0x5u32.to_le_bytes());
    buffer[8..12].copy_from_slice(&0x8bfu32.to_le_bytes());
    buffer[12..16].copy_from_slice(&0x8a3bu32.to_le_bytes());
    buffer[17..24].copy_from_slice(&[3, 28, 127, 21, 4, 0, 1]);
    buffer
}

fn initial_winsize() -> [u8; WINSIZE_SIZE] {
    let mut buffer = [0u8; WINSIZE_SIZE];
    buffer[0..2].copy_from_slice(&24u16.to_le_bytes());
    buffer[2..4].copy_from_slice(&80u16.to_le_bytes());
    buffer
}

impl PtyEnd {
    fn new(state: Arc<Mutex<PtyState>>, master: bool, number: u32) -> Self {
        {
            let mut guard = lock(&state);
            if master {
                guard.masters += 1;
            } else {
                guard.slaves += 1;
                guard.slave_opened = true;
            }
        }
        Self {
            state,
            master,
            number,
        }
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut guard = lock(&self.state);
        let open_peers = if self.master { guard.slaves } else { guard.masters };
        let queue = if self.master { &mut guard.to_master } else { &mut guard.to_slave };
        if queue.is_empty() {
            if open_peers == 0 && (!self.master || guard.slave_opened) {
                return Ok(0);
            }
            return Err(io::Error::from(io::ErrorKind::WouldBlock));
        }
        let count = queue.len().min(buf.len());
        for byte in buf.iter_mut().take(count) {
            *byte = queue.pop_front().expect("queued byte");
        }
        Ok(count)
    }

    pub(super) fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        let mut guard = lock(&self.state);
        let open_peers = if self.master { guard.slaves } else { guard.masters };
        let queue = if self.master { &mut guard.to_slave } else { &mut guard.to_master };
        if open_peers == 0 {
            return Err(io::Error::from_raw_os_error(libc::EIO));
        }
        let room = PTY_CAPACITY.saturating_sub(queue.len());
        if room == 0 {
            return Err(io::Error::from(io::ErrorKind::WouldBlock));
        }
        let count = room.min(data.len());
        queue.extend(&data[..count]);
        Ok(count)
    }

    fn readiness(&self) -> (bool, bool, bool, bool) {
        let guard = lock(&self.state);
        if self.master {
            let closed = guard.slaves == 0 && guard.slave_opened;
            let readable = !guard.to_master.is_empty() || closed;
            let writable = guard.slaves > 0 && guard.to_slave.len() < PTY_CAPACITY;
            (readable, writable, closed, false)
        } else {
            let readable = !guard.to_slave.is_empty() || guard.masters == 0;
            let writable = guard.masters > 0 && guard.to_master.len() < PTY_CAPACITY;
            let hangup = guard.masters == 0;
            (readable, writable, hangup, false)
        }
    }

    fn termios(&self) -> [u8; TERMIOS_SIZE] {
        lock(&self.state).termios
    }

    fn set_termios(&mut self, bytes: &[u8]) {
        if let Some(target) = lock(&self.state).termios.get_mut(..bytes.len()) {
            target.copy_from_slice(bytes);
        }
    }

    fn winsize(&self) -> [u8; WINSIZE_SIZE] {
        lock(&self.state).winsize
    }

    fn set_winsize(&mut self, bytes: &[u8]) {
        if let Some(target) = lock(&self.state).winsize.get_mut(..bytes.len()) {
            target.copy_from_slice(bytes);
        }
    }

    fn number(&self) -> u32 {
        self.number
    }

    fn set_locked(&mut self, locked: bool) {
        lock(&self.state).locked = locked;
    }
}

impl Drop for PtyEnd {
    fn drop(&mut self) {
        let mut guard = lock(&self.state);
        if self.master {
            guard.masters = guard.masters.saturating_sub(1);
        } else {
            guard.slaves = guard.slaves.saturating_sub(1);
        }
    }
}

impl DeviceFile {
    pub(super) fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Null => Ok(0),
            Self::Zero | Self::Full => {
                buf.fill(0);
                Ok(buf.len())
            }
            Self::Random => {
                if buf.is_empty() {
                    return Ok(0);
                }
                let mut source = std::fs::File::open("/dev/urandom")?;
                source.read_exact(buf)?;
                Ok(buf.len())
            }
            Self::Audio => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "guest audio device is handled by the host audio bridge",
            )),
            Self::PtyMaster(end) | Self::PtySlave(end) => end.read(buf),
        }
    }

    pub(super) fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        match self {
            Self::Null | Self::Zero | Self::Random => Ok(data.len()),
            Self::Full => Err(io::Error::from_raw_os_error(libc::ENOSPC)),
            Self::Audio => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "guest audio device is handled by the host audio bridge",
            )),
            Self::PtyMaster(end) | Self::PtySlave(end) => end.write(data),
        }
    }

    fn readiness(&self) -> (bool, bool, bool, bool) {
        match self {
            Self::Null | Self::Zero | Self::Random | Self::Full => {
                (true, true, false, false)
            }
            // PCM readiness depends on the host audio bridge and the open
            // access mode, so polling special-cases this descriptor.
            Self::Audio => (false, false, false, false),
            Self::PtyMaster(end) | Self::PtySlave(end) => end.readiness(),
        }
    }

    fn termios(&self) -> Option<[u8; TERMIOS_SIZE]> {
        match self {
            Self::PtyMaster(end) | Self::PtySlave(end) => Some(end.termios()),
            _ => None,
        }
    }

    fn set_termios(&mut self, bytes: &[u8]) -> bool {
        match self {
            Self::PtyMaster(end) | Self::PtySlave(end) => {
                end.set_termios(bytes);
                true
            }
            _ => false,
        }
    }

    fn winsize(&self) -> Option<[u8; WINSIZE_SIZE]> {
        match self {
            Self::PtyMaster(end) | Self::PtySlave(end) => Some(end.winsize()),
            _ => None,
        }
    }

    fn set_winsize(&mut self, bytes: &[u8]) -> bool {
        match self {
            Self::PtyMaster(end) | Self::PtySlave(end) => {
                end.set_winsize(bytes);
                true
            }
            _ => false,
        }
    }

    fn pty_number(&self) -> Option<u32> {
        match self {
            Self::PtyMaster(end) => Some(end.number()),
            _ => None,
        }
    }

    fn set_pty_lock(&mut self, locked: bool) -> bool {
        match self {
            Self::PtyMaster(end) => {
                end.set_locked(locked);
                true
            }
            _ => false,
        }
    }
}

/// True for any path in the synthetic `/dev` namespace.
pub(crate) fn is_dev_path(path: &Path) -> bool {
    path == Path::new("/dev") || path.starts_with("/dev")
}

/// Classifies a normalized guest path as a synthetic device node.
pub(crate) fn classify(path: &Path) -> Option<DevNode> {
    let rest = path.strip_prefix("/dev").ok()?;
    let components: Vec<&str> = rest
        .components()
        .map(|component| match component {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    match components.as_slice() {
        [] => Some(DevNode::Root),
        ["pts"] => Some(DevNode::Pts),
        ["ptmx"] => Some(DevNode::Ptmx),
        ["null"] => Some(DevNode::Null),
        ["zero"] => Some(DevNode::Zero),
        ["random"] | ["urandom"] => Some(DevNode::Random),
        ["full"] => Some(DevNode::Full),
        ["fd"] => Some(DevNode::Fd),
        ["stdin"] => Some(DevNode::Stdin),
        ["stdout"] => Some(DevNode::Stdout),
        ["stderr"] => Some(DevNode::Stderr),
        ["anix-audio"] => Some(DevNode::Audio),
        ["pts", number] if !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()) => {
            number
                .parse::<u32>()
                .ok()
                .map(DevNode::PtsSlave)
        }
        _ => None,
    }
}

fn is_directory(node: DevNode) -> bool {
    matches!(node, DevNode::Root | DevNode::Pts)
}

fn symlink_target(node: DevNode) -> Option<PathBuf> {
    match node {
        DevNode::Fd => Some(PathBuf::from("/proc/self/fd")),
        DevNode::Stdin => Some(PathBuf::from("/proc/self/fd/0")),
        DevNode::Stdout => Some(PathBuf::from("/proc/self/fd/1")),
        DevNode::Stderr => Some(PathBuf::from("/proc/self/fd/2")),
        _ => None,
    }
}

fn inode(node: DevNode) -> u64 {
    match node {
        DevNode::Root => 0xD001,
        DevNode::Pts => 0xD002,
        DevNode::Ptmx => 0xD003,
        DevNode::Null => 0xD004,
        DevNode::Zero => 0xD005,
        DevNode::Random => 0xD006,
        DevNode::Full => 0xD007,
        DevNode::Fd => 0xD008,
        DevNode::Stdin => 0xD009,
        DevNode::Stdout => 0xD00A,
        DevNode::Stderr => 0xD00B,
        DevNode::Audio => 0xD00C,
        DevNode::PtsSlave(number) => 0xD100 + u64::from(number),
    }
}

fn rdev(node: DevNode) -> u64 {
    match node {
        DevNode::Null => 0x0103,
        DevNode::Zero => 0x0105,
        DevNode::Full => 0x0107,
        DevNode::Random => 0x0108,
        DevNode::Audio => 0x010C,
        DevNode::Ptmx => 0x0502,
        DevNode::PtsSlave(number) => 0x0880 + u64::from(number),
        _ => 0,
    }
}

pub(crate) fn metadata(node: DevNode) -> GuestMetadata {
    let (mode, size) = if is_directory(node) {
        (MODE_DIR, 0)
    } else if let Some(target) = symlink_target(node) {
        (MODE_LINK, target.as_os_str().len() as u64)
    } else {
        (MODE_CHAR, 0)
    };
    GuestMetadata {
        mode,
        size,
        inode: inode(node),
        device: DEVICE_ID,
        nlink: if is_directory(node) { 2 } else { 1 },
        uid: GUEST_UID,
        gid: GUEST_GID,
        atime: GuestTimestamp::default(),
        mtime: GuestTimestamp::default(),
        ctime: GuestTimestamp::default(),
        blocks: 0,
        blksize: 4096,
        rdev: rdev(node),
    }
}

pub(crate) fn readlink(node: DevNode) -> Option<PathBuf> {
    symlink_target(node)
}

impl Vfs {
    /// Resolves one synthetic `/dev` path, including active pts slaves.
    pub(crate) fn dev_node(&self, path: &Path) -> Option<DevNode> {
        let node = classify(path)?;
        if let DevNode::PtsSlave(number) = node {
            let state = lock(&self.dev);
            let alive = state
                .ptys
                .get(&number)
                .and_then(Weak::upgrade)
                .is_some();
            if !alive {
                return None;
            }
        }
        Some(node)
    }

    /// Directory entries for a synthetic `/dev` directory.
    pub(crate) fn dev_entries(&self, node: DevNode) -> Vec<GuestDirEntry> {
        let mut entries = Vec::new();
        match node {
            DevNode::Root => {
                for (name, node, kind) in [
                    ("anix-audio", DevNode::Audio, DT_CHR),
                    ("full", DevNode::Full, DT_CHR),
                    ("null", DevNode::Null, DT_CHR),
                    ("ptmx", DevNode::Ptmx, DT_CHR),
                    ("pts", DevNode::Pts, DT_DIR),
                    ("random", DevNode::Random, DT_CHR),
                    ("urandom", DevNode::Random, DT_CHR),
                    ("zero", DevNode::Zero, DT_CHR),
                    ("fd", DevNode::Fd, DT_LNK),
                    ("stdin", DevNode::Stdin, DT_LNK),
                    ("stdout", DevNode::Stdout, DT_LNK),
                    ("stderr", DevNode::Stderr, DT_LNK),
                ] {
                    entries.push(GuestDirEntry {
                        inode: inode(node),
                        kind,
                        name: name.as_bytes().to_vec(),
                    });
                }
            }
            DevNode::Pts => {
                let state = lock(&self.dev);
                for number in state.ptys.keys().copied() {
                    entries.push(GuestDirEntry {
                        inode: inode(DevNode::PtsSlave(number)),
                        kind: DT_CHR,
                        name: number.to_string().into_bytes(),
                    });
                }
            }
            _ => {}
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        entries
    }

    fn new_pty_master(&self) -> Result<PtyEnd, VfsError> {
        let mut state = lock(&self.dev);
        state.ptys.retain(|_, weak| weak.strong_count() > 0);
        if state.ptys.len() >= MAX_PTYS {
            return Err(VfsError::WouldBlock);
        }
        let mut number = state.next_pts;
        while state.ptys.contains_key(&number) {
            number = number.wrapping_add(1);
        }
        state.next_pts = number.wrapping_add(1);
        let pty = Arc::new(Mutex::new(PtyState {
            to_master: VecDeque::new(),
            to_slave: VecDeque::new(),
            masters: 0,
            slaves: 0,
            slave_opened: false,
            termios: initial_termios(),
            winsize: initial_winsize(),
            locked: true,
        }));
        state.ptys.insert(number, Arc::downgrade(&pty));
        Ok(PtyEnd::new(pty, true, number))
    }

    fn new_pty_slave(&self, number: u32) -> Result<PtyEnd, VfsError> {
        let state = lock(&self.dev);
        let pty = state
            .ptys
            .get(&number)
            .and_then(Weak::upgrade)
            .ok_or(VfsError::NotFound)?;
        if lock(&pty).locked {
            return Err(VfsError::Io(io::Error::from_raw_os_error(libc::EIO)));
        }
        Ok(PtyEnd::new(pty, false, number))
    }

    /// Opens a synthetic `/dev` node.
    pub(crate) fn open_dev(
        &self,
        resolved: &ResolvedPath,
        options: OpenFlags,
        flags: i32,
    ) -> Result<OpenFile, VfsError> {
        let node = self.dev_node(&resolved.guest).ok_or(VfsError::NotFound)?;
        if is_directory(node) {
            if options.writes() {
                return Err(VfsError::ReadOnlyFilesystem);
            }
            let entries = self.dev_entries(node);
            return Ok(OpenFile {
                backing: OpenBacking::SyntheticDirectory,
                guest_path: resolved.guest.clone(),
                host_path: PathBuf::new(),
                read_only: true,
                writable: false,
                status_flags: flags & super::OPEN_FILE_STATUS_MASK,
                description: self.shared().new_description(),
                shared: Arc::clone(&self.shared),
                dir_cache: Some(entries),
                dir_offset: 0,
                synthetic_metadata: Some(metadata(node)),
            });
        }
        if options.directory {
            return Err(VfsError::NotADirectory);
        }
        let device = match node {
            DevNode::Null => DeviceFile::Null,
            DevNode::Zero => DeviceFile::Zero,
            DevNode::Random => DeviceFile::Random,
            DevNode::Full => DeviceFile::Full,
            DevNode::Audio => DeviceFile::Audio,
            DevNode::Ptmx => DeviceFile::PtyMaster(self.new_pty_master()?),
            DevNode::PtsSlave(number) => DeviceFile::PtySlave(self.new_pty_slave(number)?),
            _ => return Err(VfsError::NotFound),
        };
        Ok(OpenFile {
            backing: OpenBacking::Device(device),
            guest_path: resolved.guest.clone(),
            host_path: PathBuf::new(),
            read_only: true,
            writable: options.write,
            status_flags: flags & super::OPEN_FILE_STATUS_MASK,
            description: self.shared().new_description(),
            shared: Arc::clone(&self.shared),
            dir_cache: None,
            dir_offset: 0,
            synthetic_metadata: Some(metadata(node)),
        })
    }
}

impl OpenFile {
    fn device(&self) -> Option<&DeviceFile> {
        match &self.backing {
            OpenBacking::Device(device) => Some(device),
            _ => None,
        }
    }

    fn device_mut(&mut self) -> Option<&mut DeviceFile> {
        match &mut self.backing {
            OpenBacking::Device(device) => Some(device),
            _ => None,
        }
    }

    /// Readiness bits as `(readable, writable, hangup, error)`, or `None` for
    /// ordinary files.
    pub(crate) fn device_readiness(&self) -> Option<(bool, bool, bool, bool)> {
        self.device().map(DeviceFile::readiness)
    }

    pub(crate) fn device_termios(&self) -> Option<[u8; TERMIOS_SIZE]> {
        self.device().and_then(DeviceFile::termios)
    }

    pub(crate) fn set_device_termios(&mut self, bytes: &[u8]) -> bool {
        self.device_mut()
            .is_some_and(|device| device.set_termios(bytes))
    }

    pub(crate) fn device_winsize(&self) -> Option<[u8; WINSIZE_SIZE]> {
        self.device().and_then(DeviceFile::winsize)
    }

    pub(crate) fn set_device_winsize(&mut self, bytes: &[u8]) -> bool {
        self.device_mut()
            .is_some_and(|device| device.set_winsize(bytes))
    }

    pub(crate) fn device_pty_number(&self) -> Option<u32> {
        self.device().and_then(DeviceFile::pty_number)
    }

    pub(crate) fn set_device_pty_lock(&mut self, locked: bool) -> bool {
        self.device_mut()
            .is_some_and(|device| device.set_pty_lock(locked))
    }

    #[cfg(test)]
    pub(crate) fn device_read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let device = self
            .device_mut()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::ENOTTY))?;
        device.read(buf)
    }

    #[cfg(test)]
    pub(crate) fn device_write(&mut self, data: &[u8]) -> io::Result<usize> {
        let device = self
            .device_mut()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::ENOTTY))?;
        device.write(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_image::TempDir;
    use crate::vfs::{OpenFlags, VfsError};

    fn vfs() -> (TempDir, Vfs) {
        let temp = TempDir::new("dev");
        let root = temp.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        let vfs = Vfs::new(&root).unwrap();
        (temp, vfs)
    }

    fn flags(write: bool) -> OpenFlags {
        OpenFlags {
            read: !write,
            write,
            create: false,
            exclusive: false,
            truncate: false,
            append: false,
            directory: false,
            path_only: false,
            no_follow: false,
        }
    }

    #[test]
    fn dev_paths_classify() {
        assert!(is_dev_path(Path::new("/dev")));
        assert!(is_dev_path(Path::new("/dev/null")));
        assert!(!is_dev_path(Path::new("/device")));
        assert_eq!(classify(Path::new("/dev/ptmx")), Some(DevNode::Ptmx));
        assert_eq!(classify(Path::new("/dev/pts/12")), Some(DevNode::PtsSlave(12)));
        assert_eq!(classify(Path::new("/dev/pts/x")), None);
        assert_eq!(classify(Path::new("/dev/../etc/passwd")), None);
        assert_eq!(classify(Path::new("/dev/anix-audio")), Some(DevNode::Audio));
    }

    #[test]
    fn audio_device_metadata_and_readiness() {
        let (_temp, vfs) = vfs();
        let entries = vfs.dev_entries(DevNode::Root);
        let audio = entries
            .iter()
            .find(|entry| entry.name == b"anix-audio")
            .expect("audio device entry");
        assert_eq!(audio.inode, 0xD00C);
        assert_eq!(audio.kind, DT_CHR);

        let meta = metadata(DevNode::Audio);
        assert_eq!(meta.mode, MODE_CHAR);
        assert_eq!(meta.inode, 0xD00C);
        assert_eq!(meta.rdev, 0x010C);

        let resolved = vfs.resolve(Path::new("/"), Path::new("/dev/anix-audio")).unwrap();
        let file = vfs.open_dev(&resolved, flags(false), 2).unwrap();
        assert_eq!(file.guest_path(), Path::new("/dev/anix-audio"));
        assert_eq!(
            file.device_readiness(),
            Some((false, false, false, false))
        );
    }

    #[test]
    fn null_and_zero_behave_like_devices() {
        let (_temp, vfs) = vfs();
        let resolved = vfs.resolve(Path::new("/"), Path::new("/dev/null")).unwrap();
        let mut null = vfs.open_dev(&resolved, flags(true), 2).unwrap();
        assert_eq!(null.device_write(b"abc").unwrap(), 3);
        let mut buf = [0xAAu8; 4];
        assert_eq!(null.device_read(&mut buf).unwrap(), 0);
        assert_eq!(buf, [0xAA; 4]);

        let resolved = vfs.resolve(Path::new("/"), Path::new("/dev/zero")).unwrap();
        let mut zero = vfs.open_dev(&resolved, flags(false), 0).unwrap();
        assert_eq!(zero.device_read(&mut buf).unwrap(), 4);
        assert_eq!(buf, [0; 4]);
    }

    #[test]
    fn pty_master_slave_round_trip_and_eof() {
        let (_temp, vfs) = vfs();
        let master_path = vfs.resolve(Path::new("/"), Path::new("/dev/ptmx")).unwrap();
        let mut master = vfs.open_dev(&master_path, flags(true), 2).unwrap();
        let mut early = [0u8; 4];
        assert_eq!(
            master.device_read(&mut early).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(master.set_device_pty_lock(false));
        let number = master.device_pty_number().expect("pty number");
        let slave_path = format!("/dev/pts/{number}");
        let resolved = vfs.resolve(Path::new("/"), Path::new(&slave_path)).unwrap();
        let mut slave = vfs.open_dev(&resolved, flags(true), 2).unwrap();

        assert_eq!(slave.device_write(b"\x02\n").unwrap(), 2);
        let mut buf = [0u8; 8];
        assert_eq!(master.device_read(&mut buf).unwrap(), 2);
        assert_eq!(&buf[..2], b"\x02\n");

        assert_eq!(master.device_write(b"hi\n").unwrap(), 3);
        assert_eq!(slave.device_read(&mut buf).unwrap(), 3);
        assert_eq!(&buf[..3], b"hi\n");

        drop(slave);
        assert_eq!(master.device_read(&mut buf).unwrap(), 0);
    }

    #[test]
    fn pty_termios_and_winsize_are_shared() {
        let (_temp, vfs) = vfs();
        let master_path = vfs.resolve(Path::new("/"), Path::new("/dev/ptmx")).unwrap();
        let mut master = vfs.open_dev(&master_path, flags(true), 2).unwrap();
        assert!(master.set_device_pty_lock(false));
        let number = master.device_pty_number().unwrap();
        let slave_path = format!("/dev/pts/{number}");
        let resolved = vfs.resolve(Path::new("/"), Path::new(&slave_path)).unwrap();
        let mut slave = vfs.open_dev(&resolved, flags(true), 2).unwrap();

        let mut termios = [0u8; TERMIOS_SIZE];
        termios[8..12].copy_from_slice(&0x8bfu32.to_le_bytes());
        assert!(slave.set_device_termios(&termios));
        assert_eq!(master.device_termios().unwrap(), termios);

        let winsize = [40, 0, 132, 0, 0, 0, 0, 0];
        assert!(master.set_device_winsize(&winsize));
        assert_eq!(slave.device_winsize().unwrap(), winsize);
    }

    #[test]
    fn closed_pty_path_is_not_found() {
        let (_temp, vfs) = vfs();
        let master_path = vfs.resolve(Path::new("/"), Path::new("/dev/ptmx")).unwrap();
        let mut master = vfs.open_dev(&master_path, flags(true), 2).unwrap();
        assert!(master.set_device_pty_lock(false));
        let number = master.device_pty_number().unwrap();
        drop(master);
        assert!(matches!(
            vfs.resolve(Path::new("/"), Path::new(&format!("/dev/pts/{number}"))),
            Err(VfsError::NotFound)
        ));
    }
    #[test]
    fn locked_pty_slave_requires_unlock() {
        let (_temp, vfs) = vfs();
        let master_path = vfs.resolve(Path::new("/"), Path::new("/dev/ptmx")).unwrap();
        let mut master = vfs.open_dev(&master_path, flags(true), 2).unwrap();
        let number = master.device_pty_number().unwrap();
        let slave_path = format!("/dev/pts/{number}");
        let resolved = vfs.resolve(Path::new("/"), Path::new(&slave_path)).unwrap();
        let err = vfs.open_dev(&resolved, flags(true), 2).unwrap_err();
        assert_eq!(err.errno(), crate::syscall::errno::EIO);
        assert!(master.set_device_pty_lock(false));
        assert!(vfs.open_dev(&resolved, flags(true), 2).is_ok());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn path_only_open_does_not_require_directory_read_access() {
        use std::os::unix::fs::PermissionsExt;
        let (temp, vfs) = vfs();
        let secret = temp.path().join("root/secret");
        std::fs::create_dir(&secret).unwrap();
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0)).unwrap();
        let file = vfs
            .open(Path::new("/"), Path::new("/secret"), 0o10000000 | 0o400000)
            .unwrap();
        assert!(file.is_directory().unwrap());
        assert_eq!(file.metadata().unwrap().mode & 0o170000, 0o040000);
        drop(file);
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

}
