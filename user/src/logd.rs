//! The log keeper (role 31): copies the kernel's log from its ring in memory to files in `/data/logs`, so a log outlives a freeze, a restart by the power button or a flat battery.
//! Only while "Enable logs" in Developer options is on, which it is not until somebody turns it on. Every start of the machine (and every switching on) gets a file of its own, `log-<number>.txt`, the highest number being the newest; the last [`KEEP`] files stay. What is new is written, and made durable,
//! every [`EVERY`]: a machine that stops dead loses at most that much. A computer on the USB cable finds them in "internal storage" under `logs` (`mtpd.rs`).
//!
//! The platform shares the ring read only (slot 7): a 12-byte header (signature, the offset the next byte goes to, bytes used; 32-bit little-endian words), then the text.

use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::read_volatile;
use core::sync::atomic::{fence, Ordering::SeqCst};
use metallium_driver_rt::{cap_info, mem_map, sleep, va};

use crate::vfs::{Vfs, O_CREATE, O_WRITE};

pub const DIR: &str = "/data/logs";
/// There while "Enable logs" (Settings > Developer options) is on: the session service makes and removes it. Off, nothing is written.
const SWITCH: &str = "/data/keep-logs";
const SL_VFS_EP: u64 = 5;
const SL_VFS_PAGE: u64 = 6;
const SL_LOG: u64 = 7;
const VFS_AT: usize = 0x8020_0000;
const LOG_AT: usize = 0xA000_0000;
const HEADER: usize = 12;
/// Between two writes, in 10 ms ticks.
const EVERY: u64 = 200;
const KEEP: usize = 10;
/// A longer log goes on in the next file.
const MAX_FILE: u64 = 4 << 20;

struct Ring {
    capacity: usize,
    /// The offset of the first byte not yet written to a file.
    next: usize,
}

impl Ring {
    fn word(i: usize) -> usize {
        // SAFETY: a word of the mapped header; the kernel writes it at any time, so volatile.
        unsafe { read_volatile((va(LOG_AT) + 4 * i) as *const u32) as usize }
    }

    /// Start with all there is: from the start of the machine, unless the ring has gone round (one byte less than a full ring, which would look empty).
    fn rewind(&mut self) {
        let used = Self::word(2).min(self.capacity - 1);
        self.next = (Self::word(1) + self.capacity - used) % self.capacity;
    }

    /// What came since `next`, and the offset after it. (A ring that went all the way round in between loses that round: 256 KiB in 2 s has not been seen.)
    fn new_text(&self) -> (Vec<u8>, usize) {
        let end = Self::word(1) % self.capacity;
        fence(SeqCst);
        let n = (end + self.capacity - self.next) % self.capacity;
        // SAFETY: inside the mapped ring (the offset is below its capacity).
        let text = (0..n).map(|i| unsafe { read_volatile((va(LOG_AT) + HEADER + (self.next + i) % self.capacity) as *const u8) }).collect();
        (text, end)
    }
}

fn path(number: u32) -> String {
    alloc::format!("{DIR}/log-{number:05}.txt")
}

/// The numbers of the kept files, oldest first.
fn numbers(v: &Vfs) -> Vec<u32> {
    let names = v.list(DIR).unwrap_or_default();
    let mut all: Vec<u32> = names.lines().filter_map(|n| n.strip_prefix("log-")?.strip_suffix(".txt")?.parse().ok()).collect();
    all.sort_unstable();
    all
}

/// Add to the end of a file; closing it makes it durable.
fn append(v: &Vfs, path: &str, text: &[u8]) -> Result<u64, i64> {
    let size = v.stat(path).map_or(0, |s| s.1);
    let fd = v.open(path, O_WRITE | O_CREATE)?;
    let wrote = v.seek(fd, size).and_then(|()| v.write(fd, text));
    v.close(fd)?;
    wrote?;
    Ok(size + text.len() as u64)
}

pub fn logd() -> ! {
    let pages = cap_info(SL_LOG).2 as usize;
    if mem_map(SL_LOG, LOG_AT, false) != 0 || mem_map(SL_VFS_PAGE, VFS_AT, true) != 0 || pages == 0 {
        println!("[logd] no log ring or no file page: the log is not kept");
        loop {
            sleep(60000);
        }
    }
    let mut ring = Ring { capacity: pages * 4096 - HEADER, next: 0 };
    let v = Vfs::new(SL_VFS_EP, va(VFS_AT));
    // the file being written, while the switch is on
    let mut file: Option<u32> = None;
    let (mut told, mut tidy) = (false, false);
    loop {
        let on = v.stat(SWITCH).is_ok();
        if !on && file.take().is_some() {
            println!("[logd] switched off: the log is no longer kept");
        }
        if on && file.is_none() {
            if v.stat(DIR).is_err() {
                let _ = v.mkdir(DIR);
            }
            let number = numbers(&v).last().map_or(1, |n| n + 1);
            ring.rewind();
            println!("[logd] keeping the log in {}", path(number));
            (file, told, tidy) = (Some(number), false, true);
        }
        if let Some(number) = file {
            let (text, end) = ring.new_text();
            if !text.is_empty() {
                match append(&v, &path(number), &text) {
                    Ok(size) => {
                        ring.next = end;
                        if size >= MAX_FILE {
                            file = Some(number + 1);
                            tidy = true;
                        }
                        told = false;
                    }
                    // (tried again with the next round; said once, or the line itself would be new text for ever)
                    Err(e) if !told => {
                        println!("[logd] {} was not written: {e}", path(number));
                        told = true;
                    }
                    Err(_) => {}
                }
            }
            if core::mem::take(&mut tidy) {
                let all = numbers(&v);
                for &old in &all[..all.len().saturating_sub(KEEP)] {
                    let _ = v.unlink(&path(old));
                }
            }
        }
        sleep(EVERY);
    }
}
