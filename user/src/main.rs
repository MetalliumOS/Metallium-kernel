//! Metallium-OS userspace image. One binary, four roles selected by the role id
//! the kernel passes in x0. Every task gets its own private copy of the image.
#![no_std]
#![no_main]

extern crate alloc;
#[macro_use]
extern crate metallium_driver_rt;
// the desktop, when the image is built with one (`make run-window DESKTOP=<path>`; docs/DESKTOP-INTERFACE.md): linked in with --extern
#[cfg(desktop)]
extern crate metallium_desktop_boot;
pub use metallium_driver_rt::*;

use core::arch::asm;
use core::fmt::{self, Write};
use core::ptr::{read_volatile, write_volatile};

// ---- service protocol ----
const OP_SUM: u64 = 1;
const OP_NOTIFY: u64 = 3;
/// Fence tests (`fence_tests`): w1 = a slot of the server's, w2 = a value (or a second slot).
const OP_FENCE_LATE: u64 = 30; // (a plain message) sleep 20 ticks, then raise the fence in slot w1 to w2
const OP_FENCE_TRY: u64 = 31; // (a call) try to raise the fence in slot w1 to w2: reply [the result]
const OP_FENCE_PARK: u64 = 32; // (a plain message) wait on the fence in slot w1 (at most 5 s), then say how it ended in the fence in slot w2: 50 woken, 100 destroyed, 25 timed out
const OP_PING: u64 = 10;
const OP_CRASH: u64 = 11;

const SERVER_TID: u64 = 1;
const CLIENT_SHM: usize = 0x8020_0000;
const SERVER_SHM: usize = 0x8030_0000;

mod audio;
mod audiod;
mod fwd;
mod modemd;
mod powerd;
mod bench;
mod chaos;
mod console;
mod screen;
mod font;
mod blk;
mod gpu;
mod gputest;
mod fuzz;
mod programs;
mod info;
mod kbd;
mod xhci;
mod greeter;
mod present;
mod logo;
mod shell;
mod termedit;
mod compaction;
mod diskbench;
pub use metallium_driver_rt::{dma, proto, virtio};
// the network service, its driver and the HTTP client live in the networking repository (see its README.md)
pub use metallium_net_services::{httpc, netd, netdrv, netring};
mod gfxbench;
mod heap;
mod ring;
mod sched;
mod storage;
mod vfs;

fn verdict(ok: bool) -> &'static str {
    if ok { "PASS" } else { "FAIL" }
}

fn sum_bytes(p: *const u8, len: usize) -> u64 {
    let mut s = 0u64;
    for i in 0..len {
        // SAFETY: callers pass a mapped range: CLIENT_SHM (one page, `mem_map` checked by the test) or SERVER_SHM, which is read only after a successful mapping (`shm_mapped`) and clamped to 4096 bytes.
        s = s.wrapping_add(unsafe { read_volatile(p.add(i)) } as u64);
    }
    s
}

