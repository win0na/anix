//! Synthetic guest `/proc`.
//!
//! Nothing here reads the host `/proc`. Every entry is built from the
//! snapshot of guest process state that the syscall layer records in the VFS
//! before dispatch, so `/proc` is an isolated, deterministic view of the
//! emulated process tree.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::{
    GuestDirEntry, GuestMetadata, GuestTimestamp, DT_DIR, DT_LNK, DT_REG, GUEST_GID, GUEST_UID,
};
use crate::memory::{MAX_MAPPED_PAGES, PAGE_SIZE};

/// Device number reported for every synthesized proc entry.
const PROC_DEVICE: u64 = 0x5052_4f43; // "PROC"
const MODE_DIR: u32 = 0o040555;
const MODE_FILE: u32 = 0o100444;
const MODE_LINK: u32 = 0o120777;

/// Where a guest descriptor points in `/proc/<pid>/fd/<n>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProcFdTarget {
    /// A descriptor backed by the guest VFS; the target is an absolute guest
    /// path.
    Path(PathBuf),
    /// A descriptor without a guest path, synthesized as a Linux-style
    /// pseudo name such as `pipe:[3]`.
    Pseudo(String),
}

impl ProcFdTarget {
    fn as_path(&self) -> PathBuf {
        match self {
            Self::Path(path) => path.clone(),
            Self::Pseudo(target) => PathBuf::from(target),
        }
    }
}

/// Snapshot of one guest process for the synthetic `/proc` entries.
#[derive(Clone, Debug)]
pub(crate) struct ProcSnapshot {
    pub pid: u32,
    pub ppid: u32,
    pub pgrp: u32,
    pub session: u32,
    pub umask: u32,
    pub comm: Vec<u8>,
    pub exe: PathBuf,
    pub cwd: PathBuf,
    pub argv: Vec<Vec<u8>>,
    pub env: Vec<Vec<u8>>,
    pub fds: BTreeMap<i32, ProcFdTarget>,
    pub maps: String,
    pub threads: usize,
}

impl Default for ProcSnapshot {
    fn default() -> Self {
        Self {
            pid: 1,
            ppid: 0,
            pgrp: 1,
            session: 1,
            umask: 0o022,
            comm: b"anix".to_vec(),
            exe: PathBuf::from("/bin/anix"),
            cwd: PathBuf::from("/"),
            argv: Vec::new(),
            env: Vec::new(),
            fds: BTreeMap::new(),
            maps: String::new(),
            threads: 1,
        }
    }
}

/// Guest-wide values shown by the synthetic global `/proc` files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProcSystem {
    pub mem_total_bytes: u64,
    pub mem_free_bytes: u64,
    pub mem_available_bytes: u64,
    pub uptime_secs: u64,
    pub boot_epoch_secs: u64,
    pub processes: u32,
}

impl Default for ProcSystem {
    fn default() -> Self {
        let total = (MAX_MAPPED_PAGES as u64).saturating_mul(PAGE_SIZE);
        Self {
            mem_total_bytes: total,
            mem_free_bytes: total,
            mem_available_bytes: total,
            uptime_secs: 0,
            boot_epoch_secs: 0,
            processes: 1,
        }
    }
}

/// One entry in the guest-visible `/proc/mounts` table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProcMount {
    pub guest: PathBuf,
    pub read_only: bool,
}

/// Synthetic `/proc` entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProcNode {
    Root,
    SelfLink,
    Stat,
    CpuInfo,
    MemInfo,
    Mounts,
    PidDir(u32),
    Cmdline(u32),
    Comm(u32),
    Exe(u32),
    Cwd(u32),
    RootLink(u32),
    FdDir(u32),
    Fd(u32, i32),
    Maps(u32),
    Status(u32),
    Environ(u32),
}

impl ProcNode {
    pub(crate) fn is_directory(&self) -> bool {
        matches!(self, Self::Root | Self::PidDir(_) | Self::FdDir(_))
    }

    pub(crate) fn is_symlink(&self) -> bool {
        matches!(
            self,
            Self::SelfLink | Self::Exe(_) | Self::Cwd(_) | Self::RootLink(_) | Self::Fd(_, _)
        )
    }

