//! Storage servers (each runs as its own restartable task) and the client-side
//! tests for them.
//!
//!   client --IPC--> rofs-server --IPC--> blk-driver --virtio--> disk
//!   client --IPC--> lfs-server  --IPC--> blk-driver
//!
//! Bulk data moves through shared pages (no copies through the kernel); the
//! block driver picks each caller's DMA buffer from the kernel-provided sender id.
use crate::*;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use metallium_driver_rt::blkring::{BlkRing, Req};

// disk layout (must match tools/mkdisk.py)
const ROFS_BASE: u64 = 1024;
/// Where the data partition starts on a disk that does not say (one from before `tools/mkdisk.py` wrote it).
const DEFAULT_LFS_BASE: u64 = 17408;
const LFS_SECTORS: u64 = 11264; // (what the data store gets when the block driver cannot say how big the disk is: the small test disk)

// protocols
const ROFS_READ_RUN: u64 = 33; // like ROFS_READ for the VFS only: up to BULK_BYTES, put in the bulk pages of the VFS link (page 1 on)
const ROFS_READ: u64 = 30; // path in shm[0..256) -> data in shm[256..)
const ROFS_STAT: u64 = 32; // -> reply [0, size, kind(1 file / 2 dir)]
const ROFS_LIST: u64 = 31; // path in shm[0..256) -> '\n'-separated names in shm[256..)
const LFS_PUT: u64 = 40; // w1 = key, 4 KiB block in shm
const LFS_GET: u64 = 41;
/// Read a byte range of a file's blocks in one call: `w1` = the key of the first block, `w2` = the offset in it (bits 0..15) and the length (bits 16..31, at most 4096; the range
/// may run into the next block). The bytes are at the start of the shared page; a hole reads as zeros. Reply: status as for `LFS_GET` (0 for the whole range), epoch, bytes.
const LFS_READ: u64 = 50;
/// Like `LFS_READ` for the VFS only, but up to 16 KiB (`BULK_BYTES`), put in the bulk pages of the VFS link (page 1 on); the reply carries the store's
/// generation. Stage 5b: a sequential reader asks for a run and answers the following reads itself.
const LFS_READ_RUN: u64 = 52;
const BULK_BYTES: usize = 16384;
const LFS_SYNC: u64 = 42; // reply: device_writes, logical_writes
const LFS_CRASH: u64 = 43;
const LFS_DEL: u64 = 44;
const LFS_STAT: u64 = 45; // reply: gc_runs, gc_moved, free_blocks
const LFS_FAIL_GET: u64 = 46; // test hook: the next LFS_GET reports an I/O error
/// Reply: this instance's epoch. Every store instance has its own; a restarted one has a larger one, and has lost
/// every block that was staged but not yet synced. `LFS_SYNC` takes an expected epoch in w[2] and refuses (status 3,
/// nothing synced) if this is not that instance: a client that staged blocks with a predecessor must not be told
/// they are durable because the successor had nothing to sync.
const LFS_EPOCH: u64 = 47;
const LFS_SPACE: u64 = 48; // reply: free blocks, total blocks (4 KiB each)
use metallium_driver_rt::proto::volume::{state, LFS_DOMAIN_CREATE, LFS_DOMAIN_LOCK, LFS_DOMAIN_REMOVE, LFS_DOMAIN_SET_PASSPHRASE, LFS_DOMAIN_STATUS, LFS_DOMAIN_UNLOCK, LFS_SET_PASSPHRASE, LFS_STATUS, LFS_UNLOCK, LOCKED, MORE};
const DATA_OFF: usize = 256;

const SERVER_BUF_VA: usize = 0x8022_0000;
const SERVER_SHM_VA: usize = 0x8024_0000; // (the driver buffer before it is 17 pages)

// ---------------------------------------------------------------------------
// block device access over IPC
// ---------------------------------------------------------------------------
#[derive(Clone, Copy)]
struct BlkDev {
    buf: usize,
    base: u64,
    blocks: u64,
    /// The rings to the block driver (docs/DRIVER-PLAN.md, stage 2): shared by every copy of this device in the server, which runs one request at a time.
    ring: &'static RefCell<BlkRing>,
    /// Read-ahead: the sectors after the last one read (see `Window`). Shared by every copy of the device, like the ring.
    win: &'static RefCell<Windows>,
}

/// What the store reads from the partition is mostly one block after the other (a file written in one go lies in the log in order), and a request for
/// 32 KiB costs little more than one for 4 KiB, so a read that is not in a window fetches the next 32 KiB from where it starts. There are several
/// windows, the one used longest ago giving way: reading a user's file alternates between its data and the blocks with the data's seals (`twin_key`), which
/// lie elsewhere, and with one window each threw the other out (64 KiB read for every 4 KiB of the file). The windows hold the disk's bytes as they are
/// (the ciphertext of an encrypted volume, not a user's files), are all dropped by every write, and a restarted server starts without any, so they can
/// never show anything the disk does not have.
struct Window {
    first: u64,
    /// Sectors held (0: nothing).
    n: u64,
    data: Vec<u8>,
}

const WINDOW_SECTORS: u64 = 64;
const WINDOWS: usize = 4;

/// The windows, the one used last first.
type Windows = [Window; WINDOWS];

fn blk_window() -> &'static RefCell<Windows> {
    Box::leak(Box::new(RefCell::new(core::array::from_fn(|_| Window { first: 0, n: 0, data: alloc::vec![0u8; WINDOW_SECTORS as usize * 512] }))))
}

