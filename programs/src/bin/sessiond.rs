#![no_std]
#![no_main]
extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use metallium_programs::ipc::{self, Endpoint};
use metallium_programs::process::{Child, Command};
use metallium_programs::*;

// The session service (docs/MULTIUSER-PLAN.md). It keeps the accounts and starts a user's session confined to the user's home.
//
// With a numeric argument (the screen task's id: the interactive boot) a session is a *program manager* confined to the user's home (`progmgr`: the user's own installed
// programs live in the home's `/programs`, whatever the user starts is confined to the same home), and slot 3 is the display endpoint (send, with the right to pass it on) that the
// manager hands to programs that ask for a display. The manager's control endpoint is made here and a send copy given to the parent (the conductor), which passes it to the screen task: that is how the console reaches the
// manager of the session that has the screen. Without the argument (`make session-test`) a session is `homeprobe`.
//
// Slot 0: its control endpoint (receive; whoever holds the send right is the login screen), slot 5: the endpoint factory, slot 6: the spawn capability (with file access),
// slot 4: the data store's endpoint (the right to create, unlock and lock encryption domains). Accounts are lines `uid:name:role` in `/data/accounts`, which only this program
// (unconfined) can see; there is no credential in them. A user's credential is the key slot of the user's encryption *domain* in the data store (domain = uid): logging in means
// unlocking the domain with the passphrase, and everything the user's session writes under `/data/home/<name>` is sealed under that domain's key; logging out locks it
// again, so the files of a user who is not logged in cannot be read by anyone, this program and the administrator included. A recovery key (shown once, when the account is
// made) opens the domain too and is how a forgotten passphrase is replaced.
//
// Protocol (three words a message): `BEGIN` names the action and the user, then the secret follows in chunks of 16 bytes (as for the data volume's lock):
//   BEGIN  w0 = 1 | action << 8 | role << 16 | acting session << 32, w1 w2 = the user name (up to 16 bytes, NUL padded); acting session 0: the session the sender logged in
//          (the window service's Add user: its own task logged its session in)
//   SECRET w0 = 2 | total length << 8 | offset << 24, w1 w2 = 16 bytes of the secret at `offset`; the last chunk runs the action
//   LOGOUT w0 = 3, w1 = session id
//   STATUS w0 = 4 -> [number of users, number of sessions, 0]
//   ACTIVE w0 = 5 -> [OK | session id << 8 | the session's program manager task << 24 | the parent's slot for its control endpoint << 40 (both 0 in test mode; the slot is in the *parent's* table: the conductor passes it on), w1 w2 = the user name (16 bytes, NUL padded)] of the newest live session, or [E_BAD, 0, 0] if there is none: the screen task asks it
//   FROM   w0 = 6, w1 = a task id -> as ACTIVE, for the session that task logged in (the login screen of a tty: the conductor hands that tty's console the session's manager), or [E_BAD, 0, 0]
//   LAST   w0 = 7 -> [OK, w1 w2 = the user name (16 bytes, NUL padded)] of whoever logged in last (kept across restarts in /data/lastuser), or [E_BAD, 0, 0]: a login screen may fill in the user name with it
//   LOOK   w0 = 8 | look << 8 -> [OK, 0, 0]: the look (accent, theme, text size, high contrast, packed in one word; older than `THEME_SET`) of the session the
//          sender logged in (a tty's screen task: its desktop sends it when the user changes it), or [E_BAD, 0, 0] if the sender has no session. Kept in /data/looks
//          (`name word` a line), outside the user's sealed files on purpose: the login screen is drawn with it before anyone has logged in. Nothing else is kept there.
//   LOOK_OF w0 = 9, w1 w2 = a user name -> [OK, look, 0], or [E_BAD, 0, 0] if that user never sent one: a login screen may draw itself with the last user's look
//          (ACTIVE: the screen task asks it after a login, to learn whose session has the screen (until each session has its own screen, the newest login has it)
//   ADMIN  w0 = 10 | task id << 8 -> [OK, 1 if the task belongs to the session of an administrator (it is the screen task that logged the session in, or a program started by that session's program manager), else 0, 0]: the compositor and the network service ask it before they let Settings change the clock or the address
//   CHILD  w0 = 19 | what << 8 | uid << 16: what the administrator allows a child's account (only the screen task, and `what` 0..=4 only when its session is an administrator's and
//          `uid` a child's): 0 GET -> [OK, the blocked bits (`LIMIT_*`), how many apps]; 1 SET, `w1` = the bits; 2 APP, `w1` = an index -> [OK | blocked << 8, the app's id];
//          3 NAME, `w1` = an index -> [OK, its name]; 4 BLOCK, `w1 w2` = an app's id, `uid` bit 16 set to allow it again; 5 MINE -> [OK, the blocked bits of the sender's own
//          session (0 for anyone but a child), 0]. Kept in /data/limits (`uid bits id,id` a line); a child with no line has everything in `LIMIT_ALL` blocked.
//   APPS   w0 = 20 | stage << 8: the apps of the session the sender logged in, as its program manager tells them (kept in /data/apps-UID, names only, for the
//          administrator, who cannot read the child's files): 0 begin, 1 an id (`w1 w2`), 2 that app's name, 3 end
//   NETCONF_GET w0 = 11 -> [OK | static << 8, w1 w2 = the address and mask, the gateway and name server (four IPv4 addresses as 32-bit words)]: the network address an administrator set by hand,
//          kept in /data/netconf; static 0 when it comes from DHCP. The network service asks once, when the first program uses it
//   NETCONF_SET w0 = 12, w1 w2 as above (both 0: DHCP) -> [OK, 0, 0]; only the network service (role 19) may, and only after it has checked an administrator asked
//   USERS  w0 = 13 | index << 8 -> [OK | uid << 8 | flags << 16, w1 w2 = the name (16 bytes, NUL padded)] of the account at `index` (0, 1, ... in the order they were made), or
//          [E_BAD, 0, 0] past the last; flags: bit 0 an administrator, bit 1 the user has a session now, bit 2 that session is the sender's (it logged it in), bit 3 a child: the Settings
//          app's list of users, through the compositor. Names and roles only: nothing about a credential.
// Actions: VERIFY (the screen task of a session: the secret is a passphrase; OK when it is the session's user's, E_LOGIN when not; changes nothing: the lock screen), CREATE (secret: the passphrase; reply w0 = status | uid << 8, w1 w2 = the recovery key: show it once), LOGIN (the passphrase; reply w1 = the session id),
// RESET (the 16 recovery-key bytes: opens the account's domain for a following SETPASS), SETPASS (the new passphrase: after a RESET, or by the user's own session `acting`),
// REMOVE (the user's own screen task, with the passphrase: the account is deleted for good and the machine restarts; see `ACT_REMOVE`),
// CHANGE (the user's own screen task, the task that logged the session in: the secret is the length of the current passphrase in one byte, the current passphrase, then the new one; the
// current one is checked against the domain's key slot first, so a session that is left open cannot have its passphrase taken over; the user name in BEGIN is not used).
/// The session's program manager's heap, in pages.
const MANAGER_HEAP_PAGES: u32 = 2048;
const OP_BEGIN: u64 = 1;
const OP_SECRET: u64 = 2;
const OP_LOGOUT: u64 = 3;
const OP_STATUS: u64 = 4;
const OP_ACTIVE: u64 = 5;
const OP_FROM: u64 = 6;
const OP_LAST: u64 = 7;
const OP_LOOK: u64 = 8;
const OP_LOOK_OF: u64 = 9;
const OP_ADMIN: u64 = 10;
const OP_NETCONF_GET: u64 = 11;
const OP_NETCONF_SET: u64 = 12;
const OP_USERS: u64 = 13;
/// The system's look (the window service's `Theme::pack` words), kept here so the login screen can show it before anybody is in: `THEME_SET` with the half in bits 8..16 (0: words 0 and 1, 1: words 2 and 3; the
/// look is kept once the second half is in), `THEME_GET` with the half asked for. Colours are no secret: anyone who can call the service may read and set them.
const OP_THEME_SET: u64 = 14;
const OP_THEME_GET: u64 = 15;
/// The machine's "USB control" switch (`POWER` op 3), remembered over restarts: `w0` = 16 | on << 8. Off until somebody turns it on. Only the screen task (the window
/// service, which takes the request from the Settings app alone) may set it; this service turns it on again when it starts.
const OP_USB_SET: u64 = 16;
/// "Internal storage access" (a computer on the cable may see the user's files), remembered per account: `w0` = 17 | action << 8 (0 off, 1 on, 2 asks) -> `[OK, on, 0]` for the
/// account of the session the sender logged in. Only the screen task.
const OP_FILES: u64 = 17;
/// The names of the accounts that left the switch on, one a line.
const FILES_FILE: &str = "/data/usb-files";
/// "Enable logs" (the log keeper writes the system log to files), for the whole machine and remembered: `w0` = 18 | action << 8 (0 off, 1 on, 2 asks) -> `[OK, on, 0]`. Off until
/// somebody turns it on. Only the screen task.
const OP_LOGS: u64 = 18;
/// There when it is on; the log keeper (`user/src/logd.rs`) looks for it.
const LOGS_FILE: &str = "/data/keep-logs";
/// The console's role: the screen task.
const CONSOLE_ROLE: u64 = 13;
/// The machine's time (a console only). Action (bits 8..16 of w0) 0: `w1` = the count of a clock that only counts (`proto::input::CLOCK_COUNTER`, which
/// the console hears from the input driver; 0: the machine has none). The seconds to add to it to have the time of day are kept here: while no wall clock
/// is set, it is set from the two; once it is, however it was set, the kept seconds are kept right. Reply `[OK, set now, time zone]`: the zone kept here
/// for the whole machine. Bit 1 of the middle word: the time is set by hand. Action 1: keep `w1` as the zone. Action 2: `w1` = 1 the time comes from the
/// network, 0 it is set by hand from now on (the kernel holds it, and does so again at each start). Action 3: set the time by hand to `w1` seconds since 1970.
/// Here and not in the console, which has no right to set the clock before anybody is logged in.
const OP_CLOCK: u64 = 21;
/// (the root of `/data`, which no program reaches)
const CLOCK_FILE: &str = "/data/clock-offset";
const ZONE_FILE: &str = "/data/time-zone";
/// There while the time is set by hand.
const MANUAL_FILE: &str = "/data/time-by-hand";
/// `SETTIME`'s third argument.
const TIME_BY_HAND: u64 = 1;
const TIME_LET_GO: u64 = 2;
/// The consoles of the other ttys (a second user's): they show the time as the first one does.
const TTY_CONSOLE_ROLE: u64 = 22;
const OP_CHILD: u64 = 19;
const OP_APPS: u64 = 20;
/// What can be taken from a child's account (a bit set: not allowed); 2 (installing from storage), 16 (uninstalling) and 32 (changing app permissions) are the program manager's alone to know.
const LIMIT_DEVELOPER: u64 = 1;
const LIMIT_USB_INSTALL: u64 = 4;
const LIMIT_USB_FILES: u64 = 8;
const LIMIT_ALL: u64 = 31;
const LIMITS_FILE: &str = "/data/limits";
const MAX_APPS: usize = 64;
/// The admin capability's slot here (`R_FREEZE` to hand on, `R_POWER` for the switch).
const ADMIN: u64 = 7;
const SYS_POWER: u64 = 42;
const SYS_CLOCK: u64 = 34;
const SYS_SETTIME: u64 = 45;
/// There when the switch is on (the root of `/data`, which no program reaches).
const USB_FILE: &str = "/data/usb-control";
const NETD_ROLE: u64 = 19;
const ACT_CREATE: u64 = 1;
const ACT_LOGIN: u64 = 2;
const ACT_RESET: u64 = 3;
const ACT_SETPASS: u64 = 4;
const ACT_CHANGE: u64 = 5;
const ACT_VERIFY: u64 = 6;
/// REMOVE: the account of the session the sender logged in is deleted for good, if the secret is its passphrase: its sessions end, its home and everything in it,
/// its encryption domain (the key), its name in the accounts and what the login screen kept of it go, and the machine restarts (with no account left, into the
/// setup screen). What is to go is written down first (`REMOVE_FILE`), so that a deletion cut short is finished at the next start.
const ACT_REMOVE: u64 = 7;
/// An account's role, in `/data/accounts` and in CREATE's role byte: a child adds and deletes no accounts, and cannot delete its own.
const ROLE_ADMIN: u8 = 1;
const ROLE_CHILD: u8 = 2;
const REMOVE_FILE: &str = "/data/accounts-remove";