// ---------------------------------------------------------------------------
// role 0: client / test conductor
// ---------------------------------------------------------------------------
fn client() -> ! {
    println!("[client] online");
    if sysinfo(2)[2] != 0 {
        chaos::run(); // chaos-test mode (make chaos): a different job for the conductor
    }
    // an interactive session (make run-window): no tests, straight to the console
    if sysinfo(2)[1] != 0 && matches!(sysinfo(2)[3], 0 | 16) {
        programs::console_session();
    }
    // development shortcuts (make quick-bench / quick-sched): just one group of tests
    match sysinfo(2)[3] {
        1 => {
            bench::bench_tests();
            exit(0)
        }
        2 => {
            sched::sched_tests();
            exit(0)
        }
        6 => {
            fuzz::conduct();
            exit(0)
        }
        7 => {
            vfs::vfs_tests();
            programs::tests();
            exit(0)
        }
        8 => {
            vfs::vfs_tests();
            programs::net_tests();
            exit(0)
        }
        9 => {
            programs::scale_tests(); // make scale: every slot of a table of 1024 tasks
            exit(0)
        }
        18 => {
            gfxbench::run(); // make gfx-bench: the 2D canvas's primitives, timed (Metallium-graphics, docs/DESIGN.md step 4)
            exit(0)
        }
        17 => {
            diskbench::run(); // make disk-bench: where a file read spends its time (docs/DRIVER-PLAN.md, stage 0)
            exit(0)
        }
        15 => {
            programs::tty_test(); // make tty-test: two ttys' buffers and the display driver's switch between them
            exit(0)
        }
        14 => {
            programs::greeter_test(); // make greeter-test: the greeter's screens, driven by the harness
            exit(0)
        }
        13 => {
            programs::session_test(); // make session-test: the session service
            exit(0)
        }
        12 => {
            vfs::table_test(); // make table-test: the directory table of /data
            exit(0)
        }
        11 => {
            vfs::volume_test(); // make volume-test: the data volume's lock
            exit(0)
        }
        10 => {
            // make usb-test: the input driver logs what arrives while the harness types (the machine is stopped from outside); this task waits for input
            // the way a desktop does (`INPUT_WAIT`, up to a second at a time) and says how long each wait took
            let mut timeouts = 0;
            for _ in 0..600 {
                let t0 = ticks();
                let (st, r) = call(14, [proto::input::INPUT_WAIT, 1000, 0]);
                if st != 0 {
                    println!("[wait] call failed: {st}");
                    break;
                }
                let (n, ms) = (r[0] & 0xFF, (ticks() - t0) * 10);
                if n > 0 {
                    println!("[wait] {n} event(s) after {ms} ms");
                    for &w in &r[1..1 + n as usize] {
                        if w & 0xFF == proto::input::ev::TOUCH {
                            let code = (w >> 8) as u16;
                            let phase = ["down", "move", "up", "cancel"][(code >> 4) as usize & 3];
                            println!("[wait] touch {} {phase} {} {} pressure {}", code & 0xF, w >> 32 & 0xFFFF, w >> 48, code >> 8);
                        }
                    }
                } else if timeouts < 2 {
                    timeouts += 1;
                    println!("[wait] nothing after {ms} ms");
                }
            }
            exit(0)
        }
        _ => {}
    }

    // 1. zero-copy shared memory: client fills a page, server sums it in place.
    let r = mem_map(1, CLIENT_SHM, true);
    if r != 0 {
        println!("[client] TEST zero-copy shared memory (map={r}): FAIL");
        exit(1);
    }
    let p = CLIENT_SHM as *mut u8;
    for i in 0..4096 {
        // SAFETY: CLIENT_SHM is the one-page mapping made above (checked: the run exits if it failed); i < 4096.
        unsafe { write_volatile(p.add(i), (i * 7 + 3) as u8) };
    }
    let expect = sum_bytes(p, 4096);
    let slot = cap_grant(1, SERVER_TID, R_MAP);
    let (st, rep) = call(0, [OP_SUM, slot as u64, 4096]);
    println!("[client] TEST zero-copy shared memory (map={r} grant_slot={slot} sum={} expect={expect}): {}",
        rep[1], verdict(r == 0 && st == 0 && rep[0] == 0 && rep[1] == expect));

    // 2. asynchronous send: no reply, returns immediately.
    let st = send(0, [OP_NOTIFY, 42, 0]);
    println!("[client] TEST async IPC_SEND (status={st}): {}", verdict(st == 0));

    // 3. revocation: server's capability + mapping must die with the revoke.
    let n = cap_revoke(1);
    let (st, rep) = call(0, [OP_SUM, slot as u64, 4096]);
    println!("[client] TEST capability revoke (revoked={n} call_status={st} server_err={}): {}",
        rep[1] as i64, verdict(n >= 1 && st == 0 && rep[0] != 0 && rep[1] as i64 == E_BADCAP));

    fence_tests();

    // 3b. a task with the grant right cannot use up the capability nodes: one task may have 40 grants outstanding, and 48
    // nodes stay free for restarts and new programs whatever it does
    let mut granted = 0;
    for _ in 0..8 {
        for target in 1..48u64 {
            if cap_grant(1, target, R_MAP) >= 0 {
                granted += 1;
            }
        }
    }
    let in_use = sysinfo(1)[5];
    cap_revoke(1);
    println!("[client] TEST capability grants are bounded (granted={granted} nodes_in_use={in_use}): {}",
        verdict(granted > 0 && granted <= 40 && in_use <= 254 - 48));

    // 4. driver fault isolation and restart.
    let (_, a) = call(2, [OP_PING, 0, 0]);
    let (_, b) = call(2, [OP_PING, 0, 0]);
    println!("[client] driver served {} then {}", a[0], b[0]);
    let (st, _) = call(2, [OP_CRASH, 0, 0]);
    println!("[client] TEST driver crash surfaces as error (status={st}): {}", verdict(st == E_DEAD));
    let (st, c) = call(2, [OP_PING, 0, 0]);
    println!("[client] TEST driver restarted with fresh state (status={st} served={}): {}",
        c[0], verdict(st == 0 && c[0] == 1));

    // 4b. a huge page count must not wrap around the heap-quota check and eat all of RAM
    // (The sum heap_pages + request only wraps to something small if the task already owns a few pages.)
    let warm = alloc::vec![1u8; 64 * 1024];
    let before = sysinfo(0)[3];
    let r = svc(HEAP_GROW, u64::MAX - 3, 0, 0, 0, 0)[0] as i64;
    let after = sysinfo(0)[3];
    drop(warm);
    println!("[client] TEST HEAP_GROW with a wrapping page count is refused (result {r}, free frames {before} -> {after}): {}",
        verdict(r == E_NOMEM && before.saturating_sub(after) < 64));

    // 5. storage through the userspace virtio-blk driver (shared DMA buffer, zero-copy)
    blk_tests();

    // 6. filesystem servers on top of the block driver (after the program task is done with the shared store)
    vfs::wait_for_program();
    storage::storage_tests();

    // 7. the VFS on top of everything, plus the concurrent program task
    vfs::vfs_tests();
    gputest::gpu_tests();
    info::conductor_start();

    // 8. asynchronous submission/completion rings
    ring::ring_tests();

    // 9. memory pressure, fragmentation and the compaction daemon (leaves memory free again)
    compaction::compaction_tests();
    compaction::swap_tests();
    compaction::swap_stress();
    let (line, ok) = dma::selftest();
    println!("[client] TEST cache maintenance for DMA runs at EL0 (data cache line {line} bytes, clean and flush leave the data intact): {}", verdict(ok));

    // 10. kernel lock scaling: independent IPC pairs
    bench::bench_tests();

    // 10b. the scheduler: slices, real-time reservations, balance across cores, placement by energy
    sched::sched_tests();

    // 10c. programs: SPAWN / WAIT / KILL
    programs::tests();

    // 10d. the network stack, against the host peer
    programs::net_tests();

    // 11. let the CPU-bound worker run (preemption) and the system idle.
    let t0 = ticks();
    sleep(30);
    let t1 = ticks();
    println!("[client] TEST sleep/timer (slept {} ticks): {}", t1 - t0, verdict(t1 - t0 >= 30));

    println!("[client] done");
    exit(0)
}

