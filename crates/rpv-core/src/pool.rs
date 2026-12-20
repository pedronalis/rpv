#![forbid(unsafe_code)]
//! Persistent bounded worker pool for software video decoders.
//!
//! Replaces per-frame and per-row `std::thread::spawn` / `std::thread::scope` calls with a
//! reusable pool capped at [`MAX_POOL_WORKERS`] threads, catching worker panics cleanly instead of
//! unwinding across decoder boundaries.

use std::collections::VecDeque;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

/// Default ceiling decoders apply to their own thread counts.
pub const MAX_WORKERS: usize = 8;

/// Hard ceiling on persistent worker threads per pool.
pub const MAX_POOL_WORKERS: usize = 16;

type Task = Box<dyn FnOnce() + Send + 'static>;

struct Queue {
    tasks: VecDeque<Task>,
    target: usize,
    closed: bool,
}

struct TaskSlot<T> {
    done: AtomicBool,
    state: Mutex<Option<Result<T, String>>>,
    cv: Condvar,
}

impl<T> TaskSlot<T> {
    fn complete(&self, result: Result<T, String>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.is_none() {
            *state = Some(result);
            self.done.store(true, Ordering::Release);
            self.cv.notify_all();
        }
    }
}

struct TaskGuard<T>(Option<Arc<TaskSlot<T>>>);

impl<T> TaskGuard<T> {
    fn finish(mut self, result: Result<T, String>) {
        if let Some(slot) = self.0.take() {
            slot.complete(result);
        }
    }
}

impl<T> Drop for TaskGuard<T> {
    fn drop(&mut self) {
        if let Some(slot) = self.0.take() {
            slot.complete(Err("worker pool stopped before task completed".into()));
        }
    }
}

/// Completion handle returned by [`WorkerPool::submit`].
pub struct TaskHandle<T> {
    slot: Arc<TaskSlot<T>>,
}

impl<T> TaskHandle<T> {
    /// Non-blocking check whether the submitted closure has finished.
    pub fn is_finished(&self) -> bool {
        self.slot.done.load(Ordering::Acquire)
    }

