//! Driver rings: how a client and a driver exchange many requests without an IPC call for each (docs/DRIVER-PLAN.md, stage 1).
//!
//! One page is shared by one client and one driver. It holds two single-producer single-consumer rings of [`ENTRIES`] entries: the **submission** ring
//! (the client produces requests, the driver consumes them) and the **completion** ring (the driver produces answers, the client consumes them). A request
//! and its completion are the same [`Entry`]: the driver echoes `cookie`, and fills `status` and `len`. The client keeps at most `ENTRIES` requests
//! outstanding, so the completion ring always has room for the answers to everything the driver has accepted.
//!
//! ```text
//! 0x000  header: magic, version, class, entries
//! 0x040  SQ producer index   (own cache line)     0x0C0  CQ producer index
//! 0x080  SQ consumer index, 0x084 "consumer is about to sleep"        0x100  CQ consumer index, 0x104 the same
//! 0x200  SQ entries, ENTRIES * 32 bytes           0x600  CQ entries
//! 0xA00  free, up to 0x1000 (buffer tables and the like come in stage 2)
//! ```
//!
//! # The peer is not trusted
//! The page is shared, so the other side can write anything into it at any time, including the indices it does not own. Therefore:
//! * **Each side keeps its own index in private memory** and only *publishes* it. It never reads its own index back from the page. (The published copy is
//!   used once, when a task re-attaches after a restart: [`Client::open`] and [`Server::open`], which check it.)
//! * The peer's index is the only thing read from the page, and only if it is within the legal window: the number of entries between the two indices
//!   (free-running `u32`s, compared with wrapping subtraction) must be at most `ENTRIES`. Anything else is reported as *corrupt* and nothing is read or
//!   written; the driver's answer is to drop that client.
//! * An entry is copied out once, field by field, and only the copy is looked at ("double fetch" is impossible). Every slot is reached through
//!   `index & (ENTRIES - 1)`, so no index, however wrong, leaves the page.
//! * [`Entry::span`] is the one place a buffer reference is checked: handle in range, `offset + len` inside the buffer, no overflow.
//! * The client id of a request is stamped by the driver from the ring it came out of ([`Server::take`]), never taken from the page: a client could
//!   forge it.
//!
//! # Waking the other side
//! The library makes no system calls. Wanting a wake-up is a handshake that cannot lose one: before it sleeps, the consumer calls
//! [`Consumer::prepare_wait`], which marks it as "about to sleep" and looks at the ring once more; it sleeps only if that says so. The producer's
//! [`Producer::push`] looks at the mark after publishing and, if it is set, clears it and reports `wake: true`: that is the one time the caller must ring
//! the consumer's doorbell (`IRQ_RAISE` for a driver, which also waits for its device's interrupt; `WAIT_WORD`/`WAKE_WORD` on a word, or a message, for a
//! client). The doorbell has to be one that does not forget a ring that arrives just before the sleep, which both are. A producer that pushes a batch
//! uses [`Producer::push_quiet`] and then [`Producer::kick`] once. A wake-up may be spurious (the consumer just looks again).
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, Ordering};

pub const MAGIC: u32 = 0x474E_5244; // "DRNG"
pub const VERSION: u16 = 1;
/// Entries in each ring. A power of two, so that `index & MASK` is the slot.
pub const ENTRIES: usize = 32;
const MASK: u32 = ENTRIES as u32 - 1;
const WINDOW: u32 = ENTRIES as u32;
/// How many buffers a client can register with a driver (the handle is the index): the limit of [`Entry::buf`].
pub const MAX_BUFS: u16 = 16;
pub const PAGE: usize = 4096;
/// Bytes of the page the rings use; the rest is free.
pub const USED: usize = 0xA00;

const OFF_MAGIC: usize = 0x00;
const OFF_VERSION: usize = 0x04;
const OFF_CLASS: usize = 0x06;
const OFF_ENTRIES: usize = 0x08;
const SQ_PROD: usize = 0x040;
const SQ_CONS: usize = 0x080;
const SQ_WAIT: usize = 0x084;
const CQ_PROD: usize = 0x0C0;
const CQ_CONS: usize = 0x100;
const CQ_WAIT: usize = 0x104;
const SQ_ENT: usize = 0x200;
const CQ_ENT: usize = 0x600;
const ENTRY_BYTES: usize = 32;

/// The statuses every driver class shares (`Entry::status` of a completion); a class adds its own from `0x100`.
pub mod status {
    pub const OK: u16 = 0;
    /// The driver does not know the operation.
    pub const BAD_OP: u16 = 1;
    /// The buffer handle names no registered buffer.
    pub const BAD_BUF: u16 = 2;
    /// `offset + len` does not fit the buffer.
    pub const BAD_RANGE: u16 = 3;
    /// The device failed the request.
    pub const IO: u16 = 4;
    /// The driver is going away or was restarted and could not redo the request.
    pub const GONE: u16 = 5;
}

