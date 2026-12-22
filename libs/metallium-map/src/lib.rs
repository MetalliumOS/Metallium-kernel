//! The Metal Program Package (`.map`): one file holding a program's manifest and its files.
//!
//! ```text
//! offset  size
//!  0      8   magic "METALMAP"
//!  8      4   version = 1
//! 12      4   manifest length M
//! 16      4   number of files N
//! 20      4   table length T
//! 24      4   CRC-32 (IEEE) of everything after the header up to the signature (manifest, table, data)
//! 28      4   signature length S: 0 (unsigned) or 72
//! 32      M   manifest (UTF-8 text, see below)
//! 32+M    T   file table: N entries of  u16 path length, u32 offset into the data, u32 length, path bytes
//! 32+M+T  .   data (the files, back to back)
//! end-S   S   signature block: key id (8 bytes: the first 8 of SHA-512 of the public key), Ed25519 signature (64 bytes)
//!             of every byte before it
//! ```
//! Integers are little-endian. The manifest is `key = value` lines (`#` starts a comment):
//!
//! ```text
//! id         = counter            # 1..=16 of a-z 0-9 _ - .
//! name       = Counter            # shown to the user
//! version    = 1.0.0
//! unsigned   = true               # phase 1: no signature check yet, the flag says so out loud
//! heap_pages = 128                # memory limit, 1..=16384 (default 128)
//! threads    = 0                  # extra threads, 0..=8
//! quota      = 12                 # files and directories the program may have in its own directory, 1..=1024 (default 12)
//! class      = interactive        # interactive | background | heavy
//! role = desktop                  # the desktop's main program: the manager gives the compositor its role; implies shell
//! role = launcher                 # the home screen: wallpaper and home windows under the apps; implies display (not shell)
//! role = lockscreen               # the lock screen: a window above everything that takes all input while it is shown, and may ask the compositor to check the user's passphrase; implies display (not shell)
//! role = settings                 # the Settings app: an ordinary app that may also change the system's settings at the compositor (brightness, the look, Add user, the accounts list); implies display (not shell)
//! permission = files              # files | network | display | shell | allfiles | admin | spawn | notifications | camera | media (repeatable)
//! spawn_pages = 4096               # with `spawn`: pages the program may hand down to the programs it starts (default 4096, max 16384)
//! ability    = main ui bin/counter.pie     # name, kind (ui | service), entry file in the package
//! handles    = view main          # an intent action this program accepts, and the ability that gets it (repeatable, at most 8)
//! sends      = view               # an intent action this program may send to other programs (repeatable, at most 8)
//! permission = notifications      # may post notifications
//! ```
//! A signed package is accepted if its key is in the system's trust store (`/system/etc/program-keys`, lines `name = <64 hex digits of
//! the public key>`) and the signature verifies; a package without one only if the policy (`/system/etc/program-policy`,
//! `allow_unsigned = true`) allows unsigned programs *and* the manifest says `unsigned = true`. See [`check`].
//!
//! Everything is checked before a program is installed: sizes, the checksum, the manifest, that every path is a plain
//! relative path inside the package, and that every ability's entry is an ELF file. The parser never panics.
#![forbid(unsafe_code)]
#![no_std]
extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

