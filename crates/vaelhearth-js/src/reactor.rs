//! `#![forbid(unsafe_code)]` opt-in Tokio async host reactor for `vaelhearth-js`.
//!
//! Coordinates Tokio multi-threaded tasks (for `vael:db`, `vael:db/migrate`, and
//! async host ops) with `QuickJS` Promise settlement, microtask draining, and
//! [`crate::timers::TimerQueue`] deadlines over a single [`Condvar`]-backed
//! [`CompletionQueue`] — without busy-polling or spawning Tokio threads until
//! the first async Tokio future is scheduled.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use rquickjs::{Array, Ctx, Exception, Function, Persistent, Promise, Result, Value};
use vaelhearth_core::{Diagnostic, DiagnosticCategory};

/// Maximum concurrently pending async Tokio operations per `QuickJS` runtime.
pub(crate) const MAX_IN_FLIGHT_OPS: usize = 4096;

const MAX_OP_ID: u64 = (1u64 << 53) - 1;

type CompletionPayload = Box<dyn std::any::Any + Send>;

type CompletionHandler =
    Box<dyn for<'js> FnOnce(&Ctx<'js>, &Function<'js>, CompletionPayload) -> Result<()>>;

struct CompletionEvent {
    id: u64,
    payload: CompletionPayload,
}

#[derive(Default)]
struct CompletionQueueInner {
    events: VecDeque<CompletionEvent>,
    closed: bool,
}

pub(crate) struct CompletionQueue {
    inner: Mutex<CompletionQueueInner>,
    condvar: Condvar,
}

impl CompletionQueue {
    fn new() -> Self {
        Self {
            inner: Mutex::new(CompletionQueueInner::default()),
            condvar: Condvar::new(),
        }
    }

    fn push(&self, id: u64, payload: CompletionPayload) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.closed {
            return;
        }
        guard.events.push_back(CompletionEvent { id, payload });
        self.condvar.notify_one();
    }

    fn drain_all(&self) -> Vec<CompletionEvent> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.events.drain(..).collect()
    }

    fn wait_until(&self, deadline: Option<Instant>) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !guard.events.is_empty() || guard.closed {
            return;
        }
        if let Some(target) = deadline {
            let now = Instant::now();
            if target > now {
                let wait_for = target.saturating_duration_since(now);
                let (_guard, _) = self
                    .condvar
                    .wait_timeout(guard, wait_for)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        } else {
            guard = self
                .condvar
                .wait(guard)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            drop(guard);
        }
    }

    fn close(&self) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.closed = true;
        guard.events.clear();
        self.condvar.notify_all();
    }
}

struct PendingOp {
    resolve: Persistent<Function<'static>>,
    handle: CompletionHandler,
}

/// Bridges Tokio async futures onto `QuickJS` `Promise`s safely without `unsafe`.
pub struct AsyncReactor {
    provided_handle: Option<tokio::runtime::Handle>,
    owned_runtime: std::cell::RefCell<Option<tokio::runtime::Runtime>>,
    queue: Arc<CompletionQueue>,
    pending: std::cell::RefCell<HashMap<u64, PendingOp>>,
    next_id: std::cell::Cell<u64>,
}

impl AsyncReactor {
    /// Creates an [`AsyncReactor`], optionally borrowing an existing Tokio runtime [`Handle`].
    #[must_use]
    pub fn new(provided_handle: Option<tokio::runtime::Handle>) -> Self {
        Self {
            provided_handle,
            owned_runtime: std::cell::RefCell::new(None),
            queue: Arc::new(CompletionQueue::new()),
            pending: std::cell::RefCell::new(HashMap::new()),
            next_id: std::cell::Cell::new(1),
        }
    }

    /// Returns a Tokio [`Handle`], reusing the embedder/ambient runtime or lazily
    /// creating a dedicated 2-thread Tokio runtime on first async DB use.
    pub(crate) fn tokio_handle(&self) -> std::result::Result<tokio::runtime::Handle, String> {
        if let Some(handle) = &self.provided_handle {
            return Ok(handle.clone());
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            return Ok(handle);
        }
        let mut slot = self.owned_runtime.borrow_mut();
        if let Some(rt) = slot.as_ref() {
            return Ok(rt.handle().clone());
        }
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("vaelhearth-js-reactor")
            .enable_all()
            .build()
            .map_err(|e| format!("failed to start Tokio async reactor: {e}"))?;
        let handle = rt.handle().clone();
        *slot = Some(rt);
        Ok(handle)
    }

