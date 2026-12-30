use super::*;
use std::collections::{BTreeMap, VecDeque};

#[derive(Default)]
struct Pipe {
    from_host: VecDeque<Vec<u8>>,
    /// The containers sent back, each whole.
    sent: Vec<Vec<u8>>,
    part: Vec<u8>,
}

impl Link for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Lost> {
        let t = self.from_host.pop_front().ok_or(Lost)?;
        buf[..t.len()].copy_from_slice(&t);
        Ok(t.len())
    }
    fn write(&mut self, data: &[u8], end: bool) -> Result<(), Lost> {
        assert!(data.len() <= CHUNK && (end || data.len() % 512 == 0), "a transfer of {} bytes", data.len());
        self.part.extend_from_slice(data);
        if end {
            self.sent.push(core::mem::take(&mut self.part));
        }
        Ok(())
    }
}

/// Files in memory: a folder is `None`.
#[derive(Default)]
struct Mem {
    off: bool,
    nodes: BTreeMap<String, Option<Vec<u8>>>,
    open: Vec<(String, usize)>,
}

impl Files for Mem {
    fn allowed(&mut self) -> bool {
        !self.off
    }
    fn list(&mut self, dir: &str) -> Option<Vec<(String, bool)>> {
        Some(self.nodes.iter().filter(|(p, _)| parent_of(p) == dir).map(|(p, n)| (String::from(name_of(p)), n.is_none())).collect())
    }
    fn stat(&mut self, path: &str) -> Option<(bool, u64)> {
        if path == "/" {
            return Some((true, 0));
        }
        self.nodes.get(path).map(|n| (n.is_none(), n.as_ref().map_or(0, |d| d.len() as u64)))
    }
    fn open_read(&mut self, path: &str) -> Option<u64> {
        self.nodes.get(path)?.as_ref()?;
        self.open.push((path.into(), 0));
        Some(self.open.len() as u64 - 1)
    }
    fn open_write(&mut self, path: &str) -> Option<u64> {
        self.nodes.insert(path.into(), Some(Vec::new()));
        self.open.push((path.into(), 0));
        Some(self.open.len() as u64 - 1)
    }
    fn seek(&mut self, fd: u64, to: u64) -> bool {
        self.open[fd as usize].1 = to as usize;
        true
    }
    fn read(&mut self, fd: u64, buf: &mut [u8]) -> Option<usize> {
        let (p, at) = &mut self.open[fd as usize];
        let d = self.nodes.get(p)?.as_ref()?;
        let n = buf.len().min(d.len().saturating_sub(*at));
        buf[..n].copy_from_slice(&d[*at..*at + n]);
        *at += n;
        Some(n)
    }
    fn write(&mut self, fd: u64, data: &[u8]) -> bool {
        let p = self.open[fd as usize].0.clone();
        self.nodes.get_mut(&p).unwrap().as_mut().unwrap().extend_from_slice(data);
        true
    }
    fn close(&mut self, _fd: u64) -> bool {
        true
    }
    fn remove(&mut self, path: &str) -> bool {
        if self.nodes.keys().any(|p| parent_of(p) == path) {
            return false;
        }
        self.nodes.remove(path).is_some()
    }
    fn mkdir(&mut self, path: &str) -> bool {
        self.nodes.insert(path.into(), None);
        true
    }
    fn rename(&mut self, from: &str, to: &str) -> bool {
        let keys: Vec<String> = self.nodes.keys().filter(|p| *p == from || p.starts_with(&format!("{from}/"))).cloned().collect();
        for k in &keys {
            let v = self.nodes.remove(k).unwrap();
            self.nodes.insert(format!("{to}{}", &k[from.len()..]), v);
        }
        !keys.is_empty()
    }
    fn space(&mut self) -> (u64, u64) {
        (1 << 30, 2 << 30)
    }
}

struct Host {
    r: Responder,
    pipe: Pipe,
    files: Mem,
    tid: u32,
}

fn container(kind: u16, code: u16, tid: u32, body: &[u8]) -> Vec<u8> {
    let mut d = Data::default();
    d.u32(12 + body.len() as u32).u16(kind).u16(code).u32(tid);
    d.0.extend_from_slice(body);
    d.0
}

impl Host {
    fn new() -> Host {
        let mut h = Host { r: Responder::new(), pipe: Pipe::default(), files: Mem::default(), tid: 0 };
        h.files.mkdir("/Pictures");
        h.files.nodes.insert("/Pictures/a.ppm".into(), Some((0..200_000u32).map(|i| i as u8).collect()));
        h.files.nodes.insert("/note.txt".into(), Some(b"hello".to_vec()));
        assert_eq!(h.call(op::OPEN_SESSION, &[1], None).0, rc::OK);
        h
    }

    /// One transaction: (response code, its parameters, the data the device sent).
    fn call(&mut self, code: u16, params: &[u32], data: Option<&[u8]>) -> (u16, Vec<u32>, Vec<u8>) {
        self.tid += 1;
        let mut body = Data::default();
        for &p in params {
            body.u32(p);
        }
        self.pipe.from_host.push_back(container(1, code, self.tid, &body.0));
        if let Some(d) = data {
            for part in container(2, code, self.tid, d).chunks(CHUNK) {
                self.pipe.from_host.push_back(part.to_vec());
            }
        }
        self.pipe.sent.clear();
        self.r.serve(&mut self.pipe, &mut self.files).unwrap();
        let resp = self.pipe.sent.pop().unwrap();
        let rc = u16::from_le_bytes([resp[6], resp[7]]);
        let params = resp[12..].chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        let data = self.pipe.sent.pop().map_or(Vec::new(), |d| {
            assert_eq!(u32::from_le_bytes([d[0], d[1], d[2], d[3]]) as usize, d.len());
            d[12..].to_vec()
        });
        (rc, params, data)
    }

