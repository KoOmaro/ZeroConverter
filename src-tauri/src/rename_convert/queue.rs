// ==============================================================================
// OWNERSHIP:
//   The fixed worker pool single renames and menu copies run on. A burst (a
//   PowerRename of hundreds of files, a script, a multi-select menu) waits in
//   a bounded queue instead of starting a thread per file; at most `workers`
//   threads exist, started when needed and ended when idle.
// ==============================================================================
use std::collections::VecDeque;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// What starts a worker thread (a hook, so tests can count threads).
pub(crate) type Spawn = dyn Fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()> + Send + Sync;

/// What a worker does with each item.
pub(crate) type Run<T> = Arc<dyn Fn(T) + Send + Sync>;

pub(crate) struct WorkQueue<T> {
    shared: Arc<Shared<T>>,
}

struct Shared<T> {
    state: Mutex<State<T>>,
    ready: Condvar,
    workers: usize,
    cap: usize,
    idle: Duration,
}

struct State<T> {
    items: VecDeque<T>,
    /// Worker threads alive now.
    started: usize,
}

impl<T: Send + 'static> WorkQueue<T> {
    /// `workers` threads at most, `cap` items waiting at most; a worker with
    /// nothing to do for `idle` ends.
    pub(crate) fn new(workers: usize, cap: usize, idle: Duration) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    items: VecDeque::new(),
                    started: 0,
                }),
                ready: Condvar::new(),
                workers: workers.max(1),
                cap,
                idle,
            }),
        }
    }

    /// Queues `item`, starting a worker (running `run`) when fewer than
    /// `workers` are alive. Gives the item back when the queue is full, or
    /// when no worker is alive and none could be started: the caller then
    /// undoes what it began.
    pub(crate) fn push(&self, item: T, run: &Run<T>, spawn: &Spawn) -> Result<(), T> {
        let mut state = self.shared.lock();
        if state.items.len() >= self.shared.cap {
            return Err(item);
        }
        state.items.push_back(item);
        if state.started < self.shared.workers {
            state.started += 1;
            let (shared, run) = (Arc::clone(&self.shared), Arc::clone(run));
            // Under the lock, so a failure can take back exactly this item.
            if spawn(Box::new(move || shared.serve(&run))).is_err() {
                state.started -= 1;
                if state.started == 0 {
                    return state.items.pop_back().map_or(Ok(()), Err);
                }
            }
        }
        self.shared.ready.notify_one();
        Ok(())
    }

    /// Items waiting for a worker.
    pub(crate) fn len(&self) -> usize {
        self.shared.lock().items.len()
    }

    /// Takes every item that has not started (the app is closing).
    pub(crate) fn drain(&self) -> Vec<T> {
        self.shared.lock().items.drain(..).collect()
    }

    #[cfg(test)]
    fn alive(&self) -> usize {
        self.shared.lock().started
    }
}

impl<T> Shared<T> {
    fn lock(&self) -> std::sync::MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A worker: takes items until none came for `idle`.
    fn serve(&self, run: &Run<T>) {
        loop {
            let item = {
                let mut state = self.lock();
                loop {
                    if let Some(item) = state.items.pop_front() {
                        break item;
                    }
                    let (next, waited) = self
                        .ready
                        .wait_timeout(state, self.idle)
                        .unwrap_or_else(|e| e.into_inner());
                    state = next;
                    if waited.timed_out() && state.items.is_empty() {
                        state.started -= 1;
                        return;
                    }
                }
            };
            // A panic (a decoder giving up on a hostile file) ends that
            // item, not the worker: `started` keeps counting a live thread.
            // What the item held is dropped while unwinding.
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| run(item)));
        }
    }
}