const OK: u64 = 0;
const E_BAD: u64 = 1; // malformed request, or a name that is not allowed
const E_EXISTS: u64 = 2; // CREATE: the name is taken
const E_MORE: u64 = 4; // SECRET: send the next chunk
const E_DENIED: u64 = 5; // CREATE: the acting session is not an admin's (once there is an admin)
const E_FAILED: u64 = 6; // storage or start failure
const E_LOGIN: u64 = 7; // LOGIN: no such user or wrong passphrase (one answer for both: no way to find out which names exist)
const E_BUSY: u64 = 8; // LOGIN: that user already has a session

/// Files and directories a home may hold (the account holder's own quota; programs under it have theirs, never more). The data table holds `NENT` (1024)
/// entries in all: most of them for the home (its programs, their folders, photos), some left for the system and other accounts.
const HOME_QUOTA: u64 = 768;

const R_GRANT: u16 = 4;
const R_SPAWN: u16 = 1 << 12;
const R_SPAWN_FS: u16 = 1 << 13;
const R_SPAWN_NET: u16 = 1 << 15;
const R_SPAWN_CAMERA: u16 = 1 << 14;
const R_EP_CREATE: u16 = 1 << 14;
const FACTORY: u8 = 5;
const SPAWN: u8 = 6;
/// The display endpoint (send, and the right to pass it on): given only in the interactive boot.
const DISPLAY: u8 = 3;
/// Pages a session's program manager may hand down to the programs it starts.
const SESSION_PAGES: u32 = 20_000;
const STORE: Endpoint = Endpoint(4);

// the data store's domain calls (`proto::volume`)
const LFS_DOMAIN_CREATE: u64 = 123;
const LFS_DOMAIN_UNLOCK: u64 = 124;
const LFS_DOMAIN_LOCK: u64 = 125;
const LFS_DOMAIN_SET_PASSPHRASE: u64 = 127;
const LFS_DOMAIN_REMOVE: u64 = 128;
/// Accounts are numbered 1..=63: the number is the encryption domain.
const MAX_UID: u32 = 63;

struct Account {
    uid: u32,
    name: String,
    admin: bool,
    child: bool,
}

struct Session {
    id: u64,
    uid: u32,
    name: String,
    /// The task that completed the login (a tty's login screen: its screen task or console).
    by: u64,
    /// The manager's control endpoint (mine) and the parent's slot for it: only with a screen task.
    ctl: Option<(Endpoint, u64)>,
    child: Child,
}

fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 16 && n.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'_') && n.as_bytes()[0].is_ascii_lowercase()
}

