//! The wire format of what the program manager brokers between programs: intents and notifications (runtime plan, phase 4).
//!
//! Every endpoint here carries three words, so a message is built over several calls and then finished with one: `BEGIN` clears the caller's draft, `PART` fills one 16-byte
//! piece of one field (`w0 = PART | field << 8 | chunk << 16`, `w1`/`w2` the 16 bytes), and a finishing call (`INTENT_SEND`, `NOTIFY_POST`) uses the draft and clears it. The draft belongs to
//! the calling task; the manager tells callers apart by the sender the kernel stamps on the call, never by anything in the message. A field ends at its first zero byte (text has no
//! zero byte); a field longer than its limit, a chunk past it and a field that does not exist are refused.
//!
//! Intents travel back to the receiving ability through a *mailbox* in the board page (read-only to programs): the manager writes the intent, raises the entry's intent counter and
//! wakes the ability; the ability reads it, handles it and tells the manager it is done (`INTENT_ACK`), so the next one can follow.
use alloc::string::String;

/// What a program may ask the manager on its program endpoint (next to `OP_SAVE` 9 and the service registry's 18 and 19, `OP_SUSPENDED` 20).
pub const OP_MSG_BEGIN: u64 = 22;
pub const OP_MSG_PART: u64 = 23;
/// Send the draft as an intent: `w0 = 24 | flags << 8` (bit 0: bring the target to the foreground). Replies `[status, started, 0]`: `started` is 1 when the target was not running and the manager started it.
pub const OP_INTENT_SEND: u64 = 24;
/// The receiving ability has handled the intent in its mailbox.
pub const OP_INTENT_ACK: u64 = 25;
/// Post the draft as a notification: `w0 = 26 | id << 8 | priority << 40 | ongoing << 42` (`id` is 32 bits). The same id replaces the notification.
pub const OP_NOTIFY_POST: u64 = 26;
/// Take the notification with `id` (`w0 = 27 | id << 8`) back.
pub const OP_NOTIFY_CANCEL: u64 = 27;
/// What a shell client (a program with `permission = shell`, the shade and the home screen) may ask on the control endpoint, next to the ops of the program manager's control protocol:
/// the same BEGIN, PART and INTENT_SEND (an intent from the system: no `sends` declaration needed), and these three, whose `w1`/`w2` name the posting program and `w0 = op | id << 8`.
/// DISMISS removes a notification that is not ongoing; TAP delivers its tap intent to the program that posted it (bringing it to the foreground) and removes it; BLOCK (`w0 = 30 | blocked << 8`,
/// no id) stops a program's notifications (or lets them through again) for good.
pub const OP_NOTIF_DISMISS: u64 = 28;
pub const OP_NOTIF_TAP: u64 = 29;
pub const OP_NOTIF_BLOCK: u64 = 30;
/// The slot a shell client finds the notification board in (read-only, mapped by `Shade::attach`). A program starts with eight slots, and this is the one a program with `permission = admin`
/// has its revoke capability in: a shell client that is also an administrator has no board (it asks the manager for what it needs instead).
pub const NOTIF_SLOT: u64 = 4;
/// What one program may have posted at once.
pub const MAX_PER_APP: usize = 8;

// the fields of a draft
pub const F_ACTION: u64 = 0;
pub const F_TARGET: u64 = 1;
pub const F_DATA: u64 = 2;
pub const F_TITLE: u64 = 3;
pub const F_TEXT: u64 = 4;
/// Two numbers: the intent's extras (chunk 0, `w1`/`w2` as they are).
pub const F_NUMS: u64 = 5;
/// Most bytes of each text field (action, target, data, title, text).
pub const LIMIT: [usize; 5] = [32, 16, 96, 32, 96];
pub const MAX_ACTION: usize = LIMIT[0];
pub const MAX_TARGET: usize = LIMIT[1];
pub const MAX_DATA: usize = LIMIT[2];
pub const MAX_TITLE: usize = LIMIT[3];
pub const MAX_TEXT: usize = LIMIT[4];

// status codes of the message calls (the manager's own set continues: 12 and 13)
/// No program handles that action (or the target named does not).
pub const E_NOHANDLER: u64 = 12;
/// The target's inbox, or the posting program's notification list, is full.
pub const E_BUSY: u64 = 13;
/// The draft is missing, or a field is not valid.
pub const E_INVALID: u64 = 14;
/// The user has switched this program's notifications off.
pub const E_BLOCKED: u64 = 15;

