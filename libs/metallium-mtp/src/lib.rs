//! The device's side of MTP (the Media Transfer Protocol, USB-IF), as far as a computer needs to show a folder of the device as its "internal storage": browse, copy both
//! ways, delete, rename, move and make folders. The bytes travel over a [`Link`] and the files are behind [`Files`], so the whole protocol runs in host tests.
//!
//! Everything from the computer is untrusted: names are one path component (no `/`, no `..`), object handles only name what was listed, and lengths are bounded.
#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

#[cfg(test)]
mod tests;

/// The link went away (a reset, the cable, the switch): the transaction is dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lost;

/// The bulk pipes.
pub trait Link {
    /// The next transfer from the computer into `buf` (at least [`CHUNK`] bytes): its length, which may be 0.
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Lost>;
    /// Send `data` (at most [`CHUNK`] bytes; a multiple of 512 unless `end`). `end`: the container is complete.
    fn write(&mut self, data: &[u8], end: bool) -> Result<(), Lost>;
}

/// The files under the shared folder. Paths are relative to it and begin with `/`; `/` is the folder itself.
pub trait Files {
    /// Whether the computer may see the files now (the switch is on and the device is unlocked).
    fn allowed(&mut self) -> bool;
    /// The entries of a folder: (name, is a folder).
    fn list(&mut self, dir: &str) -> Option<Vec<(String, bool)>>;
    /// (is a folder, size)
    fn stat(&mut self, path: &str) -> Option<(bool, u64)>;
    fn open_read(&mut self, path: &str) -> Option<u64>;
    fn open_write(&mut self, path: &str) -> Option<u64>;
    fn seek(&mut self, fd: u64, to: u64) -> bool;
    fn read(&mut self, fd: u64, buf: &mut [u8]) -> Option<usize>;
    fn write(&mut self, fd: u64, data: &[u8]) -> bool;
    fn close(&mut self, fd: u64) -> bool;
    /// A file, or an empty folder.
    fn remove(&mut self, path: &str) -> bool;
    fn mkdir(&mut self, path: &str) -> bool;
    fn rename(&mut self, from: &str, to: &str) -> bool;
    /// (free, total) bytes.
    fn space(&mut self) -> (u64, u64);
    /// The largest file there can be.
    fn max_file(&self) -> u64 {
        u32::MAX as u64 - 1
    }
}

/// The largest transfer either way.
pub const CHUNK: usize = 64 * 1024;
/// The one storage there is.
pub const STORAGE: u32 = 0x0001_0001;
/// The handles a session gives out at most.
const MAX_HANDLES: usize = 4096;
/// The longest path (the file system takes less than 128 bytes with the folder's own path in front).
const MAX_PATH: usize = 90;

mod op {
    pub const GET_DEVICE_INFO: u16 = 0x1001;
    pub const OPEN_SESSION: u16 = 0x1002;
    pub const CLOSE_SESSION: u16 = 0x1003;
    pub const GET_STORAGE_IDS: u16 = 0x1004;
    pub const GET_STORAGE_INFO: u16 = 0x1005;
    pub const GET_NUM_OBJECTS: u16 = 0x1006;
    pub const GET_OBJECT_HANDLES: u16 = 0x1007;
    pub const GET_OBJECT_INFO: u16 = 0x1008;
    pub const GET_OBJECT: u16 = 0x1009;
    pub const DELETE_OBJECT: u16 = 0x100B;
    pub const SEND_OBJECT_INFO: u16 = 0x100C;
    pub const SEND_OBJECT: u16 = 0x100D;
    pub const MOVE_OBJECT: u16 = 0x1019;
    pub const GET_PARTIAL_OBJECT: u16 = 0x101B;
    pub const GET_PROPS_SUPPORTED: u16 = 0x9801;
    pub const GET_PROP_DESC: u16 = 0x9802;
    pub const GET_PROP_VALUE: u16 = 0x9803;
    pub const SET_PROP_VALUE: u16 = 0x9804;
}

const OPERATIONS: [u16; 18] = [
    op::GET_DEVICE_INFO, op::OPEN_SESSION, op::CLOSE_SESSION, op::GET_STORAGE_IDS, op::GET_STORAGE_INFO, op::GET_NUM_OBJECTS, op::GET_OBJECT_HANDLES,
    op::GET_OBJECT_INFO, op::GET_OBJECT, op::DELETE_OBJECT, op::SEND_OBJECT_INFO, op::SEND_OBJECT, op::MOVE_OBJECT, op::GET_PARTIAL_OBJECT,
    op::GET_PROPS_SUPPORTED, op::GET_PROP_DESC, op::GET_PROP_VALUE, op::SET_PROP_VALUE,
];

