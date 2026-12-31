#![no_std]
#![no_main]
extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};
use metallium_programs::ability::*;
use metallium_programs::msg::*;
use metallium_programs::tasks::*;
use metallium_programs::resources::{OP_LOCALE_SET, RES_SLOT};
use metallium_map::l10n;
use metallium_map::update::{self as upd, Obs, Step};
use metallium_programs::ipc::{self, Endpoint};
use metallium_programs::tile;
use metallium_programs::process::{Child, Command};
use metallium_programs::*;
use metallium_map::{Class, Kind, Manifest, Package, Policy, Trust, TrustError, TrustedKey};

// The program manager. Slot 0: the control endpoint (receive; its holders may install, start and stop programs), slot 5: the
// endpoint factory, slot 6: the spawn capability. It keeps the installed programs (packages in /data/programs, the system's own
// in /system/usr/programs are installed from there), starts abilities with exactly the rights their manifest asks for, tells them
// their lifecycle state through a shared board, and restarts one that crashes. See docs/PROGRAMS.md.

// control protocol: w0 = op | ability << 8, w1/w2 = the program id (up to 16 bytes); the reply's w0 is a status
const OP_INSTALL: u64 = 1;
const OP_UNINSTALL: u64 = 2;
const OP_START: u64 = 3;
const OP_STOP: u64 = 4;
const OP_STATE: u64 = 5;
const OP_FOREGROUND: u64 = 6;
const OP_BACKGROUND: u64 = 7;
const OP_SUSPEND: u64 = 16;
const OP_RESUME: u64 = 17;
/// What an ability may ask the manager (its program endpoint, next to `OP_SAVE`): the service registry. REGISTER: `w0 = op | slot << 8` (the slot of the manager's table the provider just granted its
/// endpoint into), `w1`, `w2` = the service name (16 bytes); CONNECT: `w0 = op | minimum version << 16`, name as before: replies `[OK, slot in the caller's table, provider's version]`.
const OP_SVC_REGISTER: u64 = 18;
const OP_SVC_CONNECT: u64 = 19;
/// An ability tells the manager that `on_suspend` has run: the manager has the kernel hold back all its threads (`FREEZE`) until the manager resumes it.
const OP_SUSPENDED: u64 = 20;
const FREEZE: u64 = 57;
/// Control op: reclaim the memory of a suspended (frozen) ability now (`w0 = 21 | ability << 8`, name as for the other ops): its pages go to the compressed store. Answers `[OK, pages, 0]`.
const OP_RECLAIM: u64 = 21;
/// When the machine's free memory falls below this share (percent) the manager reclaims the memory of the programs it keeps frozen, without being asked.
const LOW_MEMORY_PERCENT: u64 = 20;
const OP_LIST: u64 = 8;
const OP_INFO: u64 = 10;
const OP_SAVED: u64 = 11;
/// The program's display name (the manifest's `name`), 16 bytes in w1 and w2.
const OP_NAME: u64 = 12;
/// The stored permission policy of a program: GET -> (stored | declared << 8, task or MAX); SET (new stored bits in bits 16..22 of the op word) -> (old, new);
/// GRANT (one permission bit in bits 16..22) gives a running program the capability that permission stands for, in the slot it expects.
const OP_POLICY_GET: u64 = 13;
const OP_POLICY_SET: u64 = 14;
const OP_GRANT: u64 = 15;
/// Package updates (`update.rs` in metallium-map). UPDATE: install `/data/programs/incoming/ID.map` over the installed version (newer, same signer, not running, no update on
/// trial). ROLLBACK: go back to the version before (not running). VERSION: `[OK, the installed version, 16 bytes]`. UPDATE_INFO: `[OK, bit 0 on trial | bit 1 can roll
/// back | bit 2 data kept aside, 0]`.
const OP_UPDATE: u64 = 46;
const OP_ROLLBACK: u64 = 47;
const OP_VERSION: u64 = 48;
const OP_UPDATE_INFO: u64 = 49;
/// SIDELOAD: install `/data/programs/incoming/ID.map`, a package that is not the system's, brought from outside (`user/src/programs.rs`, `DevPush`). It stays.
const OP_SIDELOAD: u64 = 75;
/// Packages in internal storage (control endpoint; Settings): SCAN `[OK, how many, 0]`; TEXT (`w1` = which, `w0` bits 8..: 0 id, 1 name, 2 version, 3 file name) `[OK, a, b]`;
/// INFO (`w1` = which) `[OK, status | installed << 8 | asks << 16, 0]`, the status being what INSTALL would answer; INSTALL (`w1` = which) `[status, 0, 0]`.
const OP_STORAGE_SCAN: u64 = 76;
const OP_STORAGE_TEXT: u64 = 77;
const OP_STORAGE_INFO: u64 = 78;
const OP_STORAGE_INSTALL: u64 = 79;
const STORAGE: &str = "/data/media";
const MAX_FOUND: usize = 32;
/// (the manager reads a package whole into its 8 MiB heap)
const MAX_STORAGE_PACKAGE: u64 = 4 << 20;
/// Apps on the screen (the window service shows the app in front; see `docs/PROGRAMS.md`, "Apps on the screen"). Control endpoint: HOME sends the app in front to the background
/// (the gesture bar's swipe up), FRONT answers which program is in front (`[OK, id, id]`, `E_STATE` none). Program endpoint: TO_BACK sends the caller's own UI ability to the
/// background (the SDK's answer to back); the launcher's (and the desktop's) APP_AT `w1 = n` the n-th program it can show (`[OK, id, id]`, `E_NOAPP` past the end), APP_NAME its name,
/// APP_LAUNCH starts it, or brings it to the front when it runs.
const OP_HOME: u64 = 50;
const OP_TO_BACK: u64 = 51;
const OP_APP_AT: u64 = 52;
const OP_APP_LAUNCH: u64 = 53;
const OP_APP_NAME: u64 = 54;
/// An app's own icon, 16 bytes a call (the offset in bits 8.. of the first word, the id in the other two); the bytes past its end are zero.
const OP_APP_ICON: u64 = 72;
/// The largest icon file kept (`metallium_window::appicon::MAX_BYTES`).
const MAX_ICON: usize = 1024;
const OP_FRONT: u64 = 55;
/// The launcher's and the desktop's (recents): the `w1`-th running app, the one in front last first: `[OK, task, n]` (`n`: its place in `APP_AT`'s order); `E_NOAPP` past the end.
const OP_RECENT_AT: u64 = 56;
/// The launcher's and the desktop's: end the app `w1, w2` (as `STOP`: it hears `on_destroy`).
const OP_APP_CLOSE: u64 = 57;
/// The launcher removes an app (or, `w0` bit 8, only asks whether it may).
const OP_APP_REMOVE: u64 = 73;
/// The launcher's (and Settings'): how an app wants its tile (its package's `res/widget`): `[OK, size it is held to (0 none | 1 small | 2 medium | 3 wide), its tint
/// (`1 << 24 | RRGGBB`, 0 none)]`.
const OP_APP_WIDGET: u64 = 74;
/// Asking the user (`docs/PROGRAMS.md`, "Asking the user"). Program endpoint: ASK (`w0 = 58 | consent index << 8 | bit 16: ask now`) whether the caller may have one of
/// the asked-for permissions (`metallium_map::ASKED`): `[OK, 1, 0]` yes, `[OK, 0, 0]` the user is being asked (ask again, without bit 16, until it is decided),
/// `E_REFUSED` no (or not declared). Control endpoint (the shell): PROMPT the question waiting for the user (`w1 = 0`: `[OK, id, id]`; `w1 = 1`: `[OK, index, how many
/// wait]`; `E_STATE` none), ANSWER it (`w0 = 60 | index << 8 | allow << 16`, the id), ASK_GET a program's answers (`[OK, 2 bits per index (0 not asked yet, 1 allowed,
/// 2 not allowed once, 3 not allowed) | declared << 16 | asks << 24, 0]`), ASK_SET one (`w0 = 62 | index << 8 | state << 16`, the id: Settings).
const OP_ASK: u64 = 58;
const OP_PROMPT: u64 = 59;
const OP_ANSWER: u64 = 60;
const OP_ASK_GET: u64 = 61;
const OP_ASK_SET: u64 = 62;
/// The file picker and the share chooser (`docs/PROGRAMS.md`, "Picking and sharing files"). Program endpoint: PICK (an app: `w0 = 63`, a photo; `w0 = 63 | 1 << 8`,
/// share the file named by w1, w2 from its own folder) starts the picker (`role = picker`); PICKED (the app, until it is answered: `[OK, name, name]`, the photo
/// copied into its folder, zero words if the user chose nothing; `E_STATE` not yet); PICK_WHAT (the picker: `[OK, mode, 0]`, `w1 = 1`: the app's name; `E_STATE` nothing
/// asked); PICK_DONE (the picker: the photo's name, or for a share the app's id; zero words: nothing); SHARE_AT (the picker: the `w1`th app that takes `share`, `w0 bit 8`:
/// its name).
const OP_PICK: u64 = 63;
const OP_PICKED: u64 = 64;
const OP_PICK_WHAT: u64 = 65;
const OP_PICK_DONE: u64 = 66;
const OP_SHARE_AT: u64 = 67;
/// The intent action a shared file arrives with (its data: the file's name in the receiver's folder).
const SHARE_ACTION: &str = "share";
/// Where the photos are, in the shared media folder.
const PICTURES: &str = "/data/media/Pictures";

/// A file name the picker or an app may name: a plain name in one folder.
fn plain_name(n: &str) -> bool {
    !n.is_empty() && n != "." && n != ".." && !n.contains('/') && !n.contains('\0')
}

/// Copy a file in pieces (photos are megabytes; the manager's heap is small).
fn copy_file(from: &str, to: &str) -> bool {
    use metallium_programs::io::{Read, Write};
    let (Ok(mut a), Ok(mut b)) = (fs::File::open(from), fs::File::create(to)) else { return false };
    let mut buf = alloc::vec![0u8; 32 * 1024];
    loop {
        match a.read(&mut buf) {
            Ok(0) => return true,
            Ok(n) => {
                if b.write_all(&buf[..n]).is_err() {
                    return false;
                }
            }
            Err(_) => return false,
        }
    }
}
const ASK_NONE: u8 = 0;
const ASK_ALLOWED: u8 = 1;
const ASK_DENIED_ONCE: u8 = 2;
const ASK_DENIED: u8 = 3;
/// The asked-for permissions a program gets only when it starts (camera, photos, network, microphone): a change to one restarts a running app.
const ASK_AT_START: u8 = 0b10_1011;

/// Where a program's answers are kept: one byte per asked-for permission (`ASK_*`), in `metallium_map::ASKED`'s order.
fn ask_path(id: &str) -> String {
    format!("/data/programs/{id}.ask")
}

fn answers_of(id: &str) -> [u8; 7] {
    let mut a = [ASK_NONE; 7];
    if let Ok(b) = fs::read(&ask_path(id)) {
        for (k, v) in b.iter().take(7).enumerate() {
            a[k] = *v & 3;
        }
    }
    a
}
/// The window service's call that names the program whose app is in front (`MGR_SET_FRONT`; `w1` = its task, 0 none).
const MGR_SET_FRONT: u64 = 98;

const OK: u64 = 0;
const E_NOAPP: u64 = 1; // not installed (or: INSTALL found no package)
const E_NOABILITY: u64 = 2; // (INSTALL: the package is invalid)
const E_STATE: u64 = 3; // wrong state for that (already running, not running; INSTALL: id differs from the file name)
const E_REFUSED: u64 = 4; // not allowed (INSTALL: the program is running)
const E_FAILED: u64 = 5; // could not be done; w1 has the reason (INSTALL: storage error)
const E_UNSIGNED: u64 = 6; // INSTALL: not signed, and unsigned programs are not allowed
const E_UNTRUSTED: u64 = 8; // INSTALL: signed with a key the system does not trust
const E_BADSIG: u64 = 9; // INSTALL: the signature does not match the package
const E_NOSLOT: u64 = 7; // all 16 board entries are in use
const E_UNAVAIL: u64 = 10; // (service registry) nobody provides that service now
const E_VERSION: u64 = 11; // (service registry) the provider's version is lower than the one asked for; w2 = the provider's (UPDATE: not newer than the installed one)
const E_TOOBIG: u64 = 17; // (storage) the package is larger than the manager reads
/// The administrator has not allowed this account that.
const E_NOTALLOWED: u64 = 18;
/// What can be taken from a child's account (the session service's `LIMIT_*`): the ones this manager enforces.
const LIMIT_STORAGE_INSTALL: u64 = 2;
const LIMIT_USB_INSTALL: u64 = 4;
const LIMIT_UNINSTALL: u64 = 16;
const LIMIT_PERMISSIONS: u64 = 32;
/// Control endpoint: what the administrator has taken from this account -> `[OK, the bits, 0]` (0 for anyone but a child), so that Settings shows only what works.
const OP_LIMITS: u64 = 91;
/// The window service's call that passes a child's apps on to the session service (`MGR_APPS`; `w0` bits 24.. the stage, `w1 w2` an id or a name).
const MGR_APPS: u64 = 99;
const E_SIGNER: u64 = 16; // UPDATE: signed by another key than the installed version
/// How long (ticks, counted only while it runs) an update stays on trial: a crash loop within it rolls the update back by itself.
const PROBATION: u64 = 1000;
/// The most bytes of a program's data that are kept aside for a rollback (a program with more keeps its data across a rollback as it is).
const MAX_SNAPSHOT: usize = 4 << 20;

const CTL: Endpoint = Endpoint(0);
/// The display endpoint (the console's), if the manager was given one: abilities with `permission = display` get a send-only copy.
const DISPLAY: Endpoint = Endpoint(3);
/// An ability's slot for it.
const DISPLAY_SLOT: u8 = 2;
/// A shell client's slot for the control endpoint.
const SHELL_CTL_SLOT: u8 = 3;
/// The manager's own copy of the revoke authority, and the slot a program with `permission = admin` gets it in (right: revoke, `R_REVOKE`).
const ADMIN_SLOT: u8 = 7;
const ADMIN_PROGRAM_SLOT: u8 = 4;
const R_REVOKE: u16 = 1 << 10;
/// Rights on the spawn and factory capabilities (`docs/ABI.md`): start programs, with file access, with network; create endpoints.
const R_SPAWN: u16 = 1 << 12;
const R_SPAWN_FS: u16 = 1 << 13;
const R_EP_CREATE: u16 = 1 << 14;
const R_SPAWN_NET: u16 = 1 << 15;
/// Where a program with `permission = spawn` finds its endpoint factory and spawn capability: the slots `metallium-programs`' `Command` uses.
const FACTORY_PROGRAM_SLOT: u8 = 5;
const SPAWN_PROGRAM_SLOT: u8 = 6;
/// All the permission bits (bit 0 files, 1 network, 2 display, 3 shell, 4 allfiles, 5 admin, 6 spawn, 7 tasks).
const PERMISSION_BITS: u8 = 0xFF;
/// The stored-policy bit that switches a program's background tasks off: nothing of it is scheduled or run while it is set.
const TASKS_BIT: u8 = 0x80;
/// How many task abilities of all programs may run at once (a due one waits for a turn).
const MAX_RUNNING_TASKS: usize = 2;
/// Where the schedules are kept, one a line: `program ability id interval when`, `when` being `u` and the Unix time it is due when the clock was set, else `l` and the seconds it had left.
const SCHED_PATH: &str = "/data/tasks.sched";
/// CAP_GRANT's answer when the destination slot is in use (`E_FULL`).
const E_SLOT_IN_USE: i64 = -3;
// (the manager used to tell the console about programs coming and going; the new display protocol will bring that back)
const FACTORY: u64 = 5;
const SPAWN: u64 = 6;
/// Ticks (10 ms) an ability has to leave after on_destroy was requested.
const GRACE: u64 = 50;
/// More crashes than this in `CRASH_WINDOW` ticks and the manager gives up on the ability.
const MAX_CRASHES: usize = 3;
const CRASH_WINDOW: u64 = 1000;

/// More intents than this waiting for one ability are refused (`E_BUSY`), and one that is not acknowledged within `MAIL_TIMEOUT` ticks is dropped.
const MAX_INBOX: usize = 8;
const MAIL_TIMEOUT: u64 = 500;
/// How many callers may have a message half built at once.
const MAX_DRAFTS: usize = 16;

/// An intent on its way to an ability.
struct Pending {
    action: String,
    data: String,
    from: String,
    extras: (u64, u64),
    foreground: bool,
}

/// A notification the manager keeps.
struct Notif {
    app: String,
    id: u32,
    prio: u8,
    ongoing: bool,
    title: String,
    text: String,
    time: u64,
    seq: u32,
    tap: Option<(String, String)>,
}

const BLOCKED_PATH: &str = "/data/notifications.blocked";

/// The user's languages (`l10n.rs`): comma-separated locale tags, most wanted first. `en` when the file is missing or not valid.
const LOCALE_PATH: &str = "/data/locale";

/// The resource bundle of a program that runs (`resources.rs`): one shared, read-only object for all its instances, freed when the last one ends.
struct Bundle {
    program: String,
    slot: u64,
    base: *mut u8,
    len: usize,
}

/// A scheduled run of a task ability (`tasks.rs`).
struct Sched {
    program: String,
    ability: usize,
    id: u8,
    /// When it is due (ticks) and the interval (seconds, 0: once).
    due: u64,
    every: u64,
    runs: u32,
    /// What became of the last run (`LAST_`).
    last: u8,
}

