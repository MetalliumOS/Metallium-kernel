//! The ability model: how a program written for the program manager (`progmgr`) learns what state it is in.
//!
//! `progmgr` starts an ability as an ordinary program and gives it two capabilities: slot 0, a read-only *board* (one
//! shared page with a state word for every running ability) and slot 1, a send capability to the manager's
//! program-facing endpoint (which only accepts `save`). The numeric argument is the ability's board entry. The manager
//! changes the entry's state and wakes the ability with `WAKE_WORD`; the ability sleeps on the entry's sequence word
//! (`WAIT_WORD` with a timeout) and calls the matching method of [`Ability`]. Nothing is polled between changes.
//!
//! Lifecycle: `on_create` (once; given what the previous instance saved if it was restarted) → `on_foreground` /
//! `on_background` any number of times (UI abilities), `on_suspend` / `on_resume` while in the background → `on_destroy` (once, then the ability returns and ends). A service
//! ability never sees foreground or background. `on_tick` runs every `tick_interval()` ticks while the ability lives.
//! An ability that does not leave within the grace period after `on_destroy` was requested is killed.
use crate::sync::atomic::{AtomicU32, Ordering};
use crate::thread::wait_word;

/// Board and program-endpoint slots of an ability.
pub const BOARD_SLOT: u64 = 0;
pub const PROGRAM_EP_SLOT: u64 = 1;

pub const ST_STOPPED: u32 = 0;
/// A service ability that runs.
pub const ST_CREATED: u32 = 1;
pub const ST_FOREGROUND: u32 = 2;
pub const ST_BACKGROUND: u32 = 3;
/// `progmgr` has asked the ability to end.
pub const ST_DESTROYING: u32 = 4;
/// Too many crashes: `progmgr` gave up.
pub const ST_FAILED: u32 = 5;
/// A background UI ability the manager has asked to be quiet (`on_suspend` ran): no ticks, no async work, until the manager resumes it. Cooperative: the program is not stopped by the kernel.
pub const ST_SUSPENDED: u32 = 6;

/// Board layout: `ENTRIES` entries of `ENTRY` bytes.
pub const ENTRIES: usize = 16;
pub const ENTRY: usize = 32;
pub const O_STATE: usize = 0;
pub const O_SEQ: usize = 4;
pub const O_SAVED0: usize = 8;
pub const O_SAVED1: usize = 16;
pub const O_RESTORED: usize = 24;

/// The program-facing endpoint's one operation.
pub const OP_SAVE: u64 = 9;

pub trait Ability {
    fn on_create(&mut self, _restored: Option<(u64, u64)>) {}
    fn on_foreground(&mut self) {}
    fn on_background(&mut self) {}
    fn on_destroy(&mut self) {}
    /// The manager suspends the (background) ability: release what is not needed, stop work. No `on_tick` and no async tasks run until `on_resume`.
    fn on_suspend(&mut self) {}
    /// Back from suspension (into the background, or straight to the foreground: `on_foreground` follows).
    fn on_resume(&mut self) {}
    fn on_tick(&mut self) {}
    /// An intent for this ability (`intents.rs`): the manager put it in the mailbox and woke the ability; it is acknowledged when this returns.
    fn on_intent(&mut self, _intent: crate::intents::Intent) {}
    /// The user changed the languages (`resources.rs`): text shown from now on should be looked up again.
    fn on_locale_changed(&mut self) {}
    fn tick_interval(&self) -> u64 {
        10
    }
    /// Run the application's pending work (its async tasks, see `async_rt`) and say when it needs to run next: `Some(deadline)` in ticks, or `None` for "when woken". Called
    /// after every callback and before every sleep.
    fn poll(&mut self) -> Option<u64> {
        None
    }
    /// Checked after every callback: `true` makes the ability end (after `on_destroy`), as if the manager had stopped it.
    fn wants_exit(&self) -> bool {
        false
    }
}

/// Keep two words for the next instance of this ability: if it is restarted after a crash, `on_create` receives them.
/// (Kept in `progmgr`'s memory, so they survive a crash of the ability but not a restart of the manager.)
/// The program manager's op that says "on_suspend has run": it freezes the program (`FREEZE`) when it still wants it suspended.
const OP_SUSPENDED: u64 = 20;

pub fn save(a: u64, b: u64) -> bool {
    matches!(crate::call(PROGRAM_EP_SLOT, [OP_SAVE, a, b]), (0, r) if r[0] == 0)
}

/// Exit codes of `run` when the program was not started by the program manager.
pub const NOT_MANAGED: u64 = 200;