pub mod rc {
    pub const OK: u16 = 0x2001;
    pub const GENERAL: u16 = 0x2002;
    pub const NOT_OPEN: u16 = 0x2003;
    pub const UNSUPPORTED: u16 = 0x2005;
    pub const INCOMPLETE: u16 = 0x2007;
    pub const BAD_STORAGE: u16 = 0x2008;
    pub const BAD_HANDLE: u16 = 0x2009;
    pub const FULL: u16 = 0x200C;
    pub const DENIED: u16 = 0x200F;
    pub const NO_INFO: u16 = 0x2015;
    pub const BAD_PARENT: u16 = 0x201A;
    pub const BAD_PARAMETER: u16 = 0x201D;
    pub const ALREADY_OPEN: u16 = 0x201E;
    pub const BAD_PROP: u16 = 0xA801;
    pub const TOO_LARGE: u16 = 0xA809;
}

const FMT_FILE: u16 = 0x3000;
const FMT_FOLDER: u16 = 0x3001;

const P_STORAGE: u16 = 0xDC01;
const P_FORMAT: u16 = 0xDC02;
const P_PROTECTION: u16 = 0xDC03;
const P_SIZE: u16 = 0xDC04;
const P_FILENAME: u16 = 0xDC07;
const P_PARENT: u16 = 0xDC0B;
const P_UID: u16 = 0xDC41;
const P_NAME: u16 = 0xDC44;
const PROPS: [u16; 8] = [P_STORAGE, P_FORMAT, P_PROTECTION, P_SIZE, P_FILENAME, P_PARENT, P_UID, P_NAME];

/// A dataset being built.
#[derive(Default)]
struct Data(Vec<u8>);

impl Data {
    fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    fn u16(&mut self, v: u16) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u64(&mut self, v: u64) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u16s(&mut self, v: &[u16]) -> &mut Self {
        self.u32(v.len() as u32);
        for &x in v {
            self.u16(x);
        }
        self
    }
    /// An MTP string: the number of UTF-16 units with the closing NUL, then the units; an empty string is one zero byte.
    fn str(&mut self, s: &str) -> &mut Self {
        let units: Vec<u16> = s.encode_utf16().take(254).collect();
        if units.is_empty() {
            return self.u8(0);
        }
        self.u8(units.len() as u8 + 1);
        for u in units {
            self.u16(u);
        }
        self.u16(0)
    }
}

/// The MTP string at `*at` of `d`.
fn take_str(d: &[u8], at: &mut usize) -> Option<String> {
    let n = *d.get(*at)? as usize;
    *at += 1;
    let bytes = d.get(*at..*at + 2 * n)?;
    *at += 2 * n;
    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
    String::from_utf16(&units).ok()
}

/// A file's name as the computer may give it: one component.
fn good_name(n: &str) -> bool {
    !n.is_empty() && n != "." && n != ".." && !n.contains(['/', '\\', '\n', '\0'])
}

fn join(dir: &str, name: &str) -> String {
    let mut p = String::from(if dir == "/" { "" } else { dir });
    p.push('/');
    p.push_str(name);
    p
}

fn name_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or("")
}

fn parent_of(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) | None => "/",
        Some(i) => &path[..i],
    }
}

/// A command and its parameters.
struct Command {
    code: u16,
    tid: u32,
    p: [u32; 3],
}

/// What a command comes to: the response code and its parameters.
type Outcome = Result<(u16, Vec<u32>), Lost>;

fn done(code: u16) -> Outcome {
    Ok((code, Vec::new()))
}

/// The responder: one computer at a time.
pub struct Responder {
    /// Handle `i + 1` names `paths[i]` (empty once deleted).
    paths: Vec<String>,
    open: bool,
    /// What `SendObjectInfo` announced, waiting for `SendObject`: (handle, path, size).
    pending: Option<(u32, String, u64)>,
    buf: Vec<u8>,
}

impl Default for Responder {
    fn default() -> Responder {
        Responder::new()
    }
}

