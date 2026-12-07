//! Zero-Tokio native timer queue for `vaelhearth-js`.
//!
//! Uses only Rust standard library primitives (`BinaryHeap`, `HashMap`,
//! `Instant`, `Duration`) so `vaelhearth-js` stays free of Tokio while
//! supporting `vael:concurrency` (`sleep`, `timeout`) and `vael:resilience`
//! delayed retry policies.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::time::{Duration, Instant};

use rquickjs::{Ctx, Exception, Function, Persistent, Result};

/// Maximum number of concurrently active host timers per `QuickJS` runtime.
pub(crate) const MAX_ACTIVE_TIMERS: usize = 4096;

/// Maximum timer ID representable exactly as an IEEE-754 JS safe integer.
const MAX_TIMER_ID: u64 = (1u64 << 53) - 1;

/// Maximum supported timer delay in milliseconds (`2^31 - 1`, matching JS runtimes).
const MAX_DELAY_MS: u64 = 2_147_483_647;

#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
struct TimerDeadline {
    deadline: Instant,
    id: u64,
}

#[derive(Debug)]
struct TimerEntry {
    callback: Persistent<Function<'static>>,
    unref: bool,
}

/// Bounded min-heap timer table storing rooted `QuickJS` callbacks.
///
/// Every `Persistent<Function<'static>>` stored here **must** be cleared via
/// [`TimerQueue::clear`] while its `QuickJS` `Context` is still alive.
#[derive(Debug, Default)]
pub struct TimerQueue {
    callbacks: HashMap<u64, TimerEntry>,
    heap: BinaryHeap<Reverse<TimerDeadline>>,
    next_id: u64,
    refed_count: usize,
}

