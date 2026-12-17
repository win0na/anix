//! Socket syscalls over the loopback bridge and the unix namespace.
//!
//! The TCP subset is TCP over IPv4: `socket(AF_INET, SOCK_STREAM)`, `bind`,
//! `listen`, `accept`/`accept4`, `connect`, `getsockname`, `getpeername`,
//! `sendto`, `recvfrom`, a no-op `setsockopt` subset and `shutdown`. Every TCP
//! address is confined to `127.0.0.1` ([`crate::net::LOOPBACK`]); binding or
//! connecting anywhere else fails with `EACCES` before the host is touched,
//! and binding a privileged port is refused the same way.
//!
//! `AF_UNIX` sockets (`SOCK_STREAM` and `SOCK_DGRAM`) are served from the
//! kernel's in-memory namespace ([`crate::unix`]): paths are resolved through
//! the guest VFS and abstract names (`\0name`) are supported. The same
//! `bind`/`listen`/`accept`/`connect`/`sendto`/`recvfrom`/`shutdown` calls
//! dispatch on the descriptor's socket kind; see `syscall::unix`.
//!
//! Sockets are non-blocking. `accept`, `recvfrom` and `sendto` return
//! `EAGAIN` when they would wait, and the guest polls first. `connect` may
//! wait for the loopback handshake, which is bounded because only loopback is
//! reachable.

use std::net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4};

use crate::host::Host;
use crate::memory::Permissions;
use crate::net::GuestSocket;
use crate::process::{FileDescriptor, Process, FD_CLOEXEC};
use crate::unix::{UnixKind, UnixName, UnixSocket};

use super::system::next_socketpair_id;
use super::{errno, io_errno, Kernel, MAX_IO_LEN};

/// `AF_UNIX`.
pub const AF_UNIX: i32 = 1;
/// `AF_INET`.
pub const AF_INET: i32 = 2;
/// `SOCK_STREAM`.
pub const SOCK_STREAM: i32 = 1;
/// `SOCK_DGRAM`.
pub const SOCK_DGRAM: i32 = 2;
/// `SOCK_NONBLOCK`; sockets are always non-blocking.
pub const SOCK_NONBLOCK: i32 = 0o4000;
/// `SOCK_CLOEXEC`.
pub const SOCK_CLOEXEC: i32 = 0o2_000_000;

/// `SOL_SOCKET`.
pub const SOL_SOCKET: i32 = 1;
/// `SO_REUSEADDR`.
pub const SO_REUSEADDR: i32 = 2;
/// `SO_SNDBUF`.
pub const SO_SNDBUF: i32 = 7;
/// `SO_RCVBUF`.
pub const SO_RCVBUF: i32 = 8;
/// `SO_KEEPALIVE`.
pub const SO_KEEPALIVE: i32 = 9;
/// `SO_LINGER`.
pub const SO_LINGER: i32 = 13;
/// `SO_RCVTIMEO`.
pub const SO_RCVTIMEO: i32 = 20;
/// `SO_SNDTIMEO`.
pub const SO_SNDTIMEO: i32 = 21;
/// `IPPROTO_TCP`.
pub const IPPROTO_TCP: i32 = 6;
/// `TCP_NODELAY`.
pub const TCP_NODELAY: i32 = 1;
/// `TCP_KEEPIDLE`.
pub const TCP_KEEPIDLE: i32 = 4;
/// `TCP_KEEPINTVL`.
pub const TCP_KEEPINTVL: i32 = 5;
/// `TCP_KEEPCNT`.
pub const TCP_KEEPCNT: i32 = 6;

/// `SHUT_RD`.
pub const SHUT_RD: i32 = 0;
/// `SHUT_WR`.
pub const SHUT_WR: i32 = 1;
/// `SHUT_RDWR`.
pub const SHUT_RDWR: i32 = 2;

/// `MSG_PEEK`: return data without consuming it.
pub const MSG_PEEK: i32 = 2;

/// Size of a guest `sockaddr_in`.
const SOCKADDR_IN_SIZE: i32 = 16;

impl<H: Host> Kernel<H> {
    /// `socket(domain, type, protocol)`.
    pub(super) fn sys_socket(
        &mut self,
        process: &mut Process,
        domain: i32,
        kind: i32,
        protocol: i32,
    ) -> i64 {
        let socket_type = kind & !(SOCK_NONBLOCK | SOCK_CLOEXEC);
        if domain == AF_UNIX {
            return self.sys_socket_unix(process, kind, protocol);
        }
        if domain != AF_INET {
            return -(errno::EAFNOSUPPORT) as i64;
        }
        if socket_type != SOCK_STREAM {
            return -(errno::ESOCKTNOSUPPORT) as i64;
        }
        if protocol != 0 && protocol != IPPROTO_TCP {
            return -(errno::EPROTONOSUPPORT) as i64;
        }
        let fd = match process
            .fds
            .insert(FileDescriptor::Socket(GuestSocket::new()))
        {
            Ok(fd) => fd,
            Err(err) => return -(err.errno()) as i64,
        };
        if kind & SOCK_CLOEXEC != 0 {
            let _ = process.fds.set_flags(fd, FD_CLOEXEC);
        }
        fd as i64
    }

