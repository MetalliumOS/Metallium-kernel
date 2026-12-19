#![no_std]
#![no_main]
extern crate alloc;
use alloc::format;
use metallium_programs::app::*;
use metallium_programs::*;

// Sample "upd" (package updates and rollback): at every start it counts the launch in /data/launches and writes "VERSION LAUNCHES" to /data/version.txt, the version being
// the installed one (`ctx.identity().version`); version 2.0.0 also leaves /data/v2-was-here, so a test can see whether a rollback brought the data back as it was.
#[derive(Default)]
struct Upd;

impl UIAbility for Upd {
    fn on_create(&mut self, ctx: &AppContext) {
        let v = &ctx.identity().version;
        let n = fs::read_to_string("/data/launches").ok().and_then(|t| t.trim().parse::<u32>().ok()).unwrap_or(0) + 1;
        let _ = fs::write("/data/launches", format!("{n}").as_bytes());
        let _ = fs::write("/data/version.txt", format!("{v} {n}").as_bytes());
        if v == "2.0.0" {
            let _ = fs::write("/data/v2-was-here", b"1");
        }
    }
}

metallium_app!(Upd);