struct Inst {
    program: String,
    ability: usize,
    entry: usize,
    child: Option<Child>,
    state: u32,
    restarts: u32,
    crashes: Vec<u64>,
    last_exit: u64,
    kill_at: u64,
    restart_at: Option<u64>,
    saved: Option<(u64, u64)>,
    /// The kernel holds its threads back (`FREEZE`): set when it was suspended and said so.
    frozen: bool,
    /// Its pages were pushed out while it was frozen (they come back when it touches them again).
    reclaimed: bool,
    /// Intents waiting for the mailbox (the one in the mailbox is not here), whether the mailbox holds one the ability has not acknowledged, since when, and the counter the board shows.
    inbox: Vec<Pending>,
    mail_busy: bool,
    mail_at: u64,
    mail_n: u32,
    /// Permissions the program was started without (bit 0 files, 1 network, 2 display, 3 shell, 4 allfiles, 5 admin, 6 spawn, 7 tasks): a launch can only narrow what the manifest declares.
    off: u8,
    /// A task ability's run: the schedule's id and the tick its time is up.
    task: Option<(u8, u64)>,
    /// Started again as soon as it has stopped (an asked-for permission it gets only at its start changed).
    relaunch: bool,
    /// The relaunch is for an app that was not in front: it starts again in the background (Settings stays on the screen).
    relaunch_bg: bool,
    /// The run was stopped because its time was up.
    timed_out: bool,
}

/// A registered service: the provider's endpoint, as a capability in the manager's own table (send and grant, never receive).
struct Svc {
    name: String,
    version: u32,
    slot: u64,
    provider: u64,
}

/// A package file in internal storage.
struct Found {
    path: String,
    file: String,
    id: String,
    name: String,
    version: String,
    /// What it asks for (bits in `metallium_programs::ctl::ASKS`' order).
    asks: u64,
    status: u64,
    installed: bool,
    stamp: (usize, u32),
}

/// What tells that a file was changed since it was shown: its length and a checksum of it.
fn stamp(bytes: &[u8]) -> (usize, u32) {
    (bytes.len(), bytes.iter().fold(0x811C_9DC5, |h, &b| (h ^ b as u32).wrapping_mul(0x0100_0193)))
}

struct Mgr {
    /// A child's account: the blocked bits and the apps it may not start, as the session service gave them at the login. `None`: not a child's.
    child: Option<(u64, Vec<String>)>,
    board_slot: u64,
    board: *mut u8,
    program_ep: Endpoint,
    services: Vec<Svc>,
    /// Messages being built (`msg.rs`): the calling task, and what its parts have put together so far.
    drafts: Vec<(u64, Draft)>,
    /// The clipboard and the contacts (`metallium_programs::shared`).
    shared: shared::Shared,
    /// The apps' live tiles.
    tiles: tile::Tiles,
    /// Desktop-role programs the compositor has not accepted yet: their task, and when to ask again.
    role_wait: Vec<(u32, u64, u64)>,
    /// The notifications, the page the shade reads them from (and the slot to give it away from), how many were ever posted, and the programs the user has switched off.
    notifs: Vec<Notif>,
    nboard: *mut u8,
    nboard_slot: u64,
    nposted: u32,
    blocked: Vec<String>,
    /// The questions waiting for the user (program id, consent index), the first one shown by the shell.
    prompts: Vec<(String, u8)>,
    /// What the picker is asked: the app that asked, and for a share the file's name in its folder.
    pick: Option<(String, Option<String>)>,
    /// Photos picked and not yet collected: (app, name; empty when the user chose nothing).
    picked: Vec<(String, String)>,
    programs: Vec<Program>,
    /// What the last look through internal storage found.
    found: Vec<Found>,
    insts: Vec<Inst>,
    /// The background tasks' schedules, and the schedule id the next start of a task ability is for.
    scheds: Vec<Sched>,
    next_task: Option<u8>,
    /// The user's languages, the sequence number every bundle's header carries for them, and the bundles of the programs that run.
    locales: String,
    lseq: u32,
    bundles: Vec<Bundle>,
    /// Updates on trial: the program, how long it has run since the update, and when that was last counted.
    trials: Vec<(String, u64, u64)>,
    /// The app in front (program, ability): the one UI ability of a program with windows that is in the foreground. The window service shows it.
    front: Option<(String, usize)>,
    /// The apps that came in front, the last first (recents' order; ones that ended are skipped when it is read).
    recent: Vec<String>,
    keys: Vec<TrustedKey>,
    policy: Policy,
}

/// `res/widget`'s text (lines `size small | medium | wide` and `tint RRGGBB`; `#` starts a comment) as `OP_APP_WIDGET` says it. A line that does not read is left out.
fn widget_file(text: &[u8]) -> (u8, u32) {
    let (mut size, mut tint) = (0, 0);
    for line in text.split(|&c| c == b'\n') {
        let mut words = line.split(|&c| c == b'#').next().unwrap_or(&[]).split(u8::is_ascii_whitespace).filter(|w| !w.is_empty());
        match (words.next(), words.next()) {
            (Some(b"size"), Some(b"small")) => size = 1,
            (Some(b"size"), Some(b"medium")) => size = 2,
            (Some(b"size"), Some(b"wide")) => size = 3,
            (Some(b"tint"), Some(hex)) if hex.len() == 6 => {
                if let Some(c) = core::str::from_utf8(hex).ok().and_then(|h| u32::from_str_radix(h, 16).ok()) {
                    tint = 1 << 24 | c;
                }
            }
            _ => {}
        }
    }
    (size, tint)
}

#[derive(Clone)]
struct Program {
    /// The package's `res/icon` (the text of the app's own icon, `OP_APP_ICON`), empty if it has none.
    icon: Vec<u8>,
    /// The tile size the app's widget is fixed to and the tile's tint (`res/widget`, as `OP_APP_WIDGET` says them; 0 none).
    widget: (u8, u32),
    m: Manifest,
    /// The name of the trusted key that signed it (None: an unsigned program, allowed in developer mode).
    signer: Option<String>,
}

fn trust_status(e: TrustError) -> u64 {
    match e {
        TrustError::Unsigned => E_UNSIGNED,
        TrustError::UnknownKey => E_UNTRUSTED,
        TrustError::BadSignature => E_BADSIG,
        TrustError::UnsignedTooLarge => E_UNSIGNED,
    }
}

fn id_of(w1: u64, w2: u64) -> String {
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&w1.to_le_bytes());
    b[8..].copy_from_slice(&w2.to_le_bytes());
    let n = b.iter().position(|&c| c == 0).unwrap_or(16);
    String::from_utf8_lossy(&b[..n]).into_owned()
}

fn unpack_name(a: u64, b: u64) -> String {
    let mut v = [0u8; 16];
    v[..8].copy_from_slice(&a.to_le_bytes());
    v[8..].copy_from_slice(&b.to_le_bytes());
    let n = v.iter().position(|&c| c == 0).unwrap_or(16);
    String::from_utf8_lossy(&v[..n]).into_owned()
}

fn pack(id: &str) -> (u64, u64) {
    let mut b = [0u8; 16];
    let n = id.len().min(16);
    b[..n].copy_from_slice(&id.as_bytes()[..n]);
    (u64::from_le_bytes(b[..8].try_into().unwrap()), u64::from_le_bytes(b[8..].try_into().unwrap()))
}

/// Where a system program's package is (the read-only system image).
fn sys_path(id: &str) -> String {
    format!("/system/usr/programs/{id}.map")
}

/// The note that says "the package of this program is the one in the system image": installing a system program writes this, not a copy of the package
/// (a package can be several MiB, more than the data disk of a small machine has room for, and the system image cannot be changed under it).
fn link_path(id: &str) -> String {
    format!("/data/programs/{id}.sys")
}

/// The package of an installed program: the copy in /data/programs, or the system image's own when the program was installed by a link.
/// The package of the toolkit image, and where it goes in a program's image window (`metallium_window::paint::OFFSET`: the two must agree).
const UIKIT: &str = "uikit";
const UIKIT_OFFSET: usize = 7 << 20;

fn read_package(id: &str) -> Result<Vec<u8>, u64> {
    match fs::read(&pkg_path(id)) {
        Ok(b) => Ok(b),
        Err(_) if fs::metadata(&link_path(id)).is_ok() => fs::read(&sys_path(id)).map_err(|_| E_NOAPP),
        Err(_) => Err(E_NOAPP),
    }
}

fn pkg_path(id: &str) -> String {
    format!("/data/programs/{id}.map")
}

/// The other files of an update (`metallium_map::update`): `ID.new`, `ID.old`, `ID.bad`, `ID.trial`, `ID.rb`, and the data kept aside, `ID.data/`.
fn upd_path(id: &str, ext: &str) -> String {
    format!("/data/programs/{id}.{ext}")
}

fn incoming_path(id: &str) -> String {
    format!("/data/programs/incoming/{id}.map")
}

/// The version a package file says it is (`Some("")` for a file that is there but not a valid package).
fn version_of(path: &str) -> Option<String> {
    let b = fs::read(path).ok()?;
    Some(Package::parse(&b).map(|p| p.manifest.version).unwrap_or_default())
}

/// Copy a directory tree (a few levels), at most `budget` bytes in all: false (and a partial copy) when it does not fit or fails.
fn copy_tree(from: &str, to: &str, depth: u32, budget: &mut usize) -> bool {
    if fs::create_dir(to).is_err() && fs::metadata(to).is_err() {
        return false;
    }
    if fs::metadata(from).is_err() {
        return true; // (nothing there: an empty copy)
    }
    let Ok(list) = fs::read_dir(from) else { return false };
    for e in list {
        let name = e.name.trim_end_matches('/');
        let (a, b) = (format!("{from}/{name}"), format!("{to}/{name}"));
        if e.is_dir {
            if depth == 0 || !copy_tree(&a, &b, depth - 1, budget) {
                return false;
            }
        } else {
            let Ok(d) = fs::read(&a) else { return false };
            if d.len() > *budget || fs::write(&b, &d).is_err() {
                return false;
            }
            *budget -= d.len();
        }
    }
    true
}

/// Whether the system image installs this program by default (`/system/etc/program-defaults`).
fn is_default(id: &str) -> bool {
    fs::read_to_string("/system/etc/program-defaults").is_ok_and(|t| t.lines().any(|l| l.split('#').next().unwrap_or("").split_whitespace().next() == Some(id)))
}

/// Where a program's stored policy is kept: one byte of permission bits the user has taken away (bit 0 files, 1 network, 2 display, 3 shell, 4 allfiles, 5 admin, 6 spawn), and optionally a second byte (bit 0: the camera).
fn policy_path(id: &str) -> String {
    format!("/data/programs/{id}.pol")
}

/// The permissions the user has taken away from a program for good (none if nothing is stored or the file is damaged).
fn policy_of(id: &str) -> u8 {
    match fs::read(&policy_path(id)) {
        Ok(b) if (b.len() == 1 || b.len() == 2) && b[0] & !PERMISSION_BITS == 0 => b[0],
        _ => 0,
    }
}

/// Whether the user has taken the camera away from a program (the second byte of its stored policy).
fn camera_off_of(id: &str) -> bool {
    matches!(fs::read(&policy_path(id)), Ok(b) if b.len() == 2 && b[1] & 1 != 0)
}

/// The rights of the spawn capability a program with `permission = spawn` gets: start programs, with file access only if the program sees
/// the whole file system, with network only if it has network.
fn spawn_rights(allfiles: bool, network: bool) -> u16 {
    R_SPAWN | if allfiles { R_SPAWN_FS } else { 0 } | if network { R_SPAWN_NET } else { 0 }
}

/// The directory that is `/data` for the program with this id.
fn data_dir(id: &str) -> String {
    format!("/data/programdata/{id}")
}

/// Delete a directory and what is in it (a few levels: a program's directory is small).
fn remove_tree(path: &str, depth: u32) {
    if let Ok(list) = fs::read_dir(path) {
        for e in list {
            let child = format!("{path}/{}", e.name.trim_end_matches('/'));
            if e.is_dir && depth > 0 {
                remove_tree(&child, depth - 1);
            } else {
                let _ = fs::remove_file(&child);
            }
        }
    }
    let _ = fs::remove_dir(path);
}

impl Mgr {
    fn word(&self, entry: usize, off: usize) -> &AtomicU32 {
        // SAFETY: the board is one mapped, writable page of ENTRIES entries; `entry` < ENTRIES.
        unsafe { &*(self.board.add(entry * ENTRY + off) as *const AtomicU32) }
    }

    fn set_state(&self, entry: usize, st: u32) {
        self.word(entry, O_STATE).store(st, Ordering::Release);
        let seq = self.word(entry, O_SEQ);
        seq.fetch_add(1, Ordering::Release);
        thread::wake_word(seq, 8);
    }

    fn program(&self, id: &str) -> Option<&Manifest> {
        self.programs.iter().find(|a| a.m.id == id).map(|a| &a.m)
    }

    fn inst(&self, id: &str, ability: usize) -> Option<usize> {
        self.insts.iter().position(|i| i.program == id && i.ability == ability)
    }

    fn running(&self, i: &Inst) -> bool {
        i.child.is_some() || i.restart_at.is_some()
    }

    /// Check a package (structure, then trust) and register the program. The package must be what `id` says.
    fn admit(&mut self, bytes: &[u8], id: &str) -> Result<(), u64> {
        let pkg = Package::parse(bytes).map_err(|_| E_NOABILITY)?;
        if pkg.manifest.id != id {
            return Err(E_STATE);
        }
        let signer = match metallium_map::check(&pkg, &self.keys, &self.policy) {
            Ok(Trust::Signed(name)) => Some(name),
            Ok(Trust::Unsigned) => None,
            Err(e) => return Err(trust_status(e)),
        };
        let icon = pkg.file("res/icon").filter(|d| d.len() <= MAX_ICON && !d.contains(&0)).map_or_else(Vec::new, |d| d.to_vec());
        let widget = pkg.file("res/widget").map_or((0, 0), widget_file);
        let a = Program { m: pkg.manifest.clone(), signer, icon, widget };
        match self.programs.iter().position(|x| x.m.id == id) {
            Some(i) => self.programs[i] = a,
            None => self.programs.push(a),
        }
        Ok(())
    }

    /// Register the program whose package is in /data/programs.
    fn load(&mut self, id: &str) -> Result<(), u64> {
        let bytes = read_package(id)?;
        self.admit(&bytes, id)
    }

    fn install(&mut self, id: &str) -> u64 {
        if self.insts.iter().any(|i| i.program == id && self.running(i)) {
            return E_REFUSED;
        }
        let Ok(bytes) = fs::read(&sys_path(id)) else { return E_NOAPP };
        let before = self.programs.iter().find(|a| a.m.id == id).cloned();
        if let Err(e) = self.admit(&bytes, id) {
            return e;
        }
        let _ = fs::create_dir("/data/programs");
        let _ = fs::remove_file(&format!("/data/programs/{id}.gone"));
        // (a note, not a copy: the package stays where it is, in the system image)
        let stale = fs::metadata(&pkg_path(id)).is_ok();
        if fs::write(&link_path(id), b"system").is_err() {
            // not stored: forget it again (or put back what was there)
            self.programs.retain(|a| a.m.id != id);
            if let Some(p) = before {
                self.programs.push(p);
            }
            return E_FAILED;
        }
        if stale {
            let _ = fs::remove_file(&pkg_path(id)); // (an older installed copy: the system's package is the one now)
        }
        OK
    }

    /// Install an app from `/data/programs/incoming/ID.map`: one the system does not come with, signed as any package must be, and claiming none of the system's roles (it could not
    /// be removed again). Over an installed copy only from the same signer, and not while it runs. It is a copy in the user's `/data/programs`, so it stays over restarts.
    fn sideload(&mut self, id: &str) -> u64 {
        if self.limited(LIMIT_USB_INSTALL) {
            let _ = fs::remove_file(&incoming_path(id));
            return E_NOTALLOWED;
        }
        if fs::metadata(&sys_path(id)).is_ok() {
            return E_REFUSED;
        }
        if self.insts.iter().any(|i| i.program == id && self.running(i)) {
            return E_STATE;
        }
        let Ok(bytes) = fs::read(&incoming_path(id)) else { return E_NOAPP };
        let _ = fs::remove_file(&incoming_path(id));
        self.place(id, &bytes)
    }

    /// Whether these bytes may be installed as `id` by the user (from the debugging port or from internal storage): the checks of `sideload`, nothing written.
    fn vet(&self, id: &str, bytes: &[u8]) -> Result<(), u64> {
        let pkg = Package::parse(bytes).map_err(|_| E_NOABILITY)?;
        let m = &pkg.manifest;
        if m.id != id {
            return Err(E_NOABILITY);
        }
        if fs::metadata(&sys_path(id)).is_ok() || m.shell || m.settings || m.picker || m.admin || m.launcher || m.desktop || m.allfiles {
            return Err(E_REFUSED);
        }
        if self.insts.iter().any(|i| i.program == id && self.running(i)) {
            return Err(E_STATE);
        }
        let signer = match metallium_map::check(&pkg, &self.keys, &self.policy) {
            Ok(Trust::Signed(name)) => Some(name),
            Ok(Trust::Unsigned) => None,
            Err(e) => return Err(trust_status(e)),
        };
        let installed = self.programs.iter().find(|p| p.m.id == id).map(|p| p.signer.clone());
        if installed.is_some_and(|old| old.is_some() && old != signer) {
            return Err(E_SIGNER);
        }
        Ok(())
    }

    /// Install checked bytes as a copy in the user's `/data/programs`.
    fn place(&mut self, id: &str, bytes: &[u8]) -> u64 {
        if let Err(e) = self.vet(id, bytes) {
            return e;
        }
        let _ = fs::create_dir("/data/programs");
        if fs::write(&pkg_path(id), bytes).is_err() {
            return E_FAILED;
        }
        let _ = fs::remove_file(&format!("/data/programs/{id}.gone"));
        match self.admit(bytes, id) {
            Ok(()) => OK,
            Err(e) => e,
        }
    }

