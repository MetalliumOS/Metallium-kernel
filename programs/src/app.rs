//! The application SDK (runtime plan, phase 1): what an application written for the program manager sees instead of the raw ability board, capability slots and
//! syscalls. An application implements [`UIAbility`] (an interactive one: foreground and background as well) or [`ServiceAbility`] (a long-running one), gets an
//! [`AppContext`] in every callback and declares itself with [`metallium_app!`] / [`metallium_service!`]. Underneath it is the ability runtime of `ability.rs` (the
//! manager's board, woken by `WAKE_WORD`): nothing is polled between changes.
//!
//! What the context offers today (each part is backed by something that exists; the rest of the plan's list, such as windows, network, notifications and intents, comes
//! with the services behind it):
//! * [`AppContext::identity`], [`AppContext::lifecycle`], [`AppContext::api_level`];
//! * [`AppContext::storage`]: named byte blobs in the application's private directory (`/data`, which is the application's own: the manager's file session is scoped to it);
//! * [`AppContext::services`]: the capability-aware service registry (connect to a declared service, offer a declared one, reconnect after the provider restarts);
//! * [`AppContext::preferences`]: small text settings kept in one of those blobs;
//! * [`AppContext::save_state`] / [`AppContext::restored_state`]: two words that the manager keeps for the next instance after a crash;
//! * state restoration: an application that implements `save_state` / `restore_state` gets its bytes written to the storage when it goes to the background, is suspended or ends, and
//!   handed back after the next `on_create` (also after a crash that came after one of those points).
//!
//! Applications need the `files` permission in their manifest to use storage and preferences.
use crate::ability::{self, Ability};
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::Cell;

/// The level of this SDK's API (docs/ABI.md, "Compatibility contracts"): raised when a call is added, never lowered; an application built for level N runs on every system whose level is at least N.
pub const API_LEVEL: u32 = 1;

/// Where an application is in its life.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    /// `on_create` is running or has run, and the application has not been brought to the front or sent back yet.
    Created,
    Foreground,
    Background,
    /// Suspended by the manager (`on_suspend` ran, `on_resume` has not).
    Suspended,
    /// `on_destroy` is running.
    Destroying,
}

/// Who the running application is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    /// The package's id (what the manager passes as argv[1]; argv[0] when started some other way).
    pub name: String,
    /// The application's entry on the manager's board (what distinguishes several abilities of one package).
    pub entry: u64,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum StorageError {
    /// The name is empty, longer than 48 bytes, starts with '.', or has a character other than letters, digits, `.`, `_` and `-`.
    BadName,
    /// The file system refused or failed (no `files` permission, the directory's quota, no space).
    Io,
}

/// The application's private persistent storage: named blobs, each one a file of the application's directory.
#[derive(Clone, Copy)]
pub struct Storage(());

/// The blob the runtime keeps the application's saved state in (names starting with `_` are reserved for the runtime).
const STATE_BLOB: &str = "_state";

fn valid_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('_') && name.len() <= 48 && !name.starts_with('.') && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

impl Storage {
    fn path(name: &str) -> Result<String, StorageError> {
        if valid_name(name) {
            Ok(alloc::format!("/data/{name}"))
        } else {
            Err(StorageError::BadName)
        }
    }
    /// The blob `name`, or `None` if there is none.
    pub fn load(&self, name: &str) -> Result<Option<Vec<u8>>, StorageError> {
        let p = Self::path(name)?;
        if !crate::fs::exists(&p) {
            return Ok(None);
        }
        crate::fs::read(&p).map(Some).map_err(|_| StorageError::Io)
    }
    /// Make `name` hold `data` (the file system replaces a file whole or not at all).
    pub fn save(&self, name: &str, data: &[u8]) -> Result<(), StorageError> {
        crate::fs::write(&Self::path(name)?, data).map_err(|_| StorageError::Io)
    }
    pub fn remove(&self, name: &str) -> Result<(), StorageError> {
        let p = Self::path(name)?;
        if !crate::fs::exists(&p) {
            return Ok(());
        }
        crate::fs::remove_file(&p).map_err(|_| StorageError::Io)
    }
    /// The names of all blobs.
    pub fn list(&self) -> Result<Vec<String>, StorageError> {
        crate::fs::read_dir("/data").map(|l| l.into_iter().map(|e| e.name).filter(|n| !n.starts_with('_')).collect()).map_err(|_| StorageError::Io)
    }
    /// Everything saved so far is on the storage when this returns.
    pub fn flush(&self) -> Result<(), StorageError> {
        crate::fs::sync().map_err(|_| StorageError::Io)
    }
}

/// Small settings: `key=value` lines in the blob `preferences`. Keys are valid blob-style names; values are one line of text.
#[derive(Clone, Copy)]
pub struct Preferences(());

const PREFS: &str = "preferences";