/// What a login for a name that does not exist costs the same as one that does (the answer is not faster): the store's key derivation, done here for nothing.
fn dummy_work(pass: &[u8]) {
    let mut h = [0u8; 32];
    metallium_crypt::pbkdf2_hmac_sha512(pass, &[0u8; 16], 100_000, &mut h);
}

/// A call to the store's domain calls with a secret in chunks; the store's last reply.
fn store_call(op: u64, domain: u32, kind: u64, secret: &[u8]) -> [u64; 3] {
    let mut last = [E_FAILED, 0, 0];
    // (a call without a secret, LOCK, is one message)
    for off in (0..secret.len().max(1)).step_by(16) {
        let mut chunk = [0u8; 16];
        let n = (secret.len() - off).min(16);
        chunk[..n].copy_from_slice(&secret[off..off + n]);
        let w0 = op | (domain as u64) << 8 | (secret.len() as u64) << 16 | (off as u64) << 32 | kind << 48;
        match STORE.call([w0, u64::from_le_bytes(chunk[..8].try_into().unwrap()), u64::from_le_bytes(chunk[8..].try_into().unwrap())]) {
            Ok(r) => last = r,
            Err(_) => return [E_FAILED, 0, 0],
        }
        if last[0] != 4 {
            break;
        }
    }
    last
}

struct Svc {
    accounts: Vec<Account>,
    sessions: Vec<Session>,
    next_session: u64,
    /// The request being assembled: (sender, action, role, acting session, name, secret so far). One sender at a time: a BEGIN from another task replaces it.
    pending: Option<(u64, u64, u8, u64, String, Vec<u8>)>,
    /// The account whose domain a recovery key has just opened (a SETPASS must follow).
    resetting: Option<u32>,
    /// Who logged in last (a login screen may offer the name again).
    last: String,
    /// Each user's look for the login screen (`LOOK`), by name.
    looks: Vec<(String, u64)>,
    /// The look kept for the login screen (`OP_THEME_SET`), if there is one, and the first half of a new one.
    theme: Option<[u64; 4]>,
    theme_half: Option<[u64; 2]>,
    /// The address set by hand (two words: address and mask, gateway and name server), if any.
    netconf: Option<(u64, u64)>,
    /// The apps a child's program manager is telling (`OP_APPS`): the session's uid and `id<TAB>name` lines so far.
    apps_told: Option<(u32, Vec<(String, String)>)>,
    /// An account was deleted: the machine restarts once the answer is sent.
    restart: bool,
}

impl Svc {
    fn load() -> Vec<Account> {
        let mut v = Vec::new();
        let Ok(t) = fs::read_to_string("/data/accounts") else { return v };
        for line in t.lines() {
            let f: Vec<&str> = line.split(':').collect();
            if f.len() != 3 {
                continue;
            }
            if let (Ok(uid), Ok(role)) = (f[0].parse::<u32>(), f[2].parse::<u8>()) {
                // (the first account made is the administrator for good)
                v.push(Account { uid, name: String::from(f[1]), admin: role == ROLE_ADMIN || uid == 1, child: role == ROLE_CHILD && uid != 1 });
            }
        }
        v
    }

    /// What is blocked for account `uid` (a child's): the bits and the apps.
    fn limits(uid: u32) -> (u64, Vec<String>) {
        let t = fs::read_to_string(LIMITS_FILE).unwrap_or_default();
        for line in t.lines() {
            let mut f = line.split(' ');
            if f.next().and_then(|u| u.parse::<u32>().ok()) == Some(uid) {
                let bits = f.next().and_then(|b| b.parse::<u64>().ok()).unwrap_or(LIMIT_ALL);
                return (bits, f.next().unwrap_or("").split(',').filter(|a| !a.is_empty()).map(String::from).collect());
            }
        }
        (LIMIT_ALL, Vec::new())
    }

    fn keep_limits(uid: u32, limits: Option<(u64, &[String])>) -> bool {
        let old = fs::read_to_string(LIMITS_FILE).unwrap_or_default();
        let mut t: String = old.lines().filter(|l| l.split(' ').next().and_then(|u| u.parse::<u32>().ok()) != Some(uid)).map(|l| format!("{l}\n")).collect();
        if let Some((bits, apps)) = limits {
            t.push_str(&format!("{uid} {bits} {}\n", apps.join(",")));
        }
        fs::write(LIMITS_FILE, t.as_bytes()).is_ok() && fs::sync().is_ok()
    }

    fn told_apps(uid: u32) -> Vec<(String, String)> {
        let t = fs::read_to_string(&format!("/data/apps-{uid}")).unwrap_or_default();
        t.lines().filter_map(|l| l.split_once('\t')).map(|(a, b)| (String::from(a), String::from(b))).collect()
    }

    /// The account of the newest session `sender` logged in.
    fn account_of(&self, sender: u64) -> Option<&Account> {
        let uid = self.sessions.iter().rev().find(|s| s.by == sender)?.uid;
        self.accounts.iter().find(|a| a.uid == uid)
    }

    /// The blocked bits of the session `sender` logged in: none but a child's.
    fn mine(&self, sender: u64) -> u64 {
        self.account_of(sender).filter(|a| a.child).map_or(0, |a| Self::limits(a.uid).0)
    }

    fn child(&mut self, sender: u64, what: u64, uid: u32, a: u64, b: u64) -> [u64; 3] {
        if svc(SYSINFO, 3, sender, 0, 0, 0)[5] != CONSOLE_ROLE {
            return [E_BAD, 0, 0];
        }
        if what == 5 {
            return [OK, self.mine(sender), 0];
        }
        let (allow, uid) = (uid & 1 << 16 != 0, uid & 0xFFFF);
        if !self.account_of(sender).is_some_and(|me| me.admin) || !self.accounts.iter().any(|x| x.uid == uid && x.child) {
            return [E_DENIED, 0, 0];
        }
        let (bits, mut blocked) = Self::limits(uid);
        let words = |s: &str| {
            let mut raw = [0u8; 16];
            let n = s.len().min(16);
            raw[..n].copy_from_slice(&s.as_bytes()[..n]);
            (u64::from_le_bytes(raw[..8].try_into().unwrap()), u64::from_le_bytes(raw[8..].try_into().unwrap()))
        };
        match what {
            0 => [OK, bits, Self::told_apps(uid).len() as u64],
            1 => [if Self::keep_limits(uid, Some((a & LIMIT_ALL, &blocked))) { OK } else { E_FAILED }, 0, 0],
            2 | 3 => {
                let Some((id, name)) = Self::told_apps(uid).into_iter().nth(a as usize) else { return [E_BAD, 0, 0] };
                let (x, y) = words(if what == 2 { &id } else { &name });
                [OK | (blocked.contains(&id) as u64) << 8, x, y]
            }
            4 => {
                let Some(id) = text_of(a, b).filter(|id| valid_app(id)) else { return [E_BAD, 0, 0] };
                blocked.retain(|x| *x != id);
                if !allow && blocked.len() < MAX_APPS {
                    blocked.push(id);
                }
                [if Self::keep_limits(uid, Some((bits, &blocked))) { OK } else { E_FAILED }, 0, 0]
            }
            _ => [E_BAD, 0, 0],
        }
    }

