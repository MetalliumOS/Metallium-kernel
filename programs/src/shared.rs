//! The clipboard and the contacts: data the system keeps for apps (`docs/PROGRAMS.md`, "Clipboard and contacts").
//!
//! Both travel over the program endpoint in 16-byte chunks (a call carries three words), so a value is built over several calls, like a message:
//!  * `PUT` (`w0 = 68 | kind << 8 | chunk << 16 | len << 32 | id << 48`, `w1`/`w2` the chunk): chunk 0 starts the value, chunks follow in order, and the call that
//!    completes `len` bytes stores it (reply `[OK, id, 0]`; `id` is the contact's, 0 for the clipboard). A contact's `id` is 0 for a new one, else the one to replace.
//!  * `GET` (`w0 = 69 | kind << 8 | chunk << 16 | index << 32`): `[OK, a, b]`, 16 bytes of the value (zero past its end).
//!  * `INFO` (`w0 = 70 | kind << 8 | index << 32`): the clipboard `[OK, length, sequence]`; a contact (by place in the list) `[OK, length, id]`; `index = 0xFFFF_FFFF` on
//!    contacts `[OK, count, sequence]` (the sequence moves with every change).
//!  * `DELETE` (`w0 = 71 | id << 8`): remove a contact.
//!
//! The rules. The **clipboard** is one text of at most [`CLIP_MAX`] bytes. Any app may put text on it; only the app in front may read it (an app in the background cannot watch what
//! the user copies). The **contacts** need the asked-for contacts permission (declared in the manifest, allowed by the user, `permissions::request(Permission::Contacts)`). A contact is a
//! record of at most [`RECORD_MAX`] bytes (name, number and e-mail, see [`Contact`]); the list holds [`CONTACTS_MAX`], is kept in `/data/contacts` (the user's own data, so
//! each account has its own) and is shared by every app that may see it.
use crate::ability::PROGRAM_EP_SLOT;
use alloc::string::String;
use alloc::vec::Vec;

pub const OP_PUT: u64 = 68;
pub const OP_GET: u64 = 69;
pub const OP_INFO: u64 = 70;
pub const OP_DELETE: u64 = 71;
pub const KIND_CLIP: u64 = 0;
pub const KIND_CONTACT: u64 = 1;
/// Most bytes of the clipboard's text.
pub const CLIP_MAX: usize = 1024;
/// Most bytes of one contact's record.
pub const RECORD_MAX: usize = 192;
pub const CONTACTS_MAX: usize = 500;
const PATH: &str = "/data/contacts";

const OK: u64 = 0;
const E_NONE: u64 = 1;
const E_REFUSED: u64 = 4;
const E_BUSY: u64 = 13;
const E_INVALID: u64 = 14;

/// What the manager knows of the caller for one call.
pub struct Caller {
    /// The task that called (a value being built belongs to it).
    pub sender: u64,
    /// Its program is the app in front.
    pub front: bool,
    /// Its program may see the contacts (declared, and allowed by the user if it is asked).
    pub contacts: bool,
}

/// The manager's side: the clipboard, the contact list, and the values being received.
#[derive(Default)]
pub struct Shared {
    clip: Vec<u8>,
    clip_seq: u64,
    contacts: Vec<(u32, Vec<u8>)>,
    next_id: u32,
    seq: u64,
    loaded: bool,
    /// (task, kind, bytes so far)
    partial: Vec<(u64, u64, Vec<u8>)>,
}

impl Shared {
    fn load(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        let Ok(text) = crate::fs::read_to_string(PATH) else { return };
        for line in text.lines() {
            let Some((id, rec)) = line.split_once('\t') else { continue };
            if let Ok(id) = id.parse::<u32>() {
                if id != 0 && rec.len() <= RECORD_MAX && self.contacts.len() < CONTACTS_MAX {
                    self.contacts.push((id, rec.as_bytes().to_vec()));
                    self.next_id = self.next_id.max(id);
                }
            }
        }
    }