/// A request or a completion: 32 bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    /// The client's own tag for the request, echoed in the completion.
    pub cookie: u64,
    /// What the operation needs besides a buffer: a sector, a key, an address.
    pub arg: u64,
    /// Where in the buffer the data starts, and how many bytes (a completion: how many were done).
    pub offset: u32,
    pub len: u32,
    /// The operation, defined by the driver class.
    pub op: u16,
    pub flags: u16,
    /// The buffer handle: an index into the buffers the client registered, below [`MAX_BUFS`].
    pub buf: u16,
    /// A completion's result; see [`status`]. Ignored in a request.
    pub status: u16,
}

impl Entry {
    /// The buffer index, if the handle is in range.
    pub fn buf_index(&self) -> Option<usize> {
        (self.buf < MAX_BUFS).then_some(self.buf as usize)
    }

    /// The byte range `offset..offset + len` of a buffer that is `buf_len` bytes long, or `None` if it does not fit. This is what a driver must ask before it
    /// touches a client's buffer: the entry came from the other side of a shared page.
    pub fn span(&self, buf_len: u32) -> Option<core::ops::Range<usize>> {
        let end = self.offset as u64 + self.len as u64; // (two u32s: cannot overflow a u64)
        (end <= buf_len as u64).then_some(self.offset as usize..end as usize)
    }

    /// The answer to this request: the same cookie, op and buffer, with the result.
    pub fn done(&self, status: u16, len: u32) -> Entry {
        Entry { status, len, ..*self }
    }
}

/// A request with the client it came from: set by the driver, from the ring, so it cannot be forged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tagged {
    pub client: u16,
    pub entry: Entry,
}

/// The addresses of one ring in the page.
#[derive(Clone, Copy)]
struct Raw {
    base: *mut u8,
    prod: usize,
    cons: usize,
    wait: usize,
    ent: usize,
}

impl Raw {
    fn word(&self, off: usize) -> &AtomicU32 {
        // SAFETY: `base` is the 4096-byte, 4-aligned page the constructors were given (their contract), and `off` is one of the constant, 4-aligned offsets above, all
        // below `USED`; an `AtomicU32` is the type for a word the other side may write at any time. The page outlives every handle (the same contract).
        unsafe { &*(self.base.add(off) as *const AtomicU32) }
    }
    fn prod(&self) -> &AtomicU32 {
        self.word(self.prod)
    }
    fn cons(&self) -> &AtomicU32 {
        self.word(self.cons)
    }
    fn wait(&self) -> &AtomicU32 {
        self.word(self.wait)
    }

    fn slot(&self, index: u32) -> *mut u8 {
        // SAFETY: `index & MASK` is below ENTRIES, and `ent + ENTRIES * 32` is at most `USED`, inside the page.
        unsafe { self.base.add(self.ent + (index & MASK) as usize * ENTRY_BYTES) }
    }

    fn read(&self, index: u32) -> Entry {
        let p = self.slot(index);
        // SAFETY: `p` is a 32-byte slot inside the page (see `slot`); each field is read once, with volatile reads, because the other side may write the page.
        unsafe {
            Entry {
                cookie: read_volatile(p as *const u64),
                arg: read_volatile(p.add(8) as *const u64),
                offset: read_volatile(p.add(16) as *const u32),
                len: read_volatile(p.add(20) as *const u32),
                op: read_volatile(p.add(24) as *const u16),
                flags: read_volatile(p.add(26) as *const u16),
                buf: read_volatile(p.add(28) as *const u16),
                status: read_volatile(p.add(30) as *const u16),
            }
        }
    }

    fn write(&self, index: u32, e: &Entry) {
        let p = self.slot(index);
        // SAFETY: as `read`; the slot is free (the producer only writes a slot the consumer has published as consumed), and the consumer reads it only after the producer index passes it.
        unsafe {
            write_volatile(p as *mut u64, e.cookie);
            write_volatile(p.add(8) as *mut u64, e.arg);
            write_volatile(p.add(16) as *mut u32, e.offset);
            write_volatile(p.add(20) as *mut u32, e.len);
            write_volatile(p.add(24) as *mut u16, e.op);
            write_volatile(p.add(26) as *mut u16, e.flags);
            write_volatile(p.add(28) as *mut u16, e.buf);
            write_volatile(p.add(30) as *mut u16, e.status);
        }
    }
}

