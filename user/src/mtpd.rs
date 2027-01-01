//! The file-transfer service (role 29): a computer on the USB cable sees the logged-in user's shared media folder as the machine's "internal storage" (MTP,
//! `libs/metallium-mtp`). The platform runs the USB pipes and shares their buffers with this task (slot 7: a page of counters, then the buffer from the computer and the
//! one to it, `BUF_PAGES` each); it says in the counter page whether the computer may see the files at all (the switch in Settings, and the phone unlocked).

use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering::SeqCst};
use metallium_driver_rt::{coproc_start, mem_map, sleep, sleep_us, va};
use metallium_mtp::{Files, Link, Lost, Responder, CHUNK};

use crate::vfs::{Vfs, O_CREATE, O_READ, O_TRUNC, O_WRITE};

const SL_VFS_EP: u64 = 5;
const SL_VFS_PAGE: u64 = 6;
const SL_USB: u64 = 7;
const VFS_AT: usize = 0x8020_0000;
const USB_AT: usize = 0xA000_0000;
const BUF_PAGES: usize = 16;
const _: () = assert!(BUF_PAGES * 4096 == CHUNK);
/// The platform call that has the USB code look at the buffers.
const KICK: u64 = 9;
// the counter page's words (the platform's `usbdev.rs` has the same)
const M_ALLOWED: usize = 0;
const M_RESETS: usize = 1;
const M_OUT_SEQ: usize = 2;
const M_OUT_LEN: usize = 3;
const M_OUT_DONE: usize = 4;
const M_IN_SEQ: usize = 5;
const M_IN_LEN: usize = 6;
const M_IN_END: usize = 7;
const M_IN_DONE: usize = 8;

/// The largest file the file system takes.
const MAX_FILE: u64 = 256 << 20;
/// Files and folders a home may hold in all (the session service's quota for the user's own programs; the computer gets no more).
const HOME_ENTRIES: usize = 768;

fn get(i: usize) -> u32 {
    // SAFETY: a word of the mapped counter page; the platform writes it at any time, so volatile.
    unsafe { read_volatile((va(USB_AT) + 4 * i) as *const u32) }
}

fn set(i: usize, v: u32) {
    fence(SeqCst);
    // SAFETY: as `get`.
    unsafe { write_volatile((va(USB_AT) + 4 * i) as *mut u32, v) };
}

struct Usb {
    resets: u32,
    /// Waits since something last came: how hard to wait.
    idle: u32,
}

impl Usb {
    /// Wait until `ready`; `Lost` if the computer started again meanwhile.
    fn wait(&mut self, ready: impl Fn() -> bool) -> Result<(), Lost> {
        loop {
            if get(M_RESETS) != self.resets {
                self.resets = get(M_RESETS);
                set(M_OUT_DONE, get(M_OUT_SEQ));
                coproc_start(KICK);
                return Err(Lost);
            }
            if ready() {
                fence(SeqCst);
                self.idle = 0;
                return Ok(());
            }
            self.idle = self.idle.saturating_add(1);
            match self.idle {
                0..=2000 => sleep_us(100),
                2001..=3000 => sleep(1),
                _ => sleep(10), // (nothing for a good while: ten times a second is enough)
            }
        }
    }
}

impl Link for Usb {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Lost> {
        self.wait(|| get(M_OUT_SEQ) != get(M_OUT_DONE))?;
        let n = (get(M_OUT_LEN) as usize).min(buf.len()).min(CHUNK);
        // SAFETY: the platform filled `n` bytes of the buffer after the counter page and does not touch it until `M_OUT_DONE` says it was taken.
        unsafe { core::ptr::copy_nonoverlapping((va(USB_AT) + 4096) as *const u8, buf.as_mut_ptr(), n) };
        set(M_OUT_DONE, get(M_OUT_SEQ));
        coproc_start(KICK);
        Ok(n)
    }

    fn write(&mut self, data: &[u8], end: bool) -> Result<(), Lost> {
        self.wait(|| get(M_IN_DONE) == get(M_IN_SEQ))?;
        let n = data.len().min(CHUNK);
        // SAFETY: the second buffer, `CHUNK` bytes after the first; the platform does not read it between `M_IN_DONE` catching up and the next `M_IN_SEQ`.
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), (va(USB_AT) + 4096 + CHUNK) as *mut u8, n) };
        set(M_IN_LEN, n as u32);
        set(M_IN_END, end as u32);
        set(M_IN_SEQ, get(M_IN_SEQ).wrapping_add(1));
        coproc_start(KICK);
        Ok(())
    }
}

/// The folder the computer sees beside the user's own: the kept system logs (`logd.rs`), to read and copy only.
const LOGS: &str = "/logs";