    /// Look for packages in the user's internal storage (the media folder and the folders in it) and remember what was found, for `STORAGE_TEXT`, `_INFO` and `_INSTALL`.
    fn storage_scan(&mut self) -> u64 {
        self.found.clear();
        let mut files = Vec::new();
        let mut folders = Vec::new();
        for e in fs::read_dir(STORAGE).unwrap_or_default() {
            let path = format!("{STORAGE}/{}", e.name);
            if e.is_dir {
                folders.push(path);
            } else {
                files.push((path, e.name));
            }
        }
        for dir in folders {
            for e in fs::read_dir(&dir).unwrap_or_default() {
                if !e.is_dir {
                    files.push((format!("{dir}/{}", e.name), e.name));
                }
            }
        }
        for (path, file) in files {
            if self.found.len() >= MAX_FOUND || !file.ends_with(".map") {
                continue;
            }
            let mut f = Found { path, file, id: String::new(), name: String::new(), version: String::new(), asks: 0, status: E_NOABILITY, installed: false, stamp: (0, 0) };
            match fs::metadata(&f.path) {
                Ok(md) if md.len > MAX_STORAGE_PACKAGE => f.status = E_TOOBIG,
                Ok(_) => {
                    if let Ok(bytes) = fs::read(&f.path) {
                        if let Ok(pkg) = Package::parse(&bytes) {
                            let m = &pkg.manifest;
                            (f.id, f.name, f.version) = (m.id.clone(), m.name.clone(), m.version.clone());
                            f.asks = [m.files, m.network, m.spawn, m.tasks, m.camera, m.media, m.notifications, m.microphone, m.location, m.contacts].iter().enumerate().fold(0, |b, (k, on)| b | (*on as u64) << k);
                            f.installed = self.programs.iter().any(|p| p.m.id == m.id);
                            f.stamp = stamp(&bytes);
                            f.status = if self.limited(LIMIT_STORAGE_INSTALL) { E_NOTALLOWED } else { self.vet(&f.id, &bytes).err().unwrap_or(OK) };
                        }
                    }
                }
                Err(_) => {}
            }
            self.found.push(f);
        }
        self.found.len() as u64
    }

    /// Install what the last scan found at `n`, if the file is still the one that was shown.
    fn storage_install(&mut self, n: usize) -> u64 {
        if self.limited(LIMIT_STORAGE_INSTALL) {
            return E_NOTALLOWED;
        }
        let Some((path, id, seen)) = self.found.get(n).map(|f| (f.path.clone(), f.id.clone(), f.stamp)) else { return E_NOAPP };
        if fs::metadata(&path).map_or(true, |md| md.len > MAX_STORAGE_PACKAGE) {
            return E_NOAPP;
        }
        let Ok(bytes) = fs::read(&path) else { return E_NOAPP };
        if stamp(&bytes) != seen {
            return E_NOAPP;
        }
        self.place(&id, &bytes)
    }

    /// Whether `id` is the user's to remove. (The system's own programs are not: without the shell, the home screen, Settings or the picker there would be no way back.)
    /// Whether the administrator has taken `limit` from this account.
    fn limited(&self, limit: u64) -> bool {
        self.child.as_ref().is_some_and(|c| c.0 & limit != 0)
    }

    fn app_blocked(&self, id: &str) -> bool {
        self.child.as_ref().is_some_and(|c| c.1.iter().any(|a| a == id))
    }

    /// An app the launcher shows (before what the administrator blocks).
    fn listed(m: &Manifest) -> bool {
        Self::app_ability(m).is_some() && !m.picker
    }

    /// A child's apps that the administrator may switch off, as `id` and name: those the launcher lists, without the system's own.
    fn switchable(&self) -> Vec<(String, String)> {
        self.programs.iter().map(|p| &p.m).filter(|m| Self::listed(m) && !(m.shell || m.settings || m.launcher || m.desktop || m.admin)).map(|m| (m.id.clone(), m.name.clone())).collect()
    }

    /// Tell the session service a child's apps, through the window service. `false`: not told (no display endpoint yet, say).
    fn tell_apps(apps: &[(String, String)]) -> bool {
        let send = |stage: u64, a: u64, b: u64| matches!(DISPLAY.call([MGR_APPS | stage << 24, a, b]), Ok(r) if r[0] == 0);
        let text = |stage: u64, t: &str| {
            let (a, b) = pack(t);
            send(stage, a, b)
        };
        send(0, 0, 0) && apps.iter().all(|(id, name)| text(1, id) && text(2, name)) && send(3, 0, 0)
    }

    fn removable(&self, id: &str) -> u64 {
        if self.limited(LIMIT_UNINSTALL) {
            return E_NOTALLOWED;
        }
        match self.program(id) {
            None => E_NOAPP,
            Some(m) if m.shell || m.settings || m.picker || m.admin || m.launcher || m.desktop => E_REFUSED,
            Some(_) => OK,
        }
    }

    fn uninstall(&mut self, id: &str) -> u64 {
        let st = self.removable(id);
        if st != OK {
            return st;
        }
        if self.insts.iter().any(|i| i.program == id && self.running(i)) {
            return E_REFUSED;
        }
        let (copy, link) = (fs::remove_file(&pkg_path(id)), fs::remove_file(&link_path(id)));
        if copy.is_err() && link.is_err() {
            return E_FAILED;
        }
        remove_tree(&data_dir(id), 3); // (an uninstalled program takes its data with it, and its stored policy)
        for ext in ["new", "old", "bad", "trial", "rb"] {
            let _ = fs::remove_file(&upd_path(id, ext));
        }
        remove_tree(&upd_path(id, "data"), 3);
        self.trials.retain(|t| t.0 != id);
        let _ = fs::remove_file(&policy_path(id));
        self.tiles.forget(id);
        if is_default(id) {
            let _ = fs::write(&format!("/data/programs/{id}.gone"), b"uninstalled"); // (a default program the user removed stays removed)
        }
        self.programs.retain(|a| a.m.id != id);
        self.insts.retain(|i| i.program != id);
        if self.scheds.iter().any(|s| s.program == id) {
            self.scheds.retain(|s| s.program != id);
            self.sched_save();
        }
        self.drop_notifs(id, false);
        if self.blocked.iter().any(|b| b == id) {
            self.blocked.retain(|b| b != id);
            let _ = fs::write(BLOCKED_PATH, self.blocked.join("\n").as_bytes());
        }
        OK
    }

    /// The toolkit image out of its package (checked as any program's is), if it is installed.
    fn toolkit_image(&self) -> Option<Vec<u8>> {
        let bytes = read_package(UIKIT).ok()?;
        let pkg = Package::parse(&bytes).ok()?;
        metallium_map::check(&pkg, &self.keys, &self.policy).ok()?;
        let entry = &pkg.manifest.abilities.first()?.entry;
        pkg.file(entry).map(|f| f.to_vec())
    }

    /// Start the instance's child with the rights its manifest asks for and nothing else.
    fn launch(&mut self, ix: usize) -> Result<(), u64> {
        let (id, ab) = (self.insts[ix].program.clone(), self.insts[ix].ability);
        self.recover(&id); // (an update or rollback that was cut short is finished first: the package below is a whole version)
        let mut bytes = read_package(&id).map_err(|_| E_FAILED)?;
        let pkg = Package::parse(&bytes).map_err(|_| E_FAILED)?;
        // (the file lives on a writable partition: look at it again before running it)
        if metallium_map::check(&pkg, &self.keys, &self.policy).is_err() {
            println!("[progmgr] {id}: the package on disk no longer passes the trust check, not starting it");
            return Err(E_FAILED);
        }
        let m = pkg.manifest.clone();
        let a = m.abilities.get(ab).ok_or(E_NOABILITY)?;
        // what the manifest declares, less what this start gave up
        // (the user's stored policy joins what this start gave up)
        let off = (self.insts[ix].off | policy_of(&id)) & PERMISSION_BITS;
        self.insts[ix].off = off;
        let (files, network, display, shell, allfiles, admin) = ((m.files || m.media) && off & 1 == 0, m.network && off & 2 == 0, m.display && off & 4 == 0, m.shell && off & 8 == 0, m.allfiles && off & 16 == 0, m.admin && off & 32 == 0);
        // (the permissions the user is asked for: only those allowed; photos not allowed is the program's own folder instead of the shared one)
        let answers = answers_of(&id);
        let asked_ok = |k: usize| !Self::asks(&m) || answers[k] == ASK_ALLOWED;
        let network = network && asked_ok(3);
        let media = m.media && asked_ok(1);
        let spawn = m.spawn && off & 64 == 0;
        if (m.desktop || m.launcher || m.lockscreen || m.settings) && display && DISPLAY.call([0, 0, 0]).is_err() {
            // (the session's console has not given the manager the display endpoint yet: the caller asks again. Asked before anything below makes a capability:
            // a new one goes into the first free slot, which can be the display's (3), and a resource bundle is kept, so the console's grant would find the slot full
            // and the session would have no desktop)
            return Err(E_FAILED);
        }
        // the program's image is cut out of the package where it lies (a package can be several MiB: no second copy, the manager's heap is not that big)
        let (start, len) = {
            let f = pkg.file(&a.entry).ok_or(E_FAILED)?;
            (f.as_ptr() as usize - bytes.as_ptr() as usize, f.len())
        };
        let bundle = self.bundle_for(&id, &pkg);
        drop(pkg);
        bytes.truncate(start + len);
        bytes.drain(..start);
        let elf = bytes;
        let entry = self.insts[ix].entry;
        let saved = self.insts[ix].saved;
        // the board entry first: the child reads it as soon as it runs
        // SAFETY: the saved words sit at fixed offsets of the entry inside the mapped page.
        unsafe {
            *(self.board.add(entry * ENTRY + O_SAVED0) as *mut u64) = saved.map_or(0, |s| s.0);
            *(self.board.add(entry * ENTRY + O_SAVED1) as *mut u64) = saved.map_or(0, |s| s.1);
        }
        self.word(entry, O_RESTORED).store(saved.is_some() as u32, Ordering::Release);
        // a new instance starts with an empty mailbox: the counter is 0 and nothing is waiting for an acknowledgement
        self.word(entry, O_INTENT).store(0, Ordering::Release);
        self.insts[ix].mail_n = 0;
        self.insts[ix].mail_busy = false;
        let st = if self.insts[ix].state == ST_BACKGROUND { ST_BACKGROUND } else if a.kind == Kind::Ui { ST_FOREGROUND } else { ST_CREATED };
        self.set_state(entry, st);
        self.insts[ix].state = st;
        let mut cmd = Command::new(&a.name);
        if files && !allfiles {
            // the program's own directory is all of /data to it: made now, entered before the program runs its first instruction
            let _ = fs::create_dir("/data/programdata");
            // (`permission = media`: the user's shared media folder instead, the same for every program that has it)
            let dir = if media { String::from("/data/media") } else { data_dir(&id) };
            let _ = fs::create_dir(&dir);
            cmd.scope(&dir);
            if m.quota != 0 {
                cmd.quota(m.quota as u64);
            }
        }
        cmd.arg(&id);
        cmd.env("MAP_VERSION", &m.version); // (`ctx.identity().version`)
        // a task ability is told which schedule started it, and always runs in the background class, whatever the manifest asks for its other abilities
        let class = if a.kind == Kind::Task { Class::Background } else { m.class };
        if let Some((tid, _)) = self.insts[ix].task {
            cmd.arg(&format!("{tid}"));
        }
        // (a program with windows gets the toolkit image, when there is one: it draws the controls, so a new look needs no program built again)
        if display && id != UIKIT {
            if let Some(kit) = self.toolkit_image() {
                cmd.library(kit, UIKIT_OFFSET).env("UIKIT", "1");
            }
        }
        cmd.image(elf).numeric_arg(entry as u64).heap_pages(m.heap_pages).class(class.number()).threads(m.threads).files(files || allfiles).network(network).camera(m.camera && !camera_off_of(&id) && asked_ok(0)).audio(true).audio_ctl(m.desktop || m.settings).audio_mic(m.microphone && answers[5] == ASK_ALLOWED);
        if spawn {
            // a program that starts programs (a terminal): an endpoint factory for its children's consoles, and a spawn capability that never
            // gives a child more than the program has. File access for children only with `allfiles`: a child's file session is a new one, not
            // confined to the program's directory, so a confined program must not hand one out. Network only with `network`. No grant right:
            // the children cannot start programs of their own. The pages it may hand down come out of the manager's budget.
            cmd.give(FACTORY as u8, FACTORY_PROGRAM_SLOT, R_EP_CREATE).give(SPAWN as u8, SPAWN_PROGRAM_SLOT, spawn_rights(allfiles, network)).budget_pages(m.spawn_pages);
        }
        if !spawn && !m.provides.is_empty() {
            // a provider makes the endpoint of its service itself (the creator ends it by leaving): the factory, and nothing else of what `permission = spawn` brings
            cmd.give(FACTORY as u8, FACTORY_PROGRAM_SLOT, R_EP_CREATE);
        }
        cmd.give(self.board_slot as u8, BOARD_SLOT as u8, 8 /* map, not write */).give(self.program_ep.0 as u8, PROGRAM_EP_SLOT as u8, 1 /* send */);
        if let Some(b) = bundle {
            cmd.give(b as u8, RES_SLOT as u8, 8 /* map, not write */); // (its resources and the user's languages: in place before its first instruction)
        }
        if display {
            cmd.give(DISPLAY.0 as u8, DISPLAY_SLOT, 1 /* send */);
        }
        if shell {
            // a shell client (the taskbar) may start and stop programs like the terminal does: it gets a send-only copy of the control endpoint
            cmd.give(CTL.0 as u8, SHELL_CTL_SLOT, 1 /* send */);
            if !admin && self.ensure_nboard() {
                cmd.give(self.nboard_slot as u8, NOTIF_SLOT as u8, 8 /* map, not write */); // (the notification board, to read: slot 4 is the administrator's)
            }
        }
        if admin {
            // the revoke authority (the console session gave the manager a copy, in slot 7): the task manager's slot 4, without the right to pass it on
            cmd.give(ADMIN_SLOT, ADMIN_PROGRAM_SLOT, R_REVOKE);
        }
        match cmd.spawn() {
            Ok(c) => {
                println!("[progmgr] {id}/{} started as task {}", a.name, c.id());
                if (m.desktop && shell) || ((m.launcher || m.lockscreen || m.settings) && display) {
                    // the compositor gives the desktop role (taskbar, Start menu, the shell requests), the launcher role (the home screen) or the Settings role only on the manager's word
                    let role: u64 = if m.desktop { 1 } else if m.launcher { 2 } else if m.lockscreen { 3 } else { 4 };
                    let r = DISPLAY.call([97 | role << 24 /* MGR_SET_ROLE: 1 desktop, 2 launcher, 3 lock screen, 4 Settings */, c.id() as u64, 0]);
                    let given = matches!(r, Ok(x) if x[0] == 0);
                    println!("[progmgr] {id}: {} role {}", ["", "desktop", "launcher", "lockscreen", "settings"][role as usize], if given { "given" } else { "refused (no desktop is running the screen yet): asking again until it is" });
                    if !given {
                        // (a desktop that starts with the session is up a moment after its first program: the manager keeps asking, every half second, while that program lives)
                        self.role_wait.push((c.id() as u32, ticks() + 50, role));
                    }
                }
                self.insts[ix].child = Some(c);
                if st == ST_FOREGROUND {
                    self.came_forward(ix); // (an app that starts in the foreground is in front)
                }
                Ok(())
            }
            Err(e) => {
                println!("[progmgr] {id}/{} did not start: {e:?}", a.name);
                Err(E_FAILED)
            }
        }
    }

    /// Start an ability by asking for it (the shell, an intent, a notification): a task ability only runs through `run_task`, which keeps its time limit.
    fn start(&mut self, id: &str, ab: usize, off: u8) -> [u64; 3] {
        if self.program(id).and_then(|m| m.abilities.get(ab)).is_some_and(|a| a.kind == Kind::Task) {
            return [E_REFUSED, 0, 0];
        }
        self.start_any(id, ab, off)
    }

    fn start_any(&mut self, id: &str, ab: usize, off: u8) -> [u64; 3] {
        if self.app_blocked(id) {
            return [E_NOTALLOWED, 0, 0];
        }
        let Some(m) = self.program(id) else { return [E_NOAPP, 0, 0] };
        if ab >= m.abilities.len() {
            return [E_NOABILITY, 0, 0];
        }
        let ix = match self.inst(id, ab) {
            Some(ix) => {
                if self.running(&self.insts[ix]) {
                    return [E_STATE, 0, 0];
                }
                self.insts[ix].restarts = 0;
                self.insts[ix].crashes.clear();
                ix
            }
            None => {
                // (a free board entry; if all are taken, a program that is stopped for good gives its up: only running or restarting ones need theirs)
                let free = (0..ENTRIES).find(|e| !self.insts.iter().any(|i| i.entry == *e));
                let entry = match free {
                    Some(e) => e,
                    None => {
                        let Some(old) = self.insts.iter().position(|i| i.child.is_none() && i.restart_at.is_none() && i.state == ST_STOPPED) else { return [E_NOSLOT, 0, 0] };
                        let e = self.insts[old].entry;
                        self.insts.remove(old);
                        e
                    }
                };
                self.insts.push(Inst { program: id.into(), ability: ab, entry, child: None, state: ST_STOPPED, restarts: 0, crashes: Vec::new(), last_exit: u64::MAX, kill_at: 0, restart_at: None, saved: None, frozen: false, reclaimed: false, inbox: Vec::new(), mail_busy: false, mail_at: 0, mail_n: 0, off: 0, task: None, timed_out: false, relaunch: false, relaunch_bg: false });
                self.insts.len() - 1
            }
        };
        self.insts[ix].saved = None;
        self.insts[ix].state = ST_STOPPED;
        self.insts[ix].off = off & PERMISSION_BITS;
        self.insts[ix].task = self.next_task.take().map(|t| (t, u64::MAX));
        self.insts[ix].timed_out = false;
        match self.launch(ix) {
            Ok(()) => [OK, self.insts[ix].entry as u64, self.insts[ix].child.as_ref().map_or(0, |c| c.id() as u64)],
            Err(e) => {
                self.set_state(self.insts[ix].entry, ST_STOPPED);
                self.insts[ix].state = ST_STOPPED;
                [e, 0, 0]
            }
        }
    }

    fn stop(&mut self, id: &str, ab: usize, now: u64) -> u64 {
        let Some(ix) = self.inst(id, ab) else { return if self.program(id).is_some() { E_STATE } else { E_NOAPP } };
        let entry = self.insts[ix].entry;
        if self.insts[ix].child.is_some() {
            self.unfreeze(ix); // (it has to run to hear on_destroy)
            self.set_state(entry, ST_DESTROYING);
            self.insts[ix].state = ST_DESTROYING;
            self.insts[ix].kill_at = now + GRACE;
            OK
        } else if self.insts[ix].restart_at.is_some() {
            self.insts[ix].restart_at = None;
            self.insts[ix].state = ST_STOPPED;
            self.set_state(entry, ST_STOPPED);
            OK
        } else {
            E_STATE
        }
    }