    pub(crate) fn is_file(&self) -> bool {
        matches!(
            self,
            Self::Stat
                | Self::CpuInfo
                | Self::MemInfo
                | Self::Mounts
                | Self::Cmdline(_)
                | Self::Comm(_)
                | Self::Maps(_)
                | Self::Status(_)
                | Self::Environ(_)
        )
    }

    fn inode(&self) -> u64 {
        let node_offset = |node: &ProcNode| -> u64 {
            match node {
                ProcNode::Cmdline(_) => 1,
                ProcNode::Comm(_) => 2,
                ProcNode::Exe(_) => 3,
                ProcNode::Cwd(_) => 4,
                ProcNode::FdDir(_) => 5,
                ProcNode::Maps(_) => 6,
                ProcNode::Status(_) => 7,
                ProcNode::Environ(_) => 8,
                ProcNode::RootLink(_) => 9,
                _ => 0,
            }
        };
        match self {
            Self::Root => 1,
            Self::SelfLink => 2,
            Self::Stat => 3,
            Self::CpuInfo => 4,
            Self::MemInfo => 5,
            Self::Mounts => 6,
            Self::PidDir(pid) => 0x1000 + u64::from(*pid) * 0x100,
            Self::FdDir(pid) => 0x1000 + u64::from(*pid) * 0x100 + 0x50,
            Self::Fd(pid, fd) => {
                0x1000 + u64::from(*pid) * 0x100 + 0x80 + u64::from((*fd).max(0) as u32)
            }
            other => {
                let pid = match other {
                    Self::Cmdline(pid)
                    | Self::Comm(pid)
                    | Self::Exe(pid)
                    | Self::Cwd(pid)
                    | Self::RootLink(pid)
                    | Self::Maps(pid)
                    | Self::Status(pid)
                    | Self::Environ(pid) => *pid,
                    _ => 0,
                };
                0x1000 + u64::from(pid) * 0x100 + node_offset(other)
            }
        }
    }
}

/// The VFS's synthetic proc state, keyed by guest pid.
#[derive(Debug, Default)]
pub(crate) struct ProcState {
    processes: BTreeMap<u32, ProcSnapshot>,
    current: Option<u32>,
    system: ProcSystem,
    mounts: Vec<ProcMount>,
}

impl ProcState {
    /// Records or replaces one process snapshot.
    pub(crate) fn update(&mut self, snapshot: ProcSnapshot) {
        self.processes.insert(snapshot.pid, snapshot);
    }

    /// Replaces the mutable maps text of one process.
    pub(crate) fn update_maps(&mut self, pid: u32, maps: String) {
        if let Some(process) = self.processes.get_mut(&pid) {
            process.maps = maps;
        }
    }

    /// Forgets a process that the kernel has reaped.
    pub(crate) fn remove(&mut self, pid: u32) {
        self.processes.remove(&pid);
        if self.current == Some(pid) {
            self.current = None;
        }
    }

    /// Sets which process `/proc/self` names.
    pub(crate) fn set_current(&mut self, pid: u32) {
        self.current = Some(pid);
    }

    /// Updates the guest-wide values shown by `/proc/stat` and `/proc/meminfo`.
    pub(crate) fn update_system(&mut self, system: ProcSystem) {
        self.system = system;
    }

    /// Replaces the guest mount table shown by `/proc/mounts`.
    pub(crate) fn set_mounts(&mut self, mut mounts: Vec<ProcMount>) {
        mounts.sort_by(|a, b| a.guest.cmp(&b.guest));
        self.mounts = mounts;
    }

    fn entry(&self, pid: u32) -> Option<&ProcSnapshot> {
        self.processes.get(&pid)
    }

    fn parse_pid(component: &std::ffi::OsStr) -> Option<u32> {
        let text = component.to_str()?;
        if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        text.parse().ok()
    }

