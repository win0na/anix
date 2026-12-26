//! Startup and connection handling for Rex 1.0: announces the address and serves
//! requests over WebSocket. See `pipes.rs` for Rex 1.1.

use std::fs::{DirBuilder, File};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::{env, fs, io, process};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use serde_json::json;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::http::{HeaderValue, StatusCode};
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket, accept_hdr_with_config};

use crate::wire::{Incoming, MAX_MESSAGE_BYTES, Outgoing, PROTOCOL};
use crate::{Block, Host, Store, log, pipes};

/// Environment variable with the file descriptor on which to announce the address.
pub const INFO_FD: &str = "REX_BLOCKSERVER_INFO_FD";

/// The server disconnects when it stops. During a reload it briefly has two
/// connections and drops one.
const ALONE: Duration = Duration::from_secs(5);
const HANDSHAKE: Duration = Duration::from_secs(2);

/// A plugin that provides one or more block types.
#[derive(Clone, Default)]
pub struct Plugin {
    add: Vec<Add>,
}

type Add = fn(&mut Host) -> Result<(), String>;

impl Plugin {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn block<B: Block>(mut self) -> Self {
        self.add.push(Host::add::<B>);
        self
    }

    pub(crate) fn host(&self, store: Store) -> Result<Host, String> {
        let mut host = Host::new(store);
        for add in &self.add {
            add(&mut host)?;
        }
        Ok(host)
    }

    /// Runs until the server disconnects or stops the program.
    pub fn serve(self) -> io::Result<()> {
        let host = self.host(Store::from_env()).map_err(|e| {
            log::line(&e);
            io::Error::new(ErrorKind::InvalidInput, e)
        });
        let mut host = host?;
        if let Ok(numbers) = env::var(pipes::PIPES) {
            let result = pipes::serve(&numbers, host);
            if let Err(e) = &result {
                log::line(&format!("stopped: {e}"));
            }
            return result;
        }
        let fd = env::var(INFO_FD).ok().and_then(|v| v.parse().ok());
        let fd = fd.ok_or_else(|| {
            let e = NOT_STARTED_BY_A_SERVER;
            log::line(e);
            io::Error::new(ErrorKind::Unsupported, e)
        })?;
        let socket = Socket::bind()?;
        let result = on_signal()
            .and_then(|stop| announce(fd, &socket.path).map(|()| stop))
            .and_then(|stop| run(&socket.listener, &stop, &mut host));
        if let Err(e) = &result {
            log::line(&format!("stopped: {e}"));
        }
        result
    }
}

const NOT_STARTED_BY_A_SERVER: &str = "this is a Rex block plugin and cannot be run directly: add it to init.lua with rex.plugin (Rex 1.1), or start the server with --block-dir (Rex 1.0)";

/// A socket in a directory that only this user can access. Removed on drop.
struct Socket {
    listener: UnixListener,
    path: PathBuf,
    dir: PathBuf,
}

impl Socket {
    fn bind() -> io::Result<Self> {
        let name = format!("rexblock-{}", process::id());
        // Socket paths are limited to about 100 bytes.
        let base = Some(env::temp_dir())
            .filter(|d| d.as_os_str().len() + name.len() < 90)
            .unwrap_or_else(|| "/tmp".into());
        let dir = base.join(name);
        DirBuilder::new().mode(0o700).create(&dir)?;
        let path = dir.join("s");
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            path,
            dir,
        })
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_dir(&self.dir);
    }
}

fn announce(fd: u32, path: &Path) -> io::Result<()> {
    let info = json!({
        "pid": process::id(),
        "network": "unix",
        "addr": path,
        "base_url": "http://localhost",
    });
    let mut pipe = File::options().write(true).open(format!("/dev/fd/{fd}"))?;
    writeln!(pipe, "{info}")
}

struct Link {
    number: usize,
    socket: WebSocket<UnixStream>,
    /// Data is queued because the server is not reading fast enough.
    behind: bool,
}

/// A stream that becomes readable when the program should exit.
fn on_signal() -> io::Result<UnixStream> {
    let (stop, write) = UnixStream::pair()?;
    for signal in [SIGINT, SIGTERM, SIGHUP] {
        signal_hook::low_level::pipe::register(signal, write.try_clone()?)?;
    }
    Ok(stop)
}