fn in_logs(path: &str) -> bool {
    path.strip_prefix(LOGS).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The logged-in user's media folder.
struct Media {
    v: Vfs,
    /// `/data/home/<name>` and the folder in it, set while access is allowed.
    home: String,
    root: String,
}

impl Media {
    fn full(&self, path: &str) -> String {
        if in_logs(path) {
            return alloc::format!("/data{path}");
        }
        let mut p = self.root.clone();
        if path != "/" {
            p.push_str(path);
        }
        p
    }

    /// Files and folders under `dir`.
    fn count(&self, dir: &str, depth: u32) -> usize {
        let names = self.v.list(dir).unwrap_or_default();
        names.lines().map(|n| 1 + n.strip_suffix('/').filter(|_| depth < 8).map_or(0, |d| self.count(&alloc::format!("{dir}/{d}"), depth + 1))).sum()
    }

    fn room(&self) -> bool {
        self.count(&self.home, 0) < HOME_ENTRIES
    }
}

impl Files for Media {
    fn allowed(&mut self) -> bool {
        if get(M_ALLOWED) == 0 {
            return false;
        }
        // (the user who logged in last is the one whose session is unlocked: the platform is only told "allowed" then)
        let name = self.v.read_file("/data/lastuser").unwrap_or_default();
        let Ok(name) = core::str::from_utf8(&name).map(str::trim) else { return false };
        if name.is_empty() || name.contains(['/', '.']) {
            return false;
        }
        self.home = alloc::format!("/data/home/{name}");
        self.root = alloc::format!("{}/media", self.home);
        self.v.stat(&self.root).is_ok() || self.v.mkdir(&self.root).is_ok()
    }

    fn list(&mut self, dir: &str) -> Option<Vec<(String, bool)>> {
        let names = self.v.list(&self.full(dir)).ok()?;
        // (a listing is one page: a name cut off at its end is left out)
        let whole = names.rfind('\n').map_or("", |i| &names[..i]);
        let mut all: Vec<(String, bool)> = whole.lines().map(|n| (String::from(n.trim_end_matches('/')), n.ends_with('/'))).collect();
        if matches!(dir, "/" | "") {
            // (a folder of the user's own by that name is hidden behind the system's)
            all.retain(|(n, _)| n != &LOGS[1..]);
            if self.v.stat(crate::logd::DIR).is_ok() {
                all.push((String::from(&LOGS[1..]), true));
            }
        }
        Some(all)
    }

    fn stat(&mut self, path: &str) -> Option<(bool, u64)> {
        self.v.stat(&self.full(path)).ok().map(|(kind, size)| (kind == 2, size))
    }

    fn open_read(&mut self, path: &str) -> Option<u64> {
        self.v.open(&self.full(path), O_READ).ok()
    }

    fn open_write(&mut self, path: &str) -> Option<u64> {
        if in_logs(path) {
            return None;
        }
        let p = self.full(path);
        if self.v.stat(&p).is_err() && !self.room() {
            return None;
        }
        self.v.open(&p, O_WRITE | O_CREATE | O_TRUNC).ok()
    }

    fn seek(&mut self, fd: u64, to: u64) -> bool {
        self.v.seek(fd, to).is_ok()
    }

    fn read(&mut self, fd: u64, buf: &mut [u8]) -> Option<usize> {
        self.v.read(fd, buf).ok()
    }

    fn write(&mut self, fd: u64, data: &[u8]) -> bool {
        self.v.write(fd, data) == Ok(data.len())
    }

    fn close(&mut self, fd: u64) -> bool {
        self.v.close(fd).is_ok()
    }

    fn remove(&mut self, path: &str) -> bool {
        !in_logs(path) && self.v.unlink(&self.full(path)).is_ok()
    }

    fn mkdir(&mut self, path: &str) -> bool {
        !in_logs(path) && self.room() && self.v.mkdir(&self.full(path)).is_ok()
    }

    fn rename(&mut self, from: &str, to: &str) -> bool {
        !in_logs(from) && !in_logs(to) && self.v.rename(&self.full(from), &self.full(to)).is_ok()
    }

    fn space(&mut self) -> (u64, u64) {
        self.v.space().unwrap_or((0, 0))
    }

    fn max_file(&self) -> u64 {
        MAX_FILE
    }
}

pub fn mtpd() -> ! {
    if mem_map(SL_USB, USB_AT, true) != 0 || mem_map(SL_VFS_PAGE, VFS_AT, true) != 0 {
        println!("[mtpd] no USB buffers or no file page: file transfer is off");
        loop {
            sleep(1000);
        }
    }
    // (a restarted task: whatever the last one had under way is dropped)
    set(M_OUT_DONE, get(M_OUT_SEQ));
    let mut usb = Usb { resets: get(M_RESETS), idle: 0 };
    let mut files = Media { v: Vfs::new(SL_VFS_EP, va(VFS_AT)), home: String::new(), root: String::new() };
    let mut responder = Responder::new();
    coproc_start(KICK);
    println!("[mtpd] ready: file transfer over USB (MTP), off until Settings turns it on");
    loop {
        if responder.serve(&mut usb, &mut files).is_err() {
            responder.reset();
        }
    }
}
