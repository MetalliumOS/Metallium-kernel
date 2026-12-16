#![no_std]
#![no_main]
extern crate alloc;
use metallium_programs::app::*;
use metallium_programs::notifications::Shade;
use metallium_programs::*;

// Sample "shadecheck": a shell client that reads the notification board the way a shade would, and keeps a summary for the test. Word 0: the number of notifications in bits 0..7,
// the ongoing ones in 8..15, the id of the first entry in 16..39 and of the last in 40..63; word 1: the board's sequence number (even) in the high half, 0xFEED in the low half,
// and bit 16 if the first entry's poster is "notifier" and its title was read back right ("Message <id>").
#[derive(Default)]
struct ShadeCheck {
    shade: Option<Shade>,
    seen: u32,
}

impl ServiceAbility for ShadeCheck {
    fn on_create(&mut self, _ctx: &AppContext) {
        self.shade = Shade::attach().ok();
        self.seen = u32::MAX;
    }
    fn on_tick(&mut self, ctx: &AppContext) {
        let Some(s) = &self.shade else { return };
        if s.sequence() == self.seen {
            return;
        }
        let v = s.snapshot();
        self.seen = s.sequence();
        let (first, last) = (v.first().map_or(0, |e| e.id as u64), v.last().map_or(0, |e| e.id as u64));
        let ongoing = v.iter().filter(|e| e.ongoing).count() as u64;
        let right = v.first().is_some_and(|e| e.app == "notifier" && e.title == alloc::format!("Message {}", e.id) && e.text == "body") as u64;
        ctx.save_state(v.len() as u64 | ongoing << 8 | (first & 0xFF_FFFF) << 16 | last << 40, 0xFEED | right << 16 | (self.seen as u64) << 32);
    }
    fn tick_interval(&self) -> u64 {
        2
    }
}

metallium_service!(ShadeCheck);
