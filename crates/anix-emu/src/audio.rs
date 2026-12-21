//! Audio bridge.
//!
//! [`AudioBridge`] models the guest-to-host PCM path that the iOS app backs
//! with AVAudioEngine: guest playback buffers queue up, convert to the host
//! format, and drain to the output device, while host microphone buffers
//! travel the other way behind a microphone-permission gate. Alongside the
//! queues it tracks the output route, input availability, microphone
//! permission, and the audio session state, because an interruption has to
//! pause playback without losing queued audio.
//!
//! Format conversion ([`PcmBuffer::convert`]) is a deliberately simple
//! model, not a high-quality resampler: samples pass through `f32`, channels
//! are remapped by duplication or averaging, and rate changes use
//! nearest-frame sample and hold. A real backend hands the formats to
//! AVAudioEngine instead.
//!
//! Nothing here touches a platform API. The app layer maps [`OutputRoute`]
//! changes to `AVAudioSession` route notifications, asks for microphone
//! permission when [`MicPermission`] is unknown, and feeds
//! [`AudioBridge::drain`] into an `AVAudioPlayerNode`.

use std::collections::VecDeque;
use std::fmt;

/// Sample encoding of one PCM channel value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleFormat {
    /// Unsigned 8-bit, silence at 128.
    U8,
    /// Signed 16-bit little-endian.
    S16Le,
    /// Signed 32-bit little-endian.
    S32Le,
    /// 32-bit IEEE float little-endian.
    F32Le,
}

impl SampleFormat {
    /// Size of one sample in bytes.
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::S16Le => 2,
            Self::S32Le | Self::F32Le => 4,
        }
    }
}

/// Layout of interleaved PCM samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioFormat {
    /// Frames per second, for example 48000.
    pub sample_rate: u32,
    /// Interleaved channels per frame, for example 2 for stereo.
    pub channels: u8,
    /// Encoding of each sample.
    pub sample_format: SampleFormat,
}

impl AudioFormat {
    /// Creates a format. Validate it with [`Self::validate`] before use.
    pub const fn new(sample_rate: u32, channels: u8, sample_format: SampleFormat) -> Self {
        Self {
            sample_rate,
            channels,
            sample_format,
        }
    }

    /// Checks that the rate and channel count are nonzero.
    pub fn validate(&self) -> Result<(), AudioError> {
        if self.sample_rate == 0 || self.channels == 0 {
            return Err(AudioError::InvalidFormat);
        }
        Ok(())
    }

    /// Size of one interleaved frame in bytes.
    pub const fn frame_size(&self) -> usize {
        self.channels as usize * self.sample_format.bytes_per_sample()
    }
}

/// Format of the guest PCM character device at `/dev/anix-audio`.
///
/// The device is a fixed 48 kHz stereo S16LE transport. The host bridge
/// converts these samples to and from the host audio backend.
pub const PCM_DEVICE_FORMAT: AudioFormat = AudioFormat::new(48_000, 2, SampleFormat::S16Le);

/// Bytes in one frame of [`PCM_DEVICE_FORMAT`].
pub const PCM_DEVICE_FRAME_BYTES: usize = PCM_DEVICE_FORMAT.frame_size();

/// A validated block of interleaved PCM samples.
///
/// Construction checks the format and that the data is a whole number of
/// frames, so every buffer that exists is convertible.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PcmBuffer {
    format: AudioFormat,
    data: Vec<u8>,
}

impl PcmBuffer {
    /// Wraps interleaved sample bytes.
    ///
    /// Fails with [`AudioError::InvalidFormat`] when the format has a zero
    /// rate or channel count, or when the data is not a whole number of
    /// frames.
    pub fn new(format: AudioFormat, data: Vec<u8>) -> Result<Self, AudioError> {
        format.validate()?;
        if data.len() % format.frame_size() != 0 {
            return Err(AudioError::InvalidFormat);
        }
        Ok(Self { format, data })
    }

    /// The buffer's layout.
    pub const fn format(&self) -> AudioFormat {
        self.format
    }

