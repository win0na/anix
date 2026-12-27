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
pub(crate) mod render;

use cache::Caches;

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

struct Job {
    block_id: String,
    epoch: u64,
    seq: u64,
    generation: u64,
    path: String,
    view: ViewSpec,
}

struct State {
    next_epoch: u64,
    live: HashMap<String, u64>,
    latest: HashMap<(String, u64), u64>,
    results: HashMap<String, Vec<Outcome>>,
    queue: VecDeque<Job>,
    worker_started: bool,
}

impl State {
    fn new() -> Self {
        Self {
            next_epoch: 0,
            live: HashMap::new(),
            latest: HashMap::new(),
            results: HashMap::new(),
            queue: VecDeque::new(),
            worker_started: false,
        }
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
    state.latest.retain(|(block, _), _| block != block_id);
    epoch
}

pub fn unregister(block_id: &str) {
    let mut state = state();
    state.live.remove(block_id);
    state.results.remove(block_id);
    state.latest.retain(|(block, _), _| block != block_id);
}

pub fn take_results(block_id: &str, epoch: u64) -> Vec<Outcome> {
    let mut state = state();
    let all = state.results.remove(block_id).unwrap_or_default();
    all.into_iter().filter(|outcome| outcome.epoch == epoch).collect()
}

fn enqueue(job: Job) -> bool {
    let (lock, ready) = &*WORKER;
    let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
    if state.live.get(&job.block_id) != Some(&job.epoch) {
        return false;
    }
    if state.queue.len() >= QUEUE_CAP {
        return false;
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
    state
        .latest
        .insert((job.block_id.clone(), job.epoch), job.generation);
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
            path: path.to_owned(),
            view,
        };
        if !enqueue(job) {
            return None;
        }
        self.next_seq = next_seq;
        self.pending = self.pending.saturating_add(1);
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
            let state = lock.lock().unwrap_or_else(PoisonError::into_inner);
            if state.live.get(&job.block_id) != Some(&job.epoch) {
                PreCheck::Gone
            } else if state
                .latest
                .get(&(job.block_id.clone(), job.epoch))
                .copied()
                != Some(job.generation)
            {
                PreCheck::Stale
            } else {
                PreCheck::Current
            }
        };

        let result: Result<Arc<Rendered>, String> = match pre {
            PreCheck::Gone => continue,
            PreCheck::Stale => Err("superseded".to_owned()),
            PreCheck::Current => {
                #[cfg(test)]
                test_hook::run(&job.block_id, job.epoch);
                match catch_unwind(AssertUnwindSafe(|| process_job(&job, &mut caches))) {
                    Ok(result) => result,
                    Err(panic) => Err(format!(
                        "the imaging job panicked: {}",
                        panic_message(&*panic)
                    )),
                }
            }
        };