const BLK_BUF_VA: usize = 0x8030_0000;
const BLK_SECRET_VA: usize = 0x8031_8000; // (the client buffer is 17 pages from 0x8030_0000)

fn blk_call(op: u64, sector: u64, nsec: u64) -> (i64, u64) {
    let (st, r) = call(3, [op, sector, nsec]);
    (st, r[0])
}

fn pattern_ok(buf: *const u8, first_sector: u64, nsec: u64) -> bool {
    for s in 0..nsec {
        for i in 0..512u64 {
            let want = ((first_sector + s) * 31 + i) as u8;
            // SAFETY: `buf` is the 4096-byte block-driver buffer mapped (checked) in `blk_tests`; callers read at most 8 sectors, so s*512 + i < 4096.
            if unsafe { read_volatile(buf.add((s * 512 + i) as usize)) } != want {
                return false;
            }
        }
    }
    true
}

/// The block driver's rings (docs/DRIVER-PLAN.md, stage 2): the same disk through batches of requests in the client's 64 KiB data area.
/// Fences (docs/DRIVER-PLAN.md, stage 7). The conductor makes them from its factory capability (slot 12) and gives the server copies with fewer rights.
fn fence_tests() {
    const R_SIGNAL: u64 = 1;
    const R_AWAIT: u64 = 2;
    let f = fence_create(12, 5);
    let (v0, lower, raise, polled) = (fence_poll(f as u64), fence_signal(f as u64, 3), fence_signal(f as u64, 9), fence_poll(f as u64));
    println!("[client] TEST fence: made at 5, a lower signal leaves it, a higher one raises it ({v0} {lower} {raise} {polled}): {}", verdict(f >= 0 && v0 == 5 && lower == 5 && raise == 9 && polled == 9));

    let t0 = ticks();
    let (now, past) = (fence_wait(f as u64, 9, 0), fence_wait(f as u64, 1, 0));
    let r = fence_wait(f as u64, 100, 6);
    let waited = ticks() - t0;
    println!("[client] TEST fence: a wait for a value already reached returns at once, one for a value that never comes times out ({now} {past} {r} after {waited} ticks): {}",
        verdict(now == 0 && past == 0 && r == E_TIMEDOUT && (6..40).contains(&waited)));

    // another task raises it while we sleep on it: we wake when it does, not before and not at the timeout
    let theirs = cap_grant(f as u64, SERVER_TID, R_SIGNAL);
    let t0 = ticks();
    let sent = send(0, [OP_FENCE_LATE, theirs as u64, 50]);
    let r = fence_wait(f as u64, 50, 300);
    let waited = ticks() - t0;
    println!("[client] TEST fence: a task asleep on a fence wakes when another raises it ({sent} {r} after {waited} ticks, value {}): {}", fence_poll(f as u64),
        verdict(theirs >= 0 && sent == 0 && r == 0 && (15..100).contains(&waited) && fence_poll(f as u64) == 50));

    // rights: a copy that only waits cannot raise it; one that only signals cannot read it
    let wait_only = cap_grant(f as u64, SERVER_TID, R_AWAIT);
    let (st, rep) = call(0, [OP_FENCE_TRY, wait_only as u64, 99]);
    let signal_only_reads = call(0, [OP_FENCE_TRY, theirs as u64, 60]).1[0];
    println!("[client] TEST fence: a capability that only waits cannot signal ({st} {}), one that only signals can ({}), value {}: {}", rep[0] as i64, signal_only_reads as i64,
        fence_poll(f as u64), verdict(st == 0 && rep[0] as i64 == E_PERM && signal_only_reads == 60 && fence_poll(f as u64) == 60));

    // destroying a fence tells whoever sleeps on it: the server parks on a second one, we revoke it and read the result in a third
    let (g, done) = (fence_create(12, 0), fence_create(12, 0));
    let (park, report) = (cap_grant(g as u64, SERVER_TID, R_AWAIT), cap_grant(done as u64, SERVER_TID, R_SIGNAL));
    let sent = send(0, [OP_FENCE_PARK, park as u64, report as u64]);
    sleep(5); // (long enough for the server to be asleep on it)
    let revoked = svc(CAP_REVOKE, g as u64, 1, 0, 0, 0)[0] as i64; // (with the flag for the capability itself: it is the one the fence lives under)
    let r = fence_wait(done as u64, 1, 100);
    let how = fence_poll(done as u64);
    let after = fence_wait(g as u64, 1, 1);
    println!("[client] TEST fence: revoking it wakes the task asleep on it with 'destroyed' ({sent} {revoked} {r} result {how}, a wait on it afterwards {after}): {}",
        verdict(sent == 0 && revoked >= 1 && r == 0 && how == 100 && after == E_BADCAP));
    // (give back the slots: the tests after this one look for free ones, and the copies in the server's table go with their originals)
    for s in [f, done] {
        svc(CAP_REVOKE, s as u64, 1, 0, 0, 0);
    }
}

