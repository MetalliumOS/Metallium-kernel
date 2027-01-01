//! A client of the program manager's control endpoint, for shell programs (the manager gives them a send-only copy in slot 3): which programs are
//! installed, and starting one. (`docs/PROGRAMS.md`, "Control protocol".)
use alloc::string::String;
use alloc::vec::Vec;

/// A shell program's slot for the control endpoint.
pub const SHELL_CTL_SLOT: u64 = 3;
const OP_START: u64 = 3;
const OP_STATE: u64 = 5;
const OP_LIST: u64 = 8;
const OP_NAME: u64 = 12;

/// A program id or name as the two words the protocol carries (up to 16 bytes, NUL padded).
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
    String::from_utf8_lossy(&v[..n]).into_owned()
}

fn ask(w: [u64; 3]) -> Option<[u64; 3]> {
    let (st, r) = crate::call(SHELL_CTL_SLOT, w);
    (st == 0 && r[0] == 0).then_some(r)
}

/// What the administrator has taken from this account (the window protocol's `child` bits); 0 for anyone but a child.
pub fn limits() -> u64 {
    ask([91, 0, 0]).map_or(0, |r| r[1])
}

/// How a program's first ability is doing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct State {
    pub running: bool,
    /// How many times the manager has started it again after it ended.
    pub restarts: u16,
    /// Its task's number (0 while it does not run).
    pub task: u32,
}

pub fn state(id: &str) -> Option<State> {
    let (a, b) = pack(id);
    let r = ask([OP_STATE, a, b])?;
    Some(State { running: r[1] >> 24 & 1 != 0, restarts: (r[1] >> 8) as u16, task: (r[1] >> 32) as u32 })
}

/// The installed programs: (id, name).
pub fn installed() -> Vec<(String, String)> {
    let mut out = Vec::new();
    for i in 0..64u64 {
        let Some(r) = ask([OP_LIST, i, 0]) else { break };
        let id = unpack(r[1], r[2]);
        let name = ask([OP_NAME, r[1], r[2]]).map(|n| unpack(n[1], n[2])).filter(|n| !n.is_empty()).unwrap_or_else(|| id.clone());
        out.push((id, name));
    }
    out
}

/// Start a program (its first ability, as the terminal's `prog start` does). Returns whether the manager did.
pub fn start(id: &str) -> bool {
    let (a, b) = pack(id);
    ask([OP_START, a, b]).is_some()
}

const OP_UNINSTALL: u64 = 2;

/// Uninstall a program for good: the manager removes it and its data (a program that runs, or one of the system's own, it refuses). Returns whether it did.
pub fn uninstall(id: &str) -> bool {
    let (a, b) = pack(id);
    ask([OP_UNINSTALL, a, b]).is_some()
}

const OP_STORAGE_SCAN: u64 = 76;
const OP_STORAGE_TEXT: u64 = 77;
const OP_STORAGE_INFO: u64 = 78;
const OP_STORAGE_INSTALL: u64 = 79;

/// What a package may ask for, in the order of [`StoragePackage::asks`]' bits.
pub const ASKS: [&str; 10] = ["Own files", "Network", "Start programs", "Background tasks", "Camera", "Photos and media", "Notifications", "Microphone", "Location", "Contacts"];

/// A package file in internal storage, as the manager found it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct StoragePackage {
    pub id: String,
    pub name: String,
    pub version: String,
    /// The file's name (at most 16 bytes of it).
    pub file: String,
    pub asks: u64,
    /// What installing it would answer: 0 it can be installed ([`install_refusal`] says why not otherwise).
    pub status: u64,
    /// An app of this id is installed: installing replaces it.
    pub installed: bool,
}

/// Look through internal storage for packages (`.map` files). `None`: the manager did not answer.
pub fn storage_packages() -> Option<Vec<StoragePackage>> {
    let n = ask([OP_STORAGE_SCAN, 0, 0])?[1];
    let mut out = Vec::new();
    for i in 0..n {
        let text = |field: u64| ask([OP_STORAGE_TEXT | field << 8, i, 0]).map(|r| unpack(r[1], r[2]));
        let info = ask([OP_STORAGE_INFO, i, 0])?[1];
        out.push(StoragePackage { id: text(0)?, name: text(1)?, version: text(2)?, file: text(3)?, asks: info >> 16, status: info & 0xFF, installed: info >> 8 & 1 != 0 });
    }
    Some(out)
}

/// Install the `n`th package of the last [`storage_packages`]: 0 when it is installed.
pub fn install_from_storage(n: usize) -> u64 {
    let (st, r) = crate::call(SHELL_CTL_SLOT, [OP_STORAGE_INSTALL, n as u64, 0]);
    if st == 0 { r[0] } else { u64::MAX }
}

/// Why a package is not installed, in words.
pub fn install_refusal(status: u64) -> &'static str {
    match status {
        1 => "The file is gone or has changed",
        2 => "Not a valid package",
        3 => "It is running: close it first",
        4 => "The system has this name, or it asks for a system role",
        6 => "It is not signed",
        8 => "Signed with a key this device does not trust",
        9 => "Its signature does not match",
        16 => "Installed app has another signer: uninstall it first",
        17 => "Larger than 4 MiB",
        18 => "The administrator has not allowed this",
        _ => "It could not be installed",
    }
}