impl Preferences {
    fn read(&self) -> Result<Vec<(String, String)>, StorageError> {
        let Some(b) = Storage(()).load(PREFS)? else { return Ok(Vec::new()) };
        Ok(String::from_utf8_lossy(&b).lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (String::from(k), String::from(v))).collect())
    }
    fn write(&self, all: &[(String, String)]) -> Result<(), StorageError> {
        let mut out = String::new();
        for (k, v) in all {
            out.push_str(k);
            out.push('=');
            out.push_str(v);
            out.push('\n');
        }
        Storage(()).save(PREFS, out.as_bytes())
    }
    pub fn get(&self, key: &str) -> Result<Option<String>, StorageError> {
        Ok(self.read()?.into_iter().find(|(k, _)| k == key).map(|(_, v)| v))
    }
    /// Set `key` (a valid name) to `value` (no line break).
    pub fn set(&self, key: &str, value: &str) -> Result<(), StorageError> {
        if !valid_name(key) || value.contains('\n') {
            return Err(StorageError::BadName);
        }
        let mut all = self.read()?;
        match all.iter_mut().find(|(k, _)| k == key) {
            Some(e) => e.1 = String::from(value),
            None => all.push((String::from(key), String::from(value))),
        }
        self.write(&all)
    }
    pub fn remove(&self, key: &str) -> Result<(), StorageError> {
        let mut all = self.read()?;
        all.retain(|(k, _)| k != key);
        self.write(&all)
    }
}

/// What an application gets in every callback.
pub struct AppContext {
    id: Identity,
    state: Cell<State>,
    restored: Cell<Option<(u64, u64)>>,
}

impl AppContext {
    #[doc(hidden)]
    pub fn new(name: &str, entry: u64) -> AppContext {
        AppContext { id: Identity { name: String::from(name), entry }, state: Cell::new(State::Created), restored: Cell::new(None) }
    }
    pub fn identity(&self) -> &Identity {
        &self.id
    }
    pub fn lifecycle(&self) -> State {
        self.state.get()
    }
    /// The SDK's API level (`API_LEVEL`).
    pub fn api_level(&self) -> u32 {
        API_LEVEL
    }
    pub fn storage(&self) -> Storage {
        Storage(())
    }
    pub fn preferences(&self) -> Preferences {
        Preferences(())
    }
    /// The service registry (`services.rs`): connect to a service the manifest says this application uses, or offer one it says it provides.
    pub fn services(&self) -> crate::services::Services {
        crate::services::Services(())
    }
    fn keep_state(&self, bytes: Option<Vec<u8>>) {
        let p = alloc::format!("/data/{STATE_BLOB}");
        match bytes {
            Some(b) => {
                let _ = crate::fs::write(&p, &b);
            }
            None => {
                if crate::fs::exists(&p) {
                    let _ = crate::fs::remove_file(&p);
                }
            }
        }
    }
    fn kept_state(&self) -> Option<Vec<u8>> {
        crate::fs::read(&alloc::format!("/data/{STATE_BLOB}")).ok()
    }
    /// Start an async task (`async_rt`): it runs between the callbacks, on the application's thread, and the application sleeps while no task is ready. See `async_rt::spawn`.
    pub fn spawn<F, T>(&self, f: F) -> crate::async_rt::JoinHandle<T>
    where
        F: core::future::Future<Output = T> + 'static,
        T: 'static,
    {
        crate::async_rt::spawn(f)
    }
    /// Keep two words for the next instance, if this one crashes (kept by the manager, not on the storage).
    pub fn save_state(&self, a: u64, b: u64) -> bool {
        ability::save(a, b)
    }
    /// What the previous instance saved with `save_state`, if this instance is a restart after a crash (valid in every callback).
    pub fn restored_state(&self) -> Option<(u64, u64)> {
        self.restored.get()
    }
}

/// An interactive application.
pub trait UIAbility {
    fn on_create(&mut self, _ctx: &AppContext) {}
    fn on_foreground(&mut self, _ctx: &AppContext) {}
    fn on_background(&mut self, _ctx: &AppContext) {}
    /// The manager suspends the (background) application: release what is not needed and stop work; no `on_tick` and no async task runs until `on_resume`.
    fn on_suspend(&mut self, _ctx: &AppContext) {}
    /// Back from suspension, into the background or straight to the foreground (`on_foreground` follows then).
    fn on_resume(&mut self, _ctx: &AppContext) {}
    fn on_destroy(&mut self, _ctx: &AppContext) {}
    /// The bytes to keep for the next instance: asked when the application goes to the background, is suspended and ends. `None` keeps nothing (and removes what was kept).
    fn save_state(&mut self, _ctx: &AppContext) -> Option<Vec<u8>> {
        None
    }
    /// What `save_state` last returned, handed over right after `on_create` when there is something (a restart, or after a crash that came after a save point).
    fn restore_state(&mut self, _ctx: &AppContext, _state: &[u8]) {}
    /// Every `tick_interval()` ticks (100 per second) while nothing else happens.
    fn on_tick(&mut self, _ctx: &AppContext) {}
    fn tick_interval(&self) -> u64 {
        10
    }
    /// Checked after every callback: `true` ends the application (after `on_destroy`).
    fn wants_exit(&self) -> bool {
        false
    }
}

