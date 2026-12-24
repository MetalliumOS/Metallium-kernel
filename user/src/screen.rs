//! The screen task's session: the terminal, centred on the screen, with the keyboard. There is no windowing system (the old GUI was removed on
//! 2026-11-16; a new one is designed in `docs/`). The command shell draws into a buffer this task owns; this file copies the changed rows to the
//! scanout buffer and asks the display driver to flush them.
use crate::gpu::{H, W};
use crate::proto::input::KBD_POLL;
use crate::shell::{Host, Shell as Terminal};
use crate::*;
use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

const FB_VA: usize = 0xBC00_0000;
/// The backdrop behind the terminal.
const BACKDROP: u32 = 0x101820;

static mut KEYS: Vec<u8> = Vec::new();

fn take_keys() -> Vec<u8> {
    poll_keys();
    // SAFETY: the screen task is single-threaded; the shell and this file never run at the same time.
    unsafe { core::mem::take(&mut *core::ptr::addr_of_mut!(KEYS)) }
}

fn poll_keys() {
    let (st, r) = call(4, [KBD_POLL, 0, 0]);
    if st == 0 {
        for i in 0..r[0].min(16) {
            let k = (r[1 + i as usize / 8] >> (8 * (i % 8))) as u8;
            if k != crate::proto::input::K_ATTENTION {
                // SAFETY: as above.
                unsafe { (*core::ptr::addr_of_mut!(KEYS)).push(k) };
            }
        }
    }
}

/// Copy the terminal's changed rows to the screen and flush them.
fn present(fb: *mut u32, term: &[u32], ox: usize, oy: usize) -> bool {
    let Some((y0, y1)) = crate::console::take_dirty() else { return false };
    let (tw, th) = (crate::console::WIDTH, crate::console::HEIGHT);
    let y1 = y1.min(th);
    for y in y0..y1 {
        // SAFETY: the row lies inside the `W` x `H` scanout buffer (the terminal is centred and smaller than the screen).
        unsafe { core::ptr::copy_nonoverlapping(term.as_ptr().add(y * tw), fb.add((oy + y) * W + ox), tw) };
    }
    crate::present::flush(metallium_surface::Rect::new(ox as i32, (oy + y0) as i32, tw as i32, (y1 - y0) as i32));
    true
}

/// The slot a program manager keeps its display endpoint in (`progmgr.rs` `DISPLAY`).
#[cfg(desktop)]
const MANAGER_DISPLAY_SLOT: u64 = 3;

/// Hand the screen to a desktop, if the image was built with one (`make run-window DESKTOP=<path>`, docs/DESKTOP-INTERFACE.md).
/// `w2` is what `console_session` sends: the display endpoint's slot (bits 0..8), the program manager's task (8..16) and the power
/// right's slot (16..24); `ctl` is the slot of a send capability to the program manager's control endpoint (0 if there is none), so a desktop can install and start programs.
/// Returns only when there is no desktop in the image or no display endpoint to serve it on.
#[cfg(desktop)]
/// Runs the desktop, if the image has one; true when it came back because the user logged out of it (the session is ended here). A desktop that never returns is fine too.
fn desktop(ctl: u64, w2: u64) -> bool {
    let display = session_display(w2);
    if display != 0 {
        println!("[console] handing the screen to the desktop");
        #[allow(unreachable_code)]
        {
            metallium_desktop_boot::metallium_desktop_run(display, 1, 4, 2, FB_VA, ((w2 >> 8) & 0xFF) as u32, (w2 >> 16) & 0xFF, ctl, crate::login::sessions_slot());
            // it came back: the user chose Log out. End the session, and drop this session's display endpoint (the next login makes a new one)
            let _ = svc(6, display, 1, 0, 0, 0); // CAP_REVOKE of our own endpoint
            println!("[console] logged out of the desktop: {}", crate::login::logout());
            return true;
        }
    }
    false
}

/// The display endpoint a session's desktop serves: `w2`'s slot, or (bit 24: the sessions are on) one this console makes now, a send copy of which goes to the session's
/// program manager in the slot it keeps it in. 0 if there is none.
#[cfg(desktop)]
fn session_display(w2: u64) -> u64 {
    let mut display = w2 & 0xFF;
    // bit 24 of `w2`: the sessions are on, so this console makes its own display endpoint and gives its session's program manager a send copy in the slot it keeps it in
    // (the manager has none yet: `sessiond` does not give it the shared one). A boot task may grant to anyone; it holds an endpoint factory in slot 9.
    if (w2 >> 24) & 1 != 0 {
        let manager = (w2 >> 8) & 0xFF;
        let ep = svc(27, 9, 0, 0, 0, 0)[0] as i64; // EP_CREATE
        let granted = ep > 0 && manager != 0 && svc(5, ep as u64, manager, 0b101, MANAGER_DISPLAY_SLOT + 1, 0)[0] as i64 >= 0;
        println!("[console] own display endpoint {ep}, send copy to the manager task {manager} in its slot {MANAGER_DISPLAY_SLOT}: {granted}");
        display = if granted { ep as u64 } else { 0 };
    }
    display
}