fn sq(base: *mut u8) -> Raw {
    Raw { base, prod: SQ_PROD, cons: SQ_CONS, wait: SQ_WAIT, ent: SQ_ENT }
}

fn cq(base: *mut u8) -> Raw {
    Raw { base, prod: CQ_PROD, cons: CQ_CONS, wait: CQ_WAIT, ent: CQ_ENT }
}

/// The outcome of adding an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Push {
    /// Added. `wake`: the consumer had said it was about to sleep, so ring its doorbell now (see the module documentation).
    Done { wake: bool },
    /// The ring is full: try again after the consumer has taken some.
    Full,
    /// The consumer's index is not one a consumer can have: the other side is broken or hostile.
    Corrupt,
}

/// The outcome of taking an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pop {
    Entry(Entry),
    Empty,
    /// The producer's index is not one a producer can have: the other side is broken or hostile. Nothing was read.
    Corrupt,
}

/// The producing end of one ring.
pub struct Producer {
    r: Raw,
    /// The next index to write: private, published after each entry.
    head: u32,
}

impl Producer {
    /// The address of the producer's index word in this task: what a `WAKE_WORD` after a push that said `wake` names (the consumer waits on the same word with
    /// `WAIT_WORD`, expecting the value it has seen).
    pub fn index_addr(&self) -> usize {
        self.r.base as usize + self.r.prod
    }

    /// The index the next entry will have in the ring (what [`Consumer::consumed`] of the other side must pass for it to have been taken).
    pub fn next_index(&self) -> u32 {
        self.head
    }

    /// The consumer's published index: how many entries the other side says it has taken (`None`: not a number it can have).
    pub fn consumed(&self) -> Option<u32> {
        let c = self.r.cons().load(Ordering::Acquire);
        (self.head.wrapping_sub(c) <= WINDOW).then_some(c)
    }

    /// How many entries can be added now (`None`: the consumer's index is corrupt).
    pub fn space(&self) -> Option<usize> {
        let used = self.head.wrapping_sub(self.r.cons().load(Ordering::Acquire));
        (used <= WINDOW).then(|| (WINDOW - used) as usize)
    }

    /// Add an entry without looking at whether the consumer sleeps: for a batch, finished by one [`Producer::kick`].
    pub fn push_quiet(&mut self, e: &Entry) -> Push {
        match self.space() {
            None => return Push::Corrupt,
            Some(0) => return Push::Full,
            Some(_) => {}
        }
        self.r.write(self.head, e);
        self.head = self.head.wrapping_add(1);
        // (SeqCst: it is one half of the handshake with `prepare_wait`)
        self.r.prod().store(self.head, Ordering::SeqCst);
        Push::Done { wake: false }
    }

    /// After a batch: `true` if the consumer is about to sleep and must be woken. Clears the mark, so it says `true` once.
    pub fn kick(&self) -> bool {
        self.r.wait().swap(0, Ordering::SeqCst) != 0
    }

    /// Add an entry, and say whether to ring the doorbell.
    pub fn push(&mut self, e: &Entry) -> Push {
        match self.push_quiet(e) {
            Push::Done { .. } => Push::Done { wake: self.kick() },
            other => other,
        }
    }
}

/// The consuming end of one ring.
pub struct Consumer {
    r: Raw,
    /// The next index to read: private, published after each entry.
    tail: u32,
}

impl Consumer {
    /// The address of the producer's index word in this task, and the value it holds while the ring is empty: `WAIT_WORD(addr, value, timeout)` after
    /// [`Consumer::prepare_wait`] said to sleep. (The producer changes the word with its next push.)
    pub fn wait_on(&self) -> (usize, u32) {
        (self.r.base as usize + self.r.prod, self.tail)
    }

    /// How many entries are waiting (`None`: the producer's index is corrupt).
    pub fn pending(&self) -> Option<usize> {
        let n = self.r.prod().load(Ordering::Acquire).wrapping_sub(self.tail);
        (n <= WINDOW).then_some(n as usize)
    }

    /// Take the oldest entry.
    pub fn pop(&mut self) -> Pop {
        match self.pending() {
            None => Pop::Corrupt,
            Some(0) => Pop::Empty,
            Some(_) => {
                let e = self.r.read(self.tail);
                self.tail = self.tail.wrapping_add(1);
                // (the entry is copied out: now the producer may reuse the slot)
                self.r.cons().store(self.tail, Ordering::Release);
                Pop::Entry(e)
            }
        }
    }

    /// Before sleeping: say so, then look once more. `true`: the ring is still empty, go to sleep (a push from now on will report `wake`). `false`: something
    /// arrived, do not sleep. Whichever the answer, a spurious wake-up afterwards is harmless.
    pub fn prepare_wait(&mut self) -> bool {
        self.r.wait().store(1, Ordering::SeqCst);
        if self.r.prod().load(Ordering::SeqCst) == self.tail {
            true
        } else {
            self.r.wait().store(0, Ordering::SeqCst);
            false
        }
    }
}