impl TimerQueue {
    /// Creates an empty timer queue starting IDs at `1`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            callbacks: HashMap::new(),
            heap: BinaryHeap::new(),
            next_id: 1,
            refed_count: 0,
        }
    }

    /// Schedules `callback` to fire after `delay_ms` milliseconds, returning its
    /// monotonic timer ID as a JS safe integer.
    #[allow(clippy::cast_precision_loss)]
    pub(crate) fn schedule<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        delay_ms: f64,
        callback: Function<'js>,
        unref: bool,
    ) -> Result<f64> {
        if !delay_ms.is_finite() || delay_ms < 0.0 || delay_ms > MAX_DELAY_MS as f64 {
            return Err(Exception::throw_range(
                ctx,
                "timer delay must be a finite number between 0 and 2147483647 ms",
            ));
        }
        if self.callbacks.len() >= MAX_ACTIVE_TIMERS {
            return Err(Exception::throw_range(
                ctx,
                "too many active timers (limit 4096)",
            ));
        }
        if self.next_id == 0 {
            self.next_id = 1;
        }
        if self.next_id > MAX_TIMER_ID {
            return Err(Exception::throw_range(ctx, "timer ID space exhausted"));
        }

        let duration = if delay_ms == 0.0 {
            Duration::ZERO
        } else {
            Duration::try_from_secs_f64(delay_ms / 1000.0).unwrap_or(Duration::ZERO)
        };
        let deadline = Instant::now()
            .checked_add(duration)
            .unwrap_or_else(Instant::now);

        let id = self.next_id;
        self.next_id += 1;

        self.callbacks.insert(
            id,
            TimerEntry {
                callback: Persistent::save(ctx, callback),
                unref,
            },
        );
        if !unref {
            self.refed_count += 1;
        }
        self.heap.push(Reverse(TimerDeadline { deadline, id }));

        // Bound tombstone buildup under create/cancel churn.
        if self.heap.len() > self.callbacks.len().saturating_mul(2).max(64) {
            let active = &self.callbacks;
            let retained: Vec<_> = self
                .heap
                .drain()
                .filter(|entry| active.contains_key(&entry.0.id))
                .collect();
            self.heap = BinaryHeap::from(retained);
        }

        Ok(id as f64)
    }

    /// Cancels an active timer by ID. Idempotent for unknown or already-fired IDs.
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    pub(crate) fn cancel(&mut self, id: f64) -> bool {
        if !id.is_finite() || id < 1.0 || id > MAX_TIMER_ID as f64 || id.fract() != 0.0 {
            return false;
        }
        if let Some(entry) = self.callbacks.remove(&(id as u64)) {
            if !entry.unref {
                self.refed_count = self.refed_count.saturating_sub(1);
            }
            true
        } else {
            false
        }
    }

    /// Returns `true` if at least one active refed (non-unrefed) timer remains.
    #[must_use]
    pub(crate) fn has_active_refed(&self) -> bool {
        self.refed_count > 0
    }

    /// Pops stale tombstones from the top of the heap and returns the earliest deadline.
    pub(crate) fn next_deadline(&mut self) -> Option<Instant> {
        while self
            .heap
            .peek()
            .is_some_and(|top| !self.callbacks.contains_key(&top.0.id))
        {
            self.heap.pop();
        }
        self.heap.peek().map(|top| top.0.deadline)
    }

    /// Pops stale tombstones and returns the earliest active timer due at or before `now`.
    pub(crate) fn pop_next_due(&mut self, now: Instant) -> Option<Persistent<Function<'static>>> {
        while let Some(top) = self.heap.peek().copied() {
            if !self.callbacks.contains_key(&top.0.id) {
                self.heap.pop();
                continue;
            }
            if top.0.deadline > now {
                return None;
            }
            self.heap.pop();
            if let Some(entry) = self.callbacks.remove(&top.0.id) {
                if !entry.unref {
                    self.refed_count = self.refed_count.saturating_sub(1);
                }
                return Some(entry.callback);
            }
        }
        None
    }

    /// Drops all rooted callbacks and clears the deadline heap while the `Context` is alive.
    pub(crate) fn clear(&mut self) {
        self.callbacks.clear();
        self.heap.clear();
        self.refed_count = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rquickjs::{Context, Runtime};

    #[test]
    #[allow(clippy::float_cmp)]
    fn equal_deadlines_pop_in_fifo_id_order() {
        let rt = Runtime::new().expect("runtime");
        let ctx = Context::full(&rt).expect("context");
        ctx.with(|ctx| {
            let mut queue = TimerQueue::new();
            let f1: Function<'_> = ctx.eval("() => 1").expect("fn 1");
            let f2: Function<'_> = ctx.eval("() => 2").expect("fn 2");
            let f3: Function<'_> = ctx.eval("() => 3").expect("fn 3");

            let id1 = queue.schedule(&ctx, 0.0, f1, false).expect("schedule 1");
            let id2 = queue.schedule(&ctx, 0.0, f2, false).expect("schedule 2");
            let id3 = queue.schedule(&ctx, 0.0, f3, false).expect("schedule 3");
            assert_eq!((id1, id2, id3), (1.0, 2.0, 3.0));
            assert!(queue.has_active_refed());

            let cutoff = Instant::now() + Duration::from_secs(1);
            let mut values = Vec::new();
            while let Some(cb) = queue.pop_next_due(cutoff) {
                values.push(
                    cb.restore(&ctx)
                        .expect("restore")
                        .call::<_, i32>(())
                        .expect("call"),
                );
            }
            assert_eq!(values, vec![1, 2, 3]);
            assert!(!queue.has_active_refed());
            queue.clear();
        });
    }

    #[test]
    fn cancellation_is_idempotent_and_clears_next_deadline() {
        let rt = Runtime::new().expect("runtime");
        let ctx = Context::full(&rt).expect("context");
        ctx.with(|ctx| {
            let mut queue = TimerQueue::new();
            let f1: Function<'_> = ctx.eval("() => 1").expect("fn 1");
            let f2: Function<'_> = ctx.eval("() => 2").expect("fn 2");

            let id1 = queue
                .schedule(&ctx, 5_000.0, f1, false)
                .expect("schedule 1");
            let id2 = queue.schedule(&ctx, 50.0, f2, true).expect("schedule 2");

            assert!(queue.has_active_refed());
            assert!(queue.cancel(id1));
            assert!(!queue.cancel(id1));
            assert!(!queue.has_active_refed());
            assert!(queue.next_deadline().is_some());
            assert!(queue.cancel(id2));
            assert!(queue.next_deadline().is_none());
            queue.clear();
        });
    }
}
