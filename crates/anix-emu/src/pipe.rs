//! Anonymous pipe buffers.
//!
//! A [`PipeEnd`] is one end of an in-memory pipe. The two ends share an
//! [`Arc`]d buffer, so `dup`ing a descriptor shares one end exactly like a
//! Linux open file description. The runtime never blocks a host thread, so a
//! read from an empty pipe and a write to a full one fail with
//! [`std::io::ErrorKind::WouldBlock`] instead of waiting; guests that poll
//! first ([`PipeEnd::is_readable`], [`PipeEnd::is_writable`]) see the same
//! behavior as a non-blocking Linux pipe.
//!
//! Closing is reference counted: the read end sees end-of-file once every
//! write end is closed, and the write end sees `EPIPE` once every read end is.

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

/// Default capacity of a new pipe in bytes (Linux's 64 KiB default).
pub const PIPE_CAPACITY: usize = 64 * 1024;
/// Largest write Linux accepts atomically on a pipe.
pub const PIPE_BUF: usize = 4096;

/// Which end of a pipe a descriptor is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PipeSide {
    /// The reading end.
    Read,
    /// The writing end.
    Write,
}

#[derive(Debug)]
struct PipeState {
    buffer: VecDeque<u8>,
    capacity: usize,
    readers: usize,
    writers: usize,
}

fn lock(state: &Arc<Mutex<PipeState>>) -> MutexGuard<'_, PipeState> {
    state.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// One end of an anonymous pipe.
///
/// Cloning a `PipeEnd` (as `dup` does) counts as another descriptor on the
/// same end; dropping it closes that descriptor.
#[derive(Debug)]
pub struct PipeEnd {
    state: Arc<Mutex<PipeState>>,
    side: PipeSide,
}

impl PipeEnd {
    /// Creates a pipe with `capacity` bytes of buffering and returns its read
    /// and write ends.
    pub fn new(capacity: usize) -> (Self, Self) {
        let state = Arc::new(Mutex::new(PipeState {
            buffer: VecDeque::new(),
            capacity,
            readers: 1,
            writers: 1,
        }));
        (
            Self {
                state: Arc::clone(&state),
                side: PipeSide::Read,
            },
            Self {
                state,
                side: PipeSide::Write,
            },
        )
    }

    /// Which end this is.
    pub fn side(&self) -> PipeSide {
        self.side
    }

    /// Reads available bytes.
    ///
    /// Returns `0` at end-of-file (every write end closed) and
    /// [`std::io::ErrorKind::WouldBlock`] when the pipe is empty but a writer
    /// is still open: the runtime cannot block.
    pub fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.side != PipeSide::Read {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let mut state = lock(&self.state);
        if !state.buffer.is_empty() {
            let count = buf.len().min(state.buffer.len());
            for slot in buf.iter_mut().take(count) {
                *slot = state.buffer.pop_front().expect("length was checked");
            }
            return Ok(count);
        }
        if state.writers == 0 {
            return Ok(0);
        }
        Err(io::Error::from(io::ErrorKind::WouldBlock))
    }

    /// Writes as many bytes as fit, returning the count.
    ///
    /// Fails with [`std::io::ErrorKind::BrokenPipe`] when every read end is
    /// closed and [`std::io::ErrorKind::WouldBlock`] when the buffer is full.
    pub fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.side != PipeSide::Write {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let mut state = lock(&self.state);
        if state.readers == 0 {
            return Err(io::Error::from(io::ErrorKind::BrokenPipe));
        }
        let free = state.capacity.saturating_sub(state.buffer.len());
        if free == 0 {
            return Err(io::Error::from(io::ErrorKind::WouldBlock));
        }
        let count = free.min(data.len());
        state.buffer.extend(&data[..count]);
        Ok(count)
    }

    /// True when a read would return data or end-of-file.
    pub fn is_readable(&self) -> bool {
        let state = lock(&self.state);
        self.side == PipeSide::Read && (!state.buffer.is_empty() || state.writers == 0)
    }

    /// True when a write would make progress.
    pub fn is_writable(&self) -> bool {
        let state = lock(&self.state);
        self.side == PipeSide::Write && state.readers > 0 && state.buffer.len() < state.capacity
    }

    /// True when every descriptor on the other end is closed.
    pub fn peer_closed(&self) -> bool {
        let state = lock(&self.state);
        match self.side {
            PipeSide::Read => state.writers == 0,
            PipeSide::Write => state.readers == 0,
        }
    }

    /// Bytes currently buffered.
    pub fn buffered(&self) -> usize {
        lock(&self.state).buffer.len()
    }
}

impl Clone for PipeEnd {
    /// Duplicates this descriptor: the same end of the same pipe.
    fn clone(&self) -> Self {
        {
            let mut state = lock(&self.state);
            match self.side {
                PipeSide::Read => state.readers += 1,
                PipeSide::Write => state.writers += 1,
            }
        }
        Self {
            state: Arc::clone(&self.state),
            side: self.side,
        }
    }
}

impl Drop for PipeEnd {
    fn drop(&mut self) {
        let mut state = lock(&self.state);
        match self.side {
            PipeSide::Read => state.readers = state.readers.saturating_sub(1),
            PipeSide::Write => state.writers = state.writers.saturating_sub(1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_bytes() {
        let (mut read, mut write) = PipeEnd::new(16);
        assert_eq!(write.write(b"hello").unwrap(), 5);
        assert!(read.is_readable());
        let mut buf = [0u8; 8];
        assert_eq!(read.read(&mut buf).unwrap(), 5);
        assert_eq!(&buf[..5], b"hello");
    }

    #[test]
    fn reader_sees_eof_after_writers_close() {
        let (mut read, write) = PipeEnd::new(16);
        drop(write);
        assert!(read.is_readable());
        let mut buf = [0u8; 4];
        assert_eq!(read.read(&mut buf).unwrap(), 0);
    }

    #[test]
    fn writer_sees_epipe_after_readers_close() {
        let (read, mut write) = PipeEnd::new(16);
        drop(read);
        assert_eq!(
            write.write(b"x").unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
    }

    #[test]
    fn empty_and_full_pipes_would_block() {
        let (mut read, mut write) = PipeEnd::new(4);
        let mut buf = [0u8; 4];
        assert_eq!(
            read.read(&mut buf).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(write.write(b"abcd").unwrap(), 4);
        assert_eq!(
            write.write(b"e").unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(!write.is_writable());
    }

    #[test]
    fn clones_share_one_end() {
        let (mut read, write) = PipeEnd::new(16);
        let mut second_read = read.clone();
        assert_eq!(read.buffered(), 0);
        drop(write);
        let mut buf = [0u8; 1];
        assert_eq!(read.read(&mut buf).unwrap(), 0);
        assert_eq!(second_read.read(&mut buf).unwrap(), 0);
        // The writer is only really gone once every read clone is closed, but
        // EOF is already visible because the write end is gone.
        assert!(second_read.peer_closed());
    }
}
