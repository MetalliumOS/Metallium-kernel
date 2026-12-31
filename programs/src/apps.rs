//! Apps on the screen: what the launcher shows and starts, and an app leaving the screen by itself.
//!
//! The program manager decides which app is in front (one at a time: the UI ability of a program with `permission = display` that is in the foreground) and tells the window
//! service, which shows only that app's windows; with none in front the home screen shows. Starting an app, or bringing it to the foreground, puts it in front and sends the one
//! before to the background. The launcher (`role = launcher`, and the desktop) lists the apps and starts them through [`Apps`]; an app goes to the background with
//! [`move_to_background`] (the window SDK does this when the user goes back from its last screen).
use crate::ability::PROGRAM_EP_SLOT;
use alloc::string::String;
use alloc::vec::Vec;

const OP_TO_BACK: u64 = 51;
const OP_APP_AT: u64 = 52;
const OP_APP_LAUNCH: u64 = 53;
const OP_APP_NAME: u64 = 54;
const OP_APP_ICON: u64 = 72;
const OP_APP_WIDGET: u64 = 74;
const OP_RECENT_AT: u64 = 56;
const OP_APP_CLOSE: u64 = 57;
const OP_APP_REMOVE: u64 = 73;
const E_REFUSED: u64 = 4;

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

fn call(w: [u64; 3]) -> Result<[u64; 3], AppsError> {
    match crate::call(PROGRAM_EP_SLOT, w) {
        (st, _) if st < 0 => Err(AppsError::NoManager),
        (_, r) if r[0] == 0 => Ok(r),
        (_, r) if r[0] == E_REFUSED => Err(AppsError::NotLauncher),
        (_, r) => Err(AppsError::Status(r[0])),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AppsError {
    /// Not started by the program manager.
    NoManager,
    /// Only the launcher and the desktop may list and start apps.
    NotLauncher,
    /// What the manager said (`progmgr`'s statuses: 1 no such app, 3 not in a state that allows it, ...).
    Status(u64),
}

/// An app the launcher can show.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AppEntry {
    /// The program's id (what [`Apps::launch`] takes).
    pub id: String,
    /// Its name from the manifest (at most 16 bytes; longer names are cut).
    pub name: String,
}

/// `ctx.apps()`: the launcher's view of the installed apps.
pub struct Apps(pub(crate) ());

impl Apps {
    /// Every installed app, in the manager's order (the order of installation).
    pub fn list(&self) -> Result<Vec<AppEntry>, AppsError> {
        list()
    }

    /// Start the app (its first UI ability) or bring it to the front when it runs.
    pub fn launch(&self, id: &str) -> Result<(), AppsError> {
        launch(id)
    }

    /// The apps that run, the one in front last first (recents).
    pub fn recent(&self) -> Result<Vec<RunningApp>, AppsError> {
        recent()
    }

    /// End the app (recents' swipe away): it hears `on_destroy`.
    pub fn close(&self, id: &str) -> Result<(), AppsError> {
        close(id)
    }
}

/// An app that runs, as recents shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningApp {
    pub id: String,
    pub name: String,
    /// Its UI ability's task: the window service's name for the program (`metallium_window`'s `show_app`).
    pub task: u64,
}

/// [`Apps::recent`] without an `AppContext`.
pub fn recent() -> Result<Vec<RunningApp>, AppsError> {
    let apps = list()?;
    let mut v = Vec::new();
    for n in 0..256u64 {
        match call([OP_RECENT_AT, n, 0]) {
            Ok(r) => {
                if let Some(a) = apps.get(r[2] as usize) {
                    v.push(RunningApp { id: a.id.clone(), name: a.name.clone(), task: r[1] });
                }
            }
            Err(AppsError::Status(1)) => break,
            Err(e) => return Err(e),
        }
    }
    Ok(v)
}

/// [`Apps::close`] without an `AppContext`.
pub fn close(id: &str) -> Result<(), AppsError> {
    let (a, b) = pack(id);
    call([OP_APP_CLOSE, a, b]).map(|_| ())
}

/// Whether the app is the user's to remove (the system's own are not). For the launcher and the desktop.
pub fn removable(id: &str) -> bool {
    let (a, b) = pack(id);
    call([OP_APP_REMOVE | 1 << 8, a, b]).is_ok()
}

/// Remove an app for good, with its data. Refused (`Status`) while it runs: [`close`] it first. For the launcher and the desktop.
pub fn remove(id: &str) -> Result<(), AppsError> {
    let (a, b) = pack(id);
    call([OP_APP_REMOVE, a, b]).map(|_| ())
}

/// [`Apps::list`] for code that has no `AppContext` at hand (an async task of the launcher).
pub fn list() -> Result<Vec<AppEntry>, AppsError> {
    let mut v = Vec::new();
    for n in 0..256u64 {
        match call([OP_APP_AT, n, 0]) {
            Ok(r) => {
                let id = unpack(r[1], r[2]);
                let (a, b) = pack(&id);
                let name = call([OP_APP_NAME, a, b]).map(|r| unpack(r[1], r[2])).unwrap_or_else(|_| id.clone());
                v.push(AppEntry { id, name });
            }
            Err(AppsError::Status(1)) => break,
            Err(e) => return Err(e),
        }
    }
    Ok(v)
}

/// The text of an installed app's own icon (its package's `res/icon`), if it has one. For the launcher and Settings, as [`list`] is.
pub fn icon(id: &str) -> Option<String> {
    let (a, b) = pack(id);
    let mut bytes = Vec::new();
    for offset in (0..1024u64).step_by(16) {
        let r = call([OP_APP_ICON | offset << 8, a, b]).ok()?;
        let chunk = [r[1].to_le_bytes(), r[2].to_le_bytes()].concat();
        let n = chunk.iter().position(|&c| c == 0).unwrap_or(16);
        bytes.extend_from_slice(&chunk[..n]);
        if n < 16 {
            break;
        }
    }
    (!bytes.is_empty()).then(|| String::from_utf8(bytes).ok()).flatten()
}

/// The tile sizes an app may hold its widget to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WidgetSize {
    Small,
    Medium,
    Wide,
}

/// How an app wants its home tile, from `res/widget` in its package.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Widget {
    /// The one size the tile is held to: the user cannot resize it.
    pub size: Option<WidgetSize>,
    /// The tile's colour (`0xRRGGBB`) in place of the user's, unless Look & feel turns apps' tints off.
    pub tint: Option<u32>,
}

/// An installed app's [`Widget`]. For the launcher and Settings.
pub fn widget(id: &str) -> Widget {
    let (a, b) = pack(id);
    let Ok(r) = call([OP_APP_WIDGET, a, b]) else { return Widget::default() };
    let size = match r[1] {
        1 => Some(WidgetSize::Small),
        2 => Some(WidgetSize::Medium),
        3 => Some(WidgetSize::Wide),
        _ => None,
    };
    Widget { size, tint: (r[2] >> 24 & 1 != 0).then_some((r[2] & 0xFF_FFFF) as u32) }
}

/// [`Apps::launch`] without an `AppContext`.
pub fn launch(id: &str) -> Result<(), AppsError> {
    let (a, b) = pack(id);
    call([OP_APP_LAUNCH, a, b]).map(|_| ())
}

/// This application leaves the screen: its UI ability goes to the background (`on_background` follows) and the home screen, or the app before, shows.
pub fn move_to_background() -> Result<(), AppsError> {
    call([OP_TO_BACK, 0, 0]).map(|_| ())
}
