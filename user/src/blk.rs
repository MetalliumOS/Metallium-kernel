//! The block device driver of QEMU's virtio-blk (role 4): the device window, its queue and three buffers (the file servers' and the client's) in shared memory,
//! requests answered one at a time. A machine with a different disk supplies its own `blk.rs`.
use metallium_driver_rt::dring::{self, status, Next, Push, Server};
use metallium_driver_rt::virtio::*;
use metallium_driver_rt::*;

const MMIO_VA: usize = 0x8020_0000; // the device's register BAR
const RING_VA: usize = 0x8021_0000;
const BUF_VA: usize = 0x8022_0000; // rofs, lfs, client: `BUF_STRIDE` apart
const CFG_VA: usize = 0x8026_0000; // read-only copy of the device's PCI config space
/// Descriptors in the queue: the first three are for the one-request calls (`io_at`), the rest in runs of three for the ring requests (`SLOTS` of them).
const QN: u16 = 32;
const SLOTS: usize = 9;
/// Where a ring request's header and status byte live in the queue page: 32 bytes each, after the one-request call's at `OFF_HDR`.
const OFF_SLOT_HDR: usize = 0x440;
/// Pages between one client's buffer and the next: 16 of data and the rings' page (`kernel/src/obj.rs`, `BLK_BUF_PAGES`).
const BUF_STRIDE: usize = 17 * 0x1000;

// request header + status byte live in the queue page, after the rings
/// `VIRTIO_BLK_F_FLUSH` (feature bit 9): the device has a write cache that `VIRTIO_BLK_T_FLUSH` empties.
const F_FLUSH: u32 = 1 << 9;
const T_FLUSH: u32 = 4;
const OFF_HDR: usize = 0x400;
const OFF_STATUS: usize = 0x410;

/// A ring request the device has (or has finished and the completion is waiting for room in the client's ring).
struct Slot {
    client: usize,
    e: dring::Entry,
    /// Where the data is in this task, for the cache maintenance after a read.
    va: usize,
    write: bool,
    deadline: u64,
    /// `Some` once finished: (status, bytes).
    finished: Option<(u16, u32)>,
}

struct Blk {
    pci: virtio::Pci,
    q: virtio::Queue,
    buf_pa: [u64; 3],
    sectors: u64,
    /// The device has a volatile write cache and takes flush requests (`VIRTIO_BLK_F_FLUSH` was negotiated). Without it the device is durable at every write and `OP_FLUSH` has nothing to do.
    flush_ok: bool,
    /// The rings of each client, once the client has sent its first `BLK_KICK` (or after the driver restarted).
    srv: [Option<Server>; 3],
    slots: [Option<Slot>; SLOTS],
    /// The client to look at first next time (round robin).
    rr: usize,
    /// A number that is new every time the driver starts: what `BLK_ATTACH` tells a client, so that it can tell a restart from a slow device.
    instance: u64,
    /// Test only: crash as soon as ring requests are in flight (`BLK_CRASH_ARM`).
    crash_armed: bool,
}

impl Blk {
    /// One synchronous request through one of the client data buffers. Returns the device status byte.
    fn io(&mut self, write: bool, buf: usize, sector: u64, nsec: u64) -> u8 {
        self.io_at(write, self.buf_pa[buf], va(BUF_VA + buf * BUF_STRIDE), sector, nsec)
    }

    /// Like `io`, with the data buffer at an arbitrary physical address (`data_va` = where this task maps it, 0 if it
    /// does not: the cache maintenance is then skipped, which only the deliberately misbehaving test does).
    fn io_at(&mut self, write: bool, data_pa: u64, data_va: usize, sector: u64, nsec: u64) -> u8 {
        self.drain(); // (ring requests share the queue's used ring with this call)
        // SAFETY: the request header and status live at OFF_HDR/OFF_STATUS inside the queue page at RING_VA (mapped read-write in blk_init), above the rings (avail 0x100, used 0x200) so they overlap nothing; the device reads/writes them only after `submit`.
        unsafe {
            let hdr = (va(RING_VA) + OFF_HDR) as *mut u8;
            write_volatile(hdr as *mut u32, write as u32); // VIRTIO_BLK_T_IN=0 / OUT=1
            write_volatile(hdr.add(4) as *mut u32, 0);
            write_volatile(hdr.add(8) as *mut u64, sector);
            write_volatile((va(RING_VA) + OFF_STATUS) as *mut u8, 0xFF);
        }
        let ring_pa = self.q.pa();
        self.q.submit(&[
            virtio::Buf { pa: ring_pa + OFF_HDR as u64, va: va(RING_VA) + OFF_HDR, len: 16, dev_writes: false },
            virtio::Buf { pa: data_pa, va: data_va, len: (nsec * 512) as u32, dev_writes: !write },
            virtio::Buf { pa: ring_pa + OFF_STATUS as u64, va: va(RING_VA) + OFF_STATUS, len: 1, dev_writes: true },
        ]);
        self.wait_done(BLK_WATCHDOG_TICKS);
        // SAFETY: OFF_STATUS is inside the mapped queue page; volatile because the device wrote the byte (the used ring flush in `done` covered the cache).
        unsafe { read_volatile((va(RING_VA) + OFF_STATUS) as *const u8) }
    }

