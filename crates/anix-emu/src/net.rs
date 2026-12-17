//! Loopback socket bridge.
//!
//! [`LoopbackBridge`] binds a loopback listener on an ephemeral port and
//! [`exchange`] connects, sends bytes and reads the reply. [`GuestSocket`] is
//! the guest-facing TCP socket: every bind and connect is restricted to
//! `127.0.0.1`, so the guest can talk to services on the loopback interface
//! and nothing else. This is the host side of the plan's "User-mode
//! networking bridge for guest sockets" (`docs/ios-rescope-plan.md`,
//! "Runtime and userland").
//!
//! The guest TCP socket subset is TCP over IPv4 only: `AF_INET`/`SOCK_STREAM`.
//! `AF_UNIX` stream and datagram sockets are served separately from the
//! in-memory namespace in [`crate::unix`]; `sendmsg`/`recvmsg` and raw sockets
//! are not translated and return an error from the syscall layer.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard};

/// The only address guest sockets may bind or connect to.
pub const LOOPBACK: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 1);
/// Lowest TCP port an unprivileged guest may bind.
pub const MIN_PORT: u16 = 1024;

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

fn lock(state: &Arc<Mutex<SocketState>>) -> MutexGuard<'_, SocketState> {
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

/// A guest TCP socket shared by `dup`ed descriptors.
///
/// All operations are non-blocking once the socket is listening or
/// connected: a call that would wait fails with
/// [`std::io::ErrorKind::WouldBlock`] and the guest is expected to poll.
#[derive(Clone, Debug)]
pub struct GuestSocket(Arc<Mutex<SocketState>>);

impl GuestSocket {
    /// Creates an unbound TCP socket.
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(SocketState::Unbound)))
    }

    /// Binds to `addr`, which must be `127.0.0.1` with a port of 0 or at
    /// least [`MIN_PORT`].
    pub fn bind(&self, addr: SocketAddr) -> io::Result<()> {
        ensure_loopback(&addr)?;
        if addr.port() != 0 && addr.port() < MIN_PORT {
            return Err(io::Error::from_raw_os_error(libc::EACCES));
        }
        let mut state = lock(&self.0);
        if !matches!(*state, SocketState::Unbound) {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let listener = TcpListener::bind(addr)?;
        *state = SocketState::Listening {
            listener,
            pending: VecDeque::new(),
        };
        Ok(())
    }

    /// Marks the socket listening. `backlog` is ignored because the host
    /// listener keeps its own queue; the argument is documented, not honored.
    pub fn listen(&self, backlog: i32) -> io::Result<()> {
        let _ = backlog;
        let mut state = lock(&self.0);
        match &mut *state {
            SocketState::Listening { listener, .. } => {
                listener.set_nonblocking(true)?;
                Ok(())
            }
            SocketState::Unbound => Err(io::Error::from_raw_os_error(libc::EINVAL)),
            _ => Err(io::Error::from_raw_os_error(libc::EINVAL)),
        }
    }

    /// Connects to `addr`, which must be `127.0.0.1`.
    ///
    /// The connect itself may wait briefly for the loopback handshake; the
    /// returned stream is non-blocking.
    pub fn connect(&self, addr: SocketAddr) -> io::Result<()> {
        ensure_loopback(&addr)?;
        let mut state = lock(&self.0);
        match *state {
            SocketState::Unbound => {
                let stream = TcpStream::connect(addr)?;
                stream.set_nonblocking(true)?;
                *state = SocketState::Connected(stream);
                Ok(())
            }
            SocketState::Connected(_) => Err(io::Error::from_raw_os_error(libc::EISCONN)),
            _ => Err(io::Error::from_raw_os_error(libc::EINVAL)),
        }
    }

    /// Accepts a connection on a listening socket.
    pub fn accept(&self) -> io::Result<TcpStream> {
        let mut state = lock(&self.0);
        match &mut *state {
            SocketState::Listening { listener, pending } => {
                if let Some(stream) = pending.pop_front() {
                    return Ok(stream);
                }
                let (stream, _) = listener.accept()?;
                stream.set_nonblocking(true)?;
                Ok(stream)
            }
            _ => Err(io::Error::from_raw_os_error(libc::EINVAL)),
        }
    }

    /// Reads from a connected socket.
    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        let mut state = lock(&self.0);
        match &mut *state {
            SocketState::Connected(stream) => stream.read(buf),
            _ => Err(io::Error::from_raw_os_error(libc::ENOTCONN)),
        }
    }

    /// Peeks at buffered data without consuming it.
    pub fn peek(&self, buf: &mut [u8]) -> io::Result<usize> {
        let mut state = lock(&self.0);
        match &mut *state {
            SocketState::Connected(stream) => stream.peek(buf),
            _ => Err(io::Error::from_raw_os_error(libc::ENOTCONN)),
        }
    }

    /// Writes to a connected socket.
    pub fn write(&self, data: &[u8]) -> io::Result<usize> {
        let mut state = lock(&self.0);
        match &mut *state {
            SocketState::Connected(stream) => stream.write(data),
            _ => Err(io::Error::from_raw_os_error(libc::ENOTCONN)),
        }
    }

    /// Shuts down part or all of a connected socket.
    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        let mut state = lock(&self.0);
        match &mut *state {
            SocketState::Connected(stream) => stream.shutdown(how),
            _ => Err(io::Error::from_raw_os_error(libc::ENOTCONN)),
        }
    }

    /// The local address, or `None` for an unbound socket.
    pub fn local_addr(&self) -> io::Result<Option<SocketAddr>> {
        let state = lock(&self.0);
        match &*state {
            SocketState::Listening { listener, .. } => listener.local_addr().map(Some),
            SocketState::Connected(stream) => stream.local_addr().map(Some),
            _ => Ok(None),
        }
    }

    /// The peer address, or `None` when not connected.
    pub fn peer_addr(&self) -> io::Result<Option<SocketAddr>> {
        let state = lock(&self.0);
        match &*state {
            SocketState::Connected(stream) => stream.peer_addr().map(Some),
            _ => Ok(None),
        }
    }

    /// True when a read or accept would make progress.
    ///
    /// A listening socket accepts one pending connection into its queue so a
    /// following `accept` cannot lose it.
    pub fn poll_readable(&self) -> bool {
        let mut state = lock(&self.0);
        match &mut *state {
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
            _ => false,
        }
    }

    /// True when a write would make progress.
    ///
    /// This is optimistic for connected sockets: the host send buffer is
    /// assumed to have room, and a later write may still return
    /// `WouldBlock`.
    pub fn poll_writable(&self) -> bool {
        matches!(*lock(&self.0), SocketState::Connected(_))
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
        Ok(Self(Arc::new(Mutex::new(SocketState::Connected(stream)))))
    }
}

fn ensure_loopback(addr: &SocketAddr) -> io::Result<()> {
    match addr.ip() {
        IpAddr::V4(ip) if ip == LOOPBACK => Ok(()),
        _ => Err(io::Error::from_raw_os_error(libc::EACCES)),
    }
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
}
