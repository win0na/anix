//! Image decoding, conversion, caching, and view rendering worker.
//!
//! One dedicated worker thread per process serves all blocks. The event loop
//! only enqueues requests and takes `Outcome`s on `wake`; the worker never
//! touches `Cx` or stdout. Every accepted render request receives exactly one
//! outcome (stale generations return `Err("superseded")` quickly).

use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use rex_block::Cx;

pub(crate) mod cache;
pub(crate) mod convert;
pub(crate) mod decode;
pub(crate) mod exec;
pub(crate) mod fetch;
pub(crate) mod render;

use cache::{Caches, SourceKey};

pub const POLL: Duration = Duration::from_millis(50);

pub const MAX_SOURCE_BYTES: usize = decode::SOURCE_MAX_BYTES;
pub const MAX_IMAGE_SIDE: u32 = decode::MAX_IMAGE_SIDE;
pub const MAX_STILL_PIXELS: u64 = decode::MAX_STILL_PIXELS;
pub const MAX_ALLOC_BYTES: u64 = decode::MAX_ALLOC;
pub const DISPLAY_MAX_PIXELS: u64 = render::DISPLAY_MAX_PIXELS;
pub const DISPLAY_MAX_SIDE: u32 = render::DISPLAY_MAX_SIDE;
pub const ANIM_MAX_FRAMES: usize = decode::ANIM_MAX_FRAMES;
pub const ANIM_MAX_FRAME_PIXELS: u64 = decode::ANIM_MAX_FRAME_PIXELS;
pub const ANIM_PREPARED_MAX_BYTES: usize = decode::ANIM_PREPARED_MAX_BYTES;
pub const ANIM_DURATION_MAX_MS: u64 = decode::ANIM_DURATION_MAX_MS;
pub const MIN_FRAME_DELAY_MS: u32 = decode::MIN_FRAME_DELAY_MS;
pub const MAX_FRAME_DELAY_MS: u32 = decode::MAX_FRAME_DELAY_MS;
pub const ZERO_DELAY_REPLACEMENT_MS: u32 = decode::ZERO_DELAY_REPLACEMENT_MS;

pub(crate) const CACHE_SOURCE_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const CACHE_PREPARED_BYTES: usize = 96 * 1024 * 1024;
pub(crate) const CACHE_RENDERED_BYTES: usize = 64 * 1024 * 1024;
pub const CACHE_GRAPHIC_BYTES: usize = 32 * 1024 * 1024;

pub const GRAPHIC_MAX_PIXELS: u64 = 1_000_000;
pub const GRAPHIC_MAX_SIDE: u32 = 2048;
pub const GRAPHIC_ANIM_MAX_FRAME_PIXELS: u64 = 500_000;
pub const GRAPHIC_ANIM_MAX_FRAMES: usize = 120;
pub const GRAPHIC_ANIM_MAX_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_GRAPHIC_PENDING_PER_BLOCK: usize = 16;

const QUEUE_CAP: usize = 64;
const MAX_RESULTS_PER_BLOCK: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    pub format: String,
    pub width: u32,
    pub height: u32,
    pub frames: usize,
    pub animated: bool,
    pub bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Background {
    Checkerboard,
    Solid([u8; 3]),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewSpec {
    pub width: u32,
    pub height: u32,
    pub zoom: f32,
    pub center_x: f32,
    pub center_y: f32,
    pub angle: u16,
    pub background: Background,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameRgb {
    pub width: u32,
    pub height: u32,
    pub rgb: Arc<Vec<u8>>,
    pub delay_ms: u32,
}

#[derive(Clone, Debug)]
pub struct Rendered {
    pub meta: Meta,
    pub frames: Arc<Vec<FrameRgb>>,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug)]
pub struct Outcome {
    pub epoch: u64,
    pub seq: u64,
    pub generation: u64,
    pub result: Result<Arc<Rendered>, String>,
}

/// Source for an inline/graphic alpha render. `Bytes` keys are caller-chosen
/// and carry version uniqueness (for example remote `final_url#version`).
#[derive(Clone, Debug)]
pub enum GraphicSource {
    Local(String),
    Bytes { key: String, bytes: Arc<Vec<u8>> },
}

/// Whether a graphic render keeps only the first frame or all animation
/// frames subject to the animation caps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GraphicRenderMode {
    Still,
    Animated,
}

/// One straight-alpha RGBA frame sized to the exact requested viewport box.
#[derive(Clone, Debug)]
pub struct GraphicFrame {
    pub rgba: Arc<Vec<u8>>,
    pub delay_ms: u32,
}

/// Straight-alpha RGBA result sized to the exact requested viewport box.
#[derive(Clone, Debug)]
pub struct GraphicRendered {
    pub meta: Meta,
    pub width: u32,
    pub height: u32,
    /// Frame 0, kept for backwards compatibility with still consumers.
    pub rgba: Arc<Vec<u8>>,
    /// Non-empty frame list; frame 0 shares the `rgba` Arc.
    pub frames: Arc<Vec<GraphicFrame>>,
}

impl GraphicRendered {
    /// Total unique RGBA bytes held by this render. Frame 0 is normally shared
    /// between `rgba` and `frames[0]`, so count each allocation (Arc pointer
    /// identity) once.
    pub fn bytes(&self) -> usize {
        let mut seen: Vec<*const Vec<u8>> = Vec::new();
        let mut total = 0usize;
        for rgba in std::iter::once(&self.rgba)
            .chain(self.frames.iter().map(|frame| &frame.rgba))
        {
            let ptr = Arc::as_ptr(rgba);
            if !seen.contains(&ptr) {
                seen.push(ptr);
                total = total.saturating_add(rgba.len());
            }
        }
        total
    }
}

#[derive(Debug)]
pub struct GraphicOutcome {
    pub epoch: u64,
    pub seq: u64,
    pub stream: u64,
    pub generation: u64,
    pub result: Result<Arc<GraphicRendered>, String>,
}

#[derive(Clone, Debug)]
enum JobPayload {
    Image {
        path: String,
        view: ViewSpec,
    },
    Graphic {
        stream: u64,
        source: GraphicSource,
        width: u32,
        height: u32,
        mode: GraphicRenderMode,
    },
}

struct Job {
    block_id: String,
    epoch: u64,
    seq: u64,
    generation: u64,
    payload: JobPayload,
}

struct State {
    next_epoch: u64,
    live: HashMap<String, u64>,
    /// Latest image generation per (block, epoch).
    latest: HashMap<(String, u64), u64>,
    /// Latest graphic generation per (block, epoch, stream); streams are independent.
    latest_graphic: HashMap<(String, u64, u64), u64>,
    results: HashMap<String, Vec<Outcome>>,
    graphic_results: HashMap<String, Vec<GraphicOutcome>>,
    /// Queued or running graphic jobs, per (block, epoch). Incremented on
    /// admission and decremented by the worker when a job finishes processing.
    graphic_pending: HashMap<(String, u64), usize>,
    queue: VecDeque<Job>,
    worker_started: bool,
}

impl State {
    fn new() -> Self {
        Self {
            next_epoch: 0,
            live: HashMap::new(),
            latest: HashMap::new(),
            latest_graphic: HashMap::new(),
            results: HashMap::new(),
            graphic_results: HashMap::new(),
            graphic_pending: HashMap::new(),
            queue: VecDeque::new(),
            worker_started: false,
        }
    }

    fn result_count(&self, block_id: &str) -> usize {
        self.results.get(block_id).map_or(0, Vec::len)
            + self.graphic_results.get(block_id).map_or(0, Vec::len)
    }
}

static WORKER: LazyLock<(Mutex<State>, Condvar)> =
    LazyLock::new(|| (Mutex::new(State::new()), Condvar::new()));

fn state() -> MutexGuard<'static, State> {
    WORKER.0.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn register(block_id: &str) -> u64 {
    let mut state = state();
    state.next_epoch = state.next_epoch.wrapping_add(1);
    if state.next_epoch == 0 {
        state.next_epoch = 1;
    }
    let epoch = state.next_epoch;
    state.live.insert(block_id.to_owned(), epoch);
    state.results.remove(block_id);
    state.graphic_results.remove(block_id);
    state.graphic_pending.retain(|(block, _), _| block != block_id);
    state.latest.retain(|(block, _), _| block != block_id);
    state.latest_graphic.retain(|(block, _, _), _| block != block_id);
    epoch
}

pub fn unregister(block_id: &str) {
    let mut state = state();
    state.live.remove(block_id);
    state.results.remove(block_id);
    state.graphic_results.remove(block_id);
    state.graphic_pending.retain(|(block, _), _| block != block_id);
    state.latest.retain(|(block, _), _| block != block_id);
    state.latest_graphic.retain(|(block, _, _), _| block != block_id);
}

