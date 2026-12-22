//! AF_UNIX syscall glue.
//!
//! [`decode_unix_sockaddr`] reads a guest `sockaddr_un`; filesystem paths are
//! resolved through the VFS before use, exactly like file paths, so `..`
//! escapes and symlinks out of the guest root are rejected. The remaining
//! methods translate `bind`, `listen`, `accept`, `connect`, `getsockname`,
//! `getpeername`, `sendto`, `recvfrom` and `shutdown` onto
//! [`crate::unix::UnixSocket`].

use std::net::Shutdown;
use std::path::Path;

use crate::host::Host;
use crate::process::{FileDescriptor, Process, FD_CLOEXEC};
use crate::unix::{UnixKind, UnixName, UnixSocket};

use super::sockets::{
    AF_UNIX, MSG_PEEK, MSG_TRUNC, SOCK_CLOEXEC, SOCK_DGRAM, SOCK_NONBLOCK, SOCK_STREAM,
};
use super::{bytes_to_path, errno, io_errno, path_bytes, Kernel, MAX_IO_LEN};

/// Longest `sockaddr_un`: 2 bytes of family plus 108 bytes of path.
const SOCKADDR_UN_MAX: i32 = 110;

/// A decoded `sockaddr_un`.
enum RawUnix {
    /// Filesystem path, not yet resolved by the VFS.
    Path(std::path::PathBuf),
    /// Abstract namespace name: the bytes after the leading NUL.
    Abstract(Vec<u8>),
    /// No path (address length 2).
    Unnamed,
}

impl<H: Host> Kernel<H> {
    /// `socket(AF_UNIX, type, protocol)`.
    pub(super) fn sys_socket_unix(
        &mut self,
        process: &mut Process,
        kind: i32,
        protocol: i32,
    ) -> i64 {
        let socket_type = kind & !(SOCK_NONBLOCK | SOCK_CLOEXEC);
        if protocol != 0 {
            return -(errno::EPROTONOSUPPORT) as i64;
        }
        let unix_kind = match socket_type {
            SOCK_STREAM => UnixKind::Stream,
            SOCK_DGRAM => UnixKind::Datagram,
            _ => return -(errno::ESOCKTNOSUPPORT) as i64,
        };
        let fd = match process
            .fds
            .insert(FileDescriptor::Unix(UnixSocket::new(unix_kind)))
        {
            Ok(fd) => fd,
            Err(err) => return -(err.errno()) as i64,
        };
        if kind & SOCK_CLOEXEC != 0 {
            let _ = process.fds.set_flags(fd, FD_CLOEXEC);
        }
        fd as i64
    }

    /// `bind` on a unix socket.
    pub(super) fn unix_bind(
        &mut self,
        process: &mut Process,
        socket: UnixSocket,
        addr: u64,
        addrlen: i32,
    ) -> i64 {
        let name = match self.unix_name(process, addr, addrlen, true) {
            Ok(name) => name,
            Err(errno) => return -(errno) as i64,
        };
        match socket.bind(name, &self.unix) {
            Ok(()) => 0,
            Err(err) => -(io_errno(&err)) as i64,
        }
    }

    /// `listen` on a unix socket.
    pub(super) fn unix_listen(&mut self, socket: UnixSocket, backlog: i32) -> i64 {
        match socket.listen(backlog) {
            Ok(()) => 0,
            Err(err) => -(io_errno(&err)) as i64,
        }
    }