pub const MAGIC: &[u8; 8] = b"METALMAP";
pub const VERSION: u32 = 1;
pub const HEADER: usize = 32;
pub const SIG_LEN: usize = 72;
/// The largest package the parser will open at all. A signed package may be this big (it is the browser, with a JavaScript engine in it).
pub const MAX_PACKAGE: usize = 12 << 20;
/// The largest package without a trusted signature: [`check`] refuses a bigger one. What can fill the program manager's memory is bounded by who
/// vouches for it, so the size a program may have grows with trust, not with what the file says about itself.
pub const MAX_PACKAGE_UNSIGNED: usize = 4 << 20;
pub const MAX_MANIFEST: usize = 4096;
pub const MAX_FILES: usize = 64;
pub const MAX_ABILITIES: usize = 8;
pub const MAX_ID: usize = 16;
pub const MAX_HEAP_PAGES: u32 = 16384;
pub const MAX_THREADS: u8 = 8;
pub const MAX_QUOTA: u16 = 1024;
pub const DEFAULT_HEAP_PAGES: u32 = 128;
/// What a program with `permission = spawn` may hand down to the programs it starts, unless `spawn_pages` says otherwise.
pub const DEFAULT_SPAWN_PAGES: u32 = 4096;
pub const MAX_SPAWN_PAGES: u32 = 16384;
/// Longest run of a task ability, in seconds (and what a package with `permission = tasks` gets when it does not say `task_seconds`).
pub const MAX_TASK_SECONDS: u8 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    TooShort,
    TooLarge,
    BadMagic,
    BadVersion,
    BadChecksum,
    BadTable,
    BadPath,
    BadManifest(&'static str),
    MissingEntry,
    NotElf,
    BadSignatureBlock,
    /// The `res/` files are too large, a strings file does not parse, or a path names a bad locale (`l10n.rs`).
    BadResource(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    /// Reads and writes the program's own private directory (every program has that) *and* the shared file system.
    Files,
    Network,
    /// May create windows on the console (gets a send capability to the display endpoint).
    Display,
    /// A shell client: may take the panel and console roles, list and raise other programs' windows, and talk to the program manager
    /// (the taskbar and the Start menu). Implies `display`.
    Shell,
    /// May see the whole file system, not just its own directory (a file manager). The widest file permission: the program is trusted like the terminal.
    AllFiles,
    /// May revoke capabilities of other programs (the task manager): gets the program manager's copy of the revoke authority.
    Admin,
    /// May start programs of its own (a terminal running command-line programs): gets a spawn capability and an endpoint factory.
    /// The programs it starts never get more than it has: file access only if it has `allfiles`, network only if it has `network`,
    /// and they cannot start programs themselves.
    Spawn,
    /// May post notifications (the notification service of the program manager keeps them for the shade).
    Notifications,
    /// May use the camera (`ctx.media().camera()`): gets the camera service's endpoint and the frame pool, read-only. The service lets one program stream at a time. Declared permission only
    /// for now (the user cannot take it away in Settings yet).
    Camera,
    /// The user's shared media folder (photos): the program's file area is `/data/media`, the same folder for every program with this permission (a camera, a gallery), instead of a
    /// directory of its own. Implies file access. Declared permission only for now (like `camera`).
    Media,
    /// May have its `task` abilities run in the background on a schedule (`ctx.tasks()`): the program manager starts them when they are due, in the background
    /// scheduling class, and stops one that runs past its time limit. Without it a package may not declare a task ability.
    Tasks,
    /// The phone's position (no location service yet: declared, and asked for, ahead of one).
    Location,
    /// The microphone (no capture service yet: declared, and asked for, ahead of one).
    Microphone,
    /// The user's contacts (no contacts store yet: declared, and asked for, ahead of one).
    Contacts,
}

/// The permissions the user is asked for before an app gets them (`docs/PROGRAMS.md`, "Asking the user"), in the order of their consent index: camera, photos (`media`),
/// notifications, network, location, microphone, contacts.
pub const ASKED: [Permission; 7] = [Permission::Camera, Permission::Media, Permission::Notifications, Permission::Network, Permission::Location, Permission::Microphone, Permission::Contacts];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Interactive,
    Background,
    Heavy,
}