    fn save(&self) -> bool {
        let mut out = String::new();
        for (id, rec) in &self.contacts {
            out.push_str(&alloc::format!("{id}\t{}\n", String::from_utf8_lossy(rec)));
        }
        crate::fs::write(PATH, out.as_bytes()).is_ok()
    }

    /// One call of the protocol.
    pub fn call(&mut self, who: &Caller, w: [u64; 3]) -> [u64; 3] {
        match w[0] & 0xFF {
            OP_PUT => self.put(who, w),
            OP_GET => self.get(who, w),
            OP_INFO => self.info(who, w),
            OP_DELETE => {
                if !who.contacts {
                    return [E_REFUSED, 0, 0];
                }
                self.load();
                let id = ((w[0] >> 8) & 0xFFFF_FFFF) as u32;
                let Some(p) = self.contacts.iter().position(|c| c.0 == id) else { return [E_NONE, 0, 0] };
                let old = self.contacts.remove(p);
                if !self.save() {
                    self.contacts.insert(p, old);
                    return [E_BUSY, 0, 0];
                }
                self.seq += 1;
                [OK, 0, 0]
            }
            _ => [E_INVALID, 0, 0],
        }
    }

    fn allowed(&self, who: &Caller, kind: u64, writing: bool) -> Result<(), u64> {
        match kind {
            KIND_CLIP if writing || who.front => Ok(()),
            KIND_CLIP => Err(E_REFUSED),
            KIND_CONTACT if who.contacts => Ok(()),
            KIND_CONTACT => Err(E_REFUSED),
            _ => Err(E_INVALID),
        }
    }

