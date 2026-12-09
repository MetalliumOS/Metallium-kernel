//! The client's side of the block driver's rings (docs/DRIVER-PLAN.md, stage 2): a batch of reads and writes through the 64 KiB data area the driver and this
//! task share, with one wake-up message to the driver (only if it was asleep) and one wait for the whole batch.
//!
//! The client's buffer object is 16 pages of data and then the page of the rings. A request names bytes of the data area; the driver moves them to or from
//! the disk. The driver may run several at once and complete them in any order: each carries its index in the batch as its cookie.
use crate::dring::{self, status, Client, Entry, Pop, Push};
use crate::proto::blk::{BLK_KICK, DATA_BYTES, OP_READ, OP_WRITE, RING_CLASS};
use crate::{send, ticks, wait_word};

/// One request of a batch.
#[derive(Clone, Copy, Debug)]
pub struct Req {
    pub write: bool,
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
    /// The driver did not answer at all, even after being asked again.
    NoAnswer,
}

/// How long to wait for the driver before assuming it died and was restarted, then asking it again (it gives up on the device after 5 s itself).
const PATIENCE_TICKS: u64 = 800;

pub struct BlkRing {
    page: *mut u8,
    c: Client,
    ep: u64,
    patience: u64,
}

impl BlkRing {
    /// Set up the rings in the last page of `buffer` (the whole 17-page object, mapped here) and talk to the driver through endpoint slot `ep`.
    ///
    /// # Safety
    /// `buffer` must be the start of the client's 17-page block-driver buffer, mapped read-write in this task and not used for anything else while the
    /// `BlkRing` exists; no other `BlkRing` may use it.
    pub unsafe fn new(buffer: *mut u8, ep: u64) -> BlkRing {
        // SAFETY: the caller's contract: the object is 17 pages, so the ring page starts 16 pages in.
        let page = unsafe { buffer.add(DATA_BYTES as usize) };
        // SAFETY: `page` is a 4096-byte, page-aligned read-write mapping that nothing else touches yet.
        let c = unsafe {
            dring::init(page, RING_CLASS);
            Client::open(page, RING_CLASS).expect("a ring page just initialised")
        };
        BlkRing { page, c, ep, patience: PATIENCE_TICKS }
    }

    /// How long to wait for the driver before assuming it has died (tests only: the default is longer than the driver's own watchdog).
    pub fn set_patience(&mut self, ticks: u64) {
        self.patience = ticks;
    }

    /// Start over on a fresh page: what is in the rings is forgotten (the driver finds out when it next looks: it checks the indices it reads).
    fn reset(&mut self) {
        // SAFETY: `page` is the ring page `new` was given (its contract).
        self.c = unsafe {
            dring::init(self.page, RING_CLASS);
            Client::open(self.page, RING_CLASS).expect("a ring page just initialised")
        };
    }

    /// Run `reqs` (any number) and return when all are done. On the first failure, the rest of the batch is still waited for.
    pub fn run(&mut self, reqs: &[Req]) -> Result<(), Error> {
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

    fn entry(r: &Req, cookie: u64) -> Entry {
        Entry { cookie, arg: r.sector, offset: r.offset, len: r.len, op: if r.write { OP_WRITE } else { OP_READ }, flags: r.flags, buf: 0, status: 0 }
    }

    fn run_chunk(&mut self, chunk: &[Req], base: usize) -> Result<(), Error> {
        let mut done = [false; dring::ENTRIES];
        let mut left = chunk.len();
        let mut err = None;
        let mut asked_again = false;
        self.submit(chunk, base, &done, false);
        while left > 0 {
            match self.c.cq.pop() {
                Pop::Entry(e) => {
                    let i = (e.cookie as usize).wrapping_sub(base);
                    if i < chunk.len() && !done[i] {
                        done[i] = true;
                        left -= 1;
                        if e.status != status::OK {
                            err.get_or_insert(Error::Status(e.status));
                        }
                    }
                }
                Pop::Empty => {
                    if !self.c.cq.prepare_wait() {
                        continue;
                    }
                    let (addr, seen) = self.c.cq.wait_on();
                    let t0 = ticks();
                    // (the driver completes in batches and wakes us once; a timeout means it is gone or stuck)
                    let r = wait_word(addr, seen, self.patience);
                    if r == -9 && ticks() - t0 + 1 >= self.patience {
                        if asked_again {
                            return Err(Error::NoAnswer);
                        }
                        asked_again = true;
                        // forget the rings and ask for everything that is not done again (reads and writes of a whole sector range can be repeated)
                        self.reset();
                        self.submit(chunk, base, &done, true);
                    }
                }
                Pop::Corrupt => return Err(Error::NoAnswer), // (only our own driver writes there: it is broken)
            }
        }
        err.map_or(Ok(()), Err)
    }

    /// Put the requests that are not `done` in the ring and wake the driver if it needs it.
    /// (`again`: a second try, without the test flags of the first)
    fn submit(&mut self, chunk: &[Req], base: usize, done: &[bool; dring::ENTRIES], again: bool) {
        for (i, r) in chunk.iter().enumerate() {
            if done[i] {
                continue;
            }
            // (at most ENTRIES in flight: the chunk size, and the rings were empty when we started or reset)
            let mut e = Self::entry(r, (base + i) as u64);
            if again {
                e.flags = 0;
            }
            let p = self.c.sq.push_quiet(&e);
            debug_assert!(matches!(p, Push::Done { .. }));
        }
        // One plain message per batch, always: a driver that has been restarted knows nothing of this page until it is told, and the cost of a message is
        // small beside what the batch saves. (The "about to sleep" mark in the page is still kept by the driver, which lets it sleep without losing a request.)
        self.c.sq.kick();
        send(self.ep, [BLK_KICK, 0, 0]);
    }
}