impl Class {
    /// The scheduling class number of the spawn request.
    pub fn number(self) -> u32 {
        match self {
            Class::Interactive => 0,
            Class::Background => 1,
            Class::Heavy => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Has a lifecycle (create, foreground, background, destroy).
    Ui,
    /// Runs without a screen; the lifecycle is create and destroy only.
    Service,
    /// Short scheduled work without a screen (`permission = tasks`): started by the program manager when it is due, ended when its work is done or its time is up.
    Task,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ability {
    pub name: String,
    pub kind: Kind,
    pub entry: String,
}

/// A service a program provides (`provides = NAME VERSION`) or declares that it uses (`uses = NAME MINIMUM-VERSION`): the service registry of the program manager hands a
/// connection (a send capability) only to a program that declared the use, and only of a provider whose version is at least the minimum.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceRef {
    pub name: String,
    pub version: u32,
}

pub const MAX_PROVIDES: usize = 4;
pub const MAX_USES: usize = 8;

/// An intent action a program accepts (`handles = ACTION ABILITY`): the program manager delivers an intent with that action to the named ability, starting it if it is not running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handler {
    pub action: String,
    pub ability: String,
}

/// Longest intent action: `[a-z0-9_.-]`, not starting with a dot.
pub const MAX_ACTION: usize = 32;
pub const MAX_HANDLES: usize = 8;
pub const MAX_SENDS: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub unsigned: bool,
    pub heap_pages: u32,
    pub threads: u8,
    /// How many files and directories its own directory may hold (0: the default, 12).
    pub quota: u16,
    pub class: Class,
    pub files: bool,
    pub network: bool,
    pub display: bool,
    pub shell: bool,
    pub allfiles: bool,
    pub admin: bool,
    pub spawn: bool,
    /// With `spawn`: the pages it may hand down to the programs it starts (0 without `spawn`).
    pub spawn_pages: u32,
    /// `role = desktop`: the program is the desktop's main program; the manager tells the compositor so after it starts it.
    pub desktop: bool,
    /// `role = launcher`: the program is the home screen (wallpaper and the home screen's windows); the manager tells the compositor so after it starts it. Needs the display, not the shell.
    pub launcher: bool,
    /// `role = lockscreen`: the program is the lock screen; the manager tells the compositor so after it starts it. Needs the display, not the shell.
    pub lockscreen: bool,
    /// `role = settings`: the program is the Settings app: an app like any other (in the launcher, in recents) that the manager also tells the compositor may change the
    /// system's settings there. Needs the display, not the shell.
    pub settings: bool,
    /// `role = picker`: the system's file picker and share chooser: an app the manager starts when another app asks for a photo or shares a file, the only one that may
    /// say what the user chose (the manager copies the file). Needs the display and `permission = media`; it is not asked for photos.
    pub picker: bool,
    /// The services it provides (at most `MAX_PROVIDES`): it gets an endpoint factory to make the endpoint it registers.
    pub provides: Vec<ServiceRef>,
    /// The services it may connect to (at most `MAX_USES`).
    pub uses: Vec<ServiceRef>,
    /// `permission = notifications`: it may post notifications.
    pub notifications: bool,
    /// `permission = camera`: it may use the camera.
    pub camera: bool,
    /// `permission = media`: its file area is the shared media folder.
    pub media: bool,
    /// The intent actions it accepts, and the ability each goes to (at most `MAX_HANDLES`).
    pub handles: Vec<Handler>,
    /// The intent actions it may send to other programs (at most `MAX_SENDS`); an intent to itself needs no declaration.
    pub sends: Vec<String>,
    /// `permission = tasks`: its task abilities may be scheduled.
    pub tasks: bool,
    /// `permission = location`, `microphone`, `contacts`: declared ahead of the services (see [`Permission::Location`]).
    pub location: bool,
    pub microphone: bool,
    pub contacts: bool,
    /// The language of the package's default strings (`res/strings.txt`): `default_locale`, `en` when not said.
    pub default_locale: String,
    /// With `tasks`: how long one run of a task ability may last, in seconds (`task_seconds`, 1..=`MAX_TASK_SECONDS`, the default); 0 without `tasks`.
    pub task_seconds: u8,
    pub abilities: Vec<Ability>,
}