impl BlkDev {
    /// Retries when the driver dies mid-request: it is restarted by the kernel
    /// and block I/O is idempotent, so replaying is safe.
    fn xfer(&self, op: u64, blk: u64) -> Result<(), ()> {
        if blk >= self.blocks {
            return Err(());
        }
        self.xfer_at(op, blk * 8, 8)
    }
    /// `count` sectors from sector `sector` of this partition, through the driver's buffer (at its start).
    fn xfer_at(&self, op: u64, sector: u64, count: u64) -> Result<(), ()> {
        if count == 0 || count > 128 || sector + count > self.blocks * 8 {
            return Err(());
        }
        if op == BLK_WRITE {
            self.win.borrow_mut().iter_mut().for_each(|w| w.n = 0); // (before the write, so that a failed one cannot leave an old window behind)
        }
        self.run_req(Req { write: op == BLK_WRITE, flush: false, sector: self.base + sector, offset: 0, len: count as u32 * 512, flags: 0 })
    }
    fn run_req(&self, req: Req) -> Result<(), ()> {
        // (the ring client already asks again once after the driver was restarted; a request can be repeated, so a second try is safe)
        for _ in 0..2 {
            match self.ring.borrow_mut().run(&[req]) {
                Ok(()) => return Ok(()),
                Err(metallium_driver_rt::blkring::Error::Status(_) | metallium_driver_rt::blkring::Error::Version(_)) => return Err(()),
                Err(metallium_driver_rt::blkring::Error::NoAnswer) => sleep(2),
            }
        }
        Err(())
    }
    /// Everything written so far is on the disk when this returns (a flush request; the driver answers at once if the disk has no write cache).
    fn flush_disk(&self) -> Result<(), ()> {
        self.run_req(Req::FLUSH)
    }
    /// `nblk` whole blocks from block `blk` of this partition, in one request (at most 16: the driver's data area is 64 KiB).
    fn read_run(&self, blk: u64, nblk: u64, out: &mut [[u8; 4096]]) -> Result<(), ()> {
        if nblk == 0 || nblk > 16 || out.len() < nblk as usize || blk + nblk > self.blocks {
            return Err(());
        }
        self.xfer_at(BLK_READ, blk * 8, nblk * 8)?;
        // SAFETY: `self.buf` is this server's mapped data area of 64 KiB and the transfer, which wrote `nblk * 4096` bytes of it, has finished; `out` holds at least `nblk` blocks.
        unsafe { core::ptr::copy_nonoverlapping(self.buf as *const u8, out.as_mut_ptr() as *mut u8, nblk as usize * 4096) };
        Ok(())
    }
    /// 4096 bytes at sector `sector` (not a multiple of 8: the encrypted volume's blocks are 9 sectors apart).
    fn read_block_at(&self, sector: u64, out: &mut [u8; 4096]) -> Result<(), ()> {
        self.xfer_at(BLK_READ, sector, 8)?;
        // SAFETY: as in `read_block`.
        unsafe { core::ptr::copy_nonoverlapping(self.buf as *const u8, out.as_mut_ptr(), 4096) };
        Ok(())
    }
    fn write_block_at(&self, sector: u64, data: &[u8; 4096]) -> Result<(), ()> {
        // SAFETY: as in `write_block`.
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), self.buf as *mut u8, 4096) };
        self.xfer_at(BLK_WRITE, sector, 8)
    }
    /// `dst.len() / 512` sectors from `sector`, from the window if they are in it, else after fetching the window from `sector` on.
    fn read_cached(&self, sector: u64, dst: &mut [u8]) -> Result<(), ()> {
        let count = (dst.len() / 512) as u64;
        let mut all = self.win.borrow_mut();
        let holds = |w: &Window| w.n > 0 && sector >= w.first && sector + count <= w.first + w.n;
        // (the window that has it, else the one used longest ago; either way it moves to the front)
        let at = all.iter().position(holds).unwrap_or(WINDOWS - 1);
        all[..=at].rotate_right(1);
        let w = &mut all[0];
        if !holds(w) {
            let end = self.blocks * 8;
            if count == 0 || sector + count > end {
                return Err(());
            }
            let n = WINDOW_SECTORS.min(end - sector).max(count);
            w.n = 0;
            self.xfer_at(BLK_READ, sector, n)?;
            // SAFETY: `self.buf` is this server's mapped 64 KiB data area; the transfer wrote its first `n * 512` bytes (`n` at most 64 sectors, the window's size).
            unsafe { core::ptr::copy_nonoverlapping(self.buf as *const u8, w.data.as_mut_ptr(), n as usize * 512) };
            w.first = sector;
            w.n = n;
        }
        let at = ((sector - w.first) * 512) as usize;
        dst.copy_from_slice(&w.data[at..at + dst.len()]);
        Ok(())
    }
    fn read_block(&self, blk: u64, out: &mut [u8; 4096]) -> Result<(), ()> {
        if blk >= self.blocks {
            return Err(());
        }
        self.read_cached(blk * 8, out)
    }
    fn write_block(&self, blk: u64, data: &[u8; 4096]) -> Result<(), ()> {
        // SAFETY: as in `read_block`: `self.buf` is the mapped 4096-byte driver buffer and `data` a separate array; the driver reads it only after `xfer`.
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), self.buf as *mut u8, 4096) };
        self.xfer(BLK_WRITE, blk)
    }
}

impl metallium_lfs::BlockDev for BlkDev {
    fn blocks(&self) -> u64 {
        self.blocks
    }
    fn read(&self, blk: u64, buf: &mut [u8; 4096]) -> Result<(), metallium_lfs::Error> {
        self.read_block(blk, buf).map_err(|_| metallium_lfs::Error::Io)
    }
    fn write(&mut self, blk: u64, buf: &[u8; 4096]) -> Result<(), metallium_lfs::Error> {
        self.write_block(blk, buf).map_err(|_| metallium_lfs::Error::Io)
    }
    fn flush(&mut self) -> Result<(), metallium_lfs::Error> {
        self.flush_disk().map_err(|_| metallium_lfs::Error::Io)
    }
}

// ---------------------------------------------------------------------------
// the encrypted data volume
// ---------------------------------------------------------------------------
// Layout of an encrypted volume (sectors of the data partition): the volume header (`metallium-crypt`, one 4 KiB block: key slots) at 0..8; then every block of
// the store takes 9 sectors: its 4096 bytes of ciphertext and, in a sector of its own, the nonce and tag. The store above sees plain 4 KiB blocks.
const HEADER_SECTORS: u64 = 8;
const PBKDF2_ITERATIONS: u32 = 100_000;

fn random_bytes(out: &mut [u8]) -> bool {
    let mut at = 0;
    while at < out.len() {
        let r = svc(GETRANDOM, 0, 0, 0, 0, 0);
        if r[0] as i64 != 0 {
            return false;
        }
        for w in &r[1..6] {
            for b in w.to_le_bytes() {
                if at < out.len() {
                    out[at] = b;
                    at += 1;
                }
            }
        }
    }
    true
}

/// The machine's own secret, if it has one and this task may ask.
fn device_secret() -> Option<[u8; 32]> {
    let r = svc(DEVICE_SECRET, 0, 0, 0, 0, 0);
    if r[0] as i64 != 0 {
        return None;
    }
    let mut s = [0u8; 32];
    for i in 0..4 {
        s[i * 8..i * 8 + 8].copy_from_slice(&r[i + 1].to_le_bytes());
    }
    Some(s)
}

#[derive(Clone, Copy)]
struct EncDev {
    raw: BlkDev,
    key: [u8; 32],
    id: [u8; 16],
}

impl EncDev {
    fn first(&self, blk: u64) -> u64 {
        HEADER_SECTORS + 9 * blk
    }
}

impl metallium_lfs::BlockDev for EncDev {
    fn blocks(&self) -> u64 {
        (self.raw.blocks * 8).saturating_sub(HEADER_SECTORS) / 9
    }
    fn read(&self, blk: u64, out: &mut [u8; 4096]) -> Result<(), metallium_lfs::Error> {
        use metallium_lfs::Error;
        if blk >= self.blocks() {
            return Err(Error::Io);
        }
        let at = self.first(blk);
        let mut meta = [0u8; metallium_crypt::META_LEN];
        // the block and its metadata sector lie one after the other (and the next blocks after them: the window holds those)
        let mut raw = [0u8; 4608];
        self.raw.read_cached(at, &mut raw).map_err(|_| Error::Io)?;
        out.copy_from_slice(&raw[..4096]);
        let n = meta.len();
        meta.copy_from_slice(&raw[4096..4096 + n]);
        // (a block that was never written, or was torn, or was changed, does not open: the store above treats that as a block that is not valid)
        if metallium_crypt::open_block(&self.key, &self.id, blk, &meta, out) {
            Ok(())
        } else {
            out.fill(0);
            Err(Error::Corrupt)
        }
    }
    fn write(&mut self, blk: u64, buf: &[u8; 4096]) -> Result<(), metallium_lfs::Error> {
        use metallium_lfs::Error;
        if blk >= self.blocks() {
            return Err(Error::Io);
        }
        let mut nonce = [0u8; 12];
        if !random_bytes(&mut nonce) {
            return Err(Error::Io); // (no secure random numbers: nothing is written that could repeat a nonce)
        }
        let mut data = *buf;
        let meta = metallium_crypt::seal_block(&self.key, &self.id, blk, nonce, &mut data);
        let at = self.first(blk);
        // SAFETY: as above: the driver's data area; the block, then the sector of metadata (the metadata first and zeros after it), go out as one request.
        unsafe {
            core::ptr::copy_nonoverlapping(data.as_ptr(), self.raw.buf as *mut u8, 4096);
            core::ptr::write_bytes((self.raw.buf + 4096) as *mut u8, 0, 512);
            core::ptr::copy_nonoverlapping(meta.as_ptr(), (self.raw.buf + 4096) as *mut u8, meta.len());
        }
        self.raw.xfer_at(BLK_WRITE, at, 9).map_err(|_| Error::Io)
    }
    fn flush(&mut self) -> Result<(), metallium_lfs::Error> {
        self.raw.flush_disk().map_err(|_| metallium_lfs::Error::Io)
    }
}

