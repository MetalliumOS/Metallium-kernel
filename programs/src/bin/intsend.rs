#![no_std]
#![no_main]
extern crate alloc;
use alloc::format;
use metallium_programs::app::*;
use metallium_programs::intents::{Intent, IntentError, Sent};
use metallium_programs::*;

// Sample "intsend": sends intents and records what became of each. Its manifest says `sends = view`, `sends = nosuch`, `sends = slow` and `handles = selfie main`; it does not say
// `sends = share`. Word 0 of what it keeps: the outcome of seven sends, 4 bits each (1 sent, 2 sent and the receiver was started, 3 refused, 4 nobody handles it, 5 busy, 6 invalid, 7 failed):
//   0 `view` to `inbox` (extras 7 and 9)      1 `share` to `inbox` (not declared)       2 `view` with no target
//   3 `nosuch` (declared, nobody handles it)   4 `view` to `notes` (does not handle it)  5 a 97-byte data field
//   6 `selfie` to itself (no declaration needed: its own program)
// Word 1: 0xFEED in bits 0..15 once they are done, then the number of `slow` intents accepted (bits 16..23) and refused as busy (bits 24..31) out of twelve sent in a row, and bit 32 when
// the `selfie` intent arrived, and from bit 40 the number of the last `slow` intent that was accepted.
#[derive(Default)]
struct IntSend {
    w0: u64,
    ok: u64,
    busy: u64,
    last_ok: u64,
    selfie: bool,
}

fn code(r: Result<Sent, IntentError>) -> u64 {
    match r {
        Ok(Sent { started: false }) => 1,
        Ok(Sent { started: true }) => 2,
        Err(IntentError::Refused) => 3,
        Err(IntentError::NoHandler) => 4,
        Err(IntentError::Busy) => 5,
        Err(IntentError::Invalid) => 6,
        Err(IntentError::Failed) => 7,
    }
}

impl IntSend {
    fn publish(&self, ctx: &AppContext) {
        ctx.save_state(self.w0, 0xFEED | self.ok << 16 | self.busy << 24 | (self.selfie as u64) << 32 | self.last_ok << 40);
    }
}

impl UIAbility for IntSend {
    fn on_create(&mut self, ctx: &AppContext) {
        let it = ctx.intents();
        let r = [
            it.send(&Intent::new("view").to("inbox").data("hello").extras(7, 9)),
            it.send(&Intent::new("share").to("inbox").data("x")),
            it.send(&Intent::new("view").data("anyone")),
            it.send(&Intent::new("nosuch")),
            it.send(&Intent::new("view").to("notes")),
            it.send(&Intent::new("view").to("inbox").data(&"x".repeat(97))),
            it.send(&Intent::new("selfie").to("intsend").data("me")),
        ];
        for (i, x) in r.into_iter().enumerate() {
            self.w0 |= code(x) << (4 * i);
        }
        sleep(30); // (the receiver is started and has answered the first intents: the flood below meets an empty inbox)
        for n in 0..12 {
            match it.send(&Intent::new("slow").to("inbox").data(&format!("n{n}"))) {
                Ok(_) => {
                    self.ok += 1;
                    self.last_ok = n;
                }
                Err(IntentError::Busy) => self.busy += 1,
                Err(_) => {}
            }
        }
        self.publish(ctx);
    }
    fn on_intent(&mut self, ctx: &AppContext, i: &Intent) {
        if i.action == "selfie" && i.data == "me" && i.from == "intsend" {
            self.selfie = true;
        }
        self.publish(ctx);
    }
}

metallium_app!(IntSend);
