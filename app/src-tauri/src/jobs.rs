use crate::errors::AppError;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    Ask,
    Leave,
}

struct SlotState {
    active: Option<Arc<AtomicBool>>,
    closing: bool,
    last_backup_folder: Option<PathBuf>,
}

struct JobInner {
    slot: Mutex<SlotState>,
    finished: Condvar,
    server_start_lock: Mutex<()>,
    allow_exit: AtomicBool,
}

/// Tracks the single running background job and serializes starting the phone tool server.
#[derive(Clone)]
pub struct JobState(Arc<JobInner>);

impl Default for JobState {
    fn default() -> Self {
        Self::new()
    }
}

impl JobState {
    pub fn new() -> Self {
        Self(Arc::new(JobInner {
            slot: Mutex::new(SlotState {
                active: None,
                closing: false,
                last_backup_folder: None,
            }),
            finished: Condvar::new(),
            server_start_lock: Mutex::new(()),
            allow_exit: AtomicBool::new(false),
        }))
    }

    /// Reserves the single job slot with a fresh stop flag, or returns `Busy`.
    pub fn try_start(&self) -> Result<JobGuard<'_>, AppError> {
        let mut slot = self.0.slot.lock().unwrap_or_else(|e| e.into_inner());
        if slot.closing {
            return Err(AppError::closing());
        }
        if slot.active.is_some() {
            return Err(AppError::busy());
        }
        let stop = Arc::new(AtomicBool::new(false));
        slot.active = Some(Arc::clone(&stop));
        Ok(JobGuard { state: self, stop })
    }

    /// Asks the running job to stop and returns immediately; harmless when idle.
    pub fn stop(&self) {
        let slot = self.0.slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(flag) = slot.active.as_ref() {
            flag.store(true, Ordering::SeqCst);
        }
    }

    pub fn is_running(&self) -> bool {
        self.0
            .slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active
            .is_some()
    }

    /// Marks the app as closing, stops any running job, waits until it releases the slot,
    /// and only then allows the app to exit.
    pub fn close_and_wait(&self) {
        let mut slot = self.0.slot.lock().unwrap_or_else(|e| e.into_inner());
        slot.closing = true;
        if let Some(flag) = slot.active.as_ref() {
            flag.store(true, Ordering::SeqCst);
        }
        while slot.active.is_some() {
            slot = self
                .0
                .finished
                .wait(slot)
                .unwrap_or_else(|e| e.into_inner());
        }
        self.0.allow_exit.store(true, Ordering::SeqCst);
    }

    /// Serializes looking for the phone tool and starting its background server.
    pub fn start_server_lock(&self) -> MutexGuard<'_, ()> {
        self.0
            .server_start_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub fn is_exit_allowed(&self) -> bool {
        self.0.allow_exit.load(Ordering::SeqCst)
    }

    /// Decides whether closing or quitting should ask first or leave immediately.
    pub fn close_action(&self) -> CloseAction {
        if self.is_running() && !self.is_exit_allowed() {
            CloseAction::Ask
        } else {
            CloseAction::Leave
        }
    }

    pub fn set_last_backup_folder(&self, folder: PathBuf) {
        let mut slot = self.0.slot.lock().unwrap_or_else(|e| e.into_inner());
        slot.last_backup_folder = Some(folder);
    }

    pub fn last_backup_folder(&self) -> Option<PathBuf> {
        self.0
            .slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_backup_folder
            .clone()
    }
}

/// Frees the job slot on every exit path, including a panic.
pub struct JobGuard<'a> {
    state: &'a JobState,
    pub stop: Arc<AtomicBool>,
}

impl Drop for JobGuard<'_> {
    fn drop(&mut self) {
        let mut slot = self.state.0.slot.lock().unwrap_or_else(|e| e.into_inner());
        slot.active = None;
        self.state.0.finished.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::ErrorCode;

    #[test]
    fn slot_blocks_second_job_and_frees_on_drop_and_panic() {
        let state = JobState::new();
        let guard = state.try_start().unwrap();
        assert!(state.is_running());
        assert_eq!(state.try_start().err().unwrap().code, ErrorCode::Busy);
        state.stop();
        assert!(guard.stop.load(Ordering::SeqCst));
        drop(guard);
        assert!(!state.is_running());

        // A stop pressed for the previous job must never carry over to the next job.
        let next = state.try_start().unwrap();
        assert!(!next.stop.load(Ordering::SeqCst));
        drop(next);

        // A panic inside the job frees the slot via Drop.
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = state.try_start().unwrap();
            panic!("boom");
        }));
        assert!(panicked.is_err());
        assert!(!state.is_running());
        assert!(state.try_start().is_ok());
    }

    #[test]
    fn stop_when_idle_is_harmless() {
        let state = JobState::new();
        state.stop();
        assert!(!state.is_running());
    }

    #[test]
    fn close_action_asks_only_while_job_runs_and_exit_is_not_allowed() {
        let state = JobState::new();
        assert_eq!(state.close_action(), CloseAction::Leave);

        let guard = state.try_start().unwrap();
        assert_eq!(state.close_action(), CloseAction::Ask);

        state.0.allow_exit.store(true, Ordering::SeqCst);
        assert_eq!(state.close_action(), CloseAction::Leave);

        state.0.allow_exit.store(false, Ordering::SeqCst);
        drop(guard);
        assert_eq!(state.close_action(), CloseAction::Leave);
    }

    #[test]
    fn close_and_wait_blocks_new_jobs_and_allows_exit_only_after_finish() {
        use std::sync::mpsc;
        use std::thread;
        use std::time::Duration;

        let state = JobState::new();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (stopped_tx, stopped_rx) = mpsc::channel();

        let worker_state = state.clone();
        let worker = thread::spawn(move || {
            let guard = worker_state.try_start().unwrap();
            let _ = started_tx.send(());
            // Wait until the test has checked closing state, then confirm stop was set.
            release_rx.recv().unwrap();
            let _ = stopped_tx.send(guard.stop.load(Ordering::SeqCst));
            drop(guard);
        });

        started_rx.recv().unwrap();
        let closer_state = state.clone();
        let closer = thread::spawn(move || {
            closer_state.close_and_wait();
        });

        // Wait until close_and_wait has marked the app as closing.
        let mut saw_closing = false;
        for _ in 0..100 {
            if matches!(
                state.try_start(),
                Err(ref err) if err.code == ErrorCode::Busy && err.message == "Moota is closing."
            ) {
                saw_closing = true;
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(saw_closing);
        assert!(!state.is_exit_allowed());

        // Let the worker finish after confirming it saw the stop flag.
        release_tx.send(()).unwrap();
        assert!(stopped_rx.recv().unwrap());
        worker.join().unwrap();
        closer.join().unwrap();

        assert!(state.is_exit_allowed());
        let err = state.try_start().err().unwrap();
        assert_eq!(err.code, ErrorCode::Busy);
        assert_eq!(err.message, "Moota is closing.");
    }
}