pub fn take_results(block_id: &str, epoch: u64) -> Vec<Outcome> {
    let mut state = state();
    let all = state.results.remove(block_id).unwrap_or_default();
    all.into_iter().filter(|outcome| outcome.epoch == epoch).collect()
}

pub fn take_graphic_results(block_id: &str, epoch: u64) -> Vec<GraphicOutcome> {
    let mut state = state();
    let all = state.graphic_results.remove(block_id).unwrap_or_default();
    all.into_iter().filter(|outcome| outcome.epoch == epoch).collect()
}

fn enqueue(job: Job, pending: usize) -> bool {
    let (lock, ready) = &*WORKER;
    let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
    if state.live.get(&job.block_id) != Some(&job.epoch) {
        return false;
    }
    if state.queue.len() >= QUEUE_CAP {
        return false;
    }
    if pending.saturating_add(state.result_count(&job.block_id)) >= MAX_RESULTS_PER_BLOCK {
        return false;
    }
    if matches!(&job.payload, JobPayload::Graphic { .. }) {
        let key = (job.block_id.clone(), job.epoch);
        if state.graphic_pending.get(&key).copied().unwrap_or(0)
            >= MAX_GRAPHIC_PENDING_PER_BLOCK
        {
            return false;
        }
    }
    if !state.worker_started {
        match thread::Builder::new()
            .name("rex-anix-image".into())
            .spawn(worker_main)
        {
            Ok(_) => state.worker_started = true,
            Err(e) => {
                crate::log::line(&format!("cannot start the imaging worker thread: {e}"));
                return false;
            }
        }
    }
    match &job.payload {
        JobPayload::Image { .. } => {
            state
                .latest
                .insert((job.block_id.clone(), job.epoch), job.generation);
        }
        JobPayload::Graphic { stream, .. } => {
            state.latest_graphic.insert(
                (job.block_id.clone(), job.epoch, *stream),
                job.generation,
            );
            *state
                .graphic_pending
                .entry((job.block_id.clone(), job.epoch))
                .or_insert(0) += 1;
        }
    }
    state.queue.push_back(job);
    ready.notify_one();
    true
}

/// Per-block imaging job bookkeeping. Mirrors `jobs::Jobs`, but requests go to
/// the dedicated image worker with latest-generation-wins semantics.
#[derive(Debug)]
pub struct Jobs {
    epoch: u64,
    pending: usize,
    next_seq: u64,
}

impl Jobs {
    pub fn new(epoch: u64) -> Self {
        Self {
            epoch,
            pending: 0,
            next_seq: 0,
        }
    }

    #[allow(dead_code)] // wired by the viewer lane
    pub fn render(
        &mut self,
        cx: &mut Cx<'_>,
        generation: u64,
        path: &str,
        view: ViewSpec,
    ) -> Option<u64> {
        let seq = self.submit(cx.id(), generation, path, view)?;
        cx.wake_in(POLL);
        Some(seq)
    }

    #[allow(dead_code)] // wired by the markdown/tree lanes
    pub fn render_graphic(
        &mut self,
        cx: &mut Cx<'_>,
        stream: u64,
        generation: u64,
        source: &GraphicSource,
        width: u32,
        height: u32,
    ) -> Option<u64> {
        self.render_graphic_mode(
            cx,
            stream,
            generation,
            source,
            width,
            height,
            GraphicRenderMode::Still,
        )
    }

    #[allow(dead_code)] // wired by the inline animation lane
    pub fn render_graphic_mode(
        &mut self,
        cx: &mut Cx<'_>,
        stream: u64,
        generation: u64,
        source: &GraphicSource,
        width: u32,
        height: u32,
        mode: GraphicRenderMode,
    ) -> Option<u64> {
        let seq = self.submit_graphic_mode(
            cx.id(),
            stream,
            generation,
            source,
            width,
            height,
            mode,
        )?;
        cx.wake_in(POLL);
        Some(seq)
    }

    fn accepted(&mut self, seq: u64) {
        self.next_seq = seq;
        self.pending = self.pending.saturating_add(1);
    }

    pub(crate) fn submit(
        &mut self,
        block_id: &str,
        generation: u64,
        path: &str,
        view: ViewSpec,
    ) -> Option<u64> {
        if self.pending >= MAX_RESULTS_PER_BLOCK {
            return None;
        }
        let next_seq = self.next_seq.wrapping_add(1);
        let job = Job {
            block_id: block_id.to_owned(),
            epoch: self.epoch,
            seq: next_seq,
            generation,
            payload: JobPayload::Image {
                path: path.to_owned(),
                view,
            },
        };
        if !enqueue(job, self.pending) {
            return None;
        }
        self.accepted(next_seq);
        Some(next_seq)
    }

    pub(crate) fn submit_graphic(
        &mut self,
        block_id: &str,
        stream: u64,
        generation: u64,
        source: &GraphicSource,
        width: u32,
        height: u32,
    ) -> Option<u64> {
        self.submit_graphic_mode(
            block_id,
            stream,
            generation,
            source,
            width,
            height,
            GraphicRenderMode::Still,
        )
    }

    pub(crate) fn submit_graphic_mode(
        &mut self,
        block_id: &str,
        stream: u64,
        generation: u64,
        source: &GraphicSource,
        width: u32,
        height: u32,
        mode: GraphicRenderMode,
    ) -> Option<u64> {
        if self.pending >= MAX_RESULTS_PER_BLOCK {
            return None;
        }
        let next_seq = self.next_seq.wrapping_add(1);
        let job = Job {
            block_id: block_id.to_owned(),
            epoch: self.epoch,
            seq: next_seq,
            generation,
            payload: JobPayload::Graphic {
                stream,
                source: source.clone(),
                width,
                height,
                mode,
            },
        };
        if !enqueue(job, self.pending) {
            return None;
        }
        self.accepted(next_seq);
        Some(next_seq)
    }

    pub fn finish(&mut self) {
        self.pending = self.pending.saturating_sub(1);
    }

    #[allow(dead_code)] // wired by the viewer lane
    pub fn reschedule(&self, cx: &mut Cx<'_>) {
        if self.pending > 0 {
            cx.wake_in(POLL);
        }
    }

    pub fn pending(&self) -> usize {
        self.pending
    }
}

/// Release one queued/running graphic admission slot when the worker finishes
/// processing that job. Cleared blocks/epochs have no entry, so saturating
/// lookup avoids underflow after register/unregister.
fn release_graphic_pending(state: &mut State, job: &Job) {
    if !matches!(&job.payload, JobPayload::Graphic { .. }) {
        return;
    }
    let key = (job.block_id.clone(), job.epoch);
    let remove = match state.graphic_pending.get_mut(&key) {
        Some(count) => {
            *count = count.saturating_sub(1);
            *count == 0
        }
        None => false,
    };
    if remove {
        state.graphic_pending.remove(&key);
    }
}

fn worker_main() {
    let mut caches = Caches::new();
    let (lock, ready) = &*WORKER;
    loop {
        let job = {
            let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if let Some(job) = state.queue.pop_front() {
                    break job;
                }
                state = ready
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };

        // Check the live epoch and latest generation before doing any I/O or
        // decoding. Stale requests return "superseded" quickly.
        let pre = {
            let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
            if state.live.get(&job.block_id) != Some(&job.epoch) {
                release_graphic_pending(&mut state, &job);
                PreCheck::Gone
            } else {
                let current = match &job.payload {
                    JobPayload::Image { .. } => {
                        state
                            .latest
                            .get(&(job.block_id.clone(), job.epoch))
                            .copied()
                            == Some(job.generation)
                    }
                    JobPayload::Graphic { stream, .. } => {
                        state
                            .latest_graphic
                            .get(&(job.block_id.clone(), job.epoch, *stream))
                            .copied()
                            == Some(job.generation)
                    }
                };
                if current {
                    PreCheck::Current
                } else {
                    PreCheck::Stale
                }
            }
        };

        let result = match pre {
            PreCheck::Gone => continue,
            PreCheck::Stale => JobResult::superseded(&job),
            PreCheck::Current => {
                #[cfg(test)]
                test_hook::run(&job.block_id, job.epoch);
                match catch_unwind(AssertUnwindSafe(|| match &job.payload {
                    JobPayload::Image { .. } => JobResult::Image(process_job(&job, &mut caches)),
                    JobPayload::Graphic { .. } => {
                        JobResult::Graphic(process_graphic_job(&job, &mut caches))
                    }
                })) {
                    Ok(result) => result,
                    Err(panic) => JobResult::error_for(
                        &job,
                        format!("the imaging job panicked: {}", panic_message(&*panic)),
                    ),
                }
            }
        };

        // Check the latest generation again before storing.
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        if state.live.get(&job.block_id) != Some(&job.epoch) {
            release_graphic_pending(&mut state, &job);
            continue;
        }
        let current = match &job.payload {
            JobPayload::Image { .. } => {
                state
                    .latest
                    .get(&(job.block_id.clone(), job.epoch))
                    .copied()
                    == Some(job.generation)
            }
            JobPayload::Graphic { stream, .. } => {
                state
                    .latest_graphic
                    .get(&(job.block_id.clone(), job.epoch, *stream))
                    .copied()
                    == Some(job.generation)
            }
        };
        let result = if current {
            result
        } else {
            JobResult::superseded(&job)
        };
        match result {
            JobResult::Image(result) => {
                state
                    .results
                    .entry(job.block_id.clone())
                    .or_default()
                    .push(Outcome {
                        epoch: job.epoch,
                        seq: job.seq,
                        generation: job.generation,
                        result,
                    });
            }
            JobResult::Graphic(result) => {
                if let JobPayload::Graphic { stream, .. } = &job.payload {
                    state
                        .graphic_results
                        .entry(job.block_id.clone())
                        .or_default()
                        .push(GraphicOutcome {
                            epoch: job.epoch,
                            seq: job.seq,
                            stream: *stream,
                            generation: job.generation,
                            result,
                        });
                }
            }
        }
        release_graphic_pending(&mut state, &job);
    }
}

