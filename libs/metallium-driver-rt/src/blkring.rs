//! The client's side of the block driver's rings (docs/DRIVER-PLAN.md, stages 2 and 4): a batch of reads and writes through the 64 KiB data area the driver and this
//! task share, with one wake-up message to the driver and one wait for the whole batch.
//!
//! The client's buffer object is 16 pages of data and then the page of the rings. A request names bytes of the data area; the driver moves them to or from
//! the disk. The driver may run several at once and complete them in any order: each carries its index in the batch as its cookie.
//!
//! # When the driver dies
//! The rings and the data area belong to the kernel's object, not to the driver, so they survive it; the kernel starts a new driver, which attaches to them
//! again and carries on from the indices published in the page. What is lost is the requests the old driver had *taken* (the submission ring's consumer
//! index moved past them) but not completed. While it waits, the client asks the driver who it is every [`CHECK_TICKS`]; if the answer changed, it sends
//! again exactly those requests. Reads and writes of whole sectors can be repeated: the data they carry is still in the area, which the client does not
//! touch until the batch is over. The rings are never reset, so no index can disagree about where the other side stands.
use crate::dring::{self, status, Client, Entry, Pop, Push};
use crate::proto::blk::{ATTACH_VERSION, BLK_ATTACH, BLK_KICK, VERSION, DATA_BYTES, OP_FLUSH, OP_READ, OP_WRITE, RING_CLASS};
use crate::{call, send, sleep, wait_word, E_DEAD};

/// One request of a batch.
#[derive(Clone, Copy, Debug)]
pub struct Req {
    pub write: bool,
    /// A flush (`OP_FLUSH`): the other fields are 0 and `write` is false.
    pub flush: bool,
    /// The first sector, absolute (as in `BLK_READ`).
    pub sector: u64,
    /// Where in the data area, and how many bytes (a multiple of 512).
    pub offset: u32,
    pub len: u32,
    /// Normally 0; `FLAG_TEST_STALL` in the test conductor.
    pub flags: u16,
}

/// Why a batch failed. Everything that was not refused is still finished (no request is left running against the data area).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The driver answered a request with this status (`dring::status`).
    Status(u16),
    /// The driver did not answer at all, or kept dying.
    NoAnswer,
    /// The driver speaks another version of the block protocol (its version is in the error; ours is `proto::blk::VERSION`): no request was sent.
    Version(u32),
}

/// Why `whoami` has no instance to report.
enum Attach {
    /// Not there right now (being restarted), or it answered something we do not understand.
    Down,
    /// It refused us: another protocol version (its own).
    Refused(u32),
}

/// How often a waiting client asks the driver whether it is still the one it sent the batch to (1 tick = 10 ms). A healthy request is answered in well under that.
const CHECK_TICKS: u64 = 10;
/// How long to wait for a driver that is alive and does not answer (it gives up on the device after 5 s itself, and is then a new instance).
const PATIENCE_TICKS: u64 = 800;
/// How many restarts of the driver one batch lives through (the kernel itself gives up on a driver that dies five times in a row).
const MAX_RECOVERIES: u32 = 8;

pub struct BlkRing {
    c: Client,
    ep: u64,
    patience: u64,
    /// Which run of the driver this client last heard from.
    instance: u64,
    /// The driver's protocol version, if it refused to take us for being another one.
    refused: Option<u32>,
    /// The version this client says it speaks.
    version: u32,
    /// Which chunk of requests this is: in the high bits of every cookie, so that an answer that comes late, to a chunk that is over, is never taken for an answer to this one.
    seq: u64,
}

impl Req {
    /// Everything written so far (and answered) is on the disk when this completes.
    pub const FLUSH: Req = Req { write: false, flush: true, sector: 0, offset: 0, len: 0, flags: 0 };
}

