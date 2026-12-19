//! Resources and localisation, as an application sees them (`AppContext::resources`; runtime plan, phase 4). The formats are in `metallium_map::l10n`.
//!
//! The program manager gives every program it starts a read-only *resource bundle* in slot [`RES_SLOT`]: the package's `res/` files and the
//! user's languages. Nothing is copied or asked for at a lookup: strings and assets are read straight from the mapping.
//! * [`Resources::string`] / [`Resources::get`]: a string for the user's languages (`res/strings/<locale>.txt`, then `res/strings.txt`); a missing
//!   one is its key, so an untranslated application still shows something.
//! * [`Resources::format`]: with placeholders filled (`{name}`); [`Resources::plural`]: the form for a count (`files.one`, `files.few`, ...,
//!   chosen by the rules of the language the string is written in), with `{n}` written as the user's locale writes numbers.
//! * [`Resources::asset`]: `res/l10n/<locale>/<path>` for the first of the user's languages that has one, else `res/<path>`: bytes in place.
//! * [`Resources::locales`], [`Resources::locale`], [`Resources::number`].
//!
//! When the user changes the languages, the manager rewrites them in every bundle and wakes the program: the application's `on_locale_changed`
//! runs, and lookups from then on use the new languages. A program not started by the manager has no bundle: keys, no assets, locale `en`.
use crate::msg::{E_INVALID, F_DATA};
use crate::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use alloc::string::String;
use alloc::vec::Vec;
use metallium_map::l10n::{self, Bundle};

/// Where a program started by the manager finds its bundle (map, not write). The manager grants it right after the start (a start can only fill slots 0 to 7,
/// and those are taken, 7 by the console), so it may arrive a moment after the program's first instruction: a lookup before then finds nothing and the next one tries again.
pub const RES_SLOT: u64 = 28;
/// A shell client sets the user's languages (control endpoint): `BEGIN`, the comma-separated list in the data field, then `w0 = 45`. Answers 14 for a list that is not valid.
pub const OP_LOCALE_SET: u64 = 45;

static BASE: AtomicUsize = AtomicUsize::new(0);
static LEN: AtomicUsize = AtomicUsize::new(0);
/// 0: not mapped (yet), 1: mapped.
static STATE: AtomicU32 = AtomicU32::new(0);

/// Map the bundle once it is there; its bytes, if this program has one.
fn bytes() -> Option<&'static [u8]> {
    if STATE.load(Ordering::Acquire) == 0 {
        let pages = crate::svc(38 /* SHM_INFO */, RES_SLOT, 0, 0, 0, 0)[0] as i64;
        let base = if pages > 0 { crate::map_anywhere(RES_SLOT, false) } else { -1 };
        if base > 0 {
            BASE.store(base as usize, Ordering::Relaxed);
            LEN.store((pages as usize & 0xFFFF_FFFF) * 4096, Ordering::Relaxed);
            STATE.store(1, Ordering::Release);
        }
    }
    if STATE.load(Ordering::Acquire) != 1 {
        return None;
    }
    // SAFETY: the bundle is mapped read-only at BASE for LEN bytes for the rest of the program's life (the manager frees it only when the program is gone).
    Some(unsafe { core::slice::from_raw_parts(BASE.load(Ordering::Relaxed) as *const u8, LEN.load(Ordering::Relaxed)) })
}

fn seq_word() -> Option<&'static AtomicU32> {
    let b = bytes()?;
    // SAFETY: the sequence word is at a 4-aligned offset at the start of the mapped page; the manager writes it atomically.
    Some(unsafe { &*(b.as_ptr().add(l10n::B_SEQ) as *const AtomicU32) })
}

/// The bundle's locale sequence number (even when stable), or `None` without a bundle: `ability::run` watches it.
pub(crate) fn locale_seq() -> Option<u32> {
    seq_word().map(|w| w.load(Ordering::Acquire))
}

/// The user's languages as the bundle says them now (a consistent copy: retried while the manager writes), and their sequence number.
fn read_locales() -> (String, u32) {
    let (Some(b), Some(w)) = (bytes(), seq_word()) else { return (String::from("en"), 0) };
    loop {
        let s = w.load(Ordering::Acquire);
        if s & 1 == 1 {
            core::hint::spin_loop();
            continue;
        }
        let n = (u32::from_le_bytes(b[l10n::B_LOCALES_LEN..l10n::B_LOCALES_LEN + 4].try_into().unwrap()) as usize).min(l10n::MAX_LOCALES_TEXT);
        let text = String::from_utf8_lossy(&b[l10n::B_LOCALES..l10n::B_LOCALES + n]).into_owned();
        if w.load(Ordering::Acquire) == s {
            return (if l10n::locales_ok(&text) { text } else { String::from("en") }, s);
        }
    }
}

