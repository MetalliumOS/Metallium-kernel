#![no_std]
#![no_main]
extern crate alloc;
use alloc::format;
use metallium_programs::app::*;
use metallium_programs::intents::Intent;
use metallium_programs::notifications::{Notification, NotifyError, Priority};
use metallium_programs::*;

// Sample "notifier": posts notifications (`permission = notifications`) and records what became of them. Word 0, 4 bits each (0 posted, 3 refused, 4 blocked, 5 busy, 6 invalid, 7 failed):
//   0 id 1 "Hello"   1 id 2, ongoing, low priority ("Syncing", no tap action: tapping brings the application to the front)   2 id 3, high priority
//   3 a tap action the manifest does not handle ("nope")   4 a title of 33 bytes   5 cancelling an id that is not there
//   6 the result of the last `again` intent's post (id 200; it also posts id 201, ongoing)
// Word 1: 0xFEED in bits 0..15 once the first six are done, then bits 16..23 the posts that went through of the ten that follow (ids 100..109; the application may have 8, so the oldest that
// is not ongoing make room), bits 24..31 the intents received, and the digest of the last one from bit 32.
#[derive(Default)]
struct Notifier {
    w0: u64,
    flood: u64,
    got: u64,
    digest: u64,
}

fn code(r: Result<(), NotifyError>) -> u64 {
    match r {
        Ok(()) => 0,
        Err(NotifyError::Refused) => 3,
        Err(NotifyError::Blocked) => 4,
        Err(NotifyError::Busy) => 5,
        Err(NotifyError::Invalid) => 6,
        Err(NotifyError::Failed) => 7,
    }
}

impl Notifier {
    fn publish(&self, ctx: &AppContext) {
        ctx.save_state(self.w0, 0xFEED | self.flood << 16 | self.got << 24 | (self.digest & 0xFFFF_FFFF) << 32);
    }
}

impl UIAbility for Notifier {
    fn on_create(&mut self, ctx: &AppContext) {
        let n = ctx.notifications();
        let r = [
            n.post(&Notification::new(1, "Hello").text("first").on_tap("opened", "n1")),
            n.post(&Notification::new(2, "Syncing").text("2 of 5").priority(Priority::Low).ongoing(true)),
            n.post(&Notification::new(3, "Alert").text("high").priority(Priority::High)),
            n.post(&Notification::new(4, "Bad tap").on_tap("nope", "")),
            n.post(&Notification::new(5, &"t".repeat(33))),
            n.cancel(9),
        ];
        for (i, x) in r.into_iter().enumerate() {
            self.w0 |= code(x) << (4 * i);
        }
        for k in 100..110u32 {
            if n.post(&Notification::new(k, &format!("Message {k}")).text("body").on_tap("opened", &format!("n{k}"))).is_ok() {
                self.flood += 1;
            }
        }
        self.publish(ctx);
    }
    fn on_intent(&mut self, ctx: &AppContext, i: &Intent) {
        self.got += 1;
        self.digest = i.digest();
        if i.action == "again" {
            let n = ctx.notifications();
            let r = n.post(&Notification::new(200, "Again"));
            let _ = n.post(&Notification::new(201, "Again, ongoing").ongoing(true));
            self.w0 = self.w0 & !(0xF << 24) | code(r) << 24;
        }
        self.publish(ctx);
    }
}

metallium_app!(Notifier);
