//! AF_UNIX sockets over an in-memory namespace.
//!
//! The namespace maps a [`UnixName`] -- a guest filesystem path normalized by
//! the VFS, or a name in the abstract namespace -- to a shared node. Stream
//! sockets queue connections on a listener; datagram sockets queue messages.
//! Binding registers the name in memory rather than creating a socket file, so
//! `stat` on the path does not show it and unlinking the path does not tear the
//! socket down; the name lives until its socket is closed.
//!
//! Everything is non-blocking, like the TCP bridge: an operation that would
//! wait fails with [`std::io::ErrorKind::WouldBlock`] and the guest polls.
//! Stream reads return buffered data, then end-of-file once the peer closed;
//! writes after the peer closed report `ECONNRESET`.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::Shutdown;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

/// Bytes a stream socket buffers in each direction before `EAGAIN`.
pub const MAX_STREAM_BUFFER: usize = 64 * 1024;
/// Messages a bound datagram socket queues before `EAGAIN`.
pub const MAX_DATAGRAMS: usize = 64;
/// Bytes a bound datagram socket queues before `EAGAIN`.
pub const MAX_DATAGRAM_BYTES: usize = 64 * 1024;

/// Address family of a unix socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnixKind {
    /// Connection-oriented (`SOCK_STREAM`).
    Stream,
    /// Message-oriented (`SOCK_DGRAM`).
    Datagram,
}

/// Address of a unix socket.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum UnixName {
    /// Normalized absolute guest path.
    Path(PathBuf),
    /// Abstract namespace name: the bytes after the leading NUL.
    Abstract(Vec<u8>),
}

/// The in-memory namespace shared by one guest's unix sockets.
///
/// Entries are weak: closing the bound socket removes the name the next time
/// it is looked up, and later connects are refused.
#[derive(Debug, Default)]
pub struct UnixNamespace {
    entries: Mutex<HashMap<UnixName, Weak<Mutex<Node>>>>,
}

impl UnixNamespace {
    /// An empty namespace.
    pub fn new() -> Self {
        Self::default()
    }

    fn lookup(&self, name: &UnixName) -> Option<Arc<Mutex<Node>>> {
        let mut entries = lock(&self.entries);
        match entries.get(name) {
            Some(weak) => match weak.upgrade() {
                Some(node) => Some(node),
                None => {
                    entries.remove(name);
                    None
                }
            },
            None => None,
        }
    }

    fn insert(&self, name: UnixName, node: &Arc<Mutex<Node>>) -> io::Result<()> {
        let mut entries = lock(&self.entries);
        if let Some(existing) = entries.get(&name) {
            if existing.upgrade().is_some() {
                return Err(addr_in_use());
            }
            entries.remove(&name);
        }
        entries.insert(name, Arc::downgrade(node));
        Ok(())
    }
}

/// What a namespace entry is.
#[derive(Debug)]
enum Node {
    /// A stream socket: a listener with queued connections.
    Stream {
        listening: bool,
        backlog: usize,
        pending: VecDeque<StreamEnd>,
    },
    /// A datagram socket with queued messages.
    Datagram { queue: VecDeque<Datagram> },
}

/// One queued datagram.
#[derive(Debug)]
struct Datagram {
    data: Vec<u8>,
    sender: Option<UnixName>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

fn lock_node(node: &Arc<Mutex<Node>>) -> MutexGuard<'_, Node> {
    lock(node)
}

fn would_block() -> io::Error {
    io::Error::from(io::ErrorKind::WouldBlock)
}

fn addr_in_use() -> io::Error {
    io::Error::from_raw_os_error(libc::EADDRINUSE)
}

fn connection_refused() -> io::Error {
    io::Error::from_raw_os_error(libc::ECONNREFUSED)
}

fn connection_reset() -> io::Error {
    io::Error::from_raw_os_error(libc::ECONNRESET)
}

fn broken_pipe() -> io::Error {
    io::Error::from_raw_os_error(libc::EPIPE)
}