/// The store's device: the partition as it is, or the encrypted view of it.
#[derive(Clone, Copy)]
enum VolDev {
    Plain(BlkDev),
    Enc(EncDev),
}

impl metallium_lfs::BlockDev for VolDev {
    fn blocks(&self) -> u64 {
        match self {
            VolDev::Plain(d) => d.blocks(),
            VolDev::Enc(d) => d.blocks(),
        }
    }
    fn read(&self, blk: u64, buf: &mut [u8; 4096]) -> Result<(), metallium_lfs::Error> {
        match self {
            VolDev::Plain(d) => d.read(blk, buf),
            VolDev::Enc(d) => d.read(blk, buf),
        }
    }
    fn write(&mut self, blk: u64, buf: &[u8; 4096]) -> Result<(), metallium_lfs::Error> {
        match self {
            VolDev::Plain(d) => d.write(blk, buf),
            VolDev::Enc(d) => d.write(blk, buf),
        }
    }
    fn flush(&mut self) -> Result<(), metallium_lfs::Error> {
        match self {
            VolDev::Plain(d) => d.flush(),
            VolDev::Enc(d) => d.flush(),
        }
    }
}

type Store = metallium_lfs::Lfs<VolDev>;

/// One block of the store as a reader may have it, into `tmp`: 0 found, 1 there is no such block (a hole), 2 the store could not tell (an I/O error, or a block that
/// does not open: never a hole), `LOCKED` the block's domain is locked. `last` is the block the previous read answered (see `lfs_server`).
fn fetch_block(fs: &Store, domains: &Domains, key: u64, fail: bool, tmp: &mut [u8; 4096], last: &mut [u8; 4096], last_key: &mut Option<u64>) -> u64 {
    if !fail && *last_key == Some(key) {
        tmp.copy_from_slice(&last[..]);
        return 0;
    }
    *last_key = None;
    match if fail { Err(metallium_lfs::Error::Io) } else { fs.read_block(key, tmp) } {
        Ok(()) => {
            let d = domain_of(key);
            if d != 0 {
                match domains.keys[d] {
                    None => return LOCKED,
                    Some(dk) => {
                        if !open_sealed(fs, &dk, d, key, tmp) {
                            return 2;
                        }
                    }
                }
            }
            last.copy_from_slice(&tmp[..]);
            *last_key = Some(key);
            0
        }
        Err(metallium_lfs::Error::NotFound) => 1,
        Err(_) => 2,
    }
}

/// What the data volume is right now.
enum Vol {
    /// Not encrypted.
    Plain(Store),
    /// Encrypted and locked: the header, and what has been typed so far.
    Locked { header: Box<[u8; metallium_crypt::HEADER_LEN]> },
    /// Encrypted and open.
    Open { fs: Store, header: Box<[u8; metallium_crypt::HEADER_LEN]>, key: [u8; 32] },
    /// Encrypted, but the store does not read: it is never formatted over.
    Damaged,
}

impl Vol {
    fn store(&mut self) -> Option<&mut Store> {
        match self {
            Vol::Plain(fs) | Vol::Open { fs, .. } => Some(fs),
            _ => None,
        }
    }
}

/// Make an encrypted volume on a blank partition: a fresh key, the header with one slot for the machine's secret, and an empty store.
fn create_encrypted(raw: BlkDev, secret: &[u8; 32]) -> Option<Vol> {
    let (mut id, mut key, mut salt, mut nonce) = ([0u8; 16], [0u8; 32], [0u8; 32], [0u8; 12]);
    if !(random_bytes(&mut id) && random_bytes(&mut key) && random_bytes(&mut salt) && random_bytes(&mut nonce)) {
        return None;
    }
    let mut header = Box::new(metallium_crypt::new_header(id));
    metallium_crypt::set_slot(&mut header, 0, metallium_crypt::Kind::Device, secret, 1, salt, nonce, &key);
    // the store first, then the header that makes the volume exist: a crash in between leaves a blank partition, not half a volume
    let dev = VolDev::Enc(EncDev { raw, key, id });
    let fs = metallium_lfs::Lfs::format(dev).ok()?;
    raw.write_block(0, &header).ok()?;
    raw.flush_disk().ok()?; // (the header is what makes the volume exist: it must not be lost with the cache)
    Some(Vol::Open { fs, header, key })
}

/// Mount an encrypted volume whose key is known.
fn open_encrypted(raw: BlkDev, header: Box<[u8; metallium_crypt::HEADER_LEN]>, key: [u8; 32]) -> Vol {
    let dev = VolDev::Enc(EncDev { raw, key, id: metallium_crypt::volume_id(&header) });
    match metallium_lfs::Lfs::mount(dev) {
        Ok(fs) => Vol::Open { fs, header, key },
        Err(_) => Vol::Damaged,
    }
}

fn flags_of(header: &[u8; metallium_crypt::HEADER_LEN]) -> u64 {
    let mut f = 0;
    for i in 0..metallium_crypt::SLOTS {
        match metallium_crypt::slot_kind(header, i) {
            Some(metallium_crypt::Kind::Passphrase) => f |= 1,
            Some(metallium_crypt::Kind::Device) => f |= 2,
            Some(metallium_crypt::Kind::Recovery) | None => {}
        }
    }
    f
}

/// The system image is read in windows of eight blocks (32 KiB, aligned), one driver request each, and the reader keeps four windows. Reading a compressed
/// file touches an index block and a data block alternately; with room for one block each fetch threw the other away (docs/DRIVER-PLAN.md, stage 0), and
/// reading a window for one block costs little more than reading the block (one request, the transfer is a few microseconds). The image never changes,
/// so there is nothing to invalidate.
const ROFS_WINDOW_BLOCKS: u64 = 8;
const ROFS_WINDOWS: usize = 4;

struct BlkCache {
    /// The window each slot holds (`u64::MAX`: none).
    win: [u64; ROFS_WINDOWS],
    data: Vec<[u8; 4096]>,
    /// The slot to replace next (round robin).
    next: usize,
}

/// EROFS byte source with a small cache of windows of blocks.
struct BlkSource {
    dev: BlkDev,
    cache: RefCell<BlkCache>,
}

impl BlkSource {
    fn new(dev: BlkDev) -> BlkSource {
        BlkSource {
            dev,
            cache: RefCell::new(BlkCache { win: [u64::MAX; ROFS_WINDOWS], data: alloc::vec![[0u8; 4096]; ROFS_WINDOWS * ROFS_WINDOW_BLOCKS as usize], next: 0 }),
        }
    }
}

impl metallium_erofs::Source for BlkSource {
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<(), metallium_erofs::Error> {
        let mut done = 0;
        while done < buf.len() {
            let pos = off + done as u64;
            let (idx, inb) = (pos / 4096, (pos % 4096) as usize);
            let mut c = self.cache.borrow_mut();
            let w = idx / ROFS_WINDOW_BLOCKS;
            let slot = match c.win.iter().position(|&i| i == w) {
                Some(s) => s,
                None => {
                    if idx >= self.dev.blocks {
                        return Err(metallium_erofs::Error::Io);
                    }
                    let s = c.next;
                    let (first, n) = (w * ROFS_WINDOW_BLOCKS, ROFS_WINDOW_BLOCKS.min(self.dev.blocks - w * ROFS_WINDOW_BLOCKS));
                    let at = s * ROFS_WINDOW_BLOCKS as usize;
                    c.win[s] = u64::MAX; // (not valid until the read has finished)
                    self.dev.read_run(first, n, &mut c.data[at..at + n as usize]).map_err(|_| metallium_erofs::Error::Io)?;
                    c.win[s] = w;
                    c.next = (s + 1) % ROFS_WINDOWS;
                    s
                }
            };
            let n = (buf.len() - done).min(4096 - inb);
            let blk_in_win = (idx % ROFS_WINDOW_BLOCKS) as usize;
            buf[done..done + n].copy_from_slice(&c.data[slot * ROFS_WINDOW_BLOCKS as usize + blk_in_win][inb..inb + n]);
            done += n;
        }
        Ok(())
    }
}