    /// `bind(fd, addr, addrlen)`.
    pub(super) fn sys_bind(
        &mut self,
        process: &mut Process,
        fd: i32,
        addr: u64,
        addrlen: i32,
    ) -> i64 {
        let handle = match socket_handle(process, fd) {
            Ok(handle) => handle,
            Err(errno) => return -(errno) as i64,
        };
        let socket = match handle {
            SocketHandle::Tcp(socket) => socket,
            SocketHandle::Unix(socket) => {
                return self.unix_bind(process, socket, addr, addrlen)
            }
        };
        let address = match decode_sockaddr(process, addr, addrlen) {
            Ok(address) => address,
            Err(errno) => return -(errno) as i64,
        };
        match socket.bind(address) {
            Ok(()) => 0,
            Err(err) => -(io_errno(&err)) as i64,
        }
    }

    /// `listen(fd, backlog)`.
    pub(super) fn sys_listen(&mut self, process: &mut Process, fd: i32, backlog: i32) -> i64 {
        let handle = match socket_handle(process, fd) {
            Ok(handle) => handle,
            Err(errno) => return -(errno) as i64,
        };
        let socket = match handle {
            SocketHandle::Tcp(socket) => socket,
            SocketHandle::Unix(socket) => return self.unix_listen(socket, backlog),
        };
        match socket.listen(backlog) {
            Ok(()) => 0,
            Err(err) => -(io_errno(&err)) as i64,
        }
    }

    /// `accept(fd, addr, addrlen)` and `accept4(fd, addr, addrlen, flags)`.
    pub(super) fn sys_accept(
        &mut self,
        process: &mut Process,
        fd: i32,
        addr: u64,
        addrlen: u64,
        flags: i32,
    ) -> i64 {
        if flags & !(SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
            return -(errno::EINVAL) as i64;
        }
        let handle = match socket_handle(process, fd) {
            Ok(handle) => handle,
            Err(errno) => return -(errno) as i64,
        };
        let socket = match handle {
            SocketHandle::Tcp(socket) => socket,
            SocketHandle::Unix(socket) => {
                return self.unix_accept(process, socket, addr, addrlen, flags)
            }
        };
        let stream = match socket.accept() {
            Ok(stream) => stream,
            Err(err) => return -(io_errno(&err)) as i64,
        };
        let peer = stream.peer_addr().ok();
        let accepted = match GuestSocket::from_stream(stream) {
            Ok(socket) => socket,
            Err(err) => return -(io_errno(&err)) as i64,
        };
        let new_fd = match process.fds.insert(FileDescriptor::Socket(accepted)) {
            Ok(fd) => fd,
            Err(err) => return -(err.errno()) as i64,
        };
        if addr != 0 {
            if let Err(errno) = write_sockaddr(process, addr, addrlen, peer) {
                process.fds.close(new_fd);
                return -(errno) as i64;
            }
        }
        if flags & SOCK_CLOEXEC != 0 {
            let _ = process.fds.set_flags(new_fd, FD_CLOEXEC);
        }
        new_fd as i64
    }

    /// `connect(fd, addr, addrlen)`.
    pub(super) fn sys_connect(
        &mut self,
        process: &mut Process,
        fd: i32,
        addr: u64,
        addrlen: i32,
    ) -> i64 {
        let handle = match socket_handle(process, fd) {
            Ok(handle) => handle,
            Err(errno) => return -(errno) as i64,
        };
        let socket = match handle {
            SocketHandle::Tcp(socket) => socket,
            SocketHandle::Unix(socket) => {
                return self.unix_connect(process, socket, addr, addrlen)
            }
        };
        let address = match decode_sockaddr(process, addr, addrlen) {
            Ok(address) => address,
            Err(errno) => return -(errno) as i64,
        };
        match socket.connect(address) {
            Ok(()) => 0,
            Err(err) => -(io_errno(&err)) as i64,
        }
    }