    /// Looks up a normalized absolute guest path under `/proc`.
    pub(crate) fn node(&self, guest: &Path) -> Option<ProcNode> {
        let relative = guest.strip_prefix(Path::new("/proc")).ok()?;
        let components: Vec<&std::ffi::OsStr> =
            relative.components().map(|component| component.as_os_str()).collect();
        match components.as_slice() {
            [] => Some(ProcNode::Root),
            [name] if *name == "stat" => Some(ProcNode::Stat),
            [name] if *name == "cpuinfo" => Some(ProcNode::CpuInfo),
            [name] if *name == "meminfo" => Some(ProcNode::MemInfo),
            [name] if *name == "mounts" => Some(ProcNode::Mounts),
            [name] if *name == "self" => {
                let pid = self.current?;
                self.entry(pid)?;
                Some(ProcNode::SelfLink)
            }
            [name] if *name == "thread-self" => {
                let pid = self.current?;
                self.entry(pid)?;
                Some(ProcNode::SelfLink)
            }
            [pid] => {
                let pid = Self::parse_pid(pid)?;
                self.entry(pid)?;
                Some(ProcNode::PidDir(pid))
            }
            [pid, name] => {
                let pid = Self::parse_pid(pid)?;
                self.entry(pid)?;
                match name.to_str()? {
                    "cmdline" => Some(ProcNode::Cmdline(pid)),
                    "comm" => Some(ProcNode::Comm(pid)),
                    "cwd" => Some(ProcNode::Cwd(pid)),
                    "environ" => Some(ProcNode::Environ(pid)),
                    "exe" => Some(ProcNode::Exe(pid)),
                    "fd" => Some(ProcNode::FdDir(pid)),
                    "maps" => Some(ProcNode::Maps(pid)),
                    "root" => Some(ProcNode::RootLink(pid)),
                    "status" => Some(ProcNode::Status(pid)),
                    _ => None,
                }
            }
            [pid, name, fd] if *name == "fd" => {
                let pid = Self::parse_pid(pid)?;
                let entry = self.entry(pid)?;
                let fd = Self::parse_fd(fd)?;
                entry.fds.contains_key(&fd).then_some(ProcNode::Fd(pid, fd))
            }
            _ => None,
        }
    }

    fn parse_fd(component: &std::ffi::OsStr) -> Option<i32> {
        let text = component.to_str()?;
        if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        text.parse::<i32>().ok().filter(|fd| *fd >= 0)
    }

    /// Reads a synthetic symlink target.
    pub(crate) fn readlink(&self, node: &ProcNode) -> Option<PathBuf> {
        match node {
            ProcNode::SelfLink => Some(PathBuf::from(self.current?.to_string())),
            ProcNode::Exe(pid) => Some(self.entry(*pid)?.exe.clone()),
            ProcNode::Cwd(pid) => Some(self.entry(*pid)?.cwd.clone()),
            ProcNode::RootLink(_) => Some(PathBuf::from("/")),
            ProcNode::Fd(pid, fd) => self.entry(*pid)?.fds.get(fd).map(ProcFdTarget::as_path),
            _ => None,
        }
    }