    fn apps(&mut self, sender: u64, stage: u64, a: u64, b: u64) -> [u64; 3] {
        if svc(SYSINFO, 3, sender, 0, 0, 0)[5] != CONSOLE_ROLE {
            return [E_BAD, 0, 0];
        }
        let Some(uid) = self.account_of(sender).filter(|x| x.child).map(|x| x.uid) else { return [E_DENIED, 0, 0] };
        if stage == 0 {
            self.apps_told = Some((uid, Vec::new()));
            return [OK, 0, 0];
        }
        let Some((_, list)) = self.apps_told.as_mut().filter(|t| t.0 == uid) else { return [E_BAD, 0, 0] };
        let text = text_of(a, b);
        match (stage, text) {
            (1, Some(id)) if valid_app(&id) && list.len() < MAX_APPS => list.push((id, String::new())),
            (2, Some(name)) => {
                if let Some(last) = list.last_mut() {
                    last.1 = name.replace(['\t', '\n'], " ");
                }
            }
            (3, _) => {
                let t: String = list.iter().map(|(i, n)| format!("{i}\t{n}\n")).collect();
                self.apps_told = None;
                if fs::write(&format!("/data/apps-{uid}"), t.as_bytes()).is_err() || fs::sync().is_err() {
                    return [E_FAILED, 0, 0];
                }
            }
            _ => return [E_BAD, 0, 0],
        }
        [OK, 0, 0]
    }

    fn load_netconf() -> Option<(u64, u64)> {
        let t = fs::read_to_string("/data/netconf").ok()?;
        let mut it = t.split_whitespace().map(|w| w.parse::<u64>().ok());
        Some((it.next()??, it.next()??)).filter(|&(a, _)| a != 0)
    }

    fn set_netconf(&mut self, sender: u64, a: u64, b: u64) -> [u64; 3] {
        if svc(SYSINFO, 3, sender, 0, 0, 0)[5] != NETD_ROLE {
            return [E_DENIED, 0, 0];
        }
        self.netconf = (a != 0).then_some((a, b));
        match self.netconf {
            Some((a, b)) => {
                let _ = fs::write("/data/netconf", alloc::format!("{a} {b}\n").as_bytes());
            }
            None => {
                let _ = fs::remove_file("/data/netconf");
            }
        }
        [OK, 0, 0]
    }

    fn load_looks() -> Vec<(String, u64)> {
        let Ok(t) = fs::read_to_string("/data/looks") else { return Vec::new() };
        t.lines().filter_map(|l| l.split_once(' ')).filter_map(|(n, w)| Some((String::from(n), w.trim().parse::<u64>().ok()?))).collect()
    }

    /// The sender's session's user keeps `look` (only a change is written).
    fn set_look(&mut self, sender: u64, look: u64) -> [u64; 3] {
        let Some(name) = self.sessions.iter().rev().find(|s| s.by == sender).map(|s| s.name.clone()) else { return [E_BAD, 0, 0] };
        match self.looks.iter_mut().find(|(n, _)| *n == name) {
            Some((_, w)) if *w == look => return [OK, 0, 0],
            Some((_, w)) => *w = look,
            None => self.looks.push((name, look)),
        }
        let mut t = String::new();
        for (n, w) in &self.looks {
            t.push_str(&alloc::format!("{n} {w}\n"));
        }
        let _ = fs::write("/data/looks", t.as_bytes());
        [OK, 0, 0]
    }

    fn load_theme() -> Option<[u64; 4]> {
        let t = fs::read_to_string("/data/login-theme").ok()?;
        let w: Vec<u64> = t.split_whitespace().filter_map(|x| u64::from_str_radix(x, 16).ok()).collect();
        (w.len() == 4).then(|| [w[0], w[1], w[2], w[3]])
    }

    /// Turn the switch on again if it was left on.
    fn restore_usb() {
        if fs::read_to_string(USB_FILE).is_ok_and(|t| t.trim() == "1") {
            svc(SYS_POWER, ADMIN, 3, 1, 0, 0);
            println!("[sessiond] USB control was left on");
        }
    }

    /// A time set by hand stays so over a restart: held before the network is up.
    fn restore_clock() {
        if fs::read_to_string(MANUAL_FILE).is_ok() {
            svc(SYS_SETTIME, 0, ADMIN, TIME_BY_HAND, 0, 0);
            println!("[sessiond] the time is set by hand");
        }
    }

    fn set_usb(&mut self, sender: u64, on: bool) -> [u64; 3] {
        if svc(SYSINFO, 3, sender, 0, 0, 0)[5] != CONSOLE_ROLE {
            return [E_BAD, 0, 0];
        }
        if self.mine(sender) & LIMIT_DEVELOPER != 0 {
            return [E_DENIED, 0, 0];
        }
        let ok = if on { fs::write(USB_FILE, b"1\n").is_ok() } else { fs::read_to_string(USB_FILE).is_err() || fs::remove_file(USB_FILE).is_ok() };
        [if ok && fs::sync().is_ok() { OK } else { E_BAD }, 0, 0]
    }

    fn keep_clock(&mut self, sender: u64, action: u64, arg: u64) -> [u64; 3] {
        let role = svc(SYSINFO, 3, sender, 0, 0, 0)[5];
        if role != CONSOLE_ROLE && role != TTY_CONSOLE_ROLE {
            return [E_BAD, 0, 0];
        }
        if action == 1 {
            let ok = fs::write(ZONE_FILE, format!("{arg}\n").as_bytes()).is_ok() && fs::sync().is_ok();
            return [if ok { OK } else { E_BAD }, 0, arg];
        }
        if action == 2 {
            let by_hand = arg == 0;
            let kept = if by_hand { fs::write(MANUAL_FILE, b"1\n").is_ok() } else { fs::read_to_string(MANUAL_FILE).is_err() || fs::remove_file(MANUAL_FILE).is_ok() };
            let held = svc(SYS_SETTIME, 0, ADMIN, if by_hand { TIME_BY_HAND } else { TIME_LET_GO }, 0, 0)[0] == 0;
            return [if kept && held && fs::sync().is_ok() { OK } else { E_BAD }, 0, 0];
        }
        let by_hand = fs::read_to_string(MANUAL_FILE).is_ok();
        if action == 3 {
            let set = by_hand && svc(SYS_SETTIME, arg.saturating_mul(1_000_000_000), ADMIN, TIME_BY_HAND, 0, 0)[0] == 0;
            return [if set { OK } else { E_BAD }, 0, 0];
        }
        let zone = fs::read_to_string(ZONE_FILE).ok().and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(0);
        let hand = (by_hand as u64) << 1;
        if action != 0 || arg == 0 {
            return [if action == 0 { OK } else { E_BAD }, hand, zone];
        }
        let kept = fs::read_to_string(CLOCK_FILE).ok().and_then(|s| s.trim().parse::<u64>().ok());
        let wall = svc(SYS_CLOCK, 1, 0, 0, 0, 0)[0] as i64;
        if wall <= 0 {
            let Some(offset) = kept else { return [OK, hand, zone] };
            let ns = offset.saturating_add(arg).saturating_mul(1_000_000_000);
            let set = svc(SYS_SETTIME, ns, ADMIN, 0, 0, 0)[0] == 0;
            println!("[sessiond] the clock set from the machine's count: {}", if set { "done" } else { "refused" });
            return [OK, set as u64 | hand, zone];
        }
        // (a second or two either way is the reading's own grain: not written again for that)
        let Some(offset) = (wall as u64 / 1_000_000_000).checked_sub(arg) else { return [OK, hand, zone] };
        if kept.is_none_or(|k| k.abs_diff(offset) > 2) && !(fs::write(CLOCK_FILE, format!("{offset}\n").as_bytes()).is_ok() && fs::sync().is_ok()) {
            return [E_BAD, hand, zone];
        }
        [OK, hand, zone]
    }