    /// The interleaved sample bytes.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Number of interleaved frames.
    pub fn frames(&self) -> usize {
        self.data.len() / self.format.frame_size()
    }

    /// Whether the buffer holds no frames.
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Converts the buffer to `target`.
    ///
    /// This is a simple model, not a high-quality resampler:
    ///
    /// - Samples decode to `f32` and re-encode to the target sample format.
    /// - Equal channel counts copy through. Mono fans out to every target
    ///   channel, any source averages down to mono, and otherwise channels
    ///   copy in order with the last source channel repeating.
    /// - Rate changes pick the nearest source frame for each output frame
    ///   (sample and hold), and the output length rounds to the nearest
    ///   frame of the ideal ratio.
    ///
    /// Fails with [`AudioError::InvalidFormat`] when `target` is invalid.
    pub fn convert(&self, target: AudioFormat) -> Result<Self, AudioError> {
        target.validate()?;
        Ok(self.convert_to(target))
    }

    fn convert_to(&self, target: AudioFormat) -> Self {
        if self.format == target {
            return self.clone();
        }
        let source = self.format;
        let source_frames = self.frames();
        if source_frames == 0 {
            return Self {
                format: target,
                data: Vec::new(),
            };
        }
        let out_frames = ((source_frames as u128 * target.sample_rate as u128
            + source.sample_rate as u128 / 2)
            / source.sample_rate as u128) as usize;
        let samples = self.decode();
        let source_channels = source.channels as usize;
        let mut frame = vec![0.0f32; target.channels as usize];
        let mut data = Vec::with_capacity(out_frames * target.frame_size());
        for index in 0..out_frames {
            let source_frame = ((index as u128 * source.sample_rate as u128)
                / target.sample_rate as u128) as usize;
            let source_frame = source_frame.min(source_frames - 1);
            let start = source_frame * source_channels;
            map_channels(&samples[start..start + source_channels], &mut frame);
            for sample in &frame {
                encode_sample(target.sample_format, *sample, &mut data);
            }
        }
        Self {
            format: target,
            data,
        }
    }

    fn decode(&self) -> Vec<f32> {
        let width = self.format.sample_format.bytes_per_sample();
        self.data
            .chunks_exact(width)
            .map(|bytes| decode_sample(self.format.sample_format, bytes))
            .collect()
    }
}

/// Where playback is going, as reported by the host audio session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputRoute {
    /// Built-in speaker.
    Speaker,
    /// Wired or USB headphones.
    Headphones,
    /// Bluetooth output.
    Bluetooth,
    /// AirPlay output.
    AirPlay,
    /// The route is not known yet.
    Unknown,
}

/// Microphone permission as reported by the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicPermission {
    /// The user has not been asked yet.
    Unknown,
    /// Microphone access is allowed.
    Granted,
    /// Microphone access was refused.
    Denied,
}

/// State of the audio session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionState {
    /// Running; queued audio drains.
    Active,
    /// Another app or a call took the session; the queue is paused.
    Interrupted,
    /// The app is in the background; the queue is paused.
    Suspended,
    /// The session was stopped; the queue is paused.
    Stopped,
}

impl SessionState {
    /// Whether a transition from this state to `next` is allowed.
    ///
    /// `Active` moves to any state; `Interrupted` and `Suspended` move back
    /// to `Active` or on to `Stopped`; `Stopped` restarts into `Active`.
    /// Repeating the current state is always allowed.
    pub const fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (
                Self::Active,
                Self::Active | Self::Interrupted | Self::Suspended | Self::Stopped
            ) | (
                Self::Interrupted,
                Self::Interrupted | Self::Active | Self::Suspended | Self::Stopped
            ) | (
                Self::Suspended,
                Self::Suspended | Self::Active | Self::Stopped
            ) | (Self::Stopped, Self::Stopped | Self::Active)
        )
    }

    const fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }
}

