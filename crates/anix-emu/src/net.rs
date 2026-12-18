//! Loopback socket bridge.
//!
//! [`LoopbackBridge`] binds a loopback listener on an ephemeral port and
//! [`exchange`] connects, sends bytes and reads the reply. [`GuestSocket`] is
//! the guest-facing IPv4 socket: every bind, connect and datagram destination
//! is restricted to `127.0.0.1` and an unprivileged port, so the guest can
//! talk to services on the loopback interface and nothing else. This is the
//! host side of the plan's "User-mode networking bridge for guest sockets"
//! (`docs/ios-rescope-plan.md`, "Runtime and userland").
//!
//! The guest IPv4 socket subset is TCP and UDP over IPv4 only:
//! `AF_INET`/`SOCK_STREAM` and `AF_INET`/`SOCK_DGRAM`. `AF_UNIX` stream and
//! datagram sockets are served separately from the in-memory namespace in
//! [`crate::unix`]; raw sockets are not translated and return an error from
//! the syscall layer.
//!
//! Datagram receives never block: an empty queue reports
//! [`std::io::ErrorKind::WouldBlock`] (`EAGAIN` in the guest) and the guest
//! polls first. A received datagram is read from the host in full so its
//! boundary and true length are preserved, then at most the guest buffer's
//! length is copied into it.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::{Arc, Mutex, MutexGuard};

/// The only address guest sockets may bind or connect to.
pub const LOOPBACK: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 1);
/// Lowest TCP or UDP port an unprivileged guest may bind or reach.
pub const MIN_PORT: u16 = 1024;

/// Largest IPv4 UDP payload, including the UDP header, used to drain a host
/// datagram without truncating it before the guest copy.
const MAX_UDP_DATAGRAM: usize = 65_535;

/// A loopback TCP listener for guest sockets.
#[derive(Debug)]
pub struct LoopbackBridge {
    listener: TcpListener,
}

impl LoopbackBridge {
    /// Binds a listener to an ephemeral port on `127.0.0.1`.
    pub fn bind() -> io::Result<Self> {
        let listener = TcpListener::bind((LOOPBACK, 0))?;
        Ok(Self { listener })
    }

    /// The bound address.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Accepts one connection.
    pub fn accept(&self) -> io::Result<TcpStream> {
        self.listener.accept().map(|(stream, _)| stream)
    }
}

/// Connects to a loopback address.
pub fn connect(addr: SocketAddr) -> io::Result<TcpStream> {
    TcpStream::connect(addr)
}

/// Sends `request` to `addr` and returns everything the peer writes back.
pub fn exchange(addr: SocketAddr, request: &[u8]) -> io::Result<Vec<u8>> {
    let mut stream = connect(addr)?;
    stream.write_all(request)?;
    stream.shutdown(Shutdown::Write)?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response)?;
    Ok(response)
}

fn lock(state: &Arc<Mutex<InetState>>) -> MutexGuard<'_, InetState> {
    state.lock().unwrap_or_else(|poison| poison.into_inner())
}

#[derive(Debug)]
enum SocketState {
    /// Created but neither bound nor connected.
    Unbound,
    /// Bound and listening; `pending` queues accepted connections so `poll`
    /// does not lose one.
    Listening {
        listener: TcpListener,
        pending: VecDeque<TcpStream>,
    },
    /// Connected to a peer.
    Connected(TcpStream),
}

/// State of a guest UDP socket.
#[derive(Debug, Default)]
struct DatagramState {
    /// The host socket, created lazily on the first bind, connect or send so
    /// an untouched socket still reports no local address.
    socket: Option<UdpSocket>,
    /// The peer set by `connect`.
    peer: Option<SocketAddr>,
    /// `shutdown(SHUT_RD)` was requested.
    shutdown_read: bool,
    /// `shutdown(SHUT_WR)` was requested.
    shutdown_write: bool,
}

impl DatagramState {
    /// Returns the host socket, binding it to an ephemeral loopback port when
    /// it does not exist yet.
    fn ensure_socket(&mut self) -> io::Result<&mut UdpSocket> {
        if self.socket.is_none() {
            let socket = UdpSocket::bind((LOOPBACK, 0))?;
            socket.set_nonblocking(true)?;
            self.socket = Some(socket);
        }
        Ok(self.socket.as_mut().expect("socket was just installed"))
    }
}

