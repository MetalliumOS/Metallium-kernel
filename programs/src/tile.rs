//! Live tiles: an app's widget on the home screen (`docs/PROGRAMS.md`, "Live tiles").
//!
//! An app hands the system a little content, a count and a few lines of text, and the home screen shows it on the app's own tile, drawn in the system's look. The
//! app draws nothing, and need not run for its tile to show: the program manager keeps the content (`/data/programs/<id>.tile`, so each account has its own). An app
//! that wants it fresh while it is closed schedules itself (`tasks`). Every app may set its own tile and no other; only the launcher reads them.
//!
//! Over the program endpoint, in 16-byte chunks (a call carries three words):
//!  * `SET` (`w0 = 80 | chunk << 16 | len << 32`, `w1`/`w2` the chunk): the caller's content, chunks in order; the call that completes `len` bytes keeps it. `len = 0` clears.
//!  * `GET` (`w0 = 81 | offset << 8`, `w1`/`w2` the app's id): `[OK, a, b]`, 16 bytes of that app's content from `offset` (zero past its end).
//!  * `SEQ` (`w0 = 82`): `[OK, n, 0]`, `n` moves with every change.
use crate::ability::PROGRAM_EP_SLOT;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

pub const OP_SET: u64 = 80;
pub const OP_GET: u64 = 81;
pub const OP_SEQ: u64 = 82;
/// Most bytes of a tile's content, most lines, and most characters of a line that are kept.
pub const CONTENT_MAX: usize = 192;
pub const LINES_MAX: usize = 3;
pub const LINE_CHARS: usize = 40;

const OK: u64 = 0;
const E_REFUSED: u64 = 4;
const E_INVALID: u64 = 14;

/// What a tile shows besides the app's icon and name.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Content {
    /// A number in the corner (unread, to do); 0: none. It shows on every size of tile.
    pub count: u16,
    /// Lines of text, shown on a medium or wide tile, which turns between them and the icon.
    pub lines: Vec<String>,
}

impl Content {
    pub fn is_empty(&self) -> bool {
        self.count == 0 && self.lines.is_empty()
    }

    /// The text kept and sent: the count, then a line each (empty lines are left out; too long ones are cut).
    pub fn encode(&self) -> String {
        if self.is_empty() {
            return String::new();
        }
        let mut s = format!("{}", self.count);
        for l in self.lines.iter().map(|l| l.trim()).filter(|l| !l.is_empty()).take(LINES_MAX) {
            let cut: String = l.chars().filter(|c| !c.is_control()).take(LINE_CHARS).collect();
            if s.len() + 1 + cut.len() > CONTENT_MAX {
                break;
            }
            s.push('\n');
            s.push_str(&cut);
        }
        s
    }

    pub fn decode(s: &str) -> Option<Content> {
        let mut it = s.split('\n');
        let count = it.next()?.parse().ok()?;
        Some(Content { count, lines: it.take(LINES_MAX).map(|l| l.chars().take(LINE_CHARS).collect()).collect() })
    }
}

fn call(w: [u64; 3]) -> Option<[u64; 3]> {
    match crate::call(PROGRAM_EP_SLOT, w) {
        (st, r) if st >= 0 && r[0] == OK => Some(r),
        _ => None,
    }
}

fn send(text: &str) -> bool {
    let b = text.as_bytes();
    let n = b.len().div_ceil(16).max(1);
    (0..n).all(|chunk| {
        let mut c = [0u8; 16];
        let part = &b[(chunk * 16).min(b.len())..(chunk * 16 + 16).min(b.len())];
        c[..part.len()].copy_from_slice(part);
        call([OP_SET | (chunk as u64) << 16 | (b.len() as u64) << 32, u64::from_le_bytes(c[..8].try_into().unwrap()), u64::from_le_bytes(c[8..].try_into().unwrap())]).is_some()
    })
}

/// Show `content` on this app's tile, in place of what was there. `false`: not kept (not started by the program manager, or the disk refused).
pub fn set(content: &Content) -> bool {
    send(&content.encode())
}

/// Back to the icon and the name alone.
pub fn clear() -> bool {
    send("")
}