/// Why a page cannot be opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenError {
    /// Not a ring page (or not initialised yet).
    BadMagic,
    /// A different version of the layout.
    BadVersion,
    /// A different number of entries, or a different driver class than the caller expects.
    Mismatch,
    /// The published indices are not ones a client and a driver can have.
    Corrupt,
}

/// Set a page up as a ring page for a driver class: zero the used part and write the header. Done once, by whoever creates the page, before either side
/// opens it.
///
/// # Safety
/// `base` must be the start of a 4096-byte region, 4-aligned, mapped read-write in this task, that nothing else is using yet.
pub unsafe fn init(base: *mut u8, class: u16) {
    // SAFETY: the caller's contract: `USED` bytes from `base` are ours to write.
    unsafe {
        core::ptr::write_bytes(base, 0, USED);
        write_volatile(base.add(OFF_VERSION) as *mut u16, VERSION);
        write_volatile(base.add(OFF_CLASS) as *mut u16, class);
        write_volatile(base.add(OFF_ENTRIES) as *mut u32, ENTRIES as u32);
        write_volatile(base.add(OFF_MAGIC) as *mut u32, MAGIC); // (last: a page with its magic is complete)
    }
}

fn check_header(base: *mut u8, class: u16) -> Result<(), OpenError> {
    // SAFETY: the callers' contract: `base` is a mapped, 4-aligned 4096-byte page; the header words are inside it and 2- or 4-aligned.
    let (magic, version, c, n) = unsafe {
        (
            read_volatile(base.add(OFF_MAGIC) as *const u32),
            read_volatile(base.add(OFF_VERSION) as *const u16),
            read_volatile(base.add(OFF_CLASS) as *const u16),
            read_volatile(base.add(OFF_ENTRIES) as *const u32),
        )
    };
    if magic != MAGIC {
        return Err(OpenError::BadMagic);
    }
    if version != VERSION {
        return Err(OpenError::BadVersion);
    }
    if c != class || n != ENTRIES as u32 {
        return Err(OpenError::Mismatch);
    }
    Ok(())
}

/// The published indices of a ring, checked: the producer's index `p` and the consumer's `c`, with `p - c` at most `ENTRIES`.
fn published(r: &Raw) -> Result<(u32, u32), OpenError> {
    let (p, c) = (r.prod().load(Ordering::Acquire), r.cons().load(Ordering::Acquire));
    (p.wrapping_sub(c) <= WINDOW).then_some((p, c)).ok_or(OpenError::Corrupt)
}

/// The client's two ends: it submits requests and takes completions.
pub struct Client {
    pub sq: Producer,
    pub cq: Consumer,
}

impl Client {
    /// Attach to an initialised page, resuming from the indices published in it (a fresh page has zeros; a client that restarted finds where it was).
    ///
    /// # Safety
    /// `base` must be a 4096-byte, 4-aligned region mapped read-write in this task, set up by [`init`], that stays mapped while the `Client` is used.
    pub unsafe fn open(base: *mut u8, class: u16) -> Result<Client, OpenError> {
        check_header(base, class)?;
        let (s, c) = (sq(base), cq(base));
        let ((sp, _), (_, cc)) = (published(&s)?, published(&c)?);
        Ok(Client { sq: Producer { r: s, head: sp }, cq: Consumer { r: c, tail: cc } })
    }
}

/// The driver's two ends for one client: it takes requests and completes them. `id` is the client's number in the driver's table.
pub struct Server {
    pub id: u16,
    pub sq: Consumer,
    pub cq: Producer,
}

/// What [`Server::take`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    Request(Tagged),
    Empty,
    Corrupt,
}

impl Server {
    /// Attach to an initialised page for client `id`, resuming from the published indices: after a restart, the driver finds the requests it had taken but
    /// not completed behind `cq`'s producer index, and those it had not taken yet in front of `sq`'s consumer index.
    ///
    /// # Safety
    /// As [`Client::open`].
    pub unsafe fn open(base: *mut u8, class: u16, id: u16) -> Result<Server, OpenError> {
        check_header(base, class)?;
        let (s, c) = (sq(base), cq(base));
        let ((_, sc), (cp, _)) = (published(&s)?, published(&c)?);
        Ok(Server { id, sq: Consumer { r: s, tail: sc }, cq: Producer { r: c, head: cp } })
    }