    /// Blocks until the submitted closure completes and returns its value, or an error string if
    /// the worker panicked or the pool shut down before executing it.
    pub fn join(self) -> Result<T, String> {
        let mut state = self.slot.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(res) = state.take() {
                return res;
            }
            state = self.slot.cv.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// Reusable fixed/resizable thread pool with panic isolation and deterministic `Drop` join.
pub struct WorkerPool {
    name: String,
    shared: Arc<(Mutex<Queue>, Condvar)>,
    workers: Vec<JoinHandle<()>>,
}

impl WorkerPool {
    /// Creates a new pool with `count.clamp(1, MAX_POOL_WORKERS)` persistent worker threads.
    pub fn new(name: impl Into<String>, count: usize) -> io::Result<Self> {
        let count = count.clamp(1, MAX_POOL_WORKERS);
        let name = name.into();
        let shared = Arc::new((
            Mutex::new(Queue {
                tasks: VecDeque::new(),
                target: count,
                closed: false,
            }),
            Condvar::new(),
        ));
        let mut pool = Self {
            name,
            shared,
            workers: Vec::with_capacity(count),
        };
        // `Drop` shuts down and joins any workers spawned before the failure.
        pool.spawn_range(0..count)?;
        Ok(pool)
    }

    /// Number of live worker threads in the pool (`1..=MAX_POOL_WORKERS`).
    pub fn len(&self) -> usize {
        self.workers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.workers.is_empty()
    }

    /// Resizes the pool to `count.clamp(1, MAX_POOL_WORKERS)` workers.
    /// Growing spawns only the delta; shrinking signals and joins only the excess workers.
    /// On spawn failure the existing workers remain intact and usable.
    pub fn resize(&mut self, count: usize) -> io::Result<()> {
        let target = count.clamp(1, MAX_POOL_WORKERS);
        let current = self.workers.len();
        if target == current {
            return Ok(());
        }
        if target > current {
            {
                let mut q = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
                q.target = target;
            }
            if let Err(err) = self.spawn_range(current..target) {
                let extra = {
                    let mut q = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
                    q.target = current;
                    self.shared.1.notify_all();
                    self.workers.split_off(current)
                };
                for h in extra {
                    let _ = h.join();
                }
                return Err(err);
            }
            return Ok(());
        }
        let retired = {
            let mut q = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            q.target = target;
            self.shared.1.notify_all();
            self.workers.split_off(target)
        };
        for h in retired {
            let _ = h.join();
        }
        Ok(())
    }

    /// Submits a task to the pool. Panics inside `f` are caught and returned as `Err(String)`
    /// without killing the worker thread.
    pub fn submit<T: Send + 'static>(
        &self,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> TaskHandle<T> {
        let slot = Arc::new(TaskSlot {
            done: AtomicBool::new(false),
            state: Mutex::new(None),
            cv: Condvar::new(),
        });
        let guard = TaskGuard(Some(Arc::clone(&slot)));
        let task: Task = Box::new(move || {
            let result = catch_unwind(AssertUnwindSafe(f)).map_err(panic_message);
            guard.finish(result);
        });
        {
            let mut q = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            if q.closed {
                return TaskHandle { slot };
            }
            q.tasks.push_back(task);
        }
        self.shared.1.notify_one();
        TaskHandle { slot }
    }

    fn spawn_range(&mut self, range: std::ops::Range<usize>) -> io::Result<()> {
        for id in range {
            let shared = Arc::clone(&self.shared);
            let handle = thread::Builder::new()
                .name(format!("{}-{id}", self.name))
                .spawn(move || worker_loop(id, shared))?;
            self.workers.push(handle);
        }
        Ok(())
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        {
            let mut q = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            q.closed = true;
            q.target = 0;
            q.tasks.clear();
        }
        self.shared.1.notify_all();
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

fn worker_loop(id: usize, shared: Arc<(Mutex<Queue>, Condvar)>) {
    let (lock, cv) = &*shared;
    loop {
        let task = {
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if q.closed || id >= q.target {
                    return;
                }
                if let Some(task) = q.tasks.pop_front() {
                    break task;
                }
                q = cv.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };
        task();
    }
}

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        format!("worker panicked: {s}")
    } else if let Some(s) = payload.downcast_ref::<String>() {
        format!("worker panicked: {s}")
    } else {
        "worker panicked".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executes_tasks_resizes_and_joins_cleanly_on_drop() {
        let mut pool = WorkerPool::new("test-pool", 4).unwrap();
        assert_eq!(pool.len(), 4);
        let handles: Vec<_> = (0..32).map(|i| pool.submit(move || i * i)).collect();
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let expected: Vec<_> = (0..32).map(|i| i * i).collect();
        assert_eq!(results, expected);

        pool.resize(8).unwrap();
        assert_eq!(pool.len(), 8);
        pool.resize(2).unwrap();
        assert_eq!(pool.len(), 2);
        pool.resize(32).unwrap();
        assert_eq!(pool.len(), MAX_POOL_WORKERS);

        let h = pool.submit(|| 42usize);
        assert_eq!(h.join().unwrap(), 42);
        drop(pool);
    }

    #[test]
    fn worker_panic_returns_err_and_pool_stays_healthy() {
        let pool = WorkerPool::new("panic-pool", 2).unwrap();
        let bad = pool.submit(|| -> usize { panic!("boom") });
        let err = bad.join().unwrap_err();
        assert!(err.contains("boom"), "unexpected panic error: {err}");
        // Both worker threads must remain alive after catching a panic.
        let handles: Vec<_> = (0..10).map(|i| pool.submit(move || i + 1)).collect();
        for (i, h) in handles.into_iter().enumerate() {
            assert_eq!(h.join().unwrap(), i + 1);
        }
    }

    #[test]
    fn drop_cancels_queued_tasks_without_deadlock() {
        let pool = WorkerPool::new("drop-pool", 1).unwrap();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let g2 = Arc::clone(&gate);
        let first = pool.submit(move || {
            let mut started = g2.0.lock().unwrap();
            *started = true;
            g2.1.notify_one();
            drop(started);
            thread::sleep(std::time::Duration::from_millis(10));
            1usize
        });
        {
            let mut started = gate.0.lock().unwrap();
            while !*started {
                started = gate.1.wait(started).unwrap();
            }
        }
        let queued = pool.submit(|| 2usize);
        drop(pool);
        assert_eq!(first.join().unwrap(), 1);
        // Queued task was cancelled on drop and must not hang.
        assert!(queued.join().is_err());
    }

    #[test]
    fn repeated_batches_keep_os_thread_count_constant() {
        use std::collections::HashSet;
        let pool = WorkerPool::new("const-threads", 4).unwrap();
        let mut seen: HashSet<thread::ThreadId> = HashSet::new();
        for _ in 0..25 {
            let handles: Vec<_> = (0..16)
                .map(|_| pool.submit(|| thread::current().id()))
                .collect();
            for h in handles {
                seen.insert(h.join().unwrap());
            }
        }
        // Pool reuses only its fixed 4 worker OS threads across all 400 tasks (works
        // deterministically even when Cargo runs sibling tests concurrently in the same process).
        assert!(
            !seen.is_empty() && seen.len() <= 4,
            "expected at most 4 distinct worker threads, observed {}",
            seen.len()
        );
    }
}