    /// `getsockname(fd, addr, addrlen)`.
    pub(super) fn sys_getsockname(
        &mut self,
        process: &mut Process,
        fd: i32,
        addr: u64,
        addrlen: u64,
    ) -> i64 {
        let handle = match socket_handle(process, fd) {
            Ok(handle) => handle,
            Err(errno) => return -(errno) as i64,
        };
        let socket = match handle {
            SocketHandle::Tcp(socket) => socket,
            SocketHandle::Unix(socket) => {
                return self.unix_getsockname(process, socket, addr, addrlen)
            }
        };
        match socket.local_addr() {
            Ok(address) => match write_sockaddr(process, addr, addrlen, address) {
                Ok(()) => 0,
                Err(errno) => -(errno) as i64,
            },
            Err(err) => -(io_errno(&err)) as i64,
        }
    }

    /// `getpeername(fd, addr, addrlen)`.
    pub(super) fn sys_getpeername(
        &mut self,
        process: &mut Process,
        fd: i32,
        addr: u64,
        addrlen: u64,
    ) -> i64 {
        let handle = match socket_handle(process, fd) {
            Ok(handle) => handle,
            Err(errno) => return -(errno) as i64,
        };
        let socket = match handle {
            SocketHandle::Tcp(socket) => socket,
            SocketHandle::Unix(socket) => {
                return self.unix_getpeername(process, socket, addr, addrlen)
            }
        };
        match socket.peer_addr() {
            Ok(Some(address)) => match write_sockaddr(process, addr, addrlen, Some(address)) {
                Ok(()) => 0,
                Err(errno) => -(errno) as i64,
            },
            Ok(None) => -(errno::ENOTCONN) as i64,
            Err(err) => -(io_errno(&err)) as i64,
        }
    }

    /// `sendto(fd, buf, len, flags, addr, addrlen)`.
    ///
    /// On a connected TCP socket the destination address is ignored, as Linux
    /// does, so it is neither dereferenced nor validated. Unix sockets use it
    /// as the datagram destination.
    pub(super) fn sys_sendto(
        &mut self,
        process: &mut Process,
        fd: i32,
        buffer: u64,
        len: u64,
        _flags: i32,
        addr: u64,
        addrlen: i32,
    ) -> i64 {
        if len > MAX_IO_LEN {
            return -(errno::EINVAL) as i64;
        }
        let handle = match socket_handle(process, fd) {
            Ok(handle) => handle,
            Err(errno) => return -(errno) as i64,
        };
        let socket = match handle {
            SocketHandle::Tcp(socket) => socket,
            SocketHandle::Unix(socket) => {
                return self.unix_sendto(process, socket, buffer, len, addr, addrlen)
            }
        };
        let mut data = vec![0u8; len as usize];
        if process.memory.read(buffer, &mut data).is_err() {
            return -(errno::EFAULT) as i64;
        }
        match socket.write(&data) {
            Ok(written) => written as i64,
            Err(err) => -(io_errno(&err)) as i64,
        }
    }

    /// `recvfrom(fd, buf, len, flags, addr, addrlen)`.
    ///
    /// `MSG_PEEK` is honored; `MSG_DONTWAIT`, `MSG_WAITALL` and `MSG_NOSIGNAL`
    /// are accepted and have no further effect because the socket never
    /// blocks and never raises `SIGPIPE`.
    pub(super) fn sys_recvfrom(
        &mut self,
        process: &mut Process,
        fd: i32,
        buffer: u64,
        len: u64,
        flags: i32,
        addr: u64,
        addrlen: u64,
    ) -> i64 {
        if len > MAX_IO_LEN {
            return -(errno::EINVAL) as i64;
        }
        let handle = match socket_handle(process, fd) {
            Ok(handle) => handle,
            Err(errno) => return -(errno) as i64,
        };
        let socket = match handle {
            SocketHandle::Tcp(socket) => socket,
            SocketHandle::Unix(socket) => {
                return self.unix_recvfrom(process, socket, buffer, len, flags, addr, addrlen)
            }
        };
        let mut data = vec![0u8; len as usize];
        let result = if flags & MSG_PEEK != 0 {
            socket.peek(&mut data)
        } else {
            socket.read(&mut data)
        };
        let read = match result {
            Ok(read) => read,
            Err(err) => return -(io_errno(&err)) as i64,
        };
        if process.memory.write(buffer, &data[..read]).is_err() {
            return -(errno::EFAULT) as i64;
        }
        if addr != 0 {
            let peer = socket.peer_addr().ok().flatten();
            if let Err(errno) = write_sockaddr(process, addr, addrlen, peer) {
                return -(errno) as i64;
            }
        }
        read as i64
    }