impl Manifest {
    pub fn ability(&self, name: &str) -> Option<&Ability> {
        self.abilities.iter().find(|a| a.name == name)
    }
    pub fn has(&self, p: Permission) -> bool {
        match p {
            Permission::Files => self.files,
            Permission::Network => self.network,
            Permission::Display => self.display,
            Permission::Shell => self.shell,
            Permission::AllFiles => self.allfiles,
            Permission::Admin => self.admin,
            Permission::Spawn => self.spawn,
            Permission::Notifications => self.notifications,
            Permission::Camera => self.camera,
            Permission::Media => self.media,
            Permission::Tasks => self.tasks,
            Permission::Location => self.location,
            Permission::Microphone => self.microphone,
            Permission::Contacts => self.contacts,
        }
    }
    /// Which of the [`ASKED`] permissions it declares (bit i: `ASKED[i]`).
    pub fn asked_bits(&self) -> u8 {
        ASKED.iter().enumerate().filter(|(_, p)| self.has(**p)).fold(0, |b, (i, _)| b | 1 << i)
    }
}

/// An intent action: the characters of an identifier, up to `MAX_ACTION` of them.
pub fn action_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_ACTION && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.')) && !s.starts_with('.')
}

fn ident_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_ID && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.'))
        && !s.starts_with('.')
}

/// A plain relative path: no empty, `.` or `..` parts, no backslash or control byte, no leading or trailing `/`.
pub fn path_ok(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 200
        && !p.bytes().any(|b| b < 0x20 || b == 0x7F || b == b'\\')
        && p.split('/').all(|c| !c.is_empty() && c != "." && c != "..")
}