    /// Drains all completed Tokio futures and settles their `QuickJS` promises.
    pub(crate) fn drain_ready(&self, ctx: &Ctx<'_>) -> std::result::Result<usize, Diagnostic> {
        let ready = self.queue.drain_all();
        let count = ready.len();
        for CompletionEvent { id, payload } in ready {
            let Some(op) = self.pending.borrow_mut().remove(&id) else {
                continue;
            };
            let resolve = op.resolve.restore(ctx).map_err(|e| {
                Diagnostic::new(
                    DiagnosticCategory::Runtime,
                    "VH608",
                    format!("failed to restore JS Promise resolve callback: {e}"),
                )
            })?;
            (op.handle)(ctx, &resolve, payload).map_err(|e| {
                Diagnostic::new(
                    DiagnosticCategory::Runtime,
                    "VH608",
                    format!("failed to settle JS Promise: {e}"),
                )
            })?;
        }
        Ok(count)
    }

    /// Returns whether any Tokio async host operations are still awaiting completion.
    #[must_use]
    pub fn has_pending(&self) -> bool {
        !self.pending.borrow().is_empty()
    }

    /// Blocks efficiently until either a completion arrives or `deadline` passes.
    pub(crate) fn wait_until(&self, deadline: Option<Instant>) {
        self.queue.wait_until(deadline);
    }

    /// Spawns `fut` onto Tokio and returns a `QuickJS` `Promise` whose value is converted
    /// via `convert` on the JS thread during settlement.
    pub(crate) fn spawn_db_op<'js, T, Fut, C>(
        &self,
        ctx: &Ctx<'js>,
        fut_fn: impl FnOnce(tokio::runtime::Handle) -> Fut,
        convert: C,
    ) -> Result<Value<'js>>
    where
        Fut: std::future::Future<Output = T> + Send + 'static,
        T: Send + 'static,
        C: for<'a> FnOnce(&Ctx<'a>, T) -> Result<Value<'a>> + 'static,
    {
        if self.pending.borrow().len() >= MAX_IN_FLIGHT_OPS {
            return Err(Exception::throw_range(
                ctx,
                "too many concurrent async host operations (limit 4096)",
            ));
        }
        let id = self.next_id.get();
        if id > MAX_OP_ID {
            return Err(Exception::throw_range(ctx, "async op ID space exhausted"));
        }
        self.next_id.set(id + 1);

        let handle = match self.tokio_handle() {
            Ok(h) => h,
            Err(msg) => return Err(Exception::throw_message(ctx, &msg)),
        };

        let (promise, resolve, _reject) = create_promise_triple(ctx)?;
        let settler: CompletionHandler = Box::new(move |ctx, resolve, raw_payload| {
            let Ok(typed) = raw_payload.downcast::<T>() else {
                return Err(Exception::throw_message(
                    ctx,
                    "async host payload type mismatch",
                ));
            };
            let js_val = convert(ctx, *typed)?;
            let _: Value<'_> = resolve.call((js_val,))?;
            Ok(())
        });
        self.pending.borrow_mut().insert(
            id,
            PendingOp {
                resolve: Persistent::save(ctx, resolve),
                handle: settler,
            },
        );

        let fut = fut_fn(handle.clone());
        let queue = Arc::clone(&self.queue);
        drop(handle.spawn(async move {
            let out = fut.await;
            queue.push(id, Box::new(out));
        }));
        Ok(promise.into_value())
    }

    /// Closes the queue and releases all rooted `Persistent<Function>` handles before `Context` drop.
    pub(crate) fn clear(&self) {
        self.queue.close();
        self.pending.borrow_mut().clear();
        if let Some(rt) = self.owned_runtime.borrow_mut().take() {
            rt.shutdown_background();
        }
    }
}

/// Returns an immediately resolved `QuickJS` `Promise` without `unsafe`.
pub(crate) fn resolved_promise<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Value<'js>> {
    let (promise, resolve, _) = create_promise_triple(ctx)?;
    let _: Value<'_> = resolve.call((value,))?;
    Ok(promise.into_value())
}

/// Safely creates a JS `[Promise, resolve, reject]` triple without `unsafe`.
pub(crate) fn create_promise_triple<'js>(
    ctx: &Ctx<'js>,
) -> Result<(Promise<'js>, Function<'js>, Function<'js>)> {
    let factory: Function<'js> = ctx.eval(
        r"(function() {
            let res;
            let rej;
            const p = new Promise(function(resolve, reject) {
                res = resolve;
                rej = reject;
            });
            return [p, res, rej];
        })",
    )?;
    let triple: Array<'js> = factory.call(())?;
    let promise_val: Value<'js> = triple.get(0)?;
    let resolve: Function<'js> = triple.get(1)?;
    let reject: Function<'js> = triple.get(2)?;
    let promise = promise_val.into_promise().ok_or_else(|| {
        Exception::throw_internal(ctx, "Promise constructor did not return Promise")
    })?;
    Ok((promise, resolve, reject))
}