    /// `accept`/`accept4` on a unix socket.
    pub(super) fn unix_accept(
        &mut self,
        process: &mut Process,
        socket: UnixSocket,
        addr: u64,
        addrlen: u64,
        flags: i32,
    ) -> i64 {
        if flags & !(SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
            return -(errno::EINVAL) as i64;
        }
        let accepted = match socket.accept() {
            Ok(accepted) => accepted,
            Err(err) => return -(io_errno(&err)) as i64,
        };
        let new_fd = match process
            .fds
            .insert(FileDescriptor::Unix(accepted.clone()))
        {
            Ok(fd) => fd,
            Err(err) => return -(err.errno()) as i64,
        };
        if addr != 0 {
            if let Err(errno) =
                write_unix_sockaddr(process, addr, addrlen, accepted.peer_name().as_ref())
            {
                process.fds.close(new_fd);
                return -(errno) as i64;
            }
        }
        if flags & SOCK_CLOEXEC != 0 {
            let _ = process.fds.set_flags(new_fd, FD_CLOEXEC);
        }
        new_fd as i64
    }

    /// `connect` on a unix socket.
    pub(super) fn unix_connect(
        &mut self,
        process: &mut Process,
        socket: UnixSocket,
        addr: u64,
        addrlen: i32,
    ) -> i64 {
        let name = match self.unix_name(process, addr, addrlen, false) {
            Ok(name) => name,
            Err(errno) => return -(errno) as i64,
        };
        match socket.connect(name, &self.unix) {
            Ok(()) => 0,
            Err(err) => -(io_errno(&err)) as i64,
        }
    }

    /// `getsockname` on a unix socket.
    pub(super) fn unix_getsockname(
        &mut self,
        process: &mut Process,
        socket: UnixSocket,
        addr: u64,
        addrlen: u64,
    ) -> i64 {
        match write_unix_sockaddr(process, addr, addrlen, socket.local_name().as_ref()) {
            Ok(()) => 0,
            Err(errno) => -(errno) as i64,
        }
    }

    /// `getpeername` on a unix socket.
    pub(super) fn unix_getpeername(
        &mut self,
        process: &mut Process,
        socket: UnixSocket,
        addr: u64,
        addrlen: u64,
    ) -> i64 {
        match socket.peer_name() {
            Some(name) => match write_unix_sockaddr(process, addr, addrlen, Some(&name)) {
                Ok(()) => 0,
                Err(errno) => -(errno) as i64,
            },
            None => -(errno::ENOTCONN) as i64,
        }
    }

    /// `sendto` on a unix socket.
    pub(super) fn unix_sendto(
        &mut self,
        process: &mut Process,
        socket: UnixSocket,
        buffer: u64,
        len: u64,
        addr: u64,
        addrlen: i32,
    ) -> i64 {
        if len > MAX_IO_LEN {
            return -(errno::EINVAL) as i64;
        }
        let mut data = vec![0u8; len as usize];
        if process.memory.read(buffer, &mut data).is_err() {
            return -(errno::EFAULT) as i64;
        }
        let target = if addr != 0 {
            match self.unix_name(process, addr, addrlen, false) {
                Ok(name) => Some(name),
                Err(errno) => return -(errno) as i64,
            }
        } else {
            None
        };
        match socket.send_to(&data, target, &self.unix) {
            Ok(written) => written as i64,
            Err(err) => -(io_errno(&err)) as i64,
        }
    }

    /// `recvfrom` on a unix socket.
    pub(super) fn unix_recvfrom(
        &mut self,
        process: &mut Process,
        socket: UnixSocket,
        buffer: u64,
        len: u64,
        flags: i32,
        addr: u64,
        addrlen: u64,
    ) -> i64 {
        if len > MAX_IO_LEN {
            return -(errno::EINVAL) as i64;
        }
        let mut data = vec![0u8; len as usize];
        let (read, full_len, sender) =
            match socket.recv_from_full(&mut data, flags & MSG_PEEK != 0) {
                Ok(result) => result,
                Err(err) => return -(io_errno(&err)) as i64,
            };
        if process.memory.write(buffer, &data[..read]).is_err() {
            return -(errno::EFAULT) as i64;
        }
        if addr != 0 {
            if let Err(errno) = write_unix_sockaddr(process, addr, addrlen, sender.as_ref()) {
                return -(errno) as i64;
            }
        }
        let result = if flags & MSG_TRUNC != 0 && socket.kind() == UnixKind::Datagram {
            full_len
        } else {
            read
        };
        result as i64
    }