    /// Ask a background UI ability to suspend (`ST_SUSPENDED`), or a suspended one to resume (into the background).
    fn suspend(&mut self, id: &str, ab: usize, on: bool) -> u64 {
        let Some(ix) = self.inst(id, ab) else { return E_STATE };
        let (from, to) = if on { (ST_BACKGROUND, ST_SUSPENDED) } else { (ST_SUSPENDED, ST_BACKGROUND) };
        if self.insts[ix].state != from || self.insts[ix].child.is_none() {
            return E_STATE;
        }
        self.unfreeze(ix);
        self.insts[ix].state = to;
        self.set_state(self.insts[ix].entry, to);
        OK
    }

    /// Push the pages of a frozen ability out to the compressed store (`FREEZE` with 2): what it needs comes back when it runs again. `None` when it is not frozen.
    fn reclaim(&mut self, ix: usize) -> Option<u64> {
        if !self.insts[ix].frozen {
            return None;
        }
        let id = self.insts[ix].child.as_ref()?.id() as u64;
        let n = svc(FREEZE, ADMIN_SLOT as u64, id, 2, 0, 0)[0] as i64;
        if n < 0 {
            return None;
        }
        self.insts[ix].reclaimed = true;
        Some(n as u64)
    }

    /// Under memory pressure the frozen programs go first: nobody is using them.
    fn relieve(&mut self) {
        let info = svc(SYSINFO, 0, 0, 0, 0, 0);
        let (total, free) = (info[2], info[3]);
        if total == 0 || free * 100 >= total * LOW_MEMORY_PERCENT {
            return;
        }
        for ix in 0..self.insts.len() {
            if self.insts[ix].frozen && !self.insts[ix].reclaimed {
                if let Some(n) = self.reclaim(ix) {
                    println!("[progmgr] low memory ({free} of {total} pages free): {} reclaimed {n} pages", self.insts[ix].program);
                }
            }
        }
    }

    /// Let the kernel schedule the program's threads again (a no-op when it is not frozen).
    fn unfreeze(&mut self, ix: usize) {
        if self.insts[ix].frozen {
            if let Some(c) = &self.insts[ix].child {
                let _ = svc(FREEZE, ADMIN_SLOT as u64, c.id() as u64, 0, 0, 0);
            }
            self.insts[ix].frozen = false;
        }
        self.insts[ix].reclaimed = false;
    }

    // ---- apps on the screen ----

    /// A program that is an app on the screen: it has windows (`permission = display`) and is none of the system's own (the desktop, the launcher, the lock screen).
    fn is_app(m: &Manifest) -> bool {
        m.display && !m.desktop && !m.launcher && !m.lockscreen
    }

    /// Whether the user is asked before the program gets the permissions in `metallium_map::ASKED`: an app on the screen that is not one of the system's own (the shell,
    /// the Settings app, a program trusted with all files or admin). The others, and programs without windows (no one to ask), get what they declare.
    fn asks(m: &Manifest) -> bool {
        Self::is_app(m) && !(m.shell || m.settings || m.picker || m.admin || m.allfiles)
    }

    /// The folder that is `/data` to program `id` (the shared media folder for one with photos allowed).
    fn files_root(&self, id: &str) -> String {
        if self.program(id).is_some_and(|m| m.media) && self.may(id, 1) {
            String::from("/data/media")
        } else {
            data_dir(id)
        }
    }

    /// The system's picker (`role = picker`).
    fn picker_id(&self) -> Option<String> {
        self.programs.iter().find(|p| p.m.picker).map(|p| p.m.id.clone())
    }

    /// The apps that take shared files (a handler for `share`), but the one sharing.
    fn share_targets(&self, but: &str) -> Vec<String> {
        self.programs.iter().filter(|p| p.m.id != but && p.m.handles.iter().any(|h| h.action == SHARE_ACTION)).map(|p| p.m.id.clone()).collect()
    }

    /// The picker is done: the photo is copied into the asking app's folder (or the shared file into the chosen app's, which gets a `share` intent), and the app is in front.
    fn pick_done(&mut self, chosen: &str) -> u64 {
        let Some((from, share)) = self.pick.take() else { return E_STATE };
        if !chosen.is_empty() && !plain_name(chosen) {
            return E_INVALID;
        }
        match share {
            None => {
                let mut name = String::from(chosen);
                if !chosen.is_empty() {
                    let _ = fs::create_dir(&data_dir(&from));
                    let to = format!("{}/{chosen}", self.files_root(&from));
                    if !copy_file(&format!("{PICTURES}/{chosen}"), &to) {
                        println!("[progmgr] picker: {chosen} was not copied for {from}");
                        name.clear();
                    } else {
                        println!("[progmgr] picker: {chosen} copied for {from}");
                    }
                }
                self.picked.retain(|p| p.0 != from);
                self.picked.push((from.clone(), name));
                let _ = self.app_launch(&from);
                OK
            }
            Some(file) => {
                if chosen.is_empty() {
                    let _ = self.app_launch(&from);
                    return OK;
                }
                if !self.share_targets(&from).iter().any(|t| t == chosen) {
                    return E_REFUSED;
                }
                let _ = fs::create_dir("/data/programdata");
                let _ = fs::create_dir(&data_dir(chosen));
                if !copy_file(&format!("{}/{file}", self.files_root(&from)), &format!("{}/{file}", self.files_root(chosen))) {
                    println!("[progmgr] share: {file} was not copied from {from} to {chosen}");
                    return E_FAILED;
                }
                println!("[progmgr] share: {file} from {from} to {chosen}");
                let Some((tab, ab)) = self.program(chosen).and_then(|m| m.handles.iter().find(|h| h.action == SHARE_ACTION).map(|h| h.ability.clone())).and_then(|t| self.program(chosen).and_then(|m| m.abilities.iter().position(|a| a.name == t)).map(|ab| (t, ab))) else { return E_NOHANDLER };
                let _ = tab;
                let ix = match self.inst(chosen, ab) {
                    Some(ix) if self.running(&self.insts[ix]) => ix,
                    _ => {
                        if self.start(chosen, ab, 0)[0] != OK {
                            return E_FAILED;
                        }
                        match self.inst(chosen, ab) {
                            Some(ix) => ix,
                            None => return E_FAILED,
                        }
                    }
                };
                self.insts[ix].inbox.push(Pending { action: String::from(SHARE_ACTION), data: file, from, extras: (0, 0), foreground: true });
                self.pump(ix);
                OK
            }
        }
    }

    /// Whether program `id` may have asked-for permission `k` now (declared, and allowed by the user if it is asked).
    fn may(&self, id: &str, k: usize) -> bool {
        let Some(m) = self.program(id) else { return false };
        m.asked_bits() & 1 << k != 0 && (!Self::asks(m) || answers_of(id)[k] == ASK_ALLOWED)
    }

    /// Store answer `state` for program `id`'s permission `k`; a running app that gets or loses one it can only have from its start is started again.
    fn set_answer(&mut self, id: &str, k: usize, state: u8) -> u64 {
        let Some(m) = self.program(id) else { return E_NOAPP };
        if k >= 7 || m.asked_bits() & 1 << k == 0 {
            return E_REFUSED;
        }
        let mut a = answers_of(id);
        let was_allowed = a[k] == ASK_ALLOWED;
        a[k] = state & 3;
        if fs::write(&ask_path(id), &a[..]).is_err() {
            return E_FAILED;
        }
        println!("[progmgr] {id}: {} now {}", ["camera", "photos", "notifications", "network", "location", "microphone", "contacts"][k], ["not asked", "allowed", "not allowed (once)", "not allowed"][a[k] as usize]);
        if ASK_AT_START & 1 << k != 0 && was_allowed != (a[k] == ASK_ALLOWED) {
            self.relaunch(id);
        }
        OK
    }

    /// A running app is stopped and started again (in front), its saved state kept.
    fn relaunch(&mut self, id: &str) {
        let Some(ab) = self.program(id).and_then(Self::app_ability) else { return };
        if let Some(ix) = self.inst(id, ab).filter(|&ix| self.insts[ix].child.is_some()) {
            println!("[progmgr] {id}: started again for a permission it gets at its start");
            self.insts[ix].relaunch = true;
            self.insts[ix].relaunch_bg = !self.front.as_ref().is_some_and(|f| f.0 == id && f.1 == ab);
            let _ = self.stop(id, ab, ticks());
        }
    }

    /// The first UI ability of an app: the one the launcher starts.
    fn app_ability(m: &Manifest) -> Option<usize> {
        if !Self::is_app(m) {
            return None;
        }
        m.abilities.iter().position(|a| a.kind == Kind::Ui)
    }

    /// Instance `ix` came to the foreground: if it is an app's, it is the one in front now, the one before goes to the background, and the window service is told.
    fn came_forward(&mut self, ix: usize) {
        let (id, ab) = (self.insts[ix].program.clone(), self.insts[ix].ability);
        if !self.program(&id).is_some_and(Self::is_app) {
            return;
        }
        if self.front.as_ref().is_some_and(|f| f.0 == id && f.1 == ab) {
            return self.tell_front();
        }
        if let Some((pid, pab)) = self.front.take() {
            if let Some(px) = self.inst(&pid, pab) {
                if self.insts[px].state == ST_FOREGROUND && self.insts[px].child.is_some() {
                    self.insts[px].state = ST_BACKGROUND;
                    self.set_state(self.insts[px].entry, ST_BACKGROUND);
                }
            }
        }
        self.recent.retain(|r| *r != id);
        self.recent.insert(0, id.clone());
        self.front = Some((id, ab));
        self.tell_front();
    }

    /// Instance `ix` left the foreground (or ended): if it was in front, nothing is now, and the home screen shows.
    fn went_back(&mut self, ix: usize) {
        if self.front.as_ref().is_some_and(|f| f.0 == self.insts[ix].program && f.1 == self.insts[ix].ability) {
            self.front = None;
            self.tell_front();
        }
    }

    fn tell_front(&self) {
        let task = self.front.as_ref().and_then(|(id, ab)| self.inst(id, *ab)).and_then(|ix| self.insts[ix].child.as_ref()).map_or(0, |c| c.id() as u64);
        let _ = DISPLAY.call([MGR_SET_FRONT, task, 0]); // (no window service, no screen: nothing to tell)
    }

    /// The launcher's view: the `n`-th installed app.
    /// (the picker is not listed: it comes when an app asks for it, and is not in the launcher or recents)
    fn app_at(&self, n: usize) -> Option<&Manifest> {
        self.programs.iter().map(|p| &p.m).filter(|m| Self::listed(m) && !self.app_blocked(&m.id)).nth(n)
    }

    /// Recents: the running apps (their UI ability has a task), the one in front last first, then those that never were in front; each with its task and its place in
    /// `app_at`'s order.
    fn running_apps(&self) -> Vec<(u64, usize)> {
        let apps: Vec<&str> = self.programs.iter().map(|p| &p.m).filter(|m| Self::listed(m) && !self.app_blocked(&m.id)).map(|m| m.id.as_str()).collect();
        let mut order: Vec<&str> = self.recent.iter().map(|s| s.as_str()).collect();
        order.extend(apps.iter().copied().filter(|a| !self.recent.iter().any(|r| r == a)));
        let mut v = Vec::new();
        for id in order {
            let (Some(n), Some(ab)) = (apps.iter().position(|a| *a == id), self.program(id).and_then(Self::app_ability)) else { continue };
            let Some(ix) = self.inst(id, ab) else { continue };
            if !matches!(self.insts[ix].state, ST_FOREGROUND | ST_BACKGROUND | ST_SUSPENDED) {
                continue;
            }
            if let Some(c) = self.insts[ix].child.as_ref() {
                v.push((c.id() as u64, n));
            }
        }
        v
    }

    /// The launcher starts an app, or brings it to the front when it runs (also out of suspension).
    fn app_launch(&mut self, id: &str) -> [u64; 3] {
        let Some(ab) = self.program(id).and_then(Self::app_ability) else { return [E_NOAPP, 0, 0] };
        match self.inst(id, ab) {
            Some(ix) if self.insts[ix].child.is_some() => [self.switch(id, ab, ST_FOREGROUND), 0, 0],
            _ => self.start(id, ab, 0),
        }
    }

    fn switch(&mut self, id: &str, ab: usize, to: u32) -> u64 {
        let Some(m) = self.program(id) else { return E_NOAPP };
        if m.abilities.get(ab).map(|a| a.kind) != Some(Kind::Ui) {
            return E_REFUSED;
        }
        let Some(ix) = self.inst(id, ab) else { return E_STATE };
        // (a suspended ability is brought back by asking for the foreground or the background)
        if !matches!(self.insts[ix].state, ST_FOREGROUND | ST_BACKGROUND | ST_SUSPENDED) || self.insts[ix].child.is_none() {
            return E_STATE;
        }
        if self.insts[ix].state == to {
            if to == ST_FOREGROUND {
                self.came_forward(ix); // (in the foreground already, but maybe not in front: an app the launcher asks for again)
            }
            return OK; // (nothing changes: and the console must not hear an echo of what it just asked for)
        }
        if self.insts[ix].state == ST_SUSPENDED {
            self.unfreeze(ix); // (the kernel holds its threads back: it cannot hear the new state until they are let go)
        }
        self.insts[ix].state = to;
        self.set_state(self.insts[ix].entry, to);
        if to == ST_FOREGROUND {
            self.came_forward(ix);
        } else {
            self.went_back(ix);
        }
        OK
    }

    /// Store which permissions the user has taken away from a program (it keeps applying to every start), and bring a running instance in line:
    /// its record of what it runs without follows, and a shell client that loses `shell` stops being one for the compositor.
    fn set_policy(&mut self, id: &str, new: u8, camera_off: bool) -> [u64; 3] {
        if self.program(id).is_none() {
            return [E_NOAPP, 0, 0];
        }
        let old = policy_of(id);
        let stored = if new == 0 && !camera_off {
            // (nothing to remove is as good as removed)
            fs::remove_file(&policy_path(id)).is_ok() || fs::read(&policy_path(id)).is_err()
        } else {
            fs::write(&policy_path(id), &[new, camera_off as u8][..if camera_off { 2 } else { 1 }]).is_ok()
        };
        if !stored {
            return [E_FAILED, old as u64, 0];
        }
        let changed = old ^ new;
        // (only what changes in a running program at once follows: the window, shell, revoke and spawn capabilities; files and network are sessions
        // made at the start)
        let live = changed & (4 | 8 | 32 | 64);
        for i in self.insts.iter_mut().filter(|i| i.program == id) {
            i.off = (i.off & !live) | (new & live);
            // a shell program that loses the right stops being one for the compositor, which takes its panels and overlays away
            if changed & 8 != 0 && new & 8 != 0 {
                if let Some(c) = &i.child {
                }
            }
        }
        if changed & TASKS_BIT != 0 && new & TASKS_BIT != 0 {
            // (its tasks are switched off: a run that is going on is stopped now)
            let running: Vec<usize> = self.insts.iter().filter(|i| i.program == id && i.task.is_some() && i.child.is_some()).map(|i| i.ability).collect();
            for ab in running {
                self.stop(id, ab, ticks());
            }
        }
        [OK, old as u64, new as u64]
    }

    /// Give a running program back the capability a permission stands for (window: the display endpoint, shell: the control endpoint, revoke: the
    /// revoke authority, spawn: the spawn capability and the endpoint factory), in the slot the program expects it. Only what the manifest declares
    /// and the stored policy allows.
    fn grant_back(&mut self, id: &str, bit: u8) -> [u64; 3] {
        let Some(m) = self.program(id) else { return [E_NOAPP, 0, 0] };
        let declared = match bit {
            4 => m.display,
            8 => m.shell,
            32 => m.admin,
            64 => m.spawn,
            _ => false,
        };
        let (allfiles, network) = (m.allfiles, m.network);
        if !declared || policy_of(id) & bit != 0 {
            return [E_REFUSED, 0, 0];
        }
        let Some(ix) = self.insts.iter().position(|i| i.program == id && i.child.is_some()) else { return [E_STATE, 0, 0] };
        let task = self.insts[ix].child.as_ref().map_or(0, |c| c.id() as u64);
        if bit == 64 {
            // two capabilities: the factory first (the spawn capability is what the program checks for), each in its own slot, with what the
            // running instance has now (a child gets file access or network only if the program does)
            let off = self.insts[ix].off;
            let rights = spawn_rights(allfiles && off & 16 == 0, network && off & 2 == 0);
            for (src, dest, rights) in [(FACTORY, FACTORY_PROGRAM_SLOT, R_EP_CREATE), (SPAWN, SPAWN_PROGRAM_SLOT, rights)] {
                let r = svc(CAP_GRANT, src, task, rights as u64, dest as u64 + 1, 0)[0] as i64;
                // (-3: the slot is still in use, so the program never lost that one: go on to the other)
                if r < 0 && r != E_SLOT_IN_USE {
                    return [E_FAILED, (-r) as u64, 0];
                }
            }
            self.insts[ix].off &= !bit;
            return [OK, 0, 0];
        }
        let (src, dest, rights): (u64, u64, u64) = match bit {
            4 => (DISPLAY.0 as u64, DISPLAY_SLOT as u64, 1),
            8 => (CTL.0 as u64, SHELL_CTL_SLOT as u64, 1),
            _ => (ADMIN_SLOT as u64, ADMIN_PROGRAM_SLOT as u64, R_REVOKE as u64),
        };
        // (the kernel puts it exactly in the slot the program looks in, or refuses: a slot that is still in use means it never lost it)
        let r = svc(CAP_GRANT, src, task, rights, dest + 1, 0)[0] as i64;
        if r < 0 {
            return [E_FAILED, (-r) as u64, 0];
        }
        self.insts[ix].off &= !bit;
        if bit == 8 {
        }
        [OK, r as u64, 0]
    }