pub fn parse_manifest(text: &str) -> Result<Manifest, Error> {
    let bad = |m: &'static str| Error::BadManifest(m);
    let mut m = Manifest {
        id: String::new(),
        name: String::new(),
        version: String::new(),
        unsigned: false,
        heap_pages: DEFAULT_HEAP_PAGES,
        threads: 0,
        quota: 0,
        class: Class::Interactive,
        files: false,
        network: false,
        display: false,
        shell: false,
        allfiles: false,
        admin: false,
        spawn: false,
        spawn_pages: 0,
        desktop: false,
        launcher: false,
        lockscreen: false,
        settings: false,
        picker: false,
        provides: Vec::new(),
        uses: Vec::new(),
        notifications: false,
        camera: false,
        media: false,
        handles: Vec::new(),
        sends: Vec::new(),
        tasks: false,
        location: false,
        microphone: false,
        contacts: false,
        default_locale: String::from("en"),
        task_seconds: 0,
        abilities: Vec::new(),
    };
    let mut task_seconds: Option<u8> = None;
    let mut spawn_pages: Option<u32> = None;
    let mut seen: Vec<&str> = Vec::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let (k, v) = line.split_once('=').ok_or(bad("line without ="))?;
        let (k, v) = (k.trim(), v.trim());
        if v.is_empty() {
            return Err(bad("empty value"));
        }
        if !matches!(k, "permission" | "ability" | "provides" | "uses" | "handles" | "sends") {
            if seen.contains(&k) {
                return Err(bad("duplicate key"));
            }
            seen.push(k);
        }
        match k {
            "id" => {
                if !ident_ok(v) {
                    return Err(bad("bad id"));
                }
                m.id = v.into();
            }
            "name" => {
                if v.len() > 40 || v.bytes().any(|b| b < 0x20) {
                    return Err(bad("bad name"));
                }
                m.name = v.into();
            }
            "version" => {
                if v.len() > 16 || !v.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
                    return Err(bad("bad version"));
                }
                m.version = v.into();
            }
            "unsigned" => {
                m.unsigned = match v {
                    "true" => true,
                    "false" => false,
                    _ => return Err(bad("unsigned must be true or false")),
                }
            }
            "heap_pages" => {
                m.heap_pages = v.parse().map_err(|_| bad("bad heap_pages"))?;
                if m.heap_pages == 0 || m.heap_pages > MAX_HEAP_PAGES {
                    return Err(bad("heap_pages out of range"));
                }
            }
            "spawn_pages" => {
                let n: u32 = v.parse().map_err(|_| bad("bad spawn_pages"))?;
                if n == 0 || n > MAX_SPAWN_PAGES {
                    return Err(bad("spawn_pages out of range"));
                }
                spawn_pages = Some(n);
            }
            "default_locale" => {
                if !l10n::locale_ok(v) {
                    return Err(bad("bad default_locale"));
                }
                m.default_locale = v.into();
            }
            "task_seconds" => {
                let n: u8 = v.parse().map_err(|_| bad("bad task_seconds"))?;
                if n == 0 || n > MAX_TASK_SECONDS {
                    return Err(bad("task_seconds out of range"));
                }
                task_seconds = Some(n);
            }
            "threads" => {
                m.threads = v.parse().map_err(|_| bad("bad threads"))?;
                if m.threads > MAX_THREADS {
                    return Err(bad("threads out of range"));
                }
            }
            "quota" => {
                m.quota = v.parse().map_err(|_| bad("bad quota"))?;
                if m.quota == 0 || m.quota > MAX_QUOTA {
                    return Err(bad("quota out of range"));
                }
            }
            "class" => {
                m.class = match v {
                    "interactive" => Class::Interactive,
                    "background" => Class::Background,
                    "heavy" => Class::Heavy,
                    _ => return Err(bad("unknown class")),
                }
            }
            "permission" => match v {
                "files" => m.files = true,
                "network" => m.network = true,
                "display" => m.display = true,
                "allfiles" => m.allfiles = true,
                "admin" => m.admin = true,
                "spawn" => m.spawn = true,
                "notifications" => m.notifications = true,
                "camera" => m.camera = true,
                "media" => m.media = true,
                "tasks" => m.tasks = true,
                "location" => m.location = true,
                "microphone" => m.microphone = true,
                "contacts" => m.contacts = true,
                "shell" => {
                    m.shell = true;
                    m.display = true;
                }
                _ => return Err(bad("unknown permission")),
            },
            // (a desktop is a shell client: it needs the display and the control endpoint)
            "role" => match v {
                "launcher" => {
                    m.launcher = true;
                    m.display = true;
                }
                "lockscreen" => {
                    m.lockscreen = true;
                    m.display = true;
                }
                "settings" => {
                    m.settings = true;
                    m.display = true;
                }
                "picker" => {
                    m.picker = true;
                    m.display = true;
                }
                "desktop" => {
                    m.desktop = true;
                    m.shell = true;
                    m.display = true;
                }
                _ => return Err(bad("unknown role")),
            },
            "provides" | "uses" => {
                let mut it = v.split_whitespace();
                let (Some(name), Some(ver), None) = (it.next(), it.next(), it.next()) else {
                    return Err(bad("provides and uses need: name version"));
                };
                let version: u32 = ver.parse().map_err(|_| bad("bad service version"))?;
                if !ident_ok(name) || version == 0 || version > 0xFFFF {
                    return Err(bad("bad service name or version (1..=65535)"));
                }
                let list = if k == "provides" { &mut m.provides } else { &mut m.uses };
                if list.iter().any(|x| x.name == name) {
                    return Err(bad("a service is named twice"));
                }
                if list.len() == if k == "provides" { MAX_PROVIDES } else { MAX_USES } {
                    return Err(bad("too many services"));
                }
                list.push(ServiceRef { name: name.into(), version });
            }
            "handles" => {
                let mut it = v.split_whitespace();
                let (Some(action), Some(ability), None) = (it.next(), it.next(), it.next()) else {
                    return Err(bad("handles needs: action ability"));
                };
                if !action_ok(action) || !ident_ok(ability) {
                    return Err(bad("bad action or ability name"));
                }
                if m.handles.iter().any(|h| h.action == action) {
                    return Err(bad("an action is handled twice"));
                }
                if m.handles.len() == MAX_HANDLES {
                    return Err(bad("too many handles"));
                }
                m.handles.push(Handler { action: action.into(), ability: ability.into() });
            }
            "sends" => {
                if !action_ok(v) {
                    return Err(bad("bad action name"));
                }
                if m.sends.iter().any(|a| a == v) {
                    return Err(bad("an action is sent twice"));
                }
                if m.sends.len() == MAX_SENDS {
                    return Err(bad("too many sends"));
                }
                m.sends.push(v.into());
            }
            "ability" => {
                let mut it = v.split_whitespace();
                let (Some(name), Some(kind), Some(entry), None) = (it.next(), it.next(), it.next(), it.next()) else {
                    return Err(bad("ability needs: name kind entry"));
                };
                if !ident_ok(name) || m.abilities.iter().any(|a| a.name == name) {
                    return Err(bad("bad or duplicate ability name"));
                }
                let kind = match kind {
                    "ui" => Kind::Ui,
                    "service" => Kind::Service,
                    "task" => Kind::Task,
                    _ => return Err(bad("ability kind must be ui, service or task")),
                };
                if !path_ok(entry) {
                    return Err(bad("bad ability entry path"));
                }
                if m.abilities.len() == MAX_ABILITIES {
                    return Err(bad("too many abilities"));
                }
                m.abilities.push(Ability { name: name.into(), kind, entry: entry.into() });
            }
            _ => return Err(bad("unknown key")),
        }
    }
    if m.id.is_empty() {
        return Err(bad("no id"));
    }
    if m.name.is_empty() {
        m.name = m.id.clone();
    }
    if m.version.is_empty() {
        return Err(bad("no version"));
    }
    if m.abilities.is_empty() {
        return Err(bad("no ability"));
    }
    if m.handles.iter().any(|h| !m.abilities.iter().any(|a| a.name == h.ability)) {
        return Err(bad("handles names an ability the package does not have"));
    }
    // (a task runs only when the manager schedules it: no intent starts one, and none may be the package's first ability, the one a plain start runs)
    if m.handles.iter().any(|h| m.ability(&h.ability).is_some_and(|a| a.kind == Kind::Task)) {
        return Err(bad("an intent cannot go to a task ability"));
    }
    if m.abilities[0].kind == Kind::Task {
        return Err(bad("the first ability cannot be a task"));
    }
    if m.abilities.iter().any(|a| a.kind == Kind::Task) && !m.tasks {
        return Err(bad("a task ability needs permission = tasks"));
    }
    m.task_seconds = match (m.tasks, task_seconds) {
        (true, n) => n.unwrap_or(MAX_TASK_SECONDS),
        (false, None) => 0,
        (false, Some(_)) => return Err(bad("task_seconds needs permission = tasks")),
    };
    m.spawn_pages = match (m.spawn, spawn_pages) {
        (true, n) => n.unwrap_or(DEFAULT_SPAWN_PAGES),
        (false, None) => 0,
        (false, Some(_)) => return Err(bad("spawn_pages needs permission = spawn")),
    };
    Ok(m)
}

