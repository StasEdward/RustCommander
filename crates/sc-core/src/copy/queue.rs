//! Background queue: queued jobs run one at a time, in the order they were pushed.
//!
//! One dispatcher thread (started by the first `push`) opens the gate of the oldest queued
//! job, waits until that job has sent `Finished`, then takes the next. Cancelling a queued
//! job finishes it without scanning, so it never delays the others. The dispatcher holds
//! only the shared state, not the owner: once every [`JobQueue`] clone is dropped it runs
//! the jobs still pending and exits. Jobs started with [`super::start`] are not queued.

use super::job::{Gate, JobEvent, JobHandle, JobSpec, start_gated};
use std::collections::VecDeque;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

#[derive(Default)]
struct State {
    pending: VecDeque<Arc<Gate>>,
    /// Every `JobQueue` clone is gone.
    closed: bool,
    /// The dispatcher thread was started.
    dispatching: bool,
}

#[derive(Default)]
struct Inner {
    state: Mutex<State>,
    cv: Condvar,
}

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Closes the queue when the last `JobQueue` clone goes away.
struct Owner(Arc<Inner>);

impl Drop for Owner {
    fn drop(&mut self) {
        lock(&self.0.state).closed = true;
        self.0.cv.notify_all();
    }
}

/// Runs jobs one after another. Cheap to clone; clones share one queue.
#[derive(Clone)]
pub struct JobQueue {
    owner: Arc<Owner>,
}

impl Default for JobQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl JobQueue {
    pub fn new() -> Self {
        JobQueue {
            owner: Arc::new(Owner(Arc::new(Inner::default()))),
        }
    }