    fn control(&mut self, w: [u64; 3], now: u64) -> [u64; 3] {
        let (op, ab) = (w[0] & 0xFF, ((w[0] >> 8) & 0xFF) as usize);
        let id = id_of(w[1], w[2]);
        // (a child who may not change permissions: neither way)
        if matches!(op, OP_POLICY_SET | OP_ASK_SET | OP_GRANT) && self.limited(LIMIT_PERMISSIONS) {
            return [E_NOTALLOWED, 0, 0];
        }
        match op {
            OP_LIMITS => [OK, self.child.as_ref().map_or(0, |c| c.0), 0],
            OP_INSTALL => [self.install(&id), 0, 0],
            OP_SIDELOAD => [self.sideload(&id), 0, 0],
            OP_STORAGE_SCAN => [OK, self.storage_scan(), 0],
            OP_STORAGE_TEXT => match self.found.get(w[1] as usize) {
                Some(f) => {
                    let (a, b) = pack(match w[0] >> 8 {
                        0 => &f.id,
                        1 => &f.name,
                        2 => &f.version,
                        _ => &f.file,
                    });
                    [OK, a, b]
                }
                None => [E_NOAPP, 0, 0],
            },
            OP_STORAGE_INFO => match self.found.get(w[1] as usize) {
                Some(f) => [OK, f.status | (f.installed as u64) << 8 | f.asks << 16, 0],
                None => [E_NOAPP, 0, 0],
            },
            OP_STORAGE_INSTALL => [self.storage_install(w[1] as usize), 0, 0],
            OP_UNINSTALL => [self.uninstall(&id), 0, 0],
            OP_START => self.start(&id, ab, ((w[0] >> 16) as u8) & PERMISSION_BITS),
            OP_STOP => [self.stop(&id, ab, now), 0, 0],
            OP_FOREGROUND => [self.switch(&id, ab, ST_FOREGROUND), 0, 0],
            OP_BACKGROUND => [self.switch(&id, ab, ST_BACKGROUND), 0, 0],
            OP_SUSPEND | OP_RESUME if self.program(&id).map(|m| m.abilities.get(ab).map(|a| a.kind) == Some(Kind::Ui)) == Some(true) => [self.suspend(&id, ab, op == OP_SUSPEND), 0, 0],
            OP_SUSPEND | OP_RESUME => [E_REFUSED, 0, 0],
            OP_RECLAIM => match self.inst(&id, ab) {
                Some(ix) => match self.reclaim(ix) {
                    Some(n) => [OK, n, 0],
                    None => [E_STATE, 0, 0],
                },
                None => [E_STATE, 0, 0],
            },
            OP_STATE | OP_SAVED => {
                if self.program(&id).is_none() {
                    return [E_NOAPP, 0, 0];
                }
                match self.inst(&id, ab) {
                    None if op == OP_STATE => [OK, ST_STOPPED as u64, u64::MAX],
                    None => [OK, 0, 0],
                    Some(ix) => {
                        let i = &self.insts[ix];
                        if op == OP_SAVED {
                            let s = i.saved.unwrap_or((0, 0));
                            [OK, s.0, s.1]
                        } else {
                            [OK, i.state as u64 | (i.restarts as u64) << 8 | (self.running(i) as u64) << 24 | (i.off as u64) << 25 | (i.child.as_ref().map_or(0, |c| c.id() as u64)) << 32, i.last_exit]
                        }
                    }
                }
            }
            OP_POLICY_GET => match self.program(&id) {
                Some(m) => {
                    let declared = (m.files || m.media) as u64 | (m.network as u64) << 1 | (m.display as u64) << 2 | (m.shell as u64) << 3 | (m.allfiles as u64) << 4 | (m.admin as u64) << 5 | (m.spawn as u64) << 6 | (m.tasks as u64) << 7;
                    let task = self.insts.iter().find(|i| i.program == id).and_then(|i| i.child.as_ref()).map_or(u64::MAX, |c| c.id() as u64);
                    [OK, policy_of(&id) as u64 | declared << 8 | (camera_off_of(&id) as u64) << 16 | (m.camera as u64) << 17, task]
                }
                None => [E_NOAPP, 0, 0],
            },
            OP_POLICY_SET => self.set_policy(&id, ((w[0] >> 16) as u8) & PERMISSION_BITS, w[0] >> 24 & 1 != 0),
            OP_PROMPT => {
                // (a question for an app that is gone, or that was decided meanwhile, is dropped)
                self.prompts.retain(|p| answers_of(&p.0)[p.1 as usize] != ASK_ALLOWED && answers_of(&p.0)[p.1 as usize] != ASK_DENIED);
                match self.prompts.first() {
                    Some((_, k)) if w[1] == 1 => [OK, *k as u64, self.prompts.len() as u64],
                    Some((pid, _)) => {
                        let (a, b) = pack(pid);
                        [OK, a, b]
                    }
                    None => [E_STATE, 0, 0],
                }
            }
            OP_ANSWER => {
                let (k, allow) = (((w[0] >> 8) & 0xFF) as usize, (w[0] >> 16) & 1 != 0);
                let Some(pos) = self.prompts.iter().position(|p| p.0 == id && p.1 as usize == k) else { return [E_STATE, 0, 0] };
                self.prompts.remove(pos);
                let state = if allow {
                    ASK_ALLOWED
                } else if answers_of(&id)[k] == ASK_DENIED_ONCE {
                    ASK_DENIED // (the second no: not asked again; Settings can still allow it)
                } else {
                    ASK_DENIED_ONCE
                };
                [self.set_answer(&id, k, state), 0, 0]
            }
            OP_ASK_GET => match self.program(&id) {
                Some(m) => {
                    let a = answers_of(&id);
                    let packed = a.iter().enumerate().fold(0u64, |v, (k, s)| v | (*s as u64) << (2 * k));
                    [OK, packed | (m.asked_bits() as u64) << 16 | (Self::asks(m) as u64) << 24, 0]
                }
                None => [E_NOAPP, 0, 0],
            },
            OP_ASK_SET => [self.set_answer(&id, ((w[0] >> 8) & 0xFF) as usize, ((w[0] >> 16) & 3) as u8), 0, 0],
            OP_GRANT => self.grant_back(&id, ((w[0] >> 16) as u8) & PERMISSION_BITS),
            OP_LIST => match self.programs.get(w[1] as usize) {
                Some(program) => {
                    let (a, b) = pack(&program.m.id);
                    [OK, a, b]
                }
                None => [E_NOAPP, 0, 0],
            },
            OP_NAME => match self.program(&id) {
                Some(m) => {
                    let (a, b) = pack(&m.name);
                    [OK, a, b]
                }
                None => [E_NOAPP, 0, 0],
            },
            OP_INFO => match self.programs.iter().find(|a| a.m.id == id) {
                Some(Program { m, signer, icon: _, widget: _ }) => [OK, m.heap_pages as u64 | (m.threads as u64) << 16 | (m.class.number() as u64) << 20 | ((m.files || m.media) as u64) << 24 | (m.network as u64) << 25 | (signer.is_some() as u64) << 27 | (m.display as u64) << 28 | (m.shell as u64) << 29 | (m.allfiles as u64) << 30 | (m.admin as u64) << 31 | (m.spawn as u64) << 32 | (m.spawn_pages as u64) << 33 | (m.tasks as u64) << 48 | (m.task_seconds as u64) << 49, m.abilities.len() as u64],
                None => [E_NOAPP, 0, 0],
            },
            OP_TASK_LIST => match self.scheds.get(w[1] as usize) {
                Some(s) => {
                    let (a, b) = pack(&s.program);
                    [OK, a, b]
                }
                None => [E_NOAPP, 0, 0],
            },
            OP_TASK_INFO => match self.scheds.get(w[1] as usize) {
                Some(s) => [OK, s.ability as u64 | (s.id as u64) << 8 | (s.last as u64) << 16 | (s.runs as u64) << 24, s.due.saturating_sub(now) / 100 | s.every << 32],
                None => [E_NOAPP, 0, 0],
            },
            OP_TASK_RUN => [self.run_task(&id, ab, 0, now), 0, 0],
            OP_UPDATE => self.update(&id),
            OP_HOME => match self.front.clone() {
                Some((fid, fab)) => [self.switch(&fid, fab, ST_BACKGROUND), 0, 0],
                None => [OK, 0, 0], // (the home screen shows already)
            },
            OP_FRONT => match &self.front {
                Some((fid, _)) => {
                    let (a, b) = pack(fid);
                    [OK, a, b]
                }
                None => [E_STATE, 0, 0],
            },
            OP_ROLLBACK => [self.rollback(&id, false), 0, 0],
            OP_VERSION => match self.program(&id) {
                Some(m) => {
                    let (a, b) = pack(&m.version);
                    [OK, a, b]
                }
                None => [E_NOAPP, 0, 0],
            },
            OP_UPDATE_INFO => {
                if self.program(&id).is_none() {
                    return [E_NOAPP, 0, 0];
                }
                let o = self.observe(&id);
                [OK, o.trial.is_some() as u64 | (upd::can_roll_back(&o) as u64) << 1 | (o.snapshot as u64) << 2, 0]
            }
            _ => [E_REFUSED, 0, 0],
        }
    }

    // ---- package updates and rollback (metallium_map::update) ----

    /// What the files of a program say now.
    fn observe(&self, id: &str) -> Obs<String> {
        let text = |ext: &str| fs::read_to_string(&upd_path(id, ext)).ok().map(|t| String::from(t.lines().next().unwrap_or("").trim()));
        Obs {
            map: version_of(&pkg_path(id)),
            new: version_of(&upd_path(id, "new")),
            old: version_of(&upd_path(id, "old")),
            bad: fs::metadata(&upd_path(id, "bad")).is_ok(),
            sys: if fs::metadata(&link_path(id)).is_ok() { version_of(&sys_path(id)) } else { None },
            trial: text("trial"),
            rb: text("rb"),
            snapshot: fs::metadata(&upd_path(id, "data")).is_ok(),
            data: fs::metadata(&data_dir(id)).is_ok(),
        }
    }

    /// Do one step on the files (`bytes`: the update, for `WriteNew`; `version`: the update's, for `WriteTrial`).
    fn apply(&self, id: &str, s: Step, bytes: &[u8], version: &str) -> bool {
        let ok = |r: Result<(), metallium_programs::io::Error>| r.is_ok();
        match s {
            Step::Snapshot => {
                let mut budget = MAX_SNAPSHOT;
                if !copy_tree(&data_dir(id), &upd_path(id, "data"), 3, &mut budget) {
                    // (too big, or no room: the update goes on, and a rollback keeps the data as it is then)
                    remove_tree(&upd_path(id, "data"), 3);
                    println!("[progmgr] {id}: its data is not kept aside for a rollback (more than {} KiB, or no room)", MAX_SNAPSHOT / 1024);
                }
                true
            }
            Step::WriteTrial => ok(fs::write(&upd_path(id, "trial"), version.as_bytes())),
            Step::WriteNew => ok(fs::write(&upd_path(id, "new"), bytes)),
            Step::RemoveNew => ok(fs::remove_file(&upd_path(id, "new"))),
            Step::NewToMap => ok(fs::rename(&upd_path(id, "new"), &pkg_path(id))),
            Step::MapToOld => ok(fs::rename(&pkg_path(id), &upd_path(id, "old"))),
            Step::RemoveOld => ok(fs::remove_file(&upd_path(id, "old"))),
            Step::MapToBad => ok(fs::rename(&pkg_path(id), &upd_path(id, "bad"))),
            Step::RemoveBad => ok(fs::remove_file(&upd_path(id, "bad"))),
            Step::OldToMap => ok(fs::rename(&upd_path(id, "old"), &pkg_path(id))),
            Step::RemoveTrial => ok(fs::remove_file(&upd_path(id, "trial"))),
            Step::RemoveSnapshot => {
                remove_tree(&upd_path(id, "data"), 3);
                fs::metadata(&upd_path(id, "data")).is_err()
            }
            Step::RemoveData => {
                remove_tree(&data_dir(id), 3);
                fs::metadata(&data_dir(id)).is_err()
            }
            Step::SnapshotToData => ok(fs::rename(&upd_path(id, "data"), &data_dir(id))),
            Step::RemoveRb => ok(fs::remove_file(&upd_path(id, "rb"))),
        }
    }

    /// Finish whatever an interruption left of an update or a rollback (also how a rollback is carried out once its note is written). True if anything was done;
    /// the program is then read again from the package that is now in place.
    fn recover(&mut self, id: &str) -> bool {
        if !["new", "rb", "bad", "trial", "data"].iter().any(|e| fs::metadata(&upd_path(id, e)).is_ok()) {
            return false;
        }
        let mut done = 0;
        for _ in 0..32 {
            let o = self.observe(id);
            let Some(s) = upd::recover_step(&o) else { break };
            if !self.apply(id, s, &[], "") {
                println!("[progmgr] {id}: recovery step {s:?} failed");
                break;
            }
            done += 1;
        }
        if done > 0 {
            println!("[progmgr] {id}: finished an update or rollback that was cut short ({done} steps)");
            if self.load(id).is_err() {
                self.programs.retain(|p| p.m.id != id);
            }
            if fs::metadata(&upd_path(id, "trial")).is_err() {
                self.trials.retain(|t| t.0 != id);
            } else if !self.trials.iter().any(|t| t.0 == id) {
                self.trials.push((id.into(), 0, ticks())); // (an update finished by the recovery is on trial like any other)
            }
        }
        done > 0
    }

    /// Install `/data/programs/incoming/ID.map` over the installed version.
    fn update(&mut self, id: &str) -> [u64; 3] {
        if self.limited(LIMIT_STORAGE_INSTALL) && self.limited(LIMIT_USB_INSTALL) {
            return [E_NOTALLOWED, 0, 0];
        }
        let Some(old_signer) = self.programs.iter().find(|p| p.m.id == id).map(|p| p.signer.clone()) else { return [E_NOAPP, 0, 0] };
        if self.insts.iter().any(|i| i.program == id && self.running(i)) {
            return [E_REFUSED, 0, 0];
        }
        self.recover(id);
        let o = self.observe(id);
        if o.trial.is_some() {
            return [E_STATE, 0, 0]; // (one update at a time: the last one is still on trial)
        }
        let Ok(bytes) = fs::read(&incoming_path(id)) else { return [E_NOAPP, 0, 0] };
        let Ok(pkg) = Package::parse(&bytes) else { return [E_NOABILITY, 0, 0] };
        if pkg.manifest.id != id {
            return [E_INVALID, 0, 0];
        }
        let signer = match metallium_map::check(&pkg, &self.keys, &self.policy) {
            Ok(Trust::Signed(name)) => Some(name),
            Ok(Trust::Unsigned) => None,
            Err(e) => return [trust_status(e), 0, 0],
        };
        // an update comes from whoever signed the installed version (an unsigned one, allowed only in developer mode, may be replaced by any trusted signer)
        if old_signer.is_some() && signer != old_signer {
            return [E_SIGNER, 0, 0];
        }
        let version = pkg.manifest.version.clone();
        let current = o.current().unwrap_or_default();
        if upd::version_cmp(&version, &current) != core::cmp::Ordering::Greater {
            return [E_VERSION, 0, 0];
        }
        drop(pkg);
        let _ = fs::create_dir("/data/programs");
        for s in upd::update_plan(&o) {
            if !self.apply(id, s, &bytes, &version) {
                println!("[progmgr] {id}: update step {s:?} failed");
                self.recover(id);
                return [E_FAILED, 0, 0];
            }
        }
        let _ = fs::remove_file(&incoming_path(id));
        if self.load(id).is_err() {
            // (it was checked above: a package that does not load now is rolled back at once)
            let _ = self.rollback(id, true);
            return [E_FAILED, 0, 0];
        }
        self.trials.retain(|t| t.0 != id);
        self.trials.push((id.into(), 0, ticks()));
        println!("[progmgr] {id}: updated from {current} to {version}, on trial");
        [OK, 0, 0]
    }

    /// Go back to the version before (and, while the update is on trial, to the data as it was before it).
    fn rollback(&mut self, id: &str, auto: bool) -> u64 {
        if self.program(id).is_none() {
            return E_NOAPP;
        }
        if !auto && self.insts.iter().any(|i| i.program == id && self.running(i)) {
            return E_REFUSED;
        }
        self.recover(id);
        let o = self.observe(id);
        if !upd::can_roll_back(&o) {
            return E_STATE;
        }
        let from = o.current().unwrap_or_default();
        if fs::write(&upd_path(id, "rb"), from.as_bytes()).is_err() {
            return E_FAILED;
        }
        self.recover(id);
        let to = self.program(id).map(|m| m.version.clone()).unwrap_or_default();
        println!("[progmgr] {id}: rolled back from {from} to {to}{}", if auto { " (the update kept crashing)" } else { "" });
        self.trials.retain(|t| t.0 != id);
        if fs::metadata(&upd_path(id, "rb")).is_ok() { E_FAILED } else { OK }
    }

    /// Count how long updates on trial have run; one that ran long enough without a crash loop is kept (its trial note and the data kept aside go).
    fn watch_trials(&mut self, now: u64) {
        let mut i = 0;
        while i < self.trials.len() {
            let id = self.trials[i].0.clone();
            if self.insts.iter().any(|x| x.program == id && x.child.is_some()) {
                self.trials[i].1 += now.saturating_sub(self.trials[i].2);
            }
            self.trials[i].2 = now;
            if self.trials[i].1 >= PROBATION {
                let _ = fs::remove_file(&upd_path(&id, "trial"));
                remove_tree(&upd_path(&id, "data"), 3);
                println!("[progmgr] {id}: the update is kept");
                self.trials.remove(i);
            } else {
                i += 1;
            }
        }
    }

    // ---- resources and localisation (resources.rs, l10n.rs) ----