/// A rejected audio operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioError {
    /// The format has a zero rate or channel count, or the data is not a
    /// whole number of frames.
    InvalidFormat,
    /// The queue already holds its capacity of buffers.
    Full,
    /// The bridge was closed.
    Closed,
    /// Microphone permission is not granted.
    PermissionDenied,
    /// No audio input is available, for example on a route without a
    /// microphone.
    InputUnavailable,
    /// The session state cannot move from `from` to `to`.
    InvalidTransition {
        /// Current state.
        from: SessionState,
        /// Requested state.
        to: SessionState,
    },
}

impl fmt::Display for AudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFormat => f.write_str("invalid audio format"),
            Self::Full => f.write_str("audio queue is full"),
            Self::Closed => f.write_str("audio bridge is closed"),
            Self::PermissionDenied => f.write_str("microphone permission is not granted"),
            Self::InputUnavailable => f.write_str("no audio input is available"),
            Self::InvalidTransition { from, to } => {
                write!(
                    f,
                    "invalid audio session transition from {from:?} to {to:?}"
                )
            }
        }
    }
}

impl std::error::Error for AudioError {}

/// Counters for one [`AudioBridge`], covering both directions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AudioStats {
    /// Buffers accepted into the playback or capture queue.
    pub pushed: u64,
    /// Buffers rejected by [`AudioBridge::push`] or [`AudioBridge::capture`].
    pub dropped: u64,
    /// Frames produced by conversion in either direction.
    pub converted_frames: u64,
    /// Drains of an empty playback or capture queue while the session was
    /// active.
    pub underruns: u64,
}

/// Host-side model of the guest audio path.
///
/// Playback buffers enter with [`Self::push`] in the guest's format and leave
/// with [`Self::drain`] in the host format. Microphone buffers enter with
/// [`Self::capture`] and leave with [`Self::drain_capture`] in the guest's
/// format. Both queues are bounded by the capacity given to [`Self::new`].
///
/// Draining only happens while the session is [`SessionState::Active`], so an
/// interruption or suspension pauses the queues and a resume keeps their
/// contents. Transitions never discard audio; only [`Self::clear`] does.
#[derive(Debug)]
pub struct AudioBridge {
    host_format: AudioFormat,
    capacity: usize,
    playback: VecDeque<PcmBuffer>,
    capture: VecDeque<PcmBuffer>,
    closed: bool,
    route: OutputRoute,
    input_available: bool,
    mic_permission: MicPermission,
    state: SessionState,
    stats: AudioStats,
}

impl AudioBridge {
    /// Creates an open bridge on the default session state.
    ///
    /// The bridge starts [`SessionState::Active`], with an
    /// [`OutputRoute::Unknown`] route, input available, microphone permission
    /// [`MicPermission::Unknown`], and zero statistics. `capacity` bounds each
    /// queue; zero makes every push fail with [`AudioError::Full`].
    pub fn new(host_format: AudioFormat, capacity: usize) -> Result<Self, AudioError> {
        host_format.validate()?;
        Ok(Self {
            host_format,
            capacity,
            playback: VecDeque::new(),
            capture: VecDeque::new(),
            closed: false,
            route: OutputRoute::Unknown,
            input_available: true,
            mic_permission: MicPermission::Unknown,
            state: SessionState::Active,
            stats: AudioStats::default(),
        })
    }

    /// The format playback drains in.
    pub const fn host_format(&self) -> AudioFormat {
        self.host_format
    }

    /// Maximum number of buffers per queue.
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// Queues a guest playback buffer.
    ///
    /// The buffer is converted to the host format when it drains. Fails with
    /// [`AudioError::Closed`] when the bridge is closed, or
    /// [`AudioError::Full`] when the playback queue is at capacity; either
    /// way the buffer counts as dropped. Queuing is allowed while the session
    /// is paused.
    pub fn push(&mut self, buffer: PcmBuffer) -> Result<(), AudioError> {
        if self.closed {
            self.stats.dropped += 1;
            return Err(AudioError::Closed);
        }
        if self.playback.len() >= self.capacity {
            self.stats.dropped += 1;
            return Err(AudioError::Full);
        }
        self.playback.push_back(buffer);
        self.stats.pushed += 1;
        Ok(())
    }