    /// `shutdown` on a unix socket.
    pub(super) fn unix_shutdown(&mut self, socket: UnixSocket, how: i32) -> i64 {
        let how = match how {
            0 => Shutdown::Read,
            1 => Shutdown::Write,
            2 => Shutdown::Both,
            _ => return -(errno::EINVAL) as i64,
        };
        match socket.shutdown(how) {
            Ok(()) => 0,
            Err(err) => -(io_errno(&err)) as i64,
        }
    }

    /// Decodes and resolves a guest `sockaddr_un`.
    ///
    /// Filesystem paths go through [`crate::vfs::Vfs::resolve`] from the guest
    /// root, so an escape is rejected with the VFS errno. `for_bind` also
    /// rejects a read-only mount with `EROFS`.
    pub(super) fn unix_name(
        &self,
        process: &Process,
        addr: u64,
        addrlen: i32,
        for_bind: bool,
    ) -> Result<UnixName, i32> {
        match decode_unix_sockaddr(process, addr, addrlen)? {
            RawUnix::Path(path) => {
                let resolved = self
                    .vfs
                    .resolve(Path::new("/"), &path)
                    .map_err(|err| err.errno())?;
                if for_bind && resolved.read_only {
                    return Err(errno::EROFS);
                }
                Ok(UnixName::Path(resolved.guest))
            }
            RawUnix::Abstract(name) => {
                if name.is_empty() {
                    return Err(errno::EINVAL);
                }
                Ok(UnixName::Abstract(name))
            }
            RawUnix::Unnamed => Err(errno::EINVAL),
        }
    }
}

/// Reads a guest `sockaddr_un`.
fn decode_unix_sockaddr(process: &Process, addr: u64, addrlen: i32) -> Result<RawUnix, i32> {
    if addr == 0 {
        return Err(errno::EINVAL);
    }
    if !(2..=SOCKADDR_UN_MAX).contains(&addrlen) {
        return Err(errno::EINVAL);
    }
    let mut bytes = vec![0u8; addrlen as usize];
    process
        .memory
        .read(addr, &mut bytes)
        .map_err(|_| errno::EFAULT)?;
    let family = u16::from_le_bytes([bytes[0], bytes[1]]);
    if family != AF_UNIX as u16 {
        return Err(errno::EAFNOSUPPORT);
    }
    if addrlen == 2 {
        return Ok(RawUnix::Unnamed);
    }
    let path = &bytes[2..];
    if path[0] == 0 {
        Ok(RawUnix::Abstract(path[1..].to_vec()))
    } else {
        let end = path
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(path.len());
        Ok(RawUnix::Path(bytes_to_path(&path[..end])))
    }
}

/// Encodes a guest `sockaddr_un` for `name`, or a bare family when `None`.
pub(super) fn unix_sockaddr_bytes(name: Option<&UnixName>) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&(AF_UNIX as u16).to_le_bytes());
    if let Some(name) = name {
        match name {
            UnixName::Path(path) => {
                bytes.extend_from_slice(&path_bytes(path));
                bytes.push(0);
            }
            UnixName::Abstract(name) => {
                bytes.push(0);
                bytes.extend_from_slice(name);
            }
        }
    }
    bytes
}

