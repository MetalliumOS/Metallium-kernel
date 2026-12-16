//! Notifications: what an application tells the user without a window, and what the shade shows (runtime plan, phase 4).
//!
//! **Posting.** An application whose manifest says `permission = notifications` posts a [`Notification`] with [`Notifications::post`]: an id of its own (posting the same id again
//! replaces the notification), a title (at most 32 bytes), a text (at most 96), a priority, whether it is *ongoing* (the user cannot dismiss it; it goes when the application ends),
//! and optionally what tapping it does: an intent to the application itself (`on_tap`, an action the manifest `handles`) or, with none, bringing the application to the front.
//! One application may have 8 notifications, the system as many as the board holds (`NB_MAX`, 21); a new one over a limit replaces the oldest that is not ongoing. The user can switch an application's notifications off for good (the manager keeps that); a blocked application is told.
//!
//! **Showing.** The program manager keeps the notifications and publishes them in a page the shade reads: [`Shade`] (a shell client, `permission = shell`) attaches it, takes a
//! consistent [`Shade::snapshot`] whenever [`Shade::sequence`] has moved, and waits for changes with [`Shade::wait`] instead of polling. It dismisses, taps and blocks through
//! the control endpoint ([`dismiss`], [`tap`], [`block`]). The poster's name in an entry comes from the manager, not from the notification.
//!
//! Not here yet: notifications that survive a restart of the manager, grouping, reply actions, per-notification sounds and channels.
use crate::msg::*;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    Min = 0,
    Low = 1,
    Default = 2,
    High = 3,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    pub id: u32,
    pub title: String,
    pub text: String,
    pub priority: Priority,
    pub ongoing: bool,
    /// What tapping does: an intent to the posting application (action, data); none: bring the application to the front.
    pub on_tap: Option<(String, String)>,
}

impl Notification {
    pub fn new(id: u32, title: &str) -> Notification {
        Notification { id, title: String::from(title), text: String::new(), priority: Priority::Default, ongoing: false, on_tap: None }
    }
    pub fn text(mut self, text: &str) -> Notification {
        self.text = String::from(text);
        self
    }
    pub fn priority(mut self, p: Priority) -> Notification {
        self.priority = p;
        self
    }
    pub fn ongoing(mut self, on: bool) -> Notification {
        self.ongoing = on;
        self
    }
    pub fn on_tap(mut self, action: &str, data: &str) -> Notification {
        self.on_tap = Some((String::from(action), String::from(data)));
        self
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum NotifyError {
    /// The manifest does not say `permission = notifications` (or the caller is not allowed that operation).
    Refused,
    /// The user has switched this application's notifications off.
    Blocked,
    /// Too many notifications (all of this application's are ongoing).
    Busy,
    /// A field is too long or not valid, or the tap action is not one the application handles.
    Invalid,
    /// There is no such notification (dismiss, tap), or the manager could not do it.
    Failed,
}

fn status(s: u64) -> NotifyError {
    match s {
        4 => NotifyError::Refused,
        E_BLOCKED => NotifyError::Blocked,
        E_BUSY => NotifyError::Busy,
        E_INVALID => NotifyError::Invalid,
        _ => NotifyError::Failed,
    }
}

fn name_words(s: &str) -> (u64, u64) {
    let mut b = [0u8; 16];
    let n = s.len().min(16);
    b[..n].copy_from_slice(&s.as_bytes()[..n]);
    (u64::from_le_bytes(b[..8].try_into().unwrap()), u64::from_le_bytes(b[8..].try_into().unwrap()))
}

fn plain(ep: u64, w: [u64; 3]) -> Result<[u64; 3], NotifyError> {
    match crate::call(ep, w) {
        (0, r) if r[0] == 0 => Ok(r),
        (0, r) => Err(status(r[0])),
        _ => Err(NotifyError::Failed),
    }
}

fn field(ep: u64, f: u64, bytes: &[u8]) -> Result<(), NotifyError> {
    crate::intents::put_field(ep, f, bytes).map_err(|e| match e {
        crate::intents::IntentError::Refused => NotifyError::Refused,
        crate::intents::IntentError::Busy => NotifyError::Busy,
        crate::intents::IntentError::Invalid => NotifyError::Invalid,
        _ => NotifyError::Failed,
    })
}

/// Notifications, as an application sees them (`AppContext::notifications`).
#[derive(Clone, Copy)]
pub struct Notifications(pub(crate) ());

impl Notifications {
    /// Post (or replace, by id) a notification. Blocks the calling thread for the few calls it takes.
    pub fn post(&self, n: &Notification) -> Result<(), NotifyError> {
        let ep = crate::ability::PROGRAM_EP_SLOT;
        if n.title.len() > MAX_TITLE || n.text.len() > MAX_TEXT || n.title.bytes().any(|b| b == 0) || n.text.bytes().any(|b| b == 0) {
            return Err(NotifyError::Invalid);
        }
        plain(ep, [OP_MSG_BEGIN, 0, 0])?;
        field(ep, F_TITLE, n.title.as_bytes())?;
        field(ep, F_TEXT, n.text.as_bytes())?;
        if let Some((a, d)) = &n.on_tap {
            if a.len() > MAX_ACTION || d.len() > MAX_DATA || d.bytes().any(|b| b == 0) {
                return Err(NotifyError::Invalid);
            }
            field(ep, F_ACTION, a.as_bytes())?;
            field(ep, F_DATA, d.as_bytes())?;
        }
        plain(ep, [OP_NOTIFY_POST | (n.id as u64) << 8 | (n.priority as u64) << 40 | (n.ongoing as u64) << 42, 0, 0]).map(|_| ())
    }

    /// Take a notification back (nothing happens if it is not there).
    pub fn cancel(&self, id: u32) -> Result<(), NotifyError> {
        plain(crate::ability::PROGRAM_EP_SLOT, [OP_NOTIFY_CANCEL | (id as u64) << 8, 0, 0]).map(|_| ())
    }
}

/// One notification as the shade sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The posting program.
    pub app: String,
    pub id: u32,
    pub title: String,
    pub text: String,
    pub priority: u8,
    pub ongoing: bool,
    /// Seconds since the epoch when it was posted, 0 if the clock was not set.
    pub time: u64,
    /// The order of posting, system wide.
    pub seq: u32,
}

/// The notification board, attached by a shell client.
pub struct Shade {
    base: *const u8,
}

impl Shade {
    /// Attach the board: the manager gives every shell client a read-only capability for it (slot `NOTIF_SLOT`), which is mapped here.
    pub fn attach() -> Result<Shade, NotifyError> {
        let base = crate::map_anywhere(NOTIF_SLOT, false);
        if base < 0 {
            return Err(NotifyError::Failed);
        }
        Ok(Shade { base: base as usize as *const u8 })
    }