fn invalid() -> io::Error {
    io::Error::from_raw_os_error(libc::EINVAL)
}

fn not_connected() -> io::Error {
    io::Error::from_raw_os_error(libc::ENOTCONN)
}

fn already_connected() -> io::Error {
    io::Error::from_raw_os_error(libc::EISCONN)
}

fn wrong_protocol_type() -> io::Error {
    io::Error::from_raw_os_error(libc::EPROTOTYPE)
}

fn destination_required() -> io::Error {
    io::Error::from_raw_os_error(libc::EDESTADDRREQ)
}

/// Which end of a stream connection a descriptor is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Client,
    Server,
}

impl Side {
    fn peer(self) -> Self {
        match self {
            Self::Client => Self::Server,
            Self::Server => Self::Client,
        }
    }
}

/// One side's open-descriptor count and shutdown flags.
#[derive(Debug, Default)]
struct SideState {
    /// Descriptors (including queued ends) referring to this side.
    refs: usize,
    /// Reads on this side return end-of-file.
    read: bool,
    /// Writes on this side fail.
    write: bool,
}

/// The shared state of one stream connection.
#[derive(Debug, Default)]
struct Stream {
    /// Bytes on their way to the client.
    to_client: VecDeque<u8>,
    /// Bytes on their way to the server.
    to_server: VecDeque<u8>,
    client: SideState,
    server: SideState,
}

impl Stream {
    fn side(&mut self, side: Side) -> &mut SideState {
        match side {
            Side::Client => &mut self.client,
            Side::Server => &mut self.server,
        }
    }

    fn side_ref(&self, side: Side) -> &SideState {
        match side {
            Side::Client => &self.client,
            Side::Server => &self.server,
        }
    }

    fn incoming(&mut self, side: Side) -> &mut VecDeque<u8> {
        match side {
            Side::Client => &mut self.to_client,
            Side::Server => &mut self.to_server,
        }
    }

    fn incoming_ref(&self, side: Side) -> &VecDeque<u8> {
        match side {
            Side::Client => &self.to_client,
            Side::Server => &self.to_server,
        }
    }

    fn outgoing(&mut self, side: Side) -> &mut VecDeque<u8> {
        self.incoming(side.peer())
    }
}

/// One end of a connected stream socket.
///
/// Cloning counts as another descriptor on the same end, like `dup`;
/// dropping the last clone closes that end, which the peer sees as EOF.
#[derive(Debug)]
pub struct StreamEnd {
    stream: Arc<Mutex<Stream>>,
    side: Side,
    local: Option<UnixName>,
    peer: Option<UnixName>,
}

impl Clone for StreamEnd {
    fn clone(&self) -> Self {
        lock(&self.stream).side(self.side).refs += 1;
        Self {
            stream: Arc::clone(&self.stream),
            side: self.side,
            local: self.local.clone(),
            peer: self.peer.clone(),
        }
    }
}

impl Drop for StreamEnd {
    fn drop(&mut self) {
        let mut stream = lock(&self.stream);
        let side = stream.side(self.side);
        side.refs = side.refs.saturating_sub(1);
        if side.refs == 0 {
            side.read = true;
            side.write = true;
        }
    }
}

impl StreamEnd {
    /// Local address, if the socket was bound or accepted.
    pub fn local_name(&self) -> Option<UnixName> {
        self.local.clone()
    }

    /// Peer address, if the peer was bound.
    pub fn peer_name(&self) -> Option<UnixName> {
        self.peer.clone()
    }