#[derive(Debug)]
enum InetState {
    Stream(SocketState),
    Datagram(DatagramState),
}

/// The result of receiving from a guest IPv4 socket.
#[derive(Clone, Copy, Debug)]
pub struct Received {
    /// Bytes copied into the caller's buffer.
    pub copied: usize,
    /// True length of the stream read or datagram before guest truncation.
    pub full_len: usize,
    /// Peer or sender address, when the socket has one.
    pub peer: Option<SocketAddr>,
}

/// A guest IPv4 socket (TCP stream or UDP datagram) shared by `dup`ed
/// descriptors.
///
/// All operations are non-blocking once the socket is listening or
/// connected: a call that would wait fails with
/// [`std::io::ErrorKind::WouldBlock`] and the guest is expected to poll.
#[derive(Clone, Debug)]
pub struct GuestSocket(Arc<Mutex<InetState>>);

impl GuestSocket {
    /// Creates an unbound TCP stream socket.
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(InetState::Stream(SocketState::Unbound))))
    }

    /// Creates an unbound UDP datagram socket.
    pub fn new_datagram() -> Self {
        Self(Arc::new(Mutex::new(InetState::Datagram(
            DatagramState::default(),
        ))))
    }

    /// True for a UDP datagram socket, false for a TCP stream socket.
    pub fn is_datagram(&self) -> bool {
        matches!(*lock(&self.0), InetState::Datagram(_))
    }

    /// Binds to `addr`, which must be `127.0.0.1` with a port of 0 or at
    /// least [`MIN_PORT`].
    pub fn bind(&self, addr: SocketAddr) -> io::Result<()> {
        ensure_allowed(&addr, true)?;
        let mut state = lock(&self.0);
        match &mut *state {
            InetState::Stream(stream) => {
                if !matches!(*stream, SocketState::Unbound) {
                    return Err(io::Error::from_raw_os_error(libc::EINVAL));
                }
                let listener = TcpListener::bind(addr)?;
                *stream = SocketState::Listening {
                    listener,
                    pending: VecDeque::new(),
                };
                Ok(())
            }
            InetState::Datagram(udp) => {
                if udp.socket.is_some() {
                    return Err(io::Error::from_raw_os_error(libc::EINVAL));
                }
                let socket = UdpSocket::bind(addr)?;
                socket.set_nonblocking(true)?;
                udp.socket = Some(socket);
                Ok(())
            }
        }
    }

    /// Marks the stream socket listening. `backlog` is ignored because the
    /// host listener keeps its own queue; the argument is documented, not
    /// honored. Datagram sockets report `EOPNOTSUPP`.
    pub fn listen(&self, backlog: i32) -> io::Result<()> {
        let _ = backlog;
        let mut state = lock(&self.0);
        match &mut *state {
            InetState::Stream(stream) => match stream {
                SocketState::Listening { listener, .. } => {
                    listener.set_nonblocking(true)?;
                    Ok(())
                }
                SocketState::Unbound => Err(io::Error::from_raw_os_error(libc::EINVAL)),
                _ => Err(io::Error::from_raw_os_error(libc::EINVAL)),
            },
            InetState::Datagram(_) => Err(io::Error::from_raw_os_error(libc::EOPNOTSUPP)),
        }
    }

    /// Connects to `addr`, which must be `127.0.0.1` with a port of at least
    /// [`MIN_PORT`].
    ///
    /// Stream connect may wait briefly for the loopback handshake; the
    /// returned stream is non-blocking. Datagram connect only records the
    /// default destination and filter.
    pub fn connect(&self, addr: SocketAddr) -> io::Result<()> {
        ensure_allowed(&addr, false)?;
        let mut state = lock(&self.0);
        match &mut *state {
            InetState::Stream(stream) => match stream {
                SocketState::Unbound => {
                    let stream_socket = TcpStream::connect(addr)?;
                    stream_socket.set_nonblocking(true)?;
                    *stream = SocketState::Connected(stream_socket);
                    Ok(())
                }
                SocketState::Connected(_) => Err(io::Error::from_raw_os_error(libc::EISCONN)),
                _ => Err(io::Error::from_raw_os_error(libc::EINVAL)),
            },
            InetState::Datagram(udp) => {
                {
                    let socket = udp.ensure_socket()?;
                    socket.connect(addr)?;
                }
                udp.peer = Some(addr);
                udp.shutdown_read = false;
                udp.shutdown_write = false;
                Ok(())
            }
        }
    }

    /// Accepts a connection on a listening stream socket.
    pub fn accept(&self) -> io::Result<TcpStream> {
        let mut state = lock(&self.0);
        match &mut *state {
            InetState::Stream(stream) => match stream {
                SocketState::Listening { listener, pending } => {
                    if let Some(stream) = pending.pop_front() {
                        return Ok(stream);
                    }
                    let (stream, _) = listener.accept()?;
                    stream.set_nonblocking(true)?;
                    Ok(stream)
                }
                _ => Err(io::Error::from_raw_os_error(libc::EINVAL)),
            },
            InetState::Datagram(_) => Err(io::Error::from_raw_os_error(libc::EOPNOTSUPP)),
        }
    }

    /// Receives bytes or one datagram, returning truncation details and peer.
    pub fn receive(&self, buf: &mut [u8], peek: bool) -> io::Result<Received> {
        let mut state = lock(&self.0);
        match &mut *state {
            InetState::Stream(stream) => match stream {
                SocketState::Connected(stream) => {
                    let result = if peek { stream.peek(buf) } else { stream.read(buf) };
                    let copied = result?;
                    let peer = stream.peer_addr().ok();
                    Ok(Received {
                        copied,
                        full_len: copied,
                        peer,
                    })
                }
                _ => Err(io::Error::from_raw_os_error(libc::ENOTCONN)),
            },
            InetState::Datagram(udp) => receive_datagram(udp, buf, peek),
        }
    }

    /// Reads from a connected stream or receives a datagram.
    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        Ok(self.receive(buf, false)?.copied)
    }

    /// Peeks at stream data or a queued datagram without consuming it.
    pub fn peek(&self, buf: &mut [u8]) -> io::Result<usize> {
        Ok(self.receive(buf, true)?.copied)
    }

    /// Writes to a connected stream or sends a datagram to the connected peer.
    pub fn write(&self, data: &[u8]) -> io::Result<usize> {
        let mut state = lock(&self.0);
        match &mut *state {
            InetState::Stream(stream) => match stream {
                SocketState::Connected(stream) => stream.write(data),
                _ => Err(io::Error::from_raw_os_error(libc::ENOTCONN)),
            },
            InetState::Datagram(udp) => send_datagram(udp, data, None),
        }
    }

    /// Sends to `target` for a datagram socket, or writes a stream socket
    /// while ignoring `target`.
    pub fn send_to(&self, data: &[u8], target: Option<SocketAddr>) -> io::Result<usize> {
        let mut state = lock(&self.0);
        match &mut *state {
            InetState::Stream(stream) => match stream {
                SocketState::Connected(stream) => stream.write(data),
                _ => Err(io::Error::from_raw_os_error(libc::ENOTCONN)),
            },
            InetState::Datagram(udp) => send_datagram(udp, data, target),
        }
    }

    /// Shuts down part or all of a connected stream or datagram socket.
    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        let mut state = lock(&self.0);
        match &mut *state {
            InetState::Stream(stream) => match stream {
                SocketState::Connected(stream) => stream.shutdown(how),
                _ => Err(io::Error::from_raw_os_error(libc::ENOTCONN)),
            },
            InetState::Datagram(udp) => {
                if udp.peer.is_none() {
                    return Err(io::Error::from_raw_os_error(libc::ENOTCONN));
                }
                match how {
                    Shutdown::Read => udp.shutdown_read = true,
                    Shutdown::Write => udp.shutdown_write = true,
                    Shutdown::Both => {
                        udp.shutdown_read = true;
                        udp.shutdown_write = true;
                    }
                }
                Ok(())
            }
        }
    }

    /// The local address, or `None` for an untouched socket.
    pub fn local_addr(&self) -> io::Result<Option<SocketAddr>> {
        let state = lock(&self.0);
        match &*state {
            InetState::Stream(SocketState::Listening { listener, .. }) => {
                listener.local_addr().map(Some)
            }
            InetState::Stream(SocketState::Connected(stream)) => stream.local_addr().map(Some),
            InetState::Stream(SocketState::Unbound) => Ok(None),
            InetState::Datagram(udp) => match &udp.socket {
                Some(socket) => socket.local_addr().map(Some),
                None => Ok(None),
            },
        }
    }

    /// The peer address, or `None` when not connected.
    pub fn peer_addr(&self) -> io::Result<Option<SocketAddr>> {
        let state = lock(&self.0);
        match &*state {
            InetState::Stream(SocketState::Connected(stream)) => stream.peer_addr().map(Some),
            InetState::Stream(_) => Ok(None),
            InetState::Datagram(udp) => Ok(udp.peer),
        }
    }

    /// True when a read, accept or datagram receive would make progress.
    ///
    /// A listening socket accepts one pending connection into its queue so a
    /// following `accept` cannot lose it.
    pub fn poll_readable(&self) -> bool {
        let mut state = lock(&self.0);
        match &mut *state {
            InetState::Stream(stream) => match stream {
                SocketState::Connected(stream) => {
                    let mut probe = [0u8; 1];
                    match stream.peek(&mut probe) {
                        Ok(_) => true,
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => false,
                        Err(_) => true,
                    }
                }
                SocketState::Listening { listener, pending } => {
                    if !pending.is_empty() {
                        return true;
                    }
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if stream.set_nonblocking(true).is_ok() {
                                pending.push_back(stream);
                            }
                            true
                        }
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => false,
                        Err(_) => true,
                    }
                }
                SocketState::Unbound => false,
            },
            InetState::Datagram(udp) => {
                if udp.shutdown_read {
                    return true;
                }
                let Some(socket) = udp.socket.as_ref() else {
                    return false;
                };
                let mut probe = [0u8; 1];
                match socket.peek_from(&mut probe) {
                    Ok(_) => true,
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => false,
                    Err(_) => true,
                }
            }
        }
    }

    /// True when a write or send would make progress.
    ///
    /// This is optimistic for connected stream sockets: the host send buffer
    /// is assumed to have room, and a later write may still return
    /// `WouldBlock`. Datagram sockets are writable until shut down for
    /// writing.
    pub fn poll_writable(&self) -> bool {
        match &*lock(&self.0) {
            InetState::Stream(SocketState::Connected(_)) => true,
            InetState::Stream(_) => false,
            InetState::Datagram(udp) => !udp.shutdown_write,
        }
    }
}