fn run(listener: &UnixListener, stop: &UnixStream, host: &mut Host) -> io::Result<()> {
    let mut links: Vec<Link> = Vec::new();
    let mut count = 0;
    let mut alone_since = Some(Instant::now());
    loop {
        let quit_at = alone_since.map(|t| t + ALONE);
        let next = [host.next_wake(), quit_at].into_iter().flatten().min();
        if !wait(listener, stop, &links, next)? {
            return Ok(());
        }

        match listener.accept() {
            Ok((stream, _)) => match shake_hands(stream) {
                Ok(socket) => {
                    links.push(Link {
                        number: count,
                        socket,
                        behind: false,
                    });
                    count += 1;
                }
                Err(e) => log::line(&format!("no handshake: {e}")),
            },
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }

        links.retain_mut(|link| match link.answer(host) {
            Ok(()) => true,
            Err(e) => {
                log::line(&format!("#{} ended: {e}", link.number));
                false
            }
        });
        for (number, event) in host.wake(Instant::now()) {
            if let Some(link) = links.iter_mut().find(|l| l.number == number)
                && let Err(e) = link.send(&event)
            {
                log::line(&format!("#{number}: {e}"));
            }
        }

        if !links.is_empty() {
            alone_since = None;
        } else if alone_since.is_none() {
            alone_since = Some(Instant::now());
        }
        if alone_since.is_some_and(|t| t.elapsed() >= ALONE) {
            log::line("no server");
            return Ok(());
        }
    }
}

/// Waits until there is work to do. Returns false when it is time to exit.
fn wait(
    listener: &UnixListener,
    stop: &UnixStream,
    links: &[Link],
    next: Option<Instant>,
) -> io::Result<bool> {
    let mut fds = vec![
        PollFd::new(stop, PollFlags::IN),
        PollFd::new(listener, PollFlags::IN),
    ];
    for link in links {
        let mut flags = PollFlags::IN;
        flags.set(PollFlags::OUT, link.behind);
        fds.push(PollFd::new(link.socket.get_ref(), flags));
    }
    let timeout = next.map(|t| {
        let left = t.saturating_duration_since(Instant::now());
        Timespec {
            tv_sec: left.as_secs() as i64,
            tv_nsec: left.subsec_nanos().into(),
        }
    });
    match poll(&mut fds, timeout.as_ref()) {
        Ok(_) | Err(Errno::INTR) => Ok(fds[0].revents().is_empty()),
        Err(e) => Err(e.into()),
    }
}

fn shake_hands(stream: UnixStream) -> Result<WebSocket<UnixStream>, String> {
    let text = |e: io::Error| e.to_string();
    // Applies only to the short handshake with the local server.
    stream.set_nonblocking(false).map_err(text)?;
    stream.set_read_timeout(Some(HANDSHAKE)).map_err(text)?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_MESSAGE_BYTES));
    let socket = accept_hdr_with_config(stream, check, Some(config)).map_err(|e| e.to_string())?;
    socket.get_ref().set_nonblocking(true).map_err(text)?;
    Ok(socket)
}

#[allow(clippy::result_large_err)]
fn check(request: &Request, mut response: Response) -> Result<Response, ErrorResponse> {
    let refuse = |status| {
        let mut r = ErrorResponse::new(None);
        *r.status_mut() = status;
        r
    };
    if !request.uri().path().ends_with("/api/control") {
        log::line(&format!("refused {}", request.uri()));
        return Err(refuse(StatusCode::NOT_FOUND));
    }
    let offered = request.headers().get("sec-websocket-protocol");
    let offered = offered.and_then(|v| v.to_str().ok()).unwrap_or_default();
    if !offered.split(',').any(|p| p.trim() == PROTOCOL) {
        log::line(&format!("refused protocol {offered:?}"));
        return Err(refuse(StatusCode::BAD_REQUEST));
    }
    response
        .headers_mut()
        .insert("sec-websocket-protocol", HeaderValue::from_static(PROTOCOL));
    Ok(response)
}

impl Link {
    /// Handles every message that has arrived.
    fn answer(&mut self, host: &mut Host) -> Result<(), tungstenite::Error> {
        if self.behind {
            self.flush()?;
        }
        loop {
            let message = match self.socket.read() {
                Ok(Message::Text(text)) => text,
                Ok(_) => continue,
                Err(e) if waits(&e) => return Ok(()),
                Err(e) => return Err(e),
            };
            log::line(&format!("#{} < {message}", self.number));
            match serde_json::from_str(&message) {
                Ok(Incoming::Hello { .. }) => self.send(&Outgoing::welcome())?,
                Ok(Incoming::Request(request)) => {
                    for m in host.handle(self.number, request, Instant::now()) {
                        self.send(&m)?;
                    }
                }
                Ok(Incoming::Other) => {}
                Err(e) => log::line(&format!("#{} not understood: {e}", self.number)),
            }
        }
    }

