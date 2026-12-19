#![no_std]
#![no_main]
extern crate alloc;
use alloc::string::String;
use alloc::vec::Vec;
use metallium_programs::app::*;
use metallium_programs::*;

// Test launcher (`role = launcher`; `apps.rs`): at start it writes the apps it is shown to /data/apps.txt ("id:name" by commas) and starts winb, writing "ok" or the error
// to /data/launch.txt; then the running apps (recents: "id/task" by commas, the one in front last first) to /data/recent.txt, and it closes wina ("ok" or the error in
// /data/close.txt).
#[derive(Default)]
struct Lnch;

impl UIAbility for Lnch {
    fn on_create(&mut self, ctx: &AppContext) {
        let list = match ctx.apps().list() {
            Ok(v) => v.iter().map(|a| alloc::format!("{}:{}", a.id, a.name)).collect::<Vec<String>>().join(","),
            Err(e) => alloc::format!("{e:?}"),
        };
        let _ = fs::write("/data/apps.txt", list.as_bytes());
        let r = match ctx.apps().launch("winb") {
            Ok(()) => String::from("ok"),
            Err(e) => alloc::format!("{e:?}"),
        };
        let _ = fs::write("/data/launch.txt", r.as_bytes());
        let recent = match ctx.apps().recent() {
            Ok(v) => v.iter().map(|a| alloc::format!("{}/{}", a.id, a.task)).collect::<Vec<String>>().join(","),
            Err(e) => alloc::format!("{e:?}"),
        };
        let _ = fs::write("/data/recent.txt", recent.as_bytes());
        let c = match ctx.apps().close("wina") {
            Ok(()) => String::from("ok"),
            Err(e) => alloc::format!("{e:?}"),
        };
        let _ = fs::write("/data/close.txt", c.as_bytes());
    }
}

metallium_app!(Lnch);