fn blk_ring_tests(buf: *mut u8) {
    use metallium_driver_rt::blkring::{BlkRing, Error, Req};
    use metallium_driver_rt::dring::status;
    // SAFETY: `buf` is the client's 17-page block-driver buffer mapped read-write at BLK_BUF_VA (`blk_tests`); nothing else of this task uses its last page.
    let mut ring = unsafe { BlkRing::new(buf, 3) };
    let rd = |sector, offset, len| Req { write: false, flush: false, sector, offset, len, flags: 0 };
    let wr = |sector, offset, len| Req { write: true, flush: false, sector, offset, len, flags: 0 };
    let at = |off: usize, i: usize| {
        // SAFETY: tests only read inside the 64 KiB data area (offsets below 65536).
        unsafe { read_volatile(buf.add(off + i)) }
    };
    let put = |off: usize, i: usize, v: u8| {
        // SAFETY: as `at`, writing.
        unsafe { write_volatile(buf.add(off + i), v) }
    };

    // eight one-sector reads, each to its own place, answered in whatever order
    let reqs: [Req; 8] = core::array::from_fn(|s| rd(100 + s as u64, 0x4000 + s as u32 * 512, 512));
    let r = ring.run(&reqs);
    let ok = (0..8).all(|s| (0..512).all(|i| at(0x4000 + s * 512, i) == ((100 + s as u64) * 31 + i as u64) as u8));
    println!("[client] TEST blk rings: eight one-sector reads in one batch come back right ({r:?}): {}", verdict(r.is_ok() && ok));

    // write through the ring, read with the plain call
    for s in 0..8usize {
        for i in 0..512 {
            put(0x8000 + s * 512, i, ((100 + s as u64) * 17 + i as u64) as u8);
        }
    }
    let r = ring.run(&[wr(100, 0x8000, 4096)]);
    let (st, d) = blk_call(BLK_READ, 100, 8);
    let ok = (0..8u64).all(|s| (0..512u64).all(|i| at(0, (s * 512 + i) as usize) == ((100 + s) * 17 + i) as u8));
    println!("[client] TEST blk rings: a write through the ring is on the disk for the one-request call ({r:?} {st}/{d}): {}", verdict(r.is_ok() && st == 0 && d == 0 && ok));
    // a flush: answered when the disk has it (at once when the disk has no write cache); its other fields must be 0
    let r = ring.run(&[Req::FLUSH]);
    let after_write = ring.run(&[wr(100, 0x8000, 4096), Req::FLUSH]);
    let odd = ring.run(&[Req { sector: 8, len: 512, ..Req::FLUSH }]);
    println!("[client] TEST blk rings: a flush is answered, alone and after a write; a flush that names a sector is refused ({r:?} {after_write:?} {odd:?}): {}",
        verdict(r.is_ok() && after_write.is_ok() && odd == Err(Error::Status(status::BAD_RANGE))));
    // (put the usual pattern back for the tests that follow)
    for s in 0..8u64 {
        for i in 0..512u64 {
            put(0, (s * 512 + i) as usize, ((100 + s) * 31 + i) as u8);
        }
    }
    let (st, _) = blk_call(BLK_WRITE, 100, 8);
    println!("[client] TEST blk rings: the scratch sectors are back to their pattern ({st}): {}", verdict(st == 0));

    // one request of 64 KiB, and more requests in a batch than the ring holds
    let t0 = bench::counter();
    let r = ring.run(&[rd(0, 0, 65536)]);
    let dt = bench::counter() - t0;
    let magic = b"METAL-OS-DISK v1";
    println!("[client] TEST blk rings: one request reads 64 KiB ({r:?}, {} us): {}", dt * 1_000_000 / bench::frequency().max(1), verdict(r.is_ok() && (0..magic.len()).all(|i| at(0, i) == magic[i])));
    let many: [Req; 80] = core::array::from_fn(|k| rd(100 + (k % 8) as u64, (k % 16) as u32 * 4096 + (k % 8) as u32 * 512, 512));
    let r = ring.run(&many);
    let ok = (0..80).all(|k| (0..512).all(|i| at((k % 16) * 4096 + (k % 8) * 512, i) == ((100 + (k % 8) as u64) * 31 + i as u64) as u8));
    println!("[client] TEST blk rings: 80 requests in one batch, more than the ring holds ({r:?}): {}", verdict(r.is_ok() && ok));

    // requests a client must not be able to make: each is refused, none touches anything, and the ring still works afterwards
    let sectors = call(3, [BLK_INFO, 0, 0]).1[0];
    let bad: [(&str, Req, u16); 6] = [
        ("length not a whole sector", rd(100, 0, 513), status::BAD_RANGE),
        ("no length", rd(100, 0, 0), status::BAD_RANGE),
        ("starts outside the data area", rd(100, 65536, 512), status::BAD_RANGE),
        ("ends outside the data area", rd(100, 65024, 1024), status::BAD_RANGE),
        ("offset and length overflow", rd(100, u32::MAX - 100, 4096), status::BAD_RANGE),
        ("past the end of the disk", rd(sectors - 1, 0, 1024), status::BAD_RANGE),
    ];
    let mut all = true;
    for (what, req, want) in bad {
        let r = ring.run(&[req]);
        let good = r == Err(Error::Status(want));
        if !good {
            println!("[client]   {what}: got {r:?}");
        }
        all &= good;
    }
    let r = ring.run(&[rd(u64::MAX - 2, 0, 1024)]);
    all &= r == Err(Error::Status(status::BAD_RANGE));
    let r = ring.run(&[rd(100, 0, 4096)]);
    println!("[client] TEST blk rings: malformed requests are refused one by one and the ring keeps working ({r:?}): {}", verdict(all && r.is_ok()));

    // a client that scribbles on its own ring page: the driver notices, does not follow it anywhere, and serves the client again once the page is sane
    // SAFETY: the ring page is the last page of the mapped 17-page buffer; offset 0x40 is the submission ring's producer index (dring's layout), a 4-aligned word.
    unsafe { write_volatile(buf.add(65536 + 0x40) as *mut u32, u32::MAX) };
    send(3, [BLK_KICK, 0, 0]);
    let (st, d) = blk_call(BLK_READ, 100, 8); // (this call is answered after the driver has looked at the ring)
    let alive = st == 0 && d == 0 && pattern_ok(buf, 100, 8);
    // SAFETY: as above.
    unsafe { write_volatile(buf.add(65536 + 0x40) as *mut u32, 0) };
    let r = ring.run(&[rd(100, 0x2000, 4096)]);
    println!("[client] TEST blk rings: a garbage index in the client's own ring does not hurt the driver, and the ring works again once it is sane ({alive} {r:?}): {}", verdict(alive && r.is_ok()));

    // a doorbell sent as a call (the syscall fuzzer found that this once left the caller waiting for ever)
    let (st, _) = call(3, [BLK_KICK, 0, 0]);
    println!("[client] TEST blk rings: a kick sent as a call is answered, not waited on for ever (status {st}): {}", verdict(st == 0));

    // the driver crashes with a mix of reads and writes in flight: the client sees no error, and the disk has what was written (stage 4)
    sleep(310); // (the restart budget, as below)
    for s in 0..4usize {
        for i in 0..512 {
            put(0x6000 + s * 512, i, ((104 + s as u64) * 17 + i as u64) as u8);
        }
    }
    let armed = call(3, [BLK_CRASH_ARM, 0, 0]).1[0];
    let mix: [Req; 8] = core::array::from_fn(|k| if k % 2 == 0 { rd(100 + (k / 2) as u64, 0x7000 + (k as u32 / 2) * 512, 512) } else { wr(104 + (k / 2) as u64, 0x6000 + (k as u32 / 2) * 512, 512) });
    let r = ring.run(&mix);
    let reads_ok = (0..4).all(|s| (0..512).all(|i| at(0x7000 + s * 512, i) == ((100 + s as u64) * 31 + i as u64) as u8));
    let (st, d) = blk_call(BLK_READ, 104, 4);
    let wrote_ok = (0..4u64).all(|s| (0..512u64).all(|i| at(0, (s * 512 + i) as usize) == ((104 + s) * 17 + i) as u8));
    for s in 0..8u64 {
        for i in 0..512u64 {
            put(0, (s * 512 + i) as usize, ((100 + s) * 31 + i) as u8);
        }
    }
    let (st2, _) = blk_call(BLK_WRITE, 100, 8);
    println!("[client] TEST blk rings: the driver crashes with four reads and four writes in flight, the client sees no error and the disk has the writes (armed {armed}, {r:?}, reads {reads_ok}, writes {wrote_ok}, {st}/{d}, {st2}): {}",
        verdict(armed == 0 && r.is_ok() && reads_ok && wrote_ok && st == 0 && d == 0 && st2 == 0));

    // a request the device never answers: the driver's per-request watchdog restarts it, and the client, after waiting, starts over and is served
    // (the kernel restarts a driver five times in a row at most, a streak that ends after three quiet seconds; this test is one more restart than the suite had before)
    sleep(310);
    ring.set_patience(150);
    let r = ring.run(&[Req { flags: metallium_driver_rt::proto::blk::FLAG_TEST_STALL, ..rd(100, 0, 4096) }]);
    let r2 = ring.run(&[rd(100, 0x3000, 4096)]);
    println!("[client] TEST blk rings: a request the device never answers is caught by the per-request watchdog and the ring works after the restart ({r:?} {r2:?}): {}", verdict(r.is_ok() && r2.is_ok()));

    // typed protocol: a client of another version is refused at attach, with the driver's version, and sends nothing; one of the right version is attached
    use metallium_driver_rt::proto::blk::{ATTACH_VERSION, BLK_ATTACH, VERSION};
    let (st_bad, bad) = call(3, [BLK_ATTACH, VERSION as u64 + 1, 0]);
    let (st_ok, ok) = call(3, [BLK_ATTACH, VERSION as u64, 0]);
    // (the last thing this test does with its ring: a client of version 99 makes a new one of the page)
    // SAFETY: as above; `ring` is not used again.
    let odd = unsafe { BlkRing::new_speaking(buf, 3, 99) };
    let r = { let mut odd = odd; (odd.refused(), odd.run(&[rd(100, 0, 4096)])) };
    println!("[client] TEST blk protocol: a client of another version is refused with the driver's own ({st_bad} {bad:?}), one of ours is attached ({st_ok} {ok:?}), and the refused one sends nothing ({r:?}): {}",
        verdict(st_bad == 0 && bad[0] == ATTACH_VERSION && bad[2] == VERSION as u64 && st_ok == 0 && ok[0] == 0 && ok[1] != 0 && ok[2] == VERSION as u64
            && r == (Some(VERSION), Err(Error::Version(VERSION)))));
}

