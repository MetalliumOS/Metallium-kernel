//! `make disk-bench` (`opt/metallium/only=17`): where does a file read spend its time? Measurement only (docs/DRIVER-PLAN.md, stage 0): nothing here changes how
//! anything behaves. It writes the block driver's scratch sectors (100..107) and one file under `/data`, which it deletes again.
//!
//! The pieces, from the bottom:
//!  * the block driver on its own: an empty request (the cost of the IPC alone), then 512 B and 4 KiB reads and writes through the device;
//!  * a whole file through the VFS: a compressed file of the system image (EROFS, LZ4) and a file on `/data` (plain or encrypted, as the machine boots);
//!  * the cipher and the LZ4 decoder on their own, on a 4 KiB block, so the file read can be split into driver, cipher, decompression and the rest;
//!  * starting a program.
//!
//! Every phase also reports how many IPC calls went through each service's endpoint (the kernel's counters, `SYSINFO` page 21).
use crate::bench::{counter, frequency};
use crate::vfs::Vfs;
use crate::*;
use alloc::vec::Vec;

const BLK_BUF_VA: usize = 0x8030_0000;
const VFS_SHM: usize = 0x8034_0000;
/// The services' kernel endpoints (kernel/src/ipc.rs): block driver, system image, data store, VFS.
const SERVICES: [(&str, u64); 4] = [("blk", 2), ("rofs", 3), ("lfs", 4), ("vfs", 5)];

fn us(ticks: u64, freq: u64) -> u64 {
    ticks * 1_000_000 / freq.max(1)
}

/// KiB per second for `bytes` moved in `ticks`.
fn kib_s(bytes: u64, ticks: u64, freq: u64) -> u64 {
    bytes * freq / 1024 / ticks.max(1)
}

/// Calls through each service's endpoint so far (`SYSINFO` page 21, which needs the conductor's Admin capability).
fn traffic() -> [u64; 4] {
    let mut t = [0u64; 4];
    for (i, &(_, e)) in SERVICES.iter().enumerate() {
        let r = sysinfo_at(21, e);
        t[i] = if r[0] as i64 == 0 { r[1] } else { u64::MAX };
    }
    t
}

/// "blk 4000 rofs 0 lfs 0 vfs 20": the IPC calls between two `traffic()` readings, per operation.
fn calls(before: [u64; 4], after: [u64; 4], ops: u64) -> alloc::string::String {
    let mut s = alloc::string::String::new();
    for (i, &(name, _)) in SERVICES.iter().enumerate() {
        if before[i] == u64::MAX || after[i] == u64::MAX {
            return alloc::string::String::from("calls not readable (no Admin capability)");
        }
        let d = after[i] - before[i];
        if d > 0 {
            s += &alloc::format!("{name} {}.{:02}/op  ", d / ops, d * 100 / ops % 100);
        }
    }
    if s.is_empty() {
        s += "no IPC";
    }
    s
}

fn block(freq: u64) {
    if mem_map(4, BLK_BUF_VA, true) != 0 {
        println!("[client] BENCH block: no block device");
        return;
    }
    let sectors = call(3, [BLK_INFO, 0, 0]).1[0];
    println!("[client] BENCH block device: {} KiB", sectors / 2);
    // (what, request, sectors, first sector, requests): reads walk the system partition (1024..), writes stay in the scratch sectors 100..107
    let runs: [(&str, u64, u64, u64, u64); 4] = [
        ("empty request (BLK_INFO: the IPC round trip, no device)", BLK_INFO, 0, 0, 4000),
        ("read 512 B", BLK_READ, 1, 1024, 2000),
        ("read 4 KiB", BLK_READ, 8, 1024, 2000),
        ("write 4 KiB", BLK_WRITE, 8, 100, 1000),
    ];
    for (what, op, nsec, base, n) in runs {
        let before = traffic();
        let (t0, mut errors) = (counter(), 0u64);
        for i in 0..n {
            let sector = if op == BLK_READ { base + (i * nsec) % 4096 } else { base };
            let (st, r) = call(3, [op, sector, nsec]);
            if st != 0 || (op != BLK_INFO && r[0] != 0) {
                errors += 1;
            }
        }
        let dt = counter() - t0;
        let rate = if nsec > 0 { alloc::format!(", {} KiB/s", kib_s(n * nsec * 512, dt, freq)) } else { alloc::string::String::new() };
        println!("[client] BENCH block {what}: {n} requests, {} ns each{rate}, {errors} errors | {}", dt * 1_000_000_000 / freq.max(1) / n, calls(before, traffic(), n));
    }
    ring_block(freq);
}

