//! Host bridges for an FFI session.
//!
//! [`CaptureHost`] keeps the guest terminal in memory so the C caller can
//! drive the guest from Swift: standard output and standard error land in one
//! ordered output buffer, and standard input is served from an input buffer
//! the caller fills with [`CaptureHost::push_input`]. Clipboard text is kept in
//! memory and notifications are accepted and discarded. The host also owns the
//! session's [`SessionAudio`], connecting guest `/dev/anix-audio` PCM traffic
//! to the FFI audio queue.

use std::collections::VecDeque;
use std::io;

use anix_emu::audio::{AudioError, PCM_DEVICE_FORMAT};
use anix_emu::host::{Audio, Clipboard, Host, Notifications, TerminalInput, TerminalOutput};

use crate::audio::SessionAudio;

/// Most terminal input kept pending for the guest.
///
/// A caller that writes more is told how many bytes were accepted and can
/// retry after the guest has read some of them.
pub(crate) const MAX_PENDING_INPUT: usize = 1 << 20;

/// Host bridges that capture terminal output and serve terminal input from
/// buffers.
#[derive(Debug)]
pub(crate) struct CaptureHost {
    output: VecDeque<u8>,
    input: VecDeque<u8>,
    clipboard: String,
    audio: SessionAudio,
}

impl CaptureHost {
    /// Creates an empty host with a fresh audio session.
    pub(crate) fn new() -> Self {
        Self {
            output: VecDeque::new(),
            input: VecDeque::new(),
            clipboard: String::new(),
            audio: SessionAudio::new(),
        }
    }

    /// The session audio bridge.
    pub(crate) fn audio(&self) -> &SessionAudio {
        &self.audio
    }

    /// The session audio bridge, mutably.
    pub(crate) fn audio_mut(&mut self) -> &mut SessionAudio {
        &mut self.audio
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
    fn play_audio(&mut self, samples: &[i16]) -> io::Result<()> {
        if samples.is_empty() {
            return Ok(());
        }
        if samples.len() % usize::from(PCM_DEVICE_FORMAT.channels) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                AudioError::InvalidFormat,
            ));
        }
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        self.audio
            .push(PCM_DEVICE_FORMAT, &bytes)
            .map_err(audio_io_error)
    }

    fn read_audio(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        let read = self.audio.read_capture(output);
        if read > 0 {
            return Ok(read);
        }
        if self.audio.is_closed() {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, AudioError::Closed))
        } else {
            Err(io::Error::from(io::ErrorKind::WouldBlock))
        }
    }

    fn read_audio_ready(&self) -> bool {
        self.audio.capture_ready()
    }

    fn write_audio_ready(&self) -> bool {
        self.audio.playback_writable()
    }
}

/// Maps the session bridge's failures onto the host bridge's I/O errors.
///
/// Queue exhaustion and unavailable input become non-blocking waits, a closed
/// bridge becomes a broken pipe, denied microphone access keeps its permission
/// error, and malformed formats or transitions become invalid input.
fn audio_io_error(error: AudioError) -> io::Error {
    let kind = match error {
        AudioError::Full | AudioError::InputUnavailable => io::ErrorKind::WouldBlock,
        AudioError::Closed => io::ErrorKind::BrokenPipe,
        AudioError::PermissionDenied => io::ErrorKind::PermissionDenied,
        AudioError::InvalidFormat | AudioError::InvalidTransition { .. } => {
            io::ErrorKind::InvalidInput
        }
    };
    io::Error::new(kind, error)
}

/// Compile-time proof that every bridge is implemented.
fn _assert_host<H: Host>() {}

const _: fn() = || _assert_host::<CaptureHost>();

#[cfg(test)]
mod tests {
    use super::*;
    use anix_emu::audio::{
        MicPermission, OutputRoute, SessionState, PCM_DEVICE_FRAME_BYTES,
    };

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