/// Each client of a storage server has its own shared page, chosen by the
/// kernel-provided sender id: 0 = test conductor, 7 = VFS server.
fn shm_for(sender: u64) -> Option<&'static mut [u8; 4096]> {
    let i = match sender {
        0 => 0,
        7 => 1,
        _ => return None,
    };
    // SAFETY: i is 0 or 1; SERVER_SHM_VA and the page after it were mapped read-write by `map_server_memory` before the server loop; the client may write the page concurrently, so its contents are untrusted bytes.
    Some(unsafe { &mut *((va(SERVER_SHM_VA + i * 0x1000)) as *mut [u8; 4096]) })
}

/// The bulk pages of the VFS link: pages 1 to 4 of the object `map_server_memory` mapped after the shared page of the conductor (`SERVER_SHM_VA + 0x1000`).
fn bulk_area() -> &'static mut [u8] {
    // SAFETY: the VFS-link object is `LFS_VFS_PAGES` pages mapped read-write at SERVER_SHM_VA + 0x1000 by `map_server_memory`; the VFS may write them concurrently, so the bytes are untrusted and nothing here relies on them.
    unsafe { core::slice::from_raw_parts_mut(va(SERVER_SHM_VA + 0x2000) as *mut u8, BULK_BYTES) }
}

/// Publish the generation (the first word of the last page of the VFS link).
fn set_generation(g: u64) {
    // SAFETY: that page is part of the same mapping (see `bulk_area`); 8-byte aligned.
    unsafe { core::ptr::write_volatile(va(SERVER_SHM_VA + 0x1000 + 5 * 0x1000) as *mut u64, g) };
}

/// The rings to the block driver (endpoint slot 1), in the 17-page buffer `map_server_memory` mapped: made once per server, for the life of the task.
fn blk_ring() -> &'static RefCell<BlkRing> {
    // SAFETY: SERVER_BUF_VA is the server's 17-page driver buffer (`map_server_memory`), used for nothing but the driver's data area and this ring.
    let ring = unsafe { BlkRing::new(va(SERVER_BUF_VA) as *mut u8, 1) };
    if let Some(v) = ring.refused() {
        println!("[storage] refusing the block driver: it speaks protocol version {v}, this build speaks {}", metallium_driver_rt::proto::blk::VERSION);
    }
    Box::leak(Box::new(RefCell::new(ring)))
}

fn map_server_memory(buf_slot: u64) {
    if mem_map(buf_slot, SERVER_BUF_VA, true) != 0
        || mem_map(3, SERVER_SHM_VA, true) != 0
        || mem_map(4, SERVER_SHM_VA + 0x1000, true) != 0
    {
        println!("[storage] mapping failed");
        exit(1);
    }
}

/// The data partition's first sector, which is where the system partition ends: byte 48 of sector 0 (`tools/mkdisk.py`, which makes the system partition as big as its image).
fn lfs_base() -> u64 {
    let dev = BlkDev { buf: va(SERVER_BUF_VA), base: 0, blocks: 1, ring: blk_ring(), win: blk_window() };
    let mut head = Box::new([0u8; 4096]);
    if dev.xfer(BLK_READ, 0).is_err() {
        return DEFAULT_LFS_BASE;
    }
    // SAFETY: the transfer put the block at the start of the server's buffer, which is mapped.
    unsafe { core::ptr::copy_nonoverlapping(dev.buf as *const u8, head.as_mut_ptr(), head.len()) };
    match u64::from_le_bytes(head[48..56].try_into().unwrap_or_default()) {
        b @ DEFAULT_LFS_BASE..=0xFFFF_FFFF if (b - ROFS_BASE) % 8 == 0 => b,
        _ => DEFAULT_LFS_BASE,
    }
}

