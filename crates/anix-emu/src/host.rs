//! Host bridges.
//!
//! Every bridge is a trait so the runtime can run headless in tests and back
//! the same calls with Darwin services on iOS. The plan ("Isolation boundary")
//! scopes each bridge per guest with an explicit capability grant; capability
//! checking lives above these traits in the app layer, and this crate only
//! defines the calls.
//!
//! [`HeadlessHost`] implements every bridge with in-memory state for tests.

use std::io;
use std::collections::VecDeque;

/// Output to the guest terminal.
pub trait TerminalOutput {
    /// Writes bytes to the guest's standard output.
    fn write_stdout(&mut self, bytes: &[u8]) -> io::Result<()>;
    /// Writes bytes to the guest's standard error.
    fn write_stderr(&mut self, bytes: &[u8]) -> io::Result<()>;
}

/// Input from the guest terminal.
pub trait TerminalInput {
    /// Reads available input, returning the number of bytes read.
    fn read_input(&mut self, buf: &mut [u8]) -> io::Result<usize>;

    /// Number of bytes waiting to be read, when the bridge can tell.
    ///
    /// `ppoll` reports standard input readable when this is nonzero. The
    /// default bridge cannot inspect its buffer and reports zero.
    fn input_pending(&mut self) -> usize {
        0
    }
}

/// Clipboard access shared with the user.
pub trait Clipboard {
    /// Reads the clipboard text.
    fn read_clipboard(&mut self) -> io::Result<String>;
    /// Replaces the clipboard text.
    fn write_clipboard(&mut self, text: &str) -> io::Result<()>;
}

/// User notifications.
pub trait Notifications {
    /// Posts a notification with a title and body.
    fn notify(&mut self, title: &str, body: &str) -> io::Result<()>;
}

/// Audio output. A placeholder until the iOS audio backend lands.
pub trait Audio {
    /// Plays signed 16-bit samples.
    ///
    /// TODO(docs/ios-rescope-plan.md "Host bridge protocols"): connect to the
    /// iOS audio backend.
    fn play_audio(&mut self, samples: &[i16]) -> io::Result<()>;
}

/// Every host bridge in one bound.
pub trait Host: TerminalOutput + TerminalInput + Clipboard + Notifications + Audio {}

impl<T> Host for T where T: TerminalOutput + TerminalInput + Clipboard + Notifications + Audio {}

/// A host bridge set that records everything in memory.
#[derive(Debug, Default)]
pub struct HeadlessHost {
    /// Bytes written to standard output.
    pub stdout: Vec<u8>,
    /// Bytes written to standard error.
    pub stderr: Vec<u8>,
    /// Bytes returned by [`TerminalInput::read_input`].
    pub input: VecDeque<u8>,
    /// Current clipboard text.
    pub clipboard: String,
    /// Posted notifications as `(title, body)` pairs.
    pub notifications: Vec<(String, String)>,
    /// Samples passed to [`Audio::play_audio`].
    pub audio: Vec<i16>,
}

impl HeadlessHost {
    /// Creates an empty host.
    pub fn new() -> Self {
        Self::default()
    }

    /// Queues bytes for the next [`TerminalInput::read_input`] call.
    pub fn push_input(&mut self, bytes: &[u8]) {
        self.input.extend(bytes.iter().copied());
    }
}

impl TerminalOutput for HeadlessHost {
    fn write_stdout(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.stdout.extend_from_slice(bytes);
        Ok(())
    }

    fn write_stderr(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.stderr.extend_from_slice(bytes);
        Ok(())
    }
}

impl TerminalInput for HeadlessHost {
    fn read_input(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = buf.len().min(self.input.len());
        for slot in buf.iter_mut().take(count) {
            *slot = self.input.pop_front().expect("input length was checked");
        }
        Ok(count)
    }

    fn input_pending(&mut self) -> usize {
        self.input.len()
    }
}

impl Clipboard for HeadlessHost {
    fn read_clipboard(&mut self) -> io::Result<String> {
        Ok(self.clipboard.clone())
    }

    fn write_clipboard(&mut self, text: &str) -> io::Result<()> {
        self.clipboard = text.to_owned();
        Ok(())
    }
}

impl Notifications for HeadlessHost {
    fn notify(&mut self, title: &str, body: &str) -> io::Result<()> {
        self.notifications.push((title.to_owned(), body.to_owned()));
        Ok(())
    }
}

impl Audio for HeadlessHost {
    fn play_audio(&mut self, samples: &[i16]) -> io::Result<()> {
        self.audio.extend_from_slice(samples);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_host_records_bridge_calls() {
        let mut host = HeadlessHost::new();
        host.write_stdout(b"out").unwrap();
        host.write_stderr(b"err").unwrap();
        host.push_input(b"in");
        let mut input = [0u8; 2];
        assert_eq!(host.read_input(&mut input).unwrap(), 2);
        assert_eq!(&input, b"in");
        host.write_clipboard("clip").unwrap();
        assert_eq!(host.read_clipboard().unwrap(), "clip");
        host.notify("title", "body").unwrap();
        host.play_audio(&[1, -1]).unwrap();
        assert_eq!(host.stdout, b"out");
        assert_eq!(host.stderr, b"err");
        assert_eq!(host.notifications, vec![("title".into(), "body".into())]);
        assert_eq!(host.audio, vec![1, -1]);
    }
}