    /// Reads buffered bytes, or reports EOF once the peer stopped writing.
    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        let mut stream = lock(&self.stream);
        if !stream.incoming_ref(self.side).is_empty() {
            let incoming = stream.incoming(self.side);
            let count = buf.len().min(incoming.len());
            for slot in buf.iter_mut().take(count) {
                *slot = incoming.pop_front().expect("length was checked");
            }
            return Ok(count);
        }
        if stream.side_ref(self.side).read || stream.side_ref(self.side.peer()).write {
            return Ok(0);
        }
        Err(would_block())
    }

    /// Peeks at buffered bytes without consuming them.
    pub fn peek(&self, buf: &mut [u8]) -> io::Result<usize> {
        let stream = lock(&self.stream);
        let incoming = stream.incoming_ref(self.side);
        if !incoming.is_empty() {
            let count = buf.len().min(incoming.len());
            for (slot, byte) in buf.iter_mut().zip(incoming.iter()).take(count) {
                *slot = *byte;
            }
            return Ok(count);
        }
        if stream.side_ref(self.side).read || stream.side_ref(self.side.peer()).write {
            return Ok(0);
        }
        Err(would_block())
    }

    /// Writes bytes to the peer, buffering at most [`MAX_STREAM_BUFFER`].
    ///
    /// `EAGAIN` when the buffer is full, `EPIPE` after this side shut down for
    /// writing, and `ECONNRESET` once the peer closed. Data written after the
    /// peer only shut down reading is accepted and discarded, as on Linux.
    pub fn write(&self, data: &[u8]) -> io::Result<usize> {
        let mut stream = lock(&self.stream);
        if stream.side_ref(self.side).write {
            return Err(broken_pipe());
        }
        let peer = self.side.peer();
        if stream.side_ref(peer).refs == 0 {
            return Err(connection_reset());
        }
        if stream.side_ref(peer).read {
            return Ok(data.len());
        }
        let outgoing = stream.outgoing(self.side);
        let free = MAX_STREAM_BUFFER.saturating_sub(outgoing.len());
        if free == 0 {
            return Err(would_block());
        }
        let count = free.min(data.len());
        outgoing.extend(&data[..count]);
        Ok(count)
    }

    /// Shuts down part or all of this end.
    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        let mut stream = lock(&self.stream);
        let side = stream.side(self.side);
        match how {
            Shutdown::Read => side.read = true,
            Shutdown::Write => side.write = true,
            Shutdown::Both => {
                side.read = true;
                side.write = true;
            }
        }
        Ok(())
    }

    /// True when a read would return data or EOF.
    pub fn poll_readable(&self) -> bool {
        let stream = lock(&self.stream);
        !stream.incoming_ref(self.side).is_empty()
            || stream.side_ref(self.side).read
            || stream.side_ref(self.side.peer()).write
    }

    /// True when a write would make progress.
    pub fn poll_writable(&self) -> bool {
        let stream = lock(&self.stream);
        let peer = self.side.peer();
        !stream.side_ref(self.side).write
            && stream.side_ref(peer).refs > 0
            && (stream.side_ref(peer).read
                || stream.incoming_ref(peer).len() < MAX_STREAM_BUFFER)
    }

    /// True once the peer end has no open descriptors left.
    pub fn peer_closed(&self) -> bool {
        let stream = lock(&self.stream);
        stream.side_ref(self.side.peer()).refs == 0
    }

    /// True once the peer shut down or closed its writing direction.
    pub fn peer_shutdown_write(&self) -> bool {
        let stream = lock(&self.stream);
        stream.side_ref(self.side.peer()).write
    }
}

/// A unix stream socket: unbound, bound (possibly listening), or connected.
#[derive(Clone, Debug)]
pub struct StreamSocket(Arc<Mutex<StreamSocketState>>);

#[derive(Debug)]
enum StreamSocketState {
    Unbound,
    Bound {
        name: UnixName,
        node: Arc<Mutex<Node>>,
    },
    Connected(StreamEnd),
}