    /// The next request, stamped with this client's id.
    pub fn take(&mut self) -> Next {
        match self.sq.pop() {
            Pop::Entry(entry) => Next::Request(Tagged { client: self.id, entry }),
            Pop::Empty => Next::Empty,
            Pop::Corrupt => Next::Corrupt,
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::boxed::Box;
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::{Arc, Condvar, Mutex};
    use std::vec::Vec;

    /// A page-aligned page.
    #[repr(C, align(4096))]
    struct Page([u8; PAGE]);

    fn page() -> Box<Page> {
        Box::new(Page([0; PAGE]))
    }

    fn base(p: &mut Page) -> *mut u8 {
        p.0.as_mut_ptr()
    }

    /// (`b` is the page's pointer, taken once per test: borrowing the page again would invalidate it.)
    /// A page set up for class 7, with both ends open.
    fn pair(b: *mut u8) -> (Client, Server) {
        // SAFETY: `p` is a live, 4096-aligned 4096-byte page that outlives the handles in each test.
        unsafe {
            init(b, 7);
            (Client::open(b, 7).unwrap(), Server::open(b, 7, 3).unwrap())
        }
    }

    fn req(i: u64) -> Entry {
        Entry { cookie: i, arg: i * 3, offset: (i % 100) as u32, len: 16, op: 1, flags: 0, buf: (i % 16) as u16, status: 0xFFFF }
    }

    // a miri run has no time for millions of rounds
    fn scale(n: u32) -> u32 {
        if cfg!(miri) {
            n / 400
        } else {
            n
        }
    }

    #[test]
    fn the_layout_fits_the_page_and_the_entry_is_32_bytes() {
        assert_eq!(core::mem::size_of::<Entry>(), ENTRY_BYTES);
        assert!(ENTRIES.is_power_of_two());
        const { assert!(SQ_ENT + ENTRIES * ENTRY_BYTES <= CQ_ENT && CQ_ENT + ENTRIES * ENTRY_BYTES == USED && USED <= PAGE) };
        // every index and flag word is in its own cache line (the producer's and the consumer's do not share one)
        let lines = [SQ_PROD / 64, SQ_CONS / 64, CQ_PROD / 64, CQ_CONS / 64];
        assert!((0..4).all(|i| (0..4).all(|j| i == j || lines[i] != lines[j])));
        const { assert!(SQ_WAIT / 64 == SQ_CONS / 64 && CQ_WAIT / 64 == CQ_CONS / 64) };
        const { assert!(OFF_ENTRIES + 4 <= SQ_PROD) };
    }

    #[test]
    fn requests_come_out_in_order_with_the_client_id_across_many_wraparounds() {
        let mut pg = page();
        let b = base(&mut pg);
        let (mut c, mut s) = pair(b);
        let mut next = 0u64;
        for round in 0..scale(20_000) {
            let burst = 1 + (round as usize * 7) % ENTRIES;
            for _ in 0..burst {
                assert!(matches!(c.sq.push(&req(next)), Push::Done { .. }));
                next += 1;
            }
            for k in 0..burst as u64 {
                let want = next - burst as u64 + k;
                assert_eq!(s.take(), Next::Request(Tagged { client: 3, entry: req(want) }));
            }
            assert_eq!(s.take(), Next::Empty);
        }
    }

    #[test]
    fn a_full_ring_refuses_and_an_empty_one_is_empty() {
        let mut pg = page();
        let b = base(&mut pg);
        let (mut c, mut s) = pair(b);
        assert_eq!(s.take(), Next::Empty);
        assert_eq!(c.cq.pop(), Pop::Empty);
        for i in 0..ENTRIES as u64 {
            assert!(matches!(c.sq.push(&req(i)), Push::Done { .. }));
        }
        assert_eq!(c.sq.space(), Some(0));
        assert_eq!(c.sq.push(&req(99)), Push::Full);
        assert_eq!(s.take(), Next::Request(Tagged { client: 3, entry: req(0) }));
        assert_eq!(c.sq.space(), Some(1));
        assert!(matches!(c.sq.push(&req(99)), Push::Done { .. }));
    }

    #[test]
    fn a_completion_is_the_request_with_the_result_and_the_cookie_comes_back() {
        let mut pg = page();
        let b = base(&mut pg);
        let (mut c, mut s) = pair(b);
        c.sq.push(&req(5));
        let Next::Request(t) = s.take() else { panic!() };
        assert_eq!(s.cq.push(&t.entry.done(status::OK, 4096)), Push::Done { wake: false });
        let Pop::Entry(done) = c.cq.pop() else { panic!() };
        assert_eq!((done.cookie, done.arg, done.status, done.len), (5, 15, status::OK, 4096));
    }

    #[test]
    fn a_hostile_producer_index_is_reported_and_nothing_is_read() {
        let mut pg = page();
        let b = base(&mut pg);
        let (_c, mut s) = pair(b);
        // the client claims four billion, then one more than the ring holds, then exactly full, then "behind" the consumer
        for (claim, expect_corrupt) in [(u32::MAX, true), (WINDOW + 1, true), (WINDOW, false), (u32::MAX - 5, true), (0u32.wrapping_sub(1), true)] {
            // SAFETY: test only: `b` is the live page; SQ_PROD is a 4-aligned word in it.
            unsafe { write_volatile(b.add(SQ_PROD) as *mut u32, claim) };
            let got = s.sq.pop();
            assert_eq!(got == Pop::Corrupt, expect_corrupt, "claimed {claim}: {got:?}");
            if !expect_corrupt {
                // exactly full is legal: it hands out garbage entries, never anything outside the page
                assert!(matches!(got, Pop::Entry(_)));
                // SAFETY: as above.
                unsafe { write_volatile(b.add(SQ_PROD) as *mut u32, 0) };
                s.sq.tail = 0;
            }
        }
        // and the consumer did not move on a corrupt index
        assert_eq!(s.sq.tail, 0);
    }

    #[test]
    fn a_hostile_consumer_index_stops_the_producer_instead_of_overwriting_unread_entries() {
        let mut pg = page();
        let b = base(&mut pg);
        let (mut c, _s) = pair(b);
        for i in 0..5 {
            c.sq.push(&req(i));
        }
        // the driver claims to have consumed more than was ever produced, or a lot fewer than the window allows
        // (a claim inside the window, like u32::MAX here, is indistinguishable from a slow consumer and only costs the consumer its own entries)
        for claim in [100u32, 5 + 1, 5u32.wrapping_sub(WINDOW + 1), 5u32.wrapping_sub(WINDOW + 1000)] {
            // SAFETY: test only: `b` is the live page; SQ_CONS is a 4-aligned word in it.
            unsafe { write_volatile(b.add(SQ_CONS) as *mut u32, claim) };
            assert_eq!(c.sq.push(&req(9)), Push::Corrupt, "claimed {claim}");
            assert_eq!(c.sq.space(), None);
        }
    }

    #[test]
    fn overwriting_the_published_copy_of_your_own_index_changes_nothing() {
        let mut pg = page();
        let b = base(&mut pg);
        let (mut c, mut s) = pair(b);
        for i in 0..4 {
            c.sq.push(&req(i));
        }
        // the driver rewrites the client's published producer index (and the client the driver's consumer index) with rubbish
        // SAFETY: test only: `b` is the live page; both are 4-aligned words in it.
        unsafe {
            write_volatile(b.add(SQ_PROD) as *mut u32, 3);
            write_volatile(b.add(SQ_PROD) as *mut u32, 4);
            write_volatile(b.add(SQ_CONS) as *mut u32, 0);
        }
        // each side's private index is what counts: the driver reads four, in order
        for i in 0..4 {
            assert_eq!(s.take(), Next::Request(Tagged { client: 3, entry: req(i) }));
        }
        assert_eq!(s.take(), Next::Empty);
    }

    #[test]
    fn random_entries_never_yield_a_range_outside_the_buffer() {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut rnd = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for _ in 0..scale(200_000) {
            let r = rnd();
            let e = Entry { cookie: rnd(), arg: rnd(), offset: r as u32, len: (r >> 32) as u32, op: rnd() as u16, flags: rnd() as u16, buf: rnd() as u16, status: rnd() as u16 };
            let buf_len = match rnd() % 4 {
                0 => 0,
                1 => 4096,
                2 => u32::MAX,
                _ => rnd() as u32,
            };
            if let Some(range) = e.span(buf_len) {
                assert!(range.start <= range.end && range.end as u64 <= buf_len as u64, "{e:?} {buf_len}");
            }
            if let Some(i) = e.buf_index() {
                assert!(i < MAX_BUFS as usize);
            }
        }
        // the edges
        let e = |offset, len| Entry { offset, len, ..Entry::default() };
        assert_eq!(e(0, 0).span(0), Some(0..0));
        assert_eq!(e(4096, 0).span(4096), Some(4096..4096));
        assert_eq!(e(1, 4096).span(4096), None);
        assert_eq!(e(u32::MAX, u32::MAX).span(u32::MAX), None, "the sum overflows a u32");
        assert_eq!(e(u32::MAX, 1).span(u32::MAX), None);
    }

    #[test]
    fn garbage_in_the_entries_does_not_hurt_the_ring() {
        let mut pg = page();
        let b = base(&mut pg);
        let (mut c, mut s) = pair(b);
        // fill the whole entry area of the submission ring with 0xFF, then publish four entries of it
        // SAFETY: test only: SQ_ENT .. SQ_ENT + ENTRIES * 32 is inside the live page.
        unsafe { core::ptr::write_bytes(b.add(SQ_ENT), 0xFF, ENTRIES * ENTRY_BYTES) };
        for _ in 0..4 {
            c.sq.push_quiet(&Entry::default());
        }
        // (the pushes overwrote the first four with real ones; the garbage is behind them. Publish further than was written:)
        // SAFETY: as above; SQ_PROD is a word in the page.
        unsafe { write_volatile(b.add(SQ_PROD) as *mut u32, ENTRIES as u32) };
        let mut n = 0;
        while let Next::Request(t) = s.take() {
            assert_eq!(t.client, 3);
            if let Some(r) = t.entry.span(4096) {
                assert!(r.end <= 4096);
            }
            n += 1;
        }
        assert_eq!(n, ENTRIES);
    }

    #[test]
    fn the_header_is_checked_when_a_page_is_opened() {
        let mut pg = page();
        let b = base(&mut pg);
        // SAFETY: test only: `b` is a live, aligned 4096-byte page; the writes are to header words in it.
        unsafe {
            assert_eq!(Client::open(b, 7).err(), Some(OpenError::BadMagic), "not initialised");
            init(b, 7);
            assert_eq!(Client::open(b, 8).err(), Some(OpenError::Mismatch), "another driver class");
            write_volatile(b.add(OFF_VERSION) as *mut u16, VERSION + 1);
            assert_eq!(Server::open(b, 7, 0).err(), Some(OpenError::BadVersion));
            write_volatile(b.add(OFF_VERSION) as *mut u16, VERSION);
            write_volatile(b.add(OFF_ENTRIES) as *mut u32, 64);
            assert_eq!(Server::open(b, 7, 0).err(), Some(OpenError::Mismatch), "another ring size");
            write_volatile(b.add(OFF_ENTRIES) as *mut u32, ENTRIES as u32);
            write_volatile(b.add(CQ_PROD) as *mut u32, 1000);
            assert_eq!(Server::open(b, 7, 0).err(), Some(OpenError::Corrupt), "published indices that cannot be");
            write_volatile(b.add(CQ_PROD) as *mut u32, 0);
            assert!(Server::open(b, 7, 0).is_ok());
        }
    }

    #[test]
    fn a_driver_that_restarts_resumes_where_it_was() {
        let mut pg = page();
        let b = base(&mut pg);
        let (mut c, mut s) = pair(b);
        for i in 0..10 {
            c.sq.push(&req(i));
        }
        // the driver takes four, completes three, and dies
        for i in 0..4 {
            let Next::Request(t) = s.take() else { panic!() };
            assert_eq!(t.entry.cookie, i);
            if i < 3 {
                s.cq.push(&t.entry.done(status::OK, 1));
            }
        }
        let _ = s; // (the driver is gone: its private indices with it)
        // the new instance attaches to the same page: it sees six requests not yet taken
        // SAFETY: `b` is the live page that `pair` set up and `c` still uses.
        let mut s2 = unsafe { Server::open(b, 7, 3).unwrap() };
        for i in 4..10 {
            assert_eq!(s2.take(), Next::Request(Tagged { client: 3, entry: req(i) }), "request {i} was lost or repeated");
        }
        assert_eq!(s2.take(), Next::Empty);
        // (the fourth, taken and not completed, is the client's to resubmit or the driver's to redo: the cookie says which)
        s2.cq.push(&req(9).done(status::OK, 1));
        let done: Vec<u64> = (0..4).map(|_| match c.cq.pop() { Pop::Entry(e) => e.cookie, other => panic!("{other:?}") }).collect();
        assert_eq!(done, [0, 1, 2, 9]);
    }

    #[test]
    fn the_consumer_is_woken_only_if_it_said_it_was_about_to_sleep() {
        let mut pg = page();
        let b = base(&mut pg);
        let (mut c, mut s) = pair(b);
        // awake and busy: no push asks for a doorbell
        assert_eq!(c.sq.push(&req(0)), Push::Done { wake: false });
        assert_eq!(s.sq.pop(), Pop::Entry(req(0)));
        // empty, goes to sleep: the next push asks once, not again
        assert!(s.sq.prepare_wait(), "empty: sleep");
        assert_eq!(c.sq.push(&req(1)), Push::Done { wake: true });
        assert_eq!(c.sq.push(&req(2)), Push::Done { wake: false });
        // something is already there when it prepares: it must not sleep, and nobody is asked to ring
        assert!(!s.sq.prepare_wait(), "not empty: do not sleep");
        assert_eq!(c.sq.push(&req(3)), Push::Done { wake: false });
        // a batch asks once, at its end
        while let Pop::Entry(_) = s.sq.pop() {}
        assert!(s.sq.prepare_wait());
        for i in 0..5 {
            assert_eq!(c.sq.push_quiet(&req(i)), Push::Done { wake: false });
        }
        assert!(c.sq.kick());
        assert!(!c.sq.kick());
    }

    /// A doorbell that remembers a ring until the sleeper takes it (what `IRQ_RAISE` and a word wait both do).
    struct Bell(Mutex<bool>, Condvar);
    impl Bell {
        fn ring(&self) {
            *self.0.lock().unwrap() = true;
            self.1.notify_one();
        }
        /// `false`: timed out, i.e. a wake-up was lost.
        fn sleep(&self) -> bool {
            let g = self.0.lock().unwrap();
            let (mut g, t) = self.1.wait_timeout_while(g, std::time::Duration::from_secs(10), |rung| !*rung).unwrap();
            *g = false;
            !t.timed_out()
        }
    }

    /// Where a thread's `Producer` or `Consumer` goes: the pointer is the page's, and the page outlives the threads (the test joins them).
    struct Send_<T>(T);
    // SAFETY: test only: the raw pointer inside points into a page that outlives both threads; each end is used by one thread.
    unsafe impl<T> Send for Send_<T> {}

    #[test]
    fn one_producer_and_one_consumer_lose_nothing_and_never_sleep_through_a_push() {
        let mut pg = page();
        let b = base(&mut pg);
        let (c, s) = pair(b);
        let total = scale(300_000) as u64;
        let bell = Arc::new(Bell(Mutex::new(false), Condvar::new()));
        let (cp, sp) = (Send_(c), Send_(s));
        let b1 = bell.clone();
        let producer = std::thread::spawn(move || {
            let mut c = cp;
            let mut i = 0;
            while i < total {
                match c.0.sq.push(&req(i)) {
                    Push::Done { wake } => {
                        if wake {
                            b1.ring();
                        }
                        i += 1;
                    }
                    Push::Full => std::thread::yield_now(),
                    Push::Corrupt => panic!("corrupt"),
                }
            }
        });
        let consumer = std::thread::spawn(move || {
            let mut s = sp;
            let mut expect = 0;
            while expect < total {
                match s.0.sq.pop() {
                    Pop::Entry(e) => {
                        assert_eq!(e, req(expect), "lost or reordered");
                        expect += 1;
                    }
                    Pop::Empty => {
                        if s.0.sq.prepare_wait() {
                            assert!(bell.sleep(), "slept through a push: a wake-up was lost at entry {expect}");
                        }
                    }
                    Pop::Corrupt => panic!("corrupt"),
                }
            }
        });
        producer.join().unwrap();
        consumer.join().unwrap();
    }

    #[test]
    fn requests_and_completions_cross_two_threads_in_full_duplex() {
        let mut pg = page();
        let b = base(&mut pg);
        let (c, s) = pair(b);
        let total = scale(100_000) as u64;
        let done = Arc::new(AtomicBool::new(false));
        let (cp, sp, d2) = (Send_(c), Send_(s), done.clone());
        // the driver: takes requests and completes them as it goes, never more than the completion ring can hold
        let driver = std::thread::spawn(move || {
            let mut s = sp;
            let mut served = 0;
            while served < total && !d2.load(SeqCst) {
                if s.0.cq.space().unwrap() == 0 {
                    std::thread::yield_now();
                    continue;
                }
                if let Next::Request(t) = s.0.take() {
                    assert_eq!(t.client, 3);
                    while !matches!(s.0.cq.push(&t.entry.done(status::OK, t.entry.cookie as u32)), Push::Done { .. }) {
                        std::thread::yield_now();
                    }
                    served += 1;
                }
            }
        });
        // the client: keeps at most ENTRIES outstanding
        let mut c = cp;
        let (mut sent, mut got) = (0u64, 0u64);
        while got < total {
            while sent < total && sent - got < ENTRIES as u64 {
                assert!(matches!(c.0.sq.push(&req(sent)), Push::Done { .. }), "the completion ring's room guarantee");
                sent += 1;
            }
            match c.0.cq.pop() {
                Pop::Entry(e) => {
                    assert_eq!((e.cookie, e.status, e.len), (got, status::OK, got as u32), "completion lost or out of order");
                    got += 1;
                }
                Pop::Empty => std::thread::yield_now(),
                Pop::Corrupt => panic!("corrupt"),
            }
        }
        done.store(true, SeqCst);
        driver.join().unwrap();
    }
}