    /// Wait for the device to finish the request in flight. If it does not within `limit` ticks it is
    /// treated as dead: the driver exits, the kernel restarts it, and starting up resets the device.
    fn wait_done(&mut self, limit: u64) {
        // (the interrupt line may be shared with other devices, so a wake-up does not mean this device answered:
        // the deadline is absolute, not restarted by every wake-up)
        let deadline = ticks() + limit;
        loop {
            let left = deadline.saturating_sub(ticks());
            if left == 0 || irq_wait_timeout(6, left) == E_TIMEDOUT {
                println!("[blk] watchdog: the device did not answer within {} ms; restarting the driver", limit * 10);
                exit(1);
            }
            self.pci.ack_isr();
            if self.q.done() {
                return;
            }
        }
    }

    fn ring_page(buf: usize) -> *mut u8 {
        (va(BUF_VA + buf * BUF_STRIDE) + 16 * 0x1000) as *mut u8 // (an offset into a handle only translates within its first 64 KiB)
    }

    /// Attach to a client's rings (or again: after the client started over, the indices are read afresh).
    fn attach(&mut self, buf: usize) {
        // SAFETY: the ring page is the last page of the client's buffer object, which `blk_init` mapped read-write (17 pages from `BUF_VA + buf * BUF_STRIDE`).
        self.srv[buf] = unsafe { Server::open(Self::ring_page(buf), proto::blk::RING_CLASS, buf as u16) }.ok();
    }

    fn busy(&self) -> bool {
        self.slots.iter().any(Option::is_some)
    }

    /// The device's answers to ring requests, and the completions waiting to go to their clients.
    fn reap(&mut self) {
        self.pci.ack_isr();
        while let Some((head, _)) = self.q.next_used() {
            let s = (head as usize).wrapping_sub(3) / 3;
            let Some(Some(slot)) = self.slots.get_mut(s) else { continue }; // (a head we never gave: the device is confused; the watchdog will see it)
            // SAFETY: the status byte of slot `s` is inside the queue page; the device wrote it (flushed first so the cache does not hide that).
            let st = unsafe {
                let a = va(RING_VA) + OFF_SLOT_HDR + 32 * s + 16;
                dma::flush(a, 1);
                read_volatile(a as *const u8)
            };
            if !slot.write {
                dma::flush(slot.va, slot.e.len as usize);
            }
            slot.finished = Some(if st == 0 { (status::OK, slot.e.len) } else { (status::IO, 0) });
        }
        for s in 0..SLOTS {
            let Some(slot) = &self.slots[s] else { continue };
            let Some((st, len)) = slot.finished else { continue };
            let Some(srv) = self.srv[slot.client].as_mut() else {
                self.slots[s] = None; // (the client is gone: nobody to tell)
                continue;
            };
            match srv.cq.push(&slot.e.done(st, len)) {
                Push::Done { wake } => {
                    if wake {
                        wake_word(srv.cq.index_addr(), 1);
                    }
                    self.slots[s] = None;
                }
                Push::Full => {} // (its client is not taking completions: try again next time)
                Push::Corrupt => {
                    self.srv[slot.client] = None;
                    self.slots[s] = None;
                }
            }
        }
    }

    /// Take requests from the clients' rings, one client after the other, and give them to the device.
    fn feed(&mut self) {
        loop {
            let Some(s) = self.slots.iter().position(Option::is_none) else { return };
            let mut got = false;
            for k in 0..3 {
                let c = (self.rr + k) % 3;
                let Some(srv) = self.srv[c].as_mut() else { continue };
                match srv.take() {
                    Next::Empty => {}
                    Next::Corrupt => {
                        println!("[blk] client {c}'s ring is corrupt: reading it again from what it published");
                        self.attach(c);
                    }
                    Next::Request(t) => {
                        self.rr = (c + 1) % 3;
                        self.start(s, c, t.entry);
                        got = true;
                        break;
                    }
                }
            }
            if !got {
                return;
            }
        }
    }