impl StreamSocket {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(StreamSocketState::Unbound)))
    }

    fn connected(end: StreamEnd) -> Self {
        Self(Arc::new(Mutex::new(StreamSocketState::Connected(end))))
    }

    /// Registers `name` in `namespace`.
    pub fn bind(&self, name: UnixName, namespace: &UnixNamespace) -> io::Result<()> {
        let mut state = lock(&self.0);
        if !matches!(*state, StreamSocketState::Unbound) {
            return Err(invalid());
        }
        let node = Arc::new(Mutex::new(Node::Stream {
            listening: false,
            backlog: 0,
            pending: VecDeque::new(),
        }));
        namespace.insert(name.clone(), &node)?;
        *state = StreamSocketState::Bound { name, node };
        Ok(())
    }

    /// Marks the bound socket listening. A backlog of `n` admits `n + 1`
    /// queued connections, matching Linux's `len > backlog` check.
    pub fn listen(&self, backlog: i32) -> io::Result<()> {
        let state = lock(&self.0);
        match &*state {
            StreamSocketState::Bound { node, .. } => match &mut *lock_node(node) {
                Node::Stream {
                    listening,
                    backlog: limit,
                    ..
                } => {
                    *listening = true;
                    *limit = backlog.max(0) as usize;
                    Ok(())
                }
                _ => Err(invalid()),
            },
            _ => Err(invalid()),
        }
    }

    /// Pops a queued connection, or `EAGAIN` when none is pending.
    pub fn accept(&self) -> io::Result<StreamEnd> {
        let state = lock(&self.0);
        match &*state {
            StreamSocketState::Bound { node, .. } => match &mut *lock_node(node) {
                Node::Stream {
                    listening,
                    pending,
                    ..
                } => {
                    if !*listening {
                        return Err(invalid());
                    }
                    pending.pop_front().ok_or_else(would_block)
                }
                _ => Err(invalid()),
            },
            _ => Err(invalid()),
        }
    }

    /// Connects to a listening stream socket, queueing the server end.
    pub fn connect(&self, name: UnixName, namespace: &UnixNamespace) -> io::Result<()> {
        let mut state = lock(&self.0);
        if matches!(*state, StreamSocketState::Connected(_)) {
            return Err(already_connected());
        }
        let node = namespace.lookup(&name).ok_or_else(connection_refused)?;
        let mut node = lock_node(&node);
        let Node::Stream {
            listening,
            backlog,
            pending,
        } = &mut *node
        else {
            return Err(wrong_protocol_type());
        };
        if !*listening {
            return Err(connection_refused());
        }
        if pending.len() >= backlog.saturating_add(1) {
            return Err(would_block());
        }
        let stream = Arc::new(Mutex::new(Stream {
            client: SideState {
                refs: 1,
                ..SideState::default()
            },
            server: SideState {
                refs: 1,
                ..SideState::default()
            },
            ..Stream::default()
        }));
        let local = match &*state {
            StreamSocketState::Bound { name, .. } => Some(name.clone()),
            _ => None,
        };
        let client = StreamEnd {
            stream: Arc::clone(&stream),
            side: Side::Client,
            local: local.clone(),
            peer: Some(name.clone()),
        };
        let server = StreamEnd {
            stream,
            side: Side::Server,
            local: Some(name),
            peer: local,
        };
        pending.push_back(server);
        *state = StreamSocketState::Connected(client);
        Ok(())
    }

    /// The connected end, or `ENOTCONN`.
    fn end(&self) -> io::Result<StreamEnd> {
        match &*lock(&self.0) {
            StreamSocketState::Connected(end) => Ok(end.clone()),
            _ => Err(not_connected()),
        }
    }

    fn local_name(&self) -> Option<UnixName> {
        match &*lock(&self.0) {
            StreamSocketState::Bound { name, .. } => Some(name.clone()),
            StreamSocketState::Connected(end) => end.local_name(),
            StreamSocketState::Unbound => None,
        }
    }

    fn peer_name(&self) -> Option<UnixName> {
        match &*lock(&self.0) {
            StreamSocketState::Connected(end) => end.peer_name(),
            _ => None,
        }
    }

    fn poll_readable(&self) -> bool {
        match &*lock(&self.0) {
            StreamSocketState::Bound { node, .. } => match &*lock_node(node) {
                Node::Stream { pending, .. } => !pending.is_empty(),
                _ => false,
            },
            StreamSocketState::Connected(end) => end.poll_readable(),
            StreamSocketState::Unbound => false,
        }
    }

    fn poll_writable(&self) -> bool {
        match &*lock(&self.0) {
            StreamSocketState::Connected(end) => end.poll_writable(),
            _ => false,
        }
    }

    fn peer_closed(&self) -> bool {
        match &*lock(&self.0) {
            StreamSocketState::Connected(end) => end.peer_closed(),
            _ => false,
        }
    }

    fn peer_shutdown_write(&self) -> bool {
        match &*lock(&self.0) {
            StreamSocketState::Connected(end) => end.peer_shutdown_write(),
            _ => false,
        }
    }
}