impl BlkRing {
    /// Set up the rings in the last page of `buffer` (the whole 17-page object, mapped here) and talk to the driver through endpoint slot `ep`.
    ///
    /// # Safety
    /// `buffer` must be the start of the client's 17-page block-driver buffer, mapped read-write in this task and not used for anything else while the
    /// `BlkRing` exists; no other `BlkRing` may use it.
    pub unsafe fn new(buffer: *mut u8, ep: u64) -> BlkRing {
        // SAFETY: the caller's contract is this function's.
        unsafe { Self::new_speaking(buffer, ep, VERSION) }
    }

    /// `new`, for a client that says it speaks protocol version `version` (tests of the refusal: a real client speaks `VERSION`).
    ///
    /// # Safety
    /// As `new`.
    pub unsafe fn new_speaking(buffer: *mut u8, ep: u64, version: u32) -> BlkRing {
        // SAFETY: the caller's contract: the object is 17 pages, so the ring page starts 16 pages in.
        let page = unsafe { buffer.add(DATA_BYTES as usize) };
        // SAFETY: `page` is a 4096-byte, page-aligned read-write mapping that nothing else touches yet.
        let c = unsafe {
            dring::init(page, RING_CLASS);
            Client::open(page, RING_CLASS).expect("a ring page just initialised")
        };
        let mut r = BlkRing { c, ep, patience: PATIENCE_TICKS, instance: 0, refused: None, version, seq: 0 };
        match r.whoami() {
            Ok(i) => r.instance = i,
            Err(Attach::Refused(v)) => r.refused = Some(v),
            Err(Attach::Down) => {}
        }
        r
    }

    /// How long to wait for a driver that is alive but silent (tests only: the default is longer than the driver's own watchdog).
    pub fn set_patience(&mut self, ticks: u64) {
        self.patience = ticks;
    }

    /// Ask the driver to attach to our rings if it has not, and who it is. `None`: it is not there right now (being restarted).
    fn whoami(&self) -> Result<u64, Attach> {
        for _ in 0..50 {
            let (st, r) = call(self.ep, [BLK_ATTACH, self.version as u64, 0]);
            if st == 0 {
                return if r[0] == 0 { Ok(r[1]) } else if r[0] == ATTACH_VERSION { Err(Attach::Refused(r[2] as u32)) } else { Err(Attach::Down) };
            }
            if st != E_DEAD {
                return Err(Attach::Down);
            }
            sleep(2);
        }
        Err(Attach::Down)
    }

    /// The version of the block protocol the driver speaks, if it refused this client for speaking another: every `run` then fails with `Error::Version` and sends nothing.
    pub fn refused(&self) -> Option<u32> {
        self.refused
    }

    /// Run `reqs` (any number) and return when all are done. On the first failure, the rest of the batch is still waited for.
    pub fn run(&mut self, reqs: &[Req]) -> Result<(), Error> {
        if let Some(v) = self.refused {
            return Err(Error::Version(v));
        }
        let mut first_err = None;
        for (n, chunk) in reqs.chunks(dring::ENTRIES).enumerate() {
            if let Err(e) = self.run_chunk(chunk, n * dring::ENTRIES) {
                first_err.get_or_insert(e);
                if e == Error::NoAnswer {
                    break;
                }
            }
        }
        first_err.map_or(Ok(()), Err)
    }

    fn entry(r: &Req, cookie: u64, again: bool) -> Entry {
        Entry { cookie, arg: r.sector, offset: r.offset, len: r.len, op: if r.flush { OP_FLUSH } else if r.write { OP_WRITE } else { OP_READ }, flags: if again { 0 } else { r.flags }, buf: 0, status: 0 }
    }