/// CRC-32 (IEEE 802.3, reflected), bitwise: packages are small and this runs once per install.
pub fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg());
        }
    }
    !c
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

#[derive(Debug, Clone)]
pub struct File<'a> {
    pub path: &'a str,
    pub data: &'a [u8],
}

/// The signature block of a package and what it covers.
#[derive(Debug, Clone, Copy)]
pub struct Signature<'a> {
    pub key_id: [u8; 8],
    pub sig: [u8; 64],
    /// Every byte of the package before the signature block.
    pub signed: &'a [u8],
}

#[derive(Debug)]
pub struct Package<'a> {
    /// The size of the whole file.
    pub size: usize,
    pub manifest: Manifest,
    pub signature: Option<Signature<'a>>,
    files: Vec<File<'a>>,
}

impl<'a> Package<'a> {
    /// Check and open a package.
    pub fn parse(b: &'a [u8]) -> Result<Package<'a>, Error> {
        let size = b.len();
        if size > MAX_PACKAGE {
            return Err(Error::TooLarge);
        }
        if b.len() < HEADER {
            return Err(Error::TooShort);
        }
        if &b[..8] != MAGIC {
            return Err(Error::BadMagic);
        }
        if u32_at(b, 8) != Some(VERSION) {
            return Err(Error::BadVersion);
        }
        let (mlen, n, tlen, crc) = (u32_at(b, 12).unwrap() as usize, u32_at(b, 16).unwrap() as usize, u32_at(b, 20).unwrap() as usize, u32_at(b, 24).unwrap());
        if mlen > MAX_MANIFEST || n > MAX_FILES {
            return Err(Error::TooLarge);
        }
        let sig_len = u32_at(b, 28).unwrap() as usize;
        if sig_len != 0 && sig_len != SIG_LEN {
            return Err(Error::BadSignatureBlock);
        }
        if b.len() < HEADER + sig_len {
            return Err(Error::TooShort);
        }
        let (b, sigblock) = b.split_at(b.len() - sig_len);
        if crc32(&b[HEADER..]) != crc {
            return Err(Error::BadChecksum);
        }
        let signature = (sig_len != 0).then(|| Signature { key_id: sigblock[..8].try_into().unwrap(), sig: sigblock[8..].try_into().unwrap(), signed: b });
        let tstart = HEADER.checked_add(mlen).ok_or(Error::TooShort)?;
        let dstart = tstart.checked_add(tlen).ok_or(Error::TooShort)?;
        if dstart > b.len() {
            return Err(Error::TooShort);
        }
        let manifest = parse_manifest(core::str::from_utf8(&b[HEADER..tstart]).map_err(|_| Error::BadManifest("not UTF-8"))?)?;
        let (table, data) = (&b[tstart..dstart], &b[dstart..]);
        let mut files: Vec<File<'a>> = Vec::new();
        let mut at = 0usize;
        for _ in 0..n {
            let plen = u16::from_le_bytes(table.get(at..at + 2).ok_or(Error::BadTable)?.try_into().unwrap()) as usize;
            let off = u32_at(table, at + 2).ok_or(Error::BadTable)? as usize;
            let len = u32_at(table, at + 6).ok_or(Error::BadTable)? as usize;
            let p = table.get(at + 10..at + 10 + plen).ok_or(Error::BadTable)?;
            at += 10 + plen;
            let path = core::str::from_utf8(p).map_err(|_| Error::BadPath)?;
            if !path_ok(path) || files.iter().any(|f| f.path == path) {
                return Err(Error::BadPath);
            }
            let end = off.checked_add(len).ok_or(Error::BadTable)?;
            files.push(File { path, data: data.get(off..end).ok_or(Error::BadTable)? });
        }
        if at != table.len() {
            return Err(Error::BadTable);
        }
        l10n::check_resources(files.iter().map(|f| (f.path, f.data))).map_err(Error::BadResource)?;
        for a in &manifest.abilities {
            let f = files.iter().find(|f| f.path == a.entry).ok_or(Error::MissingEntry)?;
            if f.data.len() < 64 || f.data[..4] != *b"\x7fELF" {
                return Err(Error::NotElf);
            }
        }
        Ok(Package { size, manifest, signature, files })
    }

    pub fn files(&self) -> &[File<'a>] {
        &self.files
    }

    pub fn file(&self, path: &str) -> Option<&'a [u8]> {
        self.files.iter().find(|f| f.path == path).map(|f| f.data)
    }
}

