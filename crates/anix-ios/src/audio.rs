//! Per-session guest audio bridge.
//!
//! [`SessionAudio`] wraps [`AudioBridge`] for one session and adds byte queues
//! in front of the drained buffers, so a C caller can read arbitrary byte
//! chunks across calls without losing samples. The host format is fixed to
//! 48 kHz stereo `f32` little-endian and each bridge queue holds at most 64
//! buffers.
//!
//! Payloads are bounded before any bytes are copied or retained:
//!
//! - [`MAX_AUDIO_BUFFER_BYTES`] limits one push or capture input buffer.
//! - [`MAX_PENDING_AUDIO_BYTES`] limits the total retained audio per session:
//!   pending byte queues plus queued buffers after their target-format
//!   conversion in both directions.
//!
//! Conversion can expand bytes, so each request predicts its converted size
//! without allocating and is rejected before copying when the total would
//! exceed the pending bound. Draining moves queued buffers into pending bytes
//! without increasing that total, so the pending queues stay bounded too.

use std::collections::VecDeque;

use anix_emu::audio::{
    AudioBridge, AudioError, AudioFormat, AudioStats, MicPermission, OutputRoute, PcmBuffer,
    SampleFormat, SessionState, PCM_DEVICE_FORMAT, PCM_DEVICE_FRAME_BYTES,
};

/// Sample rate of the fixed host audio format.
pub(crate) const HOST_SAMPLE_RATE: u32 = 48_000;
/// Channel count of the fixed host audio format.
pub(crate) const HOST_CHANNELS: u8 = 2;
/// Sample encoding of the fixed host audio format.
pub(crate) const HOST_SAMPLE_FORMAT: SampleFormat = SampleFormat::F32Le;
/// Interleaved host format used by playback and microphone audio.
pub(crate) const HOST_FORMAT: AudioFormat =
    AudioFormat::new(HOST_SAMPLE_RATE, HOST_CHANNELS, HOST_SAMPLE_FORMAT);
/// Maximum input bytes accepted by one playback push or capture call.
pub(crate) const MAX_AUDIO_BUFFER_BYTES: usize = 1 << 20;
/// Maximum total bytes retained across queued and pending audio both ways.
pub(crate) const MAX_PENDING_AUDIO_BYTES: usize = 4 << 20;
/// Maximum number of buffers accepted per playback or capture queue.
pub(crate) const QUEUE_CAPACITY: usize = 64;

/// Audio state owned by one guest session.
#[derive(Debug)]
pub(crate) struct SessionAudio {
    bridge: AudioBridge,
    playback_pending: VecDeque<u8>,
    capture_pending: VecDeque<u8>,
    playback_queued_bytes: usize,
    capture_queued_bytes: usize,
    precheck_dropped: u64,
}

impl SessionAudio {
    /// Creates an open bridge on the fixed host format and default session
    /// state.
    pub(crate) fn new() -> Self {
        let bridge = AudioBridge::new(HOST_FORMAT, QUEUE_CAPACITY)
            .expect("fixed host audio format is valid");
        Self {
            bridge,
            playback_pending: VecDeque::new(),
            capture_pending: VecDeque::new(),
            playback_queued_bytes: 0,
            capture_queued_bytes: 0,
            precheck_dropped: 0,
        }
    }

    /// The host format playback drains in.
    pub(crate) fn host_format(&self) -> AudioFormat {
        self.bridge.host_format()
    }

    /// Whether the underlying bridge is closed.
    pub(crate) fn is_closed(&self) -> bool {
        self.bridge.is_closed()
    }

    /// Whether captured guest audio is ready to read without blocking.
    ///
    /// Readiness is non-mutating: it neither drains buffers nor counts
    /// underruns. Paused sessions report not ready even when bytes are queued.
    pub(crate) fn capture_ready(&self) -> bool {
        self.bridge.state() == SessionState::Active
            && (!self.capture_pending.is_empty() || self.bridge.queued_capture() > 0)
    }

    /// Whether the guest playback device can accept one S16LE stereo frame
    /// without blocking.
    ///
    /// Readiness is non-mutating. It requires an open bridge, room in the
    /// playback queue, and retained PCM budget for the frame in host format.
    pub(crate) fn playback_writable(&self) -> bool {
        if self.bridge.is_closed()
            || self.bridge.queued_playback() >= self.bridge.capacity()
        {
            return false;
        }
        let Some(incoming) =
            converted_len(PCM_DEVICE_FORMAT, PCM_DEVICE_FRAME_BYTES, self.bridge.host_format())
        else {
            return false;
        };
        self.retained_bytes()
            .checked_add(incoming)
            .is_some_and(|total| total <= MAX_PENDING_AUDIO_BYTES)
    }