    /// Synthesized contents of a proc file.
    pub(crate) fn contents(&self, node: &ProcNode) -> Option<Vec<u8>> {
        match node {
            ProcNode::Stat => Some(self.stat_text().into_bytes()),
            ProcNode::CpuInfo => Some(CPUINFO_TEXT.as_bytes().to_vec()),
            ProcNode::MemInfo => Some(self.meminfo_text().into_bytes()),
            ProcNode::Mounts => Some(self.mounts_text().into_bytes()),
            ProcNode::Cmdline(pid) => {
                let entry = self.entry(*pid)?;
                let mut out = Vec::new();
                for arg in &entry.argv {
                    out.extend_from_slice(arg);
                    out.push(0);
                }
                Some(out)
            }
            ProcNode::Comm(pid) => {
                let entry = self.entry(*pid)?;
                let comm = entry
                    .comm
                    .split(|byte| *byte == 0)
                    .next()
                    .unwrap_or_default();
                let mut out = comm.to_vec();
                out.push(b'\n');
                Some(out)
            }
            ProcNode::Status(pid) => {
                let entry = self.entry(*pid)?;
                let comm = entry
                    .comm
                    .split(|byte| *byte == 0)
                    .next()
                    .unwrap_or_default();
                let state = "R (running)";
                let status = format!(
                    "Name:\t{}\nUmask:\t0{:03o}\nState:\t{state}\nTgid:\t{}\nNgid:\t0\nPid:\t{}\nPPid:\t{}\nTracerPid:\t0\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\nGid:\t{gid}\t{gid}\t{gid}\t{gid}\nFDSize:\t{}\nGroups:\t{gid}\nNStgid:\t{}\nNSpid:\t{}\nNSpgid:\t{}\nNSsid:\t{}\nVmPeak:\t0 kB\nVmSize:\t0 kB\nVmLck:\t0 kB\nVmPin:\t0 kB\nVmHWM:\t0 kB\nVmRSS:\t0 kB\nRssAnon:\t0 kB\nRssFile:\t0 kB\nRssShmem:\t0 kB\nVmData:\t0 kB\nVmStk:\t0 kB\nVmExe:\t0 kB\nVmLib:\t0 kB\nVmPTE:\t0 kB\nVmSwap:\t0 kB\nHugetlbPages:\t0 kB\nThreads:\t{}\nSigQ:\t0/0\nSigPnd:\t0000000000000000\nShdPnd:\t0000000000000000\nSigBlk:\t0000000000000000\nSigIgn:\t0000000000000000\nSigCgt:\t0000000000000000\nCapInh:\t0000000000000000\nCapPrm:\t0000000000000000\nCapEff:\t0000000000000000\nCapBnd:\t0000000000000000\nCapAmb:\t0000000000000000\nNoNewPrivs:\t0\nSeccomp:\t0\nSpeculation_Store_Bypass:\tthread vulnerable\nCpus_allowed:\t1\nCpus_allowed_list:\t0\nMems_allowed:\t1\nMems_allowed_list:\t0\nvoluntary_ctxt_switches:\t0\nnonvoluntary_ctxt_switches:\t0\n",
                    String::from_utf8_lossy(comm),
                    entry.umask & 0o777,
                    entry.pid,
                    entry.pid,
                    entry.ppid,
                    entry.fds.len(),
                    entry.pid,
                    entry.pid,
                    entry.pgrp,
                    entry.session,
                    entry.threads,
                    uid = GUEST_UID,
                    gid = GUEST_GID,
                );
                Some(status.into_bytes())
            }
            ProcNode::Maps(pid) => self.entry(*pid).map(|entry| entry.maps.as_bytes().to_vec()),
            ProcNode::Environ(pid) => {
                let entry = self.entry(*pid)?;
                let mut out = Vec::new();
                for var in &entry.env {
                    out.extend_from_slice(var);
                    out.push(0);
                }
                Some(out)
            }
            _ => None,
        }
    }

    fn stat_text(&self) -> String {
        let system = &self.system;
        format!(
            "cpu  0 0 0 0 0 0 0 0 0 0\ncpu0 0 0 0 0 0 0 0 0 0 0\nintr 0\nctxt 0\nbtime {}\nprocesses {}\nprocs_running 1\nprocs_blocked 0\nsoftirq 0 0 0 0 0 0 0 0 0 0\n",
            system.boot_epoch_secs, system.processes
        )
    }

    fn meminfo_text(&self) -> String {
        let total = self.system.mem_total_bytes / 1024;
        let free = self.system.mem_free_bytes / 1024;
        let available = self.system.mem_available_bytes / 1024;
        format!(
            "MemTotal:       {total:8} kB\nMemFree:        {free:8} kB\nMemAvailable:   {available:8} kB\nBuffers:               0 kB\nCached:                0 kB\nSwapCached:            0 kB\nActive:                0 kB\nInactive:              0 kB\nSwapTotal:             0 kB\nSwapFree:              0 kB\n"
        )
    }

    fn mounts_text(&self) -> String {
        let mut out = String::new();
        for mount in &self.mounts {
            if mount.guest == Path::new("/proc") || mount.guest.starts_with(Path::new("/proc")) {
                continue;
            }
            let guest = escape_mount_field(&mount.guest.to_string_lossy());
            let (source, fs_type) = if mount.guest == Path::new("/") {
                ("rootfs", "rootfs")
            } else {
                ("anix", "anix")
            };
            let options = if mount.read_only { "ro" } else { "rw" };
            out.push_str(&format!("{source} {guest} {fs_type} {options} 0 0\n"));
        }
        out.push_str("proc /proc proc ro 0 0\n");
        out
    }