/// A long-running application without a window.
pub trait ServiceAbility {
    fn on_create(&mut self, _ctx: &AppContext) {}
    fn on_destroy(&mut self, _ctx: &AppContext) {}
    /// As `UIAbility::save_state`: asked when the service ends.
    fn save_state(&mut self, _ctx: &AppContext) -> Option<Vec<u8>> {
        None
    }
    /// As `UIAbility::restore_state`.
    fn restore_state(&mut self, _ctx: &AppContext, _state: &[u8]) {}
    fn on_tick(&mut self, _ctx: &AppContext) {}
    fn tick_interval(&self) -> u64 {
        10
    }
    fn wants_exit(&self) -> bool {
        false
    }
}

#[doc(hidden)]
pub struct UiAdapter<A: UIAbility> {
    app: A,
    ctx: AppContext,
}

#[doc(hidden)]
pub struct ServiceAdapter<A: ServiceAbility> {
    app: A,
    ctx: AppContext,
}

impl<A: UIAbility> UiAdapter<A> {
    pub fn new(app: A, c: &crate::Ctx) -> Self {
        UiAdapter { app, ctx: AppContext::new(c.argv(1).or(c.argv(0)).unwrap_or("?"), c.arg) }
    }
}
impl<A: ServiceAbility> ServiceAdapter<A> {
    pub fn new(app: A, c: &crate::Ctx) -> Self {
        ServiceAdapter { app, ctx: AppContext::new(c.argv(1).or(c.argv(0)).unwrap_or("?"), c.arg) }
    }
}

impl<A: UIAbility> Ability for UiAdapter<A> {
    fn on_create(&mut self, restored: Option<(u64, u64)>) {
        self.ctx.restored.set(restored);
        self.app.on_create(&self.ctx);
        if let Some(b) = self.ctx.kept_state() {
            self.app.restore_state(&self.ctx, &b);
        }
    }
    fn on_suspend(&mut self) {
        self.ctx.state.set(State::Suspended);
        self.app.on_suspend(&self.ctx);
        let b = self.app.save_state(&self.ctx);
        self.ctx.keep_state(b);
    }
    fn on_resume(&mut self) {
        self.ctx.state.set(State::Background);
        self.app.on_resume(&self.ctx);
    }
    fn on_foreground(&mut self) {
        self.ctx.state.set(State::Foreground);
        self.app.on_foreground(&self.ctx);
    }
    fn on_background(&mut self) {
        self.ctx.state.set(State::Background);
        self.app.on_background(&self.ctx);
        let b = self.app.save_state(&self.ctx);
        self.ctx.keep_state(b);
    }
    fn on_destroy(&mut self) {
        self.ctx.state.set(State::Destroying);
        self.app.on_destroy(&self.ctx);
        let b = self.app.save_state(&self.ctx);
        self.ctx.keep_state(b);
    }
    fn on_tick(&mut self) {
        self.app.on_tick(&self.ctx);
    }
    fn tick_interval(&self) -> u64 {
        self.app.tick_interval()
    }
    fn poll(&mut self) -> Option<u64> {
        crate::async_rt::run_until_idle()
    }
    fn wants_exit(&self) -> bool {
        self.app.wants_exit()
    }
}

impl<A: ServiceAbility> Ability for ServiceAdapter<A> {
    fn on_create(&mut self, restored: Option<(u64, u64)>) {
        self.ctx.restored.set(restored);
        self.app.on_create(&self.ctx);
        if let Some(b) = self.ctx.kept_state() {
            self.app.restore_state(&self.ctx, &b);
        }
    }
    fn on_destroy(&mut self) {
        self.ctx.state.set(State::Destroying);
        self.app.on_destroy(&self.ctx);
        let b = self.app.save_state(&self.ctx);
        self.ctx.keep_state(b);
    }
    fn on_tick(&mut self) {
        self.app.on_tick(&self.ctx);
    }
    fn tick_interval(&self) -> u64 {
        self.app.tick_interval()
    }
    fn poll(&mut self) -> Option<u64> {
        crate::async_rt::run_until_idle()
    }
    fn wants_exit(&self) -> bool {
        self.app.wants_exit()
    }
}

/// Declare an interactive application: `metallium_app!(Type)` (it must be `Default`), or `metallium_app!(Type, |ctx| expression)` to build it from the start-up context.
/// The program's name is the type's name (its first 8 bytes; the package's manifest names the program the manager runs).
#[macro_export]
macro_rules! metallium_app {
    ($t:ty) => {
        $crate::metallium_app!($t, |_c| <$t as ::core::default::Default>::default());
    };
    ($t:ty, $make:expr) => {
        $crate::ability!(stringify!($t), |c: &$crate::Ctx| $crate::app::UiAdapter::new(($make)(c), c));
    };
}

/// Declare a long-running application without a window (see [`metallium_app!`]).
#[macro_export]
macro_rules! metallium_service {
    ($t:ty) => {
        $crate::metallium_service!($t, |_c| <$t as ::core::default::Default>::default());
    };
    ($t:ty, $make:expr) => {
        $crate::ability!(stringify!($t), |c: &$crate::Ctx| $crate::app::ServiceAdapter::new(($make)(c), c));
    };
}