    fn put(&mut self, who: &Caller, w: [u64; 3]) -> [u64; 3] {
        let (kind, chunk, len, id) = ((w[0] >> 8) & 0xFF, ((w[0] >> 16) & 0xFFFF) as usize, ((w[0] >> 32) & 0xFFFF) as usize, ((w[0] >> 48) & 0xFFFF) as u32);
        if let Err(e) = self.allowed(who, kind, true) {
            return [e, 0, 0];
        }
        let max = if kind == KIND_CLIP { CLIP_MAX } else { RECORD_MAX };
        if len > max || (len == 0 && kind == KIND_CONTACT) {
            return [E_INVALID, 0, 0];
        }
        if chunk == 0 {
            self.partial.retain(|p| p.0 != who.sender);
            self.partial.push((who.sender, kind, Vec::new()));
        }
        let Some(p) = self.partial.iter().position(|p| p.0 == who.sender && p.1 == kind) else { return [E_INVALID, 0, 0] };
        if self.partial[p].2.len() != chunk * 16 {
            self.partial.remove(p);
            return [E_INVALID, 0, 0];
        }
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&w[1].to_le_bytes());
        bytes[8..].copy_from_slice(&w[2].to_le_bytes());
        let have = self.partial[p].2.len();
        let take = len.saturating_sub(have).min(16);
        self.partial[p].2.extend_from_slice(&bytes[..take]);
        if self.partial[p].2.len() < len {
            return [OK, 0, 0];
        }
        let value = self.partial.remove(p).2;
        if kind == KIND_CLIP {
            if core::str::from_utf8(&value).is_err() {
                return [E_INVALID, 0, 0];
            }
            self.clip = value;
            self.clip_seq += 1;
            return [OK, 0, 0];
        }
        // a contact: text without line breaks or tabs (the file is lines), fields apart by 0x1f
        if core::str::from_utf8(&value).is_err() || value.iter().any(|&c| c == b'\n' || c == b'\t' || c == 0) {
            return [E_INVALID, 0, 0];
        }
        self.load();
        let id = if id == 0 {
            if self.contacts.len() >= CONTACTS_MAX {
                return [E_BUSY, 0, 0];
            }
            // (ids fit the call's 16 bits: the next one up, or the lowest free one when the counter has run out)
            let mut n = self.next_id + 1;
            if n > 0xFFFF {
                n = 1;
            }
            while self.contacts.iter().any(|c| c.0 == n) {
                n = if n >= 0xFFFF { 1 } else { n + 1 };
            }
            self.next_id = n;
            self.contacts.push((n, value));
            n
        } else {
            let Some(c) = self.contacts.iter_mut().find(|c| c.0 == id) else { return [E_NONE, 0, 0] };
            c.1 = value;
            id
        };
        if !self.save() {
            // (not kept: the list as the file has it)
            self.loaded = false;
            self.contacts.clear();
            self.load();
            return [E_BUSY, 0, 0];
        }
        self.seq += 1;
        [OK, id as u64, 0]
    }

    fn get(&mut self, who: &Caller, w: [u64; 3]) -> [u64; 3] {
        let (kind, chunk, index) = ((w[0] >> 8) & 0xFF, ((w[0] >> 16) & 0xFFFF) as usize, ((w[0] >> 32) & 0xFFFF_FFFF) as usize);
        if let Err(e) = self.allowed(who, kind, false) {
            return [e, 0, 0];
        }
        if kind == KIND_CONTACT {
            self.load();
        }
        let value: &[u8] = if kind == KIND_CLIP {
            &self.clip
        } else {
            match self.contacts.get(index) {
                Some(c) => &c.1,
                None => return [E_NONE, 0, 0],
            }
        };
        let at = chunk * 16;
        if at > value.len() || at >= 4096 {
            return [E_INVALID, 0, 0];
        }
        let mut bytes = [0u8; 16];
        let n = (value.len() - at).min(16);
        bytes[..n].copy_from_slice(&value[at..at + n]);
        [OK, u64::from_le_bytes(bytes[..8].try_into().unwrap()), u64::from_le_bytes(bytes[8..].try_into().unwrap())]
    }

    fn info(&mut self, who: &Caller, w: [u64; 3]) -> [u64; 3] {
        let (kind, index) = ((w[0] >> 8) & 0xFF, ((w[0] >> 32) & 0xFFFF_FFFF) as usize);
        if let Err(e) = self.allowed(who, kind, false) {
            return [e, 0, 0];
        }
        if kind == KIND_CLIP {
            return [OK, self.clip.len() as u64, self.clip_seq];
        }
        self.load();
        if index == 0xFFFF_FFFF {
            return [OK, self.contacts.len() as u64, self.seq];
        }
        match self.contacts.get(index) {
            Some(c) => [OK, c.1.len() as u64, c.0 as u64],
            None => [E_NONE, 0, 0],
        }
    }

    /// An app ended or its task is gone: forget a value it was half way through sending.
    pub fn forget(&mut self, sender: u64) {
        self.partial.retain(|p| p.0 != sender);
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// the app's side
// ---------------------------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Not allowed: the contacts permission is missing, or the app is not the one in front (the clipboard).
    Refused,
    /// No such contact.
    NotFound,
    /// The list or the storage is full, or could not be written.
    Full,
    /// A value that does not fit (too long, or a line break).
    Invalid,
}

fn call(w: [u64; 3]) -> Result<[u64; 3], Error> {
    match crate::call(PROGRAM_EP_SLOT, w) {
        (st, r) if st >= 0 && r[0] == OK => Ok(r),
        (_, r) => Err(match r[0] {
            E_REFUSED => Error::Refused,
            E_NONE => Error::NotFound,
            E_BUSY => Error::Full,
            _ => Error::Invalid,
        }),
    }
}

fn put(kind: u64, id: u32, bytes: &[u8]) -> Result<u32, Error> {
    let len = bytes.len() as u64;
    let mut last = [0u64; 3];
    if bytes.is_empty() {
        return call([OP_PUT | kind << 8 | (id as u64) << 48, 0, 0]).map(|r| r[1] as u32);
    }
    for (chunk, a, b) in crate::msg::chunks(bytes) {
        last = call([OP_PUT | kind << 8 | chunk << 16 | len << 32 | (id as u64) << 48, a, b])?;
    }
    Ok(last[1] as u32)
}

