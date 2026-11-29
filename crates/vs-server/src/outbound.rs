//! Bounded per-connection outbound queues with snapshot coalescing.
//!
//! Every connection owns one queue. Reliable traffic (spawns, despawns,
//! inventory, chat, chunks) is queued in order. Position snapshots are
//! coalescible: if the newest snapshot has not been written yet it is replaced
//! by the next one. A slow connection therefore falls behind on *state*, never
//! on correctness, and cannot grow memory without bound.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::Notify;

/// A prepared outbound item. `Frame` always contains a complete wire frame
/// (4-byte length header included).
#[derive(Clone)]
pub enum Outbound {
    /// Reliable, ordered frame.
    Frame(Arc<[u8]>),
    /// Position snapshot frame. Consecutive snapshots may be coalesced.
    Snapshot(Arc<[u8]>),
}

impl Outbound {
    fn len(&self) -> usize {
        match self {
            Outbound::Frame(frame) | Outbound::Snapshot(frame) => frame.len(),
        }
    }
}

struct QueueInner {
    items: VecDeque<Outbound>,
    bytes: usize,
    closed: bool,
}

pub struct OutboundQueue {
    inner: Mutex<QueueInner>,
    notify: Notify,
    max_bytes: usize,
    closed: AtomicBool,
    overflowed: AtomicBool,
    dropped_snapshots: AtomicU64,
    high_water_bytes: AtomicU64,
}

