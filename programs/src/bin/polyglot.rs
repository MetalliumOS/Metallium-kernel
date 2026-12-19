#![no_std]
#![no_main]
extern crate alloc;
use alloc::format;
use alloc::string::String;
use metallium_programs::app::*;
use metallium_programs::*;

// Sample "polyglot": looks up its strings, plural forms, a number and a translated asset for the user's languages (resources.rs) and writes them to
// /data/out.txt, one `name=value` a line, when it starts and every time the user changes the languages (`on_locale_changed`, counted in `changes`).
// `at_start` says whether the bundle was already in its slot when the program's own code first ran (the manager puts it there before the start).
struct Polyglot {
    changes: u32,
    at_start: bool,
}

impl Polyglot {
    fn write(&self, ctx: &AppContext) {
        let r = ctx.resources();
        let mut out = String::new();
        let mut put = |k: &str, v: &str| out.push_str(&format!("{k}={v}\n"));
        put("locale", &r.locale());
        put("hello", &r.string("hello"));
        put("bye", &r.string("bye"));
        put("only_fr", &r.string("only_fr"));
        put("greet", &r.format("greet", &[("name", "Ana")]));
        for n in [1u64, 3, 5, 21, 1234] {
            put(&format!("f{n}"), &r.plural("files", n));
        }
        put("num", &r.number(12_345_675, 1));
        put("flag", core::str::from_utf8(r.asset("flag.txt").unwrap_or(b"none")).unwrap_or("?"));
        put("missing", &r.string("no.such"));
        put("changes", &format!("{}", self.changes));
        put("at_start", if self.at_start { "1" } else { "0" });
        let _ = fs::write("/data/out.txt", out.as_bytes());
    }
}

impl UIAbility for Polyglot {
    fn on_create(&mut self, ctx: &AppContext) {
        self.write(ctx);
    }
    fn on_locale_changed(&mut self, ctx: &AppContext) {
        self.changes += 1;
        self.write(ctx);
    }
}

// (built before the ability runtime does anything: the first look at the slot is this one)
metallium_app!(Polyglot, |_c| Polyglot { changes: 0, at_start: svc(38 /* SHM_INFO */, resources::RES_SLOT, 0, 0, 0, 0)[0] as i64 > 0 });