/// The same reads through the driver's rings (stage 2): one request at a time, then batches, then one big request.
fn ring_block(freq: u64) {
    use metallium_driver_rt::blkring::{BlkRing, Req};
    // SAFETY: slot 4's 17-page buffer is mapped at BLK_BUF_VA (`block`); nothing else of this task uses its last page.
    let mut ring = unsafe { BlkRing::new(va(BLK_BUF_VA) as *mut u8, 3) };
    // (what, requests per batch, sectors per request, batches)
    let runs: [(&str, usize, u32, u64); 5] = [
        ("ring: read 4 KiB, one request, wait, repeat", 1, 8, 2000),
        ("ring: read 4 KiB x 16 in one batch", 16, 8, 200),
        ("ring: read 32 KiB x 2 in one batch", 2, 64, 200),
        ("ring: read 64 KiB, one request", 1, 128, 200),
        ("ring: read 512 B x 32 in one batch", 32, 1, 100),
    ];
    for (what, per, nsec, batches) in runs {
        let (t0, mut errors) = (counter(), 0u64);
        let mut reqs = alloc::vec::Vec::new();
        for b in 0..batches {
            reqs.clear();
            for k in 0..per as u64 {
                reqs.push(Req { write: false, flush: false, sector: 1024 + (b * per as u64 + k) * nsec as u64 % 4096, offset: (k as u32 * nsec * 512) % 65536, len: nsec * 512, flags: 0 });
            }
            if ring.run(&reqs).is_err() {
                errors += 1;
            }
        }
        let dt = counter() - t0;
        let bytes = batches * per as u64 * nsec as u64 * 512;
        println!("[client] BENCH block {what}: {batches} batches, {} ns per request, {} KiB/s, {errors} errors", dt * 1_000_000_000 / freq.max(1) / (batches * per as u64), kib_s(bytes, dt, freq));
    }
}

/// Read `path` `n` times through the VFS and report per read.
fn read_loop(v: &Vfs, what: &str, path: &str, n: u64, freq: u64) {
    let size = match v.stat(path) {
        Ok((_, s)) => s,
        Err(_) => {
            println!("[client] BENCH file {what}: {path} is not there");
            return;
        }
    };
    let _ = v.read_file(path); // (once to warm anything that warms)
    let before = traffic();
    let (t0, mut bad) = (counter(), 0u64);
    for _ in 0..n {
        if v.read_file(path).map_or(true, |b| b.len() as u64 != size) {
            bad += 1;
        }
    }
    let dt = counter() - t0;
    println!("[client] BENCH file {what}: {} KiB read {n} times, {} us each, {} KiB/s, {bad} bad | {}", size / 1024, us(dt, freq) / n, kib_s(size * n, dt, freq), calls(before, traffic(), n));
}

/// Every file of `/system/bin` read once, one after the other: files the cache has not seen, so every block they need comes from the driver. (The repeated
/// reads above are warm for a cache that holds a whole small file.)
fn cold_reads(v: &Vfs, freq: u64) {
    let list = v.list("/system/bin").unwrap_or_default();
    let names: Vec<&str> = list.lines().filter(|n| !n.is_empty() && !n.ends_with('/')).collect();
    let before = traffic();
    let (t0, mut bytes, mut files) = (counter(), 0u64, 0u64);
    for n in &names {
        if let Ok(b) = v.read_file(&alloc::format!("/system/bin/{n}")) {
            bytes += b.len() as u64;
            files += 1;
        }
    }
    let dt = counter() - t0;
    println!("[client] BENCH file system image, cold: {files} different files, {} KiB in all, read once each: {} us each, {} KiB/s | {}",
        bytes / 1024, us(dt, freq) / files.max(1), kib_s(bytes, dt, freq), calls(before, traffic(), files.max(1)));
}