/// The window service before anybody is logged in (`metallium_desktop_login`, docs/DESKTOP-INTERFACE.md, *Logging in*): its lock screen is the login screen, and it
/// has the screen from then on (a locked volume's passphrase, a damaged volume, the first account: all its own). Only in the interactive boot, with a session
/// service; elsewhere (no accounts) it returns at once, and the plain prompt asks for a locked volume's passphrase.
#[cfg(desktop)]
pub fn desktop_login(resumed: bool) {
    let interactive = sysinfo(2)[1] != 0 && matches!(sysinfo(2)[3], 0 | 16);
    let sessions = crate::login::sessions_slot();
    if !interactive || sessions == 0 {
        return;
    }
    println!("[console] the window service logs the user in");
    metallium_desktop_boot::metallium_desktop_login(1, 4, 2, FB_VA, crate::login::SL_STORE, sessions, wait_session, resumed);
    println!("[console] no login here (no session service)");
}
#[cfg(not(desktop))]
pub fn desktop_login(_resumed: bool) {}

/// For the window service, once somebody logged in at its login screen: wait for the conductor to hand this console the session (`INFO_CONSOLE`, as `info_task` does), and
/// give the desktop what it needs: `[display endpoint, program manager, power right, control endpoint]`.
#[cfg(desktop)]
fn wait_session() -> [u64; 4] {
    loop {
        let m = recv(0);
        match m.w[0] {
            crate::info::INFO_CONSOLE => {
                reply([0, 0, 0]);
                crate::login::note_active();
                let (ctl, w2) = (m.w[1], m.w[2]);
                let display = session_display(w2);
                println!("[console] the session has the screen: display endpoint {display}");
                return [display, (w2 >> 8) & 0xFF, (w2 >> 16) & 0xFF, ctl];
            }
            crate::info::INFO_START | crate::info::INFO_CARD => {
                reply([0, 0, 0]);
            }
            _ => {
                reply([1, 0, 0]);
            }
        }
    }
}
#[cfg(not(desktop))]
fn desktop(_ctl: u64, _w2: u64) -> bool {
    false
}

/// The terminal's pixels, made once: a console that goes back to the login screen and starts again must not leave a buffer behind each time.
static mut TERM: Option<&'static mut [u32]> = None;

/// Run the console until the user logs out (which returns); without a session service it does not return.
pub fn run(facts: crate::info::Facts, ctl: u64, w2: u64) {
    if desktop(ctl, w2) {
        return;
    }
    if mem_map(2, FB_VA, true) != 0 {
        println!("[console] cannot map the framebuffer");
        exit(1)
    }
    let fb = va(FB_VA) as *mut u32;
    let (tw, th) = (crate::console::WIDTH, crate::console::HEIGHT);
    // SAFETY: the screen task is single-threaded; nothing else touches `TERM`, and the buffer it holds is used only by the shell started below, which is gone when this returns.
    let term_buf: &'static mut [u32] = unsafe { (*core::ptr::addr_of_mut!(TERM)).take() }.unwrap_or_else(|| Box::leak(vec![0u32; tw * th].into_boxed_slice()));
    term_buf.fill(crate::console::themed(crate::console::BG));
    let (ox, oy) = (W.saturating_sub(tw) / 2, H.saturating_sub(th) / 2);
    // SAFETY: the scanout buffer is `W * H` words.
    unsafe { core::slice::from_raw_parts_mut(fb, W * H) }.fill(BACKDROP);
    crate::present::flush_all();
    // SAFETY: `term_buf` is leaked, so it lives for ever; it holds `tw * th` (WIDTH * HEIGHT) words and nothing else uses it.
    let mut shell = unsafe { Terminal::new(term_buf.as_mut_ptr(), facts, Host { keys: take_keys, idle: || sleep(1) }) };
    shell.progmgr = (ctl != 0).then_some(ctl);
    shell.start();
    println!("[console] up: terminal only, no windowing system");
    let mut last_active = 0u64;
    loop {
        if shell.logout {
            println!("[console] logged out");
            // SAFETY: as above.
            unsafe { *core::ptr::addr_of_mut!(TERM) = Some(core::slice::from_raw_parts_mut(term_buf.as_mut_ptr(), tw * th)) };
            return;
        }
        let shown = present(fb, term_buf, ox, oy);
        let keys = take_keys();
        let typed = !keys.is_empty();
        for k in keys {
            shell.typed(k);
        }
        if shown || typed {
            last_active = ticks();
        }
        if !shown && !typed {
            if ticks().wrapping_sub(last_active) < 25 {
                sleep_us(500);
            } else {
                sleep(1);
            }
        }
    }
}