    fn keep_logs(&mut self, sender: u64, action: u64) -> [u64; 3] {
        if svc(SYSINFO, 3, sender, 0, 0, 0)[5] != CONSOLE_ROLE {
            return [E_BAD, 0, 0];
        }
        let was = fs::read_to_string(LOGS_FILE).is_ok();
        if action >= 2 || (action == 1) == was {
            return [OK, was as u64, 0];
        }
        if self.mine(sender) & LIMIT_DEVELOPER != 0 {
            return [E_DENIED, 0, 0];
        }
        let ok = if action == 1 { fs::write(LOGS_FILE, b"1\n").is_ok() } else { fs::remove_file(LOGS_FILE).is_ok() };
        [if ok && fs::sync().is_ok() { OK } else { E_BAD }, action, 0]
    }

    fn usb_files(&mut self, sender: u64, action: u64) -> [u64; 3] {
        if svc(SYSINFO, 3, sender, 0, 0, 0)[5] != CONSOLE_ROLE {
            return [E_BAD, 0, 0];
        }
        let Some(name) = self.sessions.iter().rev().find(|s| s.by == sender).map(|s| s.name.clone()) else { return [E_BAD, 0, 0] };
        let text = fs::read_to_string(FILES_FILE).unwrap_or_default();
        let blocked = self.mine(sender) & LIMIT_USB_FILES != 0;
        let was = !blocked && text.lines().any(|l| l == name);
        if blocked && action == 1 {
            return [E_DENIED, 0, 0];
        }
        if action >= 2 || (action == 1) == was {
            return [OK, was as u64, 0];
        }
        let ok = Self::keep_files(&text, &name, action == 1);
        [if ok { OK } else { E_BAD }, action, 0]
    }

    /// Write `FILES_FILE` (its text now is `text`) with `name` in it or not.
    fn keep_files(text: &str, name: &str, on: bool) -> bool {
        let mut t: String = text.lines().filter(|l| *l != name).map(|l| format!("{l}\n")).collect();
        if on {
            t.push_str(name);
            t.push('\n');
        }
        fs::write(FILES_FILE, t.as_bytes()).is_ok() && fs::sync().is_ok()
    }

    fn load_last() -> String {
        fs::read_to_string("/data/lastuser").map(|t| String::from(t.trim())).unwrap_or_default()
    }

    fn save(&self) -> bool {
        let mut t = String::new();
        for a in &self.accounts {
            let role = if a.admin { ROLE_ADMIN } else if a.child { ROLE_CHILD } else { 0 };
            t.push_str(&format!("{}:{}:{role}\n", a.uid, a.name));
        }
        fs::write("/data/accounts", t.as_bytes()).is_ok() && fs::sync().is_ok()
    }

    fn create(&mut self, name: &str, role: u8, acting: u64, pass: &[u8]) -> [u64; 3] {
        if !valid_name(name) || pass.is_empty() {
            return [E_BAD, 0, 0];
        }
        if self.accounts.iter().any(|a| a.name == name) {
            return [E_EXISTS, 0, 0];
        }
        // the first account is the administrator's; after that only an admin's live session may add accounts
        let first = self.accounts.is_empty();
        if !first {
            let by_admin = self.sessions.iter().any(|s| s.id == acting && self.accounts.iter().any(|a| a.uid == s.uid && a.admin));
            if !by_admin {
                return [E_DENIED, 0, 0];
            }
        }
        let uid = self.accounts.iter().map(|a| a.uid + 1).max().unwrap_or(1);
        if uid > MAX_UID {
            return [E_FAILED, 0, 0];
        }
        // the account's encryption domain, with its passphrase and a recovery key
        let r = store_call(LFS_DOMAIN_CREATE, uid, 1, pass);
        if r[0] != 0 {
            return [E_FAILED, 0, 0];
        }
        let recovery = [r[1], r[2]];
        let _ = fs::create_dir("/data/home");
        if fs::create_dir_in_domain(&format!("/data/home/{name}"), uid as u64).is_err() {
            let _ = store_call(LFS_DOMAIN_LOCK, uid, 0, &[]);
            return [E_FAILED, 0, 0];
        }
        self.accounts.push(Account { uid, name: String::from(name), admin: first || role == ROLE_ADMIN, child: !first && role == ROLE_CHILD });
        if !self.save() {
            self.accounts.pop();
            return [E_FAILED, 0, 0];
        }
        let _ = store_call(LFS_DOMAIN_LOCK, uid, 0, &[]); // (made unlocked; it opens at the first login)
        println!("[sessiond] account {name} created (uid {uid}{})", if first { ", the administrator" } else { "" });
        [OK | (uid as u64) << 8, recovery[0], recovery[1]]
    }

    fn login(&mut self, by: u64, name: &str, pass: &[u8]) -> [u64; 3] {
        let Some(a) = self.accounts.iter().find(|a| a.name == name) else {
            dummy_work(pass);
            return [E_LOGIN, 0, 0];
        };
        let (uid, name) = (a.uid, a.name.clone());
        if self.sessions.iter().any(|s| s.uid == uid) {
            return [E_BUSY, 0, 0];
        }
        // the credential is the domain's key slot: right means the domain is open
        if store_call(LFS_DOMAIN_UNLOCK, uid, 1, pass)[0] != 0 {
            return [E_LOGIN, 0, 0];
        }
        // the session: a program confined to the user's home (`/data` is `/data/home/<name>`), with a quota; the programs it starts are confined to the same directory
        let home = format!("/data/home/{name}");
        let screen = env::arg();
        let mut ctl = None;
        let mut cmd = if screen != 0 { Command::new("progmgr") } else { Command::new("homeprobe") };
        if screen != 0 {
            // the manager: control endpoint as slot 0 (receive, and send with the right to pass it on), the display endpoint as 3, the factory and the spawn right (without the network) as 5 and 6
            let Ok(ep) = Endpoint::create(FACTORY as u64) else {
                let _ = store_call(LFS_DOMAIN_LOCK, uid, 0, &[]);
                return [E_FAILED, 0, 0];
            };
            // (a heap of 8 MiB: the manager reads a whole package to check and install it, and the largest, the browser's, is 2.3 MiB. With 4 MiB that one
            // read needed more than half the heap in one piece, and a few small allocations in the wrong place ended the manager at login, 2026-12-30.
            // Not more than this without a larger budget for this service: starting the manager costs its heap and `SESSION_PAGES` together, of the 24 000 pages the
            // service has (`SESSIOND_BUDGET` in user/src/programs.rs); past that the spawn fails, and the login with it, as if the passphrase were wrong)
            cmd.files(true).scope(&home).quota(HOME_QUOTA).budget_pages(SESSION_PAGES).heap_pages(MANAGER_HEAP_PAGES);
            cmd.give(ep.0 as u8, 0, 0b111);
            // (a child's manager is told what it may not do, and which apps it may not start: fixed for the session)
            if self.accounts.iter().any(|a| a.uid == uid && a.child) {
                let (bits, apps) = Self::limits(uid);
                cmd.arg("child").arg(&format!("{bits}")).arg(&apps.join(","));
            }
            // (no display endpoint here: the console of the tty the user logged in on makes its own and grants a send copy straight to this manager, slot 3 --
            // the conductor's capability table has no room for one more slot per session, see docs/MULTIUSER-PLAN.md)
            // (network too: a program whose manifest says `permission = network` gets a network session from the manager, which can only hand out what it holds)
            cmd.give(FACTORY, 5, R_EP_CREATE | R_GRANT).give(SPAWN, 6, R_SPAWN | R_SPAWN_FS | R_SPAWN_NET | R_SPAWN_CAMERA | R_GRANT);
            // (the right to hold back and reclaim the programs this manager started, and the admin pages the service registry needs: nothing else of the admin capability, and the kernel
            // lets the manager act on its own programs only)
            cmd.give(7, 7, 0x1000 /* R_FREEZE */);
            ctl = Some(ep);
        } else {
            cmd.arg(&name).arg("probe").files(true).scope(&home).quota(HOME_QUOTA);
            cmd.give(FACTORY, 5, R_EP_CREATE).give(SPAWN, 6, R_SPAWN | R_SPAWN_FS).budget_pages(1000);
        }
        let child = match cmd.spawn() {
            Ok(c) => c,
            Err(_) => {
                if let Some(ep) = ctl {
                    let _ = ep.destroy();
                }
                let _ = store_call(LFS_DOMAIN_LOCK, uid, 0, &[]);
                return [E_FAILED, 0, 0];
            }
        };
        // the console reaches the manager through a send copy of its control endpoint (with the right to pass it on to the programs it starts). A program may grant only to its own
        // children and its parent, so the copy goes to the parent (the conductor), which passes it to the screen task: ACTIVE says which slot of the parent's it is
        let ctl = ctl.and_then(|ep| ipc::grant(ep.0, env::parent(), 0b101).ok().map(|slot| (ep, slot)));
        self.next_session += 1;
        let id = self.next_session;
        println!("[sessiond] {name} logged in: session {id} (task {})", child.id());
        if self.last != name {
            self.last = name.clone();
            let _ = fs::write("/data/lastuser", name.as_bytes());
        }
        self.sessions.push(Session { id, uid, name: name.clone(), by, ctl, child });
        // (no cable control while a child who may neither use Developer options nor install over USB is in: off, but still remembered)
        if self.no_cable(uid) {
            svc(SYS_POWER, ADMIN, 3, 0, 0, 0);
        }
        [OK, id, 0]
    }