    #[test]
    fn audio_playback_and_capture_reach_the_session_bridge() {
        let mut host = CaptureHost::new();
        host.play_audio(&[0, 16384, -16384, -32768]).unwrap();
        let mut playback = [0u8; 16];
        assert_eq!(
            host.audio_mut().read_playback(&mut playback),
            playback.len()
        );
        let expected_playback: Vec<u8> = [0.0f32, 0.5, -0.5, -1.0]
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        assert_eq!(&playback, &expected_playback[..]);

        host.audio_mut().set_route(OutputRoute::Speaker, true);
        host.audio_mut().set_mic_permission(MicPermission::Granted);
        let host_capture: Vec<u8> = [0.5f32, -0.25, 0.0, 0.25]
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        host.audio_mut()
            .capture(PCM_DEVICE_FORMAT, &host_capture)
            .unwrap();
        let mut capture = [0u8; 8];
        assert!(host.read_audio_ready());
        assert_eq!(host.read_audio(&mut capture).unwrap(), capture.len());
        let expected_capture: Vec<u8> = [16384i16, -8192, 0, 8192]
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        assert_eq!(&capture, &expected_capture[..]);
        assert!(!host.read_audio_ready());

        assert_eq!(
            host.read_audio(&mut capture).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(host.read_audio(&mut []).unwrap(), 0);
        assert_eq!(
            host.play_audio(&[1, 2, 3]).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(host.play_audio(&[]).unwrap(), ());
    }

    #[test]
    fn audio_capture_readiness_pauses_and_resumes() {
        let mut host = CaptureHost::new();
        let mut buffer = [0u8; 4];
        assert!(!host.read_audio_ready());
        assert_eq!(
            host.read_audio(&mut buffer).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(host.read_audio(&mut []).unwrap(), 0);

        host.audio_mut().set_route(OutputRoute::Speaker, true);
        host.audio_mut().set_mic_permission(MicPermission::Granted);
        let host_capture: Vec<u8> = [0.5f32, -0.25]
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        host.audio_mut()
            .capture(PCM_DEVICE_FORMAT, &host_capture)
            .unwrap();
        assert!(host.read_audio_ready());
        let stats = host.audio().stats();
        assert_eq!(host.audio().stats(), stats);

        host.audio_mut().set_state(SessionState::Interrupted).unwrap();
        assert!(!host.read_audio_ready());
        assert_eq!(
            host.read_audio(&mut buffer).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(host.audio().stats(), stats);

        host.audio_mut().set_state(SessionState::Active).unwrap();
        assert!(host.read_audio_ready());
        assert_eq!(host.read_audio(&mut buffer).unwrap(), 4);
        assert_eq!(buffer, [0x00, 0x40, 0x00, 0xE0]);
        assert!(!host.read_audio_ready());
    }

    #[test]
    fn audio_playback_readiness_reports_full_queue() {
        let mut host = CaptureHost::new();
        assert!(host.write_audio_ready());
        let frame = [0u8; PCM_DEVICE_FRAME_BYTES];
        for _ in 0..crate::audio::QUEUE_CAPACITY {
            host.audio_mut().push(PCM_DEVICE_FORMAT, &frame).unwrap();
        }
        assert!(!host.write_audio_ready());
        let stats = host.audio().stats();
        assert_eq!(stats.pushed, crate::audio::QUEUE_CAPACITY as u64);
        assert_eq!(
            host.play_audio(&[0, 0]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(host.audio().stats().dropped, stats.dropped + 1);

        host.audio_mut().clear();
        assert!(host.write_audio_ready());
    }

    #[test]
    fn audio_closed_bridge_reports_errors_and_not_ready() {
        let mut host = CaptureHost::new();
        let mut buffer = [0u8; 4];
        host.audio_mut().close();
        assert!(!host.read_audio_ready());
        assert!(!host.write_audio_ready());
        assert_eq!(
            host.read_audio(&mut buffer).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert_eq!(host.read_audio(&mut []).unwrap(), 0);
        assert_eq!(
            host.play_audio(&[0, 0]).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
    }
}