    /// The slot of the program's resource bundle, made from its package now if it has none: its `res/` files and the user's languages. `None` if it
    /// could not be made (no memory): the program then runs with its keys as text and no assets.
    fn bundle_for(&mut self, id: &str, pkg: &Package) -> Option<u64> {
        if let Some(b) = self.bundles.iter().find(|b| b.program == id) {
            return Some(b.slot);
        }
        let files: Vec<(&str, &[u8])> = pkg.files().iter().filter_map(|f| f.path.strip_prefix("res/").map(|r| (r, f.data))).collect();
        let len = l10n::bundle_len(&files);
        let pages = len.div_ceil(4096) as u64;
        let slot = shm_create(pages);
        let base = if slot >= 0 { map_anywhere(slot as u64, true) } else { slot };
        if base < 0 {
            if slot >= 0 {
                let _ = revoke_self(slot as u64);
            }
            println!("[progmgr] {id}: no resource bundle ({len} bytes: {base})");
            return None;
        }
        // SAFETY: `base` maps the `pages` pages just made (zeroed, writable, ours); `len` fits in them.
        let buf = unsafe { core::slice::from_raw_parts_mut(base as usize as *mut u8, len) };
        l10n::build_bundle(buf, &files, &pkg.manifest.default_locale, &self.locales);
        l10n::write_locales(buf, &self.locales, self.lseq);
        self.bundles.push(Bundle { program: id.into(), slot: slot as u64, base: base as usize as *mut u8, len });
        Some(slot as u64)
    }

    /// Free the bundles of programs that no longer run (revoking the creator's capability ends the object and every mapping of it).
    fn drop_bundles(&mut self) {
        let mut i = 0;
        while i < self.bundles.len() {
            let p = &self.bundles[i].program;
            if self.insts.iter().any(|x| x.program == *p && self.running(x)) {
                i += 1;
            } else {
                let _ = revoke_self(self.bundles[i].slot);
                self.bundles.remove(i);
            }
        }
    }

    /// The user chose other languages (a shell client: Settings): kept on the data partition, written into every bundle (a seqlock), and every running
    /// ability is woken to see it (`on_locale_changed`).
    fn set_locales(&mut self, sender: u64) -> [u64; 3] {
        let Some(pos) = self.drafts.iter().position(|d| d.0 == sender) else { return [E_INVALID, 0, 0] };
        let (_, d) = self.drafts.remove(pos);
        let list = d.text(F_DATA);
        if !l10n::locales_ok(&list) {
            return [E_INVALID, 0, 0];
        }
        if fs::write(LOCALE_PATH, list.as_bytes()).is_err() {
            return [E_FAILED, 0, 0];
        }
        self.locales = list;
        self.lseq = self.lseq.wrapping_add(2);
        for b in &self.bundles {
            // SAFETY: `base` maps at least `len` bytes of the bundle, which only the manager writes; the sequence word is 4-aligned at the start of the page.
            let seq = unsafe { &*(b.base.add(l10n::B_SEQ) as *const AtomicU32) };
            seq.store(self.lseq.wrapping_sub(1), Ordering::Release); // (odd: being written)
            // SAFETY: as above.
            let buf = unsafe { core::slice::from_raw_parts_mut(b.base, b.len) };
            l10n::write_locales(buf, &self.locales, self.lseq.wrapping_sub(1));
            seq.store(self.lseq, Ordering::Release);
        }
        for ix in 0..self.insts.len() {
            if self.insts[ix].child.is_some() {
                let seq = self.word(self.insts[ix].entry, O_SEQ);
                seq.fetch_add(1, Ordering::Release);
                thread::wake_word(seq, 8);
            }
        }
        println!("[progmgr] languages: {}", self.locales);
        [OK, 0, 0]
    }

    // ---- background tasks (tasks.rs) ----

    fn running_tasks(&self) -> usize {
        self.insts.iter().filter(|i| i.task.is_some() && i.child.is_some()).count()
    }

    /// Start a run of a task ability, with its time limit: refused when the program may not run tasks (the manifest, or the user's policy), when that task runs already
    /// (`E_STATE`) and when `MAX_RUNNING_TASKS` run (`E_BUSY`: the caller tries again later).
    fn run_task(&mut self, program: &str, ab: usize, id: u8, now: u64) -> u64 {
        let Some(m) = self.program(program) else { return E_NOAPP };
        if m.abilities.get(ab).map(|a| a.kind) != Some(Kind::Task) {
            return E_NOABILITY;
        }
        if !m.tasks || policy_of(program) & TASKS_BIT != 0 {
            return E_REFUSED;
        }
        let limit = m.task_seconds.max(1) as u64 * 100;
        if self.inst(program, ab).is_some_and(|ix| self.running(&self.insts[ix])) {
            return E_STATE;
        }
        if self.running_tasks() >= MAX_RUNNING_TASKS {
            return E_BUSY;
        }
        self.next_task = Some(id);
        let r = self.start_any(program, ab, 0);
        self.next_task = None;
        if r[0] == OK {
            if let Some(ix) = self.inst(program, ab) {
                self.insts[ix].task = Some((id, now + limit));
            }
        }
        r[0]
    }

    /// A program schedules one of its task abilities.
    fn task_schedule(&mut self, sender: u64, w: [u64; 3]) -> [u64; 3] {
        let Some(ix) = self.sender_inst(sender) else { return [E_REFUSED, 0, 0] };
        let program = self.insts[ix].program.clone();
        let Some(m) = self.program(&program) else { return [E_REFUSED, 0, 0] };
        if !m.tasks || policy_of(&program) & TASKS_BIT != 0 {
            return [E_REFUSED, 0, 0];
        }
        let name = unpack_name(w[1], w[2]);
        let Some(ab) = m.abilities.iter().position(|a| a.name == name && a.kind == Kind::Task) else { return [E_NOABILITY, 0, 0] };
        let (id, after, every) = (((w[0] >> 8) & 0xFF) as u8, (w[0] >> 16) & 0xFF_FFFF, (w[0] >> 40) & 0xFF_FFFF);
        if every != 0 && every < MIN_INTERVAL as u64 {
            return [E_INVALID, 0, 0];
        }
        match self.scheds.iter().position(|s| s.program == program && s.id == id) {
            Some(p) => {
                self.scheds.remove(p);
            }
            None if self.scheds.iter().filter(|s| s.program == program).count() >= MAX_SCHEDULES => return [E_BUSY, 0, 0],
            None => {}
        }
        self.scheds.push(Sched { program, ability: ab, id, due: ticks() + after * 100, every, runs: 0, last: LAST_NONE });
        self.sched_save();
        [OK, 0, 0]
    }

    fn task_cancel(&mut self, sender: u64, w: [u64; 3]) -> [u64; 3] {
        let Some(ix) = self.sender_inst(sender) else { return [E_REFUSED, 0, 0] };
        let (program, id) = (self.insts[ix].program.clone(), ((w[0] >> 8) & 0xFF) as u8);
        let before = self.scheds.len();
        self.scheds.retain(|s| !(s.program == program && s.id == id));
        if self.scheds.len() != before {
            self.sched_save();
        }
        [OK, 0, 0]
    }

    /// Start what is due, and stop what has run out of time.
    fn run_tasks(&mut self, now: u64) {
        for ix in 0..self.insts.len() {
            if let Some((_, deadline)) = self.insts[ix].task {
                if self.insts[ix].child.is_some() && self.insts[ix].state != ST_DESTROYING && now >= deadline {
                    let (p, ab) = (self.insts[ix].program.clone(), self.insts[ix].ability);
                    println!("[progmgr] {p}: task {} ran out of time, stopping it", self.program(&p).and_then(|m| m.abilities.get(ab)).map_or("?", |a| a.name.as_str()));
                    self.insts[ix].timed_out = true;
                    self.stop(&p, ab, now);
                }
            }
        }
        let mut changed = false;
        let mut i = 0;
        while i < self.scheds.len() {
            if now < self.scheds[i].due {
                i += 1;
                continue;
            }
            let (p, ab, id) = (self.scheds[i].program.clone(), self.scheds[i].ability, self.scheds[i].id);
            let r = self.run_task(&p, ab, id, now);
            if r == E_BUSY {
                i += 1; // (no free turn: it stays due)
                continue;
            }
            changed = true;
            let s = &mut self.scheds[i];
            if r == OK {
                s.runs = s.runs.saturating_add(1);
            } else {
                s.last = LAST_SKIPPED;
            }
            if s.every == 0 {
                self.scheds.remove(i);
            } else {
                s.due = now + s.every * 100;
                i += 1;
            }
        }
        if changed {
            self.sched_save();
        }
    }

    fn sched_save(&self) {
        let now = ticks();
        let unix = metallium_programs::time::SystemTime::now().map(|t| t.unix_secs());
        let mut out = String::new();
        for s in &self.scheds {
            let Some(a) = self.program(&s.program).and_then(|m| m.abilities.get(s.ability)) else { continue };
            let left = s.due.saturating_sub(now) / 100;
            let when = match unix {
                Some(u) => format!("u{}", u + left),
                None => format!("l{left}"),
            };
            out.push_str(&format!("{} {} {} {} {when}\n", s.program, a.name, s.id, s.every));
        }
        let _ = fs::write(SCHED_PATH, out.as_bytes());
    }

    /// The schedules kept from before the manager started: what came due meanwhile runs soon.
    fn sched_load(&mut self) {
        let Ok(t) = fs::read_to_string(SCHED_PATH) else { return };
        let now = ticks();
        let unix = metallium_programs::time::SystemTime::now().map(|t| t.unix_secs());
        for line in t.lines() {
            let v: Vec<&str> = line.split_whitespace().collect();
            let [program, ability, id, every, when] = v[..] else { continue };
            let Some(ab) = self.program(program).filter(|m| m.tasks).and_then(|m| m.abilities.iter().position(|a| a.name == ability && a.kind == Kind::Task)) else { continue };
            let (Ok(id), Ok(every)) = (id.parse::<u8>(), every.parse::<u64>()) else { continue };
            if (every != 0 && every < MIN_INTERVAL as u64) || every > MAX_SECONDS as u64 || self.scheds.iter().any(|s| s.program == program && s.id == id) || self.scheds.iter().filter(|s| s.program == program).count() >= MAX_SCHEDULES {
                continue;
            }
            let left = match (when.strip_prefix('u').and_then(|x| x.parse::<u64>().ok()), when.strip_prefix('l').and_then(|x| x.parse::<u64>().ok()), unix) {
                (Some(at), _, Some(u)) => at.saturating_sub(u),
                (Some(_), _, None) => every.max(MIN_INTERVAL as u64), // (the clock is not set now: start counting again)
                (None, Some(l), _) => l,
                _ => continue,
            };
            self.scheds.push(Sched { program: program.into(), ability: ab, id, due: now + left.min(MAX_SECONDS as u64) * 100, every, runs: 0, last: LAST_NONE });
        }
        println!("[progmgr] {} background task schedules", self.scheds.len());
    }

    /// What an ability may ask for: to keep two words (only for itself: the caller is told apart by its task id).
    fn program_call(&mut self, sender: u64, w: [u64; 3]) -> [u64; 3] {
        match w[0] & 0xFF {
            OP_SVC_REGISTER => return self.svc_register(sender, w),
            OP_SVC_CONNECT => return self.svc_connect(sender, w),
            OP_MSG_BEGIN | OP_MSG_PART | OP_INTENT_SEND => return self.msg_call(sender, false, w),
            shared::OP_PUT | shared::OP_GET | shared::OP_INFO | shared::OP_DELETE => {
                let Some(ix) = self.sender_inst(sender) else { return [E_NOAPP, 0, 0] };
                let id = self.insts[ix].program.clone();
                let who = shared::Caller { sender, front: self.front.as_ref().is_some_and(|f| f.0 == id), contacts: self.may(&id, 6) };
                return self.shared.call(&who, w);
            }
            OP_NOTIFY_POST => return self.notify_post(sender, w),
            OP_NOTIFY_CANCEL => return self.notify_cancel(sender, w),
            OP_TASK_SCHEDULE => return self.task_schedule(sender, w),
            OP_TASK_CANCEL => return self.task_cancel(sender, w),
            OP_ASK => {
                let Some(ix) = self.sender_inst(sender) else { return [E_NOAPP, 0, 0] };
                let id = self.insts[ix].program.clone();
                let (k, now) = (((w[0] >> 8) & 0xFF) as usize, (w[0] >> 16) & 1 != 0);
                let Some(m) = self.program(&id) else { return [E_NOAPP, 0, 0] };
                if k >= 7 || m.asked_bits() & 1 << k == 0 {
                    return [E_REFUSED, 0, 0];
                }
                if !Self::asks(m) {
                    return [OK, 1, 0];
                }
                let queued = self.prompts.iter().any(|p| p.0 == id && p.1 as usize == k);
                // (nobody to ask: the answer would be the child's)
                let now = now && !self.limited(LIMIT_PERMISSIONS);
                return match answers_of(&id)[k] {
                    ASK_ALLOWED => [OK, 1, 0],
                    ASK_DENIED => [E_REFUSED, 0, 0],
                    _ if queued => [OK, 0, 0],
                    _ if now => {
                        println!("[progmgr] {id} asks for {}: the user is asked", ["the camera", "photos", "notifications", "the network", "location", "the microphone", "contacts"][k]);
                        self.prompts.push((id, k as u8));
                        [OK, 0, 0]
                    }
                    _ => [E_REFUSED, 0, 0],
                };
            }
            OP_PICK | OP_PICKED => {
                let Some(ix) = self.sender_inst(sender) else { return [E_NOAPP, 0, 0] };
                let id = self.insts[ix].program.clone();
                if w[0] & 0xFF == OP_PICKED {
                    return match self.picked.iter().position(|p| p.0 == id) {
                        Some(p) => {
                            let (a, b) = pack(&self.picked.remove(p).1);
                            [OK, a, b]
                        }
                        None => [E_STATE, 0, 0],
                    };
                }
                let share = if (w[0] >> 8) & 1 != 0 {
                    let f = id_of(w[1], w[2]);
                    if !plain_name(&f) || !fs::exists(&format!("{}/{f}", self.files_root(&id))) {
                        return [E_INVALID, 0, 0];
                    }
                    Some(f)
                } else {
                    None
                };
                let Some(picker) = self.picker_id() else { return [E_NOHANDLER, 0, 0] };
                println!("[progmgr] {id} {}: the picker starts", if share.is_some() { "shares a file" } else { "asks for a photo" });
                self.picked.retain(|p| p.0 != id);
                self.pick = Some((id, share));
                return self.app_launch(&picker);
            }
            OP_PICK_WHAT | OP_PICK_DONE | OP_SHARE_AT => {
                let Some(ix) = self.sender_inst(sender) else { return [E_NOAPP, 0, 0] };
                if !self.program(&self.insts[ix].program).is_some_and(|m| m.picker) {
                    return [E_REFUSED, 0, 0];
                }
                let Some((from, share)) = self.pick.clone() else { return [E_STATE, 0, 0] };
                return match w[0] & 0xFF {
                    OP_PICK_WHAT if w[1] == 1 => {
                        let name = self.program(&from).map_or_else(|| from.clone(), |m| m.name.clone());
                        let (a, b) = pack(&name);
                        [OK, a, b]
                    }
                    OP_PICK_WHAT => [OK, share.is_some() as u64, 0],
                    OP_SHARE_AT => match self.share_targets(&from).get(w[1] as usize) {
                        Some(t) => {
                            let s = if (w[0] >> 8) & 1 != 0 { self.program(t).map_or_else(|| t.clone(), |m| m.name.clone()) } else { t.clone() };
                            let (a, b) = pack(&s);
                            [OK, a, b]
                        }
                        None => [E_NOAPP, 0, 0],
                    },
                    _ => [self.pick_done(&id_of(w[1], w[2])), 0, 0],
                };
            }
            OP_TO_BACK => {
                let Some(ix) = self.sender_inst(sender) else { return [E_NOAPP, 0, 0] };
                let (id, ab) = (self.insts[ix].program.clone(), self.insts[ix].ability);
                return [self.switch(&id, ab, ST_BACKGROUND), 0, 0];
            }
            tile::OP_SET => {
                // (an app's own tile: whose it is comes from who calls, never from the call)
                let Some(ix) = self.sender_inst(sender) else { return [E_NOAPP, 0, 0] };
                let id = self.insts[ix].program.clone();
                return self.tiles.set(&id, sender, w);
            }
            tile::OP_GET | tile::OP_SEQ => {
                let allowed = self.sender_inst(sender).and_then(|ix| self.program(&self.insts[ix].program)).is_some_and(|m| m.launcher || m.desktop);
                if !allowed {
                    return [E_REFUSED, 0, 0];
                }
                return if w[0] & 0xFF == tile::OP_SEQ { self.tiles.seq() } else { self.tiles.get(&id_of(w[1], w[2]), ((w[0] >> 8) & 0xFFFF) as usize) };
            }
            OP_APP_AT | OP_APP_NAME | OP_APP_ICON | OP_APP_WIDGET | OP_APP_LAUNCH | OP_RECENT_AT | OP_APP_CLOSE | OP_APP_REMOVE => {
                // the launcher's (and the desktop's): which apps there are, and starting one; Settings may see which apps there are, not start or close them
                let listing = matches!(w[0] & 0xFF, OP_APP_AT | OP_APP_NAME | OP_APP_ICON | OP_APP_WIDGET);
                let allowed = self.sender_inst(sender).and_then(|ix| self.program(&self.insts[ix].program)).is_some_and(|m| m.launcher || m.desktop || (listing && m.settings));
                if !allowed {
                    return [E_REFUSED, 0, 0];
                }
                let op = w[0] & 0xFF;
                if op == OP_APP_AT {
                    return match self.app_at(w[1] as usize) {
                        Some(m) => {
                            let (a, b) = pack(&m.id);
                            [OK, a, b]
                        }
                        None => [E_NOAPP, 0, 0],
                    };
                }
                if op == OP_RECENT_AT {
                    return match self.running_apps().get(w[1] as usize) {
                        Some(&(task, n)) => [OK, task, n as u64],
                        None => [E_NOAPP, 0, 0],
                    };
                }
                let id = id_of(w[1], w[2]);
                if op == OP_APP_REMOVE {
                    return [if w[0] >> 8 & 1 == 1 { self.removable(&id) } else { self.uninstall(&id) }, 0, 0];
                }
                if op == OP_APP_CLOSE {
                    let Some(ab) = self.program(&id).and_then(Self::app_ability) else { return [E_NOAPP, 0, 0] };
                    return [self.stop(&id, ab, ticks()), 0, 0];
                }
                if op == OP_APP_ICON {
                    let Some(p) = self.programs.iter().find(|p| p.m.id == id) else { return [E_NOAPP, 0, 0] };
                    let mut b = [0u8; 16];
                    let rest = p.icon.get((w[0] >> 8) as usize..).unwrap_or(&[]);
                    let n = rest.len().min(16);
                    b[..n].copy_from_slice(&rest[..n]);
                    let word = |k: usize| u64::from_le_bytes(core::array::from_fn(|i| b[k + i]));
                    return [OK, word(0), word(8)];
                }
                if op == OP_APP_WIDGET {
                    let Some(p) = self.programs.iter().find(|p| p.m.id == id) else { return [E_NOAPP, 0, 0] };
                    return [OK, p.widget.0 as u64, p.widget.1 as u64];
                }
                if op == OP_APP_NAME {
                    return match self.program(&id).filter(|m| Self::app_ability(m).is_some() && !self.app_blocked(&m.id)) {
                        Some(m) => {
                            let (a, b) = pack(&m.name);
                            [OK, a, b]
                        }
                        None => [E_NOAPP, 0, 0],
                    };
                }
                return self.app_launch(&id);
            }
            OP_INTENT_ACK => {
                if let Some(ix) = self.sender_inst(sender) {
                    self.insts[ix].mail_busy = false;
                    self.pump(ix);
                }
                return [OK, 0, 0];
            }
            OP_SUSPENDED => {
                if let Some(ix) = self.sender_inst(sender) {
                    if self.insts[ix].state == ST_SUSPENDED {
                        // (the reply is sent from the kernel's side while it is frozen: it reads it when it goes on)
                        let r = svc(FREEZE, ADMIN_SLOT as u64, sender, 1, 0, 0)[0] as i64;
                        self.insts[ix].frozen = r > 0;
                    }
                }
                return [OK, 0, 0];
            }
            _ => {}
        }
        if w[0] != OP_SAVE {
            return [E_REFUSED, 0, 0];
        }
        match self.insts.iter_mut().find(|i| i.child.as_ref().is_some_and(|c| c.id() as u64 == sender)) {
            Some(i) => {
                i.saved = Some((w[1], w[2]));
                [OK, 0, 0]
            }
            None => [E_NOAPP, 0, 0],
        }
    }

