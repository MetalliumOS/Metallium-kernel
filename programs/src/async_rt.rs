//! The async executor (runtime plan, phase 2): futures for applications, on the same blocking primitive as everything else (`WAIT_WORD`), so an idle application sleeps
//! until a timer is due or something wakes it, and nothing is polled in between.
//!
//! One executor per program, bound to the thread that runs it (`block_on`, or the ability loop through [`run_until_idle`]): futures are polled only there, so they need not
//! be `Send`; *wakers* may be used from any thread. Everything is in this file: a ready queue, a timer list ordered by deadline (ticks, 100 per second), [`spawn`] with a
//! [`JoinHandle`], [`sleep`], [`timeout`] and [`yield_now`].
//!
//! Waking and the sleep: a waker puts its task in the ready queue and raises [`SIGNAL`]; `block_on` sleeps with `WAIT_WORD` on `SIGNAL` while it is 0, so a wake that comes
//! between its last look at the queue and the sleep is never lost. The ability loop sleeps on the program manager's board instead (one address to wait on: the manager's
//! lifecycle changes arrive there); a waker also wakes that address, but a wake from another thread that lands just before the sleep starts is only noticed when the sleep ends,
//! at the latest one tick interval later (`Ability::tick_interval`). Wakes from the executor's own thread (timers, tasks waking each other, `yield_now`) are never late.
//!
//! Not here yet: awaiting an IPC reply or a device (a `call` blocks the thread: use a thread, or wait for the event-source work of the plan's phase 2), and `Send` bounds for
//! multi-threaded executors.
use crate::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use crate::sync::Mutex;
use crate::thread::{wait_word, wake_word, E_TIMEDOUT};
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::Arc;
use alloc::task::Wake;
use alloc::vec::Vec;
use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll, Waker};

/// 1 when a task has been woken since the executor last looked at its queue.
static SIGNAL: AtomicU32 = AtomicU32::new(0);
/// An extra address to wake whenever a task is woken (the ability loop's board word), or 0.
static ALSO: AtomicUsize = AtomicUsize::new(0);
/// How many times a task has been polled since the program started (for tests and for finding busy loops).
static POLLS: AtomicU64 = AtomicU64::new(0);

static READY: Mutex<VecDeque<Arc<Task>>> = Mutex::new(VecDeque::new());
static TIMERS: Mutex<BTreeMap<(u64, u64), Waker>> = Mutex::new(BTreeMap::new());
static TIMER_SEQ: AtomicU64 = AtomicU64::new(0);

struct Task {
    fut: Mutex<Option<Pin<Box<dyn Future<Output = ()>>>>>,
    queued: AtomicBool,
}

// SAFETY: the future inside is only ever touched by the thread that runs the executor (`poll_one`); other threads only hold the `Arc` to put it in the ready queue (atomics and
// the queue's lock). That is the contract of this module: spawn and run on one thread.
unsafe impl Send for Task {}
unsafe impl Sync for Task {}

impl Wake for Task {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }
    fn wake_by_ref(self: &Arc<Self>) {
        if !self.queued.swap(true, Ordering::AcqRel) {
            READY.lock().push_back(self.clone());
        }
        notify();
    }
}

fn notify() {
    SIGNAL.store(1, Ordering::Release);
    wake_word(&SIGNAL, 1);
    let a = ALSO.load(Ordering::Relaxed);
    if a != 0 {
        // SAFETY: `a` is the address of a word of the program manager's board, mapped for the program's whole life (`set_wake_also`); only its address is used by the kernel.
        wake_word(unsafe { &*(a as *const AtomicU32) }, 1);
    }
}

/// Also wake this word whenever a task is woken (the ability loop's: see the module docs). The word must stay mapped.
pub fn set_wake_also(word: &AtomicU32) {
    ALSO.store(word as *const AtomicU32 as usize, Ordering::Relaxed);
}

/// The number of task polls so far.
pub fn polls() -> u64 {
    POLLS.load(Ordering::Relaxed)
}

fn now() -> u64 {
    crate::ticks()
}

/// Start a task. It first runs when the executor does; its output is taken with the handle (await it, or `try_take`). Dropping the handle lets the task run on.
pub fn spawn<F, T>(f: F) -> JoinHandle<T>
where
    F: Future<Output = T> + 'static,
    T: 'static,
{
    let slot: Arc<Mutex<JoinSlot<T>>> = Arc::new(Mutex::new(JoinSlot { value: None, waiter: None }));
    let s2 = slot.clone();
    let task = Arc::new(Task {
        fut: Mutex::new(Some(Box::pin(async move {
            let v = f.await;
            let mut g = s2.lock();
            g.value = Some(v);
            if let Some(w) = g.waiter.take() {
                w.wake();
            }
        }))),
        queued: AtomicBool::new(true),
    });
    READY.lock().push_back(task);
    notify();
    JoinHandle { slot }
}

struct JoinSlot<T> {
    value: Option<T>,
    waiter: Option<Waker>,
}

pub struct JoinHandle<T> {
    slot: Arc<Mutex<JoinSlot<T>>>,
}