impl Default for GuestSocket {
    fn default() -> Self {
        Self::new()
    }
}

impl GuestSocket {
    /// Wraps an already-accepted connection as a non-blocking guest socket.
    pub fn from_stream(stream: TcpStream) -> io::Result<Self> {
        stream.set_nonblocking(true)?;
        Ok(Self(Arc::new(Mutex::new(InetState::Stream(
            SocketState::Connected(stream),
        )))))
    }
}

/// Receives one datagram under the lock, draining it fully from the host.
fn receive_datagram(
    udp: &DatagramState,
    buf: &mut [u8],
    peek: bool,
) -> io::Result<Received> {
    if udp.shutdown_read {
        return Ok(Received {
            copied: 0,
            full_len: 0,
            peer: udp.peer,
        });
    }
    let Some(socket) = udp.socket.as_ref() else {
        return Err(io::Error::from(io::ErrorKind::WouldBlock));
    };
    let mut host = vec![0u8; MAX_UDP_DATAGRAM];
    let (length, peer) = if peek {
        socket.peek_from(&mut host)?
    } else {
        socket.recv_from(&mut host)?
    };
    let copied = length.min(buf.len());
    buf[..copied].copy_from_slice(&host[..copied]);
    Ok(Received {
        copied,
        full_len: length,
        peer: Some(peer),
    })
}