/// Starts a named worker thread.
pub(crate) fn spawn_thread(work: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("zc-rename-job".into())
        .spawn(work)
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 2 workers, a burst far larger than that: exactly 2 threads are made,
    /// at most 2 items run at once, every item runs, and the queue refuses
    /// once `cap` items wait. A thread per item would make hundreds.
    #[test]
    fn a_burst_runs_on_a_fixed_number_of_threads() {
        const CAP: usize = 2_000;
        let queue = WorkQueue::new(2, CAP, Duration::from_secs(60));
        let threads = Arc::new(AtomicUsize::new(0));
        let spawn = {
            let threads = Arc::clone(&threads);
            move |work: Box<dyn FnOnce() + Send>| {
                threads.fetch_add(1, Ordering::SeqCst);
                spawn_thread(work)
            }
        };
        let (running, peak, done) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        );
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let run: Run<usize> = {
            let (running, peak, done, gate) = (
                Arc::clone(&running),
                Arc::clone(&peak),
                Arc::clone(&done),
                Arc::clone(&gate),
            );
            Arc::new(move |_| {
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                let (open, opened) = &*gate;
                let mut open = open.lock().unwrap();
                while !*open {
                    open = opened.wait(open).unwrap();
                }
                drop(open);
                running.fetch_sub(1, Ordering::SeqCst);
                done.fetch_add(1, Ordering::SeqCst);
            })
        };
        // Two items run and block; then the queue fills up.
        for i in 0..2 {
            assert!(queue.push(i, &run, &spawn).is_ok());
        }
        let started = std::time::Instant::now();
        while running.load(Ordering::SeqCst) < 2 {
            assert!(started.elapsed() < Duration::from_secs(5));
            std::thread::yield_now();
        }
        for i in 0..CAP {
            assert!(queue.push(2 + i, &run, &spawn).is_ok(), "push {i}");
        }
        assert_eq!(queue.push(9_999, &run, &spawn), Err(9_999), "full");

        let (open, opened) = &*gate;
        *open.lock().unwrap() = true;
        opened.notify_all();
        let started = std::time::Instant::now();
        while done.load(Ordering::SeqCst) < CAP + 2 {
            assert!(started.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(threads.load(Ordering::SeqCst), 2);
        assert_eq!(peak.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn idle_workers_end_and_come_back() {
        let queue = WorkQueue::new(3, 10, Duration::from_millis(20));
        let done = Arc::new(AtomicUsize::new(0));
        let run: Run<u8> = {
            let done = Arc::clone(&done);
            Arc::new(move |_| {
                done.fetch_add(1, Ordering::SeqCst);
            })
        };
        queue.push(1, &run, &spawn_thread).unwrap();
        let started = std::time::Instant::now();
        while queue.alive() > 0 {
            assert!(started.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        }
        queue.push(2, &run, &spawn_thread).unwrap();
        while done.load(Ordering::SeqCst) < 2 {
            assert!(started.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A job that panics ends only itself: its worker goes on with the next
    /// items, and the pool still counts the threads that are really alive.
    #[test]
    fn a_panicking_item_does_not_take_a_worker_away() {
        let queue = WorkQueue::new(1, 10, Duration::from_millis(50));
        let done = Arc::new(AtomicUsize::new(0));
        let run: Run<u8> = {
            let done = Arc::clone(&done);
            Arc::new(move |item| {
                if item == 0 {
                    panic!("a decoder gave up");
                }
                done.fetch_add(1, Ordering::SeqCst);
            })
        };
        let threads = Arc::new(AtomicUsize::new(0));
        let spawn = {
            let threads = Arc::clone(&threads);
            move |work: Box<dyn FnOnce() + Send>| {
                threads.fetch_add(1, Ordering::SeqCst);
                spawn_thread(work)
            }
        };
        for item in 0..4 {
            queue.push(item, &run, &spawn).unwrap();
        }
        let started = std::time::Instant::now();
        while done.load(Ordering::SeqCst) < 3 {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "items after the panic did not run"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(threads.load(Ordering::SeqCst), 1);
        // Idle, the worker ends and the count goes back to 0.
        while queue.alive() > 0 {
            assert!(started.elapsed() < Duration::from_secs(5), "count stuck");
            std::thread::sleep(Duration::from_millis(5));
        }
        // And a new burst gets a worker again.
        queue.push(9, &run, &spawn).unwrap();
        while done.load(Ordering::SeqCst) < 4 {
            assert!(started.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn an_item_no_worker_can_take_is_given_back() {
        let queue = WorkQueue::new(2, 10, Duration::from_secs(60));
        let run: Run<u8> = Arc::new(|_| {});
        let refuse = |_: Box<dyn FnOnce() + Send>| Err(std::io::Error::other("no threads"));
        assert_eq!(queue.push(7, &run, &refuse), Err(7));
        assert!(queue.drain().is_empty());
    }

    #[test]
    fn drain_takes_what_has_not_started() {
        let queue = WorkQueue::new(1, 10, Duration::from_secs(60));
        let run: Run<u8> = Arc::new(|_| {});
        // No worker thread is started: the items stay queued.
        let hold = |_: Box<dyn FnOnce() + Send>| Ok(());
        queue.push(1, &run, &hold).unwrap();
        queue.push(2, &run, &hold).unwrap();
        assert_eq!(queue.drain(), [1, 2]);
    }
}
