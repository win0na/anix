//! Loopback socket bridge.
//!
//! [`LoopbackBridge`] binds a loopback listener on an ephemeral port and
//! [`exchange`] connects, sends bytes and reads the reply. This is the host
//! side of the plan's "User-mode networking bridge for guest sockets"
//! (`docs/ios-rescope-plan.md`, "Runtime and userland"). Real guest socket
//! syscalls (`socket`, `bind`, `connect`, ...) come later; the TODO below
//! marks the translation layer.

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};

/// A loopback TCP listener for guest sockets.
#[derive(Debug)]
pub struct LoopbackBridge {
    listener: TcpListener,
}

impl LoopbackBridge {
    /// Binds a listener to an ephemeral port on `127.0.0.1`.
    pub fn bind() -> io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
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

// TODO(docs/ios-rescope-plan.md "Runtime and userland"): translate guest
// socket syscalls onto this bridge and scope them per guest capability.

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
}