    /// `setsockopt(fd, level, optname, optval, optlen)`.
    ///
    /// A documented no-op subset: the options a TCP client or server commonly
    /// sets are validated and accepted without changing host behavior.
    /// Unknown options report `ENOPROTOOPT`.
    pub(super) fn sys_setsockopt(
        &mut self,
        process: &mut Process,
        fd: i32,
        level: i32,
        optname: i32,
        optval: u64,
        optlen: i32,
    ) -> i64 {
        if let Err(errno) = socket_handle(process, fd) {
            return -(errno) as i64;
        }
        if optlen < 0 || optlen as u64 > MAX_IO_LEN {
            return -(errno::EINVAL) as i64;
        }
        if optlen > 0 {
            let mut value = vec![0u8; optlen as usize];
            if process.memory.read(optval, &mut value).is_err() {
                return -(errno::EFAULT) as i64;
            }
        }
        match (level, optname) {
            (SOL_SOCKET, SO_REUSEADDR)
            | (SOL_SOCKET, SO_SNDBUF)
            | (SOL_SOCKET, SO_RCVBUF)
            | (SOL_SOCKET, SO_KEEPALIVE)
            | (SOL_SOCKET, SO_LINGER)
            | (SOL_SOCKET, SO_RCVTIMEO)
            | (SOL_SOCKET, SO_SNDTIMEO)
            | (IPPROTO_TCP, TCP_NODELAY)
            | (IPPROTO_TCP, TCP_KEEPIDLE)
            | (IPPROTO_TCP, TCP_KEEPINTVL)
            | (IPPROTO_TCP, TCP_KEEPCNT) => 0,
            _ => -(errno::ENOPROTOOPT) as i64,
        }
    }

    /// `socketpair(domain, type, protocol, sv)`.
    pub(super) fn sys_socketpair(
        &mut self,
        process: &mut Process,
        domain: i32,
        kind: i32,
        protocol: i32,
        sv: u64,
    ) -> i64 {
        if domain != AF_UNIX {
            return -(errno::EAFNOSUPPORT) as i64;
        }
        if protocol != 0 {
            return -(errno::EPROTONOSUPPORT) as i64;
        }
        let flags = kind & !0xF;
        if flags & !(SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
            return -(errno::EINVAL) as i64;
        }
        let unix_kind = match kind & 0xF {
            SOCK_STREAM => UnixKind::Stream,
            SOCK_DGRAM => UnixKind::Datagram,
            _ => return -(errno::ESOCKTNOSUPPORT) as i64,
        };
        if process
            .memory
            .check_access(sv, 8, Permissions::WRITE)
            .is_err()
        {
            return -(errno::EFAULT) as i64;
        }
        let id = next_socketpair_id();
        let (left, right) = match unix_kind {
            UnixKind::Stream => {
                let name = UnixName::Abstract(
                    format!("anix.socketpair.{id}.left").into_bytes(),
                );
                let listener = UnixSocket::new(UnixKind::Stream);
                if let Err(err) = listener.bind(name.clone(), &self.unix) {
                    return -(io_errno(&err)) as i64;
                }
                if let Err(err) = listener.listen(1) {
                    return -(io_errno(&err)) as i64;
                }
                let client = UnixSocket::new(UnixKind::Stream);
                if let Err(err) = client.connect(name, &self.unix) {
                    return -(io_errno(&err)) as i64;
                }
                let server = match listener.accept() {
                    Ok(server) => server,
                    Err(err) => return -(io_errno(&err)) as i64,
                };
                (server, client)
            }
            UnixKind::Datagram => {
                let left_name = UnixName::Abstract(
                    format!("anix.socketpair.{id}.left").into_bytes(),
                );
                let right_name = UnixName::Abstract(
                    format!("anix.socketpair.{id}.right").into_bytes(),
                );
                let left = UnixSocket::new(UnixKind::Datagram);
                let right = UnixSocket::new(UnixKind::Datagram);
                if let Err(err) = left.bind(left_name.clone(), &self.unix) {
                    return -(io_errno(&err)) as i64;
                }
                if let Err(err) = right.bind(right_name.clone(), &self.unix) {
                    return -(io_errno(&err)) as i64;
                }
                if let Err(err) = left.connect(right_name, &self.unix) {
                    return -(io_errno(&err)) as i64;
                }
                if let Err(err) = right.connect(left_name, &self.unix) {
                    return -(io_errno(&err)) as i64;
                }
                (left, right)
            }
        };
        let first = match process.fds.insert(FileDescriptor::Unix(left)) {
            Ok(fd) => fd,
            Err(err) => return -(err.errno()) as i64,
        };
        let second = match process.fds.insert(FileDescriptor::Unix(right)) {
            Ok(fd) => fd,
            Err(err) => {
                let _ = process.fds.close(first);
                return -(err.errno()) as i64;
            }
        };
        if flags & SOCK_CLOEXEC != 0 {
            let _ = process.fds.set_flags(first, FD_CLOEXEC);
            let _ = process.fds.set_flags(second, FD_CLOEXEC);
        }
        let mut pair = [0u8; 8];
        pair[..4].copy_from_slice(&(first as i32).to_le_bytes());
        pair[4..].copy_from_slice(&(second as i32).to_le_bytes());
        if process.memory.write(sv, &pair).is_err() {
            let _ = process.fds.close(first);
            let _ = process.fds.close(second);
            return -(errno::EFAULT) as i64;
        }
        0
    }