enum JobResult {
    Image(Result<Arc<Rendered>, String>),
    Graphic(Result<Arc<GraphicRendered>, String>),
}

impl JobResult {
    fn superseded(job: &Job) -> Self {
        match &job.payload {
            JobPayload::Image { .. } => Self::Image(Err("superseded".to_owned())),
            JobPayload::Graphic { .. } => Self::Graphic(Err("superseded".to_owned())),
        }
    }

    fn error_for(job: &Job, message: String) -> Self {
        match &job.payload {
            JobPayload::Image { .. } => Self::Image(Err(message)),
            JobPayload::Graphic { .. } => Self::Graphic(Err(message)),
        }
    }
}

enum PreCheck {
    Gone,
    Stale,
    Current,
}

fn panic_message(panic: &(dyn Any + Send)) -> &str {
    panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("no message")
}

fn load_local_bytes(
    path: &str,
    nofollow: bool,
    caches: &mut Caches,
) -> Result<(decode::FileIdentity, Arc<Vec<u8>>), String> {
    let path = Path::new(path);
    let (file, identity) = if nofollow {
        decode::open_regular_nofollow(path)?
    } else {
        decode::open_regular(path)?
    };
    let bytes = {
        let cached = caches.sources.get(&identity).cloned();
        if let Some(cached) = cached {
            drop(file);
            cached
        } else {
            let data = decode::read_capped(file, identity)?;
            let bytes = Arc::new(data);
            caches.sources.insert(identity, bytes.clone(), bytes.len());
            bytes
        }
    };
    Ok((identity, bytes))
}

fn ensure_prepared<F: FnOnce() -> convert::ConvertConfig>(
    source_key: &SourceKey,
    bytes: &Arc<Vec<u8>>,
    source_len: usize,
    caches: &mut Caches,
    config: F,
) -> Result<Arc<decode::Prepared>, String> {
    if let Some(cached) = caches.prepared.get(source_key).cloned() {
        return Ok(cached);
    }
    let config = config();
    let decoded = Arc::new(decode::decode_image(bytes, source_len, &config)?);
    let size = decoded.bytes();
    caches
        .prepared
        .insert(source_key.clone(), decoded.clone(), size);
    Ok(decoded)
}

fn process_job(job: &Job, caches: &mut Caches) -> Result<Arc<Rendered>, String> {
    let JobPayload::Image { path, view } = &job.payload else {
        return Err("not an image job".to_owned());
    };
    let (identity, bytes) = load_local_bytes(path, false, caches)?;
    let source_key = SourceKey::Local(identity);

    let key = render::view_key(source_key.clone(), view);
    if let Some(rendered) = caches.rendered.get(&key).cloned() {
        return Ok(rendered);
    }

    let prepared = ensure_prepared(
        &source_key,
        &bytes,
        bytes.len(),
        caches,
        convert::ConvertConfig::from_process,
    )?;

    let rendered = Arc::new(render::render(&prepared, *view)?);
    let size = rendered.bytes();
    caches.rendered.insert(key, rendered.clone(), size);
    Ok(rendered)
}

fn process_graphic_job(job: &Job, caches: &mut Caches) -> Result<Arc<GraphicRendered>, String> {
    let JobPayload::Graphic {
        source,
        width,
        height,
        mode,
        ..
    } = &job.payload
    else {
        return Err("not a graphic job".to_owned());
    };
    process_graphic_source_mode(
        source,
        *width,
        *height,
        *mode,
        caches,
        convert::ConvertConfig::from_process,
    )
}

/// High bit reserved in the cached width field to distinguish animated cache
/// entries from still entries. `cache.rs` (not owned by this lane) keeps the
/// graphics cache keyed by `(SourceKey, u32, u32)`; validated graphic widths
/// are <= 2048, so the top bit is free and the cache still accounts unique
/// bytes for each mode separately.
const GRAPHIC_CACHE_ANIMATED_WIDTH_BIT: u32 = 1 << 31;

fn graphic_cache_key(
    source_key: SourceKey,
    width: u32,
    height: u32,
    mode: GraphicRenderMode,
) -> (SourceKey, u32, u32) {
    let width_key = match mode {
        GraphicRenderMode::Still => width,
        GraphicRenderMode::Animated => width | GRAPHIC_CACHE_ANIMATED_WIDTH_BIT,
    };
    (source_key, width_key, height)
}

#[cfg(test)]
fn process_graphic_source<F: FnOnce() -> convert::ConvertConfig>(
    source: &GraphicSource,
    width: u32,
    height: u32,
    caches: &mut Caches,
    config: F,
) -> Result<Arc<GraphicRendered>, String> {
    process_graphic_source_mode(
        source,
        width,
        height,
        GraphicRenderMode::Still,
        caches,
        config,
    )
}

fn process_graphic_source_mode<F: FnOnce() -> convert::ConvertConfig>(
    source: &GraphicSource,
    width: u32,
    height: u32,
    mode: GraphicRenderMode,
    caches: &mut Caches,
    config: F,
) -> Result<Arc<GraphicRendered>, String> {
    render::validate_graphic_box_for(width, height, mode == GraphicRenderMode::Animated)?;
    let (source_key, bytes) = match source {
        GraphicSource::Local(path) => {
            let (identity, bytes) = load_local_bytes(path, true, caches)?;
            (SourceKey::Local(identity), bytes)
        }
        GraphicSource::Bytes { key, bytes } => {
            if bytes.is_empty() {
                return Err("image source is empty".to_owned());
            }
            if bytes.len() > MAX_SOURCE_BYTES {
                return Err(format!(
                    "image source is {} bytes, exceeding the {} MiB limit",
                    bytes.len(),
                    MAX_SOURCE_BYTES / (1024 * 1024)
                ));
            }
            (
                SourceKey::Bytes {
                    key: key.clone(),
                    len: bytes.len(),
                },
                bytes.clone(),
            )
        }
    };

    let cache_key = graphic_cache_key(source_key.clone(), width, height, mode);
    if let Some(cached) = caches.graphics.get(&cache_key).cloned() {
        return Ok(cached);
    }
    let prepared = ensure_prepared(&source_key, &bytes, bytes.len(), caches, config)?;
    let rendered = Arc::new(render::render_graphic_mode(&prepared, width, height, mode)?);
    let size = rendered.bytes();
    caches.graphics.insert(cache_key, rendered.clone(), size);
    Ok(rendered)
}

impl Rendered {
    fn bytes(&self) -> usize {
        self.frames.iter().map(|frame| frame.rgb.len()).sum()
    }
}

#[cfg(test)]
mod test_hook {
    use super::*;

    type Hook = Box<dyn FnOnce() + Send + 'static>;
    static HOOKS: LazyLock<Mutex<HashMap<(String, u64), Hook>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    pub(crate) fn install(block_id: &str, epoch: u64, hook: impl FnOnce() + Send + 'static) {
        HOOKS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((block_id.to_owned(), epoch), Box::new(hook));
    }

    pub(crate) fn run(block_id: &str, epoch: u64) {
        let hook = HOOKS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&(block_id.to_owned(), epoch));
        if let Some(hook) = hook {
            hook();
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, MutexGuard, PoisonError};

    static WORKER_TEST_LOCK: Mutex<()> = Mutex::new(());