fn blk_tests() {
    let m = mem_map(4, BLK_BUF_VA, true);
    if m != 0 {
        println!("[client] TEST virtio-blk: no block device (map={m}): FAIL");
        return;
    }
    let buf = va(BLK_BUF_VA) as *mut u8;

    // read sector 0 of the disk image
    let (st, dev_status) = blk_call(BLK_READ, 0, 1);
    let magic = b"METAL-OS-DISK v1";
    // SAFETY: `buf` is the mapped 4096-byte buffer (checked in `blk_tests`); i < 16.
    let ok = (0..magic.len()).all(|i| unsafe { read_volatile(buf.add(i)) } == magic[i]);
    println!("[client] TEST virtio-blk read sector 0 (status={st}/{dev_status}): {}", verdict(st == 0 && dev_status == 0 && ok));

    // write 8 sectors, clobber the buffer, read them back
    for s in 0..8u64 {
        for i in 0..512u64 {
            // SAFETY: `buf` is the mapped 4096-byte buffer; s < 8 and i < 512, so the offset is < 4096.
            unsafe { write_volatile(buf.add((s * 512 + i) as usize), ((100 + s) * 31 + i) as u8) };
        }
    }
    let (st1, d1) = blk_call(BLK_WRITE, 100, 8);
    for i in 0..4096 {
        // SAFETY: `buf` is the mapped 4096-byte buffer; i < 4096.
        unsafe { write_volatile(buf.add(i), 0) };
    }
    let (st2, d2) = blk_call(BLK_READ, 100, 8);
    let ok = pattern_ok(buf, 100, 8);
    println!("[client] TEST virtio-blk write+readback 4 KiB (status={st1}/{d1} {st2}/{d2}): {}",
        verdict(st1 == 0 && d1 == 0 && st2 == 0 && d2 == 0 && ok));

    // crash the driver mid-service; data must survive on the device
    let (st, _) = blk_call(BLK_CRASH, 0, 0);
    println!("[client] TEST blk driver crash surfaces as error (status={st}): {}", verdict(st == E_DEAD));
    for i in 0..4096 {
        // SAFETY: `buf` is the mapped 4096-byte buffer; i < 4096.
        unsafe { write_volatile(buf.add(i), 0) };
    }
    let (st, d) = blk_call(BLK_READ, 100, 8);
    let ok = pattern_ok(buf, 100, 8);
    println!("[client] TEST data survives blk driver restart (status={st}/{d}): {}", verdict(st == 0 && d == 0 && ok));

    blk_ring_tests(buf);

    // a device that never answers: the driver's watchdog notices, the driver is restarted
    let (st, _) = blk_call(BLK_STALL, 0, 0);
    println!("[client] TEST a block device that never answers is caught by the driver's watchdog, driver restarted (status={st}): {}", verdict(st == E_DEAD));
    let (st, d) = blk_call(BLK_READ, 100, 8);
    println!("[client] TEST the block driver serves requests again after the watchdog restart (status={st}/{d}): {}", verdict(st == 0 && d == 0));

    // a driver that makes its device DMA outside its grant: the IOMMU must stop it
    // The conductor fills a page the driver was never granted with a marker. If the device could
    // read it, the marker would land on disk sector 200.
    const MARKER: &[u8] = b"SECRET-NOT-FOR-IO";
    let secret = va(BLK_SECRET_VA) as *mut u8;
    let mapped = mem_map(6, BLK_SECRET_VA, true) == 0;
    if mapped {
        for i in 0..4096 {
            // SAFETY: `secret` is BLK_SECRET_VA, mapped (`mapped` checked) from capability slot 6, which is one 4096-byte page; i < 4096.
            unsafe { write_volatile(secret.add(i), MARKER[i % MARKER.len()]) };
        }
    }
    let (st, _) = blk_call(BLK_EVIL, 200, 1);
    println!("[client] TEST IOMMU stops a driver whose device DMAs outside its granted pages, driver restarted (status={st}): {}", verdict(mapped && st == E_DEAD));
    for i in 0..4096 {
        // SAFETY: `buf` is the mapped 4096-byte buffer; i < 4096.
        unsafe { write_volatile(buf.add(i), 0) };
    }
    let (st, d) = blk_call(BLK_READ, 200, 1);
    // SAFETY: `buf` is the mapped 4096-byte buffer; o + i < 512.
    let leaked = (0..512 - MARKER.len()).any(|o| (0..MARKER.len()).all(|i| unsafe { read_volatile(buf.add(o + i)) } == MARKER[i]));
    println!("[client] TEST the marker page never reached the disk (read back status={st}/{d}): {}", verdict(st == 0 && d == 0 && !leaked));
    for i in 0..4096 {
        // SAFETY: `buf` is the mapped 4096-byte buffer; i < 4096.
        unsafe { write_volatile(buf.add(i), 0) };
    }
    let (st, d) = blk_call(BLK_READ, 100, 8);
    let ok = pattern_ok(buf, 100, 8);
    println!("[client] TEST restarted block driver serves requests again (status={st}/{d}): {}", verdict(st == 0 && d == 0 && ok));
}