    /// `shutdown(fd, how)`.
    pub(super) fn sys_shutdown(&mut self, process: &mut Process, fd: i32, how: i32) -> i64 {
        let handle = match socket_handle(process, fd) {
            Ok(handle) => handle,
            Err(errno) => return -(errno) as i64,
        };
        let socket = match handle {
            SocketHandle::Tcp(socket) => socket,
            SocketHandle::Unix(socket) => return self.unix_shutdown(socket, how),
        };
        let how = match how {
            SHUT_RD => Shutdown::Read,
            SHUT_WR => Shutdown::Write,
            SHUT_RDWR => Shutdown::Both,
            _ => return -(errno::EINVAL) as i64,
        };
        match socket.shutdown(how) {
            Ok(()) => 0,
            Err(err) => -(io_errno(&err)) as i64,
        }
    }
}

/// A guest socket descriptor: the TCP bridge or a unix socket.
#[derive(Clone, Debug)]
enum SocketHandle {
    /// Loopback TCP socket.
    Tcp(GuestSocket),
    /// AF_UNIX socket.
    Unix(UnixSocket),
}

/// Looks up the socket behind `fd`.
///
/// A closed descriptor is `EBADF`; an open non-socket descriptor is
/// `ENOTSOCK`, like Linux.
fn socket_handle(process: &Process, fd: i32) -> Result<SocketHandle, i32> {
    match process.fds.get(fd) {
        Some(FileDescriptor::Socket(socket)) => Ok(SocketHandle::Tcp(socket.clone())),
        Some(FileDescriptor::Unix(socket)) => Ok(SocketHandle::Unix(socket.clone())),
        Some(_) => Err(errno::ENOTSOCK),
        None => Err(errno::EBADF),
    }
}

/// Decodes a guest `sockaddr_in`.
fn decode_sockaddr(process: &Process, addr: u64, addrlen: i32) -> Result<SocketAddr, i32> {
    if addr == 0 || addrlen < SOCKADDR_IN_SIZE {
        return Err(errno::EINVAL);
    }
    let mut bytes = [0u8; SOCKADDR_IN_SIZE as usize];
    process
        .memory
        .read(addr, &mut bytes)
        .map_err(|_| errno::EFAULT)?;
    let family = u16::from_le_bytes([bytes[0], bytes[1]]);
    if family != AF_INET as u16 {
        return Err(errno::EAFNOSUPPORT);
    }
    let port = u16::from_be_bytes([bytes[2], bytes[3]]);
    let ip = Ipv4Addr::new(bytes[4], bytes[5], bytes[6], bytes[7]);
    Ok(SocketAddr::V4(SocketAddrV4::new(ip, port)))
}

