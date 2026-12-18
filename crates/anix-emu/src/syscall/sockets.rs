//! Socket syscalls over the loopback bridge and the unix namespace.
//!
//! The IPv4 subset is TCP and UDP over loopback:
//! `socket(AF_INET, SOCK_STREAM | SOCK_DGRAM)`, `bind`, `listen`,
//! `accept`/`accept4`, `connect`, `getsockname`, `getpeername`, `sendto`,
//! `recvfrom`, `sendmsg`, `recvmsg`, `getsockopt`, a no-op `setsockopt`
//! subset and `shutdown`. Every TCP and UDP address is confined to
//! `127.0.0.1` ([`crate::net::LOOPBACK`]) and ports of at least
//! [`crate::net::MIN_PORT`] (with port 0 allowed for `bind`); binding,
//! connecting or sending anywhere else fails with `EACCES` before the host is
//! touched.
//!
//! `AF_UNIX` sockets (`SOCK_STREAM` and `SOCK_DGRAM`) are served from the
//! kernel's in-memory namespace ([`crate::unix`]): paths are resolved through
//! the guest VFS and abstract names (`\0name`) are supported. The same
//! `bind`/`listen`/`accept`/`connect`/`sendto`/`recvfrom`/`sendmsg`/
//! `recvmsg`/`getsockopt`/`shutdown` calls dispatch on the descriptor's
//! socket kind; see `syscall::unix`.
//!
//! Sockets are non-blocking. `accept`, `recvfrom`, `recvmsg` and `sendto`
//! return `EAGAIN` when they would wait, and the guest polls first. `connect`
//! may wait for the loopback handshake, which is bounded because only
//! loopback is reachable. UDP datagrams preserve their boundaries, `MSG_PEEK`
//! leaves a datagram queued, and `MSG_TRUNC` returns the true datagram length.
//! `sendmsg`/`recvmsg` ignore ancillary control data (the control-buffer
//! length is reported as zero on receive).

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
/// `SO_TYPE`.
pub const SO_TYPE: i32 = 3;
/// `SO_ERROR`.
pub const SO_ERROR: i32 = 4;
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
/// Reported default receive buffer size.
pub const DEFAULT_SO_RCVBUF: i32 = 212_992;
/// Reported default send buffer size.
pub const DEFAULT_SO_SNDBUF: i32 = 212_992;
/// `IPPROTO_TCP`.
pub const IPPROTO_TCP: i32 = 6;
/// `IPPROTO_UDP`.
pub const IPPROTO_UDP: i32 = 17;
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
/// `MSG_TRUNC`: return the real datagram length, and report truncation in
/// `recvmsg`'s `msg_flags`.
pub const MSG_TRUNC: i32 = 0x20;

/// Size of a guest `sockaddr_in`.
const SOCKADDR_IN_SIZE: i32 = 16;