    /// Metadata for a proc node, including symlink size.
    pub(crate) fn metadata(&self, node: &ProcNode) -> Option<GuestMetadata> {
        let (mode, size) = if node.is_directory() {
            (MODE_DIR, 0)
        } else if node.is_file() {
            (MODE_FILE, self.contents(node)?.len() as u64)
        } else if node.is_symlink() {
            (MODE_LINK, self.readlink(node)?.as_os_str().len() as u64)
        } else {
            return None;
        };
        Some(GuestMetadata {
            mode,
            size,
            inode: node.inode(),
            device: PROC_DEVICE,
            nlink: if node.is_directory() { 2 } else { 1 },
            uid: GUEST_UID,
            gid: GUEST_GID,
            atime: GuestTimestamp::default(),
            mtime: GuestTimestamp::default(),
            ctime: GuestTimestamp::default(),
            blocks: 0,
            blksize: 4096,
            rdev: 0,
        })
    }

    /// Directory entries for a proc directory node.
    pub(crate) fn entries(&self, node: &ProcNode) -> Option<Vec<GuestDirEntry>> {
        let mut entries = Vec::new();
        match node {
            ProcNode::Root => {
                entries.push(GuestDirEntry {
                    inode: ProcNode::SelfLink.inode(),
                    kind: DT_LNK,
                    name: b"self".to_vec(),
                });
                entries.push(GuestDirEntry {
                    inode: ProcNode::SelfLink.inode(),
                    kind: DT_LNK,
                    name: b"thread-self".to_vec(),
                });
                for (name, node, kind) in [
                    ("cpuinfo", ProcNode::CpuInfo, DT_REG),
                    ("meminfo", ProcNode::MemInfo, DT_REG),
                    ("mounts", ProcNode::Mounts, DT_REG),
                    ("stat", ProcNode::Stat, DT_REG),
                ] {
                    entries.push(GuestDirEntry {
                        inode: node.inode(),
                        kind,
                        name: name.as_bytes().to_vec(),
                    });
                }
                for pid in self.processes.keys() {
                    entries.push(GuestDirEntry {
                        inode: ProcNode::PidDir(*pid).inode(),
                        kind: DT_DIR,
                        name: pid.to_string().into_bytes(),
                    });
                }
            }
            ProcNode::PidDir(pid) => {
                let children = [
                    ("cmdline", ProcNode::Cmdline(*pid), DT_REG),
                    ("comm", ProcNode::Comm(*pid), DT_REG),
                    ("cwd", ProcNode::Cwd(*pid), DT_LNK),
                    ("environ", ProcNode::Environ(*pid), DT_REG),
                    ("exe", ProcNode::Exe(*pid), DT_LNK),
                    ("fd", ProcNode::FdDir(*pid), DT_DIR),
                    ("maps", ProcNode::Maps(*pid), DT_REG),
                    ("root", ProcNode::RootLink(*pid), DT_LNK),
                    ("status", ProcNode::Status(*pid), DT_REG),
                ];
                for (name, node, kind) in children {
                    entries.push(GuestDirEntry {
                        inode: node.inode(),
                        kind,
                        name: name.as_bytes().to_vec(),
                    });
                }
            }
            ProcNode::FdDir(pid) => {
                let entry = self.entry(*pid)?;
                for fd in entry.fds.keys() {
                    entries.push(GuestDirEntry {
                        inode: ProcNode::Fd(*pid, *fd).inode(),
                        kind: DT_LNK,
                        name: fd.to_string().into_bytes(),
                    });
                }
            }
            _ => return None,
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Some(entries)
    }
}

const CPUINFO_TEXT: &str = "processor\t: 0\nBogoMIPS\t: 100.00\nFeatures\t: fp asimd\nCPU implementer\t: 0x41\nCPU architecture: 8\nCPU variant\t: 0x0\nCPU part\t: 0xd0c\nCPU revision\t: 1\n\nHardware\t: anix aarch64\n";

fn escape_mount_field(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            ' ' => out.push_str("\\040"),
            '\t' => out.push_str("\\011"),
            '\n' => out.push_str("\\012"),
            '\\' => out.push_str("\\134"),
            _ => out.push(ch),
        }
    }
    out
}

/// Returns true for `/proc` and anything under it.
pub(crate) fn is_proc_path(path: &Path) -> bool {
    path == Path::new("/proc") || path.starts_with(Path::new("/proc"))
}
