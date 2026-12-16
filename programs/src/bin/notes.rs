#![no_std]
#![no_main]
extern crate alloc;
use metallium_programs::app::*;
use metallium_programs::*;

// Sample application "notes" for the SDK (`app.rs`): a UIAbility that keeps a note and a launch counter in its private storage and reports, through `save_state`, what
// it saw (word 1 0xFEED once it has been in the foreground). Bits of word 0:
//   0 the note written in on_create reads back          1 a preference reads back             2 the identity is this package ("notes")
//   3 the API level is the SDK's                         4 a storage name that leaves the directory is refused
//   5 the lifecycle was Created in on_create             6 on_foreground ran                    7 the lifecycle was Foreground there
//   8 the launch counter in the preferences is at least 1 (it counts starts of the application)
//   11 a service it did not declare (`echo`) is refused by the registry
//   12 `start()` matches (Fresh the first time, Relaunch after: no crash)   13 a checkpoint reached the storage as version 1 (checked in on_tick)
//   9 `restore_state` handed back the state the previous instance saved (only from the second start on)   10 `on_suspend` ran (word 1 is saved again then)
#[derive(Default)]
struct Notes {
    checked: bool,
    bits: u64,
    launches: u64,
}

impl UIAbility for Notes {
    fn on_create(&mut self, ctx: &AppContext) {
        let st = ctx.storage();
        if st.save("note", b"remember the milk").is_ok() && st.load("note") == Ok(Some(b"remember the milk".to_vec())) {
            self.bits |= 1;
        }
        let p = ctx.preferences();
        let n = p.get("launches").ok().flatten().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) + 1;
        self.launches = n;
        if p.set("launches", &alloc::format!("{n}")).is_ok() && p.get("launches") == Ok(Some(alloc::format!("{n}"))) {
            self.bits |= 2;
        }
        if n >= 1 {
            self.bits |= 256;
        }
        if ctx.identity().name == "notes" {
            self.bits |= 4;
        }
        if ctx.api_level() == API_LEVEL {
            self.bits |= 8;
        }
        if st.load("../note") == Err(StorageError::BadName) && st.save("a/b", b"x") == Err(StorageError::BadName) {
            self.bits |= 16;
        }
        if ctx.services().connect("echo", 1).err() == Some(metallium_programs::services::ServiceError::Refused) {
            self.bits |= 2048;
        }
        let want = if n == 1 { Start::Fresh } else { Start::Relaunch };
        if ctx.start() == want {
            self.bits |= 4096;
        }
        if ctx.lifecycle() == State::Created {
            self.bits |= 32;
        }
    }
    fn on_foreground(&mut self, ctx: &AppContext) {
        self.bits |= 64;
        ctx.checkpoint();
        if ctx.lifecycle() == State::Foreground {
            self.bits |= 128;
        }
        ctx.save_state(self.bits, 0xFEED);
    }
    fn on_tick(&mut self, ctx: &AppContext) {
        if !self.checked && ctx.lifecycle() == State::Foreground {
            if let Some((1, n)) = ctx.kept_state_info() {
                if n > 0 {
                    self.bits |= 8192;
                    self.checked = true;
                    ctx.save_state(self.bits, 0xFEED);
                }
            }
        }
    }
    fn on_suspend(&mut self, ctx: &AppContext) {
        self.bits |= 1024;
        ctx.save_state(self.bits, 0xFEED);
    }
    fn on_destroy(&mut self, ctx: &AppContext) {
        let _ = ctx.storage().flush();
    }
    fn save_state(&mut self, _ctx: &AppContext) -> Option<alloc::vec::Vec<u8>> {
        Some(alloc::format!("launch={}", self.launches).into_bytes())
    }
    fn restore_state(&mut self, _ctx: &AppContext, state: &[u8]) {
        // (the previous instance saved "launch=<its number>": this one is the next)
        if state == alloc::format!("launch={}", self.launches - 1).as_bytes() {
            self.bits |= 512;
        }
    }
}

metallium_app!(Notes);
