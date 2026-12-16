#![no_std]
#![no_main]
extern crate alloc;
use alloc::rc::Rc;
use core::cell::Cell;
use metallium_programs::ability::save;
use metallium_programs::app::*;
use metallium_programs::async_rt::{self, sleep, timeout, yield_now};
use metallium_programs::*;

// Sample application "ticker" for the async executor: its tasks sleep, race a timeout, join each other and yield, while the manager's lifecycle and `on_tick` go on. It
// reports through `save_state` (word 1 0xFEED when every task is done). Bits of word 0:
//   0 a task that sleeps 5 ticks three times took between 15 and 40 ticks        1 a timeout shorter than the sleep it wraps elapsed
//   2 a timeout longer than the sleep it wraps gave the sleep's value             3 a joined task's value arrived (7)
//   4 while every task slept for 30 ticks the executor polled at most 3 times (it blocks, it does not poll)
//   5 `on_tick` kept running meanwhile (at least 3 ticks)                         6 100 yields let a second task make as much progress as the first
#[derive(Default)]
struct Ticker {
    ticks: Rc<Cell<u64>>,
}

impl UIAbility for Ticker {
    fn on_create(&mut self, ctx: &AppContext) {
        let bits = Rc::new(Cell::new(0u64));
        let (b, b2) = (bits.clone(), bits.clone());
        let h0 = ctx.spawn(async move {
            let t0 = ticks();
            for _ in 0..3 {
                sleep(5).await;
            }
            let dt = ticks() - t0;
            if (15..40).contains(&dt) {
                b.set(b.get() | 1);
            }
            if timeout(3, sleep(50)).await.is_err() {
                b.set(b.get() | 2);
            }
            if timeout(50, async {
                sleep(2).await;
                9u64
            })
            .await
                == Ok(9)
            {
                b.set(b.get() | 4);
            }
            let child = async_rt::spawn(async {
                sleep(3).await;
                7u64
            });
            if child.await == 7 {
                b.set(b.get() | 8);
            }
            // the idle check: nothing else is ready now, so 30 ticks of sleep must not poll
            let (p0, t_start) = (async_rt::polls(), ticks());
            sleep(30).await;
            let used = async_rt::polls() - p0;
            if used <= 3 && ticks() - t_start >= 30 {
                b.set(b.get() | 16);
            }
        });
        // two tasks that only yield: they take turns
        let (n1, n2) = (Rc::new(Cell::new(0u32)), Rc::new(Cell::new(0u32)));
        let (a1, a2) = (n1.clone(), n2.clone());
        let h1 = ctx.spawn(async move {
            for _ in 0..100 {
                a1.set(a1.get() + 1);
                yield_now().await;
            }
        });
        let h2 = ctx.spawn(async move {
            for _ in 0..100 {
                a2.set(a2.get() + 1);
                yield_now().await;
            }
        });
        let tk = self.ticks.clone();
        ctx.spawn(async move {
            h1.await;
            h2.await;
            if n1.get() == 100 && n2.get() == 100 {
                b2.set(b2.get() | 64);
            }
            h0.await;
            if tk.get() >= 3 {
                b2.set(b2.get() | 32);
            }
            save(b2.get(), 0xFEED);
        });
    }
    fn on_tick(&mut self, _ctx: &AppContext) {
        self.ticks.set(self.ticks.get() + 1);
    }
}

metallium_app!(Ticker);