/// A unix datagram socket.
#[derive(Clone, Debug)]
pub struct DatagramSocket(Arc<Mutex<DatagramState>>);

#[derive(Debug, Default)]
struct DatagramState {
    bound: Option<(UnixName, Arc<Mutex<Node>>)>,
    peer: Option<UnixName>,
}

impl DatagramSocket {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(DatagramState::default())))
    }

    /// Registers `name` in `namespace`.
    pub fn bind(&self, name: UnixName, namespace: &UnixNamespace) -> io::Result<()> {
        let mut state = lock(&self.0);
        if state.bound.is_some() {
            return Err(invalid());
        }
        let node = Arc::new(Mutex::new(Node::Datagram {
            queue: VecDeque::new(),
        }));
        namespace.insert(name.clone(), &node)?;
        state.bound = Some((name, node));
        Ok(())
    }

    /// Sets the default destination for [`DatagramSocket::send`].
    pub fn connect(&self, name: UnixName, namespace: &UnixNamespace) -> io::Result<()> {
        let node = namespace.lookup(&name).ok_or_else(connection_refused)?;
        if !matches!(*lock_node(&node), Node::Datagram { .. }) {
            return Err(wrong_protocol_type());
        }
        lock(&self.0).peer = Some(name);
        Ok(())
    }

    /// Queues `data` for `target`, or for the connected peer.
    pub fn send(
        &self,
        data: &[u8],
        target: Option<UnixName>,
        namespace: &UnixNamespace,
    ) -> io::Result<usize> {
        let state = lock(&self.0);
        let name = target
            .or_else(|| state.peer.clone())
            .ok_or_else(destination_required)?;
        let sender = state.bound.as_ref().map(|(name, _)| name.clone());
        let node = namespace.lookup(&name).ok_or_else(connection_refused)?;
        let mut node = lock_node(&node);
        let Node::Datagram { queue } = &mut *node else {
            return Err(wrong_protocol_type());
        };
        let queued: usize = queue.iter().map(|message| message.data.len()).sum();
        if queue.len() >= MAX_DATAGRAMS || queued + data.len() > MAX_DATAGRAM_BYTES {
            return Err(would_block());
        }
        queue.push_back(Datagram {
            data: data.to_vec(),
            sender,
        });
        Ok(data.len())
    }

    /// Pops (or peeks at) one message, returning its sender.
    ///
    /// An unbound or empty socket is `EAGAIN`; `MSG_PEEK` leaves the message
    /// queued.
    pub fn recv(&self, buf: &mut [u8], peek: bool) -> io::Result<(usize, Option<UnixName>)> {
        let (count, _, sender) = self.recv_with_len(buf, peek)?;
        Ok((count, sender))
    }

    /// Like [`DatagramSocket::recv`], also returning the datagram's true
    /// length before guest-buffer truncation.
    pub fn recv_with_len(
        &self,
        buf: &mut [u8],
        peek: bool,
    ) -> io::Result<(usize, usize, Option<UnixName>)> {
        let state = lock(&self.0);
        let Some((_, node)) = &state.bound else {
            return Err(would_block());
        };
        let mut node = lock_node(node);
        let Node::Datagram { queue } = &mut *node else {
            return Err(invalid());
        };
        let Some(front) = queue.front() else {
            return Err(would_block());
        };
        let full_len = front.data.len();
        let count = buf.len().min(full_len);
        buf[..count].copy_from_slice(&front.data[..count]);
        let sender = front.sender.clone();
        if !peek {
            queue.pop_front();
        }
        Ok((count, full_len, sender))
    }

    fn local_name(&self) -> Option<UnixName> {
        lock(&self.0)
            .bound
            .as_ref()
            .map(|(name, _)| name.clone())
    }

    fn peer_name(&self) -> Option<UnixName> {
        lock(&self.0).peer.clone()
    }

    fn poll_readable(&self) -> bool {
        let state = lock(&self.0);
        match &state.bound {
            Some((_, node)) => match &*lock_node(node) {
                Node::Datagram { queue } => !queue.is_empty(),
                _ => false,
            },
            None => false,
        }
    }
}