impl Responder {
    pub fn new() -> Responder {
        Responder { paths: Vec::new(), open: false, pending: None, buf: vec![0; CHUNK] }
    }

    /// Forget the session (the link was lost).
    pub fn reset(&mut self) {
        self.paths = Vec::new();
        self.open = false;
        self.pending = None;
    }

    fn handle(&mut self, path: &str) -> u32 {
        if let Some(i) = self.paths.iter().position(|p| p == path) {
            return i as u32 + 1;
        }
        if self.paths.len() >= MAX_HANDLES {
            return 0;
        }
        self.paths.push(String::from(path));
        self.paths.len() as u32
    }

    fn path(&self, h: u32) -> Option<String> {
        self.paths.get((h as usize).checked_sub(1)?).filter(|p| !p.is_empty()).cloned()
    }

    /// The folder a parent parameter names (0 and all ones: the top).
    fn folder(&self, h: u32) -> Option<String> {
        if h == 0 || h == u32::MAX {
            Some(String::from("/"))
        } else {
            self.path(h)
        }
    }

    /// Wait for one command and answer it.
    pub fn serve<L: Link, F: Files>(&mut self, link: &mut L, files: &mut F) -> Result<(), Lost> {
        let n = link.read(&mut self.buf)?;
        if n < 12 {
            return Ok(()); // (a zero-length packet that closed the last data phase)
        }
        let word = |b: &[u8], at: usize| if at + 4 <= n { u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) } else { 0 };
        let len = word(&self.buf, 0) as usize;
        let kind = u16::from_le_bytes([self.buf[4], self.buf[5]]);
        let code = u16::from_le_bytes([self.buf[6], self.buf[7]]);
        let tid = word(&self.buf, 8);
        if kind != 1 {
            // (the data of a command that was refused before it: taken and thrown away)
            let mut left = len.saturating_sub(n);
            while left > 0 {
                let m = link.read(&mut self.buf)?;
                if m == 0 {
                    break;
                }
                left = left.saturating_sub(m);
            }
            return Ok(());
        }
        let p = [word(&self.buf, 12), word(&self.buf, 16), word(&self.buf, 20)];
        let c = Command { code, tid, p };
        let (rc, params) = self.run(&c, link, files)?;
        let mut d = Data::default();
        d.u32(12 + 4 * params.len() as u32).u16(3).u16(rc).u32(tid);
        for v in params {
            d.u32(v);
        }
        link.write(&d.0, true)
    }

    /// Send a data phase from memory.
    fn send<L: Link>(&mut self, link: &mut L, c: &Command, data: &[u8]) -> Outcome {
        let total = 12 + data.len();
        let mut d = Data::default();
        d.u32(total as u32).u16(2).u16(c.code).u32(c.tid);
        d.0.extend_from_slice(data);
        let mut chunks = d.0.chunks(CHUNK).peekable();
        while let Some(part) = chunks.next() {
            link.write(part, chunks.peek().is_none())?;
        }
        done(rc::OK)
    }

    /// Send a data phase of `len` bytes of a file from `from`.
    fn send_file<L: Link, F: Files>(&mut self, link: &mut L, files: &mut F, c: &Command, path: &str, from: u64, len: u64) -> Outcome {
        let Some(fd) = files.open_read(path) else { return done(rc::DENIED) };
        if from > 0 && !files.seek(fd, from) {
            files.close(fd);
            return done(rc::GENERAL);
        }
        let mut head = Data::default();
        head.u32((12 + len).min(u32::MAX as u64) as u32).u16(2).u16(c.code).u32(c.tid);
        self.buf[..12].copy_from_slice(&head.0);
        let (mut fill, mut left, mut short) = (12usize, len, false);
        loop {
            while left > 0 && fill < CHUNK {
                let want = (CHUNK - fill).min(left.min(CHUNK as u64) as usize);
                let got = match files.read(fd, &mut self.buf[fill..fill + want]) {
                    Some(g) if g > 0 => g,
                    // (the file ended early: the announced length is still sent, and the answer says so)
                    _ => {
                        short = true;
                        self.buf[fill..fill + want].fill(0);
                        want
                    }
                };
                fill += got;
                left -= got as u64;
            }
            if let Err(e) = link.write(&self.buf[..fill], left == 0) {
                files.close(fd);
                return Err(e);
            }
            fill = 0;
            if left == 0 {
                break;
            }
        }
        files.close(fd);
        done(if short { rc::INCOMPLETE } else { rc::OK })
    }

    /// Read a data phase into memory (a dataset: at most one chunk).
    fn receive<L: Link>(&mut self, link: &mut L) -> Result<Vec<u8>, Lost> {
        let n = link.read(&mut self.buf)?;
        if n < 12 {
            return Ok(Vec::new());
        }
        let len = (u32::from_le_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]) as usize).min(CHUNK);
        let mut out = self.buf[12..n.min(len.max(12))].to_vec();
        while out.len() + 12 < len {
            let m = link.read(&mut self.buf)?;
            if m == 0 {
                break;
            }
            let take = m.min(len - 12 - out.len());
            out.extend_from_slice(&self.buf[..take]);
        }
        Ok(out)
    }

    /// Read the data phase of `SendObject` into the file at `path`.
    fn receive_file<L: Link, F: Files>(&mut self, link: &mut L, files: &mut F, path: &str, size: u64) -> Outcome {
        let fd = files.open_write(path);
        let n = link.read(&mut self.buf)?;
        let announced = if n >= 12 { u32::from_le_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]) as u64 } else { 12 };
        let mut left = announced.saturating_sub(12);
        let (mut ok, mut got) = (fd.is_some() && left == size, 0u64);
        let mut piece = (12.min(n), n);
        loop {
            let take = ((piece.1 - piece.0) as u64).min(left) as usize;
            if let (true, Some(fd)) = (ok && take > 0, fd) {
                ok = files.write(fd, &self.buf[piece.0..piece.0 + take]);
            }
            got += take as u64;
            left -= take as u64;
            if left == 0 {
                break;
            }
            match link.read(&mut self.buf) {
                Ok(0) => break, // (the computer gave up: a short transfer ended the phase)
                Ok(m) => piece = (0, m),
                Err(e) => {
                    if let Some(fd) = fd {
                        files.close(fd);
                        files.remove(path);
                    }
                    return Err(e);
                }
            }
        }
        if let Some(fd) = fd {
            ok = files.close(fd) && ok;
        }
        if ok && got == size {
            done(rc::OK)
        } else {
            files.remove(path);
            done(if got < size { rc::INCOMPLETE } else { rc::FULL })
        }
    }

    fn entries<F: Files>(&mut self, files: &mut F, dir: &str, deep: bool, only_folders: bool, out: &mut Vec<u32>) {
        for (name, is_dir) in files.list(dir).unwrap_or_default() {
            let path = join(dir, &name);
            if !only_folders || is_dir {
                let h = self.handle(&path);
                if h != 0 {
                    out.push(h);
                }
            }
            if deep && is_dir && out.len() < MAX_HANDLES {
                self.entries(files, &path, deep, only_folders, out);
            }
        }
    }

    /// Delete a file, or a folder with everything in it.
    fn delete<F: Files>(&mut self, files: &mut F, path: &str, depth: u32) -> bool {
        if depth > 16 {
            return false;
        }
        let mut ok = true;
        if let Some((true, _)) = files.stat(path) {
            for (name, _) in files.list(path).unwrap_or_default() {
                ok &= self.delete(files, &join(path, &name), depth + 1);
            }
        }
        if !(ok && files.remove(path)) {
            return false;
        }
        for p in self.paths.iter_mut().filter(|p| *p == path) {
            p.clear();
        }
        true
    }

    /// `from` (and everything under it) is now `to`.
    fn moved(&mut self, from: &str, to: &str) {
        for p in self.paths.iter_mut() {
            if p == from {
                *p = String::from(to);
            } else if p.strip_prefix(from).is_some_and(|r| r.starts_with('/')) {
                *p = join(to, &p[from.len() + 1..]);
            }
        }
    }

    fn rename<F: Files>(&mut self, files: &mut F, from: &str, to: &str) -> u16 {
        if from == to {
            return rc::OK;
        }
        if to.len() > MAX_PATH || files.stat(to).is_some() || to.strip_prefix(from).is_some_and(|r| r.starts_with('/')) || !files.rename(from, to) {
            return rc::DENIED;
        }
        self.moved(from, to);
        rc::OK
    }

    fn run<L: Link, F: Files>(&mut self, c: &Command, link: &mut L, files: &mut F) -> Outcome {
        if c.code == op::GET_DEVICE_INFO {
            let mut d = Data::default();
            d.u16(100).u32(6).u16(100).str("microsoft.com: 1.0;").u16(0).u16s(&OPERATIONS).u16s(&[]).u16s(&[]).u16s(&[]).u16s(&[FMT_FILE, FMT_FOLDER]);
            d.str("MetalliumOS").str("MetalliumOS phone").str("1.0").str("00000000000000000000000000000001");
            return self.send(link, c, &d.0);
        }
        if c.code == op::OPEN_SESSION {
            if self.open {
                return Ok((rc::ALREADY_OPEN, vec![1]));
            }
            self.reset();
            self.open = true;
            return done(rc::OK);
        }
        if !self.open {
            return done(rc::NOT_OPEN);
        }
        let allowed = files.allowed();
        match c.code {
            op::CLOSE_SESSION => {
                self.reset();
                done(rc::OK)
            }
            op::GET_STORAGE_IDS => {
                let mut d = Data::default();
                if allowed {
                    d.u32(1).u32(STORAGE);
                } else {
                    d.u32(0);
                }
                self.send(link, c, &d.0)
            }
            _ if !allowed => {
                self.pending = None;
                done(rc::DENIED)
            }
            op::GET_STORAGE_INFO => {
                if c.p[0] != STORAGE {
                    return done(rc::BAD_STORAGE);
                }
                let (free, total) = files.space();
                let mut d = Data::default();
                d.u16(3).u16(2).u16(0).u64(total).u64(free).u32(u32::MAX).str("Internal storage").str("");
                self.send(link, c, &d.0)
            }
            op::GET_NUM_OBJECTS | op::GET_OBJECT_HANDLES => {
                if c.p[0] != STORAGE && c.p[0] != u32::MAX {
                    return done(rc::BAD_STORAGE);
                }
                // (parent 0: every object there is; all ones: the top folder's)
                let Some(dir) = self.folder(c.p[2]) else { return done(rc::BAD_PARENT) };
                let mut list = Vec::new();
                self.entries(files, &dir, c.p[2] == 0, c.p[1] == FMT_FOLDER as u32, &mut list);
                if c.code == op::GET_NUM_OBJECTS {
                    return Ok((rc::OK, vec![list.len() as u32]));
                }
                let mut d = Data::default();
                d.u32(list.len() as u32);
                for h in list {
                    d.u32(h);
                }
                self.send(link, c, &d.0)
            }
            op::GET_OBJECT_INFO => {
                let Some((path, (dir, size))) = self.path(c.p[0]).and_then(|p| files.stat(&p).map(|s| (p, s))) else { return done(rc::BAD_HANDLE) };
                let parent = match parent_of(&path) {
                    "/" => 0,
                    p => self.handle(p),
                };
                let mut d = Data::default();
                d.u32(STORAGE).u16(if dir { FMT_FOLDER } else { FMT_FILE }).u16(0).u32(if dir { 0 } else { size as u32 });
                d.u16(0).u32(0).u32(0).u32(0).u32(0).u32(0).u32(0).u32(parent).u16(dir as u16).u32(0).u32(0);
                d.str(name_of(&path)).str("").str("").str("");
                self.send(link, c, &d.0)
            }
            op::GET_OBJECT | op::GET_PARTIAL_OBJECT => {
                let Some((path, (false, size))) = self.path(c.p[0]).and_then(|p| files.stat(&p).map(|s| (p, s))) else { return done(rc::BAD_HANDLE) };
                if c.code == op::GET_OBJECT {
                    return self.send_file(link, files, c, &path, 0, size);
                }
                let from = (c.p[1] as u64).min(size);
                let len = (c.p[2] as u64).min(size - from);
                let r = self.send_file(link, files, c, &path, from, len)?;
                Ok((r.0, vec![len as u32]))
            }
            op::DELETE_OBJECT => match self.path(c.p[0]) {
                Some(path) if self.delete(files, &path, 0) => done(rc::OK),
                Some(_) => done(rc::DENIED),
                None => done(rc::BAD_HANDLE),
            },
            op::SEND_OBJECT_INFO => {
                self.pending = None;
                let data = self.receive(link)?;
                if c.p[0] != STORAGE && c.p[0] != 0 {
                    return done(rc::BAD_STORAGE);
                }
                let Some(dir) = self.folder(c.p[1]) else { return done(rc::BAD_PARENT) };
                let word = |at: usize| data.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
                let (Some(format), Some(size)) = (word(4).map(|w| w as u16), word(8)) else { return done(rc::BAD_PARAMETER) };
                let mut at = 52;
                let Some(name) = take_str(&data, &mut at).filter(|n| good_name(n)) else { return done(rc::BAD_PARAMETER) };
                let path = join(&dir, &name);
                if path.len() > MAX_PATH {
                    return done(rc::BAD_PARAMETER);
                }
                let folder = format == FMT_FOLDER;
                if folder {
                    let there = matches!(files.stat(&path), Some((true, _)));
                    if !there && !files.mkdir(&path) {
                        return done(rc::FULL);
                    }
                } else if size == u32::MAX || size as u64 > files.max_file() {
                    return done(rc::TOO_LARGE);
                } else if size as u64 > files.space().0 {
                    return done(rc::FULL);
                }
                let h = self.handle(&path);
                if h == 0 {
                    return done(rc::FULL);
                }
                if !folder {
                    self.pending = Some((h, path, size as u64));
                }
                let parent = if dir == "/" { u32::MAX } else { self.handle(&dir) };
                Ok((rc::OK, vec![STORAGE, parent, h]))
            }
            op::SEND_OBJECT => match self.pending.take() {
                Some((_, path, size)) => self.receive_file(link, files, &path, size),
                None => done(rc::NO_INFO),
            },
            op::MOVE_OBJECT => {
                let (Some(from), Some(dir)) = (self.path(c.p[0]), self.folder(c.p[2])) else { return done(rc::BAD_HANDLE) };
                let to = join(&dir, name_of(&from));
                done(self.rename(files, &from, &to))
            }
            op::GET_PROPS_SUPPORTED => {
                let mut d = Data::default();
                d.u16s(&PROPS);
                self.send(link, c, &d.0)
            }
            op::GET_PROP_DESC => {
                let mut d = Data::default();
                // code, type, settable, default value, group, form
                match c.p[0] as u16 {
                    p @ (P_STORAGE | P_PARENT) => d.u16(p).u16(6).u8(0).u32(0),
                    p @ (P_FORMAT | P_PROTECTION) => d.u16(p).u16(4).u8(0).u16(0),
                    P_SIZE => d.u16(P_SIZE).u16(8).u8(0).u64(0),
                    P_UID => d.u16(P_UID).u16(10).u8(0).u64(0).u64(0),
                    P_FILENAME => d.u16(P_FILENAME).u16(0xFFFF).u8(1).str(""),
                    P_NAME => d.u16(P_NAME).u16(0xFFFF).u8(0).str(""),
                    _ => return done(rc::BAD_PROP),
                };
                d.u32(0).u8(0);
                self.send(link, c, &d.0)
            }
            op::GET_PROP_VALUE => {
                let Some((path, (dir, size))) = self.path(c.p[0]).and_then(|p| files.stat(&p).map(|s| (p, s))) else { return done(rc::BAD_HANDLE) };
                let mut d = Data::default();
                match c.p[1] as u16 {
                    P_STORAGE => d.u32(STORAGE),
                    P_PARENT => d.u32(match parent_of(&path) {
                        "/" => 0,
                        p => self.handle(p),
                    }),
                    P_FORMAT => d.u16(if dir { FMT_FOLDER } else { FMT_FILE }),
                    P_PROTECTION => d.u16(0),
                    P_SIZE => d.u64(if dir { 0 } else { size }),
                    P_UID => d.u64(c.p[0] as u64).u64(0),
                    P_FILENAME | P_NAME => d.str(name_of(&path)),
                    _ => return done(rc::BAD_PROP),
                };
                self.send(link, c, &d.0)
            }
            op::SET_PROP_VALUE => {
                let data = self.receive(link)?;
                let Some(from) = self.path(c.p[0]) else { return done(rc::BAD_HANDLE) };
                if c.p[1] as u16 != P_FILENAME {
                    return done(rc::DENIED);
                }
                let mut at = 0;
                let Some(name) = take_str(&data, &mut at).filter(|n| good_name(n)) else { return done(rc::BAD_PARAMETER) };
                let to = join(parent_of(&from), &name);
                done(self.rename(files, &from, &to))
            }
            _ => done(rc::UNSUPPORTED),
        }
    }
}