// ---------------------------------------------------------------------------
// role 5: EROFS system-partition server (read-only)
// ---------------------------------------------------------------------------
pub fn rofs_server() -> ! {
    map_server_memory(2);
    let dev = BlkDev { buf: va(SERVER_BUF_VA), base: ROFS_BASE, blocks: (lfs_base() - ROFS_BASE) / 8, ring: blk_ring(), win: blk_window() };
    let src = BlkSource::new(dev);
    let fs = match metallium_erofs::Erofs::new(src) {
        Ok(fs) => fs,
        Err(e) => {
            println!("[rofs] mount failed: {e:?}");
            exit(1)
        }
    };
    println!("[rofs] EROFS system partition mounted (read-only)");
    loop {
        let m = recv(0);
        let Some(page) = shm_for(m.sender) else {
            reply([9, 0, 0]);
            continue;
        };
        let own: [u8; DATA_OFF] = snapshot(&page[..DATA_OFF]); // (the client may rewrite the page while we parse it)
        let plen = own.iter().position(|&c| c == 0).unwrap_or(DATA_OFF);
        let path = core::str::from_utf8(&own[..plen]).unwrap_or("");
        let ino = match fs.lookup(path) {
            Ok(i) => i,
            Err(_) => {
                reply([1, 0, 0]);
                continue;
            }
        };
        match m.w[0] {
            ROFS_STAT => {
                reply([0, ino.size, if ino.is_dir() { 2 } else { 1 }]);
            }
            ROFS_READ if ino.is_file() => {
                let len = (m.w[2] as usize).min(4096 - DATA_OFF);
                match fs.read(&ino, m.w[1], &mut page[DATA_OFF..DATA_OFF + len]) {
                    Ok(n) => reply([0, n as u64, ino.size]),
                    Err(_) => reply([2, 0, 0]),
                };
            }
            ROFS_READ_RUN if ino.is_file() && m.sender == 7 => {
                let len = (m.w[2] as usize).min(BULK_BYTES);
                match fs.read(&ino, m.w[1], &mut bulk_area()[..len]) {
                    Ok(n) => reply([0, n as u64, ino.size]),
                    Err(_) => reply([2, 0, 0]),
                };
            }
            ROFS_LIST if ino.is_dir() => {
                let mut out = Vec::new();
                let _ = fs.read_dir(&ino, |n, _, ftype| {
                    if n != b"." && n != b".." {
                        out.extend_from_slice(n);
                        if ftype == 2 {
                            out.push(b'/'); // directories carry a trailing slash
                        }
                        out.push(b'\n');
                    }
                    true
                });
                let n = out.len().min(4096 - DATA_OFF);
                page[DATA_OFF..DATA_OFF + n].copy_from_slice(&out[..n]);
                reply([0, n as u64, 0]);
            }
            _ => {
                reply([3, 0, 0]);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// role 6: log-structured data store server
// ---------------------------------------------------------------------------
pub fn lfs_server() -> ! {
    map_server_memory(2);
    // the data partition is the rest of the disk, whatever its size (tools/mkdisk.py leaves it to us)
    let base = lfs_base();
    let sectors = match call(1, [BLK_INFO, 0, 0]) {
        (0, r) if r[0] >= base + 4096 => r[0] - base,
        _ => LFS_SECTORS,
    };
    let raw = BlkDev { buf: va(SERVER_BUF_VA), base, blocks: sectors / 8, ring: blk_ring(), win: blk_window() };
    println!("[lfs] data partition: {} KiB", sectors / 2);
    let secret = device_secret();
    let mut header0 = Box::new([0u8; metallium_crypt::HEADER_LEN]);
    let encrypted = raw.read_block(0, &mut header0).is_ok() && metallium_crypt::is_header(&header0[..]);
    let mut vol = if encrypted {
        // an encrypted volume: the machine's own secret opens it if it can; otherwise it waits for a passphrase (`LFS_UNLOCK`)
        match secret.and_then(|s| metallium_crypt::unlock(&header0, metallium_crypt::Kind::Device, &s)) {
            Some(key) => {
                println!("[lfs] encrypted volume opened with the machine's secret");
                open_encrypted(raw, header0, key)
            }
            None => {
                println!("[lfs] encrypted volume: locked, waiting for a passphrase");
                Vol::Locked { header: header0 }
            }
        }
    } else {
        match metallium_lfs::Lfs::mount(VolDev::Plain(raw)) {
            Ok(fs) => {
                println!("[lfs] mounted existing store: {} blocks live (not encrypted)", fs.len());
                Vol::Plain(fs)
            }
            Err(_) => {
                // a blank partition: a machine with a secret of its own gets an encrypted volume (by default), any other a plain one as before
                match secret.and_then(|s| create_encrypted(raw, &s)) {
                    Some(v) => {
                        println!("[lfs] no valid store: made an encrypted volume (machine secret)");
                        v
                    }
                    None => match metallium_lfs::Lfs::format(VolDev::Plain(raw)) {
                        Ok(fs) => {
                            println!("[lfs] no valid checkpoint: formatted fresh store");
                            Vol::Plain(fs)
                        }
                        Err(e) => {
                            println!("[lfs] format failed: {e:?}");
                            exit(1)
                        }
                    },
                }
            }
        }
    };
    if let Vol::Open { fs, .. } = &vol {
        println!("[lfs] encrypted store: {} blocks live", fs.len());
    }
    let mut pass = [0u8; 128];
    let mut pass_len = 0usize;
    let mut domains = Domains { keys: [None; MAX_DOMAINS] };
    let mut tmp = Box::new([0u8; 4096]);
    let mut fail_get = false;
    let epoch = ticks() + 1;
    // The block the last `LFS_GET` answered, as the client got it (after the domain's own seal was opened). The VFS reads a file in chunks of 3,840 bytes
    // (a page less its header) and the store's blocks are 4,096, so nearly every chunk starts in the block the one before it ended in, and that block was
    // fetched twice (docs/DRIVER-PLAN.md, stage 0). It is dropped by *every* request that is not a plain read: a write, a delete, a lock or unlock of the
    // volume or of a user's domain, a passphrase change. The sessions service locks domains by calling this server directly, not through the VFS, which is
    // why the cache lives here, where all of that is seen, and not in the VFS. A restarted store starts without one.
    let mut last = Box::new([0u8; 4096]);
    let mut last_key: Option<u64> = None;
    // The generation: a number in the last page of the VFS link, which the VFS reads without a call. It changes at every request that is not a read (the
    // same rule that drops `last`), and a restarted store starts above anything an earlier one reached (`epoch` is the tick count). The VFS keeps the runs of
    // bytes it asked for only while the number is the one the run was read under, so a lock, a write or a restart ends them.
    let mut generation = epoch << 20;
    set_generation(generation);
    loop {
        let m = recv(0);
        if m.w[0] != LFS_GET && m.w[0] != LFS_READ && m.w[0] != LFS_READ_RUN {
            last_key = None;
            generation += 1;
            set_generation(generation);
        }
        // the lock's own calls (any holder of the endpoint; nothing here touches the files)
        let op = m.w[0] & 0xFF;
        if matches!(op, LFS_STATUS | LFS_UNLOCK | LFS_SET_PASSPHRASE) {
            reply(volume_call(&mut vol, raw, op, &m, &mut pass, &mut pass_len));
            continue;
        }
        if (LFS_DOMAIN_CREATE..=LFS_DOMAIN_REMOVE).contains(&op) {
            reply(domain_call(&mut vol, &mut domains, op, &m, &mut pass, &mut pass_len));
            continue;
        }
        let Some(fs) = vol.store() else {
            reply([LOCKED, 0, 0]);
            continue;
        };
        let key = m.w[1];
        let Some(sh) = shm_for(m.sender) else {
            reply([9, 0, 0]);
            continue;
        };
        match m.w[0] {
            LFS_PUT | LFS_GET | LFS_READ | LFS_READ_RUN | LFS_DEL if reserved_key(key) => {
                reply([9, 0, 0]); // (twins and domain headers are the store's own)
            }
            LFS_PUT => {
                tmp.copy_from_slice(&sh[..]);
                let d = domain_of(key);
                if d == 0 {
                    fs.write_block(key, &tmp);
                    reply([0, epoch, 0]);
                } else if let Some(dk) = domains.keys[d] {
                    // a block of a user's domain: sealed under the domain's key before it reaches the log
                    reply([if put_sealed(fs, &dk, d, key, &mut tmp) { 0 } else { 2 }, epoch, 0]);
                } else {
                    reply([LOCKED, epoch, 0]);
                }
            }
            // status 0 = found, 1 = there is no such block (a hole), 2 = the store could not tell (I/O error):
            // a client must never take an error for a hole, or a failed read turns into zeros
            LFS_GET => {
                let st = fetch_block(fs, &domains, key, core::mem::take(&mut fail_get), &mut tmp, &mut last, &mut last_key);
                if st == 0 {
                    sh.copy_from_slice(&tmp[..]);
                }
                reply([st, epoch, 0]);
            }
            LFS_READ | LFS_READ_RUN => {
                let run = m.w[0] == LFS_READ_RUN;
                let (inb, len) = ((m.w[2] & 0xFFFF) as usize, ((m.w[2] >> 16) & 0xFFFF) as usize);
                let most = if run { BULK_BYTES } else { 4096 };
                // (at most `most` bytes; the last block must not run past the file's inode number into another file's keys)
                if inb >= 4096 || len == 0 || len > most || (run && m.sender != 7) || (key as u32).checked_add(((inb + len + 4095) / 4096) as u32 - 1).is_none()
                    || reserved_key(key + ((inb + len + 4095) / 4096) as u64 - 1) {
                    reply([9, 0, 0]);
                    continue;
                }
                let out: &mut [u8] = if run { bulk_area() } else { &mut sh[..] };
                let (mut done, mut st) = (0usize, 0u64);
                let mut fail = core::mem::take(&mut fail_get);
                while done < len {
                    let pos = inb + done;
                    let (b, o) = (pos / 4096, pos % 4096);
                    let n = (len - done).min(4096 - o);
                    match fetch_block(fs, &domains, key + b as u64, core::mem::take(&mut fail), &mut tmp, &mut last, &mut last_key) {
                        0 => out[done..done + n].copy_from_slice(&tmp[o..o + n]),
                        1 => out[done..done + n].fill(0), // a hole
                        other => {
                            st = other;
                            break;
                        }
                    }
                    done += n;
                }
                reply([st, epoch, if st != 0 { 0 } else if run { generation } else { len as u64 }]);
            }
            LFS_EPOCH => {
                reply([0, epoch, 0]);
            }
            LFS_FAIL_GET => {
                fail_get = true;
                reply([0, 0, 0]);
            }
            LFS_SPACE => {
                reply([0, fs.free_blocks(), fs.total_blocks()]);
            }
            LFS_STAT => {
                reply([fs.stats.gc_runs, fs.stats.gc_moved, fs.free_blocks()]);
            }
            LFS_DEL => {
                fs.delete_block(key);
                reply([0, epoch, 0]);
            }
            LFS_SYNC => {
                if m.w[2] != 0 && m.w[2] != epoch {
                    reply([3, 0, 0]); // the caller staged its blocks with an earlier instance: they are gone
                    continue;
                }
                let st = fs.sync().is_ok();
                reply([!st as u64, fs.stats.device_writes, fs.stats.logical_writes]);
            }
            LFS_CRASH => {
                println!("[lfs] simulated fault with unsynced data in RAM");
                // SAFETY: deliberate fault injection: 0x3000 is below every mapping (images are at 0x8000_0000 or higher), so the store traps and the kernel restarts lfs; that is the test.
                unsafe { write_volatile(0x3000 as *mut u64, 1) };
            }
            _ => {
                reply([9, 0, 0]);
            }
        }
    }
}


// ---------------------------------------------------------------------------
// per-user encryption domains
// ---------------------------------------------------------------------------
// An inode number carries a domain in bits 24..29 (0: the system's, which has no layer of its own beyond the volume's). Blocks of a domain d > 0 are sealed under that
// domain's key before they reach the store's log: the store reads the domain out of the block's key (`domain_of`). A block is exactly 4096 bytes, so its nonce and tag
// (28 bytes) are kept in a *twin* block that holds those of 16 consecutive blocks of one inode (`twin_key`; bit 62 of the key marks a twin). The domain's own key is in a header
// block (key `DOMAIN_HDR + d`, the volume header's format) sealed by the user's passphrase and by a recovery key; it is held in memory only while the domain is unlocked.
const DOMAIN_HDR: u64 = 0x4000;
const TWIN_BIT: u64 = 1 << 62;
const MAX_DOMAINS: usize = 64;

fn domain_of(key: u64) -> usize {
    ((key >> 56) & 0x3F) as usize
}
fn twin_key(key: u64) -> u64 {
    (key & 0xFFFF_FFFF_0000_0000) | TWIN_BIT | ((key & 0xFFFF_FFFF) >> 4)
}
/// Keys that belong to the store itself: twins and domain headers. A client may not read, write or delete them.
fn reserved_key(key: u64) -> bool {
    key & TWIN_BIT != 0 || (DOMAIN_HDR..DOMAIN_HDR + MAX_DOMAINS as u64).contains(&key)
}
fn domain_id(d: usize) -> [u8; 16] {
    let mut id = [0xD0u8; 16];
    id[15] = d as u8;
    id
}

struct Domains {
    keys: [Option<[u8; 32]>; MAX_DOMAINS],
}

/// Seal `data` (in place) as the block `key` of domain `d` and write it and its tag to the store.
fn put_sealed(fs: &mut Store, dk: &[u8; 32], d: usize, key: u64, data: &mut [u8; 4096]) -> bool {
    let mut nonce = [0u8; 12];
    if !random_bytes(&mut nonce) {
        return false; // (no secure random numbers: nothing is written under a nonce that might repeat)
    }
    let meta = metallium_crypt::seal_block(dk, &domain_id(d), key, nonce, &mut data[..]);
    let tk = twin_key(key);
    let mut tb = [0u8; 4096];
    match fs.read_block(tk, &mut tb) {
        Ok(()) | Err(metallium_lfs::Error::NotFound) => {}
        Err(_) => return false,
    }
    let at = (key & 0xF) as usize * 32;
    tb[at..at + metallium_crypt::META_LEN].copy_from_slice(&meta);
    fs.write_block(key, data);
    fs.write_block(tk, &tb);
    true
}

/// Open a block of domain `d` that was just read (still sealed) into `data`: false if it does not authenticate.
fn open_sealed(fs: &Store, dk: &[u8; 32], d: usize, key: u64, data: &mut [u8; 4096]) -> bool {
    let mut tb = [0u8; 4096];
    if fs.read_block(twin_key(key), &mut tb).is_err() {
        return false;
    }
    let at = (key & 0xF) as usize * 32;
    let mut meta = [0u8; metallium_crypt::META_LEN];
    meta.copy_from_slice(&tb[at..at + metallium_crypt::META_LEN]);
    metallium_crypt::open_block(dk, &domain_id(d), key, &meta, &mut data[..])
}

/// The domain calls (`proto::volume`): create, unlock, lock, status, set the passphrase.
fn domain_call(vol: &mut Vol, domains: &mut Domains, op: u64, m: &Msg, pass: &mut [u8; 128], pass_len: &mut usize) -> [u64; 3] {
    use metallium_crypt::{unlock, Kind};
    let d = ((m.w[0] >> 8) & 0xFF) as usize;
    let Some(fs) = vol.store() else { return [LOCKED, 0, 0] };
    if d == 0 || d >= MAX_DOMAINS {
        return [5, 0, 0];
    }
    let hdr_key = DOMAIN_HDR + d as u64;
    let mut hdr = Box::new([0u8; 4096]);
    let have = match fs.read_block(hdr_key, &mut hdr) {
        Ok(()) => metallium_crypt::is_header(&hdr[..]),
        Err(metallium_lfs::Error::NotFound) => false,
        Err(_) => return [2 + 3, 0, 0],
    };
    if op == LFS_DOMAIN_STATUS {
        if !have {
            return [0, 0, 0];
        }
        let mut flags = 0;
        for i in 0..metallium_crypt::SLOTS {
            match metallium_crypt::slot_kind(&hdr, i) {
                Some(Kind::Passphrase) => flags |= 1,
                Some(Kind::Recovery) => flags |= 2,
                _ => {}
            }
        }
        return [if domains.keys[d].is_some() { 2 } else { 1 }, flags, 0];
    }
    if op == LFS_DOMAIN_LOCK {
        if let Some(k) = domains.keys[d].as_mut() {
            k.fill(0);
        }
        domains.keys[d] = None;
        return [0, 0, 0];
    }
    if op == LFS_DOMAIN_REMOVE {
        // (an account is deleted: the key goes from memory and its header from the store; without the header the domain's blocks are noise for good)
        if let Some(k) = domains.keys[d].as_mut() {
            k.fill(0);
        }
        domains.keys[d] = None;
        if !have {
            return [0, 0, 0];
        }
        fs.delete_block(hdr_key);
        return [if fs.sync().is_ok() { 0 } else { 5 }, 0, 0];
    }
    // the secret, in chunks
    let (total, offset, kind) = (((m.w[0] >> 16) & 0xFFFF) as usize, ((m.w[0] >> 32) & 0xFFFF) as usize, ((m.w[0] >> 48) & 0xF) as u8);
    if offset == 0 {
        *pass_len = 0;
    }
    if total == 0 || total > pass.len() || offset % 16 != 0 || offset >= total || offset != *pass_len {
        *pass_len = 0;
        pass.fill(0);
        return [5, 0, 0];
    }
    let mut chunk = [0u8; 16];
    chunk[..8].copy_from_slice(&m.w[1].to_le_bytes());
    chunk[8..].copy_from_slice(&m.w[2].to_le_bytes());
    let n = (total - offset).min(16);
    pass[offset..offset + n].copy_from_slice(&chunk[..n]);
    *pass_len = offset + n;
    if *pass_len < total {
        return [MORE, 0, 0];
    }
    let word: alloc::vec::Vec<u8> = pass[..total].to_vec();
    pass.fill(0);
    *pass_len = 0;
    match op {
        LFS_DOMAIN_CREATE => {
            if have {
                return [2, 0, 0];
            }
            let (mut id, mut key, mut rec) = ([0u8; 16], [0u8; 32], [0u8; 16]);
            let (mut s1, mut s2, mut n1, mut n2) = ([0u8; 32], [0u8; 32], [0u8; 12], [0u8; 12]);
            if !(random_bytes(&mut id) && random_bytes(&mut key) && random_bytes(&mut rec) && random_bytes(&mut s1) && random_bytes(&mut s2) && random_bytes(&mut n1) && random_bytes(&mut n2)) {
                return [5, 0, 0];
            }
            let mut h = metallium_crypt::new_header(id);
            metallium_crypt::set_slot(&mut h, 0, Kind::Passphrase, &word, PBKDF2_ITERATIONS, s1, n1, &key);
            metallium_crypt::set_slot(&mut h, 1, Kind::Recovery, &rec, 1, s2, n2, &key);
            fs.write_block(hdr_key, &h);
            if fs.sync().is_err() {
                return [5, 0, 0];
            }
            domains.keys[d] = Some(key);
            [0, u64::from_le_bytes(rec[..8].try_into().unwrap()), u64::from_le_bytes(rec[8..].try_into().unwrap())]
        }
        LFS_DOMAIN_UNLOCK => {
            if !have {
                return [3, 0, 0];
            }
            let k = if kind == 3 { unlock(&hdr, Kind::Recovery, &word) } else { unlock(&hdr, Kind::Passphrase, &word) };
            match k {
                Some(key) => {
                    domains.keys[d] = Some(key);
                    [0, 0, 0]
                }
                None => [1, 0, 0],
            }
        }
        LFS_DOMAIN_SET_PASSPHRASE => {
            let Some(key) = domains.keys[d] else { return [LOCKED, 0, 0] };
            if !have {
                return [3, 0, 0];
            }
            let (mut s, mut n) = ([0u8; 32], [0u8; 12]);
            if !(random_bytes(&mut s) && random_bytes(&mut n)) {
                return [5, 0, 0];
            }
            let slot = (0..metallium_crypt::SLOTS).find(|&i| metallium_crypt::slot_kind(&hdr, i) == Some(Kind::Passphrase)).or_else(|| (0..metallium_crypt::SLOTS).find(|&i| metallium_crypt::slot_kind(&hdr, i).is_none()));
            let Some(slot) = slot else { return [5, 0, 0] };
            metallium_crypt::set_slot(&mut hdr, slot, Kind::Passphrase, &word, PBKDF2_ITERATIONS, s, n, &key);
            fs.write_block(hdr_key, &hdr);
            if fs.sync().is_ok() { [0, 0, 0] } else { [5, 0, 0] }
        }
        _ => [5, 0, 0],
    }
}

/// The lock's calls: status, unlock with a passphrase, set a passphrase. The passphrase comes in 16-byte chunks (`proto::volume`).
fn volume_call(vol: &mut Vol, raw: BlkDev, op: u64, m: &Msg, pass: &mut [u8; 128], pass_len: &mut usize) -> [u64; 3] {
    if op == LFS_STATUS {
        return match vol {
            Vol::Plain(_) => [state::PLAIN, 0, 0],
            Vol::Locked { header } => [state::LOCKED, flags_of(header), 0],
            Vol::Open { header, .. } => [state::UNLOCKED, flags_of(header), 0],
            Vol::Damaged => [state::DAMAGED, 0, 0],
        };
    }
    // chunks of a passphrase
    let (total, offset) = (((m.w[0] >> 8) & 0xFFFF) as usize, ((m.w[0] >> 24) & 0xFFFF) as usize);
    let usable = match (op, &*vol) {
        (LFS_UNLOCK, Vol::Locked { .. }) => true,
        (LFS_SET_PASSPHRASE, Vol::Open { .. }) => true,
        _ => false,
    };
    if !usable {
        *pass_len = 0;
        pass.fill(0);
        return [2, 0, 0];
    }
    if offset == 0 {
        *pass_len = 0; // (a new passphrase starts: whatever an earlier, unfinished one left is dropped)
    }
    if total == 0 || total > pass.len() || offset % 16 != 0 || offset >= total || offset != *pass_len {
        *pass_len = 0;
        pass.fill(0);
        return [5, 0, 0];
    }
    let mut chunk = [0u8; 16];
    chunk[..8].copy_from_slice(&m.w[1].to_le_bytes());
    chunk[8..].copy_from_slice(&m.w[2].to_le_bytes());
    let n = (total - offset).min(16);
    pass[offset..offset + n].copy_from_slice(&chunk[..n]);
    *pass_len = offset + n;
    if *pass_len < total {
        return [MORE, 0, 0];
    }
    let word: alloc::vec::Vec<u8> = pass[..total].to_vec();
    pass.fill(0);
    *pass_len = 0;
    let result = if op == LFS_UNLOCK {
        let Vol::Locked { header } = vol else { return [2, 0, 0] };
        match metallium_crypt::unlock(header, metallium_crypt::Kind::Passphrase, &word) {
            Some(key) => {
                let header = core::mem::replace(header, Box::new([0u8; metallium_crypt::HEADER_LEN]));
                *vol = open_encrypted(raw, header, key);
                println!("[lfs] volume unlocked");
                0
            }
            None => 1,
        }
    } else {
        let Vol::Open { header, key, .. } = vol else { return [2, 0, 0] };
        let (mut salt, mut nonce) = ([0u8; 32], [0u8; 12]);
        if !(random_bytes(&mut salt) && random_bytes(&mut nonce)) {
            return [5, 0, 0];
        }
        // the slot that already holds a passphrase, else the first empty one
        let slot = (0..metallium_crypt::SLOTS)
            .find(|&i| metallium_crypt::slot_kind(header, i) == Some(metallium_crypt::Kind::Passphrase))
            .or_else(|| (0..metallium_crypt::SLOTS).find(|&i| metallium_crypt::slot_kind(header, i).is_none()));
        match slot {
            Some(i) => {
                metallium_crypt::set_slot(header, i, metallium_crypt::Kind::Passphrase, &word, PBKDF2_ITERATIONS, salt, nonce, key);
                if raw.write_block(0, header).is_ok() && raw.flush_disk().is_ok() { 0 } else { 5 } // (a new passphrase must not be lost with the cache)
            }
            None => 5,
        }
    };
    [result, 0, 0]
}

// ---------------------------------------------------------------------------
// client-side tests
// ---------------------------------------------------------------------------
const C_ROFS_SHM: usize = 0x8032_0000;
const C_LFS_SHM: usize = 0x8033_0000;

fn cshm(base: usize) -> &'static mut [u8; 4096] {
    // SAFETY: `base` is C_ROFS_SHM or C_LFS_SHM, mapped (checked) at the top of `storage_tests` before any `cshm` call; the server writes the page only while we are blocked in `call`.
    unsafe { &mut *(base as *mut [u8; 4096]) }
}

fn set_path(p: &str) {
    let s = cshm(C_ROFS_SHM);
    s[..p.len()].copy_from_slice(p.as_bytes());
    s[p.len()] = 0;
}

fn rofs_read(path: &str, off: u64, len: u64) -> (i64, u64, u64) {
    set_path(path);
    let (st, r) = call(5, [ROFS_READ, off, len]);
    (if st != 0 { st } else { r[0] as i64 }, r[1], r[2])
}

fn block_pattern(key: u64, out: &mut [u8; 4096]) {
    for (i, b) in out.iter_mut().enumerate() {
        *b = (key * 17 + i as u64) as u8;
    }
}

fn lfs_put(key: u64) -> bool {
    block_pattern(key, cshm(C_LFS_SHM));
    let (st, r) = call(7, [LFS_PUT, key, 0]);
    st == 0 && r[0] == 0
}

fn lfs_get_ok(key: u64) -> bool {
    cshm(C_LFS_SHM).fill(0);
    let (st, r) = call(7, [LFS_GET, key, 0]);
    if st != 0 || r[0] != 0 {
        return false;
    }
    let mut want = [0u8; 4096];
    block_pattern(key, &mut want);
    cshm(C_LFS_SHM)[..] == want[..]
}

pub fn storage_tests() {
    if mem_map(6, C_ROFS_SHM, true) != 0 || mem_map(8, C_LFS_SHM, true) != 0 {
        println!("[client] TEST storage: cannot map server pages: FAIL");
        return;
    }

    // --- EROFS: read-only system image ---
    let (st, n, size) = rofs_read("/hello.txt", 0, 100);
    let want = b"Hello from the Metallium-OS system image!\n";
    let ok = st == 0 && n as usize == want.len() && size == n && &cshm(C_ROFS_SHM)[DATA_OFF..DATA_OFF + want.len()] == want;
    println!("[client] TEST EROFS read /hello.txt ({n} bytes): {}", verdict(ok));

    let mut all_ok = true;
    let mut off = 0u64;
    while off < 9000 {
        let (st, n, size) = rofs_read("/bin/blob.bin", off, 3840);
        let page = cshm(C_ROFS_SHM);
        all_ok &= st == 0 && size == 9000 && n > 0;
        for i in 0..n as usize {
            all_ok &= page[DATA_OFF + i] == (((off as usize + i) * 7) % 251) as u8;
        }
        off += n.max(1);
    }
    println!("[client] TEST EROFS read 9000-byte file across blocks: {}", verdict(all_ok));

    set_path("/");
    let (st, r) = call(5, [ROFS_LIST, 0, 0]);
    let n = r[1] as usize;
    let names = String::from_utf8_lossy(&cshm(C_ROFS_SHM)[DATA_OFF..DATA_OFF + n]).into_owned();
    println!("[client] TEST EROFS list / ({:?}): {}", names.replace('\n', " ").trim_end(),
        verdict(st == 0 && names == "bin/\netc/\nhello.txt\nusr/\n"));
    let (st, _, _) = rofs_read("/no/such/file", 0, 10);
    println!("[client] TEST EROFS missing path rejected (status={st}): {}", verdict(st != 0));

    // --- LFS: random-ish overwrites coalesce into sequential log writes ---
    // The store is shared with the VFS and program, so measure this batch as a delta of the
    // server's cumulative counters.
    let (_, base) = call(7, [LFS_SYNC, 0, 0]);
    let mut ok = true;
    for k in 1..=5 {
        ok &= lfs_put(k);
    }
    for _ in 0..50 {
        ok &= lfs_put(3); // hot block rewritten 50 times before the sync
    }
    let (st, r) = call(7, [LFS_SYNC, 0, 0]);
    let (dev_w, log_w) = (r[1] - base[1], r[2] - base[2]);
    println!("[client] TEST LFS write coalescing ({log_w} logical writes -> {dev_w} device blocks): {}",
        verdict(ok && st == 0 && r[0] == 0 && log_w >= 55 && dev_w * 2 < log_w));

    // --- LFS crash consistency: synced data survives a server crash, unsynced does not ---
    let ok = lfs_put(99); // never synced
    let (st, _) = call(7, [LFS_CRASH, 0, 0]);
    println!("[client] TEST LFS server crash surfaces as error (status={st}, staged={ok}): {}", verdict(ok && st == E_DEAD));
    let synced_ok = (1..=5).all(lfs_get_ok);
    let (st99, r99) = call(7, [LFS_GET, 99, 0]);
    println!("[client] TEST LFS synced blocks survive restart, unsynced block lost: {}",
        verdict(synced_ok && st99 == 0 && r99[0] != 0));

    // --- whole-stack fault: the block driver dies under the LFS server's feet ---
    let mut ok = lfs_put(7);
    let (st, _) = call(3, [BLK_CRASH, 0, 0]); // driver restarts; servers retry transparently
    ok &= st == E_DEAD;
    let (st, r) = call(7, [LFS_SYNC, 0, 0]);
    ok &= st == 0 && r[0] == 0;
    println!("[client] TEST LFS sync across a block-driver crash: {}", verdict(ok && lfs_get_ok(7) && (1..=5).all(lfs_get_ok)));

    // --- the block driver crashes with the store's requests in flight: nothing is lost and nothing fails (stage 4) ---
    sleep(310); // (the kernel restarts a driver five times in a row at most; a streak ends after three quiet seconds)
    let armed = call(3, [BLK_CRASH_ARM, 0, 0]).1[0];
    let mut ok = armed == 0;
    for k in 60..68u64 {
        ok &= lfs_put(k);
    }
    let (st, r) = call(7, [LFS_SYNC, 0, 0]); // (the driver dies while this writes the log)
    ok &= st == 0 && r[0] == 0;
    ok &= (60..68u64).all(lfs_get_ok);
    println!("[client] TEST LFS: the block driver crashes while the store writes, the sync succeeds and every block reads back ({ok}): {}", verdict(ok));

    // --- LFS_READ: a byte range over two blocks in one call ---
    let (k, none) = (0x0000_0777_0000_0000u64 | 40, 0x0000_0777_0000_0000u64 | 41); // block 40 of a file is there, block 41 is a hole
    let mut ok = lfs_put(k);
    let read = |key: u64, inb: u64, len: u64| {
        cshm(C_LFS_SHM).fill(0xEE);
        let (st, r) = call(7, [LFS_READ, key, inb | len << 16]);
        (if st != 0 { st } else { r[0] as i64 }, r[2])
    };
    let mut want = [0u8; 4096];
    block_pattern(k, &mut want);
    let (st, n) = read(k, 4000, 300); // 96 bytes of block 40, then 204 of the hole
    ok &= st == 0 && n == 300 && cshm(C_LFS_SHM)[..96] == want[4000..] && cshm(C_LFS_SHM)[96..300].iter().all(|&b| b == 0) && cshm(C_LFS_SHM)[300] == 0xEE;
    let (st, n) = read(k, 100, 4096); // all of the rest of block 40 and 100 bytes of the hole
    ok &= st == 0 && n == 4096 && cshm(C_LFS_SHM)[..3996] == want[100..] && cshm(C_LFS_SHM)[3996..4096].iter().all(|&b| b == 0);
    let (st, _) = read(none, 0, 512); // a hole alone
    ok &= st == 0 && cshm(C_LFS_SHM)[..512].iter().all(|&b| b == 0);
    println!("[client] TEST LFS_READ gives a range over two blocks in one call, a hole as zeros: {}", verdict(ok));
    // (the long read is the VFS's alone: it comes with bulk pages and a generation only that link has)
    let (st, r) = call(7, [LFS_READ_RUN, k, 100 << 16]);
    println!("[client] TEST LFS_READ_RUN is refused to anyone but the VFS ({st} {}): {}", r[0], verdict(st == 0 && r[0] == 9));
    let bad = [read(k, 4096, 10).0, read(k, 0, 0).0, read(k, 0, 4097).0, read(k | 0xFFFF_FFFF, 100, 4096).0, read(1u64 << 62, 0, 16).0];
    println!("[client] TEST LFS_READ refuses a range that is empty, too long, starts outside the block, runs off the file's keys, or names the store's own keys ({bad:?}): {}", verdict(bad.iter().all(|&s| s == 9)));
    call(7, [LFS_FAIL_GET, 0, 0]);
    let (st, _) = read(k, 0, 100);
    let (st2, _) = read(k, 0, 100);
    println!("[client] TEST LFS_READ reports an I/O error as an error, not as a hole, and recovers ({st} {st2}): {}", verdict(st == 2 && st2 == 0 && cshm(C_LFS_SHM)[..100] == want[..100]));
}
