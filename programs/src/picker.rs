//! Picking a photo and sharing a file (`docs/PROGRAMS.md`, "Picking and sharing files").
//!
//! An app never sees the user's other files: it asks for one ([`pick_photo`]), the system's picker shows the photos, and the one the user chooses is *copied*
//! into the app's own folder; [`picked`] then names it (a plain name in the app's `/data`). Sharing goes the other way: [`share`] offers a file of the app's
//! folder, the user chooses an app that takes shared files (its manifest: `handles = share <ability>`), the file is copied into that app's folder and it gets a
//! `share` intent whose data is the file's name.
//!
//! The picker itself (`role = picker`) uses [`asked`], [`targets`] and [`done`].
use crate::ability::PROGRAM_EP_SLOT;
use alloc::string::String;
use alloc::vec::Vec;

const OP_PICK: u64 = 63;
const OP_PICKED: u64 = 64;
const OP_PICK_WHAT: u64 = 65;
const OP_PICK_DONE: u64 = 66;
const OP_SHARE_AT: u64 = 67;

fn pack(s: &str) -> (u64, u64) {
    let mut b = [0u8; 16];
    let n = s.len().min(16);
    b[..n].copy_from_slice(&s.as_bytes()[..n]);
    (u64::from_le_bytes(b[..8].try_into().unwrap()), u64::from_le_bytes(b[8..].try_into().unwrap()))
}

fn unpack(a: u64, b: u64) -> String {
    let mut v = [0u8; 16];
    v[..8].copy_from_slice(&a.to_le_bytes());
    v[8..].copy_from_slice(&b.to_le_bytes());
    let n = v.iter().position(|&c| c == 0).unwrap_or(16);
    String::from(core::str::from_utf8(&v[..n]).unwrap_or(""))
}

fn call(w: [u64; 3]) -> Option<[u64; 3]> {
    match crate::call(PROGRAM_EP_SLOT, w) {
        (st, r) if st >= 0 && r[0] == 0 => Some(r),
        _ => None,
    }
}

/// Show the system's photo picker over the app. Returns whether it started; the answer comes later from [`picked`].
pub fn pick_photo() -> bool {
    call([OP_PICK, 0, 0]).is_some()
}

/// The picker's answer, once: `Some(Some(name))` the photo copied into this app's folder (`/data/<name>`), `Some(None)` the user chose none, `None` not answered yet.
pub fn picked() -> Option<Option<String>> {
    let r = call([OP_PICKED, 0, 0])?;
    let n = unpack(r[1], r[2]);
    Some((!n.is_empty()).then_some(n))
}

/// Offer the file `name` of this app's folder (a plain name, up to 16 bytes) to another app the user chooses. Returns whether the chooser started.
pub fn share(name: &str) -> bool {
    let (a, b) = pack(name);
    call([OP_PICK | 1 << 8, a, b]).is_some()
}

/// What the picker is asked (the picker only).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
    /// A photo, for the app named.
    Photo(String),
    /// Where the app named shares a file to.
    Share(String),
}

/// What the picker is asked, if anything (the picker only).
pub fn asked() -> Option<Asked> {
    let m = call([OP_PICK_WHAT, 0, 0])?;
    let n = call([OP_PICK_WHAT, 1, 0]).map(|r| unpack(r[1], r[2])).unwrap_or_default();
    Some(if m[1] == 1 { Asked::Share(n) } else { Asked::Photo(n) })
}

/// The apps a file can be shared to: (id, name) (the picker only).
pub fn targets() -> Vec<(String, String)> {
    let mut v = Vec::new();
    for i in 0..32u64 {
        let Some(r) = call([OP_SHARE_AT, i, 0]) else { break };
        let name = call([OP_SHARE_AT | 1 << 8, i, 0]).map(|n| unpack(n[1], n[2])).unwrap_or_default();
        v.push((unpack(r[1], r[2]), name));
    }
    v
}

/// The user chose: a photo's name, or for a share an app's id; `""`: nothing (the picker only). The manager copies the file and brings the app back.
pub fn done(chosen: &str) -> bool {
    let (a, b) = pack(chosen);
    call([OP_PICK_DONE, a, b]).is_some()
}