/// Writes a guest `sockaddr_in` and its length.
fn write_sockaddr(
    process: &mut Process,
    addr: u64,
    addrlen: u64,
    address: Option<SocketAddr>,
) -> Result<(), i32> {
    if addr == 0 {
        return Ok(());
    }
    let available = process
        .memory
        .read_u32(addrlen)
        .map_err(|_| errno::EFAULT)?;
    if (available as i32) < SOCKADDR_IN_SIZE {
        return Err(errno::EINVAL);
    }
    let (ip, port) = match address {
        Some(SocketAddr::V4(v4)) => (*v4.ip(), v4.port()),
        Some(SocketAddr::V6(v6)) => (Ipv4Addr::UNSPECIFIED, v6.port()),
        None => (Ipv4Addr::UNSPECIFIED, 0),
    };
    let mut bytes = [0u8; SOCKADDR_IN_SIZE as usize];
    bytes[0..2].copy_from_slice(&(AF_INET as u16).to_le_bytes());
    bytes[2..4].copy_from_slice(&port.to_be_bytes());
    bytes[4..8].copy_from_slice(&ip.octets());
    process
        .memory
        .write(addr, &bytes)
        .map_err(|_| errno::EFAULT)?;
    process
        .memory
        .write_u32(addrlen, SOCKADDR_IN_SIZE as u32)
        .map_err(|_| errno::EFAULT)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::nr;
    use super::super::test_support::call;
    use super::*;
    use crate::host::HeadlessHost;
    use crate::memory::{AddressSpace, Permissions, PAGE_SIZE};
    use crate::process::Process;
    use crate::test_image::TempDir;
    use crate::vfs::Vfs;

    fn setup(tag: &str) -> (TempDir, Kernel<HeadlessHost>, Process) {
        let temp = TempDir::new(tag);
        let root = temp.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        let kernel = Kernel::new(Vfs::new(&root).unwrap(), HeadlessHost::new());
        let mut memory = AddressSpace::new();
        memory
            .map(0x1000, PAGE_SIZE * 4, Permissions::READ_WRITE)
            .unwrap();
        let process = Process::new(7, memory, 0x1000, 0x8000);
        (temp, kernel, process)
    }

    fn new_socket(kernel: &mut Kernel<HeadlessHost>, process: &mut Process) -> i32 {
        call(
            kernel,
            process,
            nr::SOCKET,
            [AF_INET as u64, SOCK_STREAM as u64, 0, 0, 0, 0],
        ) as i32
    }

    fn write_sockaddr_in(process: &mut Process, at: u64, ip: [u8; 4], port: u16) {
        let mut bytes = [0u8; 16];
        bytes[0..2].copy_from_slice(&(AF_INET as u16).to_le_bytes());
        bytes[2..4].copy_from_slice(&port.to_be_bytes());
        bytes[4..8].copy_from_slice(&ip);
        process.memory.write(at, &bytes).unwrap();
    }

    fn bound_listener(kernel: &mut Kernel<HeadlessHost>, process: &mut Process) -> (i32, u16) {
        let fd = new_socket(kernel, process);
        assert!(fd >= 3);
        write_sockaddr_in(process, 0x1000, [127, 0, 0, 1], 0);
        assert_eq!(
            call(kernel, process, nr::BIND, [fd as u64, 0x1000, 16, 0, 0, 0]),
            0
        );
        assert_eq!(
            call(kernel, process, nr::LISTEN, [fd as u64, 1, 0, 0, 0, 0]),
            0
        );
        process.memory.write_u32(0x1200, 16).unwrap();
        assert_eq!(
            call(
                kernel,
                process,
                nr::GETSOCKNAME,
                [fd as u64, 0x1100, 0x1200, 0, 0, 0]
            ),
            0
        );
        let mut port = [0u8; 2];
        process.memory.read(0x1102, &mut port).unwrap();
        (fd, u16::from_be_bytes(port))
    }

    #[test]
    fn socket_creation_is_typed() {
        let (_temp, mut kernel, mut process) = setup("socket");
        let fd = new_socket(&mut kernel, &mut process);
        assert!(fd >= 3);
        // Unsupported families and types.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SOCKET,
                [10, SOCK_STREAM as u64, 0, 0, 0, 0]
            ),
            -(errno::EAFNOSUPPORT) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SOCKET,
                [AF_INET as u64, 2, 0, 0, 0, 0]
            ),
            -(errno::ESOCKTNOSUPPORT) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SOCKET,
                [AF_INET as u64, SOCK_STREAM as u64, 17, 0, 0, 0]
            ),
            -(errno::EPROTONOSUPPORT) as i64
        );
    }

    #[test]
    fn bind_listen_and_getsockname_stay_on_loopback() {
        let (_temp, mut kernel, mut process) = setup("socket-bind");
        let (fd, port) = bound_listener(&mut kernel, &mut process);
        assert_ne!(port, 0);
        let mut address = [0u8; 4];
        process.memory.read(0x1104, &mut address).unwrap();
        assert_eq!(address, [127, 0, 0, 1]);

        // Nothing is connected: accept reports EAGAIN, not a block.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::ACCEPT,
                [fd as u64, 0, 0, 0, 0, 0]
            ),
            -(errno::EAGAIN) as i64
        );

        // Binding the wildcard or an external address is refused.
        let second = new_socket(&mut kernel, &mut process);
        write_sockaddr_in(&mut process, 0x1000, [0, 0, 0, 0], 0);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::BIND,
                [second as u64, 0x1000, 16, 0, 0, 0]
            ),
            -(errno::EACCES) as i64
        );
        write_sockaddr_in(&mut process, 0x1000, [192, 0, 2, 1], 80);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CONNECT,
                [second as u64, 0x1000, 16, 0, 0, 0]
            ),
            -(errno::EACCES) as i64
        );
        // Privileged port.
        write_sockaddr_in(&mut process, 0x1000, [127, 0, 0, 1], 80);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::BIND,
                [second as u64, 0x1000, 16, 0, 0, 0]
            ),
            -(errno::EACCES) as i64
        );
        // Bad sockaddr pointer and short length.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::BIND,
                [second as u64, 0xDEAD_0000, 16, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::BIND,
                [second as u64, 0x1000, 8, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
    }

    #[test]
    fn getsockname_validates_guest_buffers() {
        let (_temp, mut kernel, mut process) = setup("socket-name");
        let (fd, _port) = bound_listener(&mut kernel, &mut process);
        process.memory.write_u32(0x1200, 16).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::GETSOCKNAME,
                [fd as u64, 0xDEAD_0000, 0x1200, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
        process.memory.write_u32(0x1200, 8).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::GETSOCKNAME,
                [fd as u64, 0x1100, 0x1200, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::GETSOCKNAME,
                [99, 0x1100, 0x1200, 0, 0, 0]
            ),
            -(errno::EBADF) as i64
        );
        // A non-socket descriptor is ENOTSOCK.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::GETSOCKNAME,
                [1, 0x1100, 0x1200, 0, 0, 0]
            ),
            -(errno::ENOTSOCK) as i64
        );
    }

    #[test]
    fn setsockopt_and_shutdown_subsets() {
        let (_temp, mut kernel, mut process) = setup("socket-options");
        let fd = new_socket(&mut kernel, &mut process);
        process.memory.write_u32(0x1300, 1).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SETSOCKOPT,
                [
                    fd as u64,
                    SOL_SOCKET as u64,
                    SO_REUSEADDR as u64,
                    0x1300,
                    4,
                    0
                ]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SETSOCKOPT,
                [
                    fd as u64,
                    IPPROTO_TCP as u64,
                    TCP_NODELAY as u64,
                    0x1300,
                    4,
                    0
                ]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SETSOCKOPT,
                [fd as u64, SOL_SOCKET as u64, 999, 0x1300, 4, 0]
            ),
            -(errno::ENOPROTOOPT) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SETSOCKOPT,
                [
                    fd as u64,
                    SOL_SOCKET as u64,
                    SO_REUSEADDR as u64,
                    0xDEAD_0000,
                    4,
                    0
                ]
            ),
            -(errno::EFAULT) as i64
        );
        // Shutting down an unconnected socket fails like Linux.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SHUTDOWN,
                [fd as u64, SHUT_WR as u64, 0, 0, 0, 0]
            ),
            -(errno::ENOTCONN) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SHUTDOWN,
                [fd as u64, 9, 0, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
    }

    #[test]
    fn loopback_pair_exchanges_bytes() {
        let (_temp, mut kernel, mut process) = setup("socket-pair");
        let (server, port) = bound_listener(&mut kernel, &mut process);
        let client = new_socket(&mut kernel, &mut process);
        write_sockaddr_in(&mut process, 0x1000, [127, 0, 0, 1], port);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CONNECT,
                [client as u64, 0x1000, 16, 0, 0, 0]
            ),
            0
        );

        process.memory.write_u32(0x1200, 16).unwrap();
        let mut accepted = -(errno::EAGAIN) as i64;
        for _ in 0..10_000 {
            accepted = call(
                &mut kernel,
                &mut process,
                nr::ACCEPT,
                [server as u64, 0x1100, 0x1200, 0, 0, 0],
            );
            if accepted >= 0 {
                break;
            }
            assert_eq!(accepted, -(errno::EAGAIN) as i64);
            std::thread::yield_now();
        }
        assert!(accepted >= 3, "accept failed: {accepted}");
        let accepted = accepted as i32;
        // The peer address was written.
        let mut peer = [0u8; 4];
        process.memory.read(0x1104, &mut peer).unwrap();
        assert_eq!(peer, [127, 0, 0, 1]);

        process.memory.write(0x1400, b"ping").unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SENDTO,
                [client as u64, 0x1400, 4, 0, 0, 0]
            ),
            4
        );
        let mut read = -(errno::EAGAIN) as i64;
        for _ in 0..10_000 {
            read = call(
                &mut kernel,
                &mut process,
                nr::RECVFROM,
                [accepted as u64, 0x1500, 4, 0, 0, 0],
            );
            if read != -(errno::EAGAIN) as i64 {
                break;
            }
            std::thread::yield_now();
        }
        assert_eq!(read, 4);
        let mut received = [0u8; 4];
        process.memory.read(0x1500, &mut received).unwrap();
        assert_eq!(&received, b"ping");

        // A bad receive buffer is EFAULT once data is pending. MSG_PEEK keeps
        // the bytes in place.
        process.memory.write(0x1600, b"pong").unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SENDTO,
                [client as u64, 0x1600, 4, 0, 0, 0]
            ),
            4
        );
        let mut bad = -(errno::EAGAIN) as i64;
        for _ in 0..10_000 {
            bad = call(
                &mut kernel,
                &mut process,
                nr::RECVFROM,
                [accepted as u64, 0xDEAD_0000, 4, MSG_PEEK as u64, 0, 0],
            );
            if bad != -(errno::EAGAIN) as i64 {
                break;
            }
            std::thread::yield_now();
        }
        assert_eq!(bad, -(errno::EFAULT) as i64);
    }

    fn read_pair(process: &Process, sv: u64) -> (i32, i32) {
        let mut bytes = [0u8; 8];
        process.memory.read(sv, &mut bytes).unwrap();
        (
            i32::from_le_bytes(bytes[..4].try_into().unwrap()),
            i32::from_le_bytes(bytes[4..].try_into().unwrap()),
        )
    }

    #[test]
    fn socketpair_stream_roundtrips_and_honors_cloexec() {
        let (_temp, mut kernel, mut process) = setup("socketpair-stream");
        let result = call(
            &mut kernel,
            &mut process,
            nr::SOCKETPAIR,
            [AF_UNIX as u64, (SOCK_STREAM | SOCK_CLOEXEC) as u64, 0, 0x1000, 0, 0],
        );
        assert_eq!(result, 0);
        let (left, right) = read_pair(&process, 0x1000);
        assert!(left >= 3 && right >= 3 && left != right);
        for fd in [left, right] {
            assert_eq!(
                call(&mut kernel, &mut process, nr::FCNTL, [fd as u64, 1, 0, 0, 0, 0]),
                FD_CLOEXEC as i64
            );
        }
        process.memory.write(0x1100, b"hello").unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITE,
                [left as u64, 0x1100, 5, 0, 0, 0]
            ),
            5
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READ,
                [right as u64, 0x1120, 5, 0, 0, 0]
            ),
            5
        );
        let mut received = [0u8; 5];
        process.memory.read(0x1120, &mut received).unwrap();
        assert_eq!(&received, b"hello");
        // Shutting down one end is observable through the socket layer.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SHUTDOWN,
                [right as u64, SHUT_WR as u64, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITE,
                [right as u64, 0x1100, 1, 0, 0, 0]
            ),
            -(errno::EPIPE) as i64
        );
    }

    #[test]
    fn socketpair_datagram_exchanges_messages() {
        let (_temp, mut kernel, mut process) = setup("socketpair-dgram");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SOCKETPAIR,
                [AF_UNIX as u64, SOCK_DGRAM as u64, 0, 0x1000, 0, 0]
            ),
            0
        );
        let (left, right) = read_pair(&process, 0x1000);
        process.memory.write(0x1100, b"ping").unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITE,
                [left as u64, 0x1100, 4, 0, 0, 0]
            ),
            4
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READ,
                [right as u64, 0x1120, 16, 0, 0, 0]
            ),
            4
        );
        let mut received = [0u8; 4];
        process.memory.read(0x1120, &mut received).unwrap();
        assert_eq!(&received, b"ping");
        process.memory.write(0x1140, b"pong").unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITE,
                [right as u64, 0x1140, 4, 0, 0, 0]
            ),
            4
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READ,
                [left as u64, 0x1160, 16, 0, 0, 0]
            ),
            4
        );
    }

    #[test]
    fn socketpair_rejects_bad_arguments_and_pointers() {
        let (_temp, mut kernel, mut process) = setup("socketpair-errors");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SOCKETPAIR,
                [AF_INET as u64, SOCK_STREAM as u64, 0, 0x1000, 0, 0]
            ),
            -(errno::EAFNOSUPPORT) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SOCKETPAIR,
                [AF_UNIX as u64, SOCK_STREAM as u64, 1, 0x1000, 0, 0]
            ),
            -(errno::EPROTONOSUPPORT) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SOCKETPAIR,
                [AF_UNIX as u64, 3, 0, 0x1000, 0, 0]
            ),
            -(errno::ESOCKTNOSUPPORT) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SOCKETPAIR,
                [AF_UNIX as u64, (SOCK_STREAM | 0x10000) as u64, 0, 0x1000, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SOCKETPAIR,
                [AF_UNIX as u64, SOCK_STREAM as u64, 0, 0xDEAD_0000, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
        // Only the three standard streams remain: no descriptors leaked.
        assert_eq!(process.fds.open_count(), 3);
    }
}
