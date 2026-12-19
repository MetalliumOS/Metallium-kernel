#![no_std]
#![no_main]
extern crate alloc;
use alloc::string::String;
use alloc::vec::Vec;
use metallium_programs::*;

// Test driver and command-line client for the program manager. Slot 0 is a send capability to the control endpoint.
// Runs the program-manager scenario and prints one TEST line per check; the exit code is the number of failures.
const OP_INSTALL: u64 = 1;
const OP_UNINSTALL: u64 = 2;
const OP_START: u64 = 3;
const OP_STOP: u64 = 4;
const OP_STATE: u64 = 5;
const OP_FOREGROUND: u64 = 6;
const OP_BACKGROUND: u64 = 7;
const OP_SUSPEND: u64 = 16;
const OP_RESUME: u64 = 17;
const OP_RECLAIM: u64 = 21;
const OP_LIST: u64 = 8;
const OP_INFO: u64 = 10;
const OP_SAVED: u64 = 11;

fn pack(id: &str) -> (u64, u64) {
    let mut b = [0u8; 16];
    let n = id.len().min(16);
    b[..n].copy_from_slice(&id.as_bytes()[..n]);
    (u64::from_le_bytes(b[..8].try_into().unwrap()), u64::from_le_bytes(b[8..].try_into().unwrap()))
}

fn ask(op: u64, ab: u64, id: &str) -> [u64; 3] {
    let (a, b) = pack(id);
    match call(0, [op | ab << 8, a, b]) {
        (0, r) => r,
        (e, _) => [1000 + (-e) as u64, 0, 0],
    }
}

struct State {
    state: u64,
    restarts: u64,
    running: bool,
    exit: u64,
}

fn state(id: &str, ab: u64) -> State {
    let r = ask(OP_STATE, ab, id);
    State { state: r[1] & 0xFF, restarts: (r[1] >> 8) & 0xFFFF, running: (r[1] >> 24) & 1 == 1, exit: r[2] }
}

/// How many tasks the kernel holds back (`FREEZE`; state code 11 in the task table).
fn frozen_tasks() -> usize {
    (0..64u64).filter(|&t| { let r = svc(SYSINFO, 3, t, 0, 0, 0); r[0] == 0 && r[3] == 11 }).count()
}

fn saved(id: &str, ab: u64) -> (u64, u64) {
    let r = ask(OP_SAVED, ab, id);
    (r[1], r[2])
}

/// Poll `f` for up to `ticks` ticks.
fn until(ticks: u64, mut f: impl FnMut() -> bool) -> bool {
    let t0 = metallium_programs::ticks();
    loop {
        if f() {
            return true;
        }
        if metallium_programs::ticks() - t0 > ticks {
            return false;
        }
        sleep(2);
    }
}

fn state_name(s: u64) -> &'static str {
    match s {
        0 => "stopped",
        1 => "running (service)",
        2 => "foreground",
        3 => "background",
        4 => "stopping",
        5 => "failed (crashed too often)",
        _ => "?",
    }
}

const FG: u64 = 2;
const BG: u64 = 3;
const SUSP: u64 = 6;