// the mailbox: after the board's entries, `MAIL_SIZE` bytes for each entry
pub const MAIL_BASE: usize = crate::ability::ENTRIES * crate::ability::ENTRY;
pub const MAIL_SIZE: usize = 224;
/// The intent counter in a board entry (a u32): the manager raises it after writing the mailbox; it is 0 when the ability starts.
pub const O_INTENT: usize = 28;
pub const M_ACTION_LEN: usize = 0;
pub const M_DATA_LEN: usize = 1;
pub const M_FROM_LEN: usize = 2;
pub const M_FLAGS: usize = 3;
pub const M_ACTION: usize = 4;
pub const M_FROM: usize = 36;
pub const M_DATA: usize = 52;
pub const M_EXTRA0: usize = 152;
pub const M_EXTRA1: usize = 160;
const _: () = assert!(MAIL_BASE + crate::ability::ENTRIES * MAIL_SIZE <= 4096 && M_EXTRA1 + 8 <= MAIL_SIZE && M_DATA + MAX_DATA <= M_EXTRA0);

/// The notification board: a page of records the manager keeps up to date and a shell client reads (a seqlock: the sequence number is odd while a record is being written).
/// Header: `u32` sequence, `u32` number of notifications; then `NB_RECORD`-byte records, the newest priority first.
pub const NB_HEADER: usize = 16;
pub const NB_RECORD: usize = 192;
pub const NB_MAX: usize = (4096 - NB_HEADER) / NB_RECORD;
pub const NB_ID: usize = 0; // u32
pub const NB_PRIO: usize = 4; // u8
pub const NB_FLAGS: usize = 5; // u8: bit 0 ongoing
pub const NB_TITLE_LEN: usize = 6; // u8
pub const NB_TEXT_LEN: usize = 7; // u8
pub const NB_APP: usize = 8; // [u8; 16]
pub const NB_TITLE: usize = 24; // [u8; 32]
pub const NB_TEXT: usize = 56; // [u8; 96]
pub const NB_TIME: usize = 152; // u64: seconds since the epoch if the clock is set, else 0
pub const NB_SEQ: usize = 160; // u32: the order they were posted in
const _: () = assert!(NB_SEQ + 4 <= NB_RECORD && NB_TEXT + MAX_TEXT <= NB_TIME);

/// A message being built: what the parts have filled so far.
#[derive(Clone)]
pub struct Draft {
    pub f: [[u8; 96]; 5],
    pub nums: [u64; 2],
}

impl Default for Draft {
    fn default() -> Self {
        Draft { f: [[0; 96]; 5], nums: [0; 2] }
    }
}

impl Draft {
    /// Put the 16 bytes `(a, b)` into chunk `chunk` of `field`. False (and nothing changes) for a field or chunk that does not exist, or bytes past the field's limit that are not zero.
    pub fn put(&mut self, field: u64, chunk: u64, a: u64, b: u64) -> bool {
        if field == F_NUMS {
            if chunk != 0 {
                return false;
            }
            self.nums = [a, b];
            return true;
        }
        let Some(&limit) = LIMIT.get(field as usize) else { return false };
        let at = chunk as usize * 16;
        if at >= limit {
            return false;
        }
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&a.to_le_bytes());
        bytes[8..].copy_from_slice(&b.to_le_bytes());
        let room = (limit - at).min(16);
        if bytes[room..].iter().any(|&c| c != 0) {
            return false;
        }
        self.f[field as usize][at..at + room].copy_from_slice(&bytes[..room]);
        true
    }

    /// The bytes of a field up to its first zero.
    pub fn bytes(&self, field: u64) -> &[u8] {
        let f = &self.f[field as usize][..LIMIT[field as usize]];
        &f[..f.iter().position(|&c| c == 0).unwrap_or(f.len())]
    }

    /// A field as text (what is not UTF-8 is replaced).
    pub fn text(&self, field: u64) -> String {
        String::from_utf8_lossy(self.bytes(field)).into_owned()
    }
}

/// Split bytes into the 16-byte chunks `(a, b)` of a field (empty trailing chunks are not sent).
pub fn chunks(bytes: &[u8]) -> impl Iterator<Item = (u64, u64, u64)> + '_ {
    bytes.chunks(16).enumerate().map(|(i, c)| {
        let mut b = [0u8; 16];
        b[..c.len()].copy_from_slice(c);
        (i as u64, u64::from_le_bytes(b[..8].try_into().unwrap()), u64::from_le_bytes(b[8..].try_into().unwrap()))
    })
}