const OP_HOME: u64 = 50;

/// Home (the gesture bar's swipe up): the app in front goes to the background and the home screen shows. Returns whether the manager did (also when no app was in front).
pub fn home() -> bool {
    ask([OP_HOME, 0, 0]).is_some()
}

const OP_POLICY_GET: u64 = 13;
const OP_POLICY_SET: u64 = 14;

/// The permissions in the manager's bit order (docs/PROGRAMS.md, "Permission policy"): bit, short name, what it lets a program do.
pub const PERMISSIONS: [(u16, &str, &str); 8] = [
    (1, "Files", "Its own folder on the data disk"),
    (2, "Network", "Connect to other computers"),
    (4, "Windows", "Open windows on the console"),
    (8, "Shell", "Taskbar, launcher and system controls"),
    (16, "All files", "Every file on the disk"),
    (32, "Admin", "Take rights away from other programs"),
    (64, "Start programs", "Run other programs (a terminal)"),
    (256, "Camera", "Take pictures with the camera"),
];

/// What a program may do: what its signed manifest declares (the most it can ever get) and what the user has taken away (stored, from the next
/// start on), and whether it runs now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    pub declared: u16,
    pub off: u16,
    pub running: bool,
}

impl Policy {
    /// The permissions the program gets at its next start.
    pub fn effective(&self) -> u16 {
        self.declared & !self.off
    }
}

pub fn policy(id: &str) -> Option<Policy> {
    let (a, b) = pack(id);
    let r = ask([OP_POLICY_GET, a, b])?;
    Some(Policy { declared: (r[1] >> 8) as u16 & 0x7F | (r[1] >> 17 & 1) as u16 * 256, off: r[1] as u16 & 0x7F | (r[1] >> 16 & 1) as u16 * 256, running: r[2] != u64::MAX })
}

/// Store which permissions are taken away from a program (bits as in [`PERMISSIONS`]). Returns whether the manager accepted it.
pub fn set_policy(id: &str, off: u16) -> bool {
    let (a, b) = pack(id);
    ask([OP_POLICY_SET | ((off as u64 & 0x7F) << 16) | ((off as u64 >> 8 & 1) << 24), a, b]).is_some()
}

const OP_PROMPT: u64 = 59;
const OP_ANSWER: u64 = 60;
const OP_ASK_GET: u64 = 61;
const OP_ASK_SET: u64 = 62;

/// The question waiting for the user (SystemUI shows it): the program's id and name, the permission's consent index ([`crate::permissions::Permission`]), and how many wait.
pub fn prompt() -> Option<(String, String, usize, usize)> {
    let r = ask([OP_PROMPT, 0, 0])?;
    let k = ask([OP_PROMPT, 1, 0])?;
    let id = unpack(r[1], r[2]);
    let name = ask([OP_NAME, r[1], r[2]]).map(|n| unpack(n[1], n[2])).filter(|n| !n.is_empty()).unwrap_or_else(|| id.clone());
    Some((id, name, k[1] as usize, k[2] as usize))
}

/// The user's answer to the question for program `id`'s permission `k`. Returns whether the manager took it.
pub fn answer(id: &str, k: usize, allow: bool) -> bool {
    let (a, b) = pack(id);
    ask([OP_ANSWER | (k as u64) << 8 | (allow as u64) << 16, a, b]).is_some()
}

/// The question for program `id`'s permission `k` was put away without an answer: nothing is recorded, and the program's next request asks again.
pub fn dismiss(id: &str, k: usize) -> bool {
    let (a, b) = pack(id);
    ask([OP_ANSWER | (k as u64) << 8 | 1 << 17, a, b]).is_some()
}

/// Where a program's asked-for permission stands (Settings): never asked, allowed, not allowed once (asked again), not allowed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Consent {
    NotAsked = 0,
    Allowed = 1,
    DeniedOnce = 2,
    Denied = 3,
}

/// A program's answers: for each consent index, `None` when it does not declare that permission; and whether the user is asked at all (system programs are not).
pub fn consents(id: &str) -> Option<([Option<Consent>; 7], bool)> {
    let (a, b) = pack(id);
    let r = ask([OP_ASK_GET, a, b])?;
    let mut out = [None; 7];
    for (k, o) in out.iter_mut().enumerate() {
        if r[1] >> (16 + k) & 1 != 0 {
            *o = Some([Consent::NotAsked, Consent::Allowed, Consent::DeniedOnce, Consent::Denied][(r[1] >> (2 * k) & 3) as usize]);
        }
    }
    Some((out, r[1] >> 24 & 1 != 0))
}

/// Settings: allow program `id`'s permission `k`, or not (a running app that gets or loses the camera, photos or the network starts again).
pub fn set_consent(id: &str, k: usize, allow: bool) -> bool {
    let (a, b) = pack(id);
    ask([OP_ASK_SET | (k as u64) << 8 | (if allow { 1u64 } else { 3 }) << 16, a, b]).is_some()
}
