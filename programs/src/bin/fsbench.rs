#![no_std]
#![no_main]
extern crate alloc;
use alloc::vec;
use metallium_programs::fs::*;
use metallium_programs::*;

// fsbench <r|w|k> <path> <bytes per call, 0 = all the session holds> <times>: reads `path` (r) or writes 160 KiB to it (w; k keeps the file, w removes it afterwards) `times` times through the
// program's own file session, and exits with the microseconds that took (`make disk-bench`, docs/DRIVER-PLAN.md stage 5d).
fn counter() -> u64 {
    let v: u64;
    // SAFETY: ISB and the EL0-readable virtual counter (the kernel enables EL0 access); only the output register is written.
    unsafe { core::arch::asm!("isb", "mrs {}, cntvct_el0", out(reg) v) };
    v
}

fn frequency() -> u64 {
    let v: u64;
    // SAFETY: CNTFRQ_EL0 is readable at EL0; only the output register is written.
    unsafe { core::arch::asm!("mrs {}, cntfrq_el0", out(reg) v) };
    v
}

fn number(s: Option<&str>) -> usize {
    s.and_then(|s| s.bytes().try_fold(0usize, |a, b| if b.is_ascii_digit() { Some(a * 10 + (b - b'0') as usize) } else { None })).unwrap_or(0)
}

program!("fsbench", |c| {
    let (Some(mode), Some(path)) = (c.argv(1), c.argv(2)) else { return 999 };
    set_io_limit(number(c.argv(3)));
    let times = number(c.argv(4)).max(1);
    let Ok(fs) = Fs::open() else { return 998 };
    let mut buf = vec![0u8; 160 * 1024];
    for (i, b) in buf.iter_mut().enumerate() {
        *b = (i * 31 + i / 251) as u8;
    }
    let t0 = counter();
    for _ in 0..times {
        if mode != "r" {
            let Ok(fd) = fs.open_file(path, O_WRITE | O_CREATE | O_TRUNC) else { return 997 };
            if fs.write(fd, &buf) != Ok(buf.len()) || fs.close(fd).is_err() {
                return 996;
            }
        } else {
            let Ok(fd) = fs.open_file(path, O_READ) else { return 995 };
            loop {
                match fs.read(fd, &mut buf) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(_) => return 994,
                }
            }
            let _ = fs.close(fd);
        }
    }
    let us = (counter() - t0) * 1_000_000 / frequency().max(1);
    if mode == "w" {
        let _ = fs.unlink(path);
    }
    us
});