    /// Drains every queued playback buffer in the host format.
    ///
    /// Returns nothing while the session is not active. An empty queue while
    /// active counts as one underrun.
    pub fn drain(&mut self) -> Vec<PcmBuffer> {
        if !self.state.is_active() {
            return Vec::new();
        }
        if self.playback.is_empty() {
            self.stats.underruns += 1;
            return Vec::new();
        }
        let host = self.host_format;
        let mut out = Vec::with_capacity(self.playback.len());
        for buffer in self.playback.drain(..) {
            let converted = buffer.convert_to(host);
            self.stats.converted_frames += converted.frames() as u64;
            out.push(converted);
        }
        out
    }

    /// Queues a host microphone buffer for the guest.
    ///
    /// The buffer is converted to `guest_format` before it queues. Checks in
    /// order: the bridge is open, `guest_format` is valid, microphone
    /// permission is [`MicPermission::Granted`], input is available, and the
    /// capture queue has room. Every rejection counts as dropped.
    pub fn capture(
        &mut self,
        buffer: PcmBuffer,
        guest_format: AudioFormat,
    ) -> Result<(), AudioError> {
        if self.closed {
            self.stats.dropped += 1;
            return Err(AudioError::Closed);
        }
        if let Err(error) = guest_format.validate() {
            self.stats.dropped += 1;
            return Err(error);
        }
        if self.mic_permission != MicPermission::Granted {
            self.stats.dropped += 1;
            return Err(AudioError::PermissionDenied);
        }
        if !self.input_available {
            self.stats.dropped += 1;
            return Err(AudioError::InputUnavailable);
        }
        if self.capture.len() >= self.capacity {
            self.stats.dropped += 1;
            return Err(AudioError::Full);
        }
        let converted = buffer.convert_to(guest_format);
        self.stats.converted_frames += converted.frames() as u64;
        self.capture.push_back(converted);
        self.stats.pushed += 1;
        Ok(())
    }

    /// Drains every queued microphone buffer in the guest format.
    ///
    /// Returns nothing while the session is not active. An empty queue while
    /// active counts as one underrun.
    pub fn drain_capture(&mut self) -> Vec<PcmBuffer> {
        if !self.state.is_active() {
            return Vec::new();
        }
        if self.capture.is_empty() {
            self.stats.underruns += 1;
            return Vec::new();
        }
        self.capture.drain(..).collect()
    }

    /// Discards queued playback and capture buffers, for suspend or reset.
    ///
    /// Statistics are cumulative for the bridge's lifetime and are not reset.
    pub fn clear(&mut self) {
        self.playback.clear();
        self.capture.clear();
    }

    /// Closes the bridge: [`Self::push`] and [`Self::capture`] return
    /// [`AudioError::Closed`] from now on.
    ///
    /// Queued buffers stay drainable and [`Self::clear`] still works.
    pub fn close(&mut self) {
        self.closed = true;
    }

    /// Whether the bridge is closed.
    pub const fn is_closed(&self) -> bool {
        self.closed
    }

    /// Number of buffers waiting in the playback queue.
    pub fn queued_playback(&self) -> usize {
        self.playback.len()
    }

    /// Number of buffers waiting in the capture queue.
    pub fn queued_capture(&self) -> usize {
        self.capture.len()
    }

    /// Sets the output route the host reports.
    pub fn set_route(&mut self, route: OutputRoute) {
        self.route = route;
    }

    /// The output route the host reports.
    pub const fn route(&self) -> OutputRoute {
        self.route
    }

    /// Records whether audio input is available on the current route.
    pub fn set_input_available(&mut self, available: bool) {
        self.input_available = available;
    }

    /// Whether audio input is available.
    pub const fn input_available(&self) -> bool {
        self.input_available
    }