    /// Closes the bridge for tests that exercise closed-device errors.
    #[cfg(test)]
    pub(crate) fn close(&mut self) {
        self.bridge.close();
    }

    /// Validates a playback push before the caller copies its payload.
    ///
    /// Checks the guest format, frame alignment, per-buffer size, bridge queue
    /// availability, and the session pending-byte budget. Rejections counted
    /// by the wrapper increment the dropped statistic; bridge rejections let
    /// the bridge count them.
    pub(crate) fn prepare_push(
        &mut self,
        format: AudioFormat,
        len: usize,
    ) -> Result<(), AudioError> {
        if let Err(error) = format.validate() {
            return Err(self.reject_precheck(error));
        }
        if len > MAX_AUDIO_BUFFER_BYTES || len % format.frame_size() != 0 {
            return Err(self.reject_precheck(AudioError::InvalidFormat));
        }
        if self.bridge.is_closed()
            || self.bridge.queued_playback() >= self.bridge.capacity()
        {
            return Err(self.probe_push_rejection(format));
        }
        let converted = match converted_len(format, len, self.bridge.host_format()) {
            Some(bytes) => bytes,
            None => return Err(self.reject_precheck(AudioError::Full)),
        };
        self.check_retained(converted)
    }

    /// Queues guest playback PCM, validating bounds before copying the slice.
    pub(crate) fn push(&mut self, format: AudioFormat, data: &[u8]) -> Result<(), AudioError> {
        self.prepare_push(format, data.len())?;
        let converted = converted_len(format, data.len(), self.bridge.host_format())
            .ok_or(AudioError::Full)?;
        let buffer = PcmBuffer::new(format, data.to_vec())?;
        self.bridge.push(buffer)?;
        self.playback_queued_bytes += converted;
        Ok(())
    }

    /// Validates a capture request before the caller copies its payload.
    ///
    /// Permission, input availability, guest format, and bridge queue room are
    /// checked first, then the host payload size, frame alignment, and pending
    /// byte budget. Bridge-gate rejections are counted as dropped by the
    /// bridge; wrapper size and budget rejections increment the wrapper count.
    pub(crate) fn prepare_capture(
        &mut self,
        guest_format: AudioFormat,
        len: usize,
    ) -> Result<(), AudioError> {
        if self.bridge.is_closed()
            || guest_format.validate().is_err()
            || self.bridge.mic_permission() != MicPermission::Granted
            || !self.bridge.input_available()
            || self.bridge.queued_capture() >= self.bridge.capacity()
        {
            return Err(self.probe_capture_rejection(guest_format));
        }
        let host = self.bridge.host_format();
        if len > MAX_AUDIO_BUFFER_BYTES || len % host.frame_size() != 0 {
            return Err(self.reject_precheck(AudioError::InvalidFormat));
        }
        let converted = match converted_len(host, len, guest_format) {
            Some(bytes) => bytes,
            None => return Err(self.reject_precheck(AudioError::Full)),
        };
        self.check_retained(converted)
    }

    /// Queues host microphone PCM converted to `guest_format`.
    pub(crate) fn capture(
        &mut self,
        guest_format: AudioFormat,
        data: &[u8],
    ) -> Result<(), AudioError> {
        self.prepare_capture(guest_format, data.len())?;
        let host = self.bridge.host_format();
        let converted = converted_len(host, data.len(), guest_format).ok_or(AudioError::Full)?;
        let buffer = PcmBuffer::new(host, data.to_vec())?;
        self.bridge.capture(buffer, guest_format)?;
        self.capture_queued_bytes += converted;
        Ok(())
    }

    /// Drains playback buffers into pending bytes and copies up to `output.len()`
    /// bytes to the caller.
    ///
    /// Nothing is drained or returned while the session is not active, so a
    /// paused queue survives until it resumes. A positive-capacity read while
    /// active drains queued bridge buffers when pending bytes do not fill the
    /// capacity. When both are empty it calls [`AudioBridge::drain`], which
    /// counts one underrun.
    pub(crate) fn read_playback(&mut self, output: &mut [u8]) -> usize {
        if output.is_empty() || self.bridge.state() != SessionState::Active {
            return 0;
        }
        if self.playback_pending.len() < output.len() {
            if self.bridge.queued_playback() > 0 {
                let expected = self.playback_queued_bytes;
                self.playback_queued_bytes = 0;
                let mut drained = 0usize;
                for buffer in self.bridge.drain() {
                    drained += buffer.data().len();
                    self.playback_pending.extend(buffer.data().iter().copied());
                }
                debug_assert_eq!(drained, expected);
            } else if self.playback_pending.is_empty() {
                let _ = self.bridge.drain();
            }
        }
        copy_pending(&mut self.playback_pending, output)
    }