    /// RESET: the recovery key opens the account's domain, for a SETPASS that follows.
    fn reset(&mut self, name: &str, key: &[u8]) -> [u64; 3] {
        let Some(a) = self.accounts.iter().find(|a| a.name == name) else {
            dummy_work(key);
            return [E_LOGIN, 0, 0];
        };
        let uid = a.uid;
        if key.len() != 16 || self.sessions.iter().any(|s| s.uid == uid) {
            return [E_BAD, 0, 0];
        }
        if store_call(LFS_DOMAIN_UNLOCK, uid, 3, key)[0] != 0 {
            return [E_LOGIN, 0, 0];
        }
        self.resetting = Some(uid);
        [OK, 0, 0]
    }

    /// SETPASS: a new passphrase for the account being reset, or for the account of the acting session.
    fn setpass(&mut self, acting: u64, pass: &[u8]) -> [u64; 3] {
        if pass.is_empty() {
            return [E_BAD, 0, 0];
        }
        let (uid, via_reset) = match (self.resetting, self.sessions.iter().find(|s| s.id == acting)) {
            (Some(u), _) => (u, true),
            (None, Some(s)) => (s.uid, false),
            _ => return [E_DENIED, 0, 0],
        };
        let r = store_call(LFS_DOMAIN_SET_PASSPHRASE, uid, 1, pass);
        if via_reset {
            self.resetting = None;
            let _ = store_call(LFS_DOMAIN_LOCK, uid, 0, &[]); // (the next thing is a login with the new passphrase)
        }
        [if r[0] == 0 { OK } else { E_FAILED }, 0, 0]
    }

    /// CHANGE: a new passphrase for the account of the session `sender` logged in, if the current passphrase (the secret's first byte is its length, then it, then the new one) is right.
    /// Whether `task` belongs to the session of an administrator: it is the screen task that logged the session in, or a program the session's program manager started. SYSINFO page 5 gives a task's program and the program that started it.
    fn task_is_admin(&self, task: u64) -> bool {
        let admin_sessions: Vec<&Session> = self.sessions.iter().filter(|s| self.accounts.iter().any(|a| a.uid == s.uid && a.admin)).collect();
        if admin_sessions.iter().any(|s| s.by == task) {
            return true;
        }
        let page5 = |t: u64| svc(SYSINFO, 5, t, 0, 0, 0);
        let managers: Vec<u64> = admin_sessions.iter().map(|s| page5(s.child.id() as u64)).filter(|r| r[0] as i64 == 0).map(|r| r[3]).collect();
        let r = page5(task);
        if r[0] as i64 != 0 {
            return false;
        }
        // (the program itself, or one the manager started: the programs the shell starts for the user are the manager's children)
        managers.contains(&r[3]) || managers.contains(&r[4])
    }

    /// VERIFY: is `secret` the passphrase of the user whose session `sender` logged in (the screen task, for the lock screen)? Nothing changes either way: the domain is open already, so unlocking it
    /// again only proves the passphrase (and costs the same time as a login, which is what slows guessing down).
    fn verify(&mut self, sender: u64, secret: &[u8]) -> [u64; 3] {
        let Some(uid) = self.sessions.iter().rev().find(|s| s.by == sender).map(|s| s.uid) else { return [E_DENIED, 0, 0] };
        if secret.is_empty() {
            return [E_BAD, 0, 0];
        }
        [if store_call(LFS_DOMAIN_UNLOCK, uid, 1, secret)[0] == 0 { OK } else { E_LOGIN }, 0, 0]
    }

    /// REMOVE (see `ACT_REMOVE`). The answer is sent before the machine restarts (`restart`, which the main loop looks at after it has replied).
    fn remove(&mut self, sender: u64, target: &str, secret: &[u8]) -> [u64; 3] {
        let Some(me) = self.sessions.iter().rev().find(|s| s.by == sender).map(|s| s.uid) else { return [E_DENIED, 0, 0] };
        let Some(my) = self.accounts.iter().find(|a| a.uid == me) else { return [E_DENIED, 0, 0] };
        // no name (or the user's own): the user's own account, which a child may not delete; another's: an administrator only
        let own = target.is_empty() || target == my.name;
        if own && my.child || !own && !my.admin {
            return [E_DENIED, 0, 0];
        }
        let Some((uid, name)) = self.accounts.iter().find(|a| if own { a.uid == me } else { a.name == target }).map(|a| (a.uid, a.name.clone())) else { return [E_BAD, 0, 0] };
        if uid == 1 {
            return [E_DENIED, 0, 0]; // the first account, the administrator's, cannot be deleted
        }
        if secret.is_empty() {
            return [E_BAD, 0, 0];
        }
        // the passphrase of whoever asks
        if store_call(LFS_DOMAIN_UNLOCK, me, 1, secret)[0] != 0 {
            return [E_LOGIN, 0, 0];
        }
        if fs::write(REMOVE_FILE, format!("{uid}:{name}\n").as_bytes()).is_err() || fs::sync().is_err() {
            return [E_FAILED, 0, 0];
        }
        println!("[sessiond] account {name} (uid {uid}) is being deleted");
        // its programs end (they hold its files open), then everything of it goes
        let ids: Vec<u64> = self.sessions.iter().filter(|s| s.uid == uid).map(|s| s.id).collect();
        for id in ids {
            let _ = self.logout(id);
        }
        finish_removals();
        self.accounts = Svc::load();
        self.restart = own; // (another's account: the one who asked goes on)
        [OK, 0, 0]
    }

