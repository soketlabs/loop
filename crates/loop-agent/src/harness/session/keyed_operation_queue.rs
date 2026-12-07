//! Per-key serial operation queue with a global concurrency limit.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Weak};

use parking_lot::Mutex as SyncMutex;
use tokio::sync::{Mutex, RwLock, Semaphore};

/// Serializes operations per key while allowing concurrent operations on different keys.
pub struct KeyedOperationQueue {
    semaphore: Arc<Semaphore>,
    barrier: RwLock<()>,
    keys: SyncMutex<HashMap<String, Weak<Mutex<()>>>>,
}

struct KeyCleanup<'a> {
    keys: &'a SyncMutex<HashMap<String, Weak<Mutex<()>>>>,
    key: String,
}

impl Drop for KeyCleanup<'_> {
    fn drop(&mut self) {
        let mut keys = self.keys.lock();
        if keys.get(&self.key).is_some_and(|w| w.strong_count() == 0) {
            keys.remove(&self.key);
        }
    }
}

impl KeyedOperationQueue {
    /// Create a queue with at most `max_concurrent` operations running at once.
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(max_concurrent)),
            barrier: RwLock::new(()),
            keys: SyncMutex::new(HashMap::new()),
        }
    }

    fn key_mutex(&self, key: &str) -> Arc<Mutex<()>> {
        let mut keys = self.keys.lock();
        if let Some(existing) = keys.get(key).and_then(Weak::upgrade) {
            return existing;
        }
        let created = Arc::new(Mutex::new(()));
        keys.insert(key.to_owned(), Arc::downgrade(&created));
        created
    }

    /// Enqueue an operation for `key`, waiting for prior operations on the same key.
    pub async fn enqueue<F, Fut, T>(&self, key: String, f: F) -> T
    where
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = T> + Send,
        T: Send,
    {
        let _barrier = self.barrier.read().await;
        // Declared before `_key_guard` so the guard (or a cancelled lock future)
        // drops its `Arc` before `KeyCleanup` checks `strong_count() == 0`.
        let _cleanup = KeyCleanup {
            keys: &self.keys,
            key: key.clone(),
        };
        let _key_guard = self.key_mutex(&key).lock_owned().await;
        let _permit = self
            .semaphore
            .acquire()
            .await
            .expect("invariant: keyed operation semaphore is never closed");
        f().await
    }

    /// Run `f` after all in-flight keyed operations complete.
    pub async fn enqueue_barrier<F, Fut, T>(&self, f: F) -> T
    where
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = T> + Send,
        T: Send,
    {
        let _barrier = self.barrier.write().await;
        let _permit = self
            .semaphore
            .acquire()
            .await
            .expect("invariant: keyed operation semaphore is never closed");
        f().await
    }

    /// Wait until all queued operations finish.
    #[allow(dead_code)]
    pub async fn drain(&self) {
        self.enqueue_barrier(|| async {}).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::{Barrier, Notify};

    #[tokio::test]
    async fn serializes_same_key() {
        let queue = Arc::new(KeyedOperationQueue::new(4));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));
        let events = Arc::new(Mutex::new(Vec::new()));

        let mut handles = Vec::new();
        for i in 0..8usize {
            let queue = Arc::clone(&queue);
            let in_flight = Arc::clone(&in_flight);
            let max_in_flight = Arc::clone(&max_in_flight);
            let events = Arc::clone(&events);
            handles.push(tokio::spawn(async move {
                queue
                    .enqueue("a".into(), || async move {
                        let current = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                        max_in_flight.fetch_max(current, Ordering::SeqCst);
                        events.lock().await.push(("start", i));
                        tokio::task::yield_now().await;
                        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                        events.lock().await.push(("end", i));
                        in_flight.fetch_sub(1, Ordering::SeqCst);
                    })
                    .await
            }));
        }
        for handle in handles {
            handle.await.unwrap();
        }
        assert_eq!(max_in_flight.load(Ordering::SeqCst), 1);
        let events = events.lock().await;
        for [start, end] in events.as_chunks::<2>().0 {
            assert_eq!(start.0, "start");
            assert_eq!(end.0, "end");
            assert_eq!(start.1, end.1);
        }
        assert!(queue.keys.lock().is_empty());
    }

    #[tokio::test]
    async fn runs_different_keys_concurrently() {
        let queue = Arc::new(KeyedOperationQueue::new(2));
        let sync = Arc::new(Barrier::new(2));

        let q1 = Arc::clone(&queue);
        let s1 = Arc::clone(&sync);
        let h1 = tokio::spawn(async move {
            q1.enqueue("a".into(), || async move {
                s1.wait().await;
            })
            .await
        });

        let q2 = Arc::clone(&queue);
        let s2 = Arc::clone(&sync);
        let h2 = tokio::spawn(async move {
            q2.enqueue("b".into(), || async move {
                s2.wait().await;
            })
            .await
        });

        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            h1.await.unwrap();
            h2.await.unwrap();
        })
        .await
        .expect("different keys should run concurrently");
        assert!(queue.keys.lock().is_empty());
    }

    #[tokio::test]
    async fn barrier_waits_for_in_flight_and_blocks_following_ops() {
        let queue = Arc::new(KeyedOperationQueue::new(4));
        let started = Arc::new(Notify::new());
        let release_first = Arc::new(Notify::new());
        let barrier_started = Arc::new(Notify::new());
        let release_barrier = Arc::new(Notify::new());
        let log = Arc::new(Mutex::new(Vec::new()));

        let h1 = {
            let queue = Arc::clone(&queue);
            let started = Arc::clone(&started);
            let release_first = Arc::clone(&release_first);
            let log = Arc::clone(&log);
            tokio::spawn(async move {
                queue
                    .enqueue("a".into(), || async move {
                        log.lock().await.push("first-start");
                        started.notify_one();
                        release_first.notified().await;
                        log.lock().await.push("first-end");
                    })
                    .await
            })
        };
        started.notified().await;

        let hb = {
            let queue = Arc::clone(&queue);
            let barrier_started = Arc::clone(&barrier_started);
            let release_barrier = Arc::clone(&release_barrier);
            let log = Arc::clone(&log);
            tokio::spawn(async move {
                queue
                    .enqueue_barrier(|| async move {
                        log.lock().await.push("barrier-start");
                        barrier_started.notify_one();
                        release_barrier.notified().await;
                        log.lock().await.push("barrier-end");
                    })
                    .await
            })
        };
        tokio::task::yield_now().await;

        let h2 = {
            let queue = Arc::clone(&queue);
            let log = Arc::clone(&log);
            tokio::spawn(async move {
                queue
                    .enqueue("b".into(), || async move {
                        log.lock().await.push("after-barrier");
                    })
                    .await
            })
        };
        tokio::task::yield_now().await;

        // Barrier must wait for `h1`.
        assert_eq!(*log.lock().await, vec!["first-start"]);
        release_first.notify_one();
        barrier_started.notified().await;

        // `h2` must wait for the barrier to finish.
        tokio::task::yield_now().await;
        assert_eq!(
            *log.lock().await,
            vec!["first-start", "first-end", "barrier-start"]
        );
        release_barrier.notify_one();

        h1.await.unwrap();
        hb.await.unwrap();
        h2.await.unwrap();
        assert_eq!(
            *log.lock().await,
            vec![
                "first-start",
                "first-end",
                "barrier-start",
                "barrier-end",
                "after-barrier",
            ]
        );
    }

    #[tokio::test]
    async fn cancelled_waiter_does_not_break_serialization_or_leak_keys() {
        let queue = Arc::new(KeyedOperationQueue::new(4));
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let third_ran = Arc::new(AtomicUsize::new(0));

        let h1 = {
            let queue = Arc::clone(&queue);
            let started = Arc::clone(&started);
            let release = Arc::clone(&release);
            tokio::spawn(async move {
                queue
                    .enqueue("k".into(), || async move {
                        started.notify_one();
                        release.notified().await;
                    })
                    .await
            })
        };
        started.notified().await;

        let h2 = {
            let queue = Arc::clone(&queue);
            tokio::spawn(async move {
                queue.enqueue("k".into(), || async {}).await;
            })
        };
        tokio::task::yield_now().await;

        let h3 = {
            let queue = Arc::clone(&queue);
            let third_ran = Arc::clone(&third_ran);
            tokio::spawn(async move {
                queue
                    .enqueue("k".into(), || async move {
                        third_ran.store(1, Ordering::SeqCst);
                    })
                    .await
            })
        };
        tokio::task::yield_now().await;

        // Abort the middle waiter while `h1` is still running.
        h2.abort();
        let _ = h2.await;
        tokio::task::yield_now().await;
        assert_eq!(
            third_ran.load(Ordering::SeqCst),
            0,
            "third waiter must not run while first op is still in flight"
        );

        release.notify_one();
        h1.await.unwrap();
        h3.await.unwrap();
        assert_eq!(third_ran.load(Ordering::SeqCst), 1);
        assert!(queue.keys.lock().is_empty());
    }
}
