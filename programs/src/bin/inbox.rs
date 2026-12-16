#![no_std]
#![no_main]
extern crate alloc;
use metallium_programs::app::*;
use metallium_programs::intents::Intent;
use metallium_programs::*;

// Sample "inbox": an application that handles intents (`handles = view main`, `slow`, `ping`). It counts what it receives and keeps the digest of the last one
// (`Intent::digest`) with `save_state`: word 0 is the count in bits 0..15, bit 16 set when the last intent arrived while the application was in the foreground, bit 17 when the
// intent said it wanted the foreground; word 1 is the digest. An intent with the action `slow` keeps the handler busy for half a second (the next ones have to wait).
#[derive(Default)]
struct Inbox {
    count: u64,
}

impl UIAbility for Inbox {
    fn on_intent(&mut self, ctx: &AppContext, i: &Intent) {
        self.count += 1;
        if i.action == "slow" {
            sleep(50);
        }
        let fg = ctx.lifecycle() == State::Foreground;
        ctx.save_state(self.count | (fg as u64) << 16 | (i.foreground as u64) << 17, i.digest());
    }
}

metallium_app!(Inbox);