/// Sends one datagram to `target` or the connected peer.
fn send_datagram(
    udp: &mut DatagramState,
    data: &[u8],
    target: Option<SocketAddr>,
) -> io::Result<usize> {
    if udp.shutdown_write {
        return Err(io::Error::from_raw_os_error(libc::EPIPE));
    }
    if let Some(addr) = target {
        ensure_allowed(&addr, false)?;
    }
    let destination = match target.or(udp.peer) {
        Some(addr) => addr,
        None => return Err(io::Error::from_raw_os_error(libc::EDESTADDRREQ)),
    };
    let connected_to_peer = udp.peer.is_some() && (target.is_none() || target == udp.peer);
    let socket = udp.ensure_socket()?;
    if connected_to_peer {
        // A connected datagram socket rejects sendto() with an explicit
        // destination on Darwin; use send() for the recorded peer.
        return socket.send(data);
    }
    socket.send_to(data, destination)
}

fn ensure_loopback(addr: &SocketAddr) -> io::Result<()> {
    match addr.ip() {
        IpAddr::V4(ip) if ip == LOOPBACK => Ok(()),
        _ => Err(io::Error::from_raw_os_error(libc::EACCES)),
    }
}

/// Confines `addr` to loopback and an unprivileged port. Bind ports may be
/// zero to request an ephemeral port; peers may not use port zero.
fn ensure_allowed(addr: &SocketAddr, allow_zero_port: bool) -> io::Result<()> {
    ensure_loopback(addr)?;
    let port = addr.port();
    if port < MIN_PORT && !(allow_zero_port && port == 0) {
        return Err(io::Error::from_raw_os_error(libc::EACCES));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn loopback_exchanges_bytes() {
        let bridge = LoopbackBridge::bind().expect("bind loopback");
        let addr = bridge.local_addr().expect("local addr");
        let server = thread::spawn(move || {
            let mut stream = bridge.accept().expect("accept");
            let mut request = Vec::new();
            stream.read_to_end(&mut request).expect("read request");
            stream.write_all(&request).expect("echo");
            request
        });

        let response = exchange(addr, b"hello loopback").expect("exchange");
        assert_eq!(response, b"hello loopback");
        assert_eq!(server.join().expect("server thread"), b"hello loopback");
    }

    #[test]
    fn connects_to_the_bound_port() {
        let bridge = LoopbackBridge::bind().expect("bind loopback");
        let addr = bridge.local_addr().expect("local addr");
        assert_eq!(addr.ip().to_string(), "127.0.0.1");
        let client = connect(addr).expect("connect");
        let _accepted = bridge.accept().expect("accept");
        drop(client);
    }

    fn wait_until(mut condition: impl FnMut() -> bool) -> bool {
        for _ in 0..10_000 {
            if condition() {
                return true;
            }
            std::thread::yield_now();
        }
        false
    }

    #[test]
    fn guest_socket_binds_listens_and_accepts() {
        let server = GuestSocket::new();
        server
            .bind(SocketAddr::from((LOOPBACK, 0)))
            .expect("bind loopback");
        server.listen(1).expect("listen");
        let addr = server.local_addr().unwrap().expect("bound address");
        assert_eq!(addr.ip(), IpAddr::V4(LOOPBACK));

        let client = GuestSocket::new();
        client.connect(addr).expect("connect loopback");
        assert!(wait_until(|| server.poll_readable()));
        let accepted = server.accept().expect("accept queued connection");
        assert!(accepted.peer_addr().is_ok());
        assert!(client.poll_writable());

        // A read with no data yet would block: the subset reports it.
        let mut buf = [0u8; 4];
        match client.read(&mut buf) {
            Err(err) => assert_eq!(err.kind(), io::ErrorKind::WouldBlock),
            Ok(_) => {}
        }
    }

    #[test]
    fn guest_sockets_refuse_non_loopback_addresses() {
        let socket = GuestSocket::new();
        let wildcard = SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0));
        assert_eq!(
            socket.bind(wildcard).unwrap_err().raw_os_error(),
            Some(libc::EACCES)
        );
        let external = SocketAddr::from(([192, 0, 2, 1], 80));
        assert_eq!(
            socket.connect(external).unwrap_err().raw_os_error(),
            Some(libc::EACCES)
        );
        // Privileged ports are refused before touching the host.
        let privileged = SocketAddr::from((LOOPBACK, 80));
        assert_eq!(
            socket.bind(privileged).unwrap_err().raw_os_error(),
            Some(libc::EACCES)
        );
        assert_eq!(
            socket.connect(privileged).unwrap_err().raw_os_error(),
            Some(libc::EACCES)
        );
    }

    #[test]
    fn accept_without_a_connection_would_block() {
        let server = GuestSocket::new();
        server
            .bind(SocketAddr::from((LOOPBACK, 0)))
            .expect("bind loopback");
        server.listen(1).expect("listen");
        let err = server.accept().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        assert!(!server.poll_readable());
    }

    #[test]
    fn guest_datagrams_preserve_boundaries_and_report_truncation() {
        let server = GuestSocket::new_datagram();
        assert!(server.is_datagram());
        server
            .bind(SocketAddr::from((LOOPBACK, 0)))
            .expect("bind loopback");
        let addr = server.local_addr().unwrap().expect("bound address");
        assert_eq!(addr.ip(), IpAddr::V4(LOOPBACK));
        assert_ne!(addr.port(), 0);

        let client = GuestSocket::new_datagram();
        assert_eq!(
            client.write(b"x").unwrap_err().raw_os_error(),
            Some(libc::EDESTADDRREQ)
        );
        assert_eq!(client.send_to(b"world", Some(addr)).expect("send"), 5);
        assert_eq!(client.send_to(b"second", Some(addr)).expect("send"), 6);

        assert!(wait_until(|| server.poll_readable()));
        let mut small = [0u8; 3];
        let peeked = server.receive(&mut small, true).expect("peek");
        assert_eq!(peeked.copied, 3);
        assert_eq!(peeked.full_len, 5);
        assert_eq!(&small, b"wor");
        assert_eq!(peeked.peer.map(|peer| peer.port()), Some(client.local_addr().unwrap().unwrap().port()));

        let first = server.receive(&mut small, false).expect("recv");
        assert_eq!(first.copied, 3);
        assert_eq!(first.full_len, 5);
        // The next datagram is still there, unconcatenated. Host UDP delivery
        // is asynchronous, so wait for the second datagram to arrive.
        let mut large = [0u8; 16];
        assert!(wait_until(|| server.poll_readable()));
        let second = server.receive(&mut large, false).expect("recv second");
        assert_eq!(second.copied, 6);
        assert_eq!(&large[..6], b"second");
        assert_eq!(
            server.receive(&mut large, false).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );

        // Connected datagrams use the recorded peer for write.
        client.connect(addr).expect("connect datagram");
        assert_eq!(client.peer_addr().unwrap(), Some(addr));
        assert_eq!(client.write(b"connected").expect("write"), 9);
        assert!(wait_until(|| server.poll_readable()));
        let third = server.receive(&mut large, false).expect("recv third");
        assert_eq!(third.copied, 9);
        assert_eq!(&large[..9], b"connected");
        // Unconnected/connected shutdown is observable.
        client.shutdown(Shutdown::Write).expect("shutdown write");
        assert_eq!(
            client.write(b"x").unwrap_err().raw_os_error(),
            Some(libc::EPIPE)
        );
        let fresh = GuestSocket::new_datagram();
        assert_eq!(
            fresh.shutdown(Shutdown::Read).unwrap_err().raw_os_error(),
            Some(libc::ENOTCONN)
        );
    }

    #[test]
    fn guest_datagrams_refuse_non_loopback_destinations_and_ports() {
        let socket = GuestSocket::new_datagram();
        let wildcard = SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0));
        assert_eq!(
            socket.bind(wildcard).unwrap_err().raw_os_error(),
            Some(libc::EACCES)
        );
        let privileged = SocketAddr::from((LOOPBACK, 80));
        assert_eq!(
            socket.bind(privileged).unwrap_err().raw_os_error(),
            Some(libc::EACCES)
        );
        let external = SocketAddr::from(([192, 0, 2, 1], 5000));
        assert_eq!(
            socket.connect(external).unwrap_err().raw_os_error(),
            Some(libc::EACCES)
        );
        // A peer port below MIN_PORT, including zero, is refused.
        for port in [0, 53, 1023] {
            let denied = SocketAddr::from((LOOPBACK, port));
            assert_eq!(
                socket.send_to(b"x", Some(denied)).unwrap_err().raw_os_error(),
                Some(libc::EACCES)
            );
        }
        assert_eq!(
            socket
                .send_to(b"x", Some(external))
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EACCES)
        );
        // Nothing was sent, so no local address was assigned.
        assert_eq!(socket.local_addr().unwrap(), None);
    }
}
