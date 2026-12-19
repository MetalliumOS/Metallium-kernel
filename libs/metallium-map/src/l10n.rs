//! Resources and localisation (runtime plan, phase 4): what a package's `res/` files are, how strings are written and looked up, and the
//! *resource bundle* the program manager hands a running program.
//!
//! **In the package.** Everything under `res/` is a resource, at most [`MAX_RESOURCE_BYTES`] in all. Two kinds of path mean something:
//! * `res/strings.txt` (the default strings) and `res/strings/<locale>.txt` (a translation): `key = value` lines, see [`parse_strings`];
//! * `res/l10n/<locale>/<path>`: a translated version of the asset `res/<path>` (an image with text in it, a sound).
//!
//! A locale is a BCP 47 tag of the common shape: a language of 2 or 3 lowercase letters, then optional subtags of 2 to 8 letters or digits
//! (`de`, `de-CH`, `zh-Hant-TW`). A package whose strings files do not parse, or that names a locale badly, is refused when it is installed.
//!
//! **Lookup.** The user's languages, most wanted first (`de-CH,fr`), become a *chain*: each tag followed by its shorter forms (`de-CH`, `de`, `fr`);
//! a string or asset is taken from the first locale of the chain that has it, then from the defaults. Plural forms are keys with a category
//! suffix (`files.one`, `files.few`, `files.other`) chosen by [`plural`] for the language of the file the string came from.
//!
//! **The bundle.** One shared, read-only memory object per running program: a header with the user's languages (a seqlock: the sequence word is
//! odd while the manager rewrites them), then a table of the package's resources and their bytes. See [`build_bundle`] and [`Bundle`].
use alloc::string::String;
use alloc::vec::Vec;

/// Most bytes of all of a package's `res/` files together.
pub const MAX_RESOURCE_BYTES: usize = 256 * 1024;
/// Longest locale tag, and longest list of the user's languages (comma separated).
pub const MAX_TAG: usize = 35;
pub const MAX_LOCALES_TEXT: usize = 96;
/// Longest key of a strings file, and longest value.
pub const MAX_KEY: usize = 64;
pub const MAX_VALUE: usize = 1024;