    fn handles(&mut self, parent: u32) -> Vec<u32> {
        let (rc, _, d) = self.call(op::GET_OBJECT_HANDLES, &[STORAGE, 0, parent], None);
        assert_eq!(rc, rc::OK);
        d[4..].chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
    }

    fn named(&mut self, parent: u32, name: &str) -> u32 {
        for h in self.handles(parent) {
            let d = self.call(op::GET_OBJECT_INFO, &[h], None).2;
            let mut at = 52;
            if take_str(&d, &mut at).unwrap() == name {
                return h;
            }
        }
        panic!("no {name}");
    }

    fn info(name: &str, format: u16, size: u32) -> Vec<u8> {
        let mut d = Data::default();
        d.u32(STORAGE).u16(format).u16(0).u32(size);
        d.0.resize(52, 0);
        d.str(name).str("").str("").str("");
        d.0
    }
}

#[test]
fn browse_and_copy_from_the_device() {
    let mut h = Host::new();
    assert_eq!(h.call(op::GET_STORAGE_IDS, &[], None).2, [1, 0, 0, 0, 1, 0, 1, 0]);
    let pics = h.named(u32::MAX, "Pictures");
    let a = h.named(pics, "a.ppm");
    let (rc, _, d) = h.call(op::GET_OBJECT, &[a], None);
    assert_eq!(rc, rc::OK);
    assert_eq!(d, h.files.nodes["/Pictures/a.ppm"].clone().unwrap());
    let (rc, p, d) = h.call(op::GET_PARTIAL_OBJECT, &[a, 10, 4], None);
    assert_eq!((rc, p, d), (rc::OK, vec![4], vec![10, 11, 12, 13]));
    assert_eq!(h.handles(0).len(), 3);
}

#[test]
fn copy_to_the_device() {
    let mut h = Host::new();
    let body: Vec<u8> = (0..150_000u32).map(|i| (i * 7) as u8).collect();
    let (rc, p, _) = h.call(op::SEND_OBJECT_INFO, &[STORAGE, u32::MAX], Some(&Host::info("new.bin", FMT_FILE, body.len() as u32)));
    assert_eq!((rc, p.len()), (rc::OK, 3));
    assert_eq!(h.call(op::SEND_OBJECT, &[], Some(&body)).0, rc::OK);
    assert_eq!(h.files.nodes["/new.bin"].as_deref(), Some(&body[..]));
    let (rc, p, _) = h.call(op::SEND_OBJECT_INFO, &[STORAGE, u32::MAX], Some(&Host::info("Sub", FMT_FOLDER, 0)));
    assert_eq!(rc, rc::OK);
    assert!(h.files.nodes["/Sub"].is_none());
    assert_eq!(h.call(op::SEND_OBJECT_INFO, &[STORAGE, p[2]], Some(&Host::info("in.txt", FMT_FILE, 2))).0, rc::OK);
    assert_eq!(h.call(op::SEND_OBJECT, &[], Some(b"ok")).0, rc::OK);
    assert_eq!(h.files.nodes["/Sub/in.txt"].as_deref(), Some(&b"ok"[..]));
}

#[test]
fn delete_rename_and_move() {
    let mut h = Host::new();
    let pics = h.named(u32::MAX, "Pictures");
    let note = h.named(u32::MAX, "note.txt");
    let mut name = Data::default();
    name.str("kept.txt");
    assert_eq!(h.call(op::SET_PROP_VALUE, &[note, P_FILENAME as u32], Some(&name.0)).0, rc::OK);
    assert_eq!(h.call(op::MOVE_OBJECT, &[note, STORAGE, pics], None).0, rc::OK);
    assert!(h.files.nodes.contains_key("/Pictures/kept.txt"));
    assert_eq!(h.call(op::DELETE_OBJECT, &[pics], None).0, rc::OK);
    assert!(h.files.nodes.is_empty());
    assert_eq!(h.call(op::GET_OBJECT, &[note], None).0, rc::BAD_HANDLE);
}

#[test]
fn a_computer_cannot_leave_the_folder() {
    let mut h = Host::new();
    for bad in ["..", "a/b", "", "."] {
        assert_eq!(h.call(op::SEND_OBJECT_INFO, &[STORAGE, u32::MAX], Some(&Host::info(bad, FMT_FILE, 1))).0, rc::BAD_PARAMETER, "{bad:?}");
    }
    assert_eq!(h.call(op::GET_OBJECT, &[999], None).0, rc::BAD_HANDLE);
    assert_eq!(h.call(op::DELETE_OBJECT, &[u32::MAX], None).0, rc::BAD_HANDLE);
}

#[test]
fn nothing_is_shown_while_off() {
    let mut h = Host::new();
    let note = h.named(u32::MAX, "note.txt");
    h.files.off = true;
    assert_eq!(h.call(op::GET_STORAGE_IDS, &[], None).2, [0, 0, 0, 0]);
    for (code, p) in [(op::GET_OBJECT, note), (op::DELETE_OBJECT, note), (op::GET_OBJECT_HANDLES, STORAGE)] {
        assert_eq!(h.call(code, &[p], None).0, rc::DENIED);
    }
    assert!(h.files.nodes.contains_key("/note.txt"));
}
