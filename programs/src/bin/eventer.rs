#![no_std]
#![no_main]
extern crate alloc;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::Cell;
use metallium_programs::ability::{save, OP_SAVE, PROGRAM_EP_SLOT};
use metallium_programs::app::*;
use metallium_programs::async_rt::{self, call, sleep, timeout, wait_until};
use metallium_programs::*;

// Sample application "eventer" for the executor's event sources: IPC calls through the kernel's ring, many at once, and a watcher. Its calls go to the program manager's program
// endpoint (the only endpoint an ability always has: `OP_SAVE`). Bits of word 0 (word 1 0xFEED when done):
//   0 four calls in flight at once, all answered                          1 a call inside a timeout came back in time
//   2 a call on an empty capability slot answers the kernel's error (-2)  3 `wait_until` saw a flag another task set after 5 ticks, within 12 ticks
//   4 while a call and a watcher were both outstanding the executor stayed at about a tick's pace (at most 40 polls in 20 ticks), and went quiet after (at most 3 polls in 30 ticks)
#[derive(Default)]
struct Eventer;

impl UIAbility for Eventer {
    fn on_create(&mut self, ctx: &AppContext) {
        ctx.spawn(async move {
            let mut bits = 0u64;
            let calls: Vec<_> = (0..4u64).map(|i| async_rt::spawn(call(PROGRAM_EP_SLOT, [OP_SAVE, 100 + i, 0]))).collect();
            let mut ok = true;
            for c in calls {
                ok &= matches!(c.await, Ok(r) if r[0] == 0);
            }
            if ok {
                bits |= 1;
            }
            if matches!(timeout(50, call(PROGRAM_EP_SLOT, [OP_SAVE, 7, 0])).await, Ok(Ok(r)) if r[0] == 0) {
                bits |= 2;
            }
            if call(29, [OP_SAVE, 0, 0]).await == Err(-2) {
                bits |= 4;
            }
            let flag = Rc::new(Cell::new(false));
            let f2 = flag.clone();
            async_rt::spawn(async move {
                sleep(5).await;
                f2.set(true);
            });
            let t0 = ticks();
            wait_until(move || flag.get().then_some(())).await;
            if ticks() - t0 <= 12 {
                bits |= 8;
            }
            // a pending watcher (never ready) for 20 ticks: the executor wakes about once a tick
            let p0 = async_rt::polls();
            let _ = timeout(20, wait_until(|| None::<()>)).await;
            let busy = async_rt::polls() - p0;
            // and then nothing is outstanding: it sleeps
            let p1 = async_rt::polls();
            sleep(30).await;
            let quiet = async_rt::polls() - p1;
            if busy <= 40 && quiet <= 3 {
                bits |= 16;
            }
            save(bits, 0xFEED);
        });
    }
}

metallium_app!(Eventer);