    fn seq_word(&self) -> &AtomicU32 {
        // SAFETY: the board is one mapped page; the sequence number is the first word, 4-aligned.
        unsafe { &*(self.base as *const AtomicU32) }
    }

    /// The board's sequence number: it moves (by two) for every change; odd while the manager is writing.
    pub fn sequence(&self) -> u32 {
        self.seq_word().load(Ordering::Acquire)
    }

    /// Wait until the sequence is no longer `seen` (or `ticks` pass): the shade sleeps between changes instead of polling.
    pub fn wait(&self, seen: u32, ticks: u64) {
        crate::thread::wait_word(self.seq_word(), seen, ticks);
    }

    /// The notifications, newest and most important first, as they were at one moment (a read that the manager changed under is taken again).
    pub fn snapshot(&self) -> Vec<Entry> {
        loop {
            let s1 = self.sequence();
            if s1 & 1 == 1 {
                crate::sleep(1);
                continue;
            }
            // SAFETY: the page is 4096 bytes and `NB_HEADER + NB_MAX * NB_RECORD <= 4096` (checked in `msg`); volatile reads, since the manager writes it.
            let page = unsafe { core::slice::from_raw_parts(self.base, 4096) };
            let rd32 = |o: usize| u32::from_le_bytes(page[o..o + 4].try_into().unwrap());
            let n = (rd32(4) as usize).min(NB_MAX);
            let mut v = Vec::with_capacity(n);
            for i in 0..n {
                let r = &page[NB_HEADER + i * NB_RECORD..NB_HEADER + (i + 1) * NB_RECORD];
                let text = |off: usize, len: usize, max: usize| String::from_utf8_lossy(&r[off..off + len.min(max)]).into_owned();
                let app_len = r[NB_APP..NB_APP + 16].iter().position(|&c| c == 0).unwrap_or(16);
                v.push(Entry {
                    app: text(NB_APP, app_len, 16),
                    id: u32::from_le_bytes(r[NB_ID..NB_ID + 4].try_into().unwrap()),
                    title: text(NB_TITLE, r[NB_TITLE_LEN] as usize, MAX_TITLE),
                    text: text(NB_TEXT, r[NB_TEXT_LEN] as usize, MAX_TEXT),
                    priority: r[NB_PRIO],
                    ongoing: r[NB_FLAGS] & 1 != 0,
                    time: u64::from_le_bytes(r[NB_TIME..NB_TIME + 8].try_into().unwrap()),
                    seq: u32::from_le_bytes(r[NB_SEQ..NB_SEQ + 4].try_into().unwrap()),
                });
            }
            if self.sequence() == s1 {
                return v;
            }
        }
    }
}

/// Remove a notification that is not ongoing (through the control endpoint in slot `ep`).
pub fn dismiss(ep: u64, app: &str, id: u32) -> Result<(), NotifyError> {
    let (a, b) = name_words(app);
    plain(ep, [OP_NOTIF_DISMISS | (id as u64) << 8, a, b]).map(|_| ())
}

/// Tap a notification: its intent goes to the application that posted it (which comes to the front), and the notification goes unless it is ongoing.
pub fn tap(ep: u64, app: &str, id: u32) -> Result<(), NotifyError> {
    let (a, b) = name_words(app);
    plain(ep, [OP_NOTIF_TAP | (id as u64) << 8, a, b]).map(|_| ())
}

/// Switch an application's notifications off (`true`: its notifications are removed and new ones refused) or on again.
pub fn block(ep: u64, app: &str, blocked: bool) -> Result<(), NotifyError> {
    let (a, b) = name_words(app);
    plain(ep, [OP_NOTIF_BLOCK | (blocked as u64) << 8, a, b]).map(|_| ())
}