/// A guest AF_UNIX socket, stream or datagram.
#[derive(Clone, Debug)]
pub enum UnixSocket {
    /// Connection-oriented socket.
    Stream(StreamSocket),
    /// Message-oriented socket.
    Datagram(DatagramSocket),
}

impl UnixSocket {
    /// Creates an unbound socket of `kind`.
    pub fn new(kind: UnixKind) -> Self {
        match kind {
            UnixKind::Stream => Self::Stream(StreamSocket::new()),
            UnixKind::Datagram => Self::Datagram(DatagramSocket::new()),
        }
    }

    /// Binds the socket to `name`.
    pub fn bind(&self, name: UnixName, namespace: &UnixNamespace) -> io::Result<()> {
        match self {
            Self::Stream(socket) => socket.bind(name, namespace),
            Self::Datagram(socket) => socket.bind(name, namespace),
        }
    }

    /// Starts listening on a bound stream socket.
    pub fn listen(&self, backlog: i32) -> io::Result<()> {
        match self {
            Self::Stream(socket) => socket.listen(backlog),
            Self::Datagram(_) => Err(
                io::Error::from_raw_os_error(libc::EOPNOTSUPP),
            ),
        }
    }

    /// Accepts a queued stream connection.
    pub fn accept(&self) -> io::Result<UnixSocket> {
        match self {
            Self::Stream(socket) => Ok(Self::Stream(StreamSocket::connected(socket.accept()?))),
            Self::Datagram(_) => Err(
                io::Error::from_raw_os_error(libc::EOPNOTSUPP),
            ),
        }
    }

    /// Connects to `name`.
    pub fn connect(&self, name: UnixName, namespace: &UnixNamespace) -> io::Result<()> {
        match self {
            Self::Stream(socket) => socket.connect(name, namespace),
            Self::Datagram(socket) => socket.connect(name, namespace),
        }
    }

    /// Whether this socket is stream- or message-oriented.
    pub fn kind(&self) -> UnixKind {
        match self {
            Self::Stream(_) => UnixKind::Stream,
            Self::Datagram(_) => UnixKind::Datagram,
        }
    }