impl OutboundQueue {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            inner: Mutex::new(QueueInner {
                items: VecDeque::new(),
                bytes: 0,
                closed: false,
            }),
            notify: Notify::new(),
            max_bytes: max_bytes.max(64 * 1024),
            closed: AtomicBool::new(false),
            overflowed: AtomicBool::new(false),
            dropped_snapshots: AtomicU64::new(0),
            high_water_bytes: AtomicU64::new(0),
        }
    }

    /// Queue reliable traffic. Returns `false` when the connection must be
    /// dropped because the peer is too slow or the queue is closed.
    pub fn push(&self, item: Outbound) -> bool {
        let mut inner = self.inner.lock().expect("outbound queue poisoned");
        if inner.closed {
            return false;
        }
        let item_len = item.len();
        if inner.bytes + item_len > self.max_bytes {
            inner.closed = true;
            self.closed.store(true, Ordering::Release);
            self.overflowed.store(true, Ordering::Release);
            self.notify.notify_one();
            return false;
        }
        inner.items.push_back(item);
        inner.bytes += item_len;
        let bytes = inner.bytes;
        drop(inner);
        self.high_water_bytes
            .fetch_max(bytes as u64, Ordering::Relaxed);
        self.notify.notify_one();
        true
    }

    /// Queue a position snapshot. Replaces a still-queued snapshot instead of
    /// growing the queue; drops the snapshot when the queue is congested.
    pub fn push_snapshot(&self, frame: Arc<[u8]>) -> bool {
        let mut inner = self.inner.lock().expect("outbound queue poisoned");
        if inner.closed {
            return false;
        }
        let item = Outbound::Snapshot(frame);
        if let Some(Outbound::Snapshot(last)) = inner.items.back_mut() {
            let old = last.len();
            let new = item.len();
            *last = match item {
                Outbound::Snapshot(frame) => frame,
                _ => unreachable!(),
            };
            inner.bytes = inner.bytes.saturating_sub(old) + new;
            let bytes = inner.bytes;
            drop(inner);
            self.high_water_bytes
                .fetch_max(bytes as u64, Ordering::Relaxed);
            self.notify.notify_one();
            return true;
        }
        if inner.bytes + item.len() > self.max_bytes {
            drop(inner);
            self.dropped_snapshots.fetch_add(1, Ordering::Relaxed);
            return true;
        }
        inner.bytes += item.len();
        inner.items.push_back(item);
        let bytes = inner.bytes;
        drop(inner);
        self.high_water_bytes
            .fetch_max(bytes as u64, Ordering::Relaxed);
        self.notify.notify_one();
        true
    }

    pub fn close(&self) {
        self.inner.lock().expect("outbound queue poisoned").closed = true;
        self.closed.store(true, Ordering::Release);
        self.notify.notify_one();
    }

    #[allow(dead_code)]
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// True when a reliable send was rejected because the peer fell too far
    /// behind and the queue hit `max_bytes`.
    pub fn overflowed(&self) -> bool {
        self.overflowed.load(Ordering::Acquire)
    }

    pub fn dropped_snapshots(&self) -> u64 {
        self.dropped_snapshots.load(Ordering::Relaxed)
    }

    pub fn queued_bytes(&self) -> usize {
        self.inner.lock().expect("outbound queue poisoned").bytes
    }

    #[allow(dead_code)]
    pub fn queued_items(&self) -> usize {
        self.inner
            .lock()
            .expect("outbound queue poisoned")
            .items
            .len()
    }

    pub fn high_water_bytes(&self) -> u64 {
        self.high_water_bytes.load(Ordering::Relaxed)
    }

    /// Wait for queued work and return one batch. The writer drains everything
    /// currently available (bounded by `max_items`/`max_bytes`) so a burst of
    /// small frames becomes a single socket write.
    pub async fn next_batch(&self, max_items: usize, max_bytes: usize) -> Option<Vec<Outbound>> {
        loop {
            {
                let mut inner = self.inner.lock().expect("outbound queue poisoned");
                if !inner.items.is_empty() {
                    let mut batch = Vec::new();
                    let mut bytes = 0;
                    while let Some(front) = inner.items.front() {
                        if !batch.is_empty()
                            && (batch.len() >= max_items || bytes + front.len() > max_bytes)
                        {
                            break;
                        }
                        let item = inner.items.pop_front().expect("front exists");
                        bytes += item.len();
                        inner.bytes = inner.bytes.saturating_sub(item.len());
                        batch.push(item);
                    }
                    return Some(batch);
                }
                if inner.closed {
                    return None;
                }
            }
            self.notify.notified().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(byte: u8, len: usize) -> Arc<[u8]> {
        vec![byte; len].into()
    }

    #[tokio::test]
    async fn snapshots_replace_each_other() {
        let queue = OutboundQueue::new(1 << 20);
        assert!(queue.push_snapshot(frame(1, 10)));
        assert!(queue.push_snapshot(frame(2, 10)));
        let batch = queue.next_batch(32, 1 << 20).await.unwrap();
        assert_eq!(batch.len(), 1);
        match &batch[0] {
            Outbound::Snapshot(frame) => assert_eq!(frame[0], 2),
            _ => panic!("expected snapshot"),
        }
    }

    #[tokio::test]
    async fn reliable_frames_keep_order_and_are_not_coalesced() {
        let queue = OutboundQueue::new(1 << 20);
        assert!(queue.push(Outbound::Frame(frame(1, 4))));
        assert!(queue.push_snapshot(frame(2, 4)));
        assert!(queue.push(Outbound::Frame(frame(3, 4))));
        let batch = queue.next_batch(32, 1 << 20).await.unwrap();
        assert_eq!(batch.len(), 3);
    }

    #[tokio::test]
    async fn slow_peer_closes_reliable_queue() {
        let queue = OutboundQueue::new(64 * 1024);
        let mut accepted = 0;
        while queue.push(Outbound::Frame(frame(1, 8 * 1024))) {
            accepted += 1;
            assert!(accepted < 100);
        }
        assert!(accepted > 0);
        assert!(queue.is_closed());
    }

    #[tokio::test]
    async fn congested_snapshot_is_dropped_without_closing() {
        let queue = OutboundQueue::new(64 * 1024);
        assert!(queue.push(Outbound::Frame(frame(1, 60 * 1024))));
        assert!(queue.push_snapshot(frame(2, 8 * 1024)));
        assert_eq!(queue.dropped_snapshots(), 1);
        assert!(!queue.is_closed());
    }
}