fn read(kind: u64, index: u32, len: usize) -> Result<Vec<u8>, Error> {
    let mut out = Vec::with_capacity(len);
    let mut chunk = 0u64;
    while out.len() < len {
        let r = call([OP_GET | kind << 8 | chunk << 16 | (index as u64) << 32, 0, 0])?;
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&r[1].to_le_bytes());
        bytes[8..].copy_from_slice(&r[2].to_le_bytes());
        out.extend_from_slice(&bytes[..(len - out.len()).min(16)]);
        chunk += 1;
    }
    Ok(out)
}

/// The clipboard (see the module).
pub mod clipboard {
    use super::*;

    /// Put `text` on the clipboard (at most [`CLIP_MAX`] bytes; an empty text clears it).
    pub fn set(text: &str) -> Result<(), Error> {
        put(KIND_CLIP, 0, text.as_bytes()).map(|_| ())
    }

    /// The clipboard's text: only for the app in front (`Error::Refused` otherwise). `None` when it is empty.
    pub fn get() -> Result<Option<String>, Error> {
        let len = call([OP_INFO | KIND_CLIP << 8, 0, 0])?[1] as usize;
        if len == 0 {
            return Ok(None);
        }
        Ok(Some(String::from_utf8_lossy(&read(KIND_CLIP, 0, len)?).into_owned()))
    }

    /// A number that moves with every `set`: whether there is something new to paste.
    pub fn sequence() -> Result<u64, Error> {
        call([OP_INFO | KIND_CLIP << 8, 0, 0]).map(|r| r[2])
    }
}

/// A person in the contact list. The fields hold no line breaks or tabs (they are replaced by a space when stored).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Contact {
    /// 0 for one not stored yet.
    pub id: u32,
    pub name: String,
    pub phone: String,
    pub email: String,
}

fn clean(s: &str) -> String {
    s.chars().map(|c| if c.is_control() || c == '\u{1f}' { ' ' } else { c }).collect()
}

impl Contact {
    pub fn new(name: &str, phone: &str, email: &str) -> Contact {
        Contact { id: 0, name: String::from(name), phone: String::from(phone), email: String::from(email) }
    }

    fn record(&self) -> Vec<u8> {
        alloc::format!("{}\u{1f}{}\u{1f}{}", clean(&self.name), clean(&self.phone), clean(&self.email)).into_bytes()
    }

    fn parse(id: u32, rec: &[u8]) -> Contact {
        let text = String::from_utf8_lossy(rec);
        let mut f = text.split('\u{1f}');
        Contact { id, name: f.next().unwrap_or("").into(), phone: f.next().unwrap_or("").into(), email: f.next().unwrap_or("").into() }
    }
}

/// The contacts (the asked-for contacts permission).
pub mod contacts {
    use super::*;

    /// How many contacts there are, and a number that moves with every change.
    pub fn count() -> Result<(usize, u64), Error> {
        call([OP_INFO | KIND_CONTACT << 8 | 0xFFFF_FFFFu64 << 32, 0, 0]).map(|r| (r[1] as usize, r[2]))
    }

    /// All contacts, sorted by name (case ignored).
    pub fn list() -> Result<Vec<Contact>, Error> {
        let (n, _) = count()?;
        let mut out = Vec::with_capacity(n);
        for i in 0..n as u32 {
            let r = call([OP_INFO | KIND_CONTACT << 8 | (i as u64) << 32, 0, 0])?;
            out.push(Contact::parse(r[2] as u32, &read(KIND_CONTACT, i, r[1] as usize)?));
        }
        out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.id.cmp(&b.id)));
        Ok(out)
    }

    /// Store `c`: a new contact when `c.id` is 0, else the one it names is replaced. Returns the id. A name is required.
    pub fn save(c: &Contact) -> Result<u32, Error> {
        if c.name.trim().is_empty() {
            return Err(Error::Invalid);
        }
        let rec = c.record();
        if rec.len() > RECORD_MAX {
            return Err(Error::Invalid);
        }
        put(KIND_CONTACT, c.id, &rec)
    }

    pub fn delete(id: u32) -> Result<(), Error> {
        call([OP_DELETE | (id as u64) << 8, 0, 0]).map(|_| ())
    }
}