    /// Drains converted capture buffers into pending bytes and copies up to
    /// `output.len()` bytes to the caller.
    ///
    /// Follows the same pause, active-drain, and underrun rules as
    /// [`Self::read_playback`].
    pub(crate) fn read_capture(&mut self, output: &mut [u8]) -> usize {
        if output.is_empty() || self.bridge.state() != SessionState::Active {
            return 0;
        }
        if self.capture_pending.len() < output.len() {
            if self.bridge.queued_capture() > 0 {
                let expected = self.capture_queued_bytes;
                self.capture_queued_bytes = 0;
                let mut drained = 0usize;
                for buffer in self.bridge.drain_capture() {
                    drained += buffer.data().len();
                    self.capture_pending.extend(buffer.data().iter().copied());
                }
                debug_assert_eq!(drained, expected);
            } else if self.capture_pending.is_empty() {
                let _ = self.bridge.drain_capture();
            }
        }
        copy_pending(&mut self.capture_pending, output)
    }

    /// Records the output route and whether audio input is available.
    ///
    /// Changing the route leaves queued audio and the session state untouched.
    pub(crate) fn set_route(&mut self, route: OutputRoute, input_available: bool) {
        self.bridge.set_route(route);
        self.bridge.set_input_available(input_available);
    }

    /// Records the host microphone permission.
    pub(crate) fn set_mic_permission(&mut self, permission: MicPermission) {
        self.bridge.set_mic_permission(permission);
    }

    /// Moves the audio session to `state`.
    pub(crate) fn set_state(&mut self, state: SessionState) -> Result<(), AudioError> {
        self.bridge.transition(state)
    }

    /// Discards queued bridge buffers and any drained bytes not yet read.
    ///
    /// Statistics stay cumulative for the session's lifetime.
    pub(crate) fn clear(&mut self) {
        self.bridge.clear();
        self.playback_pending.clear();
        self.capture_pending.clear();
        self.playback_queued_bytes = 0;
        self.capture_queued_bytes = 0;
    }

    /// A snapshot of the bridge counters plus wrapper pre-validation drops.
    pub(crate) fn stats(&self) -> AudioStats {
        let mut stats = self.bridge.stats();
        stats.dropped = stats.dropped.saturating_add(self.precheck_dropped);
        stats
    }

    fn retained_bytes(&self) -> usize {
        self.playback_pending.len()
            + self.capture_pending.len()
            + self.playback_queued_bytes
            + self.capture_queued_bytes
    }

    fn check_retained(&mut self, incoming: usize) -> Result<(), AudioError> {
        let total = self.retained_bytes().checked_add(incoming);
        match total {
            Some(total) if total <= MAX_PENDING_AUDIO_BYTES => Ok(()),
            _ => Err(self.reject_precheck(AudioError::Full)),
        }
    }

    fn reject_precheck(&mut self, error: AudioError) -> AudioError {
        self.precheck_dropped = self.precheck_dropped.saturating_add(1);
        error
    }

    fn probe_push_rejection(&mut self, format: AudioFormat) -> AudioError {
        let empty = PcmBuffer::new(format, Vec::new())
            .expect("push format is validated before probing rejection");
        match self.bridge.push(empty) {
            Err(error) => error,
            Ok(()) => unreachable!("bridge push rejection probe was queued"),
        }
    }

    fn probe_capture_rejection(&mut self, guest_format: AudioFormat) -> AudioError {
        let empty = PcmBuffer::new(self.bridge.host_format(), Vec::new())
            .expect("fixed host format is valid");
        match self.bridge.capture(empty, guest_format) {
            Err(error) => error,
            Ok(()) => unreachable!("bridge capture rejection probe was queued"),
        }
    }
}

/// Predicts the byte length of converting `data_len` bytes from `source` to
/// `target`, matching [`PcmBuffer::convert`] without allocating.
fn converted_len(source: AudioFormat, data_len: usize, target: AudioFormat) -> Option<usize> {
    if source.validate().is_err() || target.validate().is_err() {
        return None;
    }
    if source == target {
        return Some(data_len);
    }
    let source_frames = data_len / source.frame_size();
    if source_frames == 0 {
        return Some(0);
    }
    let out_frames = (source_frames as u128 * target.sample_rate as u128
        + source.sample_rate as u128 / 2)
        / source.sample_rate as u128;
    let out_frames = usize::try_from(out_frames).ok()?;
    out_frames.checked_mul(target.frame_size())
}

fn copy_pending(pending: &mut VecDeque<u8>, output: &mut [u8]) -> usize {
    let count = output.len().min(pending.len());
    for (slot, byte) in output[..count].iter_mut().zip(pending.drain(..count)) {
        *slot = byte;
    }
    count
}