/// Whether `t` is a locale tag this system understands (see the module text).
pub fn locale_ok(t: &str) -> bool {
    if t.is_empty() || t.len() > MAX_TAG {
        return false;
    }
    let mut parts = t.split('-');
    let lang = parts.next().unwrap_or("");
    (2..=3).contains(&lang.len()) && lang.bytes().all(|b| b.is_ascii_lowercase()) && parts.all(|p| (2..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// Whether a list of the user's languages is valid: comma-separated tags, at least one, at most `MAX_LOCALES_TEXT` bytes.
pub fn locales_ok(list: &str) -> bool {
    !list.is_empty() && list.len() <= MAX_LOCALES_TEXT && list.split(',').all(locale_ok)
}

/// The lookup chain of a list of languages: every tag, followed by its shorter forms, each once (`de-CH,fr,de` gives `de-CH`, `de`, `fr`).
pub fn chain(list: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for tag in list.split(',').map(str::trim).filter(|t| locale_ok(t)) {
        let mut t = tag;
        loop {
            if !out.iter().any(|x| x == t) {
                out.push(t.into());
            }
            match t.rfind('-') {
                Some(i) => t = &t[..i],
                None => break,
            }
        }
    }
    out
}

/// The language subtag of a locale (`de` of `de-CH`).
pub fn language(tag: &str) -> &str {
    tag.split('-').next().unwrap_or(tag)
}

fn key_ok(k: &str) -> bool {
    !k.is_empty() && k.len() <= MAX_KEY && k.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-'))
}

/// Read a strings file: UTF-8, one `key = value` a line. Blank lines and lines starting with `#` are skipped; a `#` later on a line is text.
/// Keys are `[a-z0-9_.-]`, at most 64 bytes, each once. Values are trimmed; `\n`, `\t`, `\\` and `\s` (a space, for one at either end) are the
/// escapes, any other backslash is an error. Placeholders (`{name}`, `{0}`) are text here: [`fill`] replaces them.
pub fn parse_strings(bytes: &[u8]) -> Result<Vec<(String, String)>, &'static str> {
    let text = core::str::from_utf8(bytes).map_err(|_| "a strings file is not UTF-8")?;
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (k, v) = line.split_once('=').ok_or("a strings line without =")?;
        let (k, v) = (k.trim(), v.trim());
        if !key_ok(k) {
            return Err("a bad string key");
        }
        if out.iter().any(|(x, _)| x == k) {
            return Err("a string key twice");
        }
        let mut val = String::new();
        let mut it = v.chars();
        while let Some(c) = it.next() {
            if c != '\\' {
                val.push(c);
                continue;
            }
            val.push(match it.next() {
                Some('n') => '\n',
                Some('t') => '\t',
                Some('s') => ' ',
                Some('\\') => '\\',
                _ => return Err("a bad escape in a string"),
            });
        }
        if val.len() > MAX_VALUE {
            return Err("a string is too long");
        }
        out.push((k.into(), val));
    }
    Ok(out)
}

/// Replace the placeholders `{name}` of `template` with the values given (a `{` that does not start a known placeholder stays as it is).
pub fn fill(template: &str, args: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match after.find('}').map(|j| (&after[..j], j)).and_then(|(name, j)| args.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v, j))) {
            Some((v, j)) => {
                out.push_str(v);
                rest = &after[j + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The plural category of the count `n` in the language of `tag` (the CLDR rules for whole numbers, for the languages listed; any other language
/// has `one` for 1 and `other` for the rest, and the languages that do not inflect have `other` only).
pub fn plural(tag: &str, n: u64) -> &'static str {
    let (m10, m100) = (n % 10, n % 100);
    match language(tag) {
        "ja" | "zh" | "ko" | "th" | "vi" | "id" | "ms" | "tr" | "hu" | "ka" => "other",
        "fr" | "pt" if n <= 1 => "one",
        "fr" | "pt" => "other",
        "ru" | "uk" | "be" | "sr" | "hr" | "bs" => {
            if m10 == 1 && m100 != 11 {
                "one"
            } else if (2..=4).contains(&m10) && !(12..=14).contains(&m100) {
                "few"
            } else {
                "many"
            }
        }
        "pl" => {
            if n == 1 {
                "one"
            } else if (2..=4).contains(&m10) && !(12..=14).contains(&m100) {
                "few"
            } else {
                "many"
            }
        }
        "cs" | "sk" => match n {
            1 => "one",
            2..=4 => "few",
            _ => "other",
        },
        "ar" => match n {
            0 => "zero",
            1 => "one",
            2 => "two",
            _ if (3..=10).contains(&m100) => "few",
            _ if m100 >= 11 => "many",
            _ => "other",
        },
        _ if n == 1 => "one",
        _ => "other",
    }
}

/// The decimal mark and the group separator of a locale (a small table: the common ones; others get `.` and `,`).
pub fn separators(tag: &str) -> (char, Option<char>) {
    match tag {
        "de-CH" | "it-CH" | "fr-CH" | "de-LI" => ('.', Some('\u{2019}')),
        _ => match language(tag) {
            "de" | "nl" | "it" | "es" | "pt" | "da" | "id" | "tr" | "el" | "ro" | "sl" | "hr" | "sr" => (',', Some('.')),
            "fr" | "sv" | "nb" | "no" | "fi" | "cs" | "sk" | "pl" | "ru" | "uk" | "hu" | "bg" => (',', Some('\u{202F}')),
            "ja" | "zh" | "ko" | "en" | "th" | "he" => ('.', Some(',')),
            _ => ('.', Some(',')),
        },
    }
}

/// Write `value / 10^decimals` the way `tag` writes numbers: `format_fixed("de-CH", 12345675, 1)` is `1’234’567.5`. At most 9 decimals.
pub fn format_fixed(tag: &str, value: i64, decimals: u32) -> String {
    let decimals = decimals.min(9);
    let (mark, group) = separators(tag);
    let p = 10u64.pow(decimals);
    let a = value.unsigned_abs();
    let (int, frac) = (a / p, a % p);
    let digits = alloc::format!("{int}");
    let mut out = String::new();
    if value < 0 {
        out.push('-');
    }
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            if let Some(g) = group {
                out.push(g);
            }
        }
        out.push(c);
    }
    if decimals > 0 {
        out.push(mark);
        out.push_str(&alloc::format!("{frac:0width$}", width = decimals as usize));
    }
    out
}

/// What a resource path means.
#[derive(Debug, PartialEq, Eq)]
pub enum ResPath<'a> {
    /// The default strings (`res/strings.txt`).
    Strings,
    /// A translation (`res/strings/<locale>.txt`).
    Translation(&'a str),
    /// A translated asset (`res/l10n/<locale>/<path>`): the locale and the asset's path.
    Localised(&'a str, &'a str),
    /// Any other asset, by its path under `res/`.
    Asset(&'a str),
}

/// Classify a path under `res/` (without the `res/`); `Err` for a strings or `l10n` path that is not well formed.
pub fn classify(p: &str) -> Result<ResPath<'_>, &'static str> {
    if p == "strings.txt" {
        return Ok(ResPath::Strings);
    }
    if let Some(rest) = p.strip_prefix("strings/") {
        let tag = rest.strip_suffix(".txt").ok_or("a file in res/strings that is not <locale>.txt")?;
        return if locale_ok(tag) { Ok(ResPath::Translation(tag)) } else { Err("a translation named with a bad locale") };
    }
    if let Some(rest) = p.strip_prefix("l10n/") {
        let (tag, path) = rest.split_once('/').ok_or("res/l10n needs <locale>/<path>")?;
        return if locale_ok(tag) { Ok(ResPath::Localised(tag, path)) } else { Err("res/l10n names a bad locale") };
    }
    Ok(ResPath::Asset(p))
}

/// Check the resources of a package (`files`: path, bytes, every file of the package): the total size, the paths, and that every strings file parses.
pub fn check_resources<'a>(files: impl Iterator<Item = (&'a str, &'a [u8])>) -> Result<(), &'static str> {
    let mut total = 0usize;
    for (path, data) in files {
        let Some(p) = path.strip_prefix("res/") else { continue };
        total += data.len();
        if total > MAX_RESOURCE_BYTES {
            return Err("the resources are larger than 256 KiB");
        }
        match classify(p)? {
            ResPath::Strings | ResPath::Translation(_) => {
                parse_strings(data)?;
            }
            _ => {}
        }
    }
    Ok(())
}

// ---- the bundle ----

pub const BUNDLE_MAGIC: u32 = u32::from_le_bytes(*b"MRES");
pub const BUNDLE_VERSION: u32 = 1;
/// Header: magic, version, locale sequence (odd while the manager writes), locale text length, number of files, total length, then the locale text.
pub const B_MAGIC: usize = 0;
pub const B_VERSION: usize = 4;
pub const B_SEQ: usize = 8;
pub const B_LOCALES_LEN: usize = 12;
pub const B_FILES: usize = 16;
pub const B_TOTAL: usize = 20;
pub const B_LOCALES: usize = 24;
/// The language of the default strings (the manifest's `default_locale`), zero-padded.
pub const B_DEFAULT: usize = B_LOCALES + MAX_LOCALES_TEXT;
/// The file table: `u32` name offset, `u32` name length, `u32` data offset, `u32` data length, for each file.
pub const B_TABLE: usize = B_DEFAULT + 40;
pub const B_ENTRY: usize = 16;

/// The size of the bundle of these resources (paths under `res/`, without it).
pub fn bundle_len(files: &[(&str, &[u8])]) -> usize {
    B_TABLE + files.len() * B_ENTRY + files.iter().map(|(p, d)| p.len() + d.len()).sum::<usize>()
}

/// Write a bundle into `out` (at least `bundle_len` bytes, zeroed): the resources (paths without `res/`), the language of the default strings and the user's languages.
pub fn build_bundle(out: &mut [u8], files: &[(&str, &[u8])], default_locale: &str, locales: &str) {
    let put = |out: &mut [u8], at: usize, v: u32| out[at..at + 4].copy_from_slice(&v.to_le_bytes());
    put(out, B_MAGIC, BUNDLE_MAGIC);
    put(out, B_VERSION, BUNDLE_VERSION);
    put(out, B_FILES, files.len() as u32);
    write_locales(out, locales, 0);
    let d = default_locale.len().min(MAX_TAG);
    out[B_DEFAULT..B_DEFAULT + d].copy_from_slice(&default_locale.as_bytes()[..d]);
    let mut at = B_TABLE + files.len() * B_ENTRY;
    for (i, (p, d)) in files.iter().enumerate() {
        let e = B_TABLE + i * B_ENTRY;
        put(out, e, at as u32);
        put(out, e + 4, p.len() as u32);
        out[at..at + p.len()].copy_from_slice(p.as_bytes());
        at += p.len();
        put(out, e + 8, at as u32);
        put(out, e + 12, d.len() as u32);
        out[at..at + d.len()].copy_from_slice(d);
        at += d.len();
    }
    put(out, B_TOTAL, at as u32);
}

/// Write the user's languages into a bundle's header, with the sequence number `seq` (even) after it. (The manager's writer uses atomics on the
/// sequence word around this; here it is written plainly.)
pub fn write_locales(out: &mut [u8], locales: &str, seq: u32) {
    let n = locales.len().min(MAX_LOCALES_TEXT);
    out[B_LOCALES..B_LOCALES + MAX_LOCALES_TEXT].fill(0);
    out[B_LOCALES..B_LOCALES + n].copy_from_slice(&locales.as_bytes()[..n]);
    out[B_LOCALES_LEN..B_LOCALES_LEN + 4].copy_from_slice(&(n as u32).to_le_bytes());
    out[B_SEQ..B_SEQ + 4].copy_from_slice(&seq.to_le_bytes());
}

/// A bundle, read (from a mapping that does not change under it except for the locale header, which the reader takes with the seqlock).
pub struct Bundle<'a> {
    b: &'a [u8],
}

fn rd(b: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize)
}