    /// Check one request (it came from a page the client can write) and start it in slot `s`.
    fn start(&mut self, s: usize, client: usize, e: dring::Entry) {
        let write = e.op == proto::blk::OP_WRITE;
        let flush = e.op == proto::blk::OP_FLUSH;
        let bad = if e.op != proto::blk::OP_READ && !write && !flush {
            Some(status::BAD_OP)
        } else if e.buf != 0 {
            Some(status::BAD_BUF)
        } else if flush {
            (e.arg != 0 || e.offset != 0 || e.len != 0).then_some(status::BAD_RANGE)
        } else if e.len == 0 || e.len % 512 != 0 || e.span(proto::blk::DATA_BYTES).is_none() || e.arg.saturating_add(e.len as u64 / 512) > self.sectors {
            Some(status::BAD_RANGE)
        } else {
            None
        };
        let dva = va(BUF_VA + client * BUF_STRIDE) + e.offset as usize;
        // (the test conductor can ask for a request the device is never told about, with a short deadline: the watchdog's own test)
        let stall = e.flags == proto::blk::FLAG_TEST_STALL && client == 2;
        let mut slot = Slot { client, e, va: dva, write: write || flush, deadline: ticks() + if stall { 100 } else { BLK_WATCHDOG_TICKS }, finished: None };
        if let Some(st) = bad {
            slot.finished = Some((st, 0));
            self.slots[s] = Some(slot);
            return;
        }
        if flush && !self.flush_ok {
            slot.finished = Some((status::OK, 0)); // (a disk with no write cache: everything that was answered is already on it)
            self.slots[s] = Some(slot);
            return;
        }
        let hdr = va(RING_VA) + OFF_SLOT_HDR + 32 * s;
        // SAFETY: slot `s < SLOTS`, so the 32 bytes at `OFF_SLOT_HDR + 32 * s` are inside the queue page (0x440 + 9 * 32 < 0x1000), above the rings and the one-request header.
        unsafe {
            write_volatile(hdr as *mut u32, if flush { T_FLUSH } else { write as u32 });
            write_volatile((hdr + 4) as *mut u32, 0);
            write_volatile((hdr + 8) as *mut u64, e.arg);
            write_volatile((hdr + 16) as *mut u8, 0xFF);
        }
        let ring_pa = self.q.pa();
        let (hpa, spa) = (ring_pa + (OFF_SLOT_HDR + 32 * s) as u64, ring_pa + (OFF_SLOT_HDR + 32 * s + 16) as u64);
        self.slots[s] = Some(slot);
        let (header, status_buf) = (virtio::Buf { pa: hpa, va: hdr, len: 16, dev_writes: false }, virtio::Buf { pa: spa, va: hdr + 16, len: 1, dev_writes: true });
        if flush {
            // (no data: a flush is the header and the status)
            self.q.submit_at(3 + 3 * s as u16, &[header, status_buf], !stall);
        } else {
            let data = virtio::Buf { pa: self.buf_pa[client] + e.offset as u64, va: dva, len: e.len, dev_writes: !write };
            self.q.submit_at(3 + 3 * s as u16, &[header, data, status_buf], !stall);
        }
    }

    /// Before sleeping in `recv`: tell every client's ring so, and look once more. `false`: a request arrived, do not sleep.
    fn arm_sleep(&mut self) -> bool {
        let mut ok = true;
        for srv in self.srv.iter_mut().flatten() {
            ok &= srv.sq.prepare_wait();
        }
        ok
    }

    /// Wait until the device has answered everything it has: the one-request calls use the queue's first descriptors and must not share it with ring requests.
    fn drain(&mut self) {
        while self.busy() {
            self.wait_irq();
            self.reap();
        }
    }

    /// Sleep until the device interrupts or the oldest request's deadline: past it, the device is treated as dead (the driver exits and is restarted).
    fn wait_irq(&mut self) {
        let Some(deadline) = self.slots.iter().flatten().filter(|s| s.finished.is_none()).map(|s| s.deadline).min() else { return };
        let left = deadline.saturating_sub(ticks());
        if left == 0 || irq_wait_timeout(6, left) == E_TIMEDOUT {
            if ticks() >= deadline {
                println!("[blk] watchdog: the device did not answer a ring request in time; restarting the driver");
                exit(1);
            }
        }
    }