/// Size of an aarch64 guest `struct msghdr`.
const MSGHDR_SIZE: usize = 56;
/// Size of an aarch64 guest `struct iovec`.
const IOVEC_SIZE: u64 = 16;
/// Linux `UIO_MAXIOV`, the largest iovec array accepted.
const MAX_IOV: u64 = 1024;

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
        let socket = match socket_type {
            SOCK_STREAM => {
                if protocol != 0 && protocol != IPPROTO_TCP {
                    return -(errno::EPROTONOSUPPORT) as i64;
                }
                GuestSocket::new()
            }
            SOCK_DGRAM => {
                if protocol != 0 && protocol != IPPROTO_UDP {
                    return -(errno::EPROTONOSUPPORT) as i64;
                }
                GuestSocket::new_datagram()
            }
            _ => return -(errno::ESOCKTNOSUPPORT) as i64,
        };
        let fd = match process.fds.insert(FileDescriptor::Socket(socket)) {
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
            SocketHandle::Inet(socket) => socket,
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
            SocketHandle::Inet(socket) => socket,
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
            SocketHandle::Inet(socket) => socket,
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
            SocketHandle::Inet(socket) => socket,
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
            SocketHandle::Inet(socket) => socket,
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
            SocketHandle::Inet(socket) => socket,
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
    /// does, so it is neither dereferenced nor validated. On a UDP socket it
    /// selects the destination (or the `connect`ed peer when null); Unix
    /// sockets use it as the datagram destination.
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
            SocketHandle::Inet(socket) => socket,
            SocketHandle::Unix(socket) => {
                return self.unix_sendto(process, socket, buffer, len, addr, addrlen)
            }
        };
        let mut data = vec![0u8; len as usize];
        if process.memory.read(buffer, &mut data).is_err() {
            return -(errno::EFAULT) as i64;
        }
        let target = if socket.is_datagram() && addr != 0 {
            match decode_sockaddr(process, addr, addrlen) {
                Ok(address) => Some(address),
                Err(errno) => return -(errno) as i64,
            }
        } else {
            None
        };
        match socket.send_to(&data, target) {
            Ok(written) => written as i64,
            Err(err) => -(io_errno(&err)) as i64,
        }
    }

    /// `recvfrom(fd, buf, len, flags, addr, addrlen)`.
    ///
    /// `MSG_PEEK` is honored; `MSG_DONTWAIT`, `MSG_WAITALL` and `MSG_NOSIGNAL`
    /// are accepted and have no further effect because the socket never
    /// blocks and never raises `SIGPIPE`. On a datagram socket `MSG_TRUNC`
    /// returns the datagram's true length even when the guest buffer is
    /// smaller.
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
            SocketHandle::Inet(socket) => socket,
            SocketHandle::Unix(socket) => {
                return self.unix_recvfrom(process, socket, buffer, len, flags, addr, addrlen)
            }
        };
        let mut data = vec![0u8; len as usize];
        let received = match socket.receive(&mut data, flags & MSG_PEEK != 0) {
            Ok(received) => received,
            Err(err) => return -(io_errno(&err)) as i64,
        };
        if process.memory.write(buffer, &data[..received.copied]).is_err() {
            return -(errno::EFAULT) as i64;
        }
        if addr != 0 {
            if let Err(errno) = write_sockaddr(process, addr, addrlen, received.peer) {
                return -(errno) as i64;
            }
        }
        let result = if flags & MSG_TRUNC != 0 {
            received.full_len
        } else {
            received.copied
        };
        result as i64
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

    /// `getsockopt(fd, level, optname, optval, optlen)`.
    ///
    /// Reports static values for the supported option subset: the socket
    /// type, a zero error, the default buffer sizes and zero-valued flags and
    /// timeouts. Unknown options report `ENOPROTOOPT`; a buffer shorter than
    /// the option reports `EINVAL`.
    pub(super) fn sys_getsockopt(
        &mut self,
        process: &mut Process,
        fd: i32,
        level: i32,
        optname: i32,
        optval: u64,
        optlen: u64,
    ) -> i64 {
        let handle = match socket_handle(process, fd) {
            Ok(handle) => handle,
            Err(errno) => return -(errno) as i64,
        };
        let available = match process.memory.read_u32(optlen) {
            Ok(available) => available as usize,
            Err(_) => return -(errno::EFAULT) as i64,
        };
        let value = match socket_option_value(level, optname, socket_type(&handle)) {
            Some(value) => value,
            None => return -(errno::ENOPROTOOPT) as i64,
        };
        if available < value.len() {
            return -(errno::EINVAL) as i64;
        }
        if process.memory.write(optval, &value).is_err() {
            return -(errno::EFAULT) as i64;
        }
        if process
            .memory
            .write_u32(optlen, value.len() as u32)
            .is_err()
        {
            return -(errno::EFAULT) as i64;
        }
        0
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
            SocketHandle::Inet(socket) => socket,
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

    /// `sendmsg(fd, msg, flags)`.
    ///
    /// Gathers the guest iovec array into one message and sends it through the
    /// descriptor's socket kind. Ancillary control data is ignored; `MSG_PEEK`
    /// and the other flags are handled by the receive path or have no effect
    /// because sockets never block and emit no signals.
    pub(super) fn sys_sendmsg(
        &mut self,
        process: &mut Process,
        fd: i32,
        msg: u64,
        _flags: i32,
    ) -> i64 {
        let handle = match socket_handle(process, fd) {
            Ok(handle) => handle,
            Err(errno) => return -(errno) as i64,
        };
        let header = match read_msghdr(process, msg) {
            Ok(header) => header,
            Err(errno) => return -(errno) as i64,
        };
        let (iovs, total) = match read_iovecs(process, &header) {
            Ok(iovs) => iovs,
            Err(errno) => return -(errno) as i64,
        };
        let data = match gather_iov(process, &iovs, total) {
            Ok(data) => data,
            Err(errno) => return -(errno) as i64,
        };
        match handle {
            SocketHandle::Inet(socket) => {
                let target = if socket.is_datagram() && header.name != 0 {
                    match decode_sockaddr(process, header.name, header.namelen) {
                        Ok(address) => Some(address),
                        Err(errno) => return -(errno) as i64,
                    }
                } else {
                    None
                };
                match socket.send_to(&data, target) {
                    Ok(written) => written as i64,
                    Err(err) => -(io_errno(&err)) as i64,
                }
            }
            SocketHandle::Unix(socket) => {
                let target = if header.name != 0 {
                    match self.unix_name(process, header.name, header.namelen, false) {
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
        }
    }

    /// `recvmsg(fd, msg, flags)`.
    ///
    /// Receives one message or datagram, scatters it across the guest iovec
    /// array, fills the source address and writes the output name length,
    /// control length (zero, because control data is ignored) and flags
    /// (`MSG_TRUNC` when a datagram was truncated).
    pub(super) fn sys_recvmsg(
        &mut self,
        process: &mut Process,
        fd: i32,
        msg: u64,
        flags: i32,
    ) -> i64 {
        let handle = match socket_handle(process, fd) {
            Ok(handle) => handle,
            Err(errno) => return -(errno) as i64,
        };
        let header = match read_msghdr(process, msg) {
            Ok(header) => header,
            Err(errno) => return -(errno) as i64,
        };
        let (iovs, total) = match read_iovecs(process, &header) {
            Ok(iovs) => iovs,
            Err(errno) => return -(errno) as i64,
        };
        let mut data = vec![0u8; total];
        let peek = flags & MSG_PEEK != 0;
        match handle {
            SocketHandle::Inet(socket) => {
                let received = match socket.receive(&mut data, peek) {
                    Ok(received) => received,
                    Err(err) => return -(io_errno(&err)) as i64,
                };
                if let Err(errno) = scatter_iov(process, &iovs, &data[..received.copied]) {
                    return -(errno) as i64;
                }
                if header.name != 0 {
                    let bytes = encode_sockaddr_in(received.peer);
                    if let Err(errno) =
                        write_msghdr_name(process, msg, header.name, header.namelen, &bytes)
                    {
                        return -(errno) as i64;
                    }
                }
                let datagram = socket.is_datagram();
                let output_flags = if datagram && received.copied < received.full_len {
                    MSG_TRUNC as u32
                } else {
                    0
                };
                if let Err(errno) = write_recvmsg_output(process, msg, output_flags) {
                    return -(errno) as i64;
                }
                let result = if flags & MSG_TRUNC != 0 && datagram {
                    received.full_len
                } else {
                    received.copied
                };
                result as i64
            }
            SocketHandle::Unix(socket) => {
                let (copied, full_len, sender) =
                    match socket.recv_from_full(&mut data, peek) {
                        Ok(result) => result,
                        Err(err) => return -(io_errno(&err)) as i64,
                    };
                if let Err(errno) = scatter_iov(process, &iovs, &data[..copied]) {
                    return -(errno) as i64;
                }
                if header.name != 0 {
                    let bytes = super::unix::unix_sockaddr_bytes(sender.as_ref());
                    if let Err(errno) =
                        write_msghdr_name(process, msg, header.name, header.namelen, &bytes)
                    {
                        return -(errno) as i64;
                    }
                }
                let datagram = socket.kind() == UnixKind::Datagram;
                let output_flags = if datagram && copied < full_len {
                    MSG_TRUNC as u32
                } else {
                    0
                };
                if let Err(errno) = write_recvmsg_output(process, msg, output_flags) {
                    return -(errno) as i64;
                }
                let result = if flags & MSG_TRUNC != 0 && datagram {
                    full_len
                } else {
                    copied
                };
                result as i64
            }
        }
    }
}

/// Parsed address and iovec fields of a guest `struct msghdr`.
struct GuestMsghdr {
    name: u64,
    namelen: i32,
    iov: u64,
    iovlen: u64,
}

/// Reads a guest aarch64 `struct msghdr`.
fn read_msghdr(process: &Process, at: u64) -> Result<GuestMsghdr, i32> {
    let mut bytes = [0u8; MSGHDR_SIZE];
    process
        .memory
        .read(at, &mut bytes)
        .map_err(|_| errno::EFAULT)?;
    Ok(GuestMsghdr {
        name: u64::from_le_bytes(bytes[0..8].try_into().expect("8 bytes")),
        namelen: i32::from_le_bytes(bytes[8..12].try_into().expect("4 bytes")),
        iov: u64::from_le_bytes(bytes[16..24].try_into().expect("8 bytes")),
        iovlen: u64::from_le_bytes(bytes[24..32].try_into().expect("8 bytes")),
    })
}

/// Reads a guest iovec array and returns its entries and total length.
fn read_iovecs(
    process: &Process,
    header: &GuestMsghdr,
) -> Result<(Vec<(u64, u64)>, usize), i32> {
    if header.iovlen > MAX_IOV {
        return Err(errno::EINVAL);
    }
    let mut iovs = Vec::with_capacity(header.iovlen as usize);
    let mut total: u64 = 0;
    for index in 0..header.iovlen {
        let offset = index.checked_mul(IOVEC_SIZE).ok_or(errno::EINVAL)?;
        let at = header.iov.checked_add(offset).ok_or(errno::EFAULT)?;
        let mut entry = [0u8; IOVEC_SIZE as usize];
        process
            .memory
            .read(at, &mut entry)
            .map_err(|_| errno::EFAULT)?;
        let base = u64::from_le_bytes(entry[0..8].try_into().expect("8 bytes"));
        let len = u64::from_le_bytes(entry[8..16].try_into().expect("8 bytes"));
        total = total.checked_add(len).ok_or(errno::EINVAL)?;
        if total > MAX_IO_LEN {
            return Err(errno::EINVAL);
        }
        iovs.push((base, len));
    }
    Ok((iovs, total as usize))
}

/// Gathers guest iovecs into one contiguous message.
fn gather_iov(process: &Process, iovs: &[(u64, u64)], total: usize) -> Result<Vec<u8>, i32> {
    let mut data = vec![0u8; total];
    let mut offset = 0usize;
    for &(base, len) in iovs {
        let len = len as usize;
        if len == 0 {
            continue;
        }
        process
            .memory
            .read(base, &mut data[offset..offset + len])
            .map_err(|_| errno::EFAULT)?;
        offset += len;
    }
    Ok(data)
}

/// Scatters a message across guest iovecs.
fn scatter_iov(process: &mut Process, iovs: &[(u64, u64)], data: &[u8]) -> Result<(), i32> {
    let mut offset = 0usize;
    for &(base, len) in iovs {
        if offset >= data.len() {
            break;
        }
        let take = (len as usize).min(data.len() - offset);
        if take == 0 {
            continue;
        }
        process
            .memory
            .write(base, &data[offset..offset + take])
            .map_err(|_| errno::EFAULT)?;
        offset += take;
    }
    Ok(())
}

/// Copies a received address into the guest `msg_name` buffer and updates
/// `msg_namelen` to the full encoded address length, truncating the bytes when
/// the guest buffer is smaller as Linux does.
fn write_msghdr_name(
    process: &mut Process,
    msg: u64,
    name: u64,
    namelen: i32,
    bytes: &[u8],
) -> Result<(), i32> {
    if namelen < 0 {
        return Err(errno::EINVAL);
    }
    let copy_len = (namelen as usize).min(bytes.len());
    if copy_len > 0 {
        process
            .memory
            .write(name, &bytes[..copy_len])
            .map_err(|_| errno::EFAULT)?;
    }
    process
        .memory
        .write_u32(msg + 8, bytes.len() as u32)
        .map_err(|_| errno::EFAULT)?;
    Ok(())
}

/// Writes the output control-length and flag fields of a guest msghdr.
fn write_recvmsg_output(process: &mut Process, msg: u64, flags: u32) -> Result<(), i32> {
    process
        .memory
        .write_u64(msg + 40, 0)
        .map_err(|_| errno::EFAULT)?;
    process
        .memory
        .write_u32(msg + 48, flags)
        .map_err(|_| errno::EFAULT)?;
    Ok(())
}

/// Returns the Linux socket type for `handle`.
fn socket_type(handle: &SocketHandle) -> i32 {
    match handle {
        SocketHandle::Inet(socket) => {
            if socket.is_datagram() {
                SOCK_DGRAM
            } else {
                SOCK_STREAM
            }
        }
        SocketHandle::Unix(socket) => match socket.kind() {
            UnixKind::Stream => SOCK_STREAM,
            UnixKind::Datagram => SOCK_DGRAM,
        },
    }
}

/// Encodes the value `getsockopt` reports for a supported option.
fn socket_option_value(level: i32, optname: i32, kind: i32) -> Option<Vec<u8>> {
    let int = |value: i32| value.to_le_bytes().to_vec();
    match (level, optname) {
        (SOL_SOCKET, SO_TYPE) => Some(int(kind)),
        (SOL_SOCKET, SO_ERROR) => Some(int(0)),
        (SOL_SOCKET, SO_RCVBUF) => Some(int(DEFAULT_SO_RCVBUF)),
        (SOL_SOCKET, SO_SNDBUF) => Some(int(DEFAULT_SO_SNDBUF)),
        (SOL_SOCKET, SO_REUSEADDR) | (SOL_SOCKET, SO_KEEPALIVE) => Some(int(0)),
        (SOL_SOCKET, SO_LINGER) => Some(vec![0u8; 8]),
        (SOL_SOCKET, SO_RCVTIMEO) | (SOL_SOCKET, SO_SNDTIMEO) => Some(vec![0u8; 16]),
        (IPPROTO_TCP, TCP_NODELAY)
        | (IPPROTO_TCP, TCP_KEEPIDLE)
        | (IPPROTO_TCP, TCP_KEEPINTVL)
        | (IPPROTO_TCP, TCP_KEEPCNT) => Some(int(0)),
        _ => None,
    }
}

/// A guest socket descriptor: the IPv4 bridge or a unix socket.
#[derive(Clone, Debug)]
enum SocketHandle {
    /// Loopback TCP or UDP socket.
    Inet(GuestSocket),
    /// AF_UNIX socket.
    Unix(UnixSocket),
}

/// Looks up the socket behind `fd`.
///
/// A closed descriptor is `EBADF`; an open non-socket descriptor is
/// `ENOTSOCK`, like Linux.
fn socket_handle(process: &Process, fd: i32) -> Result<SocketHandle, i32> {
    match process.fds.get(fd) {
        Some(FileDescriptor::Socket(socket)) => Ok(SocketHandle::Inet(socket.clone())),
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

/// Encodes a guest `sockaddr_in`.
fn encode_sockaddr_in(address: Option<SocketAddr>) -> [u8; SOCKADDR_IN_SIZE as usize] {
    let (ip, port) = match address {
        Some(SocketAddr::V4(v4)) => (*v4.ip(), v4.port()),
        Some(SocketAddr::V6(v6)) => (Ipv4Addr::UNSPECIFIED, v6.port()),
        None => (Ipv4Addr::UNSPECIFIED, 0),
    };
    let mut bytes = [0u8; SOCKADDR_IN_SIZE as usize];
    bytes[0..2].copy_from_slice(&(AF_INET as u16).to_le_bytes());
    bytes[2..4].copy_from_slice(&port.to_be_bytes());
    bytes[4..8].copy_from_slice(&ip.octets());
    bytes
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
    let bytes = encode_sockaddr_in(address);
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

    fn recv_retry(
        kernel: &mut Kernel<HeadlessHost>,
        process: &mut Process,
        nr: u64,
        args: [u64; 6],
    ) -> i64 {
        let mut result = -(errno::EAGAIN) as i64;
        for _ in 0..10_000 {
            result = call(kernel, process, nr, args);
            if result != -(errno::EAGAIN) as i64 {
                break;
            }
            std::thread::yield_now();
        }
        result
    }

    fn new_udp_socket(kernel: &mut Kernel<HeadlessHost>, process: &mut Process) -> i32 {
        call(
            kernel,
            process,
            nr::SOCKET,
            [
                AF_INET as u64,
                (SOCK_DGRAM | SOCK_NONBLOCK | SOCK_CLOEXEC) as u64,
                IPPROTO_UDP as u64,
                0,
                0,
                0,
            ],
        ) as i32
    }

    fn bound_udp(kernel: &mut Kernel<HeadlessHost>, process: &mut Process) -> (i32, u16) {
        let fd = new_udp_socket(kernel, process);
        assert!(fd >= 3);
        write_sockaddr_in(process, 0x1000, [127, 0, 0, 1], 0);
        assert_eq!(
            call(kernel, process, nr::BIND, [fd as u64, 0x1000, 16, 0, 0, 0]),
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

    fn write_iovec(process: &mut Process, at: u64, base: u64, len: u64) {
        let mut bytes = [0u8; 16];
        bytes[0..8].copy_from_slice(&base.to_le_bytes());
        bytes[8..16].copy_from_slice(&len.to_le_bytes());
        process.memory.write(at, &bytes).unwrap();
    }

    fn write_msghdr(
        process: &mut Process,
        at: u64,
        name: u64,
        namelen: i32,
        iov: u64,
        iovlen: u64,
    ) {
        let mut bytes = [0u8; MSGHDR_SIZE];
        bytes[0..8].copy_from_slice(&name.to_le_bytes());
        bytes[8..12].copy_from_slice(&namelen.to_le_bytes());
        bytes[16..24].copy_from_slice(&iov.to_le_bytes());
        bytes[24..32].copy_from_slice(&iovlen.to_le_bytes());
        process.memory.write(at, &bytes).unwrap();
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
                [AF_INET as u64, 3, 0, 0, 0, 0]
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
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SOCKET,
                [AF_INET as u64, SOCK_DGRAM as u64, IPPROTO_TCP as u64, 0, 0, 0]
            ),
            -(errno::EPROTONOSUPPORT) as i64
        );
        let datagram = new_udp_socket(&mut kernel, &mut process);
        assert!(datagram >= 3);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FCNTL,
                [datagram as u64, 1, 0, 0, 0, 0]
            ),
            FD_CLOEXEC as i64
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

    #[test]
    fn udp_datagrams_roundtrip_preserve_boundaries_and_honor_shutdown() {
        let (_temp, mut kernel, mut process) = setup("udp-datagrams");
        let (server, port) = bound_udp(&mut kernel, &mut process);
        assert_ne!(port, 0);
        let client = new_udp_socket(&mut kernel, &mut process);
        assert!(client >= 3);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FCNTL,
                [client as u64, 1, 0, 0, 0, 0]
            ),
            FD_CLOEXEC as i64
        );
        write_sockaddr_in(&mut process, 0x1000, [127, 0, 0, 1], port);

        // Empty queue reports EAGAIN instead of blocking.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RECVFROM,
                [server as u64, 0x1400, 16, 0, 0, 0]
            ),
            -(errno::EAGAIN) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::LISTEN,
                [server as u64, 1, 0, 0, 0, 0]
            ),
            -(errno::ENOTSUP) as i64
        );

        process.memory.write(0x1300, b"first").unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SENDTO,
                [client as u64, 0x1300, 5, 0, 0x1000, 16]
            ),
            5
        );
        process.memory.write(0x1320, b"second!").unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SENDTO,
                [client as u64, 0x1320, 7, 0, 0x1000, 16]
            ),
            7
        );

        process.memory.write_u32(0x1200, 16).unwrap();
        assert_eq!(
            recv_retry(
                &mut kernel,
                &mut process,
                nr::RECVFROM,
                [server as u64, 0x1400, 16, 0, 0x1100, 0x1200]
            ),
            5
        );
        let mut first = [0u8; 5];
        process.memory.read(0x1400, &mut first).unwrap();
        assert_eq!(&first, b"first");
        let mut sender = [0u8; 4];
        process.memory.read(0x1104, &mut sender).unwrap();
        assert_eq!(sender, [127, 0, 0, 1]);
        assert_eq!(process.memory.read_u32(0x1200).unwrap(), 16);

        // MSG_PEEK leaves the second datagram queued; MSG_TRUNC returns its
        // true length while copying only the buffer's share.
        assert_eq!(
            recv_retry(
                &mut kernel,
                &mut process,
                nr::RECVFROM,
                [server as u64, 0x1440, 3, MSG_PEEK as u64, 0, 0]
            ),
            3
        );
        assert_eq!(
            recv_retry(
                &mut kernel,
                &mut process,
                nr::RECVFROM,
                [server as u64, 0x1440, 3, MSG_TRUNC as u64, 0, 0]
            ),
            7
        );
        let mut truncated = [0u8; 3];
        process.memory.read(0x1440, &mut truncated).unwrap();
        assert_eq!(&truncated, b"sec");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RECVFROM,
                [server as u64, 0x1400, 16, 0, 0, 0]
            ),
            -(errno::EAGAIN) as i64
        );

        // connect records the default destination and lets write/sendto omit
        // an address.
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
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::GETPEERNAME,
                [client as u64, 0x1100, 0x1200, 0, 0, 0]
            ),
            0
        );
        let mut peer_port = [0u8; 2];
        process.memory.read(0x1102, &mut peer_port).unwrap();
        assert_eq!(u16::from_be_bytes(peer_port), port);
        process.memory.write(0x1360, b"connected").unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITE,
                [client as u64, 0x1360, 9, 0, 0, 0]
            ),
            9
        );
        assert_eq!(
            recv_retry(
                &mut kernel,
                &mut process,
                nr::RECVFROM,
                [server as u64, 0x1400, 16, 0, 0, 0]
            ),
            9
        );
        let mut connected = [0u8; 9];
        process.memory.read(0x1400, &mut connected).unwrap();
        assert_eq!(&connected, b"connected");

        // Shutdown is only valid on a connected datagram socket.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SHUTDOWN,
                [server as u64, SHUT_WR as u64, 0, 0, 0, 0]
            ),
            -(errno::ENOTCONN) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SHUTDOWN,
                [client as u64, SHUT_WR as u64, 0, 0, 0, 0]
            ),
            0
        );
        process.memory.write(0x1380, b"x").unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SENDTO,
                [client as u64, 0x1380, 1, 0, 0, 0]
            ),
            -(errno::EPIPE) as i64
        );
    }

    #[test]
    fn udp_addresses_are_restricted_to_loopback_and_unprivileged_ports() {
        let (_temp, mut kernel, mut process) = setup("udp-deny");
        let fd = new_udp_socket(&mut kernel, &mut process);
        assert!(fd >= 3);

        for (ip, port) in [
            ([192, 0, 2, 1], 5000u16),
            ([0, 0, 0, 0], 0u16),
            ([127, 0, 0, 1], 80u16),
        ] {
            write_sockaddr_in(&mut process, 0x1000, ip, port);
            assert_eq!(
                call(
                    &mut kernel,
                    &mut process,
                    nr::BIND,
                    [fd as u64, 0x1000, 16, 0, 0, 0]
                ),
                -(errno::EACCES) as i64
            );
            assert_eq!(
                call(
                    &mut kernel,
                    &mut process,
                    nr::CONNECT,
                    [fd as u64, 0x1000, 16, 0, 0, 0]
                ),
                -(errno::EACCES) as i64
            );
        }

        process.memory.write(0x1300, b"x").unwrap();
        for (ip, port) in [
            ([192, 0, 2, 1], 5000u16),
            ([127, 0, 0, 1], 0u16),
            ([127, 0, 0, 1], 1023u16),
        ] {
            write_sockaddr_in(&mut process, 0x1000, ip, port);
            assert_eq!(
                call(
                    &mut kernel,
                    &mut process,
                    nr::SENDTO,
                    [fd as u64, 0x1300, 1, 0, 0x1000, 16]
                ),
                -(errno::EACCES) as i64
            );
        }
        // Failed bind/connect/send never created a host socket.
        process.memory.write_u32(0x1200, 16).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::GETSOCKNAME,
                [fd as u64, 0x1100, 0x1200, 0, 0, 0]
            ),
            0
        );
        assert_eq!(process.memory.read_u32(0x1104).unwrap(), 0);
        assert_eq!(process.memory.read_u32(0x1100).unwrap() & 0xffff, AF_INET as u32);
    }

    #[test]
    fn udp_sendmsg_gathers_and_recvmsg_scatters() {
        let (_temp, mut kernel, mut process) = setup("udp-sendmsg");
        let (server, port) = bound_udp(&mut kernel, &mut process);
        let client = new_udp_socket(&mut kernel, &mut process);
        write_sockaddr_in(&mut process, 0x1000, [127, 0, 0, 1], port);

        process.memory.write(0x1400, b"hello").unwrap();
        process.memory.write(0x1410, b"world").unwrap();
        write_iovec(&mut process, 0x1500, 0x1400, 5);
        write_iovec(&mut process, 0x1510, 0x1410, 5);
        write_msghdr(&mut process, 0x1600, 0x1000, 16, 0x1500, 2);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SENDMSG,
                [client as u64, 0x1600, 0, 0, 0, 0]
            ),
            10
        );

        write_iovec(&mut process, 0x1700, 0x1800, 4);
        write_iovec(&mut process, 0x1710, 0x1810, 6);
        write_msghdr(&mut process, 0x1900, 0x1a00, 16, 0x1700, 2);
        assert_eq!(
            recv_retry(
                &mut kernel,
                &mut process,
                nr::RECVMSG,
                [server as u64, 0x1900, 0, 0, 0, 0]
            ),
            10
        );
        let mut left = [0u8; 4];
        let mut right = [0u8; 6];
        process.memory.read(0x1800, &mut left).unwrap();
        process.memory.read(0x1810, &mut right).unwrap();
        assert_eq!(&left, b"hell");
        assert_eq!(&right, b"oworld");
        assert_eq!(process.memory.read_u32(0x1908).unwrap(), 16);
        assert_eq!(process.memory.read_u32(0x1900 + 48).unwrap(), 0);
        assert_eq!(process.memory.read_u64(0x1900 + 40).unwrap(), 0);
        let mut sender_ip = [0u8; 4];
        process.memory.read(0x1a04, &mut sender_ip).unwrap();
        assert_eq!(sender_ip, [127, 0, 0, 1]);

        // Nothing queued: recvmsg reports EAGAIN.
        write_msghdr(&mut process, 0x1900, 0, 0, 0x1700, 2);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RECVMSG,
                [server as u64, 0x1900, 0, 0, 0, 0]
            ),
            -(errno::EAGAIN) as i64
        );

        // Truncation sets MSG_TRUNC in msg_flags and returns the full length
        // when MSG_TRUNC is requested.
        process.memory.write(0x1420, b"abcdef").unwrap();
        write_iovec(&mut process, 0x1500, 0x1420, 6);
        write_msghdr(&mut process, 0x1600, 0x1000, 16, 0x1500, 1);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SENDMSG,
                [client as u64, 0x1600, 0, 0, 0, 0]
            ),
            6
        );
        write_iovec(&mut process, 0x1700, 0x1800, 3);
        write_msghdr(&mut process, 0x1900, 0, 0, 0x1700, 1);
        assert_eq!(
            recv_retry(
                &mut kernel,
                &mut process,
                nr::RECVMSG,
                [server as u64, 0x1900, MSG_TRUNC as u64, 0, 0, 0]
            ),
            6
        );
        assert_eq!(
            process.memory.read_u32(0x1900 + 48).unwrap(),
            MSG_TRUNC as u32
        );
        let mut truncated = [0u8; 3];
        process.memory.read(0x1800, &mut truncated).unwrap();
        assert_eq!(&truncated, b"abc");

        // Malformed msghdr/iovec arguments are rejected cleanly.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SENDMSG,
                [client as u64, 0xDEAD_0000, 0, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
        write_msghdr(&mut process, 0x1b00, 0, 0, 0x1500, MAX_IOV + 1);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SENDMSG,
                [client as u64, 0x1b00, 0, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        write_msghdr(&mut process, 0x1b00, 0, 0, 0xDEAD_0000, 1);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SENDMSG,
                [client as u64, 0x1b00, 0, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
        write_iovec(&mut process, 0x1500, 0xDEAD_0000, 5);
        write_msghdr(&mut process, 0x1b00, 0, 0, 0x1500, 1);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SENDMSG,
                [client as u64, 0x1b00, 0, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
    }

    #[test]
    fn unix_stream_sendmsg_and_recvmsg_scatter_and_honor_peek() {
        let (_temp, mut kernel, mut process) = setup("unix-sendmsg-stream");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SOCKETPAIR,
                [AF_UNIX as u64, SOCK_STREAM as u64, 0, 0x1000, 0, 0]
            ),
            0
        );
        let (left, right) = read_pair(&process, 0x1000);

        // Empty stream reports EAGAIN through recvmsg.
        write_iovec(&mut process, 0x1400, 0x1500, 1);
        write_iovec(&mut process, 0x1410, 0x1510, 5);
        write_msghdr(&mut process, 0x1600, 0, 0, 0x1400, 2);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RECVMSG,
                [right as u64, 0x1600, 0, 0, 0, 0]
            ),
            -(errno::EAGAIN) as i64
        );

        process.memory.write(0x1200, b"ab").unwrap();
        process.memory.write(0x1210, b"cdef").unwrap();
        write_iovec(&mut process, 0x1100, 0x1200, 2);
        write_iovec(&mut process, 0x1110, 0x1210, 4);
        write_msghdr(&mut process, 0x1300, 0, 0, 0x1100, 2);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SENDMSG,
                [left as u64, 0x1300, 0, 0, 0, 0]
            ),
            6
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RECVMSG,
                [right as u64, 0x1600, 0, 0, 0, 0]
            ),
            6
        );
        let mut first = [0u8; 1];
        let mut rest = [0u8; 5];
        process.memory.read(0x1500, &mut first).unwrap();
        process.memory.read(0x1510, &mut rest).unwrap();
        assert_eq!(&first, b"a");
        assert_eq!(&rest, b"bcdef");
        assert_eq!(process.memory.read_u32(0x1600 + 48).unwrap(), 0);
        assert_eq!(process.memory.read_u64(0x1600 + 40).unwrap(), 0);

        // MSG_PEEK on a unix stream leaves data queued.
        process.memory.write(0x1220, b"xy").unwrap();
        write_iovec(&mut process, 0x1120, 0x1220, 2);
        write_msghdr(&mut process, 0x1320, 0, 0, 0x1120, 1);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SENDMSG,
                [left as u64, 0x1320, 0, 0, 0, 0]
            ),
            2
        );
        write_iovec(&mut process, 0x1420, 0x1520, 2);
        write_msghdr(&mut process, 0x1620, 0, 0, 0x1420, 1);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RECVMSG,
                [right as u64, 0x1620, MSG_PEEK as u64, 0, 0, 0]
            ),
            2
        );
        let mut peeked = [0u8; 2];
        process.memory.read(0x1520, &mut peeked).unwrap();
        assert_eq!(&peeked, b"xy");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RECVMSG,
                [right as u64, 0x1620, 0, 0, 0, 0]
            ),
            2
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RECVMSG,
                [right as u64, 0x1620, 0, 0, 0, 0]
            ),
            -(errno::EAGAIN) as i64
        );
    }

    #[test]
    fn unix_datagram_sendmsg_and_recvmsg_report_truncation() {
        let (_temp, mut kernel, mut process) = setup("unix-sendmsg-dgram");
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
        process.memory.write(0x1200, b"abc").unwrap();
        process.memory.write(0x1210, b"de").unwrap();
        write_iovec(&mut process, 0x1100, 0x1200, 3);
        write_iovec(&mut process, 0x1110, 0x1210, 2);
        write_msghdr(&mut process, 0x1300, 0, 0, 0x1100, 2);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SENDMSG,
                [left as u64, 0x1300, 0, 0, 0, 0]
            ),
            5
        );

        write_iovec(&mut process, 0x1400, 0x1500, 3);
        write_msghdr(&mut process, 0x1600, 0, 0, 0x1400, 1);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RECVMSG,
                [right as u64, 0x1600, MSG_TRUNC as u64, 0, 0, 0]
            ),
            5
        );
        let mut data = [0u8; 3];
        process.memory.read(0x1500, &mut data).unwrap();
        assert_eq!(&data, b"abc");
        assert_eq!(
            process.memory.read_u32(0x1600 + 48).unwrap(),
            MSG_TRUNC as u32
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RECVMSG,
                [right as u64, 0x1600, 0, 0, 0, 0]
            ),
            -(errno::EAGAIN) as i64
        );
    }

    #[test]
    fn tcp_sendmsg_and_recvmsg_transfer_scattered_data() {
        let (_temp, mut kernel, mut process) = setup("tcp-sendmsg");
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

        process.memory.write(0x1300, b"ping").unwrap();
        process.memory.write(0x1310, b"pong").unwrap();
        write_iovec(&mut process, 0x1400, 0x1300, 4);
        write_iovec(&mut process, 0x1410, 0x1310, 4);
        write_msghdr(&mut process, 0x1500, 0, 0, 0x1400, 2);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SENDMSG,
                [client as u64, 0x1500, 0, 0, 0, 0]
            ),
            8
        );
        write_iovec(&mut process, 0x1600, 0x1700, 3);
        write_iovec(&mut process, 0x1610, 0x1710, 5);
        write_msghdr(&mut process, 0x1800, 0, 0, 0x1600, 2);
        let mut read = -(errno::EAGAIN) as i64;
        for _ in 0..10_000 {
            read = call(
                &mut kernel,
                &mut process,
                nr::RECVMSG,
                [accepted as u64, 0x1800, 0, 0, 0, 0],
            );
            if read != -(errno::EAGAIN) as i64 {
                break;
            }
            std::thread::yield_now();
        }
        assert_eq!(read, 8);
        let mut left = [0u8; 3];
        let mut right = [0u8; 5];
        process.memory.read(0x1700, &mut left).unwrap();
        process.memory.read(0x1710, &mut right).unwrap();
        assert_eq!(&left, b"pin");
        assert_eq!(&right, b"gpong");
    }

    fn get_sockopt(
        kernel: &mut Kernel<HeadlessHost>,
        process: &mut Process,
        fd: i32,
        level: i32,
        optname: i32,
        value: u64,
        len: u32,
    ) -> (i64, u32) {
        process.memory.write_u32(0x1f00, len).unwrap();
        let result = call(
            kernel,
            process,
            nr::GETSOCKOPT,
            [
                fd as u64,
                level as u64,
                optname as u64,
                value,
                0x1f00,
                0,
            ],
        );
        (result, process.memory.read_u32(0x1f00).unwrap())
    }

    #[test]
    fn getsockopt_reports_supported_values_and_validation() {
        let (_temp, mut kernel, mut process) = setup("getsockopt");
        let tcp = new_socket(&mut kernel, &mut process);
        let udp = new_udp_socket(&mut kernel, &mut process);
        let unix_dgram = call(
            &mut kernel,
            &mut process,
            nr::SOCKET,
            [AF_UNIX as u64, SOCK_DGRAM as u64, 0, 0, 0, 0],
        ) as i32;
        assert!(tcp >= 3 && udp >= 3 && unix_dgram >= 3);

        let result = get_sockopt(&mut kernel, &mut process, tcp, SOL_SOCKET, SO_TYPE, 0x1e00, 4);
        assert_eq!(result, (0, 4));
        assert_eq!(process.memory.read_u32(0x1e00).unwrap() as i32, SOCK_STREAM);
        let result = get_sockopt(&mut kernel, &mut process, udp, SOL_SOCKET, SO_TYPE, 0x1e00, 4);
        assert_eq!(result, (0, 4));
        assert_eq!(process.memory.read_u32(0x1e00).unwrap() as i32, SOCK_DGRAM);
        let result = get_sockopt(&mut kernel, &mut process, unix_dgram, SOL_SOCKET, SO_TYPE, 0x1e00, 4);
        assert_eq!(result, (0, 4));
        assert_eq!(process.memory.read_u32(0x1e00).unwrap() as i32, SOCK_DGRAM);

        assert_eq!(get_sockopt(&mut kernel, &mut process, tcp, SOL_SOCKET, SO_ERROR, 0x1e00, 4), (0, 4));
        assert_eq!(process.memory.read_u32(0x1e00).unwrap(), 0);
        assert_eq!(get_sockopt(&mut kernel, &mut process, tcp, SOL_SOCKET, SO_RCVBUF, 0x1e00, 4), (0, 4));
        assert_eq!(
            process.memory.read_u32(0x1e00).unwrap() as i32,
            DEFAULT_SO_RCVBUF
        );
        assert_eq!(get_sockopt(&mut kernel, &mut process, tcp, SOL_SOCKET, SO_SNDBUF, 0x1e00, 4), (0, 4));
        assert_eq!(
            process.memory.read_u32(0x1e00).unwrap() as i32,
            DEFAULT_SO_SNDBUF
        );
        assert_eq!(get_sockopt(&mut kernel, &mut process, tcp, SOL_SOCKET, SO_REUSEADDR, 0x1e00, 4), (0, 4));
        assert_eq!(process.memory.read_u32(0x1e00).unwrap(), 0);
        assert_eq!(get_sockopt(&mut kernel, &mut process, tcp, SOL_SOCKET, SO_LINGER, 0x1e00, 8), (0, 8));
        assert_eq!(process.memory.read_u64(0x1e00).unwrap(), 0);
        assert_eq!(get_sockopt(&mut kernel, &mut process, tcp, IPPROTO_TCP, TCP_NODELAY, 0x1e00, 4), (0, 4));
        assert_eq!(process.memory.read_u32(0x1e00).unwrap(), 0);

        assert_eq!(
            get_sockopt(&mut kernel, &mut process, tcp, SOL_SOCKET, 999, 0x1e00, 4).0,
            -(errno::ENOPROTOOPT) as i64
        );
        assert_eq!(
            get_sockopt(&mut kernel, &mut process, tcp, SOL_SOCKET, SO_TYPE, 0x1e00, 2).0,
            -(errno::EINVAL) as i64
        );
        process.memory.write_u32(0x1f00, 4).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::GETSOCKOPT,
                [tcp as u64, SOL_SOCKET as u64, SO_TYPE as u64, 0x1e00, 0xDEAD_0000, 0]
            ),
            -(errno::EFAULT) as i64
        );
        assert_eq!(
            get_sockopt(&mut kernel, &mut process, tcp, SOL_SOCKET, SO_TYPE, 0xDEAD_0000, 4).0,
            -(errno::EFAULT) as i64
        );
        assert_eq!(
            get_sockopt(&mut kernel, &mut process, 1, SOL_SOCKET, SO_TYPE, 0x1e00, 4).0,
            -(errno::ENOTSOCK) as i64
        );
        assert_eq!(
            get_sockopt(&mut kernel, &mut process, 99, SOL_SOCKET, SO_TYPE, 0x1e00, 4).0,
            -(errno::EBADF) as i64
        );
    }
}