impl<'a> Bundle<'a> {
    /// Check the header and table; `None` if it is not a bundle or a table entry points outside it.
    pub fn parse(b: &'a [u8]) -> Option<Bundle<'a>> {
        if rd(b, B_MAGIC)? as u32 != BUNDLE_MAGIC || rd(b, B_VERSION)? as u32 != BUNDLE_VERSION {
            return None;
        }
        let (n, total) = (rd(b, B_FILES)?, rd(b, B_TOTAL)?);
        if total > b.len() || n > 4096 || B_TABLE + n * B_ENTRY > total {
            return None;
        }
        let me = Bundle { b: &b[..total] };
        for i in 0..n {
            me.entry(i)?;
        }
        Some(me)
    }
    fn entry(&self, i: usize) -> Option<(&'a str, &'a [u8])> {
        let e = B_TABLE + i * B_ENTRY;
        let (no, nl, d, dl) = (rd(self.b, e)?, rd(self.b, e + 4)?, rd(self.b, e + 8)?, rd(self.b, e + 12)?);
        let name = core::str::from_utf8(self.b.get(no..no.checked_add(nl)?)?).ok()?;
        Some((name, self.b.get(d..d.checked_add(dl)?)?))
    }
    pub fn len(&self) -> usize {
        rd(self.b, B_FILES).unwrap_or(0)
    }
    /// The language of the default strings (`en` if the header's is not a valid tag).
    pub fn default_locale(&self) -> &'a str {
        let f = &self.b[B_DEFAULT..B_DEFAULT + MAX_TAG];
        let t = core::str::from_utf8(&f[..f.iter().position(|&c| c == 0).unwrap_or(MAX_TAG)]).unwrap_or("");
        if locale_ok(t) { t } else { "en" }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// The resource at `path` (under `res/`, without it), exactly.
    pub fn file(&self, path: &str) -> Option<&'a [u8]> {
        (0..self.len()).filter_map(|i| self.entry(i)).find(|(n, _)| *n == path).map(|(_, d)| d)
    }
    /// Every resource path.
    pub fn paths(&self) -> impl Iterator<Item = &'a str> + '_ {
        (0..self.len()).filter_map(|i| self.entry(i)).map(|(n, _)| n)
    }
}

/// The asset `path` for the lookup chain `chain`: the first translated one (`l10n/<locale>/<path>`), else the plain one.
pub fn find_asset<'a>(b: &Bundle<'a>, chain: &[String], path: &str) -> Option<&'a [u8]> {
    chain.iter().find_map(|t| b.file(&alloc::format!("l10n/{t}/{path}"))).or_else(|| b.file(path))
}

/// The strings tables for a lookup chain, in order (the locale each came from, `None` for the defaults, and its strings).
pub fn tables(b: &Bundle<'_>, chain: &[String]) -> Vec<(Option<String>, Vec<(String, String)>)> {
    let mut v: Vec<(Option<String>, Vec<(String, String)>)> = chain.iter().filter_map(|t| b.file(&alloc::format!("strings/{t}.txt")).and_then(|d| parse_strings(d).ok()).map(|s| (Some(t.clone()), s))).collect();
    if let Some(s) = b.file("strings.txt").and_then(|d| parse_strings(d).ok()) {
        v.push((None, s));
    }
    v
}
