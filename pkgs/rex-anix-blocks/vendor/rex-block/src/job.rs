use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;
use std::time::{Duration, Instant};

/// Work in a thread, for everything that takes long, because a slow call would delay all
/// blocks of the program. Look for the result in [`Block::wake`](crate::Block::wake).
pub struct Job<T> {
    result: Receiver<Result<T, String>>,
    cancel: Option<Box<dyn FnOnce() + Send>>,
    started: Instant,
}

impl<T: Send + 'static> Job<T> {
    pub fn new(work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Self {
        let (sender, result) = channel();
        thread::spawn(move || {
            // Fails only if the job was dropped, and then nobody needs the result.
            let _ = sender.send(work());
        });
        Self {
            result,
            cancel: None,
            started: Instant::now(),
        }
    }

    /// Calls this when the job is dropped, whether the work is done or not. Without it
    /// the work continues, and its result is ignored.
    pub fn on_drop(mut self, cancel: impl FnOnce() + Send + 'static) -> Self {
        self.cancel = Some(Box::new(cancel));
        self
    }

    /// Returns the result once, when it is ready.
    pub fn poll(&self) -> Option<Result<T, String>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("the work stopped unexpectedly".into())),
        }
    }

    pub fn age(&self) -> Duration {
        self.started.elapsed()
    }
}

impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    fn wait<T: Send + 'static>(job: &Job<T>) -> Result<T, String> {
        loop {
            if let Some(result) = job.poll() {
                return result;
            }
            assert!(job.age() < Duration::from_secs(20), "no answer");
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn returns_the_result_or_the_reason() {
        assert_eq!(wait(&Job::new(|| Ok(7))), Ok(7));
        assert_eq!(wait(&Job::<()>::new(|| Err("no".into()))), Err("no".into()));
        let job = Job::<()>::new(|| panic!("on purpose"));
        assert!(wait(&job).unwrap_err().contains("unexpectedly"));
    }

    #[test]
    fn dropping_a_job_cancels_it() {
        let stopped = Arc::new(AtomicBool::new(false));
        let flag = stopped.clone();
        let job = Job::new(|| Ok(())).on_drop(move || flag.store(true, Ordering::Relaxed));
        assert!(!stopped.load(Ordering::Relaxed));
        drop(job);
        assert!(stopped.load(Ordering::Relaxed));
    }
}