    // ---- notifications (notifications.rs) ----

    /// The notification board is made when it is first needed, not at the start: the console of a session puts the display endpoint into the manager's slot 3 a moment
    /// after the manager starts, and that slot must still be free (a desktop's own programs have to wait for the display anyway).
    fn ensure_nboard(&mut self) -> bool {
        if !self.nboard.is_null() {
            return true;
        }
        let slot = shm_create(1);
        let base = if slot >= 0 { map_anywhere(slot as u64, true) } else { slot };
        if base < 0 {
            return false;
        }
        self.nboard = base as usize as *mut u8;
        self.nboard_slot = slot as u64;
        true
    }

    /// Write the notifications into the page the shade reads: most important first, the newest first among equals. The sequence number is odd while it is written.
    fn publish_notifs(&mut self) {
        if !self.ensure_nboard() {
            return;
        }
        self.notifs.sort_by(|a, b| b.prio.cmp(&a.prio).then(b.seq.cmp(&a.seq)));
        // SAFETY: `nboard` is one mapped, writable page of 4096 bytes; the header and `NB_MAX` records fit (checked in `msg`); only the manager writes it.
        let page = unsafe { core::slice::from_raw_parts_mut(self.nboard, 4096) };
        // SAFETY: the first word of the page, 4-aligned; atomic since the shade reads it while it is written.
        let seq = unsafe { &*(self.nboard as *const AtomicU32) };
        let s = seq.load(Ordering::Relaxed);
        seq.store(s | 1, Ordering::Release);
        let n = self.notifs.len().min(NB_MAX);
        page[4..8].copy_from_slice(&(n as u32).to_le_bytes());
        for (i, x) in self.notifs.iter().take(NB_MAX).enumerate() {
            let r = &mut page[NB_HEADER + i * NB_RECORD..NB_HEADER + (i + 1) * NB_RECORD];
            r.fill(0);
            r[NB_ID..NB_ID + 4].copy_from_slice(&x.id.to_le_bytes());
            r[NB_PRIO] = x.prio;
            r[NB_FLAGS] = x.ongoing as u8;
            r[NB_TITLE_LEN] = x.title.len() as u8;
            r[NB_TEXT_LEN] = x.text.len() as u8;
            r[NB_APP..NB_APP + x.app.len().min(16)].copy_from_slice(&x.app.as_bytes()[..x.app.len().min(16)]);
            r[NB_TITLE..NB_TITLE + x.title.len()].copy_from_slice(x.title.as_bytes());
            r[NB_TEXT..NB_TEXT + x.text.len()].copy_from_slice(x.text.as_bytes());
            r[NB_TIME..NB_TIME + 8].copy_from_slice(&x.time.to_le_bytes());
            r[NB_SEQ..NB_SEQ + 4].copy_from_slice(&x.seq.to_le_bytes());
        }
        seq.store((s | 1).wrapping_add(1), Ordering::Release);
        thread::wake_word(seq, 8);
    }

    /// Remove the oldest notification that is not ongoing (of `app` if given): false if there is none.
    fn drop_oldest(&mut self, app: Option<&str>) -> bool {
        let pos = self.notifs.iter().enumerate().filter(|(_, n)| !n.ongoing && app.is_none_or(|a| n.app == a)).min_by_key(|(_, n)| n.seq).map(|(i, _)| i);
        match pos {
            Some(i) => {
                self.notifs.remove(i);
                true
            }
            None => false,
        }
    }

    fn notify_post(&mut self, sender: u64, w: [u64; 3]) -> [u64; 3] {
        let Some(ix) = self.sender_inst(sender) else { return [E_REFUSED, 0, 0] };
        let app = self.insts[ix].program.clone();
        let draft = self.drafts.iter().position(|d| d.0 == sender).map(|p| self.drafts.remove(p).1);
        if !self.may(&app, 2) {
            return [E_REFUSED, 0, 0];
        }
        let Some(d) = draft else { return [E_INVALID, 0, 0] };
        if self.blocked.iter().any(|b| *b == app) {
            return [E_BLOCKED, 0, 0];
        }
        let (id, prio, ongoing) = (((w[0] >> 8) & 0xFFFF_FFFF) as u32, ((w[0] >> 40) & 3) as u8, (w[0] >> 42) & 1 != 0);
        let (action, data) = (d.text(F_ACTION), d.text(F_DATA));
        // a tap that starts an intent must name an action the poster itself handles: a notification is no way to send an application's intents somewhere else
        let tap = if action.is_empty() {
            None
        } else if self.program(&app).is_some_and(|m| m.handles.iter().any(|h| h.action == action)) && metallium_map::action_ok(&action) {
            Some((action, data))
        } else {
            return [E_INVALID, 0, 0];
        };
        let title = d.text(F_TITLE);
        if title.is_empty() {
            return [E_INVALID, 0, 0];
        }
        let replaced = self.notifs.iter().position(|n| n.app == app && n.id == id);
        if let Some(p) = replaced {
            self.notifs.remove(p);
        } else {
            if self.notifs.iter().filter(|n| n.app == app).count() >= MAX_PER_APP && !self.drop_oldest(Some(&app)) {
                return [E_BUSY, 0, 0];
            }
            if self.notifs.len() >= NB_MAX && !self.drop_oldest(None) {
                return [E_BUSY, 0, 0];
            }
        }
        self.nposted = self.nposted.wrapping_add(1);
        let time = metallium_programs::time::SystemTime::now().map_or(0, |t| t.unix_secs());
        self.notifs.push(Notif { app, id, prio, ongoing, title, text: d.text(F_TEXT), time, seq: self.nposted, tap });
        self.publish_notifs();
        [OK, 0, 0]
    }

    fn notify_cancel(&mut self, sender: u64, w: [u64; 3]) -> [u64; 3] {
        let Some(ix) = self.sender_inst(sender) else { return [E_REFUSED, 0, 0] };
        let (app, id) = (self.insts[ix].program.clone(), ((w[0] >> 8) & 0xFFFF_FFFF) as u32);
        let before = self.notifs.len();
        self.notifs.retain(|n| !(n.app == app && n.id == id));
        if self.notifs.len() != before {
            self.publish_notifs();
        }
        [OK, 0, 0]
    }

    /// Remove an application's notifications (all, or only the ongoing ones: those that die with the instance that posted them).
    fn drop_notifs(&mut self, app: &str, only_ongoing: bool) {
        let before = self.notifs.len();
        self.notifs.retain(|n| !(n.app == app && (n.ongoing || !only_ongoing)));
        if self.notifs.len() != before {
            self.publish_notifs();
        }
    }