    /// Test only: a request the device is never told about.
    fn stall(&mut self) {
        let ring_pa = self.q.pa();
        self.q.submit_quiet(&[
            virtio::Buf { pa: ring_pa + OFF_HDR as u64, va: va(RING_VA) + OFF_HDR, len: 16, dev_writes: false },
            virtio::Buf { pa: self.buf_pa[2], va: va(BUF_VA + 2 * BUF_STRIDE), len: 512, dev_writes: true },
            virtio::Buf { pa: ring_pa + OFF_STATUS as u64, va: va(RING_VA) + OFF_STATUS, len: 1, dev_writes: true },
        ]);
        self.wait_done(100);
    }
}

fn blk_init() -> Result<Blk, &'static str> {
    if mem_map(1, MMIO_VA, true) != 0 || mem_map(2, RING_VA, true) != 0 || mem_map(7, CFG_VA, false) != 0 {
        return Err("mapping failed");
    }
    // A word wait or wake on a device mapping must be refused (-5), not take the kernel down (SECURITY.md, M3).
    let (w, k) = (svc(32, va(MMIO_VA) as u64, 0, 1, 0, 0)[0] as i64, svc(33, va(MMIO_VA) as u64, 1, 0, 0, 0)[0] as i64);
    println!("[blk] TEST WAIT_WORD and WAKE_WORD on a device mapping are refused (wait {w}, wake {k}): {}", crate::verdict(w == -5 && k == -5));
    let (s1, _, bar_pages, _) = cap_info(1);
    let (s2, ring_pa, _, _) = cap_info(2);
    if s1 != 0 || s2 != 0 {
        return Err("cap_info failed");
    }
    let mut buf_pa = [0u64; 3];
    for i in 0..3 {
        // slots 3..5: buffers for rofs, lfs and the test client
        if mem_map(3 + i as u64, BUF_VA + i * BUF_STRIDE, true) != 0 {
            return Err("buffer mapping failed");
        }
        let (s, pa, _, _) = cap_info(3 + i as u64);
        if s != 0 {
            return Err("cap_info failed");
        }
        buf_pa[i] = pa;
    }
    // SAFETY: the BAR and config-space mappings the kernel gave this driver (`bar_pages` pages at MMIO_VA / CFG_VA, per its facts).
    let pci = unsafe { virtio::Pci::open(va(MMIO_VA), bar_pages as usize * 4096, va(CFG_VA), 0x1042) }?;
    let taken = pci.start_opt(0, F_FLUSH)?; // resets the device: also discards any state a crashed predecessor left behind
    // The DMA page outlives a crashed driver: wipe stale avail/used indices so the
    // device cannot replay the previous instance's requests.
    // SAFETY: RING_VA is the 4096-byte queue page mapped read-write just above; nothing (device included) uses it yet because `pci.queue` has not run.
    unsafe { core::ptr::write_bytes(va(RING_VA) as *mut u8, 0, 4096) };
    let q = pci.queue_sized(0, QN, va(RING_VA), ring_pa)?;
    pci.driver_ok();
    let sectors = pci.config32(0) as u64 | (pci.config32(4) as u64) << 32;
    Ok(Blk { pci, q, buf_pa, sectors, flush_ok: taken & F_FLUSH != 0, srv: [None, None, None], slots: [const { None }; SLOTS], rr: 0, instance: fresh_instance(), crash_armed: false })
}

/// A number that differs between one start of the driver and the next: the tick, and the hardware counter (which ticks a million times faster).
fn fresh_instance() -> u64 {
    let c: u64;
    // SAFETY: the EL0-readable virtual counter; only the output register is written.
    unsafe { core::arch::asm!("mrs {}, cntvct_el0", out(reg) c) };
    (ticks() << 40) ^ c ^ 1
}

fn buf_for(sender: u64) -> Option<usize> {
    match sender {
        5 => Some(0), // rofs-server
        6 => Some(1), // lfs-server
        0 => Some(2), // test client
        _ => None,
    }
}