        // Check the latest generation again before storing.
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        if state.live.get(&job.block_id) != Some(&job.epoch) {
            continue;
        }
        let current = state
            .latest
            .get(&(job.block_id.clone(), job.epoch))
            .copied()
            == Some(job.generation);
        let result = if current {
            result
        } else {
            Err("superseded".to_owned())
        };
        let entries = state.results.entry(job.block_id.clone()).or_default();
        if entries.len() >= MAX_RESULTS_PER_BLOCK {
            let overflow = entries.len() + 1 - MAX_RESULTS_PER_BLOCK;
            entries.drain(0..overflow);
        }
        entries.push(Outcome {
            epoch: job.epoch,
            seq: job.seq,
            generation: job.generation,
            result,
        });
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

fn process_job(job: &Job, caches: &mut Caches) -> Result<Arc<Rendered>, String> {
    let path = Path::new(&job.path);
    let (file, identity) = decode::open_regular(path)?;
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

    let key = render::view_key(identity, &job.view);
    if let Some(rendered) = caches.rendered.get(&key).cloned() {
        return Ok(rendered);
    }

    let prepared = {
        let cached = caches.prepared.get(&identity).cloned();
        if let Some(cached) = cached {
            cached
        } else {
            let config = convert::ConvertConfig::from_process();
            let decoded = Arc::new(decode::decode_image(&bytes, bytes.len(), &config)?);
            let size = decoded.bytes();
            caches.prepared.insert(identity, decoded.clone(), size);
            decoded
        }
    };

    let rendered = Arc::new(render::render(&prepared, job.view)?);
    let size = rendered.bytes();
    caches.rendered.insert(key, rendered.clone(), size);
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
    use super::test_support::{TINY_PNG, temp_dir};
    use super::*;
    use std::fs;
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

    fn wait_entered(entered: &(Mutex<bool>, Condvar)) {
        let (lock, ready) = entered;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut state = lock.lock().unwrap();
        while !*state {
            let now = Instant::now();
            assert!(now < deadline, "worker never reached the test pause");
            let (next, timeout) = ready.wait_timeout(state, deadline - now).unwrap();
            state = next;
            if timeout.timed_out() {
                break;
            }
        }
        assert!(*state, "worker never reached the test pause");
    }

    #[test]
    fn register_returns_monotonic_epochs_and_clears_results() {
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
        let dir = temp_dir("stale");
        let path = dir.join("tiny.png");
        fs::write(&path, TINY_PNG).unwrap();
        let path_str = path.to_str().unwrap().to_owned();

        let id = block_id("stale");
        let epoch = register(&id);
        let mut jobs = Jobs::new(epoch);
        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        {
            let entered = entered.clone();
            let release = release.clone();
            test_hook::install(&id, epoch, move || {
                {
                    let (lock, ready) = &*entered;
                    *lock.lock().unwrap() = true;
                    ready.notify_all();
                }
                {
                    let (lock, ready) = &*release;
                    let mut done = lock.lock().unwrap();
                    while !*done {
                        done = ready.wait(done).unwrap();
                    }
                }
            });
        }

        let seq1 = jobs.submit(&id, 1, &path_str, tiny_view()).expect("accepted");
        wait_entered(&entered);
        let seq2 = jobs.submit(&id, 2, &path_str, tiny_view()).expect("accepted");
        assert_eq!(jobs.pending(), 2);
        {
            let (lock, ready) = &*release;
            *lock.lock().unwrap() = true;
            ready.notify_all();
        }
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
        let dir = temp_dir("queue");
        let path = dir.join("tiny.png");
        fs::write(&path, TINY_PNG).unwrap();
        let path_str = path.to_str().unwrap().to_owned();

        let id = block_id("queue");
        let epoch = register(&id);
        let mut jobs = Jobs::new(epoch);
        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        {
            let entered = entered.clone();
            let release = release.clone();
            test_hook::install(&id, epoch, move || {
                {
                    let (lock, ready) = &*entered;
                    *lock.lock().unwrap() = true;
                    ready.notify_all();
                }
                {
                    let (lock, ready) = &*release;
                    let mut done = lock.lock().unwrap();
                    while !*done {
                        done = ready.wait(done).unwrap();
                    }
                }
            });
        }
        // First job is popped by the worker and paused; 64 more fill the queue.
        assert!(jobs.submit(&id, 1, &path_str, tiny_view()).is_some());
        wait_entered(&entered);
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

        {
            let (lock, ready) = &*release;
            *lock.lock().unwrap() = true;
            ready.notify_all();
        }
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
        let dir = temp_dir("new-epoch");
        let path = dir.join("tiny.png");
        fs::write(&path, TINY_PNG).unwrap();
        let path_str = path.to_str().unwrap().to_owned();

        let id = block_id("epoch-switch");
        let epoch1 = register(&id);
        let mut old_jobs = Jobs::new(epoch1);
        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        {
            let entered = entered.clone();
            let release = release.clone();
            test_hook::install(&id, epoch1, move || {
                {
                    let (lock, ready) = &*entered;
                    *lock.lock().unwrap() = true;
                    ready.notify_all();
                }
                {
                    let (lock, ready) = &*release;
                    let mut done = lock.lock().unwrap();
                    while !*done {
                        done = ready.wait(done).unwrap();
                    }
                }
            });
        }
        assert!(old_jobs.submit(&id, 1, &path_str, tiny_view()).is_some());
        wait_entered(&entered);
        let epoch2 = register(&id);
        assert!(epoch2 > epoch1);
        {
            let (lock, ready) = &*release;
            *lock.lock().unwrap() = true;
            ready.notify_all();
        }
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
            path: path_str.clone(),
            view: tiny_view(),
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
        let mut shifted = job.view;
        shifted.zoom = 0.5;
        shifted.background = Background::Solid([0, 0, 255]);
        let job2 = Job {
            view: shifted,
            seq: 2,
            ..Job {
                block_id: job.block_id.clone(),
                epoch: 1,
                seq: 2,
                generation: 2,
                path: path_str.clone(),
                view: shifted,
            }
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
            path: path_str.clone(),
            view: tiny_view(),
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
            path: path_str,
            view: tiny_view(),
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
    fn constants_match_the_documented_caps() {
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
    }
}