    fn unpack_name(w: [u64; 3]) -> String {
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&w[1].to_le_bytes());
        b[8..].copy_from_slice(&w[2].to_le_bytes());
        let n = b.iter().position(|&c| c == 0).unwrap_or(16);
        String::from_utf8_lossy(&b[..n]).into_owned()
    }

    /// Dismiss (the user swiped it away) or tap (the user pressed it): an ongoing one stays; a tap sends the poster its intent, or brings it to the front.
    fn notify_dismiss(&mut self, w: [u64; 3], tapped: bool) -> [u64; 3] {
        let (app, id) = (Self::unpack_name(w), ((w[0] >> 8) & 0xFFFF_FFFF) as u32);
        let Some(p) = self.notifs.iter().position(|n| n.app == app && n.id == id) else { return [E_NOAPP, 0, 0] };
        if tapped {
            let tap = self.notifs[p].tap.clone();
            let mut r = [OK, 0, 0];
            match tap {
                Some((action, data)) => {
                    let mut draft = Draft::default();
                    for (f, text) in [(F_ACTION, action.as_str()), (F_TARGET, app.as_str()), (F_DATA, data.as_str())] {
                        for (c, x, y) in chunks(text.as_bytes()) {
                            draft.put(f, c, x, y);
                        }
                    }
                    self.drafts.retain(|x| x.0 != u64::MAX);
                    self.drafts.push((u64::MAX, draft));
                    r = self.intent_send(u64::MAX, true, true);
                }
                None => {
                    if self.inst(&app, 0).is_none_or(|ix| !self.running(&self.insts[ix])) {
                        r = self.start(&app, 0, 0);
                    }
                    if r[0] == OK {
                        r = [self.switch(&app, 0, ST_FOREGROUND), 0, 0];
                    }
                }
            }
            if r[0] != OK {
                return r;
            }
        } else if self.notifs[p].ongoing {
            return [E_REFUSED, 0, 0];
        }
        if let Some(p) = self.notifs.iter().position(|n| n.app == app && n.id == id) {
            if !(tapped && self.notifs[p].ongoing) {
                self.notifs.remove(p);
                self.publish_notifs();
            }
        }
        [OK, 0, 0]
    }

    fn notify_block(&mut self, w: [u64; 3]) -> [u64; 3] {
        let app = Self::unpack_name(w);
        if app.is_empty() || self.program(&app).is_none() {
            return [E_NOAPP, 0, 0];
        }
        if (w[0] >> 8) & 1 != 0 {
            if !self.blocked.contains(&app) {
                self.blocked.push(app.clone());
            }
            self.drop_notifs(&app, false);
        } else {
            self.blocked.retain(|b| *b != app);
        }
        let _ = fs::write(BLOCKED_PATH, self.blocked.join("\n").as_bytes());
        [OK, 0, 0]
    }

    /// The message calls (`msg.rs`): BEGIN, PART and the intent send, from a program (`privileged` false) or a shell client on the control endpoint.
    fn msg_call(&mut self, sender: u64, privileged: bool, w: [u64; 3]) -> [u64; 3] {
        let pos = self.drafts.iter().position(|d| d.0 == sender);
        match w[0] & 0xFF {
            OP_MSG_BEGIN => {
                match pos {
                    Some(p) => self.drafts[p].1 = Draft::default(),
                    None if self.drafts.len() >= MAX_DRAFTS => return [E_BUSY, 0, 0],
                    None => self.drafts.push((sender, Draft::default())),
                }
                [OK, 0, 0]
            }
            OP_MSG_PART => match pos {
                Some(p) if self.drafts[p].1.put((w[0] >> 8) & 0xFF, (w[0] >> 16) & 0xFF, w[1], w[2]) => [OK, 0, 0],
                _ => [E_INVALID, 0, 0],
            },
            OP_INTENT_SEND => self.intent_send(sender, privileged, (w[0] >> 8) & 1 != 0),
            _ => [E_REFUSED, 0, 0],
        }
    }

    /// Deliver the sender's draft as an intent. The sender must have declared the action (`sends`), unless the intent is for its own program or comes from the shell; the receiver must
    /// have declared it (`handles`), and it is the ability that declaration names that gets it, whatever the sender knows or says about the receiver.
    fn intent_send(&mut self, sender: u64, privileged: bool, foreground: bool) -> [u64; 3] {
        let Some(pos) = self.drafts.iter().position(|d| d.0 == sender) else { return [E_INVALID, 0, 0] };
        let (_, d) = self.drafts.remove(pos);
        let action = d.text(F_ACTION);
        if !metallium_map::action_ok(&action) {
            return [E_INVALID, 0, 0];
        }
        let from_ix = self.sender_inst(sender);
        if !privileged && from_ix.is_none() {
            return [E_REFUSED, 0, 0];
        }
        let from = from_ix.map_or_else(|| String::from("shell"), |ix| self.insts[ix].program.clone());
        let explicit = d.text(F_TARGET);
        // who may send what is checked before anything about the receivers is revealed
        if !privileged && explicit != from && !self.program(&from).is_some_and(|m| m.sends.iter().any(|a| *a == action)) {
            return [E_REFUSED, 0, 0];
        }
        let handler = |p: &Program| p.m.handles.iter().find(|h| h.action == action).map(|h| (p.m.id.clone(), h.ability.clone()));
        let found = if explicit.is_empty() { self.programs.iter().find_map(handler) } else { self.programs.iter().find(|p| p.m.id == explicit).and_then(handler) };
        let Some((tid, tability)) = found else { return [E_NOHANDLER, 0, 0] };
        let Some(ab) = self.program(&tid).and_then(|m| m.abilities.iter().position(|a| a.name == tability)) else { return [E_NOHANDLER, 0, 0] };
        let mut started = false;
        let ix = match self.inst(&tid, ab) {
            Some(ix) if self.running(&self.insts[ix]) => ix,
            _ => {
                let r = self.start(&tid, ab, 0);
                if r[0] != OK {
                    return [E_FAILED, r[0], 0];
                }
                started = true;
                match self.inst(&tid, ab) {
                    Some(ix) => ix,
                    None => return [E_FAILED, 0, 0],
                }
            }
        };
        if self.insts[ix].inbox.len() >= MAX_INBOX {
            return [E_BUSY, 0, 0];
        }
        self.insts[ix].inbox.push(Pending { action, data: d.text(F_DATA), from, extras: (d.nums[0], d.nums[1]), foreground });
        self.pump(ix);
        [OK, started as u64, 0]
    }

    /// Put the next waiting intent into the ability's mailbox, if the mailbox is free and the ability is there to read it: a suspended one is resumed first, and one asked to come to the
    /// foreground is brought there. An intent the ability never acknowledges is given up after `MAIL_TIMEOUT` ticks.
    fn pump(&mut self, ix: usize) {
        let now = ticks();
        if self.insts[ix].mail_busy {
            if now.saturating_sub(self.insts[ix].mail_at) <= MAIL_TIMEOUT {
                return;
            }
            println!("[progmgr] {}: an intent was not acknowledged, dropping it", self.insts[ix].program);
            self.insts[ix].mail_busy = false;
        }
        if self.insts[ix].inbox.is_empty() || self.insts[ix].child.is_none() || self.insts[ix].state == ST_DESTROYING {
            return;
        }
        let (id, ab, entry) = (self.insts[ix].program.clone(), self.insts[ix].ability, self.insts[ix].entry);
        // (first the ability is made ready, then the intent is written: it must find itself in the state the sender asked for when it reads it)
        if self.insts[ix].state == ST_SUSPENDED {
            let _ = self.suspend(&id, ab, false);
        }
        let p = self.insts[ix].inbox.remove(0);
        if p.foreground {
            let _ = self.switch(&id, ab, ST_FOREGROUND);
        }
        let mut mail = [0u8; MAIL_SIZE];
        let (a, from, data) = (p.action.as_bytes(), p.from.as_bytes(), p.data.as_bytes());
        mail[M_ACTION_LEN] = a.len().min(MAX_ACTION) as u8;
        mail[M_DATA_LEN] = data.len().min(MAX_DATA) as u8;
        mail[M_FROM_LEN] = from.len().min(16) as u8;
        mail[M_FLAGS] = p.foreground as u8;
        mail[M_ACTION..M_ACTION + a.len().min(MAX_ACTION)].copy_from_slice(&a[..a.len().min(MAX_ACTION)]);
        mail[M_FROM..M_FROM + from.len().min(16)].copy_from_slice(&from[..from.len().min(16)]);
        mail[M_DATA..M_DATA + data.len().min(MAX_DATA)].copy_from_slice(&data[..data.len().min(MAX_DATA)]);
        mail[M_EXTRA0..M_EXTRA0 + 8].copy_from_slice(&p.extras.0.to_le_bytes());
        mail[M_EXTRA1..M_EXTRA1 + 8].copy_from_slice(&p.extras.1.to_le_bytes());
        // SAFETY: the mailbox of `entry` lies inside the board page (`MAIL_BASE + ENTRIES * MAIL_SIZE <= 4096`, checked when `msg` is compiled), and nobody but the manager writes it.
        unsafe { core::ptr::copy_nonoverlapping(mail.as_ptr(), self.board.add(MAIL_BASE + entry * MAIL_SIZE), MAIL_SIZE) };
        self.insts[ix].mail_n = self.insts[ix].mail_n.wrapping_add(1).max(1);
        self.word(entry, O_INTENT).store(self.insts[ix].mail_n, Ordering::Release);
        let seq = self.word(entry, O_SEQ);
        seq.fetch_add(1, Ordering::Release);
        thread::wake_word(seq, 8);
        self.insts[ix].mail_busy = true;
        self.insts[ix].mail_at = now;
    }

    /// What a shell client asks on the control endpoint besides the program manager's own ops (`msg.rs`).
    fn shell_call(&mut self, sender: u64, w: [u64; 3]) -> [u64; 3] {
        match w[0] & 0xFF {
            OP_MSG_BEGIN | OP_MSG_PART | OP_INTENT_SEND => self.msg_call(sender, true, w),
            OP_NOTIF_DISMISS => self.notify_dismiss(w, false),
            OP_NOTIF_TAP => self.notify_dismiss(w, true),
            OP_NOTIF_BLOCK => self.notify_block(w),
            OP_LOCALE_SET => self.set_locales(sender),
            _ => [E_REFUSED, 0, 0],
        }
    }

    fn sender_inst(&self, sender: u64) -> Option<usize> {
        self.insts.iter().position(|i| i.child.as_ref().is_some_and(|c| c.id() as u64 == sender))
    }

    /// A provider registers its service: its manifest says it provides it, and the slot it names holds an endpoint that *it* made, which it granted with the right to send and to
    /// pass on but not to receive. (The slot number is the provider's word; the manager's own table also holds its control endpoint and more, so the claim is checked against
    /// the kernel's view: what the slot is, and who made it.)
    fn svc_register(&mut self, sender: u64, w: [u64; 3]) -> [u64; 3] {
        let Some(ix) = self.sender_inst(sender) else { return [E_NOAPP, 0, 0] };
        let name = unpack_name(w[1], w[2]);
        let Some(version) = self.program(&self.insts[ix].program).and_then(|m| m.provides.iter().find(|p| p.name == name)).map(|p| p.version) else { return [E_REFUSED, 0, 0] };
        let slot = (w[0] >> 8) & 0xFF;
        let me = svc(SYSINFO, 8, 0, 0, 0, 0)[1];
        let cap = svc(SYSINFO, 10, me | slot << 16, 0, 0, 0);
        let (kind, obj, rights) = (cap[1], cap[2], cap[3]);
        let made_by = if cap[0] == 0 && kind == 1 { svc(SYSINFO, 12, 1 | obj << 8, 0, 0, 0)[5] } else { u64::MAX };
        if cap[0] != 0 || kind != 1 || made_by != sender || rights & 0b101 != 0b101 || rights & 0b010 != 0 {
            // (an endpoint of its own that was granted with the wrong rights is let go; anything else may be the manager's own and is left alone)
            if kind == 1 && made_by == sender {
                let _ = revoke_self(slot);
            }
            return [E_REFUSED, 0, 0];
        }
        if let Some(old) = self.services.iter().position(|s| s.name == name) {
            let o = self.services.remove(old);
            if o.slot != slot {
                let _ = revoke_self(o.slot);
            }
        }
        self.services.push(Svc { name, version, slot, provider: sender });
        [OK, 0, 0]
    }

    /// A program asks for a connection to a service: it must have declared that it uses it, and the provider must be of at least the version it declared (or asked for). It gets a
    /// send-only copy of the provider's endpoint, in the first free slot of its table.
    fn svc_connect(&mut self, sender: u64, w: [u64; 3]) -> [u64; 3] {
        let Some(ix) = self.sender_inst(sender) else { return [E_NOAPP, 0, 0] };
        let name = unpack_name(w[1], w[2]);
        let Some(declared) = self.program(&self.insts[ix].program).and_then(|m| m.uses.iter().find(|u| u.name == name)).map(|u| u.version) else { return [E_REFUSED, 0, 0] };
        let need = declared.max(((w[0] >> 16) & 0xFFFF) as u32);
        let Some(s) = self.services.iter().find(|s| s.name == name) else { return [E_UNAVAIL, 0, 0] };
        if s.version < need {
            return [E_VERSION, 0, s.version as u64];
        }
        match ipc::grant(s.slot, sender, 1 /* send only */) {
            Ok(slot) => [OK, slot, s.version as u64],
            Err(_) => [E_FAILED, 0, 0],
        }
    }

    /// The provider is gone (its endpoint ended with it): the registry forgets what it provided and lets go of the manager's copy.
    fn drop_services(&mut self, provider: u64) {
        for s in self.services.iter().filter(|s| s.provider == provider) {
            let _ = revoke_self(s.slot);
        }
        self.services.retain(|s| s.provider != provider);
    }

    fn supervise(&mut self, now: u64) {
        self.run_tasks(now);
        if !self.trials.is_empty() {
            self.watch_trials(now);
        }
        if !self.bundles.is_empty() {
            self.drop_bundles();
        }
        let mut i = 0;
        while i < self.role_wait.len() {
            let (task, at, role) = self.role_wait[i];
            if !self.insts.iter().any(|x| x.child.as_ref().is_some_and(|c| c.id() as u32 == task)) {
                self.role_wait.remove(i); // (it ended)
            } else if now >= at {
                match DISPLAY.call([97 | role << 24, task as u64, 0]) {
                    Ok(x) if x[0] == 0 => {
                        println!("[progmgr] role {role} given (task {task})");
                        self.role_wait.remove(i);
                    }
                    _ => {
                        self.role_wait[i].1 = now + 50;
                        i += 1;
                    }
                }
            } else {
                i += 1;
            }
        }
        for ix in 0..self.insts.len() {
            if self.insts[ix].mail_busy || !self.insts[ix].inbox.is_empty() {
                self.pump(ix); // (a mailbox that waited too long is freed; an intent for an ability that has just started is delivered)
            }
            if let Some(c) = &self.insts[ix].child {
                match c.try_wait() {
                    Ok(None) => {
                        if self.insts[ix].state == ST_DESTROYING && now >= self.insts[ix].kill_at {
                            println!("[progmgr] {}: no answer to on_destroy, killing it", self.insts[ix].program);
                            let _ = c.kill();
                        }
                    }
                    Ok(Some(status)) => self.ended(ix, status.0, now),
                    Err(_) => self.ended(ix, u64::MAX, now),
                }
            } else if self.insts[ix].restart_at.is_some_and(|t| now >= t) {
                self.insts[ix].restart_at = None;
                if self.launch(ix).is_err() {
                    if DISPLAY.call([0, 0, 0]).is_err() {
                        // (the window service was built again and the session has no display yet: not a crash, asked again in half a second. Counted as one,
                        // the desktop's programs that died with the old service were given up on before the new one was there)
                        self.insts[ix].restart_at = Some(now + 50);
                    } else {
                        self.crashed(ix, now);
                    }
                }
            }
        }
    }

    fn ended(&mut self, ix: usize, code: u64, now: u64) {
        // the compositor drops the task's windows now: a restart may get the same task number, and its old windows must not stay behind
        self.insts[ix].frozen = false; // (its threads are gone; a restart starts free)
        self.insts[ix].reclaimed = false;
        if let Some(c) = self.insts[ix].child.take() {
            self.drop_services(c.id() as u64);
            self.drafts.retain(|d| d.0 != c.id() as u64);
        }
        self.insts[ix].mail_busy = false; // (what was in the mailbox died with the instance)
        let app = self.insts[ix].program.clone();
        self.went_back(ix);
        self.drop_notifs(&app, true); // (an ongoing notification belongs to the instance that posted it)
        self.insts[ix].last_exit = code;
        let entry = self.insts[ix].entry;
        if let Some((tid, _)) = self.insts[ix].task.take() {
            // a task's run is over, whatever way: it is not restarted (the next time it is due it runs again)
            let last = if self.insts[ix].timed_out { LAST_TIMED_OUT } else if self.insts[ix].state == ST_DESTROYING { LAST_CANCELLED } else if code == 0 { LAST_DONE } else { LAST_CRASHED };
            println!("[progmgr] {app}: task run {tid} over ({})", ["", "done", "out of time", "crashed", "", "cancelled"][last as usize]);
            if let Some(s) = self.scheds.iter_mut().find(|s| s.program == app && s.id == tid) {
                s.last = last;
            }
            self.insts[ix].inbox.clear();
            self.insts[ix].state = ST_STOPPED;
            self.set_state(entry, ST_STOPPED);
            return;
        }
        if self.insts[ix].state == ST_DESTROYING || code == 0 {
            println!("[progmgr] {} ended (exit {code})", self.insts[ix].program);
            self.insts[ix].inbox.clear(); // (intents for an instance that is gone with an intended stop; after a crash they wait for the restart)
            self.insts[ix].state = ST_STOPPED;
            self.set_state(entry, ST_STOPPED);
            if core::mem::take(&mut self.insts[ix].relaunch) {
                if core::mem::take(&mut self.insts[ix].relaunch_bg) {
                    self.insts[ix].state = ST_BACKGROUND; // (`launch` starts a background instance in the background)
                }
                self.insts[ix].restart_at = Some(now + 1);
            }
        } else {
            println!("[progmgr] {} crashed (exit {code:#x})", self.insts[ix].program);
            self.crashed(ix, now);
        }
    }

    fn crashed(&mut self, ix: usize, now: u64) {
        let id = self.insts[ix].program.clone();
        let gives_up = {
            let i = &mut self.insts[ix];
            i.crashes.retain(|&t| now.saturating_sub(t) < CRASH_WINDOW);
            i.crashes.push(now);
            i.crashes.len() > MAX_CRASHES
        };
        if gives_up && self.trials.iter().any(|t| t.0 == id) && self.rollback(&id, true) == OK {
            // an update that crashes over and over on trial goes back to the version before, which starts again in its place
            let i = &mut self.insts[ix];
            i.crashes.clear();
            i.restarts = 0;
            i.saved = None;
            i.restart_at = Some(now + 1);
            return;
        }
        let i = &mut self.insts[ix];
        if i.crashes.len() > MAX_CRASHES {
            println!("[progmgr] {} keeps crashing: giving up", i.program);
            i.state = ST_FAILED;
            let e = i.entry;
            self.set_state(e, ST_FAILED);
        } else {
            i.restarts += 1;
            i.restart_at = Some(now + 1);
        }
    }
}

program!("progmgr", |_c| {
    println!("[progmgr] starting");
    let board_slot = shm_create(1);
    let program_ep = Endpoint::create(FACTORY);
    let base = if board_slot >= 0 { map_anywhere(board_slot as u64, true) } else { board_slot };
    let (Ok(program_ep), true) = (program_ep, base >= 0) else {
        println!("[progmgr] cannot set up (board {board_slot}, mapping {base})");
        return 1;
    };
    // who may sign programs and whether unsigned ones are allowed: both files are in the read-only system image. A missing or
    // unreadable trust store trusts nobody; an unreadable policy is the strict one.
    let keys = fs::read_to_string("/system/etc/program-keys").ok().and_then(|t| metallium_map::parse_keys(&t).ok()).unwrap_or_default();
    let policy = fs::read_to_string("/system/etc/program-policy").ok().and_then(|t| metallium_map::parse_policy(&t).ok()).unwrap_or_default();
    println!("[progmgr] {} trusted signing keys, unsigned programs {}", keys.len(), if policy.allow_unsigned { "allowed (developer mode)" } else { "not allowed" });
    let child = {
        let mut a = metallium_programs::env::args().skip(1);
        (a.next().as_deref() == Some("child")).then(|| {
            let bits = a.next().and_then(|b| b.parse().ok()).unwrap_or(u64::MAX);
            (bits, a.next().unwrap_or_default().split(',').filter(|s| !s.is_empty()).map(String::from).collect())
        })
    };
    let mut m = Mgr { child, board_slot: board_slot as u64, shared: shared::Shared::default(), tiles: tile::Tiles::default(), board: base as usize as *mut u8, program_ep, services: Vec::new(), drafts: Vec::new(), role_wait: Vec::new(), notifs: Vec::new(), nboard: core::ptr::null_mut(), nboard_slot: 0, nposted: 0, blocked: fs::read_to_string(BLOCKED_PATH).map(|t| t.lines().map(String::from).filter(|l| !l.is_empty()).collect()).unwrap_or_default(), programs: Vec::new(), found: Vec::new(), insts: Vec::new(), scheds: Vec::new(), next_task: None, locales: fs::read_to_string(LOCALE_PATH).ok().filter(|t| l10n::locales_ok(t.trim())).map_or_else(|| String::from("en"), |t| String::from(t.trim())), lseq: 0, bundles: Vec::new(), trials: Vec::new(), front: None, recent: Vec::new(), prompts: Vec::new(), pick: None, picked: Vec::new(), keys, policy };
    process::set_capabilities(SPAWN, FACTORY);
    // a package pushed from a debugging host (`<id>.dev` beside its copy: user/src/programs.rs, `DevPush`) lasts until the manager starts again: then the installed one is back
    if let Ok(list) = fs::read_dir("/data/programs") {
        for e in list {
            if let Some(id) = e.name.strip_suffix(".dev") {
                let _ = fs::remove_file(&pkg_path(id));
                let _ = fs::remove_file(&format!("/data/programs/{id}.dev"));
                println!("[progmgr] {id}: the pushed copy is dropped, the installed package is back");
            }
        }
    }
    // updates and rollbacks that a power cut or a crash interrupted are finished before anything is read (metallium_map::update)
    if let Ok(list) = fs::read_dir("/data/programs") {
        let mut ids: Vec<String> = Vec::new();
        for e in list {
            let n = e.name.trim_end_matches('/');
            if let Some(id) = ["new", "rb", "bad", "trial", "data"].iter().find_map(|x| n.strip_suffix(&format!(".{x}"))) {
                if !ids.iter().any(|i| i == id) {
                    ids.push(id.into());
                }
            }
        }
        for id in ids {
            m.recover(&id);
            if fs::metadata(&upd_path(&id, "trial")).is_ok() {
                m.trials.push((id, 0, ticks()));
            }
        }
    }
    // the installed programs are the packages in /data/programs
    if let Ok(list) = fs::read_dir("/data/programs") {
        for e in list {
            if let Some(id) = e.name.strip_suffix(".map").or_else(|| e.name.strip_suffix(".sys")) {
                let _ = m.load(id);
            }
        }
    }
    // the programs the image comes with (a desktop's, for one): `/system/etc/program-defaults`, one id a line, `id autostart` to start it too.
    // Installed once; one the user uninstalled stays uninstalled (a `.gone` note in /data/programs).
    let mut autostart: Vec<String> = Vec::new();
    if let Ok(t) = fs::read_to_string("/system/etc/program-defaults") {
        for line in t.lines().map(|l| l.split('#').next().unwrap_or("").trim()).filter(|l| !l.is_empty()) {
            let mut it = line.split_whitespace();
            let Some(id) = it.next() else { continue };
            if !m.programs.iter().any(|a| a.m.id == id) && fs::metadata(&format!("/data/programs/{id}.gone")).is_err() {
                let r = m.install(id);
                println!("[progmgr] default program {id}: {} (status {})", if r == OK { "installed" } else { "not installed" }, r);
            }
            if it.next() == Some("autostart") {
                autostart.push(id.into());
            }
        }
    }
    m.sched_load();
    println!("[progmgr] ready, {} programs installed", m.programs.len());
    // (a program that needs the display cannot start before the session's console has put the display endpoint into the manager's table, which happens a moment after the
    // manager is up: one that does not start is tried again every second for two minutes)
    let mut pending: Vec<String> = Vec::new();
    for id in autostart {
        let r = m.start(&id, 0, 0);
        println!("[progmgr] autostart {id}: {}", if r[0] == OK { "started" } else { "not started yet" });
        if r[0] != OK && r[0] != E_STATE {
            pending.push(id);
        }
    }
    let (mut retry_at, retry_until) = (ticks() + 100, ticks() + 12_000);
    // (a caller that asks for many things one after another, as a list of the programs is read, sends the next request just after its answer: listened for without
    // sleeping until the next tick has passed, or each request would cost a tick)
    let mut listen_until = 0;
    let mut tended = u64::MAX;
    // (a child's apps as last told to the session service: told again when they change)
    let (mut told, mut tell_at) = (None, 0);
    loop {
        let now = ticks();
        if m.child.is_some() && now >= tell_at {
            tell_at = now + 200;
            let apps = m.switchable();
            if told.as_ref() != Some(&apps) && Mgr::tell_apps(&apps) {
                told = Some(apps);
            }
        }
        if !pending.is_empty() && now >= retry_at {
            retry_at = now + 100;
            let ids = core::mem::take(&mut pending);
            for id in ids {
                let r = m.start(&id, 0, 0);
                if r[0] == OK {
                    println!("[progmgr] autostart {id}: started");
                } else if r[0] != E_STATE && now < retry_until {
                    pending.push(id);
                }
            }
        }
        loop {
            match CTL.try_recv() {
                Ok(Some(r)) => {
                    listen_until = now + 2;
                    let rep = if matches!(r.words[0] & 0xFF, OP_MSG_BEGIN | OP_MSG_PART | OP_INTENT_SEND | OP_NOTIF_DISMISS | OP_NOTIF_TAP | OP_NOTIF_BLOCK | OP_LOCALE_SET) { m.shell_call(r.sender, r.words) } else { m.control(r.words, now) };
                    if r.is_call {
                        let _ = ipc::reply(rep);
                    }
                }
                Ok(None) => break,
                Err(_) => return 0, // the control endpoint ended: shut down
            }
        }
        while let Ok(Some(r)) = m.program_ep.try_recv() {
            listen_until = now + 2;
            let rep = m.program_call(r.sender, r.words);
            if r.is_call {
                let _ = ipc::reply(rep);
            }
        }
        // (the rounds of looking after the programs are once a tick, however often the requests are looked for)
        if now != tended {
            tended = now;
            m.supervise(now);
            if now % 50 == 0 {
                m.relieve();
            }
        }
        if now < listen_until {
            metallium_programs::yield_now();
        } else {
            sleep(1);
        }
    }
});