    fn send(&mut self, message: &Outgoing) -> Result<(), tungstenite::Error> {
        let text = serde_json::to_string(message)
            .map_err(|e| tungstenite::Error::Io(io::Error::other(e)))?;
        log::line(&format!("#{} > {text}", self.number));
        match self.socket.write(Message::text(text)) {
            Ok(()) => self.flush(),
            Err(e) if waits(&e) => {
                self.behind = true;
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    fn flush(&mut self) -> Result<(), tungstenite::Error> {
        match self.socket.flush() {
            Ok(()) => {
                self.behind = false;
                Ok(())
            }
            Err(e) if waits(&e) => {
                self.behind = true;
                Ok(())
            }
            Err(e) => Err(e),
        }
    }
}

fn waits(e: &tungstenite::Error) -> bool {
    matches!(e, tungstenite::Error::Io(e)
        if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted))
}

#[cfg(test)]
mod tests {
    use std::thread;

    use ratatui::buffer::Buffer;
    use serde_json::Value;
    use tungstenite::client::IntoClientRequest;

    use super::*;
    use crate::{Cx, Error, Spec};

    struct Tick(u32);

    impl Block for Tick {
        type Options = Value;
        type State = ();

        fn spec() -> Spec {
            Spec::new("test.tick", "Tick", "For tests.")
        }
        fn new(_: Value, _: Option<()>, cx: &mut Cx<'_>) -> Result<Self, Error> {
            cx.wake_in(Duration::from_millis(50));
            Ok(Self(0))
        }
        fn state(&self) {}
        fn draw(&self, _: &mut Buffer) {}
        fn wake(&mut self, cx: &mut Cx<'_>) {
            self.0 += 1;
            cx.redraw();
        }
    }

    type Client = WebSocket<UnixStream>;

    fn connect(path: &Path, url: &str, protocol: &'static str) -> Result<Client, String> {
        let stream = UnixStream::connect(path).unwrap();
        stream.set_read_timeout(Some(HANDSHAKE)).unwrap();
        let mut request = url.into_client_request().unwrap();
        let name = "sec-websocket-protocol";
        request
            .headers_mut()
            .insert(name, HeaderValue::from_static(protocol));
        let (client, response) = tungstenite::client(request, stream).map_err(|e| e.to_string())?;
        assert_eq!(response.headers()[name], PROTOCOL);
        Ok(client)
    }

    fn read(client: &mut Client) -> Value {
        serde_json::from_str(client.read().unwrap().to_text().unwrap()).unwrap()
    }

    fn ask(client: &mut Client, message: Value) -> Value {
        client.send(Message::text(message.to_string())).unwrap();
        read(client)
    }

    #[test]
    fn serves_two_connections_and_ends_when_told() {
        const URL: &str = "ws://localhost/api/control";
        let socket = Socket::bind().unwrap();
        let (path, dir) = (socket.path.clone(), socket.dir.clone());
        let (stop, mut tell) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            let mut host = Host::new(Store::none());
            host.add::<Tick>().unwrap();
            run(&socket.listener, &stop, &mut host).unwrap();
        });

        assert!(connect(&path, "ws://localhost/api/data", PROTOCOL).is_err());
        assert!(connect(&path, URL, "rex.control.v2").is_err());

        let mut first = connect(&path, URL, PROTOCOL).unwrap();
        let mut second = connect(&path, URL, PROTOCOL).unwrap();
        for client in [&mut second, &mut first] {
            let welcome = ask(client, json!({"type": "hello", "api_revision": 31}));
            assert_eq!(welcome["type"], "welcome");
        }
        let list = json!({"type": "request", "id": "a", "method": "block_creator.list"});
        assert_eq!(
            ask(&mut second, list)["payload"]["creators"][0]["name"],
            "test.tick"
        );
        drop(second);

        let create = json!({"type": "request", "id": "b", "method": "block.create",
            "payload": {"flavor": "test.tick.default", "block_id": "block:1"}});
        assert_eq!(ask(&mut first, create)["id"], "b");
        let event = read(&mut first);
        assert_eq!(event["payload"]["payload"]["name"], "changed");

        tell.write_all(b"x").unwrap();
        server.join().unwrap();
        assert!(!dir.exists());
    }
}