/// The launcher's: what app `id`'s tile shows.
pub fn get(id: &str) -> Option<Content> {
    let mut name = [0u8; 16];
    let n = id.len().min(16);
    name[..n].copy_from_slice(&id.as_bytes()[..n]);
    let (a, b) = (u64::from_le_bytes(name[..8].try_into().unwrap()), u64::from_le_bytes(name[8..].try_into().unwrap()));
    let mut bytes = Vec::new();
    for offset in (0..CONTENT_MAX as u64).step_by(16) {
        let r = call([OP_GET | offset << 8, a, b])?;
        let chunk = [r[1].to_le_bytes(), r[2].to_le_bytes()].concat();
        let end = chunk.iter().position(|&c| c == 0).unwrap_or(16);
        bytes.extend_from_slice(&chunk[..end]);
        if end < 16 {
            break;
        }
    }
    Content::decode(core::str::from_utf8(&bytes).ok()?)
}

/// The launcher's: a number that moves with every change to any tile (`None`: no program manager, or not the launcher).
pub fn sequence() -> Option<u64> {
    call([OP_SEQ, 0, 0]).map(|r| r[1])
}

/// The manager's side: the contents, and the ones being received.
#[derive(Default)]
pub struct Tiles {
    /// (app, content), read from the disk as they are asked for (empty: it has none).
    kept: Vec<(String, String)>,
    seq: u64,
    /// (task, bytes so far)
    partial: Vec<(u64, Vec<u8>)>,
}

fn path(id: &str) -> String {
    format!("/data/programs/{id}.tile")
}

impl Tiles {
    pub fn seq(&self) -> [u64; 3] {
        [OK, self.seq, 0]
    }

    /// One chunk of the content of app `id`, sent by task `sender`.
    pub fn set(&mut self, id: &str, sender: u64, w: [u64; 3]) -> [u64; 3] {
        let (chunk, len) = (((w[0] >> 16) & 0xFFFF) as usize, ((w[0] >> 32) & 0xFFFF) as usize);
        if len > CONTENT_MAX {
            return [E_INVALID, 0, 0];
        }
        if chunk == 0 {
            self.partial.retain(|p| p.0 != sender);
            self.partial.push((sender, Vec::new()));
        }
        let Some(p) = self.partial.iter().position(|p| p.0 == sender) else { return [E_INVALID, 0, 0] };
        if self.partial[p].1.len() != chunk * 16 {
            self.partial.remove(p);
            return [E_INVALID, 0, 0];
        }
        let bytes = [w[1].to_le_bytes(), w[2].to_le_bytes()].concat();
        let take = len.saturating_sub(self.partial[p].1.len()).min(16);
        self.partial[p].1.extend_from_slice(&bytes[..take]);
        if self.partial[p].1.len() < len {
            return [OK, 0, 0];
        }
        let value = self.partial.remove(p).1;
        // (what is kept is what `Content` reads back, whatever was sent)
        let text = match core::str::from_utf8(&value) {
            Ok("") => String::new(),
            Ok(s) => match Content::decode(s) {
                Some(c) => c.encode(),
                None => return [E_INVALID, 0, 0],
            },
            Err(_) => return [E_INVALID, 0, 0],
        };
        if self.of(id) == text {
            return [OK, 0, 0]; // (nothing new: the flash is not written again)
        }
        let kept = if text.is_empty() { crate::fs::remove_file(&path(id)).is_ok() } else { crate::fs::write(&path(id), text.as_bytes()).is_ok() };
        if !kept {
            return [E_REFUSED, 0, 0];
        }
        self.kept.retain(|k| k.0 != id);
        self.kept.push((String::from(id), text));
        self.seq += 1;
        [OK, 0, 0]
    }

    fn of(&mut self, id: &str) -> &str {
        let at = match self.kept.iter().position(|k| k.0 == id) {
            Some(at) => at,
            None => {
                let text = crate::fs::read_to_string(&path(id)).ok().filter(|t| t.len() <= CONTENT_MAX).unwrap_or_default();
                self.kept.push((String::from(id), text));
                self.kept.len() - 1
            }
        };
        &self.kept[at].1
    }

    /// 16 bytes of app `id`'s content from `offset`.
    pub fn get(&mut self, id: &str, offset: usize) -> [u64; 3] {
        let text = self.of(id).as_bytes();
        let mut c = [0u8; 16];
        let part = &text[offset.min(text.len())..(offset + 16).min(text.len())];
        c[..part.len()].copy_from_slice(part);
        [OK, u64::from_le_bytes(c[..8].try_into().unwrap()), u64::from_le_bytes(c[8..].try_into().unwrap())]
    }

    /// The app is uninstalled.
    pub fn forget(&mut self, id: &str) {
        let _ = crate::fs::remove_file(&path(id));
        self.kept.retain(|k| k.0 != id);
        self.seq += 1;
    }
}