    /// Records the host microphone permission.
    pub fn set_mic_permission(&mut self, permission: MicPermission) {
        self.mic_permission = permission;
    }

    /// The host microphone permission.
    pub const fn mic_permission(&self) -> MicPermission {
        self.mic_permission
    }

    /// Moves the session to `next`.
    ///
    /// Allowed transitions are described by
    /// [`SessionState::can_transition_to`]; repeating the current state is a
    /// no-op. Fails with [`AudioError::InvalidTransition`] and leaves the
    /// state unchanged otherwise.
    pub fn transition(&mut self, next: SessionState) -> Result<(), AudioError> {
        if self.state == next {
            return Ok(());
        }
        if !self.state.can_transition_to(next) {
            return Err(AudioError::InvalidTransition {
                from: self.state,
                to: next,
            });
        }
        self.state = next;
        Ok(())
    }

    /// The current session state.
    pub const fn state(&self) -> SessionState {
        self.state
    }

    /// A snapshot of the counters.
    pub const fn stats(&self) -> AudioStats {
        self.stats
    }
}

fn decode_sample(format: SampleFormat, bytes: &[u8]) -> f32 {
    match format {
        SampleFormat::U8 => (bytes[0] as f32 - 128.0) / 128.0,
        SampleFormat::S16Le => i16::from_le_bytes([bytes[0], bytes[1]]) as f32 / 32768.0,
        SampleFormat::S32Le => {
            i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f32 / 2_147_483_648.0
        }
        SampleFormat::F32Le => f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
    }
}

fn encode_sample(format: SampleFormat, sample: f32, out: &mut Vec<u8>) {
    let clamped = sample.clamp(-1.0, 1.0);
    match format {
        SampleFormat::U8 => out.push((clamped * 128.0 + 128.0).round().clamp(0.0, 255.0) as u8),
        SampleFormat::S16Le => out.extend_from_slice(
            &((clamped * 32768.0).round().clamp(-32768.0, 32767.0) as i16).to_le_bytes(),
        ),
        SampleFormat::S32Le => out.extend_from_slice(
            &((clamped * 2_147_483_648.0).clamp(-2_147_483_648.0, 2_147_483_647.0) as i32)
                .to_le_bytes(),
        ),
        SampleFormat::F32Le => out.extend_from_slice(&sample.to_le_bytes()),
    }
}