program!("progctl", |c| {
    // manual use (from the shell: `program ...`): progctl install|uninstall|start|stop|foreground|background|state|info|list|available ID
    if let Some(cmd) = c.argv(1) {
        let id = c.argv(2).unwrap_or("");
        let need_id = |id: &str| -> bool {
            if id.is_empty() {
                println!("usage: prog {} <id>   (try: prog available, prog list)", c.argv(1).unwrap_or(""));
            }
            !id.is_empty()
        };
        let say = |what: &str, st: u64| -> u64 {
            let why = match st {
                0 => "ok",
                1 => "no such program (not installed, or no such package)",
                2 => "no such ability (or the package is invalid)",
                3 => "wrong state (already running, not running, or the id differs from the file name)",
                4 => "refused",
                5 => "failed",
                6 => "refused: the package is not signed and unsigned programs are not allowed",
                7 => "no room: 16 abilities have been started already",
                8 => "refused: signed by a key this system does not trust",
                9 => "refused: the signature does not match the package",
                _ => "error",
            };
            println!("{what}: {why}");
            st
        };
        return match cmd {
            "list" => {
                let mut i = 0;
                let mut n = 0;
                while let r @ [0, ..] = call(0, [OP_LIST, i, 0]).1 {
                    let mut b = [0u8; 16];
                    b[..8].copy_from_slice(&r[1].to_le_bytes());
                    b[8..].copy_from_slice(&r[2].to_le_bytes());
                    let name = core::str::from_utf8(&b).unwrap_or("?").trim_end_matches('\0');
                    let st = state(name, 0);
                    println!("{name:<16} {}", if st.running || st.state != 0 { state_name(st.state) } else { "installed" });
                    i += 1;
                    n += 1;
                }
                if n == 0 {
                    println!("no programs installed (see: prog available)");
                }
                0
            }
            "available" => {
                match fs::read_dir("/system/usr/programs") {
                    Ok(v) => {
                        for e in v {
                            if let Some(n) = e.name.strip_suffix(".map") {
                                println!("{n}");
                            }
                        }
                        0
                    }
                    Err(_) => {
                        println!("cannot read /system/usr/programs");
                        1
                    }
                }
            }
            "locale" => {
                if id.is_empty() {
                    println!("languages: {}", fs::read_to_string("/data/locale").map(|t| String::from(t.trim())).unwrap_or_else(|_| String::from("en (not set)")));
                    0
                } else {
                    match metallium_programs::resources::set_locales_through(0, id) {
                        Ok(()) => {
                            println!("languages: {id}");
                            0
                        }
                        Err(e) => {
                            println!("locale: refused ({e}): give locale tags, most wanted first, comma separated (de-CH,fr,en)");
                            e
                        }
                    }
                }
            }
            "update" if need_id(id) => {
                // `prog update ID [PACKAGE]`: the package (a path, default /data/programs/incoming/ID.map) goes in over the installed version
                if let Some(path) = c.argv(3) {
                    let staged = fs::read(path).ok().and_then(|b| { let _ = fs::create_dir("/data/programs/incoming"); fs::write(&alloc::format!("/data/programs/incoming/{id}.map"), &b).ok() });
                    if staged.is_none() {
                        println!("update: cannot read {path}");
                        return 1;
                    }
                }
                let st = ask(46, 0, id)[0];
                match st {
                    3 => println!("update: the last update of {id} is still on trial (roll it back, or let it run)"),
                    11 => println!("update: not newer than the installed version"),
                    14 => println!("update: the package is for another program"),
                    16 => println!("update: signed by another key than the installed version"),
                    _ => {
                        say("update", st);
                    }
                }
                st
            }
            "rollback" if need_id(id) => {
                let st = ask(47, 0, id)[0];
                if st == 3 {
                    println!("rollback: there is no version before this one");
                    st
                } else {
                    say("rollback", st)
                }
            }
            "install" if need_id(id) => say("install", ask(OP_INSTALL, 0, id)[0]),
            "uninstall" | "remove" if need_id(id) => say("uninstall", ask(OP_UNINSTALL, 0, id)[0]),
            "start" if need_id(id) => {
                let r = ask(OP_START, c.argv(3).and_then(|a| a.parse().ok()).unwrap_or(0), id);
                if r[0] == 0 {
                    println!("started {id} (board entry {}, task {})", r[1], r[2]);
                    0
                } else {
                    say("start", r[0])
                }
            }
            "stop" if need_id(id) => say("stop", ask(OP_STOP, 0, id)[0]),
            "foreground" | "fg" if need_id(id) => say("foreground", ask(OP_FOREGROUND, 0, id)[0]),
            "background" | "bg" if need_id(id) => say("background", ask(OP_BACKGROUND, 0, id)[0]),
            "suspend" if need_id(id) => say("suspend", ask(OP_SUSPEND, 0, id)[0]),
            "resume" if need_id(id) => say("resume", ask(OP_RESUME, 0, id)[0]),
            "reclaim" if need_id(id) => {
                let r = ask(OP_RECLAIM, 0, id);
                println!("reclaim: {} pages", r[1]);
                say("reclaim", r[0])
            }
            "state" if need_id(id) => {
                let r = ask(OP_STATE, 0, id);
                if r[0] != 0 {
                    return say("state", r[0]);
                }
                let st = state(id, 0);
                let sv = saved(id, 0);
                println!("{id}: {}, {} restarts, {}, last exit {}", state_name(st.state), st.restarts, if st.running { "running" } else { "not running" }, if st.exit == u64::MAX { alloc::string::String::from("none") } else { alloc::format!("{:#x}", st.exit) });
                println!("saved words: {} {:#x}", sv.0, sv.1);
                0
            }
            "info" if need_id(id) => {
                let r = ask(OP_INFO, 0, id);
                if r[0] != 0 {
                    return say("info", r[0]);
                }
                let class = ["interactive", "background", "heavy"].get(((r[1] >> 20) & 15) as usize).copied().unwrap_or("?");
                println!("{id}: {} heap pages, {} threads, class {class}, files {}, network {}, {} abilities, {}", r[1] & 0xFFFF, (r[1] >> 16) & 15, (r[1] >> 24) & 1, (r[1] >> 25) & 1, r[2], if (r[1] >> 27) & 1 == 1 { "signed" } else { "unsigned" });
                if (r[1] >> 32) & 1 == 1 {
                    println!("{id}: starts programs (permission spawn), may hand them {} pages", r[1] >> 33);
                }
                0
            }
            _ => {
                println!("usage: prog list | available | install ID | uninstall ID (or remove ID)");
                println!("       prog start ID | stop ID | foreground ID | background ID | state ID | info ID");
                println!("       prog locale [TAGS]   (the user's languages, most wanted first: de-CH,fr,en)");
                println!("       prog update ID [PACKAGE] | rollback ID");
                2
            }
        };
    }

    // The data partition outlives a boot (and `make test` boots several times on one disk image): start from nothing, and
    // leave nothing (the programs are uninstalled at the end, which removes their directories).
    let ids = ["counter", "crasher", "hog", "probefs", "probenofs", "probespawn", "probespawnall", "fsa", "fsb", "fsq", "notes", "ticker", "eventer", "echod", "echoc", "badsvc", "inbox", "intsend", "badmsg", "notifier", "shadecheck", "syncer", "polyglot", "upd", "wina", "winb", "lnch"];
    for id in ids {
        ask(OP_STOP, 0, id);
    }
    until(300, || ids.iter().all(|id| !state(id, 0).running));
    for id in ids {
        ask(OP_UNINSTALL, 0, id);
        // (data left by a run that did not get to uninstall: the manager only cleans up programs it knows)
        if let Ok(list) = fs::read_dir(&alloc::format!("/data/programdata/{id}")) {
            for e in list {
                let _ = fs::remove_file(&alloc::format!("/data/programdata/{id}/{}", e.name));
            }
            let _ = fs::remove_dir(&alloc::format!("/data/programdata/{id}"));
        }
    }

    // the stand-in window service (slot 1): it answers every call, and keeps the task the manager last said is in front (MGR_SET_FRONT, 98) and how often it said so
    static FRONT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(u64::MAX);
    static FRONT_TOLD: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    let have_display = metallium_programs::thread::Builder::new().spawn(|| {
        let ep = metallium_programs::ipc::Endpoint(1);
        while let Ok(r) = ep.recv() {
            if r.words[0] & 0xFF == 98 {
                FRONT.store(r.words[1], core::sync::atomic::Ordering::Release);
                FRONT_TOLD.fetch_add(1, core::sync::atomic::Ordering::Release);
            }
            if r.is_call {
                let _ = metallium_programs::ipc::reply([0, 0, 0]);
            }
        }
    }).is_ok();

    let mut failed = 0u64;
    let mut check = |name: &str, ok: bool, detail: &str| {
        // (not println!: that cuts a line at 200 bytes)
        write_out(alloc::format!("[progctl] TEST {name}{}{detail}: {}\n", if detail.is_empty() { "" } else { " " }, if ok { "PASS" } else { "FAIL" }).as_bytes());
        if !ok {
            failed += 1;
        }
    };

    // ---- packages: installing ----
    let listed = |id: &str| {
        let mut i = 0;
        while let r @ [0, ..] = call(0, [OP_LIST, i, 0]).1 {
            if r[1..] == pack(id).into_tuple() {
                return true;
            }
            i += 1;
        }
        false
    };
    let mut codes: Vec<u64> = Vec::new();
    for id in ids {
        codes.push(ask(OP_INSTALL, 0, id)[0]);
    }
    check("program packages in the system image install", codes.iter().all(|&c| c == 0) && listed("counter") && listed("probenofs"), &alloc::format!("(statuses {codes:?})"));
    let bad = ask(OP_INSTALL, 0, "corrupt")[0];
    let wrong = ask(OP_INSTALL, 0, "mismatch")[0];
    let unsigned = ask(OP_INSTALL, 0, "nosign")[0];
    let missing = ask(OP_INSTALL, 0, "nothere")[0];
    check("a corrupt package, one whose id differs from its file name, and a missing one are refused", bad == 2 && wrong == 3 && missing == 1 && !listed("corrupt") && !listed("mismatch"), &alloc::format!("({bad} {wrong} {missing})"));
    let rogue = ask(OP_INSTALL, 0, "rogue")[0];
    let tampered = ask(OP_INSTALL, 0, "tampered")[0];
    check("signatures: an unsigned package, one signed by a key the system does not trust, and a signed one that was changed are refused", unsigned == 6 && rogue == 8 && tampered == 9 && !listed("nosign") && !listed("rogue") && !listed("tampered"), &alloc::format!("(unsigned {unsigned}, untrusted {rogue}, tampered {tampered})"));
    let info = ask(OP_INFO, 0, "probefs");
    let info2 = ask(OP_INFO, 0, "probenofs");
    check("the manifest's limits and permissions, and that it was signed, are what the manager reports", info[0] == 0 && info[1] & 0xFFFF == 48 && (info[1] >> 24) & 1 == 1 && (info2[1] >> 24) & 1 == 0 && (info[1] >> 27) & 1 == 1 && info[2] == 1, &alloc::format!("({:#x} {:#x})", info[1], info2[1]));

    // ---- lifecycle ----
    let r = ask(OP_START, 0, "counter");
    let task_a = r[2];
    check("a program starts and its UI ability comes to the foreground", r[0] == 0 && until(100, || state("counter", 0).state == FG), "");
    check("on_create and on_foreground ran", until(100, || saved("counter", 0).1 & 3 == 3), "");
    let n0 = saved("counter", 0).0;
    check("starting it again is refused", ask(OP_START, 0, "counter")[0] == 3, "");
    check("the manager moves it to the background and the ability is told (on_background)", ask(OP_BACKGROUND, 0, "counter")[0] == 0 && until(100, || saved("counter", 0).1 & 4 == 4) && state("counter", 0).state == BG, "");
    check("... and back to the foreground", ask(OP_FOREGROUND, 0, "counter")[0] == 0 && until(100, || state("counter", 0).state == FG), "");
    // suspend and resume: the ability is told, does no work meanwhile, and carries on afterwards
    let sus_refused_fg = ask(OP_SUSPEND, 0, "counter")[0] != 0; // (only a background ability can be suspended)
    ask(OP_BACKGROUND, 0, "counter");
    until(100, || state("counter", 0).state == BG);
    let sus_ok = ask(OP_SUSPEND, 0, "counter")[0] == 0 && until(100, || saved("counter", 0).1 & 16 == 16) && state("counter", 0).state == SUSP;
    let n_s = saved("counter", 0).0;
    sleep(60);
    let frozen = saved("counter", 0).0 == n_s;
    check("a background ability can be suspended: it is told (on_suspend), its ticks stop, and a foreground one is refused", sus_refused_fg && sus_ok && frozen, &alloc::format!("(count {n_s} -> {})", saved("counter", 0).0));
    let held = until(100, || frozen_tasks() >= 1);
    check("... and once it has said so the kernel holds all its threads back (FREEZE: task state 11), not only the ability's good manners", held, &alloc::format!("({} held)", frozen_tasks()));
    let rc = ask(OP_RECLAIM, 0, "counter");
    check("a suspended ability's memory can be reclaimed: its pages go to the compressed store (and a running one is refused)", rc[0] == 0 && rc[1] > 0, &alloc::format!("({} pages)", rc[1]));
    let res_ok = ask(OP_RESUME, 0, "counter")[0] == 0 && until(100, || saved("counter", 0).1 & 32 == 32) && state("counter", 0).state == BG;
    check("... and resuming lets the kernel schedule it again", frozen_tasks() == 0, "");
    let n_r = saved("counter", 0).0;
    let moving = until(100, || saved("counter", 0).0 > n_r);
    check("... and the pages it gave up come back when it runs again (it keeps counting); a running ability is not reclaimed", moving && ask(OP_RECLAIM, 0, "counter")[0] != 0, "");
    check("... and resumed (on_resume, back in the background, ticking again)", res_ok && moving, "");
    let susp_again = ask(OP_SUSPEND, 0, "counter")[0] == 0 && until(100, || frozen_tasks() >= 1);
    let fg_ok = ask(OP_FOREGROUND, 0, "counter")[0] == 0 && until(100, || state("counter", 0).state == FG);
    let n_f = saved("counter", 0).0;
    let runs_again = until(100, || saved("counter", 0).0 > n_f);
    check("asking for the foreground of a suspended (frozen) one resumes it too: the kernel lets it run again and it keeps counting", susp_again && fg_ok && frozen_tasks() == 0 && runs_again, &alloc::format!("(held {}, count {n_f} -> {})", frozen_tasks(), saved("counter", 0).0));

    check("the ability's own work (on_tick) runs between lifecycle changes", until(200, || saved("counter", 0).0 > n0 + 3), &alloc::format!("(count {} -> {})", n0, saved("counter", 0).0));

    // ---- isolation: a crash is one program's problem ----
    let cr = ask(OP_START, 0, "crasher");
    let crashed = until(300, || state("crasher", 0).restarts >= 1);
    check("a crashing program is restarted by the manager", cr[0] == 0 && crashed, &alloc::format!("(restarts {})", state("crasher", 0).restarts));
    let (n_before, _) = saved("crasher", 0);
    let restored = until(300, || {
        let (n, tag) = saved("crasher", 0);
        tag == 2 && n > n_before.max(9)
    });
    check("the restarted instance got what the crashed one had saved and carries on from it", restored, &alloc::format!("(saved {:?})", saved("crasher", 0)));
    let st = state("counter", 0);
    check("the other program did not notice: same task, still in the foreground, still counting", st.running && st.restarts == 0 && st.state == FG && saved("counter", 0).0 > n0, &alloc::format!("(task {task_a}, restarts {})", st.restarts));
    check("a crash does not stop the crasher for good: it is running and not marked failed", state("crasher", 0).running && state("crasher", 0).state != 5, "");

    // ---- limits: memory ----
    let hg = ask(OP_START, 0, "hog");
    let failed_state = until(1500, || state("hog", 0).state == 5);
    let hs = state("hog", 0);
    check("a program that runs into its memory limit dies alone; after repeated crashes the manager gives up on it", hg[0] == 0 && failed_state && !hs.running && hs.restarts >= 3, &alloc::format!("(restarts {}, last exit {:#x})", hs.restarts, hs.exit));
    check("... while the others keep running", state("counter", 0).running && state("crasher", 0).running, "");

    // ---- permissions ----
    let pf = ask(OP_START, 0, "probefs");
    let pn = ask(OP_START, 0, "probenofs");
    let ended = until(200, || saved("probefs", 0).1 == 0xFEED && saved("probenofs", 0).1 == 0xFEED);
    let (ef, en) = (saved("probefs", 0).0, saved("probenofs", 0).0);
    check("a program sees files only with the files permission; no program can use the manager's control endpoint or start programs", pf[0] == 0 && pn[0] == 0 && ended && ef == 15 && en == 14, &alloc::format!("(answers {ef} and {en}: bit 0 file, bit 1 control refused, bit 2 no spawn, bit 3 no spawn with files)"));
    let ps = ask(OP_START, 0, "probespawn");
    let pa = ask(OP_START, 0, "probespawnall");
    let ended = until(200, || saved("probespawn", 0).1 == 0xFEED && saved("probespawnall", 0).1 == 0xFEED);
    let (es, ea) = (saved("probespawn", 0).0, saved("probespawnall", 0).0);
    let si = ask(OP_INFO, 0, "probespawn");
    check("a program starts programs only with the spawn permission, and its children get file access only if it has allfiles", ps[0] == 0 && pa[0] == 0 && ended && es == 11 && ea == 3 && (si[1] >> 32) & 1 == 1 && si[1] >> 33 == 64, &alloc::format!("(answers {es} of 11 and {ea} of 3, info {:#x})", si[1]));

    // ---- storage: for a program, /data is its own directory ----
    let sa = ask(OP_START, 0, "fsa");
    let sb = ask(OP_START, 0, "fsb");
    let answered = until(300, || saved("fsa", 0).1 == 0xFEED && saved("fsb", 0).1 == 0xFEED);
    let (aa, ab) = (saved("fsa", 0).0, saved("fsb", 0).0);
    check("a program's storage is private: /data is its own directory, nothing outside it can be named, and it has a quota", sa[0] == 0 && sb[0] == 0 && answered && aa == 0x3FF && ab == 0x3FF, &alloc::format!("(answers {aa:#x} and {ab:#x} of 0x3ff)"));
    let (na, nb) = (fs::read("/data/programdata/fsa/note.txt").unwrap_or_default(), fs::read("/data/programdata/fsb/note.txt").unwrap_or_default());
    check("each program's files are where the manager put them and hold only that program's data", na == b"secret-of-fsa" && nb == b"secret-of-fsb" && fs::read("/data/programdata/fsa/f0").is_ok(), "");
    let fsb_files = fs::read_dir("/data/programdata/fsb").map(|l| l.len()).unwrap_or(0);
    check("... and a program that makes files until it is stopped holds at most 12 of the store's entries", (9..=13).contains(&fsb_files), &alloc::format!("({fsb_files} files)"));
    let sq = ask(OP_START, 0, "fsq");
    let answered_q = until(300, || saved("fsq", 0).1 == 0xFEED);
    let aq = saved("fsq", 0).0;
    let fsq_files = fs::read_dir("/data/programdata/fsq").map(|l| l.len()).unwrap_or(0);
    check("a manifest's `quota` raises the entry limit of the program's directory (all 40 files fit where the default holds 12)", sq[0] == 0 && answered_q && aq == 0x3FF && fsq_files >= 41, &alloc::format!("(answer {aq:#x}, {fsq_files} entries)"));

    // ---- the application SDK (programs/src/app.rs): an application that uses AppContext ----
    let sn = ask(OP_START, 0, "notes");
    let answered_n = until(300, || saved("notes", 0).1 == 0xFEED && saved("notes", 0).0 & 0x2000 != 0);
    let an = saved("notes", 0).0;
    check("an application written for the SDK (UIAbility, AppContext) runs under the manager: identity, API level, lifecycle, private storage and preferences work, bad names are refused", sn[0] == 0 && answered_n && an & 0x39FF == 0x39FF, &alloc::format!("(answer {an:#x} of 0x39ff)"));
    // ---- the async executor (programs/src/async_rt.rs): tasks, timers, a timeout, a join, yields, and an idle application that does not poll ----
    let st = ask(OP_START, 0, "ticker");
    let answered_t = until(600, || saved("ticker", 0).1 == 0xFEED);
    let at = saved("ticker", 0).0;
    check("an application's async tasks run under the manager: sleeps take their time, timeouts elapse or not, a join delivers, yields take turns, and a sleeping application does not poll while on_tick goes on", st[0] == 0 && answered_t && at == 0x7F, &alloc::format!("(answer {at:#x} of 0x7f)"));
    let ev = ask(OP_START, 0, "eventer");
    let answered_e = until(600, || saved("eventer", 0).1 == 0xFEED);
    let ae = saved("eventer", 0).0;
    check("async event sources: IPC calls through the kernel ring, four in flight at once, inside a timeout, with a kernel error, a watcher that notices a change within a tick, and an executor that goes quiet when nothing is outstanding", ev[0] == 0 && answered_e && ae == 0x1F, &alloc::format!("(answer {ae:#x} of 0x1f)"));
    // ---- the service registry: a provider, a client that declared the service, a program that did not ----
    let count = |id: &str| -> (u64, u64) {
        let w = saved(id, 0).0;
        ((w >> 8) & 0xFF_FFFF, w >> 32)
    };
    let sd = ask(OP_START, 0, "echod");
    let sc = ask(OP_START, 0, "echoc");
    let up = until(600, || saved("echod", 0).1 == 0xFEED && saved("echoc", 0).1 == 0xFEED && saved("echoc", 0).0 & 7 == 7 && count("echoc").0 >= 3);
    check("service registry: a provider registers `echo` with the manager, a client that declared it connects and is answered, a service it did not declare is refused, and so is a version the provider lacks (and a program that declared nothing was refused: notes' bit 0x800)", sd[0] == 0 && sc[0] == 0 && up, &alloc::format!("(client {:#x}, answered {})", saved("echoc", 0).0 & 7, count("echoc").0));
    ask(OP_STOP, 0, "echod");
    until(300, || !state("echod", 0).running);
    let f0 = count("echoc").1;
    let failing = until(300, || count("echoc").1 > f0);
    check("... when the provider is stopped the client's calls fail, and the registry has forgotten it", failing, &alloc::format!("(failed calls {} -> {})", f0, count("echoc").1));
    ask(OP_START, 0, "echod");
    let ok0 = count("echoc").0;
    let back = until(600, || count("echoc").0 >= ok0 + 3);
    check("... and when it is started again the client finds the new provider without doing anything", back, &alloc::format!("(answered {} -> {})", ok0, count("echoc").0));
    ask(OP_START, 0, "badsvc");
    let cheated = until(300, || saved("badsvc", 0).1 == 0xFEED);
    check("the registry believes nothing a provider says about its slot: claims for slots it never granted (the manager's own control endpoint among them) and an endpoint granted with the right to receive are all refused", cheated && saved("badsvc", 0).0 == 3, &alloc::format!("(answer {:#x} of 0x3)", saved("badsvc", 0).0));

    // ---- programs the image brings with `# smoke` in /system/etc/program-defaults (what `cargo metallium` writes: an application built outside this tree, put in the image through
    // METALLIUM_EXTRA_PACKAGES, installed and started by the manager at its start): running, never crashed, and it wrote its `started` blob to its own directory ----
    if let Ok(t) = fs::read_to_string("/system/etc/program-defaults") {
        for line in t.lines().filter(|l| l.contains("# smoke")) {
            let Some(id) = line.split_whitespace().next() else { continue };
            let up = until(300, || state(id, 0).running && fs::read(&alloc::format!("/data/programdata/{id}/started")).is_ok());
            let s = state(id, 0);
            check(&alloc::format!("an application built with `cargo metallium` ({id}) was installed and started from the image, runs without a crash, and used its private storage"), up && s.restarts == 0 && (s.state == FG || s.state == 1), &alloc::format!("(state {}, restarts {}, running {})", s.state, s.restarts, s.running));
        }
    }

    // ---- stopping ----
    let st0 = state("counter", 0);
    check("stopping asks the ability to leave and it does (on_destroy ran, exit code 0)", ask(OP_STOP, 0, "counter")[0] == 0 && until(300, || !state("counter", 0).running) && saved("counter", 0).1 & 8 == 8 && state("counter", 0).exit == 0 && state("counter", 0).state == 0, &alloc::format!("(was task {task_a}, running {})", st0.running));
    check("stopping what is not running is refused; uninstalling a running program is refused", ask(OP_STOP, 0, "counter")[0] == 3 && ask(OP_UNINSTALL, 0, "crasher")[0] == 4, "");
    ask(OP_STOP, 0, "crasher");
    until(300, || !state("crasher", 0).running);
    check("a program that is not running can be uninstalled, and is gone from the list", ask(OP_UNINSTALL, 0, "crasher")[0] == 0 && !listed("crasher") && ask(OP_START, 0, "crasher")[0] == 1, "");
    check("a program can be installed again after being uninstalled, and starts fresh", ask(OP_INSTALL, 0, "crasher")[0] == 0 && ask(OP_START, 0, "crasher")[0] == 0, "");
    ask(OP_STOP, 0, "crasher");
    until(300, || !state("crasher", 0).running);
    // ---- intents (programs/src/intents.rs): the manager delivers them, along what the manifests declare ----
    for id in ["counter", "crasher", "hog", "notes", "ticker", "eventer", "echod", "echoc", "fsa", "fsb", "fsq"] {
        ask(OP_STOP, 0, id); // (the earlier checks leave their samples running: the machine has room for only so many programs at once)
    }
    until(500, || ["counter", "crasher", "hog", "notes", "ticker", "eventer", "echod", "echoc"].iter().all(|id| !state(id, 0).running));
    ask(OP_START, 0, "badmsg");
    let raw_done = until(300, || saved("badmsg", 0).1 == 0xFEED);
    let want_raw = [14u64, 0, 14, 14, 14, 4, 14, 0, 4, 4, 4].iter().enumerate().fold(0u64, |a, (i, v)| a | v << (4 * i));
    check("the message calls refuse what is not valid, whatever a program sends raw: a send with no draft, a field or chunk that does not exist, an action the program never declared (`sends`), an unknown operation, a notification without the permission, a task schedule without `permission = tasks`", raw_done && saved("badmsg", 0).0 == want_raw, &alloc::format!("(answers {:#x} of {want_raw:#x})", saved("badmsg", 0).0));
    let before_inbox = state("inbox", 0).running;
    let si = ask(OP_START, 0, "intsend");
    let sent_done = until(900, || saved("intsend", 0).1 & 0xFFFF == 0xFEED);
    let (iw0, iw1) = saved("intsend", 0);
    let want_i = [2u64, 3, 1, 4, 4, 6, 1].iter().enumerate().fold(0u64, |a, (i, v)| a | v << (4 * i));
    check("intents: one to a program that is not running starts it; one whose action the sender did not declare, one nobody handles, one to a program that does not handle it, one with a field too long are all refused; one to the sender's own program needs no declaration", !before_inbox && si[0] == 0 && sent_done && iw0 & 0x0FFF_FFFF == want_i, &alloc::format!("(outcomes {:#x} of {want_i:#x})", iw0 & 0x0FFF_FFFF));
    let (ok, busy, last_ok) = ((iw1 >> 16) & 0xFF, (iw1 >> 24) & 0xFF, (iw1 >> 40) & 0xFF);
    // (one in the mailbox and eight waiting is nine; a slow machine may have answered one of them before the last was sent)
    check("... twelve in a row for a slow receiver: the inbox holds at most eight (and one is in the mailbox), the rest are refused as busy", (9..=10).contains(&ok) && ok + busy == 12, &alloc::format!("({ok} accepted, {busy} busy)"));
    let last = metallium_programs::intents::Intent { action: "slow".into(), data: alloc::format!("n{last_ok}"), from: "intsend".into(), ..Default::default() }.digest();
    let drained = until(1500, || { let (a, d) = saved("inbox", 0); a & 0xFFFF == 2 + ok && d == last });
    check("... what was accepted all arrives, one at a time and in order, exactly as sent and with the sender's name from the manager (the last one's digest matches)", drained, &alloc::format!("(count {}, digest {:016x} of {last:016x})", saved("inbox", 0).0 & 0xFFFF, saved("inbox", 0).1));
    check("... and the intent an application sends to itself arrives", until(300, || saved("intsend", 0).1 >> 32 & 1 == 1), "");
    use metallium_programs::intents::{send_through, Intent as I, IntentError as IE};
    let ping = send_through(0, &I::new("ping").data("pong").extras(1, 2));
    let want_ping = I { action: "ping".into(), data: "pong".into(), from: "shell".into(), extras: (1, 2), ..Default::default() }.digest();
    check("the shell may send an intent no program declared, and the receiver is told it came from the shell", ping.is_ok() && until(300, || saved("inbox", 0).1 == want_ping), "");
    check("... but an action nobody handles, or a program that does not handle it, is refused for the shell too", send_through(0, &I::new("nosuch2")) == Err(IE::NoHandler) && send_through(0, &I::new("ping").to("notes")) == Err(IE::NoHandler), "");
    // a suspended application is resumed by an intent, and brought to the foreground when the intent asks for it
    ask(OP_BACKGROUND, 0, "inbox");
    until(100, || state("inbox", 0).state == BG);
    let susp = ask(OP_SUSPEND, 0, "inbox")[0] == 0 && until(100, || frozen_tasks() >= 1);
    let wake = send_through(0, &I::new("view").data("wake").foreground(true));
    let want_wake = I { action: "view".into(), data: "wake".into(), from: "shell".into(), foreground: true, ..Default::default() }.digest();
    let arrived = until(400, || saved("inbox", 0).1 == want_wake);
    let (aw, _) = saved("inbox", 0);
    check("an intent for a suspended application resumes it (the kernel lets it run again), and with `foreground` it is in the foreground when the intent arrives", susp && wake.is_ok() && arrived && aw & (1 << 16) != 0 && aw & (1 << 17) != 0 && state("inbox", 0).state == FG && frozen_tasks() == 0, &alloc::format!("(suspended {susp}, count {:#x}, held {})", aw, frozen_tasks()));
    ask(OP_STOP, 0, "inbox");
    until(300, || !state("inbox", 0).running);
    ask(OP_STOP, 0, "intsend");
    ask(OP_STOP, 0, "badmsg");
    ask(OP_STOP, 0, "notes");
    until(300, || !state("notes", 0).running);
    let sn2 = ask(OP_START, 0, "notes");
    let answered_n2 = until(300, || state("notes", 0).running && saved("notes", 0).1 == 0xFEED);
    let (note, prefs) = (fs::read("/data/programdata/notes/note").unwrap_or_default(), fs::read("/data/programdata/notes/preferences").unwrap_or_default());
    let restored_ok = until(300, || saved("notes", 0).0 & 0x3BFF == 0x3BFF);
    check("... the state it saved at the end (save_state) is handed back to the next instance (restore_state)", restored_ok, &alloc::format!("(answer {:#x} of 0x3bff)", saved("notes", 0).0));
    ask(OP_BACKGROUND, 0, "notes");
    until(100, || state("notes", 0).state == BG);
    let ns = ask(OP_SUSPEND, 0, "notes")[0] == 0 && until(100, || saved("notes", 0).0 & 1024 == 1024);
    ask(OP_RESUME, 0, "notes");
    check("an SDK application is told when it is suspended (on_suspend) and resumed", ns && until(100, || state("notes", 0).state == BG), "");
    check("... what it stored is where the manager keeps the program's directory, and survives a restart (the launch counter went from 1 to 2)", sn2[0] == 0 && answered_n2 && note == b"remember the milk" && prefs == b"launches=2\n", &alloc::format!("(prefs {:?})", core::str::from_utf8(&prefs).unwrap_or("?")));
    check("uninstalling a program removes its data", ask(OP_UNINSTALL, 0, "fsa")[0] == 0 && fs::read_dir("/data/programdata/fsa").is_err() && fs::read("/data/programdata/fsb/note.txt").is_ok(), "");

    // ---- notifications (programs/src/notifications.rs): posted by applications, kept by the manager, read by a shade ----
    use metallium_programs::notifications as nt;
    ask(OP_START, 0, "shadecheck");
    let shade_up = until(300, || saved("shadecheck", 0).1 & 0xFFFF == 0xFEED);
    check("a shell client attaches the notification board and sees it empty", shade_up && saved("shadecheck", 0).0 & 0xFF == 0, "");
    ask(OP_START, 0, "notifier");
    let posted = until(600, || saved("notifier", 0).1 & 0xFFFF == 0xFEED);
    let (nw0, nw1) = saved("notifier", 0);
    let want_n = [0u64, 0, 0, 6, 6, 0].iter().enumerate().fold(0u64, |a, (i, v)| a | v << (4 * i));
    check("an application with `permission = notifications` posts; a tap action its manifest does not handle and a title that is too long are refused; cancelling what is not there is harmless", posted && nw0 & 0xFF_FFFF == want_n, &alloc::format!("(outcomes {:#x} of {want_n:#x})", nw0 & 0xFF_FFFF));
    let board_ok = until(300, || { let s = saved("shadecheck", 0); s.0 & 0xFF == 8 && (s.0 >> 16) & 0xFF_FFFF == 109 && (s.0 >> 40) == 2 && (s.0 >> 8) & 0xFF == 1 && s.1 >> 16 & 1 == 1 });
    check("... one application may have eight at once: the oldest that is not ongoing make room (the ongoing one stays), and the shade reads them newest first, the low priority last, with poster, title and text right", board_ok && (nw1 >> 16) & 0xFF == 10, &alloc::format!("(board {:#x}, {} posted)", saved("shadecheck", 0).0, (nw1 >> 16) & 0xFF));
    check("an ongoing notification cannot be dismissed", nt::dismiss(0, "notifier", 2).is_err() && saved("shadecheck", 0).0 & 0xFF == 8, "");
    check("... a notification that is not ongoing can, and the shade is told (it waits for the sequence number, it does not poll)", nt::dismiss(0, "notifier", 109).is_ok() && until(200, || { let s = saved("shadecheck", 0); s.0 & 0xFF == 7 && (s.0 >> 16) & 0xFF_FFFF == 108 }) && nt::dismiss(0, "notifier", 109).is_err(), "");
    let tapped = nt::tap(0, "notifier", 108).is_ok();
    let want_tap = metallium_programs::intents::Intent { action: "opened".into(), data: "n108".into(), from: "shell".into(), foreground: true, ..Default::default() }.digest();
    check("tapping one sends its intent to the poster, as from the shell and with the foreground, and the notification goes", tapped && until(300, || { let (_, w1) = saved("notifier", 0); w1 >> 32 == want_tap & 0xFFFF_FFFF && (w1 >> 24) & 0xFF == 1 }) && until(200, || saved("shadecheck", 0).0 & 0xFF == 6), &alloc::format!("(notifier {:#x})", saved("notifier", 0).1));
    ask(OP_BACKGROUND, 0, "notifier");
    until(100, || state("notifier", 0).state == BG);
    check("tapping an ongoing one that has no action brings the application to the front, and it stays on the board", nt::tap(0, "notifier", 2).is_ok() && until(100, || state("notifier", 0).state == FG) && saved("shadecheck", 0).0 & 0xFF == 6, "");
    check("what the shell is not told about is refused: dismissing or tapping a notification that does not exist", nt::tap(0, "notifier", 77).is_err() && nt::dismiss(0, "nosuchapp", 1).is_err(), "");
    check("the user can switch an application's notifications off: they are removed", nt::block(0, "notifier", true).is_ok() && until(200, || saved("shadecheck", 0).0 & 0xFF == 0), "");
    let again = metallium_programs::intents::send_through(0, &metallium_programs::intents::Intent::new("again"));
    check("... and new ones are refused as blocked (the application is told)", again.is_ok() && until(200, || (saved("notifier", 0).0 >> 24) & 0xF == 4) && saved("shadecheck", 0).0 & 0xFF == 0, &alloc::format!("({:#x})", saved("notifier", 0).0));
    let again = metallium_programs::intents::send_through(0, &metallium_programs::intents::Intent::new("again"));
    check("... until the user switches them on again", nt::block(0, "notifier", false).is_ok() && again.is_ok() && until(200, || saved("shadecheck", 0).0 & 0xFF == 2 && (saved("shadecheck", 0).0 >> 8) & 0xFF == 1 && (saved("shadecheck", 0).0 >> 16) & 0xFF_FFFF == 201), "");
    ask(OP_STOP, 0, "notifier");
    until(300, || !state("notifier", 0).running);
    check("when an application ends, its ongoing notifications go and the others stay; uninstalling it removes the rest", until(200, || saved("shadecheck", 0).0 & 0xFF == 1) && ask(OP_UNINSTALL, 0, "notifier")[0] == 0 && until(200, || saved("shadecheck", 0).0 & 0xFF == 0), &alloc::format!("({:#x})", saved("shadecheck", 0).0));
    ask(OP_STOP, 0, "shadecheck");
    until(300, || !state("shadecheck", 0).running);

    // ---- background tasks (programs/src/tasks.rs): scheduled by an application, run and limited by the manager ----
    use metallium_programs::tasks as tk;
    let task_list = |prog: &str| -> Vec<(u64, u64)> {
        let mut v = Vec::new();
        let mut i = 0;
        while let r @ [0, ..] = call(0, [tk::OP_TASK_LIST, i, 0]).1 {
            if r[1..] == pack(prog).into_tuple() {
                let d = call(0, [tk::OP_TASK_INFO, i, 0]).1;
                v.push((d[1], d[2]));
            }
            i += 1;
        }
        v
    };
    let runs = || fs::read_to_string("/data/programdata/syncer/runs").unwrap_or_default();
    ask(OP_START, 0, "syncer");
    let sched_done = until(300, || saved("syncer", 0).1 == 0xFEED);
    let want_s = [0u64, 3, 2, 0, 0, 0, 4, 0, 0].iter().enumerate().fold(0u64, |a, (i, v)| a | v << (4 * i));
    check("tasks: an application with `permission = tasks` schedules its task abilities; an interval under a minute (sent raw), an ability that is not a task and a fifth schedule are refused; cancelling makes room", sched_done && saved("syncer", 0).0 == want_s, &alloc::format!("(outcomes {:#x} of {want_s:#x})", saved("syncer", 0).0));
    let ran = until(500, || runs() == "1 1");
    check("... a one-time schedule comes due: the manager runs the task, it takes its steps and ends by itself, told which schedule started it, and the schedule is gone", ran && until(200, || !state("syncer", 1).running && state("syncer", 1).exit == 0) && !task_list("syncer").iter().any(|t| (t.0 >> 8) & 0xFF == 1), &alloc::format!("(runs {:?})", runs()));
    let started_slow = until(400, || fs::read("/data/programdata/syncer/slow-started").is_ok());
    let cut = until(600, || fs::read("/data/programdata/syncer/slow-cancelled").is_ok() && !state("syncer", 2).running);
    let slow = task_list("syncer").into_iter().find(|t| (t.0 >> 8) & 0xFF == 4);
    check("... a task that runs past its time (the manifest's `task_seconds`) is told to stop (on_cancel) and ends; its schedule says so and stays for the next interval", started_slow && cut && slow.is_some_and(|t| t.0 & 0xFF == 2 && (t.0 >> 16) & 0xFF == tk::LAST_TIMED_OUT as u64 && t.1 >> 32 == 60), &alloc::format!("({slow:x?})"));
    check("... the schedules are the ones asked for: 4 (slow, every minute), 5 (every hour) and 7, and the manager keeps them on the data partition", task_list("syncer").len() == 3 && fs::read_to_string("/data/tasks.sched").is_ok_and(|t| t.lines().filter(|l| l.starts_with("syncer ")).count() == 3), &alloc::format!("({} listed)", task_list("syncer").len()));
    check("a task ability is not started like the others (no limit would apply): the shell's start is refused", ask(OP_START, 1, "syncer")[0] == 4, "");
    let by_hand = ask(tk::OP_TASK_RUN, 1, "syncer")[0];
    check("... the shell can run one now, under the same rules (schedule id 0)", by_hand == 0 && until(400, || runs() == "2 0"), &alloc::format!("({by_hand}, runs {:?})", runs()));
    let pol = ask(14 | 0x80 << 16, 0, "syncer"); // (OP_POLICY_SET: the user switches its tasks off)
    let off_run = ask(tk::OP_TASK_RUN, 1, "syncer")[0];
    let declared = (ask(13, 0, "syncer")[1] >> 8) & 0x80 != 0;
    ask(14, 0, "syncer");
    check("the user can switch a program's tasks off (its stored policy): then nothing of it runs, by schedule or by hand", pol[0] == 0 && off_run == 4 && declared && ask(tk::OP_TASK_RUN, 1, "syncer")[0] == 0, &alloc::format!("({} {off_run})", pol[0]));
    until(400, || runs() == "3 0");
    ask(OP_STOP, 0, "syncer");
    until(300, || !state("syncer", 0).running && !state("syncer", 1).running && !state("syncer", 2).running);
    // ---- resources and localisation (programs/src/resources.rs, metallium_map::l10n): strings, plurals, numbers and assets for the user's languages ----
    use metallium_programs::resources as rs;
    let before_locales = fs::read_to_string("/data/locale").ok();
    let out = || fs::read_to_string("/data/programdata/polyglot/out.txt").unwrap_or_default();
    let line = |k: &str| out().lines().find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('=')).map(String::from)).unwrap_or_default();
    check("a package whose strings file does not parse is refused at install", ask(OP_INSTALL, 0, "badres")[0] == 2 && !listed("badres"), "");
    let en_set = rs::set_locales_through(0, "en").is_ok();
    ask(OP_START, 0, "polyglot");
    let en = "locale=en\nhello=Hello\nbye=Goodbye\nonly_fr=only_fr\ngreet=Hi Ana!\nf1=1 file\nf3=3 files\nf5=5 files\nf21=21 files\nf1234=1,234 files\nnum=1,234,567.5\nflag=EN\nmissing=no.such\nchanges=0\nat_start=1\n";
    let got_en = until(400, || out() == en);
    check("resources: an application reads its default strings, a filled placeholder, plural forms, a number and an asset from the bundle the manager gave it; a missing key shows as itself; the bundle was in its slot before the program's first instruction (granted into the embryo, slot 28)", en_set && got_en, &alloc::format!("({:?})", out()));
    let set = rs::set_locales_through(0, "de-CH,fr").is_ok();
    let de = "locale=de-CH\nhello=Gr\u{fc}ezi\nbye=Tsch\u{fc}ss\nonly_fr=Bonjour seulement\ngreet=Hi Ana!\nf1=1 Datei\nf3=3 Dateien\nf5=5 Dateien\nf21=21 Dateien\nf1234=1\u{2019}234 Dateien\nnum=1\u{2019}234\u{2019}567.5\nflag=DE\nmissing=no.such\nchanges=1\nat_start=1\n";
    let got_de = until(400, || out() == de);
    check("... when the user changes the languages the running application is told (on_locale_changed) and looks up along the chain: de-CH, then de, then fr, then the defaults; numbers and the translated asset follow", set && got_de, &alloc::format!("({:?})", out()));
    let ru_set = rs::set_locales_through(0, "ru").is_ok();
    let got_ru = until(400, || line("changes") == "2");
    check("... plural forms follow each language's rules (Russian: one, few, many)", ru_set && got_ru && line("f1") == "1 \u{444}\u{430}\u{439}\u{43b}" && line("f3") == "3 \u{444}\u{430}\u{439}\u{43b}\u{430}" && line("f5") == "5 \u{444}\u{430}\u{439}\u{43b}\u{43e}\u{432}" && line("f21") == "21 \u{444}\u{430}\u{439}\u{43b}" && line("hello") == "Hello" && line("flag") == "EN", &alloc::format!("({:?})", out()));
    // a list that is not valid, sent raw past the SDK's own check, is refused by the manager and changes nothing
    use metallium_programs::msg::{OP_MSG_BEGIN, OP_MSG_PART, F_DATA};
    let (a, b) = pack("de_CH");
    let raw = { call(0, [OP_MSG_BEGIN, 0, 0]); call(0, [OP_MSG_PART | F_DATA << 8, a, b]); call(0, [rs::OP_LOCALE_SET, 0, 0]).1[0] };
    check("... a language list that is not valid is refused and nothing changes", raw == 14 && fs::read_to_string("/data/locale").unwrap_or_default() == "ru" && { sleep(30); line("changes") == "2" }, &alloc::format!("({raw})"));
    ask(OP_STOP, 0, "polyglot");
    until(300, || !state("polyglot", 0).running);
    let _ = rs::set_locales_through(0, before_locales.as_deref().map(str::trim).filter(|t| !t.is_empty()).unwrap_or("en"));
    if before_locales.is_none() {
        let _ = fs::remove_file("/data/locale");
    }
    // ---- package updates and rollback (metallium_map::update, in the manager) ----
    const OP_UPDATE: u64 = 46;
    const OP_ROLLBACK: u64 = 47;
    const OP_VERSION: u64 = 48;
    const OP_UPDATE_INFO: u64 = 49;
    let _ = fs::create_dir("/data/programs/incoming");
    let stage = |src: &str| fs::read(&alloc::format!("/system/usr/programs/{src}.map")).is_ok_and(|b| fs::write("/data/programs/incoming/upd.map", &b).is_ok());
    let version = || { let r = ask(OP_VERSION, 0, "upd"); let mut b = [0u8; 16]; b[..8].copy_from_slice(&r[1].to_le_bytes()); b[8..].copy_from_slice(&r[2].to_le_bytes()); String::from(core::str::from_utf8(&b).unwrap_or("?").trim_end_matches('\0')) };
    let vfile = || fs::read_to_string("/data/programdata/upd/version.txt").unwrap_or_default();
    let v2_mark = || fs::read("/data/programdata/upd/v2-was-here").is_ok();
    let uinfo = || ask(OP_UPDATE_INFO, 0, "upd")[1];
    let run_once = |want: &str| -> bool {
        let ok = ask(OP_START, 0, "upd")[0] == 0 && until(400, || vfile() == want);
        ask(OP_STOP, 0, "upd");
        until(300, || !state("upd", 0).running) && ok
    };
    let _ = fs::remove_file("/data/programs/incoming/upd.map");
    check("updates: a program knows its installed version (ctx.identity().version)", ask(OP_INSTALL, 0, "upd")[0] == 0 && version() == "1.0.0" && run_once("1.0.0 1"), &alloc::format!("({:?})", vfile()));
    let older = stage("upd-v0") && ask(OP_UPDATE, 0, "upd")[0] == 11;
    let same = stage("upd") && ask(OP_UPDATE, 0, "upd")[0] == 11;
    ask(OP_START, 0, "upd");
    until(300, || vfile() == "1.0.0 2");
    let running = stage("upd-v2") && ask(OP_UPDATE, 0, "upd")[0] == 4;
    ask(OP_STOP, 0, "upd");
    until(300, || !state("upd", 0).running);
    check("... an older version and the same version are refused, and so is updating a program that runs", older && same && running && version() == "1.0.0", "");
    let up = ask(OP_UPDATE, 0, "upd")[0];
    check("... a newer version signed by the same key goes in: it is on trial, the version before can come back, its data is kept aside, and the staged file is used up", up == 0 && version() == "2.0.0" && uinfo() == 7 && !fs::exists("/data/programs/incoming/upd.map"), &alloc::format!("({up}, {}, info {})", version(), uinfo()));
    check("... the new version runs with the data the old one left", run_once("2.0.0 3") && v2_mark(), &alloc::format!("({:?})", vfile()));
    check("... a second update while one is on trial is refused", stage("upd-v3") && ask(OP_UPDATE, 0, "upd")[0] == 3, "");
    let _ = fs::remove_file("/data/programs/incoming/upd.map");
    let rb = ask(OP_ROLLBACK, 0, "upd")[0];
    check("rollback: the version before comes back, and while the update was on trial so does the data as it was before the update", rb == 0 && version() == "1.0.0" && !v2_mark() && vfile() == "1.0.0 2" && uinfo() == 0 && run_once("1.0.0 3"), &alloc::format!("({rb}, {}, {:?}, info {})", version(), vfile(), uinfo()));
    let up3 = stage("upd-v3") && ask(OP_UPDATE, 0, "upd")[0] == 0 && version() == "3.0.0";
    ask(OP_START, 0, "upd");
    let auto = until(1500, || version() == "1.0.0" && vfile() == "1.0.0 4" && state("upd", 0).running);
    check("... an update that crashes over and over while on trial is rolled back by the manager, and the version before starts in its place", up3 && auto && uinfo() == 0, &alloc::format!("({}, {:?}, running {}, info {})", version(), vfile(), state("upd", 0).running, uinfo()));
    ask(OP_STOP, 0, "upd");
    until(300, || !state("upd", 0).running);
    let up2 = stage("upd-v2") && ask(OP_UPDATE, 0, "upd")[0] == 0;
    ask(OP_START, 0, "upd");
    let kept = until(1600, || uinfo() & 1 == 0);
    ask(OP_STOP, 0, "upd");
    until(300, || !state("upd", 0).running);
    check("... one that runs ten seconds without a crash loop is kept: its trial ends and the data kept aside goes, but the version before can still come back", up2 && kept && uinfo() == 2 && !fs::exists("/data/programs/upd.data"), &alloc::format!("(info {})", uinfo()));
    check("... a rollback after the trial keeps the data as it is", ask(OP_ROLLBACK, 0, "upd")[0] == 0 && version() == "1.0.0" && v2_mark(), "");
    // an update or a rollback cut short (a power cut): the files are left as each step leaves them, and the manager finishes the job before it runs the program
    let v2 = fs::read("/system/usr/programs/upd-v2.map").unwrap_or_default();
    let cut_a = fs::write("/data/programs/upd.trial", b"2.0.0").is_ok() && fs::write("/data/programs/upd.new", &v2).is_ok();
    check("interrupted update, after the new package was written: it is finished (on trial)", cut_a && run_once("2.0.0 6") && version() == "2.0.0" && uinfo() & 1 == 1 && !fs::exists("/data/programs/upd.new"), &alloc::format!("({:?}, {})", vfile(), version()));
    let cut_b = fs::write("/data/programs/upd.rb", b"2.0.0").is_ok() && fs::rename("/data/programs/upd.map", "/data/programs/upd.bad").is_ok();
    check("interrupted rollback, after the version being left was moved aside: it is finished", cut_b && run_once("1.0.0 7") && version() == "1.0.0" && uinfo() == 0 && !fs::exists("/data/programs/upd.bad") && !fs::exists("/data/programs/upd.rb"), &alloc::format!("({:?}, {}, info {})", vfile(), version(), uinfo()));
    let v1 = fs::read("/system/usr/programs/upd.map").unwrap_or_default();
    let cut_c = fs::write("/data/programs/upd.map", &v1).is_ok() && fs::write("/data/programs/upd.trial", b"2.0.0").is_ok() && fs::write("/data/programs/upd.new", &v2).is_ok();
    check("interrupted update, before the installed package was moved aside: it is dropped, the old version stays and is not on trial", cut_c && run_once("1.0.0 8") && version() == "1.0.0" && uinfo() & 1 == 0 && !fs::exists("/data/programs/upd.new") && !fs::exists("/data/programs/upd.trial"), &alloc::format!("({:?}, {}, info {})", vfile(), version(), uinfo()));
    let leftovers = |id: &str| fs::read_dir("/data/programs").map(|l| l.iter().filter(|e| e.name.starts_with(&alloc::format!("{id}."))).count()).unwrap_or(0);
    check("uninstalling a program takes every version and note of it", ask(OP_UNINSTALL, 0, "upd")[0] == 0 && leftovers("upd") == 0, &alloc::format!("({} left)", leftovers("upd")));

    // ---- apps on the screen (apps.rs): the one app in front, which the window service is told; the launcher's list ----
    const OP_HOME: u64 = 50;
    const OP_FRONT: u64 = 55;
    let front = || { let r = ask(OP_FRONT, 0, ""); if r[0] != 0 { String::new() } else { let mut b = [0u8; 16]; b[..8].copy_from_slice(&r[1].to_le_bytes()); b[8..].copy_from_slice(&r[2].to_le_bytes()); String::from(core::str::from_utf8(&b).unwrap_or("?").trim_end_matches('\0')) } };
    let task_of = |id: &str| ask(OP_STATE, 0, id)[1] >> 32;
    let told = || FRONT.load(core::sync::atomic::Ordering::Acquire);
    let applog = |id: &str| fs::read_to_string(&alloc::format!("/data/programdata/{id}/log.txt")).unwrap_or_default();
    let installed = ["wina", "winb", "lnch"].iter().all(|id| ask(OP_INSTALL, 0, id)[0] == 0);
    let sa = ask(OP_START, 0, "wina")[0];
    let a_front = sa == 0 && until(300, || front() == "wina" && told() == task_of("wina") && applog("wina") == "F");
    check("apps on the screen: an app with a window that starts is the one in front, and the window service is told which task that is", have_display && installed && a_front, &alloc::format!("(display {have_display}, front {:?}, told {}, task {}, log {:?})", front(), told(), task_of("wina"), applog("wina")));
    check("... an app may not list or start other apps: only the launcher may", fs::read_to_string("/data/programdata/wina/apps.txt").unwrap_or_default() == "refused", &alloc::format!("({:?})", fs::read_to_string("/data/programdata/wina/apps.txt").unwrap_or_default()));
    let sb = ask(OP_START, 0, "winb")[0];
    let b_front = sb == 0 && until(300, || front() == "winb" && told() == task_of("winb") && state("wina", 0).state == BG && applog("wina") == "FB");
    check("... a second app that starts goes in front, and the first goes to the background by itself (one app in front at a time)", b_front, &alloc::format!("(front {:?}, wina {}, log {:?})", front(), state_name(state("wina", 0).state), applog("wina")));
    let fa = ask(OP_FOREGROUND, 0, "wina")[0] == 0 && until(300, || front() == "wina" && told() == task_of("wina") && state("winb", 0).state == BG);
    check("... bringing the first back to the foreground puts it in front again, and the second goes back", fa, &alloc::format!("(front {:?})", front()));
    let home = ask(OP_HOME, 0, "")[0] == 0 && until(300, || front().is_empty() && told() == 0 && state("wina", 0).state == BG);
    check("... home (the gesture bar's swipe up): the app in front goes to the background, none is in front, and the window service is told none is (the home screen shows)", home, &alloc::format!("(front {:?}, told {}, wina {})", front(), told(), state_name(state("wina", 0).state)));
    use metallium_programs::intents::Intent as WI;
    let viaint = send_through(0, &WI { action: "win.back".into(), target: Some("winb".into()), foreground: true, ..Default::default() }).is_ok();
    let back = viaint && until(400, || applog("winb").ends_with("FXB") && front().is_empty() && told() == 0 && state("winb", 0).state == BG);
    check("... an intent that brings an app to the foreground puts it in front, and an app can leave the screen by itself (back from its last screen)", back, &alloc::format!("(log {:?}, front {:?}, told {})", applog("winb"), front(), told()));
    let wina_task = task_of("wina");
    let sl = ask(OP_START, 0, "lnch")[0];
    let apps = || fs::read_to_string("/data/programdata/lnch/apps.txt").unwrap_or_default();
    let launched = sl == 0 && until(400, || fs::read_to_string("/data/programdata/lnch/launch.txt").unwrap_or_default() == "ok");
    check("the launcher lists the installed apps (programs with windows, not itself or headless ones) and starts one, which comes in front", launched && apps() == "wina:Window app wina,winb:Window app winb" && until(300, || front() == "winb" && told() == task_of("winb")) && state("lnch", 0).state == FG, &alloc::format!("({:?}, front {:?}, launcher {})", apps(), front(), state_name(state("lnch", 0).state)));
    let lfile = |f: &str| fs::read_to_string(&alloc::format!("/data/programdata/lnch/{f}")).unwrap_or_default();
    let want = alloc::format!("winb/{},wina/{}", task_of("winb"), wina_task);
    let recent_ok = until(300, || !lfile("close.txt").is_empty()) && lfile("recent.txt") == want;
    check("... recents: the running apps with their tasks, the one in front last first", recent_ok, &alloc::format!("({:?}, want {:?})", lfile("recent.txt"), want));
    let closed = lfile("close.txt") == "ok" && until(400, || !state("wina", 0).running) && front() == "winb";
    check("... the launcher can close an app (recents' swipe away): it ends, the app in front stays", closed, &alloc::format!("(close {:?}, wina running {}, front {:?})", lfile("close.txt"), state("wina", 0).running, front()));
    for id in ["wina", "winb", "lnch"] {
        ask(OP_STOP, 0, id);
    }
    let gone = until(300, || ["wina", "winb", "lnch"].iter().all(|id| !state(id, 0).running)) && front().is_empty() && told() == 0;
    check("... when the app in front ends, none is in front and the window service is told", gone, &alloc::format!("(front {:?}, told {}, said {} times)", front(), told(), FRONT_TOLD.load(core::sync::atomic::Ordering::Acquire)));

    check("uninstalling a program drops its schedules, kept ones too", ask(OP_UNINSTALL, 0, "syncer")[0] == 0 && task_list("syncer").is_empty() && !fs::read_to_string("/data/tasks.sched").unwrap_or_default().contains("syncer "), "");
    // leave the disk as found: the programs and their data go
    for id in ids {
        ask(OP_STOP, 0, id);
    }
    until(300, || ids.iter().all(|id| !state(id, 0).running));
    for id in ids {
        ask(OP_UNINSTALL, 0, id);
    }
    let _ = String::new();
    failed
});

trait IntoTuple {
    fn into_tuple(self) -> [u64; 2];
}
impl IntoTuple for (u64, u64) {
    fn into_tuple(self) -> [u64; 2] {
        [self.0, self.1]
    }
}
