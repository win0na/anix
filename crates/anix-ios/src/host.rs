//! Host bridges for an FFI session.
//!
//! [`CaptureHost`] keeps the guest terminal in memory so the C caller can
//! drive the guest from Swift: standard output and standard error land in one
//! ordered output buffer, and standard input is served from an input buffer
//! the caller fills with [`CaptureHost::push_input`]. Clipboard text is kept in
//! memory and notifications and audio are accepted and discarded; the real
//! iOS bridges arrive with the app layer.

use std::collections::VecDeque;
use std::io;

use anix_emu::host::{Audio, Clipboard, Host, Notifications, TerminalInput, TerminalOutput};

/// Most terminal input kept pending for the guest.
///
/// A caller that writes more is told how many bytes were accepted and can
/// retry after the guest has read some of them.
pub(crate) const MAX_PENDING_INPUT: usize = 1 << 20;

/// Host bridges that capture terminal output and serve terminal input from
/// buffers.
#[derive(Debug, Default)]
pub(crate) struct CaptureHost {
    output: VecDeque<u8>,
    input: VecDeque<u8>,
    clipboard: String,
}

impl CaptureHost {
    /// Creates an empty host.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Queues `bytes` for the guest to read, returning how many were accepted.
    ///
    /// At most [`MAX_PENDING_INPUT`] bytes are buffered.
    pub(crate) fn push_input(&mut self, bytes: &[u8]) -> usize {
        let space = MAX_PENDING_INPUT.saturating_sub(self.input.len());
        let accepted = bytes.len().min(space);
        self.input.extend(bytes[..accepted].iter().copied());
        accepted
    }

    /// Moves captured output into `buffer`, returning how many bytes were
    /// copied. Bytes that do not fit stay buffered.
    pub(crate) fn read_output(&mut self, buffer: &mut [u8]) -> usize {
        let count = buffer.len().min(self.output.len());
        for (slot, byte) in buffer.iter_mut().zip(self.output.drain(..count)) {
            *slot = byte;
        }
        count
    }
}

impl TerminalOutput for CaptureHost {
    fn write_stdout(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.output.extend(bytes.iter().copied());
        Ok(())
    }

    fn write_stderr(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.output.extend(bytes.iter().copied());
        Ok(())
    }
}

impl TerminalInput for CaptureHost {
    fn read_input(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = buf.len().min(self.input.len());
        for (slot, byte) in buf.iter_mut().zip(self.input.drain(..count)) {
            *slot = byte;
        }
        Ok(count)
    }
}

impl Clipboard for CaptureHost {
    fn read_clipboard(&mut self) -> io::Result<String> {
        Ok(self.clipboard.clone())
    }

    fn write_clipboard(&mut self, text: &str) -> io::Result<()> {
        self.clipboard = text.to_owned();
        Ok(())
    }
}

impl Notifications for CaptureHost {
    fn notify(&mut self, _title: &str, _body: &str) -> io::Result<()> {
        Ok(())
    }
}

impl Audio for CaptureHost {
    fn play_audio(&mut self, _samples: &[i16]) -> io::Result<()> {
        Ok(())
    }
}

/// Compile-time proof that every bridge is implemented.
fn _assert_host<H: Host>() {}

const _: fn() = || _assert_host::<CaptureHost>();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_and_output_round_trip_through_buffers() {
        let mut host = CaptureHost::new();
        assert_eq!(host.push_input(b"hey"), 3);
        host.write_stdout(b"out").unwrap();
        host.write_stderr(b"err").unwrap();

        let mut input = [0u8; 3];
        assert_eq!(host.read_input(&mut input).unwrap(), 3);
        assert_eq!(&input, b"hey");

        let mut output = [0u8; 4];
        assert_eq!(host.read_output(&mut output), 4);
        assert_eq!(&output, b"oute");
        assert_eq!(host.read_output(&mut output), 2);
        assert_eq!(&output[..2], b"rr");
        assert_eq!(host.read_output(&mut output), 0);
    }

    #[test]
    fn input_is_capped() {
        let mut host = CaptureHost::new();
        let big = vec![0u8; MAX_PENDING_INPUT + 16];
        assert_eq!(host.push_input(&big), MAX_PENDING_INPUT);
        assert_eq!(host.push_input(&big), 0);
    }
}