pub fn run<A: Ability>(mut a: A, entry: u64) -> u64 {
    let base = crate::map_anywhere(BOARD_SLOT, false);
    if base < 0 || entry as usize >= ENTRIES {
        return NOT_MANAGED;
    }
    let e = (base as usize + entry as usize * ENTRY) as *const u8;
    // SAFETY: the board is one mapped page and `entry` is below ENTRIES; the words are only read here.
    let word = |o: usize| unsafe { &*(e.add(o) as *const AtomicU32) };
    let (state, seq, intent_counter) = (word(O_STATE), word(O_SEQ), word(crate::msg::O_INTENT));
    let mail = (base as usize + crate::msg::MAIL_BASE + entry as usize * crate::msg::MAIL_SIZE) as *const u8;
    let mut last_intent = 0u32; // (the manager sets the counter to 0 before it starts an ability)
    // SAFETY: as above: O_SAVED0/O_SAVED1 (8 and 16) are 8-aligned offsets inside this 32-byte entry of the mapped page, read-only here; progmgr wrote them before releasing O_RESTORED, which was just Acquire-loaded.
    let restored = (word(O_RESTORED).load(Ordering::Acquire) != 0).then(|| unsafe { (*(e.add(O_SAVED0) as *const u64), *(e.add(O_SAVED1) as *const u64)) });
    crate::async_rt::set_wake_also(seq);
    let mut locale_seq = crate::resources::locale_seq();
    a.on_create(restored);
    let mut shown = 0u32;
    let mut suspended = false;
    let mut last_tick = crate::ticks();
    loop {
        if a.wants_exit() {
            a.on_destroy();
            return 0;
        }
        let s = seq.load(Ordering::Acquire);
        match state.load(Ordering::Acquire) {
            ST_DESTROYING | ST_STOPPED | ST_FAILED => {
                a.on_destroy();
                return 0;
            }
            ST_SUSPENDED if !suspended => {
                suspended = true;
                a.on_suspend();
                // now the manager may stop the program for good (the kernel holds back every thread until it resumes it); an answer comes when it goes on
                let _ = crate::call(PROGRAM_EP_SLOT, [OP_SUSPENDED, 0, 0]);
            }
            st @ (ST_FOREGROUND | ST_BACKGROUND) if suspended => {
                suspended = false;
                a.on_resume();
                // (the manager resumes into the background, or straight to the foreground; either is reported once)
                shown = st;
                if st == ST_FOREGROUND {
                    a.on_foreground();
                }
            }
            st @ (ST_FOREGROUND | ST_BACKGROUND) if st != shown => {
                shown = st;
                if st == ST_FOREGROUND {
                    a.on_foreground()
                } else {
                    a.on_background()
                }
            }
            _ => {}
        }
        // the user's languages changed (the manager rewrote them in the bundle and woke us): told once, when they are stable again
        if !suspended {
            if let Some(ls) = crate::resources::locale_seq() {
                if ls & 1 == 0 && Some(ls) != locale_seq {
                    // (a bundle seen for the first time is not a change: the manager puts it in place before the start, but a program run by hand has none at first)
                    let first = locale_seq.is_none();
                    locale_seq = Some(ls);
                    if !first {
                        a.on_locale_changed();
                        continue;
                    }
                }
            }
        }
        // an intent in the mailbox: handled here, then acknowledged so the next one can follow
        let c = intent_counter.load(Ordering::Acquire);
        if c != last_intent && !suspended {
            // The manager sets the state the sender asked for and then writes the intent, and both may have happened since the state was read above: the
            // ability is told of that change first (an app brought to the front by an intent must be in front when it handles it).
            let st = state.load(Ordering::Acquire);
            if matches!(st, ST_FOREGROUND | ST_BACKGROUND) && st != shown {
                continue;
            }
            last_intent = c;
            // SAFETY: `mail` is this entry's mailbox inside the mapped board page (MAIL_SIZE bytes); the manager wrote it before it raised the counter read above (Acquire), and writes the next one only after the acknowledgement.
            let intent = unsafe { crate::intents::read_mailbox(mail) };
            a.on_intent(intent);
            let _ = crate::call(PROGRAM_EP_SLOT, [crate::msg::OP_INTENT_ACK, 0, 0]);
            continue; // (the handler may have changed what the loop looks at)
        }
        // the application's own work (async tasks) runs before every sleep; the sleep ends at the next tick or the next timer, whichever is first
        if suspended {
            // nothing runs while suspended: sleep until the manager changes the state
            wait_word(seq, s, 0);
            last_tick = crate::ticks();
            continue;
        }
        let next_tick = last_tick + a.tick_interval().max(1);
        let wake = a.poll().map_or(next_tick, |d| d.min(next_tick));
        wait_word(seq, s, wake.saturating_sub(crate::ticks()).max(1));
        if crate::ticks() >= next_tick {
            last_tick = crate::ticks();
            a.on_tick();
        }
    }
}

/// `ability!("name", |ctx| Value)`: declare a program whose abilities implement [`Ability`].
#[macro_export]
macro_rules! ability {
    ($name:expr, $make:expr) => {
        $crate::program!($name, |c| $crate::ability::run(($make)(c), c.arg));
    };
}