    fn change(&mut self, sender: u64, secret: &[u8]) -> [u64; 3] {
        let Some(uid) = self.sessions.iter().rev().find(|s| s.by == sender).map(|s| s.uid) else { return [E_DENIED, 0, 0] };
        let old_len = secret.first().copied().unwrap_or(0) as usize;
        if old_len == 0 || old_len + 1 >= secret.len() {
            return [E_BAD, 0, 0];
        }
        let (old, new) = (&secret[1..1 + old_len], &secret[1 + old_len..]);
        // (the domain is open already: unlocking it again with the passphrase only proves the passphrase, and costs the same time as a login)
        if store_call(LFS_DOMAIN_UNLOCK, uid, 1, old)[0] != 0 {
            return [E_LOGIN, 0, 0];
        }
        let r = store_call(LFS_DOMAIN_SET_PASSPHRASE, uid, 1, new);
        [if r[0] == 0 { OK } else { E_FAILED }, 0, 0]
    }

    fn no_cable(&self, uid: u32) -> bool {
        let both = LIMIT_DEVELOPER | LIMIT_USB_INSTALL;
        self.accounts.iter().any(|a| a.uid == uid && a.child) && Self::limits(uid).0 & both == both
    }

    fn logout(&mut self, id: u64) -> [u64; 3] {
        let Some(i) = self.sessions.iter().position(|s| s.id == id) else { return [E_BAD, 0, 0] };
        let s = self.sessions.remove(i);
        let _ = s.child.kill();
        let _ = s.child.wait(); // (collected: an ended manager nobody waits for keeps its task slot)
        if let Some((ep, _)) = s.ctl {
            let _ = ep.destroy();
        }
        let _ = fs::sync();
        let _ = store_call(LFS_DOMAIN_LOCK, s.uid, 0, &[]); // the user's files are sealed again
        if self.no_cable(s.uid) && fs::read_to_string(USB_FILE).is_ok() {
            svc(SYS_POWER, ADMIN, 3, 1, 0, 0);
        }
        println!("[sessiond] session {id} ended");
        [OK, 0, 0]
    }

    fn describe(s: &Session) -> [u64; 3] {
        let mut raw = [0u8; 16];
        raw[..s.name.len().min(16)].copy_from_slice(&s.name.as_bytes()[..s.name.len().min(16)]);
        let (slot, mgr) = (s.ctl.as_ref().map_or(0, |c| c.1), if s.ctl.is_some() { s.child.id() as u64 } else { 0 });
        [OK | s.id << 8 | (mgr & 0xFFFF) << 24 | (slot & 0xFF) << 40, u64::from_le_bytes(raw[..8].try_into().unwrap()), u64::from_le_bytes(raw[8..].try_into().unwrap())]
    }

    fn request(&mut self, sender: u64, w: [u64; 3]) -> [u64; 3] {
        match w[0] & 0xFF {
            OP_BEGIN => {
                let mut raw = [0u8; 16];
                raw[..8].copy_from_slice(&w[1].to_le_bytes());
                raw[8..].copy_from_slice(&w[2].to_le_bytes());
                let n = raw.iter().position(|&c| c == 0).unwrap_or(16);
                let Ok(name) = core::str::from_utf8(&raw[..n]) else { return [E_BAD, 0, 0] };
                let action = (w[0] >> 8) & 0xFF;
                if !matches!(action, ACT_CREATE | ACT_LOGIN | ACT_RESET | ACT_SETPASS | ACT_CHANGE | ACT_VERIFY | ACT_REMOVE) {
                    return [E_BAD, 0, 0];
                }
                self.pending = Some((sender, action, ((w[0] >> 16) & 0xFF) as u8, (w[0] >> 32) & 0xFFFF_FFFF, String::from(name), Vec::new()));
                [OK, 0, 0]
            }
            OP_SECRET => {
                let (total, offset) = (((w[0] >> 8) & 0xFFFF) as usize, ((w[0] >> 24) & 0xFFFF) as usize);
                let Some((from, action, role, acting, name, mut secret)) = self.pending.take() else { return [E_BAD, 0, 0] };
                if from != sender {
                    return [E_BAD, 0, 0]; // (another task's request was in the way: that one is dropped, this one must start again)
                }
                if total == 0 || total > 128 || offset != secret.len() || offset % 16 != 0 || offset >= total {
                    self.pending = None;
                    return [E_BAD, 0, 0];
                }
                let mut chunk = [0u8; 16];
                chunk[..8].copy_from_slice(&w[1].to_le_bytes());
                chunk[8..].copy_from_slice(&w[2].to_le_bytes());
                secret.extend_from_slice(&chunk[..(total - offset).min(16)]);
                if secret.len() < total {
                    self.pending = Some((sender, action, role, acting, name, secret));
                    return [E_MORE, 0, 0];
                }
                let r = match action {
                    ACT_CREATE => {
                        let acting = if acting != 0 { acting } else { self.sessions.iter().rev().find(|s| s.by == sender).map_or(0, |s| s.id) };
                        self.create(&name, role, acting, &secret)
                    }
                    ACT_LOGIN => self.login(sender, &name, &secret),
                    ACT_RESET => self.reset(&name, &secret),
                    ACT_CHANGE => self.change(sender, &secret),
                    ACT_VERIFY => self.verify(sender, &secret),
                    ACT_REMOVE => self.remove(sender, &name, &secret),
                    _ => self.setpass(acting, &secret),
                };
                secret.iter_mut().for_each(|b| *b = 0);
                r
            }
            OP_CHILD => self.child(sender, (w[0] >> 8) & 0xFF, ((w[0] >> 16) & 0x1_FFFF) as u32, w[1], w[2]),
            OP_APPS => self.apps(sender, (w[0] >> 8) & 0xFF, w[1], w[2]),
            OP_NETCONF_GET => self.netconf.map_or([OK, 0, 0], |(a, b)| [OK | 1 << 8, a, b]),
            OP_NETCONF_SET => self.set_netconf(sender, w[1], w[2]),
            OP_ADMIN => [OK, self.task_is_admin((w[0] >> 8) & 0xFFFF_FFFF) as u64, 0],
            OP_LOGOUT => self.logout(w[1]),
            OP_STATUS => [self.accounts.len() as u64, self.sessions.len() as u64, 0],
            OP_USERS => {
                let Some(a) = self.accounts.get(((w[0] >> 8) & 0xFF) as usize) else { return [E_BAD, 0, 0] };
                let live = self.sessions.iter().any(|s| s.uid == a.uid);
                let mine = self.sessions.iter().any(|s| s.uid == a.uid && s.by == sender);
                let flags = a.admin as u64 | (live as u64) << 1 | (mine as u64) << 2 | (a.child as u64) << 3;
                let mut raw = [0u8; 16];
                let n = a.name.len().min(16);
                raw[..n].copy_from_slice(&a.name.as_bytes()[..n]);
                [OK | (a.uid as u64) << 8 | flags << 16, u64::from_le_bytes(raw[..8].try_into().unwrap()), u64::from_le_bytes(raw[8..].try_into().unwrap())]
            }
            OP_ACTIVE => self.sessions.last().map_or([E_BAD, 0, 0], Self::describe),
            OP_LAST => {
                if self.last.is_empty() {
                    return [E_BAD, 0, 0];
                }
                let mut raw = [0u8; 16];
                raw[..self.last.len().min(16)].copy_from_slice(&self.last.as_bytes()[..self.last.len().min(16)]);
                [OK, u64::from_le_bytes(raw[..8].try_into().unwrap()), u64::from_le_bytes(raw[8..].try_into().unwrap())]
            }
            OP_FROM => self.sessions.iter().rev().find(|s| s.by == w[1]).map_or([E_BAD, 0, 0], Self::describe),
            OP_LOOK => self.set_look(sender, (w[0] >> 8) & 0xFF_FFFF),
            OP_THEME_SET => match (((w[0] >> 8) & 0xFF) as u8, self.theme_half.take()) {
                (0, _) => {
                    self.theme_half = Some([w[1], w[2]]);
                    [OK, 0, 0]
                }
                (1, Some(first)) => {
                    let t = [first[0], first[1], w[1], w[2]];
                    if self.theme != Some(t) {
                        self.theme = Some(t);
                        let _ = fs::write("/data/login-theme", alloc::format!("{:x} {:x} {:x} {:x}\n", t[0], t[1], t[2], t[3]).as_bytes());
                    }
                    [OK, 0, 0]
                }
                _ => [E_BAD, 0, 0],
            },
            OP_THEME_GET => match (self.theme, ((w[0] >> 8) & 0xFF) as u8) {
                (Some(t), 0) => [OK, t[0], t[1]],
                (Some(t), 1) => [OK, t[2], t[3]],
                _ => [E_BAD, 0, 0],
            },
            OP_USB_SET => self.set_usb(sender, (w[0] >> 8) & 1 != 0),
            OP_FILES => self.usb_files(sender, (w[0] >> 8) & 0xFF),
            OP_LOGS => self.keep_logs(sender, (w[0] >> 8) & 0xFF),
            OP_CLOCK => self.keep_clock(sender, (w[0] >> 8) & 0xFF, w[1]),
            OP_LOOK_OF => {
                let mut raw = [0u8; 16];
                raw[..8].copy_from_slice(&w[1].to_le_bytes());
                raw[8..].copy_from_slice(&w[2].to_le_bytes());
                let n = raw.iter().position(|b| *b == 0).unwrap_or(16);
                let name = core::str::from_utf8(&raw[..n]).unwrap_or("");
                self.looks.iter().find(|(k, _)| k == name).map_or([E_BAD, 0, 0], |(_, w)| [OK, *w, 0])
            }
            _ => [E_BAD, 0, 0],
        }
    }
}