/// Build an unsigned package (the host tools and the tests; `tools/mkmap.py` writes the same format).
pub fn build(manifest: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
    let (mut table, mut data) = (Vec::new(), Vec::new());
    for (p, d) in files {
        table.extend_from_slice(&(p.len() as u16).to_le_bytes());
        table.extend_from_slice(&(data.len() as u32).to_le_bytes());
        table.extend_from_slice(&(d.len() as u32).to_le_bytes());
        table.extend_from_slice(p.as_bytes());
        data.extend_from_slice(d);
    }
    let mut body = Vec::new();
    body.extend_from_slice(manifest.as_bytes());
    body.extend_from_slice(&table);
    body.extend_from_slice(&data);
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    for v in [VERSION, manifest.len() as u32, files.len() as u32, table.len() as u32, crc32(&body), 0] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&body);
    out
}

// ---------------------------------------------------------------------------------------------------------------
// trust: who may sign, and whether unsigned programs may run
// ---------------------------------------------------------------------------------------------------------------

/// A key the system trusts to sign programs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedKey {
    pub name: String,
    pub key: [u8; 32],
    /// The first 8 bytes of SHA-512 of the key: what a package's signature block names.
    pub id: [u8; 8],
}

pub fn key_id(key: &[u8; 32]) -> [u8; 8] {
    metallium_ed25519::sha512(key)[..8].try_into().unwrap()
}