    /// Queues a job, `Queued` until the jobs before it have finished. Events and `wake`
    /// behave as for [`super::start`]; a cancelled queued job still sends `Finished`.
    pub fn push(
        &self,
        spec: JobSpec,
        events: Sender<(u64, JobEvent)>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> JobHandle {
        let inner = &self.owner.0;
        let gate = Gate::new(false);
        let handle = start_gated(spec, events, wake, gate.clone());
        let mut st = lock(&inner.state);
        st.pending.push_back(gate.clone());
        if !st.dispatching {
            let worker = inner.clone();
            st.dispatching = std::thread::Builder::new()
                .name("copy-queue".into())
                .spawn(move || dispatch(&worker))
                .is_ok();
            if !st.dispatching {
                // No dispatcher: run the job at once rather than never.
                st.pending.pop_back();
                gate.open();
            }
        }
        drop(st);
        inner.cv.notify_all();
        handle
    }
}

fn dispatch(inner: &Inner) {
    loop {
        let gate = {
            let mut st = lock(&inner.state);
            loop {
                if let Some(g) = st.pending.pop_front() {
                    break g;
                }
                if st.closed {
                    return;
                }
                st = inner.cv.wait(st).unwrap_or_else(PoisonError::into_inner);
            }
        };
        gate.open();
        gate.wait_finished();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::copy::{ConflictAnswer, JobState, Kind, OverwriteMode, Target};
    use crate::mask::MaskSet;
    use crate::path::WPath;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Tmp {
            let p = std::env::temp_dir().join(format!("sc_queue_{tag}_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
        fn path(&self, rel: &str) -> PathBuf {
            self.0.join(rel)
        }
        fn file(&self, rel: &str, body: &str) -> PathBuf {
            let p = self.path(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, body).unwrap();
            p
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn wp(p: &Path) -> WPath {
        WPath::parse(&p.to_string_lossy()).unwrap()
    }

    fn spec(src: &Path, into: &Path) -> JobSpec {
        JobSpec {
            kind: Kind::Copy,
            sources: vec![wp(src)],
            source_archive: None,
            password: None,
            target_archive: None,
            pack: None,
            archive_edit: None,
            remote: None,
            target: Target::Into(wp(into)),
            mask: MaskSet::parse("*.*"),
            mode: OverwriteMode::Ask,
        }
    }

    fn next(rx: &Receiver<(u64, JobEvent)>) -> (u64, JobEvent) {
        rx.recv_timeout(Duration::from_secs(30))
            .expect("no job event within 30 s")
    }

    #[test]
    fn queued_jobs_run_one_after_another() {
        let t = Tmp::new("order");
        let a = t.file("src\\a.txt", "a");
        let b = t.file("src\\b.txt", "b");
        // Job 1 meets an existing target and waits for an answer.
        t.file("out1\\a.txt", "old");
        let (tx, rx) = channel();
        let q = JobQueue::new();
        let h1 = q.push(spec(&a, &t.path("out1")), tx.clone(), Arc::new(|| {}));
        let h2 = q.push(spec(&b, &t.path("out2")), tx, Arc::new(|| {}));

        let (id, ev) = next(&rx);
        assert_eq!(id, h1.id());
        assert!(matches!(ev, JobEvent::Conflict(_)), "{ev:?}");
        // Job 1 is running, so job 2 has not started.
        assert_eq!(h2.progress().state, JobState::Queued);
        assert!(!t.path("out2").exists());

        h1.answer_conflict(ConflictAnswer::Skip);
        let (id, ev) = next(&rx);
        assert_eq!((id, matches!(ev, JobEvent::Finished(_))), (h1.id(), true));
        let (id, ev) = next(&rx);
        assert_eq!(id, h2.id());
        let JobEvent::Finished(s) = ev else {
            panic!("expected Finished, got {ev:?}")
        };
        assert_eq!(s.state, JobState::Done);
        assert_eq!(std::fs::read_to_string(t.path("out2\\b.txt")).unwrap(), "b");
        // The skipped file kept its old content.
        assert_eq!(
            std::fs::read_to_string(t.path("out1\\a.txt")).unwrap(),
            "old"
        );
    }

    #[test]
    fn cancel_queued_job_never_runs() {
        let t = Tmp::new("cancel");
        let a = t.file("src\\a.txt", "a");
        let b = t.file("src\\b.txt", "b");
        let c = t.file("src\\c.txt", "c");
        t.file("out1\\a.txt", "old");
        let (tx, rx) = channel();
        let q = JobQueue::new();
        let h1 = q.push(spec(&a, &t.path("out1")), tx.clone(), Arc::new(|| {}));
        let h2 = q.push(spec(&b, &t.path("out2")), tx.clone(), Arc::new(|| {}));
        let h3 = q.push(spec(&c, &t.path("out3")), tx, Arc::new(|| {}));

        let (id, ev) = next(&rx);
        assert_eq!(id, h1.id());
        assert!(matches!(ev, JobEvent::Conflict(_)), "{ev:?}");
        h2.cancel();
        // The cancelled job finishes at once, while job 1 still waits.
        let (id, ev) = next(&rx);
        assert_eq!(id, h2.id());
        let JobEvent::Finished(s) = ev else {
            panic!("expected Finished, got {ev:?}")
        };
        assert_eq!(s.state, JobState::Cancelled);
        assert_eq!(h2.progress().state, JobState::Cancelled);

        h1.answer_conflict(ConflictAnswer::Skip);
        let (id, _) = next(&rx);
        assert_eq!(id, h1.id());
        let (id, ev) = next(&rx);
        assert_eq!(id, h3.id());
        let JobEvent::Finished(s) = ev else {
            panic!("expected Finished, got {ev:?}")
        };
        assert_eq!(s.state, JobState::Done);
        assert!(!t.path("out2").exists(), "cancelled job created its target");
        assert!(t.path("out3\\c.txt").exists());
    }

    #[test]
    fn panicking_job_finishes_failed_and_frees_the_queue() {
        let t = Tmp::new("panic");
        let a = t.file(r"src\__panic__.txt", "a");
        let b = t.file(r"src\b.txt", "b");
        let (tx, rx) = channel();
        let q = JobQueue::new();
        let h1 = q.push(spec(&a, &t.path("out1")), tx.clone(), Arc::new(|| {}));
        let h2 = q.push(spec(&b, &t.path("out2")), tx, Arc::new(|| {}));
        let (id, ev) = next(&rx);
        assert_eq!(id, h1.id());
        let JobEvent::Finished(s) = ev else {
            panic!("expected Finished, got {ev:?}")
        };
        assert_eq!(s.state, JobState::Failed);
        assert_eq!(h1.progress().state, JobState::Failed);
        let (id, ev) = next(&rx);
        assert_eq!(id, h2.id());
        let JobEvent::Finished(s) = ev else {
            panic!("expected Finished, got {ev:?}")
        };
        assert_eq!(s.state, JobState::Done);
        assert!(t.path(r"out2\b.txt").exists());
    }
}
