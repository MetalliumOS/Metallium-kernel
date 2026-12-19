#![no_std]
#![no_main]
extern crate alloc;
use alloc::string::String;
use metallium_programs::app::*;
use metallium_programs::*;

// Test app for "apps on the screen" (`apps.rs`; packages wina and winb): it has `permission = display`, so the manager puts it in front when it comes to the foreground.
// It logs its lifecycle to /data/log.txt ("F" foreground, "B" background, "X" it sent itself to the background), and at start says in /data/apps.txt whether it may list
// the apps ("refused": only the launcher may). The intent `win.back` makes it leave the screen by itself, as the SDK does when the user goes back.
#[derive(Default)]
struct Win;

fn log(c: &str) {
    let mut t = fs::read_to_string("/data/log.txt").unwrap_or_default();
    t.push_str(c);
    let _ = fs::write("/data/log.txt", t.as_bytes());
}

impl UIAbility for Win {
    fn on_create(&mut self, ctx: &AppContext) {
        let _ = fs::write("/data/log.txt", b"");
        let r = match ctx.apps().list() {
            Ok(v) => alloc::format!("listed {}", v.len()),
            Err(metallium_programs::apps::AppsError::NotLauncher) => String::from("refused"),
            Err(e) => alloc::format!("{e:?}"),
        };
        let _ = fs::write("/data/apps.txt", r.as_bytes());
    }
    fn on_foreground(&mut self, _ctx: &AppContext) {
        log("F");
    }
    fn on_background(&mut self, _ctx: &AppContext) {
        log("B");
    }
    fn on_intent(&mut self, ctx: &AppContext, i: &metallium_programs::intents::Intent) {
        if i.action == "win.back" && ctx.move_to_background().is_ok() {
            log("X");
        }
    }
}

metallium_app!(Win);