fn text_of(a: u64, b: u64) -> Option<String> {
    let mut raw = [0u8; 16];
    raw[..8].copy_from_slice(&a.to_le_bytes());
    raw[8..].copy_from_slice(&b.to_le_bytes());
    let n = raw.iter().position(|&c| c == 0).unwrap_or(16);
    core::str::from_utf8(&raw[..n]).ok().filter(|s| !s.is_empty()).map(String::from)
}

/// An app's id as the limits file can hold it.
fn valid_app(id: &str) -> bool {
    id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
}

/// Delete `dir` and everything under it. The file system lists a directory a page at a time, so a long one is listed again until nothing is left; a name the
/// page's end may have cut (the last, when the page is full) is left for the next round, and a name that is not text is still deleted by its bytes' text.
fn remove_tree(dir: &str) {
    let Ok(files) = fs::Fs::open() else { return };
    let mut buf = alloc::vec![0u8; 4096];
    for _ in 0..100_000 {
        let Ok(n) = files.list(dir, &mut buf) else { break };
        let full = n >= 3800; // (the page holds a little under 4096 bytes of names)
        let mut names: Vec<String> = buf[..n].split(|&c| c == b'\n').filter(|s| !s.is_empty()).filter_map(|s| core::str::from_utf8(s).ok()).map(String::from).collect();
        if full && !buf[..n].ends_with(b"\n") {
            names.pop();
        }
        if names.is_empty() {
            break;
        }
        let mut gone = 0;
        for name in &names {
            let path = format!("{dir}/{}", name.trim_end_matches('/'));
            if name.ends_with('/') {
                remove_tree(&path);
                gone += fs::remove_dir(&path).is_ok() as usize;
            } else {
                gone += fs::remove_file(&path).is_ok() as usize;
            }
        }
        if gone == 0 {
            break; // (nothing could be deleted: do not go round for ever)
        }
    }
}

/// Finish the deletions written down in `REMOVE_FILE` (lines `uid:name`): each account's home, its encryption domain, its line in the accounts, its look and its
/// name as the last user; the look the login screen kept goes too (it was that user's). Every step can be done again, and the file goes last: cut short anywhere
/// (the power, a crash), the next start goes through it again.
fn finish_removals() {
    let Ok(t) = fs::read_to_string(REMOVE_FILE) else { return };
    let mut accounts = Svc::load();
    let mut looks = Svc::load_looks();
    for line in t.lines() {
        let Some((uid, name)) = line.split_once(':').and_then(|(u, n)| Some((u.parse::<u32>().ok()?, n))) else { continue };
        if uid == 0 || uid > MAX_UID || !valid_name(name) {
            continue;
        }
        let home = format!("/data/home/{name}");
        remove_tree(&home);
        let _ = fs::remove_dir(&home);
        if fs::exists(&home) {
            // (something in it could not be deleted: moved aside, so that an account of this name can be made again; without its key it is noise)
            for k in 0..100 {
                if fs::rename(&home, &format!("/data/home/.deleted-{uid}-{k}")).is_ok() {
                    break;
                }
            }
        }
        let r = store_call(LFS_DOMAIN_REMOVE, uid, 0, &[]);
        accounts.retain(|a| a.uid != uid);
        // (an account made later may get the same number)
        let _ = Svc::keep_limits(uid, None);
        let _ = fs::remove_file(&format!("/data/apps-{uid}"));
        looks.retain(|(n, _)| n != name);
        // (an account made again under this name starts with the switch off)
        if let Ok(t) = fs::read_to_string(FILES_FILE) {
            Svc::keep_files(&t, name, false);
        }
        if Svc::load_last() == name {
            let _ = fs::remove_file("/data/lastuser");
        }
        println!("[sessiond] account {name} (uid {uid}) deleted: home {}, key {}", if fs::exists(&home) { "NOT empty" } else { "gone" }, if r[0] == 0 { "gone" } else { "NOT removed" });
    }
    let mut a = String::new();
    for x in &accounts {
        let role = if x.admin { ROLE_ADMIN } else if x.child { ROLE_CHILD } else { 0 };
        a.push_str(&format!("{}:{}:{role}\n", x.uid, x.name));
    }
    let mut l = String::new();
    for (n, w) in &looks {
        l.push_str(&format!("{n} {w}\n"));
    }
    let _ = fs::write("/data/accounts", a.as_bytes());
    let _ = fs::write("/data/looks", l.as_bytes());
    let _ = fs::remove_file("/data/login-theme");
    let _ = fs::sync();
    let _ = fs::remove_file(REMOVE_FILE);
    let _ = fs::sync();
}

program!("sessiond", |_c| {
    process::set_capabilities(SPAWN as u64, FACTORY as u64);
    finish_removals();
    let mut svc = Svc { accounts: Svc::load(), sessions: Vec::new(), next_session: 0, pending: None, resetting: None, last: Svc::load_last(), looks: Svc::load_looks(), theme: Svc::load_theme(), theme_half: None, netconf: Svc::load_netconf(), restart: false, apps_told: None };
    println!("[sessiond] up: {} account(s)", svc.accounts.len());
    Svc::restore_usb();
    Svc::restore_clock();
    let ctl = Endpoint(0);
    loop {
        match ctl.recv() {
            Ok(r) => {
                let rep = svc.request(r.sender, r.words);
                if r.is_call {
                    let _ = ipc::reply(rep);
                }
                // (an account was deleted: nothing of its session is left to go on with. Not in `make session-test`, which has no screen task and goes on)
                if svc.restart && env::arg() == 0 {
                    svc.restart = false;
                }
                if svc.restart {
                    let _ = fs::sync();
                    println!("[sessiond] restarting the machine");
                    metallium_programs::svc(SYS_POWER, ADMIN, 1, 0, 0, 0);
                    svc.restart = false;
                }
            }
            Err(_) => return 0,
        }
    }
});
