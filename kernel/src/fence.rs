//! Fences: a counter one task raises and others wait on (docs/DRIVER-PLAN.md, stage 7).
//!
//! A fence is a 64-bit value that only goes up. `FENCE_SIGNAL(slot, v)` raises it to at least `v` and wakes every task that waits for a value it has now
//! reached; `FENCE_WAIT(slot, target, timeout)` returns at once if the value is already `target` or more, else sleeps until it is (or until `timeout`
//! ticks have passed, 0 = no limit); `FENCE_POLL(slot)` reads the value. A frame, a request or a command in flight gets a number, and "number n is done"
//! is `value >= n`: the waiter needs no list of what finished, and a signal that comes before the wait is never lost.
//!
//! What a fence adds to a shared word and `WAIT_WORD` is that the kernel keeps the right to raise it: the capability has *signal* (`R_SEND`) and *wait*
//! (`R_RECV`) rights apart, so the task that shows a frame can hand the program a capability that only waits. A program cannot forge "shown".
//!
//! A fence is made from a `Factory` capability (`FENCE_CREATE`) and exists as long as the capability it was made under (a copy given away is a
//! child of it): when that is revoked, or its program ends, the fence is destroyed and everyone waiting for it is told (`E_DEAD`). Waiting uses the
//! same sleeping state as `WAIT_WORD` (a key no word address can have), so timeouts, kills and the scheduler need nothing new.
#![forbid(unsafe_code)]
use crate::cap::NodeSet;
use crate::sched;
use crate::sync::R_WORDS;
use crate::syscall::E_DEAD;
use crate::task::{self, frame, State};
use crate::thread::{Wait, KEY, NEXT_TICKET, TABLE, TICKET};
use core::sync::atomic::{AtomicU16, AtomicU64, Ordering};

/// Fences the machine has, and how many one program may own.
pub const MAX_FENCES: usize = 64;
pub const MAX_OWNED: usize = 8;
const NONE: u16 = u16::MAX;

/// The node of the capability each fence was made under (`NONE`: the slot is free), and the program that made it. Changed only under `thread::TABLE`.
static NODE: [AtomicU16; MAX_FENCES] = [const { AtomicU16::new(NONE) }; MAX_FENCES];
static OWNER: [AtomicU16; MAX_FENCES] = [const { AtomicU16::new(0) }; MAX_FENCES];
static VALUE: [AtomicU64; MAX_FENCES] = [const { AtomicU64::new(0) }; MAX_FENCES];
/// The value each sleeping task waits for.
static TARGET: crate::table::Table<AtomicU64> = crate::table::Table::new();

/// Carve the per-task table (`n` tasks); called from `thread::init_tables`.
pub fn init_tables(n: usize) {
    TARGET.init(n, |_| const { AtomicU64::new(0) });
}

/// What a task sleeps on for fence `f`: odd, so that it is a "shared" key (any program may be woken), and above every physical address.
fn key(f: usize) -> usize {
    (1 << 60) | (f << 1) | 1
}

/// Take a free fence for the program `asp`, owned by capability node `node`, starting at `initial`. None: the program has `MAX_OWNED` or none is free.
pub fn create(asp: usize, node: u16, initial: u64) -> Option<u16> {
    let _table = TABLE.lock(R_WORDS);
    let owned = (0..MAX_FENCES).filter(|&f| NODE[f].load(Ordering::SeqCst) != NONE && OWNER[f].load(Ordering::SeqCst) as usize == asp).count();
    if owned >= MAX_OWNED {
        return None;
    }
    let f = (0..MAX_FENCES).find(|&f| NODE[f].load(Ordering::SeqCst) == NONE)?;
    VALUE[f].store(initial, Ordering::SeqCst);
    OWNER[f].store(asp as u16, Ordering::SeqCst);
    NODE[f].store(node, Ordering::SeqCst);
    Some(f as u16)
}

/// Wake every task asleep on fence `f` whose target `done` satisfies (the table lock is held). `result` is what their `FENCE_WAIT` returns.
fn wake_where(f: usize, result: i64, done: impl Fn(u64) -> bool) {
    for m in 0..task::limit() {
        if let State::WordWait(d) = sched::state(m) {
            if KEY[m].load(Ordering::SeqCst) == key(f) && done(TARGET[m].load(Ordering::SeqCst)) {
                frame(m).x[0] = result as u64; // (written before it can run)
                KEY[m].store(0, Ordering::SeqCst);
                sched::wake_if(m, State::WordWait(d));
            }
        }
    }
}

/// Raise fence `f` to at least `v`: its new value.
pub fn signal(f: u16, v: u64) -> u64 {
    let f = f as usize;
    let _table = TABLE.lock(R_WORDS);
    let now = VALUE[f].fetch_max(v, Ordering::SeqCst).max(v);
    wake_where(f, 0, |target| target <= now);
    now
}

pub fn poll(f: u16) -> u64 {
    VALUE[f as usize].load(Ordering::SeqCst)
}

/// `FENCE_WAIT`: see the module's text.
pub fn wait(cur: usize, f: u16, target: u64, timeout_ticks: u64) -> Wait {
    let f = f as usize;
    let _table = TABLE.lock(R_WORDS);
    if NODE[f].load(Ordering::SeqCst) == NONE {
        return Wait::Ret(E_DEAD);
    }
    if VALUE[f].load(Ordering::SeqCst) >= target {
        return Wait::Ret(0);
    }
    KEY[cur].store(key(f), Ordering::SeqCst);
    TICKET[cur].store(NEXT_TICKET.fetch_add(1, Ordering::SeqCst), Ordering::SeqCst);
    TARGET[cur].store(target, Ordering::SeqCst);
    let deadline = if timeout_ticks == 0 {
        0
    } else {
        crate::timer::counter().saturating_add(timeout_ticks.saturating_mul(crate::timer::interval())).clamp(1, 1 << 55)
    };
    sched::set_state(cur, State::WordWait(deadline));
    Wait::Blocked
}

/// The capabilities in `marked` are being revoked (their nodes are dead already): the fences made under them cease to exist, and whoever waits is told.
pub fn destroy_marked(marked: &NodeSet) {
    let _table = TABLE.lock(R_WORDS);
    for f in 0..MAX_FENCES {
        let n = NODE[f].load(Ordering::SeqCst);
        if n != NONE && marked.has(n as usize) {
            wake_where(f, E_DEAD, |_| true);
            NODE[f].store(NONE, Ordering::SeqCst);
        }
    }
}