pub fn blk_driver() -> ! {
    println!("[blk] driver starting");
    let mut blk = match blk_init() {
        Ok(b) => b,
        Err(e) => {
            println!("[blk] init failed: {e}");
            exit(1)
        }
    };
    println!("[blk] virtio-blk ready: {} sectors{}", blk.sectors, if blk.flush_ok { ", write cache with flush" } else { ", no write cache" });
    loop {
        blk.reap();
        blk.feed();
        if blk.crash_armed && blk.busy() {
            println!("[blk] simulated fault with ring requests in flight");
            // SAFETY: deliberate fault injection, as for `BLK_CRASH`: 0x2000 is below every mapping, so the store traps and the kernel restarts the driver.
            unsafe { write_volatile(0x2000 as *mut u64, 0xBAD) };
        }
        if blk.busy() {
            // the device has work: take control messages that are waiting, then sleep until it answers
            while let Some(m) = try_recv(0) {
                handle(&mut blk, m);
            }
            blk.wait_irq();
            continue;
        }
        if !blk.arm_sleep() {
            continue; // a request came in while the rings were being armed
        }
        let m = recv(0);
        handle(&mut blk, m);
    }
}

fn handle(blk: &mut Blk, m: Msg) {
    {
        match m.w[0] {
            BLK_KICK => {
                // a plain message: the sender's ring has requests, or is new (attached now, read by the loop)
                if let Some(buf) = buf_for(m.sender) {
                    if blk.srv[buf].is_none() {
                        blk.attach(buf);
                    }
                }
                if m.is_call {
                    reply([0, 0, 0]); // (a kick is a plain message, but whoever sends it as a call must not be left waiting)
                }
            }
            BLK_ATTACH if m.w[1] != proto::blk::VERSION as u64 => {
                // a client built for another version of the protocol: no rings for it, and the version it can look up
                reply([proto::blk::ATTACH_VERSION, 0, proto::blk::VERSION as u64]);
            }
            BLK_ATTACH => {
                if let Some(buf) = buf_for(m.sender) {
                    if blk.srv[buf].is_none() {
                        blk.attach(buf);
                    }
                    reply([0, blk.instance, proto::blk::VERSION as u64]);
                } else {
                    reply([1, 0, 0]);
                }
            }
            BLK_CRASH_ARM => {
                if m.sender == 0 {
                    blk.crash_armed = true;
                    reply([0, 0, 0]);
                } else {
                    reply([1, 0, 0]); // the conductor's test tool
                }
            }
            BLK_READ | BLK_WRITE => {
                let (sector, nsec) = (m.w[1], m.w[2]);
                if nsec == 0 || nsec > 8 || sector.saturating_add(nsec) > blk.sectors {
                    reply([1, 0, 0]);
                    return;
                }
                // Each client may only use its own DMA buffer; the sender id is set by the kernel.
                let Some(buf) = buf_for(m.sender) else {
                    reply([1, 0, 0]);
                    return;
                };
                let st = blk.io(m.w[0] == BLK_WRITE, buf, sector, nsec);
                reply([st as u64, nsec * 512, 0]);
            }
            BLK_EVIL | BLK_CRASH if m.sender != 0 => {
                reply([1, 0, 0]); // fault injection is the test conductor's tool: found by the syscall fuzzer
            }
            BLK_EVIL => {
                // Ask the device to read kernel memory and write it to the disk. The kernel's
                // IOMMU confines the device to the pages this driver holds; the access faults
                // and the kernel restarts us, so this never replies.
                // The target is the page just past our last buffer: not ours, and (given how the
                // kernel allocates) the shared page the test conductor filled with a marker.
                let target = blk.buf_pa[2] + BUF_STRIDE as u64;
                println!("[blk] misbehaving: pointing the device at memory outside my grant ({target:#x})");
                let st = blk.io_at(true, target, 0, m.w[1], 1);
                reply([st as u64, 0, 0]); // only reached if the DMA was NOT blocked
            }
            BLK_INFO => {
                reply([blk.sectors, 0, 0]);
            }
            BLK_STALL => {
                if m.sender != 0 {
                    reply([1, 0, 0]); // the conductor's test tool
                    return;
                }
                println!("[blk] test: submitting a request without telling the device");
                blk.stall(); // exits through the watchdog; never replies
            }
            BLK_CRASH => {
                println!("[blk] simulated fault while a request is in flight");
                // SAFETY: deliberate fault injection: 0x2000 is below every mapping (images load at 0x8000_0000 or higher), so the store traps and the kernel restarts the driver; that is the test.
                unsafe { write_volatile(0x2000 as *mut u64, 0xBAD) };
            }
            _ => {
                reply([1, 0, 0]);
            }
        }
    }
}