impl<T> JoinHandle<T> {
    /// The task's output if it has finished (once).
    pub fn try_take(&self) -> Option<T> {
        self.slot.lock().value.take()
    }
    pub fn is_finished(&self) -> bool {
        self.slot.lock().value.is_some()
    }
}

impl<T> Future for JoinHandle<T> {
    type Output = T;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        let mut g = self.slot.lock();
        match g.value.take() {
            Some(v) => Poll::Ready(v),
            None => {
                g.waiter = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

fn poll_one(task: Arc<Task>) {
    task.queued.store(false, Ordering::Release);
    let mut slot = task.fut.lock();
    let Some(fut) = slot.as_mut() else { return };
    let waker = Waker::from(task.clone());
    let mut cx = Context::from_waker(&waker);
    POLLS.fetch_add(1, Ordering::Relaxed);
    if fut.as_mut().poll(&mut cx).is_ready() {
        *slot = None;
    }
}

/// Wake the tasks whose timers are due; the deadline (in ticks) of the next one, if any.
fn fire_timers() -> Option<u64> {
    let t = now();
    let mut due = Vec::new();
    let next;
    {
        let mut timers = TIMERS.lock();
        while let Some((&(d, s), _)) = timers.iter().next() {
            if d > t {
                break;
            }
            due.push(timers.remove(&(d, s)).unwrap());
        }
        next = timers.keys().next().map(|k| k.0);
    }
    for w in due {
        w.wake();
    }
    next
}

/// Poll every task that is ready until none is (tasks that wake each other or yield are polled again in turn), firing the timers that are due. Returns when the executor has
/// nothing to do until `Some(deadline)` (ticks) or, with `None`, until something wakes a task.
pub fn run_until_idle() -> Option<u64> {
    loop {
        SIGNAL.store(0, Ordering::Release);
        let next = fire_timers();
        // one round: what is queued now (a task that yields is queued again for the next round, after the others)
        let round = READY.lock().len();
        if round == 0 {
            // a wake that came in while the queue was being looked at raised the signal again
            if SIGNAL.load(Ordering::Acquire) != 0 {
                continue;
            }
            return next;
        }
        for _ in 0..round {
            let Some(t) = READY.lock().pop_front() else { break };
            poll_one(t);
        }
    }
}

/// Run `f` to its end on the calling thread, with every spawned task, sleeping while nothing is ready.
pub fn block_on<F, T>(f: F) -> T
where
    F: Future<Output = T> + 'static,
    T: 'static,
{
    let h = spawn(f);
    loop {
        let next = run_until_idle();
        if let Some(v) = h.try_take() {
            return v;
        }
        // sleep while the signal is 0: a wake since `run_until_idle` looked has set it, and then the sleep does not start
        let timeout = next.map_or(0, |d| d.saturating_sub(now()).max(1));
        if wait_word(&SIGNAL, 0, timeout) == E_TIMEDOUT {
            continue;
        }
    }
}

// ---- time ----

/// A future that is ready after `ticks` ticks (100 per second); at least one tick when it is 0 (it yields).
pub fn sleep(ticks: u64) -> Sleep {
    Sleep { deadline: now() + ticks.max(1), registered: None }
}

pub struct Sleep {
    deadline: u64,
    registered: Option<(u64, u64)>,
}

impl Future for Sleep {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if now() >= self.deadline {
            if let Some(k) = self.registered.take() {
                TIMERS.lock().remove(&k);
            }
            return Poll::Ready(());
        }
        let mut timers = TIMERS.lock();
        // (polled again before it is due: keep one entry, with the newest waker)
        let key = match self.registered {
            Some(k) => k,
            None => (self.deadline, TIMER_SEQ.fetch_add(1, Ordering::Relaxed)),
        };
        timers.insert(key, cx.waker().clone());
        drop(timers);
        self.registered = Some(key);
        Poll::Pending
    }
}

impl Drop for Sleep {
    fn drop(&mut self) {
        if let Some(k) = self.registered.take() {
            TIMERS.lock().remove(&k);
        }
    }
}

/// `f`'s output, or `Err(Elapsed)` if it takes longer than `ticks`.
pub fn timeout<F: Future>(ticks: u64, f: F) -> Timeout<F> {
    Timeout { f, timer: sleep(ticks) }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct Elapsed;

pub struct Timeout<F> {
    f: F,
    timer: Sleep,
}

impl<F: Future> Future for Timeout<F> {
    type Output = Result<F::Output, Elapsed>;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        // SAFETY: neither field is moved out of `self`; `f` is only used through this pin, and `timer` is `Unpin`.
        let this = unsafe { self.get_unchecked_mut() };
        // SAFETY: as above, `f` stays where it is.
        if let Poll::Ready(v) = unsafe { Pin::new_unchecked(&mut this.f) }.poll(cx) {
            return Poll::Ready(Ok(v));
        }
        match Pin::new(&mut this.timer).poll(cx) {
            Poll::Ready(()) => Poll::Ready(Err(Elapsed)),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// Give the other tasks a turn: ready again at once, after the tasks that are ready now.
pub fn yield_now() -> YieldNow {
    YieldNow(false)
}

pub struct YieldNow(bool);

impl Future for YieldNow {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            return Poll::Ready(());
        }
        self.0 = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}