fn files(freq: u64) {
    let m = mem_map(10, VFS_SHM, true);
    if m != 0 && m != E_INVAL {
        println!("[client] BENCH file: cannot map the VFS page");
        return;
    }
    let v = Vfs::new(9, VFS_SHM);
    read_loop(&v, "system image, LZ4-compressed (/system/usr/share/lorem.txt)", "/system/usr/share/lorem.txt", 20, freq);
    read_loop(&v, "system image, program (/system/bin/hello)", "/system/bin/hello", 40, freq);
    cold_reads(&v, freq);
    // a file on /data, written once and read back
    let data: Vec<u8> = (0..256 * 1024usize).map(|i| (i * 7 % 251) as u8).collect();
    let before = traffic();
    let t0 = counter();
    let w = v.write_file("/data/diskbench.bin", &data);
    let dt = counter() - t0;
    println!("[client] BENCH file write /data/diskbench.bin: 256 KiB written once, {} us, {} KiB/s ({}) | {}", us(dt, freq), kib_s(256 * 1024, dt, freq), if w.is_ok() { "ok" } else { "FAILED" }, calls(before, traffic(), 1));
    if w.is_ok() {
        read_loop(&v, "/data (the store, encrypted or not as booted)", "/data/diskbench.bin", 20, freq);
        let _ = v.unlink("/data/diskbench.bin");
    }
}

/// The cipher and the decompressor on their own, on one 4 KiB block.
fn micro(freq: u64) {
    let (key, id, nonce) = ([7u8; metallium_crypt::KEY_LEN], [1u8; 16], [2u8; 12]);
    let mut blk = alloc::vec![0u8; 4096];
    for (i, b) in blk.iter_mut().enumerate() {
        *b = (i * 13 % 251) as u8;
    }
    let n = 400u64;
    let t0 = counter();
    for i in 0..n {
        let _ = metallium_crypt::seal_block(&key, &id, i, nonce, &mut blk);
    }
    let seal = counter() - t0;
    // seal then open the same block, so the open has something valid to open: its time is the pair minus the seal
    let t1 = counter();
    let mut ok = true;
    for i in 0..n {
        let meta = metallium_crypt::seal_block(&key, &id, i, nonce, &mut blk);
        ok &= metallium_crypt::open_block(&key, &id, i, &meta, &mut blk);
    }
    let pair = counter() - t1;
    let open = pair.saturating_sub(seal);
    println!("[client] BENCH cipher, one 4 KiB block: seal {} ns, open {} ns ({} KiB/s sealing), round trip verified: {}",
        seal * 1_000_000_000 / freq.max(1) / n, open * 1_000_000_000 / freq.max(1) / n, kib_s(4096 * n, seal, freq), ok);
    // LZ4: a 16 KiB text compressed once, then decoded many times
    let text: Vec<u8> = (0..400).flat_map(|i| alloc::format!("Metallium-OS system image, line {i:05}: the quick brown fox\n").into_bytes()).take(16384).collect();
    let mut packed = alloc::vec![0u8; text.len() + text.len() / 16 + 64];
    let plen = match metallium_lz4::compress(&text, &mut packed) {
        Ok(n) => n,
        Err(_) => {
            println!("[client] BENCH lz4: could not compress the sample");
            return;
        }
    };
    let mut out = alloc::vec![0u8; text.len()];
    let reps = 200u64;
    let t2 = counter();
    let mut good = true;
    for _ in 0..reps {
        good &= metallium_lz4::decompress(&packed[..plen], &mut out).map_or(false, |k| k == text.len());
    }
    let dt = counter() - t2;
    println!("[client] BENCH lz4 decode: {} KiB of text (packed to {plen} B), {} us per block, {} KiB/s of output, verified: {}",
        text.len() / 1024, us(dt, freq) / reps, kib_s(text.len() as u64 * reps, dt, freq), good && out == text);
}

pub fn run() {
    let freq = frequency();
    // the virtual counter starts when the machine does: this is boot, kernel start-up and the services, up to this task's first line
    println!("[client] BENCH boot: the conductor is running {} ms after power on", us(counter(), freq) / 1000);
    block(freq);
    files(freq);
    micro(freq);
    programs::start_bench(freq);
    programs::fs_bench();
    println!("[client] BENCH done");
}