    /// Reads from a connected stream, or receives one datagram.
    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Stream(socket) => socket.end()?.read(buf),
            Self::Datagram(socket) => socket.recv(buf, false).map(|(count, _)| count),
        }
    }

    /// Writes to a connected stream, or sends one datagram to the peer.
    pub fn write(&self, data: &[u8], namespace: &UnixNamespace) -> io::Result<usize> {
        match self {
            Self::Stream(socket) => socket.end()?.write(data),
            Self::Datagram(socket) => socket.send(data, None, namespace),
        }
    }

    /// Sends one datagram to `target` (or the connected peer).
    pub fn send_to(
        &self,
        data: &[u8],
        target: Option<UnixName>,
        namespace: &UnixNamespace,
    ) -> io::Result<usize> {
        match self {
            Self::Stream(socket) => socket.end()?.write(data),
            Self::Datagram(socket) => socket.send(data, target, namespace),
        }
    }

    /// Receives one datagram, returning the sender's address.
    pub fn recv_from(
        &self,
        buf: &mut [u8],
        peek: bool,
    ) -> io::Result<(usize, Option<UnixName>)> {
        let (count, _, sender) = self.recv_from_full(buf, peek)?;
        Ok((count, sender))
    }

    /// Receives from a stream or datagram, also returning the true message
    /// length before guest-buffer truncation.
    pub fn recv_from_full(
        &self,
        buf: &mut [u8],
        peek: bool,
    ) -> io::Result<(usize, usize, Option<UnixName>)> {
        match self {
            Self::Stream(socket) => {
                let end = socket.end()?;
                let count = if peek { end.peek(buf)? } else { end.read(buf)? };
                Ok((count, count, None))
            }
            Self::Datagram(socket) => socket.recv_with_len(buf, peek),
        }
    }

    /// Shuts down a stream socket.
    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        match self {
            Self::Stream(socket) => socket.end()?.shutdown(how),
            Self::Datagram(_) => Err(not_connected()),
        }
    }

    /// Local address, if bound or accepted.
    pub fn local_name(&self) -> Option<UnixName> {
        match self {
            Self::Stream(socket) => socket.local_name(),
            Self::Datagram(socket) => socket.local_name(),
        }
    }

    /// Peer address, if connected to a bound peer.
    pub fn peer_name(&self) -> Option<UnixName> {
        match self {
            Self::Stream(socket) => socket.peer_name(),
            Self::Datagram(socket) => socket.peer_name(),
        }
    }

    /// True when a read, accept or receive would make progress.
    pub fn poll_readable(&self) -> bool {
        match self {
            Self::Stream(socket) => socket.poll_readable(),
            Self::Datagram(socket) => socket.poll_readable(),
        }
    }

    /// True when a write or send would make progress.
    pub fn poll_writable(&self) -> bool {
        match self {
            Self::Stream(socket) => socket.poll_writable(),
            Self::Datagram(_) => true,
        }
    }

    /// True when the stream peer has closed completely.
    pub fn peer_closed(&self) -> bool {
        match self {
            Self::Stream(socket) => socket.peer_closed(),
            Self::Datagram(_) => false,
        }
    }

    /// True when the stream peer shut down or closed its writing direction.
    pub fn peer_shutdown_write(&self) -> bool {
        match self {
            Self::Stream(socket) => socket.peer_shutdown_write(),
            Self::Datagram(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream_pair() -> (UnixNamespace, StreamEnd, StreamEnd) {
        let namespace = UnixNamespace::new();
        let listener = UnixSocket::new(UnixKind::Stream);
        listener
            .bind(UnixName::Path(PathBuf::from("/sock")), &namespace)
            .expect("bind");
        listener.listen(1).expect("listen");
        let client = UnixSocket::new(UnixKind::Stream);
        client
            .connect(UnixName::Path(PathBuf::from("/sock")), &namespace)
            .expect("connect");
        let accepted = listener.accept().expect("accept");
        let (UnixSocket::Stream(client), UnixSocket::Stream(server)) = (client, accepted) else {
            panic!("stream sockets");
        };
        (namespace, client_end(&client), server_end(&server))
    }

    fn client_end(socket: &StreamSocket) -> StreamEnd {
        match &*lock(&socket.0) {
            StreamSocketState::Connected(end) => end.clone(),
            other => panic!("not connected: {other:?}"),
        }
    }

    fn server_end(socket: &StreamSocket) -> StreamEnd {
        client_end(socket)
    }

    #[test]
    fn stream_pair_transfers_bytes_and_reports_eof() {
        let (_namespace, client, server) = stream_pair();
        assert_eq!(client.write(b"ping").expect("write"), 4);
        assert!(server.poll_readable());
        let mut buf = [0u8; 8];
        assert_eq!(server.read(&mut buf).expect("read"), 4);
        assert_eq!(&buf[..4], b"ping");
        // No data left, peer still open.
        assert_eq!(
            server.read(&mut buf).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        // Closing the client halves the connection: the server reads EOF.
        drop(client);
        assert_eq!(server.read(&mut buf).expect("eof"), 0);
        assert_eq!(server.read(&mut buf).expect("still eof"), 0);
        // And writing to the closed peer is a reset.
        assert_eq!(
            server.write(b"x").unwrap_err().raw_os_error(),
            Some(libc::ECONNRESET)
        );
    }

    #[test]
    fn stream_buffers_are_bounded() {
        let (_namespace, client, _server) = stream_pair();
        let chunk = vec![0u8; MAX_STREAM_BUFFER];
        assert_eq!(client.write(&chunk).expect("first write"), MAX_STREAM_BUFFER);
        assert_eq!(
            client.write(b"x").unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn stream_connect_without_listener_is_refused() {
        let namespace = UnixNamespace::new();
        let socket = UnixSocket::new(UnixKind::Stream);
        assert_eq!(
            socket
                .connect(UnixName::Path(PathBuf::from("/missing")), &namespace)
                .unwrap_err()
                .raw_os_error(),
            Some(libc::ECONNREFUSED)
        );
        // A bound but non-listening socket refuses too.
        let listener = UnixSocket::new(UnixKind::Stream);
        listener
            .bind(UnixName::Path(PathBuf::from("/sock")), &namespace)
            .expect("bind");
        assert_eq!(
            socket
                .connect(UnixName::Path(PathBuf::from("/sock")), &namespace)
                .unwrap_err()
                .raw_os_error(),
            Some(libc::ECONNREFUSED)
        );
    }

    #[test]
    fn datagrams_queue_and_are_bounded() {
        let namespace = UnixNamespace::new();
        let server = UnixSocket::new(UnixKind::Datagram);
        server
            .bind(UnixName::Path(PathBuf::from("/dgram")), &namespace)
            .expect("bind");
        let client = UnixSocket::new(UnixKind::Datagram);
        assert_eq!(
            client
                .send_to(
                    b"hello",
                    Some(UnixName::Path(PathBuf::from("/dgram"))),
                    &namespace
                )
                .expect("send"),
            5
        );
        let mut buf = [0u8; 8];
        assert_eq!(server.read(&mut buf).expect("recv"), 5);
        assert_eq!(&buf[..5], b"hello");
        assert_eq!(
            server.read(&mut buf).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        // An unknown destination is refused.
        assert_eq!(
            client
                .send_to(b"x", Some(UnixName::Path(PathBuf::from("/nobody"))), &namespace)
                .unwrap_err()
                .raw_os_error(),
            Some(libc::ECONNREFUSED)
        );
        // Sending without a destination or connected peer needs an address.
        assert_eq!(
            client.send_to(b"x", None, &namespace).unwrap_err().raw_os_error(),
            Some(libc::EDESTADDRREQ)
        );
        // The queue is bounded by message count.
        for _ in 0..MAX_DATAGRAMS {
            client
                .send_to(b"", Some(UnixName::Path(PathBuf::from("/dgram"))), &namespace)
                .expect("queue");
        }
        assert_eq!(
            client
                .send_to(b"", Some(UnixName::Path(PathBuf::from("/dgram"))), &namespace)
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn names_are_unique_and_freed_when_the_socket_closes() {
        let namespace = UnixNamespace::new();
        let first = UnixSocket::new(UnixKind::Stream);
        first
            .bind(UnixName::Path(PathBuf::from("/sock")), &namespace)
            .expect("bind");
        let second = UnixSocket::new(UnixKind::Stream);
        assert_eq!(
            second
                .bind(UnixName::Path(PathBuf::from("/sock")), &namespace)
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EADDRINUSE)
        );
        // An abstract name is a different address than the path.
        second
            .bind(UnixName::Abstract(b"sock".to_vec()), &namespace)
            .expect("abstract bind");
        drop(first);
        // The path is free once its socket is gone.
        let third = UnixSocket::new(UnixKind::Stream);
        third
            .bind(UnixName::Path(PathBuf::from("/sock")), &namespace)
            .expect("rebind");
    }
}