/// What a context keeps between lookups: the chain and parsed tables for one locale sequence number.
#[derive(Default)]
pub(crate) struct Cache {
    seq: Option<u32>,
    list: String,
    chain: Vec<String>,
    tables: Vec<(Option<String>, Vec<(String, String)>)>,
    default_locale: String,
}

/// Resources and localisation (`AppContext::resources`).
pub struct Resources<'a> {
    pub(crate) cache: &'a core::cell::RefCell<Cache>,
}

impl Resources<'_> {
    fn fresh(&self) -> core::cell::RefMut<'_, Cache> {
        let mut c = self.cache.borrow_mut();
        let (list, seq) = read_locales();
        if c.seq != Some(seq) || c.list != list {
            c.chain = l10n::chain(&list);
            let b = bytes().and_then(Bundle::parse);
            c.tables = b.as_ref().map(|b| l10n::tables(b, &c.chain)).unwrap_or_default();
            c.default_locale = b.as_ref().map_or("en", |b| b.default_locale()).into();
            c.list = list;
            c.seq = Some(seq);
        }
        c
    }
    /// The user's languages, most wanted first.
    pub fn locales(&self) -> Vec<String> {
        self.fresh().list.split(',').map(String::from).collect()
    }
    /// The user's first language (what numbers are written for).
    pub fn locale(&self) -> String {
        self.fresh().list.split(',').next().unwrap_or("en").into()
    }
    /// The string `key` for the user's languages, if any table has it.
    pub fn get(&self, key: &str) -> Option<String> {
        self.fresh().tables.iter().find_map(|(_, t)| t.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()))
    }
    /// The string `key`, or the key itself when no table has it.
    pub fn string(&self, key: &str) -> String {
        self.get(key).unwrap_or_else(|| key.into())
    }
    /// The string `key` with its placeholders filled.
    pub fn format(&self, key: &str, args: &[(&str, &str)]) -> String {
        l10n::fill(&self.string(key), args)
    }
    /// The form of `key` for the count `n` (`key.one`, `key.few`, ... by the rules of each table's language, then `key.other`), with `{n}` written as the user's locale writes numbers.
    pub fn plural(&self, key: &str, n: u64) -> String {
        let num = l10n::format_fixed(&self.locale(), n.min(i64::MAX as u64) as i64, 0);
        let c = self.fresh();
        for (lang, t) in &c.tables {
            let cat = l10n::plural(lang.as_deref().unwrap_or(&c.default_locale), n);
            for k in [alloc::format!("{key}.{cat}"), alloc::format!("{key}.other")] {
                if let Some((_, v)) = t.iter().find(|(x, _)| *x == k) {
                    return l10n::fill(v, &[("n", &num)]);
                }
            }
        }
        key.into()
    }
    /// `value / 10^decimals` the way the user's first language writes numbers.
    pub fn number(&self, value: i64, decimals: u32) -> String {
        l10n::format_fixed(&self.locale(), value, decimals)
    }
    /// The asset at `path` (under `res/`): a translated one for the first of the user's languages that has it, else the plain one. Bytes in place.
    pub fn asset(&self, path: &str) -> Option<&'static [u8]> {
        let b = Bundle::parse(bytes()?)?;
        let chain = self.fresh().chain.clone();
        l10n::find_asset(&b, &chain, path)
    }
}

/// Set the user's languages through the control endpoint in slot `ep` (a shell client, `progctl`): `Err(status)` when refused (14: not a valid list).
pub fn set_locales_through(ep: u64, list: &str) -> Result<(), u64> {
    if !l10n::locales_ok(list) {
        return Err(E_INVALID);
    }
    crate::intents::begin(ep).map_err(|_| 5u64)?;
    crate::intents::put_field(ep, F_DATA, list.as_bytes()).map_err(|_| E_INVALID)?;
    match crate::call(ep, [OP_LOCALE_SET, 0, 0]) {
        (0, r) if r[0] == 0 => Ok(()),
        (0, r) => Err(r[0]),
        _ => Err(5),
    }
}