// ---------------------------------------------------------------------------
// role 4: virtio-blk driver (virtio 1.x over PCI, one request in flight, IRQ driven)
// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------
// role 1: service task (shared-memory checksum + notifications)
// ---------------------------------------------------------------------------
fn server() -> ! {
    println!("[server] listening");
    let mut shm_mapped = false;
    loop {
        let m = recv(0);
        match m.w[0] {
            OP_SUM => {
                let r = mem_map(m.w[1], SERVER_SHM, false);
                if r != 0 && (r != E_INVAL || !shm_mapped) {
                    // E_INVAL after a successful mapping just means "already mapped by an earlier call"
                    reply([1, r as u64, 0]);
                    continue;
                }
                shm_mapped = true;
                let s = sum_bytes(SERVER_SHM as *const u8, (m.w[2] as usize).min(4096)) /* one page is mapped */;
                reply([0, s, 0]);
            }
            OP_FENCE_LATE => {
                sleep(20);
                fence_signal(m.w[1], m.w[2]);
            }
            OP_FENCE_TRY => {
                reply([fence_signal(m.w[1], m.w[2]) as u64, 0, 0]);
            }
            OP_FENCE_PARK => {
                let r = fence_wait(m.w[1], 1 << 40, 500);
                fence_signal(m.w[2], if r == E_DEAD { 100 } else if r == E_TIMEDOUT { 25 } else { 50 });
            }
            OP_NOTIFY => println!("[server] async notify {} from task {} (call={})", m.w[1], m.sender, m.is_call),
            _ => {
                reply([1, E_INVAL as u64, 0]);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// role 2: "hardware driver" realm: crashes on demand, kernel restarts it
// ---------------------------------------------------------------------------
fn driver() -> ! {
    println!("[driver] up");
    let mut served = 0u64;
    loop {
        let m = recv(0);
        match m.w[0] {
            OP_PING => {
                served += 1;
                reply([served, 0, 0]);
            }
            OP_CRASH => {
                println!("[driver] simulated fault: writing to unmapped MMIO");
                // SAFETY: deliberate fault injection: 0x1000 is below every mapping (images load at 0x8000_0000 or higher), so the store traps and the kernel restarts this driver; that is the test.
                unsafe { write_volatile(0x1000 as *mut u64, 0xDEAD) };
            }
            _ => {
                reply([0, 0, 0]);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// role 3: CPU hog, never yields -> proves timer preemption
// ---------------------------------------------------------------------------
fn worker() -> ! {
    // (a console session has no tests to prove preemption for: the hog would keep one core at 100% for minutes)
    if sysinfo(2)[1] != 0 {
        loop {
            sleep(60000);
        }
    }
    let mut x = 1u64;
    let mut beats = 0;
    loop {
        for i in 0..40_000_000u64 {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(i);
        }
        beats += 1;
        // (only the first few and the last: a heartbeat that comes in the middle of a long test message splits that message)
        if beats <= 5 || beats == 3000 {
            println!("[worker] heartbeat {beats} (tick {}, x={:x})", ticks(), (x >> 40) & 0xff);
        }
        // (long enough to outlive the tests that run before the scheduler tests, which look for it: the suite takes minutes)
        if beats == 3000 {
            exit(0);
        }
    }
}

#[no_mangle]
#[link_section = ".text._start"]
pub extern "C" fn _start(role: u64, arg1: u64) -> ! {
    // The services take their memory where the kernel puts it, and the kernel agrees to nothing else (see `mem_map`).
    // The test programs (conductor, the test server, fuzzer, benchmarks, the monkey, the application) keep explicit addresses.
    if matches!(role, 2 | 4 | 5 | 6 | 7 | 9 | 12 | 13 | 14 | 18 | 19 | 20 | 21 | 22 | 23 | 24 | 25) {
        auto_maps();
    }
    match role {
        0 => client(),
        1 => server(),
        2 => driver(),
        4 => blk::blk_driver(),
        12 => gpu::gpu_driver(),
        13 => info::info_task(),
        22 => info::tty_console_task(),
        23 => info::tty_dispatcher(),
        14 => kbd::kbd_driver(),
        18 => netdrv::net_driver(),
        20 => audiod::audiod(),
        24 => powerd::powerd(),
        25 => modemd::modemd(),
        26 => fwd::fwd(),
        21 => metallium_entropy::rng_driver(),
        19 => netd::netd(),
        15 => chaos::monkey(),
        5 => storage::rofs_server(),
        6 => storage::lfs_server(),
        7 => vfs::vfs_server(),
        9 => compaction::compactd(),
        16 => sched::spinner(arg1),
        17 => fuzz::fuzzer(),
        10 => bench::bench_server(),
        11 => bench::bench_client(arg1),
        8 => vfs::program(),
        _ => worker(),
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    println!("[user] panic: {info}");
    exit(101)
}

#[allow(dead_code)]
fn _unused() {
    let _ = (YIELD, E_DEAD, R_MAP, HEAP_GROW);
}
