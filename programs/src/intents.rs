//! Intents: how one program asks another to do something (runtime plan, phase 4).
//!
//! An [`Intent`] names an *action* (`view`, `share`, ...) and carries a little data: text of up to 96 bytes (a link, a document name) and two numbers. The program manager delivers it to the
//! program that *handles* the action (its manifest says `handles = ACTION ABILITY`), starting it when it is not running, and the receiving ability gets it in `on_intent`. The rules, all
//! enforced by the manager, not by this SDK:
//! * the sender's manifest must say `sends = ACTION` (an intent to the sender's own program needs nothing; the shell sends for the system without a declaration);
//! * the receiver must declare `handles` for the action, naming the ability that gets it: an intent cannot reach an ability that did not ask for it, however the sender names it;
//! * at most 8 intents wait for one ability, one at a time reaches it, and one that is not acknowledged within five seconds is dropped;
//! * the receiver learns who sent it from the manager, not from the intent.
//! Nothing here grants a file or a capability: `data` is text. Handing over a document is for a later layer, above this one.
use crate::msg::*;
use alloc::string::String;

/// An intent, to send or as received.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Intent {
    /// What is asked: `[a-z0-9_.-]`, at most 32 bytes.
    pub action: String,
    /// The program that should get it (sending only); none: the first installed program that handles the action.
    pub target: Option<String>,
    /// Up to 96 bytes of text without a zero byte.
    pub data: String,
    pub extras: (u64, u64),
    /// The program that sent it (receiving only; set by the manager).
    pub from: String,
    /// Bring the receiver to the foreground when this arrives.
    pub foreground: bool,
}

impl Intent {
    pub fn new(action: &str) -> Intent {
        Intent { action: String::from(action), ..Intent::default() }
    }
    pub fn to(mut self, program: &str) -> Intent {
        self.target = Some(String::from(program));
        self
    }
    pub fn data(mut self, data: &str) -> Intent {
        self.data = String::from(data);
        self
    }
    pub fn extras(mut self, a: u64, b: u64) -> Intent {
        self.extras = (a, b);
        self
    }
    pub fn foreground(mut self, on: bool) -> Intent {
        self.foreground = on;
        self
    }
    /// A 64-bit digest of every field that travels (FNV-1a), so a test can say "this is exactly the intent that was sent" in one number.
    pub fn digest(&self) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        let mut eat = |b: &[u8]| {
            for &c in b {
                h = (h ^ c as u64).wrapping_mul(0x100_0000_01b3);
            }
            h = (h ^ 0xFF).wrapping_mul(0x100_0000_01b3);
        };
        eat(self.action.as_bytes());
        eat(self.data.as_bytes());
        eat(self.from.as_bytes());
        eat(&self.extras.0.to_le_bytes());
        eat(&self.extras.1.to_le_bytes());
        eat(&[self.foreground as u8]);
        h
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum IntentError {
    /// The manifest does not declare the action (`sends`), or the manager refused.
    Refused,
    /// Nobody handles the action (or the program named does not).
    NoHandler,
    /// The receiver has too many intents waiting.
    Busy,
    /// A field is too long or not valid.
    Invalid,
    /// The program is not run by the program manager, or the manager could not do it.
    Failed,
}

pub(crate) fn status(s: u64) -> IntentError {
    match s {
        4 => IntentError::Refused,
        E_NOHANDLER => IntentError::NoHandler,
        E_BUSY => IntentError::Busy,
        E_INVALID => IntentError::Invalid,
        _ => IntentError::Failed,
    }
}

/// What came of a sent intent.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct Sent {
    /// The receiving program was not running: the manager started it.
    pub started: bool,
}

/// Fill a draft with the text of one field over the calls it takes; `ep` is the slot of the endpoint to call.
pub(crate) fn put_field(ep: u64, field: u64, bytes: &[u8]) -> Result<(), IntentError> {
    for (chunk, a, b) in chunks(bytes) {
        match crate::call(ep, [OP_MSG_PART | field << 8 | chunk << 16, a, b]) {
            (0, r) if r[0] == 0 => {}
            (0, r) => return Err(status(r[0])),
            _ => return Err(IntentError::Failed),
        }
    }
    Ok(())
}

pub(crate) fn begin(ep: u64) -> Result<(), IntentError> {
    match crate::call(ep, [OP_MSG_BEGIN, 0, 0]) {
        (0, r) if r[0] == 0 => Ok(()),
        (0, r) => Err(status(r[0])),
        _ => Err(IntentError::Failed),
    }
}

/// Send an intent through the endpoint in slot `ep` (the program's, or a shell client's control endpoint).
pub fn send_through(ep: u64, i: &Intent) -> Result<Sent, IntentError> {
    if i.action.len() > MAX_ACTION || i.data.len() > MAX_DATA || i.target.as_ref().is_some_and(|t| t.len() > MAX_TARGET) || i.action.bytes().any(|b| b == 0) || i.data.bytes().any(|b| b == 0) {
        return Err(IntentError::Invalid);
    }
    begin(ep)?;
    put_field(ep, F_ACTION, i.action.as_bytes())?;
    if let Some(t) = &i.target {
        put_field(ep, F_TARGET, t.as_bytes())?;
    }
    put_field(ep, F_DATA, i.data.as_bytes())?;
    if i.extras != (0, 0) {
        match crate::call(ep, [OP_MSG_PART | F_NUMS << 8, i.extras.0, i.extras.1]) {
            (0, r) if r[0] == 0 => {}
            (0, r) => return Err(status(r[0])),
            _ => return Err(IntentError::Failed),
        }
    }
    match crate::call(ep, [OP_INTENT_SEND | (i.foreground as u64) << 8, 0, 0]) {
        (0, r) if r[0] == 0 => Ok(Sent { started: r[1] != 0 }),
        (0, r) => Err(status(r[0])),
        _ => Err(IntentError::Failed),
    }
}

/// Intents, as an application sees them (`AppContext::intents`).
#[derive(Clone, Copy)]
pub struct Intents(pub(crate) ());

impl Intents {
    /// Send `i`: blocks the calling thread for the few calls it takes (about a dozen, each a round trip to the manager).
    pub fn send(&self, i: &Intent) -> Result<Sent, IntentError> {
        send_through(crate::ability::PROGRAM_EP_SLOT, i)
    }
}

/// Read the intent in an entry's mailbox (`mail` points at its `MAIL_SIZE` bytes).
///
/// # Safety
/// `mail` must point at `MAIL_SIZE` readable bytes (the entry's mailbox in the mapped board).
pub(crate) unsafe fn read_mailbox(mail: *const u8) -> Intent {
    // SAFETY: the caller's promise: MAIL_SIZE readable bytes.
    let m = unsafe { core::slice::from_raw_parts(mail, MAIL_SIZE) };
    let text = |off: usize, len: usize, max: usize| String::from_utf8_lossy(&m[off..off + len.min(max)]).into_owned();
    Intent {
        action: text(M_ACTION, m[M_ACTION_LEN] as usize, MAX_ACTION),
        target: None,
        data: text(M_DATA, m[M_DATA_LEN] as usize, MAX_DATA),
        extras: (u64::from_le_bytes(m[M_EXTRA0..M_EXTRA0 + 8].try_into().unwrap()), u64::from_le_bytes(m[M_EXTRA1..M_EXTRA1 + 8].try_into().unwrap())),
        from: text(M_FROM, m[M_FROM_LEN] as usize, 16),
        foreground: m[M_FLAGS] & 1 != 0,
    }
}
