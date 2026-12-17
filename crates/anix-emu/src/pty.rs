//! PTY bridge.
//!
//! [`open_pty`] creates a pseudo-terminal pair for the native terminal and
//! guest terminal applications described by `docs/ios-rescope-plan.md`
//! ("Host bridges for ... PTYs"). The master and slave ends implement
//! [`Read`] and [`Write`], so the runtime can attach one end to a guest
//! terminal device and the other to the host terminal surface.
//!
//! The `unsafe` calls are confined to [`open_pty`]. Each one documents the
//! libc invariant it relies on.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::FromRawFd;

/// A failed PTY operation.
#[derive(Debug)]
pub enum PtyError {
    /// The host does not provide pseudo-terminals.
    Unavailable(&'static str),
    /// The host rejected the operation.
    Io(io::Error),
}

impl std::fmt::Display for PtyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(reason) => write!(f, "pty unavailable: {reason}"),
            Self::Io(err) => write!(f, "pty error: {err}"),
        }
    }
}

impl std::error::Error for PtyError {}

impl From<io::Error> for PtyError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// A pseudo-terminal pair.
#[derive(Debug)]
pub struct PtyPair {
    /// The master end, owned by the host terminal surface.
    pub master: PtyMaster,
    /// The slave end, exposed to the guest as a terminal device.
    pub slave: PtySlave,
}

/// Master end of a PTY.
#[derive(Debug)]
pub struct PtyMaster(File);

/// Slave end of a PTY.
#[derive(Debug)]
pub struct PtySlave(File);

impl PtyMaster {
    /// Duplicates the master handle.
    pub fn try_clone(&self) -> io::Result<Self> {
        self.0.try_clone().map(Self)
    }
}

impl PtySlave {
    /// Duplicates the slave handle.
    pub fn try_clone(&self) -> io::Result<Self> {
        self.0.try_clone().map(Self)
    }
}

impl Read for PtyMaster {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for PtyMaster {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl Read for PtySlave {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for PtySlave {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// Opens a pseudo-terminal pair.
pub fn open_pty() -> Result<PtyPair, PtyError> {
    // SAFETY: posix_openpt creates a new file descriptor owned by the caller,
    // or returns -1. O_RDWR and O_NOCTTY are valid flags for it.
    let master_fd = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY) };
    if master_fd < 0 {
        return Err(PtyError::Io(io::Error::last_os_error()));
    }
    // SAFETY: master_fd is an open descriptor and File takes ownership of it
    // exactly once; it stays open for the calls below.
    let master = unsafe { File::from_raw_fd(master_fd) };

    // SAFETY: master_fd is a live descriptor referring to the pty master.
    if unsafe { libc::grantpt(master_fd) } != 0 {
        return Err(PtyError::Io(io::Error::last_os_error()));
    }
    // SAFETY: same descriptor, unlocked exactly once.
    if unsafe { libc::unlockpt(master_fd) } != 0 {
        return Err(PtyError::Io(io::Error::last_os_error()));
    }
    // SAFETY: ptsname returns a pointer to a libc-owned NUL-terminated string
    // for this master; it is copied immediately and ptsname is not reentrant,
    // so no other thread may race a second call while this one runs.
    let name_ptr = unsafe { libc::ptsname(master_fd) };
    if name_ptr.is_null() {
        return Err(PtyError::Unavailable("ptsname returned no slave path"));
    }
    // SAFETY: name_ptr is non-null and NUL-terminated as required by ptsname.
    let name = unsafe { std::ffi::CStr::from_ptr(name_ptr) }
        .to_str()
        .map_err(|_| PtyError::Unavailable("slave path is not UTF-8"))?
        .to_owned();

    let slave = OpenOptions::new().read(true).write(true).open(&name)?;
    Ok(PtyPair {
        master: PtyMaster(master),
        slave: PtySlave(slave),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_read_write<T: Read + Write>(_: &T) {}

    #[test]
    fn pty_round_trip() {
        let mut pair = match open_pty() {
            Ok(pair) => pair,
            Err(err) => {
                eprintln!("skipping pty test: {err}");
                return;
            }
        };
        assert_read_write(&pair.master);
        assert_read_write(&pair.slave);

        pair.master.write_all(b"ping\n").expect("write to pty");
        let mut buf = [0u8; 5];
        pair.slave.read_exact(&mut buf).expect("read from pty");
        assert_eq!(&buf, b"ping\n");
    }
}