fn unhex32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// The trust store: `name = <64 hex digits>` lines, `#` comments. A bad line is an error (a store that silently drops a key
/// would be a surprise), and so is a name used twice.
pub fn parse_keys(text: &str) -> Result<Vec<TrustedKey>, Error> {
    let mut out: Vec<TrustedKey> = Vec::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let (name, hex) = line.split_once('=').ok_or(Error::BadManifest("trust store: line without ="))?;
        let (name, hex) = (name.trim(), hex.trim());
        let key = unhex32(hex).ok_or(Error::BadManifest("trust store: not 64 hex digits"))?;
        if !ident_ok(name) || out.iter().any(|k| k.name == name) {
            return Err(Error::BadManifest("trust store: bad or repeated key name"));
        }
        out.push(TrustedKey { name: name.into(), id: key_id(&key), key });
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// Developer mode: packages without a signature may be installed if their manifest says `unsigned = true`.
    pub allow_unsigned: bool,
}

impl Default for Policy {
    fn default() -> Policy {
        Policy { allow_unsigned: false }
    }
}

/// `allow_unsigned = true|false`. Anything else (including a typo) is an error and the caller keeps the strict default.
pub fn parse_policy(text: &str) -> Result<Policy, Error> {
    let mut p = Policy::default();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        match line.split_once('=').map(|(k, v)| (k.trim(), v.trim())) {
            Some(("allow_unsigned", "true")) => p.allow_unsigned = true,
            Some(("allow_unsigned", "false")) => p.allow_unsigned = false,
            _ => return Err(Error::BadManifest("policy: unknown line")),
        }
    }
    Ok(p)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustError {
    /// No signature, and the policy and manifest do not allow an unsigned program.
    Unsigned,
    /// Signed with a key the system does not know.
    UnknownKey,
    /// The signature does not match the package.
    BadSignature,
    /// No signature, and the package is bigger than [`MAX_PACKAGE_UNSIGNED`].
    UnsignedTooLarge,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trust {
    /// Signed by the trusted key of this name.
    Signed(String),
    /// Unsigned, allowed in developer mode.
    Unsigned,
}

/// Decide whether a (structurally valid) package may be installed.
pub fn check(pkg: &Package, keys: &[TrustedKey], policy: &Policy) -> Result<Trust, TrustError> {
    match &pkg.signature {
        Some(s) => {
            let k = keys.iter().find(|k| k.id == s.key_id).ok_or(TrustError::UnknownKey)?;
            if metallium_ed25519::verify(&k.key, s.signed, &s.sig) {
                Ok(Trust::Signed(k.name.clone()))
            } else {
                Err(TrustError::BadSignature)
            }
        }
        None if policy.allow_unsigned && pkg.manifest.unsigned && pkg.size > MAX_PACKAGE_UNSIGNED => Err(TrustError::UnsignedTooLarge),
        None if policy.allow_unsigned && pkg.manifest.unsigned => Ok(Trust::Unsigned),
        None => Err(TrustError::Unsigned),
    }
}

pub mod l10n;
pub mod update;

#[cfg(test)]
mod tests;