    /// Serialize tests that use the process-global imaging worker/queue and
    /// test hooks. Poisoning does not cascade to the remaining test suite.
    pub(crate) fn worker_test_guard() -> MutexGuard<'static, ()> {
        WORKER_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// 1x1 opaque red RGB PNG, 69 bytes.
    pub(crate) const TINY_PNG: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8,
        2, 0, 0, 0, 144, 119, 83, 222, 0, 0, 0, 12, 73, 68, 65, 84, 120, 218, 99, 248, 207, 192,
        0, 0, 3, 1, 1, 0, 247, 3, 65, 67, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];

    pub(crate) fn temp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir();
        loop {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!(
                "rex-anix-imaging-{tag}-{}-{n}",
                std::process::id()
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => return path,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("cannot create test temp dir: {e}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{self, TINY_PNG, temp_dir};
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Instant;

    fn block_id(tag: &str) -> String {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        format!(
            "imaging-test-{tag}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        )
    }

    fn tiny_view() -> ViewSpec {
        ViewSpec {
            width: 1,
            height: 1,
            zoom: 1.0,
            center_x: 0.5,
            center_y: 0.5,
            angle: 0,
            background: Background::Checkerboard,
        }
    }

    fn wait_outcomes(
        id: &str,
        epoch: u64,
        wanted: usize,
        deadline: Duration,
    ) -> Vec<Outcome> {
        let end = Instant::now() + deadline;
        let mut collected = Vec::new();
        loop {
            collected.extend(take_results(id, epoch));
            if collected.len() >= wanted || Instant::now() >= end {
                return collected;
            }
            thread::sleep(Duration::from_millis(3));
        }
    }

    fn wait_graphic_outcomes(
        id: &str,
        epoch: u64,
        wanted: usize,
        deadline: Duration,
    ) -> Vec<GraphicOutcome> {
        let end = Instant::now() + deadline;
        let mut collected = Vec::new();
        loop {
            collected.extend(take_graphic_results(id, epoch));
            if collected.len() >= wanted || Instant::now() >= end {
                return collected;
            }
            thread::sleep(Duration::from_millis(3));
        }
    }

    fn rgba_pixel(graphic: &GraphicRendered, x: u32, y: u32) -> [u8; 4] {
        let idx = ((y * graphic.width + x) as usize) * 4;
        [
            graphic.rgba[idx],
            graphic.rgba[idx + 1],
            graphic.rgba[idx + 2],
            graphic.rgba[idx + 3],
        ]
    }

    fn tiny_png_script(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        let mut body = String::from("#!/bin/sh\ncat >/dev/null\nprintf '%b' '");
        for &byte in TINY_PNG {
            match byte {
                b'\'' => body.push_str("'\\''"),
                b'\\' => body.push_str("\\\\"),
                0x20..=0x7E => body.push(byte as char),
                _ => body.push_str(&format!("\\{:03o}", byte)),
            }
        }
        body.push_str("'\n");
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn tiny_animated_gif() -> Vec<u8> {
        use image::codecs::gif::GifEncoder;
        use image::{Delay, Frame, Rgba, RgbaImage};
        let mut bytes = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut bytes);
            let red = RgbaImage::from_pixel(2, 2, Rgba([255, 0, 0, 255]));
            let blue = RgbaImage::from_pixel(2, 2, Rgba([0, 0, 255, 255]));
            encoder
                .encode_frame(Frame::from_parts(
                    red,
                    0,
                    0,
                    Delay::from_numer_denom_ms(50, 1),
                ))
                .unwrap();
            encoder
                .encode_frame(Frame::from_parts(
                    blue,
                    0,
                    0,
                    Delay::from_numer_denom_ms(120, 1),
                ))
                .unwrap();
        }
        bytes
    }

    fn wait_entered(entered: &(Mutex<bool>, Condvar)) {
        let (lock, ready) = entered;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        while !*state {
            let now = Instant::now();
            assert!(now < deadline, "worker never reached the test pause");
            let (next, timeout) = ready
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(PoisonError::into_inner);
            state = next;
            if timeout.timed_out() {
                break;
            }
        }
        assert!(*state, "worker never reached the test pause");
    }

    struct Pause {
        entered: Arc<(Mutex<bool>, Condvar)>,
        release: Arc<(Mutex<bool>, Condvar)>,
    }

    impl Pause {
        fn wait_entered(&self) {
            wait_entered(&self.entered);
        }

        fn release(&self) {
            release_gate(&self.release);
        }
    }

    impl Drop for Pause {
        fn drop(&mut self) {
            self.release();
        }
    }

    fn release_gate(release: &(Mutex<bool>, Condvar)) {
        let (lock, ready) = release;
        *lock.lock().unwrap_or_else(PoisonError::into_inner) = true;
        ready.notify_all();
    }

    fn install_pause_hook(id: &str, epoch: u64) -> Pause {
        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let hook_entered = entered.clone();
        let hook_release = release.clone();
        test_hook::install(id, epoch, move || {
            {
                let (lock, ready) = &*hook_entered;
                *lock.lock().unwrap_or_else(PoisonError::into_inner) = true;
                ready.notify_all();
            }
            {
                let (lock, ready) = &*hook_release;
                let mut done = lock.lock().unwrap_or_else(PoisonError::into_inner);
                let deadline = Instant::now() + Duration::from_secs(30);
                while !*done {
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    let (next, timeout) = ready
                        .wait_timeout(done, deadline - now)
                        .unwrap_or_else(PoisonError::into_inner);
                    done = next;
                    if timeout.timed_out() {
                        break;
                    }
                }
            }
        });
        Pause { entered, release }
    }

    #[test]
    fn register_returns_monotonic_epochs_and_clears_results() {
        let _worker = test_support::worker_test_guard();
        let id = block_id("epoch");
        let first = register(&id);
        let second = register(&id);
        assert!(second > first);
        unregister(&id);
        // After unregister, submitting is rejected because the block is not live.
        let mut jobs = Jobs::new(second);
        assert!(jobs.submit(&id, 1, "/nonexistent", tiny_view()).is_none());
        assert_eq!(jobs.pending(), 0);
    }

    #[test]
    fn worker_returns_superseded_for_stale_generation_and_keeps_latest() {
        let _worker = test_support::worker_test_guard();
        let dir = temp_dir("stale");
        let path = dir.join("tiny.png");
        fs::write(&path, TINY_PNG).unwrap();
        let path_str = path.to_str().unwrap().to_owned();

        let id = block_id("stale");
        let epoch = register(&id);
        let mut jobs = Jobs::new(epoch);
        let pause = install_pause_hook(&id, epoch);

        let seq1 = jobs.submit(&id, 1, &path_str, tiny_view()).expect("accepted");
        pause.wait_entered();
        let seq2 = jobs.submit(&id, 2, &path_str, tiny_view()).expect("accepted");
        assert_eq!(jobs.pending(), 2);
        pause.release();
        let outcomes = wait_outcomes(&id, epoch, 2, Duration::from_secs(5));
        assert_eq!(outcomes.len(), 2, "every accepted request gets an outcome");
        let first = outcomes.iter().find(|o| o.seq == seq1).unwrap();
        assert_eq!(first.generation, 1);
        assert_eq!(first.result.as_ref().err().map(String::as_str), Some("superseded"));
        let second = outcomes.iter().find(|o| o.seq == seq2).unwrap();
        assert_eq!(second.generation, 2);
        let rendered = second.result.as_ref().expect("latest generation succeeds");
        assert_eq!(rendered.meta.format, "png");
        assert_eq!((rendered.width, rendered.height), (1, 1));
        assert_eq!(rendered.frames.len(), 1);
        assert_eq!(rendered.frames[0].rgb.as_slice(), &[255, 0, 0]);
        assert!(seq2 > seq1);
        jobs.finish();
        jobs.finish();
        jobs.finish();
        assert_eq!(jobs.pending(), 0);
        unregister(&id);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn queue_cap_is_64_and_all_accepted_requests_get_outcomes() {
        let _worker = test_support::worker_test_guard();
        let dir = temp_dir("queue");
        let path = dir.join("tiny.png");
        fs::write(&path, TINY_PNG).unwrap();
        let path_str = path.to_str().unwrap().to_owned();

        let id = block_id("queue");
        let epoch = register(&id);
        let mut jobs = Jobs::new(epoch);
        let pause = install_pause_hook(&id, epoch);
        // First job is popped by the worker and paused; 64 more fill the queue.
        assert!(jobs.submit(&id, 1, &path_str, tiny_view()).is_some());
        pause.wait_entered();
        for generation in 2..=65u64 {
            assert!(
                jobs.submit(&id, generation, &path_str, tiny_view()).is_some(),
                "generation {generation} should be accepted"
            );
        }
        assert_eq!(jobs.pending(), 65);
        assert!(
            jobs.submit(&id, 66, &path_str, tiny_view()).is_none(),
            "queue cap 64 must reject the 65th queued request"
        );
        assert_eq!(jobs.pending(), 65, "rejected request must not count as pending");
        let queued_source = GraphicSource::Bytes {
            key: "queue-full".to_owned(),
            bytes: Arc::new(TINY_PNG.to_vec()),
        };
        assert!(
            jobs.submit_graphic(&id, 1, 1, &queued_source, 2, 2).is_none(),
            "shared queue cap 64 must also reject graphic requests"
        );
        assert_eq!(
            jobs.pending(),
            65,
            "rejected graphic request must not count as pending"
        );

        pause.release();
        let outcomes = wait_outcomes(&id, epoch, 65, Duration::from_secs(5));
        assert_eq!(outcomes.len(), 65);
        let ok_count = outcomes.iter().filter(|o| o.result.is_ok()).count();
        assert_eq!(ok_count, 1, "only the latest generation should succeed");
        let ok = outcomes.iter().find(|o| o.result.is_ok()).unwrap();
        assert_eq!(ok.generation, 65);
        for outcome in &outcomes {
            if outcome.generation != 65 {
                assert_eq!(
                    outcome.result.as_ref().err().map(String::as_str),
                    Some("superseded")
                );
            }
        }
        unregister(&id);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_epoch_drops_old_inflight_result_and_old_jobs_are_rejected() {
        let _worker = test_support::worker_test_guard();
        let dir = temp_dir("new-epoch");
        let path = dir.join("tiny.png");
        fs::write(&path, TINY_PNG).unwrap();
        let path_str = path.to_str().unwrap().to_owned();

        let id = block_id("epoch-switch");
        let epoch1 = register(&id);
        let mut old_jobs = Jobs::new(epoch1);
        let pause = install_pause_hook(&id, epoch1);
        assert!(old_jobs.submit(&id, 1, &path_str, tiny_view()).is_some());
        pause.wait_entered();
        let epoch2 = register(&id);
        assert!(epoch2 > epoch1);
        pause.release();
        // Old in-flight outcome must not be stored under the new epoch or old.
        thread::sleep(Duration::from_millis(80));
        assert!(take_results(&id, epoch1).is_empty());
        assert!(take_results(&id, epoch2).is_empty());
        assert!(old_jobs.submit(&id, 2, &path_str, tiny_view()).is_none());

        let mut new_jobs = Jobs::new(epoch2);
        assert!(new_jobs.submit(&id, 1, &path_str, tiny_view()).is_some());
        let outcomes = wait_outcomes(&id, epoch2, 1, Duration::from_secs(5));
        assert_eq!(outcomes.len(), 1);
        assert!(outcomes[0].result.is_ok());

        // Registering again clears previously stored results.
        let epoch3 = register(&id);
        assert!(epoch3 > epoch2);
        assert!(take_results(&id, epoch2).is_empty());
        unregister(&id);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn worker_reports_file_and_decode_errors_as_outcomes() {
        let _worker = test_support::worker_test_guard();
        let dir = temp_dir("errors");
        let not_image = dir.join("bad.png");
        fs::write(&not_image, b"definitely not an image").unwrap();
        let id = block_id("errors");
        let epoch = register(&id);
        let mut jobs = Jobs::new(epoch);
        assert!(jobs.submit(&id, 1, dir.to_str().unwrap(), tiny_view()).is_some());
        let first = wait_outcomes(&id, epoch, 1, Duration::from_secs(5));
        assert_eq!(first.len(), 1);
        let dir_err = first[0].result.as_ref().err().unwrap().clone();
        assert!(dir_err.contains("not a regular file"), "{dir_err}");
        assert!(jobs
            .submit(&id, 2, not_image.to_str().unwrap(), tiny_view())
            .is_some());
        let second = wait_outcomes(&id, epoch, 1, Duration::from_secs(5));
        assert_eq!(second.len(), 1);
        let magic_err = second[0].result.as_ref().err().unwrap().clone();
        assert!(magic_err.contains("unrecognized file signature"), "{magic_err}");
        unregister(&id);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn process_job_caches_hit_and_invalidate_on_content_or_mtime_change() {
        let _worker = test_support::worker_test_guard();
        let dir = temp_dir("cache");
        let path = dir.join("tiny.png");
        fs::write(&path, TINY_PNG).unwrap();
        let path_str = path.to_str().unwrap().to_owned();
        let mut caches = Caches::new();
        let job = Job {
            block_id: block_id("cache"),
            epoch: 1,
            seq: 1,
            generation: 1,
            payload: JobPayload::Image {
                path: path_str.clone(),
                view: tiny_view(),
            },
        };
        let first = process_job(&job, &mut caches).unwrap();
        assert_eq!(first.frames[0].rgb.as_slice(), &[255, 0, 0]);
        assert_eq!(caches.sources.len(), 1);
        assert_eq!(caches.sources.total(), TINY_PNG.len());
        assert_eq!(caches.prepared.len(), 1);
        assert_eq!(caches.rendered.len(), 1);
        assert!(caches.sources.total() <= CACHE_SOURCE_BYTES);
        assert!(caches.prepared.total() <= CACHE_PREPARED_BYTES);
        assert!(caches.rendered.total() <= CACHE_RENDERED_BYTES);

        // Exact cache hit returns the same Arc.
        let second = process_job(&job, &mut caches).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(caches.sources.len(), 1);
        assert_eq!(caches.prepared.len(), 1);

        // Different view: prepared stays cached, render is recomputed.
        let mut shifted = tiny_view();
        shifted.zoom = 0.5;
        shifted.background = Background::Solid([0, 0, 255]);
        let job2 = Job {
            block_id: job.block_id.clone(),
            epoch: 1,
            seq: 2,
            generation: 2,
            payload: JobPayload::Image {
                path: path_str.clone(),
                view: shifted,
            },
        };
        let zoomed = process_job(&job2, &mut caches).unwrap();
        assert_eq!(zoomed.frames[0].rgb.as_slice(), &[255, 0, 0]);
        assert_eq!(caches.prepared.len(), 1, "prepared cache reused across views");
        assert_eq!(caches.sources.len(), 1);
        assert_eq!(caches.rendered.len(), 2);

        // Content change invalidates by identity (dev/ino/size/mtime).
        let other = temp_dir("cache-other");
        let green_path = other.join("green.png");
        image::save_buffer(
            &green_path,
            &[0u8, 255, 0],
            1,
            1,
            image::ColorType::Rgb8,
        )
        .unwrap();
        let green = fs::read(&green_path).unwrap();
        fs::write(&path, &green).unwrap();
        let job3 = Job {
            block_id: job.block_id.clone(),
            epoch: 1,
            seq: 3,
            generation: 3,
            payload: JobPayload::Image {
                path: path_str.clone(),
                view: tiny_view(),
            },
        };
        let changed = process_job(&job3, &mut caches).unwrap();
        assert_eq!(changed.frames[0].rgb.as_slice(), &[0, 255, 0]);
        assert_eq!(caches.sources.len(), 2, "changed file must miss the source cache");
        assert_eq!(caches.prepared.len(), 2, "changed file must miss the prepared cache");

        // Same bytes and same size, different mtime must also invalidate.
        let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        let next_mtime = std::time::SystemTime::now() + Duration::from_secs(5);
        file.set_modified(next_mtime).unwrap();
        drop(file);
        let job4 = Job {
            block_id: job.block_id.clone(),
            epoch: 1,
            seq: 4,
            generation: 4,
            payload: JobPayload::Image {
                path: path_str,
                view: tiny_view(),
            },
        };
        let after_mtime = process_job(&job4, &mut caches).unwrap();
        assert_eq!(after_mtime.frames[0].rgb.as_slice(), &[0, 255, 0]);
        assert_eq!(caches.sources.len(), 3, "mtime change must miss the source cache");
        assert_eq!(
            caches.prepared.len(),
            3,
            "mtime change must miss the prepared cache"
        );
        assert!(caches.sources.total() <= CACHE_SOURCE_BYTES);
        assert!(caches.prepared.total() <= CACHE_PREPARED_BYTES);
        assert!(caches.rendered.total() <= CACHE_RENDERED_BYTES);

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&other);
    }

    #[test]
    fn graphic_bytes_and_local_sources_render_and_reject_symlinks() {
        let _worker = test_support::worker_test_guard();
        let tiny = GraphicSource::Bytes {
            key: "tiny#1".to_owned(),
            bytes: Arc::new(TINY_PNG.to_vec()),
        };
        let id = block_id("graphic-source");
        let epoch = register(&id);
        let mut jobs = Jobs::new(epoch);

        let seq = jobs
            .submit_graphic(&id, 1, 1, &tiny, 4, 4)
            .expect("bytes graphic accepted");
        let outcomes = wait_graphic_outcomes(&id, epoch, 1, Duration::from_secs(5));
        assert_eq!(outcomes.len(), 1);
        let outcome = &outcomes[0];
        assert_eq!(outcome.epoch, epoch);
        assert_eq!(outcome.seq, seq);
        assert_eq!(outcome.stream, 1);
        assert_eq!(outcome.generation, 1);
        let graphic = outcome.result.as_ref().expect("bytes source renders");
        assert_eq!(graphic.meta.format, "png");
        assert_eq!((graphic.meta.width, graphic.meta.height), (1, 1));
        assert_eq!(graphic.meta.frames, 1);
        assert!(!graphic.meta.animated);
        assert_eq!((graphic.width, graphic.height), (4, 4));
        assert_eq!(graphic.rgba.len(), 4 * 4 * 4);
        for y in 0..4 {
            for x in 0..4 {
                assert_eq!(rgba_pixel(graphic, x, y), [255, 0, 0, 255]);
            }
        }
        jobs.finish();
        assert_eq!(jobs.pending(), 0);

        // Local path source decodes through the same no-follow path.
        let dir = temp_dir("graphic-local");
        let path = dir.join("tiny.png");
        fs::write(&path, TINY_PNG).unwrap();
        let path_str = path.to_str().unwrap().to_owned();
        let local = GraphicSource::Local(path_str.clone());
        assert!(jobs.submit_graphic(&id, 2, 1, &local, 2, 2).is_some());
        let outcomes = wait_graphic_outcomes(&id, epoch, 1, Duration::from_secs(5));
        assert_eq!(outcomes.len(), 1);
        let graphic = outcomes[0].result.as_ref().expect("local source renders");
        assert_eq!((graphic.width, graphic.height), (2, 2));
        assert_eq!(rgba_pixel(graphic, 0, 0), [255, 0, 0, 255]);
        jobs.finish();

        // Final-component symlink must be rejected for GraphicSource::Local.
        let link = dir.join("link.png");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let linked = GraphicSource::Local(link.to_str().unwrap().to_owned());
        assert!(jobs.submit_graphic(&id, 3, 1, &linked, 2, 2).is_some());
        let outcomes = wait_graphic_outcomes(&id, epoch, 1, Duration::from_secs(5));
        assert_eq!(outcomes.len(), 1);
        let err = outcomes[0].result.as_ref().err().expect("symlink rejected");
        assert!(err.contains("symlink"), "{err}");
        jobs.finish();

        // Invalid viewports are delivered as errors (accepted request still gets
        // exactly one outcome).
        for (index, (width, height)) in [(0u32, 4u32), (4, 0), (2049, 1), (1001, 1000)]
            .into_iter()
            .enumerate()
        {
            let stream = 10 + index as u64;
            assert!(
                jobs.submit_graphic(&id, stream, 1, &tiny, width, height)
                    .is_some()
            );
            let outcomes = wait_graphic_outcomes(&id, epoch, 1, Duration::from_secs(5));
            assert_eq!(outcomes.len(), 1);
            assert_eq!(outcomes[0].stream, stream);
            assert!(
                outcomes[0].result.is_err(),
                "viewport {width}x{height} must error"
            );
            jobs.finish();
        }

        unregister(&id);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn graphic_cache_hits_and_source_keys_invalidate() {
        let _worker = test_support::worker_test_guard();
        let dir = temp_dir("graphic-cache");
        let path = dir.join("tiny.png");
        fs::write(&path, TINY_PNG).unwrap();
        let path_str = path.to_str().unwrap().to_owned();
        let mut caches = Caches::new();
        let config = || convert::ConvertConfig::none_for_tests();

        let local = GraphicSource::Local(path_str.clone());
        let first = process_graphic_source(&local, 4, 4, &mut caches, config).unwrap();
        assert_eq!(caches.graphics.len(), 1);
        assert_eq!(caches.sources.len(), 1);
        assert_eq!(caches.prepared.len(), 1);
        assert_eq!(caches.rendered.len(), 0, "graphic cache is separate from ImageTab renders");
        assert_eq!(caches.graphics.total(), first.rgba.len());
        assert!(caches.graphics.total() <= CACHE_GRAPHIC_BYTES);
        let second = process_graphic_source(&local, 4, 4, &mut caches, config).unwrap();
        assert!(Arc::ptr_eq(&first, &second), "same local identity+box hits cache");
        assert_eq!(caches.graphics.len(), 1);

        let smaller = process_graphic_source(&local, 2, 2, &mut caches, config).unwrap();
        assert!(!Arc::ptr_eq(&first, &smaller));
        assert_eq!(caches.graphics.len(), 2, "different box is a separate cache key");
        assert_eq!(caches.prepared.len(), 1, "prepared cache is reused across boxes");

        // Content change changes the local FileIdentity, invalidating both caches.
        let green_path = dir.join("green.png");
        image::save_buffer(
            &green_path,
            &[0u8, 255, 0],
            1,
            1,
            image::ColorType::Rgb8,
        )
        .unwrap();
        let green = fs::read(&green_path).unwrap();
        fs::write(&path, &green).unwrap();
        let changed = process_graphic_source(&local, 4, 4, &mut caches, config).unwrap();
        assert!(!Arc::ptr_eq(&first, &changed));
        assert_eq!(rgba_pixel(&changed, 1, 1), [0, 255, 0, 255]);
        assert_eq!(caches.graphics.len(), 3);

        // Bytes sources are keyed by caller key+len: same key hits, new version misses.
        let bytes_v1 = GraphicSource::Bytes {
            key: "https://example.test/a.png#1".to_owned(),
            bytes: Arc::new(TINY_PNG.to_vec()),
        };
        let bytes_first = process_graphic_source(&bytes_v1, 3, 2, &mut caches, config).unwrap();
        let bytes_again = process_graphic_source(&bytes_v1, 3, 2, &mut caches, config).unwrap();
        assert!(Arc::ptr_eq(&bytes_first, &bytes_again));
        let bytes_v2 = GraphicSource::Bytes {
            key: "https://example.test/a.png#2".to_owned(),
            bytes: Arc::new(TINY_PNG.to_vec()),
        };
        let bytes_new = process_graphic_source(&bytes_v2, 3, 2, &mut caches, config).unwrap();
        assert!(!Arc::ptr_eq(&bytes_first, &bytes_new));
        assert_eq!(caches.sources.len(), 2, "bytes sources never enter local source cache");

        // API-level viewport validation errors.
        let zero = process_graphic_source(&local, 0, 2, &mut caches, config).unwrap_err();
        assert!(zero.contains("zero"), "{zero}");
        let side = process_graphic_source(&local, 2049, 1, &mut caches, config).unwrap_err();
        assert!(side.contains("2048"), "{side}");
        let pixels = process_graphic_source(&local, 1001, 1000, &mut caches, config).unwrap_err();
        assert!(pixels.contains("1000000"), "{pixels}");
        let empty = GraphicSource::Bytes {
            key: "empty".to_owned(),
            bytes: Arc::new(Vec::new()),
        };
        let empty_err = process_graphic_source(&empty, 1, 1, &mut caches, config).unwrap_err();
        assert!(empty_err.contains("empty"), "{empty_err}");

        assert!(caches.graphics.total() <= CACHE_GRAPHIC_BYTES);
        assert!(caches.prepared.total() <= CACHE_PREPARED_BYTES);
        assert!(caches.sources.total() <= CACHE_SOURCE_BYTES);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn graphic_latest_wins_per_stream_and_other_streams_coexist() {
        let _worker = test_support::worker_test_guard();
        let id = block_id("graphic-streams");
        let epoch = register(&id);
        let mut jobs = Jobs::new(epoch);
        let source = GraphicSource::Bytes {
            key: "streams".to_owned(),
            bytes: Arc::new(TINY_PNG.to_vec()),
        };
        let pause = install_pause_hook(&id, epoch);
        let stream1_gen1 = jobs.submit_graphic(&id, 1, 1, &source, 2, 2).expect("accepted");
        pause.wait_entered();
        let stream2_gen1 = jobs.submit_graphic(&id, 2, 1, &source, 3, 2).expect("other stream accepted");
        let stream1_gen2 = jobs.submit_graphic(&id, 1, 2, &source, 4, 2).expect("same stream supersedes");
        assert_eq!(jobs.pending(), 3);
        pause.release();
        let outcomes = wait_graphic_outcomes(&id, epoch, 3, Duration::from_secs(5));
        assert_eq!(outcomes.len(), 3);
        let old = outcomes.iter().find(|o| o.seq == stream1_gen1).unwrap();
        assert_eq!(old.stream, 1);
        assert_eq!(old.generation, 1);
        assert_eq!(old.result.as_ref().err().map(String::as_str), Some("superseded"));
        let other = outcomes.iter().find(|o| o.seq == stream2_gen1).unwrap();
        assert_eq!(other.stream, 2);
        let other_graphic = other.result.as_ref().expect("other stream must not be superseded");
        assert_eq!((other_graphic.width, other_graphic.height), (3, 2));
        let latest = outcomes.iter().find(|o| o.seq == stream1_gen2).unwrap();
        assert_eq!(latest.stream, 1);
        assert_eq!(latest.generation, 2);
        let latest_graphic = latest.result.as_ref().expect("latest same-stream generation wins");
        assert_eq!((latest_graphic.width, latest_graphic.height), (4, 2));
        for _ in 0..3 {
            jobs.finish();
        }
        assert_eq!(jobs.pending(), 0);
        unregister(&id);
    }

    #[test]
    fn graphic_pending_cap_is_16_per_block_and_recovers_after_worker() {
        let _worker = test_support::worker_test_guard();
        let id = block_id("graphic-cap");
        let epoch = register(&id);
        let mut jobs = Jobs::new(epoch);
        let source = GraphicSource::Bytes {
            key: "cap".to_owned(),
            bytes: Arc::new(TINY_PNG.to_vec()),
        };
        let pause = install_pause_hook(&id, epoch);
        assert!(jobs.submit_graphic(&id, 1, 1, &source, 2, 2).is_some());
        pause.wait_entered();
        for stream in 2..=16u64 {
            assert!(
                jobs.submit_graphic(&id, stream, 1, &source, 2, 2).is_some(),
                "stream {stream} accepted"
            );
        }
        assert_eq!(jobs.pending(), 16);
        assert!(
            jobs.submit_graphic(&id, 17, 1, &source, 2, 2).is_none(),
            "17th queued/running graphic per block must be rejected"
        );
        assert_eq!(jobs.pending(), 16, "rejected graphic must not increment pending");
        pause.release();
        let outcomes = wait_graphic_outcomes(&id, epoch, 16, Duration::from_secs(5));
        assert_eq!(outcomes.len(), 16);
        assert!(outcomes.iter().all(|o| o.result.is_ok()));
        // The worker releases queued/running admission slots as it finishes;
        // total pending still tracks accepted-outcome finish accounting.
        assert_eq!(jobs.pending(), 16);
        assert!(jobs.submit_graphic(&id, 17, 1, &source, 2, 2).is_some());
        assert_eq!(jobs.pending(), 17);
        let outcomes = wait_graphic_outcomes(&id, epoch, 1, Duration::from_secs(5));
        assert_eq!(outcomes.len(), 1);
        assert!(outcomes[0].result.is_ok());
        for _ in 0..17 {
            jobs.finish();
        }
        assert_eq!(jobs.pending(), 0);
        unregister(&id);
    }

    #[test]
    fn interleaved_image_and_graphic_finish_keeps_graphic_admission_cap() {
        let _worker = test_support::worker_test_guard();
        let dir = temp_dir("graphic-interleave");
        let image_path = dir.join("tiny.png");
        fs::write(&image_path, TINY_PNG).unwrap();
        let path_str = image_path.to_str().unwrap().to_owned();

        let id = block_id("graphic-interleave");
        let epoch = register(&id);
        let mut jobs = Jobs::new(epoch);
        let source = GraphicSource::Bytes {
            key: "interleave".to_owned(),
            bytes: Arc::new(TINY_PNG.to_vec()),
        };

        // G1 is submitted first and pauses in the worker hook.
        let h1 = install_pause_hook(&id, epoch);
        let g1_seq = jobs
            .submit_graphic(&id, 1, 1, &source, 2, 2)
            .expect("G1 accepted");
        h1.wait_entered();

        // Image job is accepted after G1, then a second pause is armed for it.
        let image_seq = jobs
            .submit(&id, 1, &path_str, tiny_view())
            .expect("image accepted");
        let h2 = install_pause_hook(&id, epoch);
        h1.release();
        h2.wait_entered();

        // G1 has been processed (and its graphic admission slot released), the
        // image is paused in the worker, and 16 graphics now queue behind it.
        let mut queued_seqs = Vec::new();
        for stream in 2..=17u64 {
            queued_seqs.push(
                jobs.submit_graphic(&id, stream, 1, &source, 2, 2)
                    .unwrap_or_else(|| panic!("graphic stream {stream} should fit cap")),
            );
        }
        assert_eq!(jobs.pending(), 18);
        assert!(
            jobs.submit_graphic(&id, 18, 1, &source, 2, 2).is_none(),
            "17th queued/running graphic must be rejected"
        );
        assert_eq!(jobs.pending(), 18);

        // Arm a pause for the first queued graphic, then let the image finish.
        let h3 = install_pause_hook(&id, epoch);
        h2.release();
        h3.wait_entered();

        // Image outcome is stored while 16 graphics remain queued/running.
        let images = wait_outcomes(&id, epoch, 1, Duration::from_secs(5));
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].seq, image_seq);
        jobs.finish();
        assert_eq!(jobs.pending(), 17);
        assert!(
            jobs.submit_graphic(&id, 18, 1, &source, 2, 2).is_none(),
            "finishing an image outcome must not release a graphic admission slot"
        );

        // Release the remaining graphics; every accepted request gets an outcome.
        h3.release();
        let graphics = wait_graphic_outcomes(&id, epoch, 17, Duration::from_secs(5));
        assert_eq!(graphics.len(), 17);
        assert!(graphics.iter().all(|o| o.result.is_ok()));
        assert!(graphics.iter().any(|o| o.seq == g1_seq && o.stream == 1));
        for seq in &queued_seqs {
            assert!(graphics.iter().any(|o| o.seq == *seq));
        }
        for _ in 0..17 {
            jobs.finish();
        }
        assert_eq!(jobs.pending(), 0);
        assert!(take_results(&id, epoch).is_empty());
        assert!(take_graphic_results(&id, epoch).is_empty());

        // Graphic admission recovers after the worker has drained the queue.
        let new_seq = jobs
            .submit_graphic(&id, 18, 1, &source, 2, 2)
            .expect("admission cap recovered");
        let outcomes = wait_graphic_outcomes(&id, epoch, 1, Duration::from_secs(5));
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].seq, new_seq);
        assert!(outcomes[0].result.is_ok());
        jobs.finish();
        assert_eq!(jobs.pending(), 0);

        unregister(&id);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn interleaved_graphic_finish_before_image_keeps_caps_and_recovers() {
        let _worker = test_support::worker_test_guard();
        let dir = temp_dir("graphic-interleave-rev");
        let image_path = dir.join("tiny.png");
        fs::write(&image_path, TINY_PNG).unwrap();
        let path_str = image_path.to_str().unwrap().to_owned();

        let id = block_id("graphic-interleave-rev");
        let epoch = register(&id);
        let mut jobs = Jobs::new(epoch);
        let source = GraphicSource::Bytes {
            key: "interleave-rev".to_owned(),
            bytes: Arc::new(TINY_PNG.to_vec()),
        };

        let h1 = install_pause_hook(&id, epoch);
        let g1_seq = jobs
            .submit_graphic(&id, 1, 1, &source, 2, 2)
            .expect("G1 accepted");
        h1.wait_entered();
        let image_seq = jobs
            .submit(&id, 1, &path_str, tiny_view())
            .expect("image accepted");
        let g2_seq = jobs
            .submit_graphic(&id, 2, 1, &source, 2, 2)
            .expect("G2 accepted");

        let h2 = install_pause_hook(&id, epoch);
        h1.release();
        h2.wait_entered();

        // Pause G2 after the image processes so both the G1 graphic outcome and
        // the image outcome are stored before either is drained.
        let h3 = install_pause_hook(&id, epoch);
        h2.release();
        h3.wait_entered();

        // Drain graphic first, then image, finishing each accepted outcome.
        let graphics = wait_graphic_outcomes(&id, epoch, 1, Duration::from_secs(5));
        assert_eq!(graphics.len(), 1);
        assert_eq!(graphics[0].seq, g1_seq);
        assert!(graphics[0].result.is_ok());
        jobs.finish();
        let images = wait_outcomes(&id, epoch, 1, Duration::from_secs(5));
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].seq, image_seq);
        assert!(images[0].result.is_ok());
        jobs.finish();
        assert_eq!(jobs.pending(), 1);

        h3.release();
        let extra = wait_graphic_outcomes(&id, epoch, 1, Duration::from_secs(5));
        assert_eq!(extra.len(), 1);
        assert_eq!(extra[0].seq, g2_seq);
        assert!(extra[0].result.is_ok());
        jobs.finish();
        assert_eq!(jobs.pending(), 0);

        let new_seq = jobs
            .submit_graphic(&id, 3, 1, &source, 2, 2)
            .expect("admission cap recovered");
        let outcomes = wait_graphic_outcomes(&id, epoch, 1, Duration::from_secs(5));
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].seq, new_seq);
        assert!(outcomes[0].result.is_ok());
        jobs.finish();
        assert_eq!(jobs.pending(), 0);

        unregister(&id);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn graphic_bytes_source_uses_converter_stdin_and_caches() {
        let _worker = test_support::worker_test_guard();
        let dir = temp_dir("graphic-convert");
        let script = tiny_png_script(&dir, "resvg");
        let mut cfg = convert::ConvertConfig::none_for_tests();
        cfg.resvg = Some(script);
        let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"4\" height=\"2\"/>";
        let source = GraphicSource::Bytes {
            key: "svg#1".to_owned(),
            bytes: Arc::new(svg.to_vec()),
        };
        let mut caches = Caches::new();
        let rendered =
            process_graphic_source(&source, 8, 4, &mut caches, || cfg.clone()).unwrap();
        assert_eq!(rendered.meta.format, "svg");
        assert_eq!((rendered.meta.width, rendered.meta.height), (4, 2));
        assert_eq!((rendered.width, rendered.height), (8, 4));
        assert_eq!(rendered.rgba.len(), 8 * 4 * 4);
        // The fake converter emits a 1x1 red PNG; fitting into 8x4 gives a
        // centered 4x4 opaque square with transparent side padding.
        for y in 0..4 {
            assert_eq!(rgba_pixel(&rendered, 0, y), [0, 0, 0, 0]);
            assert_eq!(rgba_pixel(&rendered, 1, y), [0, 0, 0, 0]);
            assert_eq!(rgba_pixel(&rendered, 2, y), [255, 0, 0, 255]);
            assert_eq!(rgba_pixel(&rendered, 5, y), [255, 0, 0, 255]);
            assert_eq!(rgba_pixel(&rendered, 6, y), [0, 0, 0, 0]);
        }
        let cached = process_graphic_source(
            &source,
            8,
            4,
            &mut caches,
            convert::ConvertConfig::none_for_tests,
        )
        .unwrap();
        assert!(Arc::ptr_eq(&rendered, &cached));
        assert_eq!(caches.sources.len(), 0, "Bytes source skips the local source-byte cache");
        assert_eq!(caches.prepared.len(), 1);
        assert_eq!(caches.graphics.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn graphic_render_modes_have_separate_cache_entries_and_unique_bytes() {
        let _worker = test_support::worker_test_guard();
        let gif = tiny_animated_gif();
        let source = GraphicSource::Bytes {
            key: "animated#1".to_owned(),
            bytes: Arc::new(gif),
        };
        let mut caches = Caches::new();
        let config = || convert::ConvertConfig::none_for_tests();

        let still = process_graphic_source(&source, 2, 2, &mut caches, config).unwrap();
        assert_eq!(still.meta.frames, 2);
        assert!(still.meta.animated);
        assert_eq!(still.frames.len(), 1, "Still mode keeps frame 0 only");
        assert_eq!(still.frames[0].delay_ms, 0);
        assert!(Arc::ptr_eq(&still.rgba, &still.frames[0].rgba));
        assert_eq!(still.bytes(), 2 * 2 * 4);
        assert_eq!(caches.graphics.len(), 1);
        assert_eq!(caches.graphics.total(), still.bytes());

        let animated = process_graphic_source_mode(
            &source,
            2,
            2,
            GraphicRenderMode::Animated,
            &mut caches,
            config,
        )
        .unwrap();
        assert_eq!(animated.frames.len(), 2);
        assert_eq!(animated.frames[0].delay_ms, 50);
        assert_eq!(animated.frames[1].delay_ms, 120);
        assert!(Arc::ptr_eq(&animated.rgba, &animated.frames[0].rgba));
        assert_eq!(animated.bytes(), 2 * 2 * 2 * 4);
        assert_ne!(
            animated.frames[0].rgba.as_slice(),
            animated.frames[1].rgba.as_slice(),
            "frames must contain distinct decoded animation frames"
        );
        assert_eq!(
            caches.graphics.len(),
            2,
            "Still and Animated results use separate cache entries"
        );
        assert_eq!(
            caches.graphics.total(),
            still.bytes() + animated.bytes(),
            "cache accounts all unique frame bytes per mode"
        );

        // Cache hits preserve the requested mode and return the same Arcs.
        let still_again =
            process_graphic_source(&source, 2, 2, &mut caches, config).unwrap();
        assert!(Arc::ptr_eq(&still, &still_again));
        assert_eq!(still_again.frames.len(), 1);
        let animated_again = process_graphic_source_mode(
            &source,
            2,
            2,
            GraphicRenderMode::Animated,
            &mut caches,
            config,
        )
        .unwrap();
        assert!(Arc::ptr_eq(&animated, &animated_again));
        assert_eq!(animated_again.frames.len(), 2);
        assert_eq!(caches.graphics.len(), 2);
        assert!(caches.graphics.total() <= CACHE_GRAPHIC_BYTES);

        // Animated box validation rejects >500k pixels while Still accepts it.
        let too_big = process_graphic_source_mode(
            &source,
            707,
            708,
            GraphicRenderMode::Animated,
            &mut caches,
            config,
        )
        .unwrap_err();
        assert!(too_big.contains("500000"), "{too_big}");
        assert_eq!(caches.graphics.len(), 2, "rejected animated box is not cached");
    }

    #[test]
    fn graphic_worker_queues_and_renders_both_modes() {
        let _worker = test_support::worker_test_guard();
        let gif = tiny_animated_gif();
        let source = GraphicSource::Bytes {
            key: "worker-animated#1".to_owned(),
            bytes: Arc::new(gif),
        };
        let id = block_id("graphic-modes");
        let epoch = register(&id);
        let mut jobs = Jobs::new(epoch);

        let still_seq = jobs
            .submit_graphic(&id, 1, 1, &source, 2, 2)
            .expect("still graphic accepted");
        let outcomes = wait_graphic_outcomes(&id, epoch, 1, Duration::from_secs(5));
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].seq, still_seq);
        assert_eq!(outcomes[0].stream, 1);
        let still = outcomes[0].result.as_ref().expect("still renders");
        assert_eq!(still.frames.len(), 1);
        assert_eq!(still.frames[0].delay_ms, 0);
        jobs.finish();

        let animated_seq = jobs
            .submit_graphic_mode(&id, 2, 1, &source, 2, 2, GraphicRenderMode::Animated)
            .expect("animated graphic accepted");
        let outcomes = wait_graphic_outcomes(&id, epoch, 1, Duration::from_secs(5));
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].seq, animated_seq);
        assert_eq!(outcomes[0].stream, 2);
        let animated = outcomes[0].result.as_ref().expect("animated renders");
        assert_eq!(animated.frames.len(), 2);
        assert_eq!(animated.frames[0].delay_ms, 50);
        assert_eq!(animated.frames[1].delay_ms, 120);
        jobs.finish();
        assert_eq!(jobs.pending(), 0);
        unregister(&id);
    }

    #[test]
    fn constants_match_the_documented_caps() {
        let _worker = test_support::worker_test_guard();
        assert_eq!(POLL, Duration::from_millis(50));
        assert_eq!(MAX_SOURCE_BYTES, 64 * 1024 * 1024);
        assert_eq!(MAX_IMAGE_SIDE, 12_000);
        assert_eq!(MAX_STILL_PIXELS, 64_000_000);
        assert_eq!(MAX_ALLOC_BYTES, 256 * 1024 * 1024);
        assert_eq!(DISPLAY_MAX_PIXELS, 2_000_000);
        assert_eq!(DISPLAY_MAX_SIDE, 4096);
        assert_eq!(ANIM_MAX_FRAMES, 300);
        assert_eq!(ANIM_MAX_FRAME_PIXELS, 500_000);
        assert_eq!(ANIM_PREPARED_MAX_BYTES, 96 * 1024 * 1024);
        assert_eq!(ANIM_DURATION_MAX_MS, 300_000);
        assert_eq!(MIN_FRAME_DELAY_MS, 50);
        assert_eq!(MAX_FRAME_DELAY_MS, 10_000);
        assert_eq!(ZERO_DELAY_REPLACEMENT_MS, 100);
        assert_eq!(GRAPHIC_MAX_PIXELS, 1_000_000);
        assert_eq!(GRAPHIC_MAX_SIDE, 2048);
        assert_eq!(GRAPHIC_ANIM_MAX_FRAME_PIXELS, 500_000);
        assert_eq!(GRAPHIC_ANIM_MAX_FRAMES, 120);
        assert_eq!(GRAPHIC_ANIM_MAX_BYTES, 8 * 1024 * 1024);
        assert_eq!(CACHE_GRAPHIC_BYTES, 32 * 1024 * 1024);
        assert_eq!(MAX_GRAPHIC_PENDING_PER_BLOCK, 16);
    }
}