    fn run_chunk(&mut self, chunk: &[Req], base: usize) -> Result<(), Error> {
        let mut done = [false; dring::ENTRIES];
        // where in the submission ring each request was put (its index there): the driver has taken it once its consumer index is past this
        let mut at = [0u32; dring::ENTRIES];
        let mut left = chunk.len();
        let mut err = None;
        let mut recoveries = 0;
        self.seq += 1;
        let _ = base;
        for (i, r) in chunk.iter().enumerate() {
            at[i] = self.put(r, i, false)?;
        }
        self.kick();
        let mut waited = 0u64;
        while left > 0 {
            if self.absorb(chunk.len(), &mut done, &mut left, &mut err)? {
                continue;
            }
            if !self.c.cq.prepare_wait() {
                continue;
            }
            let (addr, seen) = self.c.cq.wait_on();
            if wait_word(addr, seen, CHECK_TICKS) != -9 {
                continue;
            }
            waited += CHECK_TICKS;
            // Nothing for a while. Is it the driver we sent this to?
            let me = match self.whoami() {
                Err(Attach::Refused(v)) => return Err(Error::Version(v)), // (a driver of another version took its place)
                other => other.ok(),
            };
            if let Some(now) = me {
                if now != self.instance {
                    self.instance = now;
                    recoveries += 1;
                    if recoveries > MAX_RECOVERIES {
                        return Err(Error::NoAnswer);
                    }
                    // The old driver is dead and the new one has not taken anything it took, so every completion the old one published is in the ring now, and
                    // nothing else will come for what it had taken: read them all first (a request done is not sent again: a second copy would run later,
                    // into an area the client has by then used for something else), then send again what is still missing.
                    self.absorb(chunk.len(), &mut done, &mut left, &mut err)?;
                    for i in 0..chunk.len() {
                        if !done[i] && self.taken(at[i]) {
                            at[i] = self.put(&chunk[i], i, true)?;
                        }
                    }
                    self.kick();
                    waited = 0;
                }
                // (the same driver, alive: it has the request, or is waiting for the device, which it gives up on after five seconds)
            }
            if waited >= self.patience {
                return Err(Error::NoAnswer);
            }
        }
        err.map_or(Ok(()), Err)
    }

    /// Take every completion that is in the ring: `true` if there was any.
    fn absorb(&mut self, n: usize, done: &mut [bool; dring::ENTRIES], left: &mut usize, err: &mut Option<Error>) -> Result<bool, Error> {
        let mut any = false;
        loop {
            match self.c.cq.pop() {
                Pop::Entry(e) => {
                    any = true;
                    let i = (e.cookie & 0xFF) as usize;
                    if e.cookie >> 8 == self.seq && i < n && !done[i] {
                        done[i] = true;
                        *left -= 1;
                        if e.status != status::OK {
                            err.get_or_insert(Error::Status(e.status));
                        }
                    }
                }
                Pop::Empty => return Ok(any),
                Pop::Corrupt => return Err(Error::NoAnswer), // (only our own driver writes there: it is broken)
            }
        }
    }

    /// Put one request in the submission ring, without waking anyone: its index there.
    fn put(&mut self, r: &Req, cookie: usize, again: bool) -> Result<u32, Error> {
        let index = self.c.sq.next_index();
        match self.c.sq.push_quiet(&Self::entry(r, self.seq << 8 | cookie as u64, again)) {
            Push::Done { .. } => Ok(index),
            // (at most ENTRIES outstanding: the chunk size, and the lost ones replace themselves)
            Push::Full | Push::Corrupt => Err(Error::NoAnswer),
        }
    }

    /// Has the driver taken the request that went in at ring index `index`? (Its consumer index is past it.)
    fn taken(&self, index: u32) -> bool {
        match self.c.sq.consumed() {
            Some(consumed) => consumed.wrapping_sub(index) <= dring::ENTRIES as u32 * 2 && consumed != index,
            None => true, // (a consumer index that cannot be: treat as lost and send again)
        }
    }

    fn kick(&mut self) {
        // One plain message per batch, always: a driver that has been restarted knows nothing of this page until it is told, and the cost of a message is
        // small beside what the batch saves.
        self.c.sq.kick();
        send(self.ep, [BLK_KICK, 0, 0]);
    }
}