fn map_channels(source: &[f32], out: &mut [f32]) {
    if source.len() == out.len() {
        out.copy_from_slice(source);
    } else if source.len() == 1 {
        out.fill(source[0]);
    } else if out.len() == 1 {
        out[0] = source.iter().sum::<f32>() / source.len() as f32;
    } else {
        for (index, slot) in out.iter_mut().enumerate() {
            *slot = source[index.min(source.len() - 1)];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format(sample_rate: u32, channels: u8, sample_format: SampleFormat) -> AudioFormat {
        AudioFormat::new(sample_rate, channels, sample_format)
    }

    fn pcm(format: AudioFormat, data: Vec<u8>) -> PcmBuffer {
        PcmBuffer::new(format, data).unwrap()
    }

    fn s16_bytes(samples: &[i16]) -> Vec<u8> {
        samples
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect()
    }

    fn f32_samples(buffer: &PcmBuffer) -> Vec<f32> {
        buffer
            .data()
            .chunks_exact(4)
            .map(|bytes| f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
            .collect()
    }

    fn s16_samples(buffer: &PcmBuffer) -> Vec<i16> {
        buffer
            .data()
            .chunks_exact(2)
            .map(|bytes| i16::from_le_bytes([bytes[0], bytes[1]]))
            .collect()
    }

    #[test]
    fn pcm_buffer_validates_format_and_alignment() {
        assert_eq!(
            PcmBuffer::new(format(0, 1, SampleFormat::S16Le), Vec::new()),
            Err(AudioError::InvalidFormat)
        );
        assert_eq!(
            PcmBuffer::new(format(48000, 0, SampleFormat::S16Le), Vec::new()),
            Err(AudioError::InvalidFormat)
        );
        assert_eq!(
            PcmBuffer::new(format(48000, 2, SampleFormat::S16Le), vec![0; 3]),
            Err(AudioError::InvalidFormat)
        );
        let buffer = pcm(format(48000, 2, SampleFormat::S16Le), vec![0; 8]);
        assert_eq!(buffer.frames(), 2);
        assert!(!buffer.is_empty());
        assert!(pcm(format(48000, 1, SampleFormat::U8), Vec::new()).is_empty());
    }

    #[test]
    fn converts_sample_formats() {
        let source = pcm(format(8000, 1, SampleFormat::U8), vec![0, 128, 255]);
        let converted = source
            .convert(format(8000, 1, SampleFormat::F32Le))
            .unwrap();
        assert_eq!(converted.format(), format(8000, 1, SampleFormat::F32Le));
        assert_eq!(f32_samples(&converted), vec![-1.0, 0.0, 127.0 / 128.0]);

        // Re-encoding the same format is an exact copy, even for s32 where
        // the f32 intermediate would lose low bits.
        let extreme = pcm(
            format(48000, 1, SampleFormat::S32Le),
            i32::MAX.to_le_bytes().to_vec(),
        );
        assert_eq!(extreme.convert(extreme.format()).unwrap(), extreme);
    }

    #[test]
    fn queues_are_bounded_and_close() {
        let host = format(48000, 1, SampleFormat::F32Le);
        let mut bridge = AudioBridge::new(host, 2).unwrap();
        let guest = format(48000, 1, SampleFormat::S16Le);
        let playback = |value: i16| pcm(guest, s16_bytes(&[value]));

        bridge.push(playback(1)).unwrap();
        bridge.push(playback(2)).unwrap();
        assert_eq!(bridge.push(playback(3)), Err(AudioError::Full));
        assert_eq!(bridge.stats().pushed, 2);
        assert_eq!(bridge.stats().dropped, 1);
        assert_eq!(bridge.queued_playback(), 2);
        assert_eq!(bridge.drain().len(), 2);

        // Capture shares the same capacity.
        bridge.set_mic_permission(MicPermission::Granted);
        let microphone = || pcm(host, vec![0; 4]);
        bridge.capture(microphone(), guest).unwrap();
        bridge.capture(microphone(), guest).unwrap();
        assert_eq!(bridge.capture(microphone(), guest), Err(AudioError::Full));
        bridge.clear();

        bridge.close();
        assert!(bridge.is_closed());
        assert_eq!(bridge.push(playback(4)), Err(AudioError::Closed));
        assert_eq!(bridge.capture(microphone(), guest), Err(AudioError::Closed));
        assert_eq!(bridge.stats().pushed, 4);
        assert_eq!(bridge.stats().dropped, 4);
    }

    #[test]
    fn converts_s16_to_f32() {
        let host = format(48000, 1, SampleFormat::F32Le);
        let mut bridge = AudioBridge::new(host, 4).unwrap();
        let guest = format(48000, 1, SampleFormat::S16Le);
        bridge
            .push(pcm(guest, s16_bytes(&[0, 16384, -32768])))
            .unwrap();

        let drained = bridge.drain();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].format(), host);
        assert_eq!(f32_samples(&drained[0]), vec![0.0, 0.5, -1.0]);
        assert_eq!(bridge.stats().converted_frames, 3);
    }

    #[test]
    fn duplicates_mono_into_stereo() {
        let host = format(8000, 2, SampleFormat::S16Le);
        let mut bridge = AudioBridge::new(host, 4).unwrap();
        let guest = format(8000, 1, SampleFormat::S16Le);
        bridge.push(pcm(guest, s16_bytes(&[1000, -1000]))).unwrap();

        let drained = bridge.drain();
        assert_eq!(drained[0].format(), host);
        assert_eq!(s16_samples(&drained[0]), vec![1000, 1000, -1000, -1000]);
    }

    #[test]
    fn downmixes_stereo_to_mono() {
        let host = format(8000, 1, SampleFormat::S16Le);
        let mut bridge = AudioBridge::new(host, 4).unwrap();
        let guest = format(8000, 2, SampleFormat::S16Le);
        bridge
            .push(pcm(guest, s16_bytes(&[1000, 3000, -1000, -3000])))
            .unwrap();

        let drained = bridge.drain();
        assert_eq!(s16_samples(&drained[0]), vec![2000, -2000]);
    }

    #[test]
    fn resampling_length_is_within_one_frame() {
        let guest = format(44100, 1, SampleFormat::S16Le);
        let mut upsample = AudioBridge::new(format(48000, 1, SampleFormat::F32Le), 4).unwrap();
        let frames = 1000;
        upsample
            .push(pcm(guest, s16_bytes(&vec![0; frames])))
            .unwrap();
        let drained = upsample.drain();
        let ideal = frames as f64 * 48000.0 / 44100.0;
        let got = drained[0].frames() as f64;
        assert!((got - ideal).abs() <= 1.0, "got {got}, ideal {ideal}");

        let guest = format(48000, 1, SampleFormat::S16Le);
        let mut downsample = AudioBridge::new(format(16000, 1, SampleFormat::F32Le), 4).unwrap();
        downsample
            .push(pcm(guest, s16_bytes(&vec![0; frames])))
            .unwrap();
        let drained = downsample.drain();
        let ideal = frames as f64 * 16000.0 / 48000.0;
        let got = drained[0].frames() as f64;
        assert!((got - ideal).abs() <= 1.0, "got {got}, ideal {ideal}");
    }

    #[test]
    fn tracks_route_input_and_permission() {
        let host = format(48000, 2, SampleFormat::F32Le);
        let mut bridge = AudioBridge::new(host, 4).unwrap();
        assert_eq!(bridge.route(), OutputRoute::Unknown);
        assert_eq!(bridge.mic_permission(), MicPermission::Unknown);
        assert!(bridge.input_available());

        for route in [
            OutputRoute::Speaker,
            OutputRoute::Headphones,
            OutputRoute::Bluetooth,
            OutputRoute::AirPlay,
            OutputRoute::Unknown,
        ] {
            bridge.set_route(route);
            assert_eq!(bridge.route(), route);
        }
        bridge.set_input_available(false);
        assert!(!bridge.input_available());
        bridge.set_mic_permission(MicPermission::Granted);
        assert_eq!(bridge.mic_permission(), MicPermission::Granted);

        // A route change does not disturb queued audio.
        let guest = format(48000, 2, SampleFormat::S16Le);
        bridge.push(pcm(guest, s16_bytes(&[1, 2]))).unwrap();
        bridge.set_route(OutputRoute::Headphones);
        assert_eq!(bridge.route(), OutputRoute::Headphones);
        assert_eq!(bridge.drain().len(), 1);
    }

    #[test]
    fn capture_is_gated_by_permission_and_input() {
        let host = format(48000, 1, SampleFormat::S16Le);
        let mut bridge = AudioBridge::new(host, 4).unwrap();
        let guest = format(48000, 1, SampleFormat::F32Le);
        let microphone = || pcm(host, s16_bytes(&[16384]));

        assert_eq!(
            bridge.capture(microphone(), guest),
            Err(AudioError::PermissionDenied)
        );
        bridge.set_mic_permission(MicPermission::Denied);
        assert_eq!(
            bridge.capture(microphone(), guest),
            Err(AudioError::PermissionDenied)
        );

        bridge.set_mic_permission(MicPermission::Granted);
        bridge.set_input_available(false);
        assert_eq!(
            bridge.capture(microphone(), guest),
            Err(AudioError::InputUnavailable)
        );

        bridge.set_input_available(true);
        bridge.capture(microphone(), guest).unwrap();
        assert_eq!(bridge.stats().pushed, 1);
        assert_eq!(bridge.stats().dropped, 3);
        let drained = bridge.drain_capture();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].format(), guest);
        assert_eq!(f32_samples(&drained[0]), vec![0.5]);
    }

    #[test]
    fn interruption_pauses_and_resume_keeps_queue() {
        let host = format(48000, 1, SampleFormat::F32Le);
        let mut bridge = AudioBridge::new(host, 4).unwrap();
        let guest = format(48000, 1, SampleFormat::S16Le);
        bridge.push(pcm(guest, s16_bytes(&[100]))).unwrap();

        assert_eq!(bridge.state(), SessionState::Active);
        bridge.transition(SessionState::Interrupted).unwrap();
        assert!(bridge.drain().is_empty());
        assert_eq!(bridge.stats().underruns, 0);
        assert_eq!(bridge.queued_playback(), 1);

        // Queuing keeps working while paused, up to the bound.
        bridge.push(pcm(guest, s16_bytes(&[200]))).unwrap();
        bridge.transition(SessionState::Active).unwrap();
        assert_eq!(bridge.drain().len(), 2);
        assert_eq!(bridge.stats().underruns, 0);
    }

    #[test]
    fn session_transitions_are_typed() {
        let mut bridge = AudioBridge::new(format(48000, 1, SampleFormat::F32Le), 4).unwrap();
        bridge.transition(SessionState::Active).unwrap();
        bridge.transition(SessionState::Interrupted).unwrap();
        bridge.transition(SessionState::Suspended).unwrap();
        bridge.transition(SessionState::Active).unwrap();
        bridge.transition(SessionState::Stopped).unwrap();

        assert_eq!(
            bridge.transition(SessionState::Interrupted),
            Err(AudioError::InvalidTransition {
                from: SessionState::Stopped,
                to: SessionState::Interrupted,
            })
        );
        // The rejected transition left the state unchanged.
        assert_eq!(bridge.state(), SessionState::Stopped);
        bridge.transition(SessionState::Active).unwrap();
    }

    #[test]
    fn counts_underruns_on_empty_drains() {
        let host = format(48000, 1, SampleFormat::F32Le);
        let mut bridge = AudioBridge::new(host, 4).unwrap();
        assert!(bridge.drain().is_empty());
        assert!(bridge.drain().is_empty());
        assert_eq!(bridge.stats().underruns, 2);

        let guest = format(48000, 1, SampleFormat::S16Le);
        bridge.push(pcm(guest, s16_bytes(&[0]))).unwrap();
        assert_eq!(bridge.drain().len(), 1);
        assert_eq!(bridge.stats().underruns, 2);

        // Paused drains are not underruns.
        bridge.transition(SessionState::Suspended).unwrap();
        assert!(bridge.drain().is_empty());
        assert!(bridge.drain_capture().is_empty());
        assert_eq!(bridge.stats().underruns, 2);

        // Capture drains share the counter once active.
        bridge.transition(SessionState::Active).unwrap();
        assert!(bridge.drain_capture().is_empty());
        assert_eq!(bridge.stats().underruns, 3);
    }

    #[test]
    fn clear_discards_queued_audio() {
        let host = format(48000, 1, SampleFormat::F32Le);
        let mut bridge = AudioBridge::new(host, 4).unwrap();
        let guest = format(48000, 1, SampleFormat::S16Le);
        bridge.push(pcm(guest, s16_bytes(&[1, 2]))).unwrap();
        bridge.set_mic_permission(MicPermission::Granted);
        bridge.capture(pcm(host, vec![0; 4]), guest).unwrap();
        assert_eq!(bridge.queued_playback(), 1);
        assert_eq!(bridge.queued_capture(), 1);

        bridge.clear();
        assert_eq!(bridge.queued_playback(), 0);
        assert_eq!(bridge.queued_capture(), 0);
        // Statistics are cumulative.
        assert_eq!(bridge.stats().pushed, 2);

        // Draining after clear is an empty drain.
        assert!(bridge.drain().is_empty());
        assert!(bridge.drain_capture().is_empty());
        assert_eq!(bridge.stats().underruns, 2);
    }
}