/// Writes a guest `sockaddr_un` and its length.
fn write_unix_sockaddr(
    process: &mut Process,
    addr: u64,
    addrlen: u64,
    name: Option<&UnixName>,
) -> Result<(), i32> {
    if addr == 0 {
        return Ok(());
    }
    let available = process
        .memory
        .read_u32(addrlen)
        .map_err(|_| errno::EFAULT)? as usize;
    let bytes = unix_sockaddr_bytes(name);
    if available < bytes.len() {
        return Err(errno::EINVAL);
    }
    process
        .memory
        .write(addr, &bytes)
        .map_err(|_| errno::EFAULT)?;
    process
        .memory
        .write_u32(addrlen, bytes.len() as u32)
        .map_err(|_| errno::EFAULT)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::nr;
    use super::super::test_support::{call, setup};
    use super::*;
    use crate::host::HeadlessHost;
    use super::super::sockets::{AF_INET, IPPROTO_TCP};

    fn sockaddr(process: &mut Process, at: u64, name: &[u8], abstract_ns: bool) -> i32 {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&(AF_UNIX as u16).to_le_bytes());
        if abstract_ns {
            bytes.push(0);
            bytes.extend_from_slice(name);
        } else {
            bytes.extend_from_slice(name);
            bytes.push(0);
        }
        process.memory.write(at, &bytes).unwrap();
        bytes.len() as i32
    }

    fn new_socket(
        kernel: &mut Kernel<HeadlessHost>,
        process: &mut Process,
        kind: i32,
    ) -> i32 {
        call(
            kernel,
            process,
            nr::SOCKET,
            [AF_UNIX as u64, kind as u64, 0, 0, 0, 0],
        ) as i32
    }

    fn bind(
        kernel: &mut Kernel<HeadlessHost>,
        process: &mut Process,
        fd: i32,
        addr: u64,
        len: i32,
    ) -> i64 {
        call(kernel, process, nr::BIND, [fd as u64, addr, len as u64, 0, 0, 0])
    }

    #[test]
    fn stream_sockets_roundtrip_over_a_guest_path() {
        let (_temp, mut kernel, mut process) = setup("unix-stream");
        let server = new_socket(&mut kernel, &mut process, SOCK_STREAM);
        assert!(server >= 3);
        let len = sockaddr(&mut process, 0x1000, b"/sock", false);
        assert_eq!(bind(&mut kernel, &mut process, server, 0x1000, len), 0);
        // The name is taken while the socket is bound.
        let second = new_socket(&mut kernel, &mut process, SOCK_STREAM);
        assert_eq!(
            bind(&mut kernel, &mut process, second, 0x1000, len),
            -(errno::EADDRINUSE) as i64
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::LISTEN, [server as u64, 4, 0, 0, 0, 0]),
            0
        );
        // Nothing accepted yet: EAGAIN instead of blocking.
        assert_eq!(
            call(&mut kernel, &mut process, nr::ACCEPT4, [server as u64, 0, 0, 0, 0, 0]),
            -(errno::EAGAIN) as i64
        );

        let client = new_socket(&mut kernel, &mut process, SOCK_STREAM);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CONNECT,
                [client as u64, 0x1000, len as u64, 0, 0, 0]
            ),
            0
        );
        process.memory.write_u32(0x1200, 110).unwrap();
        let accepted = call(
            &mut kernel,
            &mut process,
            nr::ACCEPT4,
            [server as u64, 0x1100, 0x1200, 0, 0, 0],
        );
        assert!(accepted >= 3, "accept failed: {accepted}");
        // The unbound client's address is a bare family, length 2.
        let mut family = [0u8; 2];
        process.memory.read(0x1100, &mut family).unwrap();
        assert_eq!(u16::from_le_bytes(family), AF_UNIX as u16);
        assert_eq!(process.memory.read_u32(0x1200).unwrap(), 2);

        // sendto/recvfrom carry bytes one way.
        process.memory.write(0x1300, b"ping").unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SENDTO,
                [client as u64, 0x1300, 4, 0, 0, 0]
            ),
            4
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RECVFROM,
                [accepted as u64, 0x1400, 4, 0, 0, 0]
            ),
            4
        );
        let mut received = [0u8; 4];
        process.memory.read(0x1400, &mut received).unwrap();
        assert_eq!(&received, b"ping");
        // The other way uses write/read.
        process.memory.write(0x1500, b"pong").unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITE,
                [accepted as u64, 0x1500, 4, 0, 0, 0]
            ),
            4
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READ,
                [client as u64, 0x1500, 4, 0, 0, 0]
            ),
            4
        );

        // Peer close: reads return EOF, writes are reset.
        assert_eq!(call(&mut kernel, &mut process, nr::CLOSE, [client as u64, 0, 0, 0, 0, 0]), 0);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RECVFROM,
                [accepted as u64, 0x1400, 4, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RECVFROM,
                [accepted as u64, 0x1400, 4, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SENDTO,
                [accepted as u64, 0x1500, 4, 0, 0, 0]
            ),
            -(errno::ECONNRESET) as i64
        );
        // Closing twice is EBADF the second time.
        assert_eq!(call(&mut kernel, &mut process, nr::CLOSE, [client as u64, 0, 0, 0, 0, 0]), -(errno::EBADF) as i64);
    }

    #[test]
    fn unix_paths_are_confined_to_the_guest_root() {
        let (_temp, mut kernel, mut process) = setup("unix-escape");
        let fd = new_socket(&mut kernel, &mut process, SOCK_STREAM);
        let len = sockaddr(&mut process, 0x1000, b"../../etc/passwd", false);
        assert_eq!(
            bind(&mut kernel, &mut process, fd, 0x1000, len),
            -(errno::EACCES) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CONNECT,
                [fd as u64, 0x1000, len as u64, 0, 0, 0]
            ),
            -(errno::EACCES) as i64
        );
    }

    #[test]
    fn abstract_names_connect() {
        let (_temp, mut kernel, mut process) = setup("unix-abstract");
        let len = sockaddr(&mut process, 0x1000, b"anix-abstract", true);
        let server = new_socket(&mut kernel, &mut process, SOCK_STREAM);
        assert_eq!(bind(&mut kernel, &mut process, server, 0x1000, len), 0);
        assert_eq!(
            call(&mut kernel, &mut process, nr::LISTEN, [server as u64, 1, 0, 0, 0, 0]),
            0
        );
        let client = new_socket(&mut kernel, &mut process, SOCK_STREAM);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CONNECT,
                [client as u64, 0x1000, len as u64, 0, 0, 0]
            ),
            0
        );
        let accepted = call(
            &mut kernel,
            &mut process,
            nr::ACCEPT4,
            [server as u64, 0, 0, 0, 0, 0],
        );
        assert!(accepted >= 3);
        process.memory.write(0x1300, b"ok").unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SENDTO,
                [client as u64, 0x1300, 2, 0, 0, 0]
            ),
            2
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RECVFROM,
                [accepted as u64, 0x1400, 2, 0, 0, 0]
            ),
            2
        );
    }

    #[test]
    fn datagram_sockets_send_and_receive() {
        let (_temp, mut kernel, mut process) = setup("unix-dgram");
        let len = sockaddr(&mut process, 0x1000, b"/dgram", false);
        let receiver = new_socket(&mut kernel, &mut process, SOCK_DGRAM);
        assert_eq!(bind(&mut kernel, &mut process, receiver, 0x1000, len), 0);
        // Nothing queued yet.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RECVFROM,
                [receiver as u64, 0x1400, 8, 0, 0, 0]
            ),
            -(errno::EAGAIN) as i64
        );

        let sender = new_socket(&mut kernel, &mut process, SOCK_DGRAM);
        process.memory.write(0x1300, b"hello").unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SENDTO,
                [sender as u64, 0x1300, 5, 0, 0x1000, len as u64]
            ),
            5
        );
        process.memory.write_u32(0x1200, 110).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RECVFROM,
                [receiver as u64, 0x1400, 8, 0, 0x1100, 0x1200]
            ),
            5
        );
        let mut received = [0u8; 5];
        process.memory.read(0x1400, &mut received).unwrap();
        assert_eq!(&received, b"hello");
        // The sender was unbound: a bare family comes back.
        assert_eq!(process.memory.read_u32(0x1200).unwrap(), 2);

        // MSG_PEEK leaves the message queued.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SENDTO,
                [sender as u64, 0x1300, 5, 0, 0x1000, len as u64]
            ),
            5
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RECVFROM,
                [receiver as u64, 0x1400, 8, MSG_PEEK as u64, 0, 0]
            ),
            5
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RECVFROM,
                [receiver as u64, 0x1400, 8, 0, 0, 0]
            ),
            5
        );

        // A destination with no bound socket is refused.
        let missing = sockaddr(&mut process, 0x1600, b"/nobody", false);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SENDTO,
                [sender as u64, 0x1300, 5, 0, 0x1600, missing as u64]
            ),
            -(errno::ECONNREFUSED) as i64
        );
    }

    #[test]
    fn getsockname_and_getpeername_report_unix_names() {
        let (_temp, mut kernel, mut process) = setup("unix-names");
        let len = sockaddr(&mut process, 0x1000, b"/named", false);
        let server = new_socket(&mut kernel, &mut process, SOCK_STREAM);
        assert_eq!(bind(&mut kernel, &mut process, server, 0x1000, len), 0);
        assert_eq!(
            call(&mut kernel, &mut process, nr::LISTEN, [server as u64, 1, 0, 0, 0, 0]),
            0
        );
        // An unconnected socket has no peer.
        process.memory.write_u32(0x1200, 110).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::GETPEERNAME,
                [server as u64, 0x1100, 0x1200, 0, 0, 0]
            ),
            -(errno::ENOTCONN) as i64
        );
        let client = new_socket(&mut kernel, &mut process, SOCK_STREAM);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CONNECT,
                [client as u64, 0x1000, len as u64, 0, 0, 0]
            ),
            0
        );
        let accepted = call(
            &mut kernel,
            &mut process,
            nr::ACCEPT4,
            [server as u64, 0, 0, 0, 0, 0],
        );
        assert!(accepted >= 3);

        process.memory.write_u32(0x1200, 110).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::GETSOCKNAME,
                [accepted as u64, 0x1100, 0x1200, 0, 0, 0]
            ),
            0
        );
        let mut name = [0u8; 10];
        process.memory.read(0x1100, &mut name).unwrap();
        assert_eq!(&name[2..8], b"/named");
        // The client sees the listener as its peer.
        process.memory.write_u32(0x1200, 110).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::GETPEERNAME,
                [client as u64, 0x1300, 0x1200, 0, 0, 0]
            ),
            0
        );
        let mut peer = [0u8; 10];
        process.memory.read(0x1300, &mut peer).unwrap();
        assert_eq!(&peer[2..8], b"/named");
    }

    #[test]
    fn socket_types_and_protocols_are_validated() {
        let (_temp, mut kernel, mut process) = setup("unix-types");
        assert_eq!(
            call(&mut kernel, &mut process, nr::SOCKET, [AF_UNIX as u64, 3, 0, 0, 0, 0]),
            -(errno::ESOCKTNOSUPPORT) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SOCKET,
                [AF_UNIX as u64, SOCK_STREAM as u64, IPPROTO_TCP as u64, 0, 0, 0]
            ),
            -(errno::EPROTONOSUPPORT) as i64
        );
        let datagram = new_socket(&mut kernel, &mut process, SOCK_DGRAM);
        assert_eq!(
            call(&mut kernel, &mut process, nr::LISTEN, [datagram as u64, 1, 0, 0, 0, 0]),
            -(errno::ENOTSUP) as i64
        );
        // A sockaddr_in on a unix socket is the wrong family.
        let mut bytes = [0u8; 16];
        bytes[0..2].copy_from_slice(&(AF_INET as u16).to_le_bytes());
        process.memory.write(0x1000, &bytes).unwrap();
        assert_eq!(
            bind(&mut kernel, &mut process, datagram, 0x1000, 16),
            -(errno::EAFNOSUPPORT) as i64
        );
    }
}
