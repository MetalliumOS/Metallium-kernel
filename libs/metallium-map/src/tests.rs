extern crate std;
use super::*;
use std::vec;
use std::vec::Vec;

const MANIFEST: &str = "id = counter\nname = Counter\nversion = 1.0.0\nunsigned = true\nheap_pages = 64\nclass = background\npermission = files\nability = main ui bin/counter\nability = sync service bin/sync\n";

fn elf() -> Vec<u8> {
    let mut v = vec![0u8; 100];
    v[..4].copy_from_slice(b"\x7fELF");
    v
}

fn pkg() -> Vec<u8> {
    let e = elf();
    build(MANIFEST, &[("bin/counter", &e), ("bin/sync", &e), ("res/icon.txt", b"icon")])
}

#[test]
fn round_trip() {
    let b = pkg();
    let p = Package::parse(&b).unwrap();
    let m = &p.manifest;
    assert_eq!((m.id.as_str(), m.name.as_str(), m.version.as_str()), ("counter", "Counter", "1.0.0"));
    assert!(m.unsigned && m.files && !m.network);
    assert_eq!((m.heap_pages, m.threads, m.class), (64, 0, Class::Background));
    assert_eq!(m.abilities.len(), 2);
    assert_eq!(m.ability("sync").unwrap().kind, Kind::Service);
    assert_eq!(p.file("res/icon.txt"), Some(&b"icon"[..]));
    assert_eq!(p.file("nope"), None);
    assert_eq!(p.files().len(), 3);
}

/// Under Miri (about 100x slower) the exhaustive byte sweeps look at every 37th byte instead of every byte.
const MIRI_STRIDE: usize = if cfg!(miri) { 37 } else { 1 };

#[test]
fn every_corruption_is_refused() {
    let b = pkg();
    // flipping any single byte of the body is caught by the checksum, of the header by the header checks
    for i in (0..b.len()).step_by(MIRI_STRIDE) {
        let mut c = b.clone();
        c[i] ^= 0x01;
        assert!(Package::parse(&c).is_err(), "byte {i} flipped went unnoticed");
    }
    // every truncation is refused
    for n in (0..b.len()).step_by(MIRI_STRIDE) {
        assert!(Package::parse(&b[..n]).is_err(), "truncated to {n}");
    }
}

#[test]
fn parser_never_panics_on_noise() {
    let mut s = 0x1234_5678u32;
    for _ in 0..if cfg!(miri) { 100 } else { 3000 } {
        let n = (s % 300) as usize;
        let mut v: Vec<u8> = (0..n).map(|_| { s = s.wrapping_mul(1664525).wrapping_add(1013904223); (s >> 24) as u8 }).collect();
        if n > 8 && s & 1 == 0 {
            v[..8].copy_from_slice(MAGIC);
        }
        let _ = Package::parse(&v);
        let _ = parse_manifest(&std::string::String::from_utf8_lossy(&v));
    }
}

#[test]
fn manifest_rules() {
    let ok = |t: &str| parse_manifest(t).is_ok();
    let base = "id = a\nversion = 1\nability = m ui bin/a\n";
    assert!(ok(base));
    assert!(!ok("version = 1\nability = m ui bin/a\n"), "no id");
    assert!(!ok("id = a\nability = m ui bin/a\n"), "no version");
    assert!(!ok("id = a\nversion = 1\n"), "no ability");
    assert!(!ok(&std::format!("{base}extra = 1\n")), "unknown key");
    assert!(!ok(&std::format!("{base}id = b\n")), "duplicate key");
    assert!(!ok(&std::format!("{base}permission = root\n")), "unknown permission");
    assert!(!ok(&std::format!("{base}heap_pages = 0\n")) && !ok(&std::format!("{base}heap_pages = 20000\n")));
    assert!(!ok(&std::format!("{base}threads = 9\n")));
    assert!(ok(&std::format!("{base}quota = 100\n")) && ok(&std::format!("{base}quota = 1024\n")));
    assert!(!ok(&std::format!("{base}quota = 0\n")) && !ok(&std::format!("{base}quota = 1025\n")) && !ok(&std::format!("{base}quota = many\n")), "quota range");
    assert_eq!(parse_manifest(&std::format!("{base}quota = 100\n")).unwrap().quota, 100);
    assert_eq!(parse_manifest(base).unwrap().quota, 0, "no quota: the default");
    assert!(!ok(&std::format!("{base}ability = m ui bin/b\n")), "duplicate ability");
    assert!(!ok("id = A\nversion = 1\nability = m ui bin/a\n"), "upper case id");
    assert!(!ok("id = abcdefghijklmnopq\nversion = 1\nability = m ui bin/a\n"), "id too long");
    assert!(!ok("id = ..\nversion = 1\nability = m ui bin/a\n"), "dotted id");
    assert!(!ok("id = a\nversion = 1\nability = m ui ../a\n"), "escaping path");
    assert!(!ok("id = a\nversion = 1\nability = m ui /a\n"), "absolute path");
    assert!(!ok("id = a\nversion = 1\nability = m gui bin/a\n"), "unknown kind");
    assert!(ok("# comment\nid = a # trailing\n\nversion = 1\nability = m ui bin/a\n"));
}

#[test]
fn paths() {
    for p in ["a", "a/b", "bin/x.y"] {
        assert!(path_ok(p), "{p}");
    }
    for p in ["", "/a", "a/", "a//b", "a/./b", "a/../b", "..", "a\\b", "a\nb"] {
        assert!(!path_ok(p), "{p:?}");
    }
}

#[test]
fn package_rules() {
    let e = elf();
    // an ability whose entry is missing, or not an ELF file
    assert_eq!(Package::parse(&build(MANIFEST, &[("bin/counter", &e)])).unwrap_err(), Error::MissingEntry);
    assert_eq!(Package::parse(&build(MANIFEST, &[("bin/counter", &e), ("bin/sync", b"not an elf file at all, but long enough to pass the length check ..........")])).unwrap_err(), Error::NotElf);
    // duplicate and unsafe paths in the table
    assert_eq!(Package::parse(&build(MANIFEST, &[("bin/counter", &e), ("bin/sync", &e), ("bin/sync", &e)])).unwrap_err(), Error::BadPath);
    assert_eq!(Package::parse(&build(MANIFEST, &[("bin/counter", &e), ("bin/sync", &e), ("../x", b"x")])).unwrap_err(), Error::BadPath);
    // a table entry that points outside the data
    let mut b = pkg();
    let tstart = HEADER + MANIFEST.len();
    b[tstart + 6..tstart + 10].copy_from_slice(&u32::MAX.to_le_bytes());
    let crc = crc32(&b[HEADER..]);
    b[24..28].copy_from_slice(&crc.to_le_bytes());
    assert_eq!(Package::parse(&b).unwrap_err(), Error::BadTable);
    // wrong magic and version
    let mut b = pkg();
    b[0] = b'X';
    assert_eq!(Package::parse(&b).unwrap_err(), Error::BadMagic);
    let mut b = pkg();
    b[8] = 2;
    assert_eq!(Package::parse(&b).unwrap_err(), Error::BadVersion);
    // too many files
    let many: Vec<(std::string::String, Vec<u8>)> = (0..=MAX_FILES).map(|i| (std::format!("f{i}"), vec![1u8])).collect();
    let refs: Vec<(&str, &[u8])> = many.iter().map(|(p, d)| (p.as_str(), d.as_slice())).collect();
    assert_eq!(Package::parse(&build(MANIFEST, &refs)).unwrap_err(), Error::TooLarge);
}

#[test]
fn package_size_grows_with_trust() {
    let e = elf();
    let big = |n: usize| build(MANIFEST, &[("bin/counter", &e), ("bin/sync", &e), ("data/blob", &vec![7u8; n])]);
    // an unsigned package (developer mode, and it asks for it) may be 4 MiB, not more
    let under = big(MAX_PACKAGE_UNSIGNED - 4096);
    let p = Package::parse(&under).unwrap();
    assert!(p.size <= MAX_PACKAGE_UNSIGNED);
    assert_eq!(check(&p, &[], &Policy { allow_unsigned: true }), Ok(Trust::Unsigned));
    let over = big(MAX_PACKAGE_UNSIGNED + 1);
    let p = Package::parse(&over).unwrap(); // (structurally fine: the size is the trust check's business)
    assert_eq!(check(&p, &[], &Policy { allow_unsigned: true }), Err(TrustError::UnsignedTooLarge));
    // without developer mode it is simply unsigned, whatever its size
    assert_eq!(check(&p, &[], &Policy::default()), Err(TrustError::Unsigned));
    // the parser's own ceiling covers a signed browser and nothing near memory exhaustion
    assert!(Package::parse(&big(MAX_PACKAGE - 4096)).is_ok());
    assert_eq!(Package::parse(&big(MAX_PACKAGE)).unwrap_err(), Error::TooLarge);
}

#[test]
fn crc_known_value() {
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
}

// ---- signatures and trust (the fixtures were made by tools/mkmap.py, i.e. by Python's `cryptography` package) ----
const FIXTURE_UNSIGNED: &str = "4d4554414c4d415001000000b0000000030000003d00000016c06f80000000006964203d20636f756e7465720a6e616d65203d20436f756e7465720a76657273696f6e203d20312e302e300a756e7369676e6564203d20747275650a686561705f7061676573203d2036340a636c617373203d206261636b67726f756e640a7065726d697373696f6e203d2066696c65730a6162696c697479203d206d61696e2075692062696e2f636f756e7465720a6162696c697479203d2073796e6320736572766963652062696e2f73796e630a0b00000000006400000062696e2f636f756e7465720800640000006400000062696e2f73796e630c00c8000000040000007265732f69636f6e2e7478747f454c460000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000007f454c4600000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000069636f6e";
const FIXTURE_SIGNED: &str = "4d4554414c4d415001000000b0000000030000003d00000016c06f80480000006964203d20636f756e7465720a6e616d65203d20436f756e7465720a76657273696f6e203d20312e302e300a756e7369676e6564203d20747275650a686561705f7061676573203d2036340a636c617373203d206261636b67726f756e640a7065726d697373696f6e203d2066696c65730a6162696c697479203d206d61696e2075692062696e2f636f756e7465720a6162696c697479203d2073796e6320736572766963652062696e2f73796e630a0b00000000006400000062696e2f636f756e7465720800640000006400000062696e2f73796e630c00c8000000040000007265732f69636f6e2e7478747f454c460000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000007f454c4600000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000069636f6ebb39261bf84b32c92a0a11c16a1c12aa565ee75f6e0b3fe29931706e96f024e1e84e2cbfc265ae1ae969a6390e3bb4f9ccbf3b3be6d7b4001f87a6d40980bd9c15dbcb1af4970407";
const KEY: &str = "f91a1d1445f5041ced24082f877ace74bd612467f137add9739fefb746cb3236";
const OTHER_KEY: &str = "d3809747ef2a266a272f28a247bc8e5f33fb98534032cc0a4926bc8a705e2269";

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}

fn trusted(name: &str, hex: &str) -> TrustedKey {
    let key: [u8; 32] = unhex(hex).try_into().unwrap();
    TrustedKey { name: name.into(), id: key_id(&key), key }
}

#[test]
fn the_rust_builder_writes_what_the_python_tool_writes() {
    let e = elf();
    assert_eq!(build(MANIFEST, &[("bin/counter", &e), ("bin/sync", &e), ("res/icon.txt", b"icon")]), unhex(FIXTURE_UNSIGNED));
}

#[test]
fn signed_packages() {
    let signed = unhex(FIXTURE_SIGNED);
    let p = Package::parse(&signed).unwrap();
    assert!(p.signature.is_some());
    let strict = Policy::default();
    let keys = [trusted("test", KEY)];
    assert_eq!(check(&p, &keys, &strict), Ok(Trust::Signed("test".into())));
    // a key the system does not know, and a key list that has the right id but the wrong key
    assert_eq!(check(&p, &[trusted("other", OTHER_KEY)], &strict), Err(TrustError::UnknownKey));
    assert_eq!(check(&p, &[], &strict), Err(TrustError::UnknownKey));
    let mut liar = trusted("liar", OTHER_KEY);
    liar.id = keys[0].id;
    assert_eq!(check(&p, &[liar], &strict), Err(TrustError::BadSignature));
    // developer mode does not make a signed package less checked
    assert_eq!(check(&p, &[trusted("other", OTHER_KEY)], &Policy { allow_unsigned: true }), Err(TrustError::UnknownKey));
}

#[test]
fn every_change_to_a_signed_package_is_caught() {
    let signed = unhex(FIXTURE_SIGNED);
    let keys = [trusted("test", KEY)];
    let strict = Policy::default();
    // change one byte anywhere before the signature and repair the checksum: only the signature can notice
    let sig_at = signed.len() - SIG_LEN;
    let mut caught = 0;
    let mut tried = 0;
    for i in (0..sig_at).step_by(MIRI_STRIDE) {
        tried += 1;
        let mut b = signed.clone();
        b[i] ^= 0x01;
        if i >= HEADER {
            let crc = crc32(&b[HEADER..sig_at]);
            b[24..28].copy_from_slice(&crc.to_le_bytes());
        }
        match Package::parse(&b) {
            Err(_) => caught += 1,
            Ok(p) => {
                assert!(check(&p, &keys, &strict).is_err(), "byte {i} changed and the package was accepted");
                caught += 1;
            }
        }
    }
    assert_eq!(caught, tried);
    // and every byte of the signature block itself
    for i in (sig_at..signed.len()).step_by(MIRI_STRIDE) {
        let mut b = signed.clone();
        b[i] ^= 0x80;
        let p = Package::parse(&b).unwrap();
        assert!(check(&p, &keys, &strict).is_err(), "signature byte {i}");
    }
}

#[test]
fn unsigned_packages_and_the_policy() {
    let b = unhex(FIXTURE_UNSIGNED);
    let p = Package::parse(&b).unwrap(); // (its manifest says unsigned = true)
    assert!(p.signature.is_none() && p.manifest.unsigned);
    assert_eq!(check(&p, &[], &Policy::default()), Err(TrustError::Unsigned));
    assert_eq!(check(&p, &[], &Policy { allow_unsigned: true }), Ok(Trust::Unsigned));
    // developer mode alone is not enough: the manifest has to ask for it
    let e = elf();
    let quiet = build(&MANIFEST.replace("unsigned = true\n", ""), &[("bin/counter", &e), ("bin/sync", &e)]);
    let p = Package::parse(&quiet).unwrap();
    assert_eq!(check(&p, &[], &Policy { allow_unsigned: true }), Err(TrustError::Unsigned));
}

#[test]
fn signature_block_sizes() {
    let mut b = unhex(FIXTURE_SIGNED);
    b[28] = 71; // a signature length that is not 0 or 72
    assert_eq!(Package::parse(&b).unwrap_err(), Error::BadSignatureBlock);
    let mut b = unhex(FIXTURE_UNSIGNED);
    b[28] = 72; // claims a signature that is not there
    assert!(Package::parse(&b).is_err());
}

#[test]
fn trust_store_and_policy_files() {
    let ok = std::format!("# keys\ndev = {KEY}\nother = {OTHER_KEY} # second\n");
    let keys = parse_keys(&ok).unwrap();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0].name, "dev");
    assert_eq!(keys[0].id, key_id(&keys[0].key));
    assert!(parse_keys("").unwrap().is_empty());
    for bad in ["dev", "dev = 12", "dev = zz", &std::format!("dev = {KEY}\ndev = {OTHER_KEY}"), &std::format!("Dev = {KEY}"), &std::format!("dev = {KEY}00")] {
        assert!(parse_keys(bad).is_err(), "{bad:?}");
    }
    assert_eq!(parse_policy("").unwrap(), Policy { allow_unsigned: false });
    assert_eq!(parse_policy("allow_unsigned = true\n").unwrap(), Policy { allow_unsigned: true });
    assert_eq!(parse_policy("# c\nallow_unsigned = false").unwrap(), Policy { allow_unsigned: false });
    for bad in ["allow_unsigned = yes", "allow_unsigned", "other = 1"] {
        assert!(parse_policy(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn the_allfiles_permission_is_its_own() {
    let m = parse_manifest("id = fm\nname = Files\nversion = 1.0.0\nclass = interactive\npermission = display\npermission = allfiles\nability = main ui bin/fm\n").unwrap();
    assert!(m.allfiles && m.display && !m.files && !m.shell);
    assert!(m.has(Permission::AllFiles) && !m.has(Permission::Files));
    let plain = parse_manifest("id = fm\nname = Files\nversion = 1.0.0\nclass = interactive\nability = main ui bin/fm\n").unwrap();
    assert!(!plain.allfiles, "not given unless asked for");
}

#[test]
fn role_desktop_makes_a_shell_client_and_only_that_role_exists() {
    let base = "id = desktop\nname = Desktop\nversion = 1.0.0\nclass = interactive\nability = main ui bin/desktop\n";
    let m = parse_manifest(&std::format!("{base}role = desktop\n")).unwrap();
    assert!(m.desktop && m.shell && m.display, "a desktop is a shell client with the display");
    assert!(!parse_manifest(base).unwrap().desktop, "no role, no desktop");
    let l = parse_manifest(&std::format!("{base}role = launcher\n")).unwrap();
    assert!(l.launcher && l.display && !l.shell && !l.desktop, "a launcher has the display, not the shell");
    let k = parse_manifest(&std::format!("{base}role = lockscreen\n")).unwrap();
    assert!(k.lockscreen && k.display && !k.shell && !k.desktop && !k.launcher, "a lock screen has the display, not the shell");
    let s = parse_manifest(&std::format!("{base}role = settings\n")).unwrap();
    assert!(s.settings && s.display && !s.shell && !s.desktop && !s.launcher && !s.lockscreen, "Settings has the display, not the shell");
    assert!(parse_manifest(&std::format!("{base}role = panel\n")).is_err(), "unknown role");
    assert!(parse_manifest(&std::format!("{base}role = desktop\nrole = desktop\n")).is_err(), "role twice");
}

#[test]
fn the_spawn_permission_and_its_budget() {
    let base = "id = term\nname = Terminal\nversion = 1.0.0\nability = main ui bin/term\n";
    let m = parse_manifest(&std::format!("{base}permission = spawn\n")).unwrap();
    assert!(m.spawn && m.has(Permission::Spawn));
    assert_eq!(m.spawn_pages, DEFAULT_SPAWN_PAGES, "spawn without spawn_pages hands down the default");
    assert!(!m.files && !m.allfiles && !m.network, "spawn implies no other permission");
    let m = parse_manifest(&std::format!("{base}permission = spawn\nspawn_pages = 8192\n")).unwrap();
    assert_eq!(m.spawn_pages, 8192);
    let plain = parse_manifest(base).unwrap();
    assert!(!plain.spawn && !plain.has(Permission::Spawn));
    assert_eq!(plain.spawn_pages, 0, "nothing to hand down without spawn");
    assert_eq!(parse_manifest(&std::format!("{base}spawn_pages = 64\n")), Err(Error::BadManifest("spawn_pages needs permission = spawn")));
    for bad in ["0", "16385", "lots", "-1"] {
        assert!(parse_manifest(&std::format!("{base}permission = spawn\nspawn_pages = {bad}\n")).is_err(), "{bad}");
    }
    assert!(parse_manifest(&std::format!("{base}permission = spawn\nspawn_pages = 16384\n")).is_ok());
    assert!(parse_manifest(&std::format!("{base}permission = spawn\nspawn_pages = 1\nspawn_pages = 2\n")).is_err(), "duplicate key");
}

#[test]
fn services_are_declared_with_a_version() {
    let m = parse_manifest("id = echod\nversion = 1.0.0\nability = main service bin/echod\nprovides = echo 2\nprovides = audio 1\nuses = clock 1\n").unwrap();
    assert_eq!(m.provides, vec![ServiceRef { name: "echo".into(), version: 2 }, ServiceRef { name: "audio".into(), version: 1 }]);
    assert_eq!(m.uses, vec![ServiceRef { name: "clock".into(), version: 1 }]);
    // none by default
    let m = parse_manifest("id = a\nversion = 1.0.0\nability = main ui bin/a\n").unwrap();
    assert!(m.provides.is_empty() && m.uses.is_empty());
    // refused: no version, a bad version, version 0, a duplicate name, a bad name, an extra word, too many
    for bad in ["provides = echo", "provides = echo x", "uses = echo 0", "uses = echo 65536", "provides = echo 1\nprovides = echo 2", "uses = Echo 1", "uses = echo 1 2"] {
        assert!(parse_manifest(&std::format!("id = a\nversion = 1.0.0\nability = main ui bin/a\n{bad}\n")).is_err(), "{bad}");
    }
    let many: std::string::String = (0..=MAX_USES).map(|i| std::format!("uses = s{i} 1\n")).collect();
    assert!(parse_manifest(&std::format!("id = a\nversion = 1.0.0\nability = main ui bin/a\n{many}")).is_err());
    let many: std::string::String = (0..=MAX_PROVIDES).map(|i| std::format!("provides = s{i} 1\n")).collect();
    assert!(parse_manifest(&std::format!("id = a\nversion = 1.0.0\nability = main ui bin/a\n{many}")).is_err());
}

#[test]
fn notifications_intents_and_their_limits() {
    let base = "id = n\nversion = 1.0.0\nability = main ui bin/n\nability = job service bin/j\n";
    let m = parse_manifest(&std::format!("{base}permission = notifications\nhandles = view main\nhandles = sync job\nsends = share\nsends = view\n")).unwrap();
    assert!(m.notifications && m.has(Permission::Notifications));
    assert_eq!(m.handles, vec![Handler { action: "view".into(), ability: "main".into() }, Handler { action: "sync".into(), ability: "job".into() }]);
    assert_eq!(m.sends, ["share", "view"]);
    let plain = parse_manifest(base).unwrap();
    assert!(!plain.notifications && plain.handles.is_empty() && plain.sends.is_empty());
    // what is refused
    for bad in [
        "handles = view", "handles = view main extra", "handles = View main", "handles = view nosuch", "handles = view main\nhandles = view job",
        "sends =", "sends = Share", "sends = .hidden", "sends = a b", "sends = share\nsends = share",
        "permission = notification",
    ] {
        assert!(parse_manifest(&std::format!("{base}{bad}\n")).is_err(), "{bad:?} should be refused");
    }
    // the longest action is 32 characters
    let long = "a".repeat(MAX_ACTION);
    assert!(parse_manifest(&std::format!("{base}sends = {long}\n")).is_ok());
    assert!(parse_manifest(&std::format!("{base}sends = {long}a\n")).is_err());
    let many: std::string::String = (0..=MAX_SENDS).map(|i| std::format!("sends = s{i}\n")).collect();
    assert!(parse_manifest(&std::format!("{base}{many}")).is_err());
    let many: std::string::String = (0..=MAX_HANDLES).map(|i| std::format!("handles = h{i} main\n")).collect();
    assert!(parse_manifest(&std::format!("{base}{many}")).is_err());
}

#[test]
fn task_abilities_need_the_permission_and_are_never_first_or_an_intent_target() {
    let base = "id = sync\nversion = 1\nability = main ui bin/a\n";
    let ok = parse_manifest(&std::format!("{base}permission = tasks\nability = fetch task bin/b\n")).unwrap();
    assert!(ok.tasks && ok.has(Permission::Tasks));
    assert_eq!(ok.ability("fetch").unwrap().kind, Kind::Task);
    assert_eq!(parse_manifest(&std::format!("{base}ability = fetch task bin/b\n")), Err(Error::BadManifest("a task ability needs permission = tasks")));
    assert_eq!(parse_manifest("id = sync\nversion = 1\npermission = tasks\nability = fetch task bin/b\n"), Err(Error::BadManifest("the first ability cannot be a task")));
    assert_eq!(parse_manifest(&std::format!("{base}permission = tasks\nability = fetch task bin/b\nhandles = go fetch\n")), Err(Error::BadManifest("an intent cannot go to a task ability")));
    // the permission alone is fine (a program may schedule nothing yet); the run limit defaults to the longest and can only be shorter
    assert_eq!(parse_manifest(&std::format!("{base}permission = tasks\n")).unwrap().task_seconds, MAX_TASK_SECONDS);
    assert_eq!(parse_manifest(&std::format!("{base}permission = tasks\ntask_seconds = 2\n")).unwrap().task_seconds, 2);
    assert!(parse_manifest(&std::format!("{base}permission = tasks\ntask_seconds = 31\n")).is_err());
    assert_eq!(parse_manifest(&std::format!("{base}task_seconds = 5\n")), Err(Error::BadManifest("task_seconds needs permission = tasks")));
    assert_eq!(ok.task_seconds, MAX_TASK_SECONDS);
    assert_eq!(parse_manifest(base).unwrap().task_seconds, 0);
}

#[test]
fn locales_and_chains() {
    use crate::l10n::*;
    for ok in ["de", "de-CH", "zh-Hant-TW", "gsw"] {
        assert!(locale_ok(ok), "{ok}");
    }
    for bad in ["", "d", "DE", "de_CH", "de-", "de-C", "toolong-x", "de-CH!", "abcd"] {
        assert!(!locale_ok(bad), "{bad}");
    }
    assert!(locales_ok("de-CH,fr") && !locales_ok("de-CH,") && !locales_ok(""));
    assert_eq!(chain("de-CH,fr,de"), ["de-CH", "de", "fr"]);
    assert_eq!(chain("zh-Hant-TW"), ["zh-Hant-TW", "zh-Hant", "zh"]);
}

#[test]
fn strings_files() {
    use crate::l10n::*;
    let s = parse_strings("# comment\n\nhello = Grüezi\nfiles.one = {n} Datei # not a comment\nlead = \\sspace\\nnext\\\\\n".as_bytes()).unwrap();
    assert_eq!(s[0], ("hello".into(), "Grüezi".into()));
    assert_eq!(s[1].1, "{n} Datei # not a comment");
    assert_eq!(s[2].1, " space\nnext\\");
    assert_eq!(parse_strings(b"no equals"), Err("a strings line without ="));
    assert_eq!(parse_strings(b"Bad = x"), Err("a bad string key"));
    assert_eq!(parse_strings(b"a = 1\na = 2"), Err("a string key twice"));
    assert_eq!(parse_strings(b"a = \\q"), Err("a bad escape in a string"));
    assert_eq!(parse_strings(b"a = \xff"), Err("a strings file is not UTF-8"));
    assert_eq!(fill("{n} of {total}, {unknown} {", &[("n", "3"), ("total", "5")]), "3 of 5, {unknown} {");
}

#[test]
fn plural_rules() {
    use crate::l10n::plural;
    assert_eq!([0, 1, 2].map(|n| plural("en", n)), ["other", "one", "other"]);
    assert_eq!([0, 1, 2].map(|n| plural("fr-CA", n)), ["one", "one", "other"]);
    assert_eq!([1, 3, 5, 11, 21, 22, 25, 112].map(|n| plural("ru", n)), ["one", "few", "many", "many", "one", "few", "many", "many"]);
    assert_eq!([1, 2, 5, 12, 22].map(|n| plural("pl", n)), ["one", "few", "many", "many", "few"]);
    assert_eq!([1, 3, 5].map(|n| plural("cs", n)), ["one", "few", "other"]);
    assert_eq!([0, 1, 2, 5, 11, 100].map(|n| plural("ar", n)), ["zero", "one", "two", "few", "many", "other"]);
    assert_eq!(plural("ja", 1), "other");
}

#[test]
fn numbers() {
    use crate::l10n::format_fixed;
    assert_eq!(format_fixed("en", 12345675, 1), "1,234,567.5");
    assert_eq!(format_fixed("de", -12345675, 1), "-1.234.567,5");
    assert_eq!(format_fixed("de-CH", 12345675, 1), "1\u{2019}234\u{2019}567.5");
    assert_eq!(format_fixed("fr", 1000, 0), "1\u{202F}000");
    assert_eq!(format_fixed("en", 5, 2), "0.05");
    assert_eq!(format_fixed("en", 999, 0), "999");
}

#[test]
fn resources_in_packages_and_bundles() {
    use crate::l10n::*;
    let e = elf();
    let m = "id = poly\nversion = 1\ndefault_locale = en\nability = main ui bin/a\n";
    let good = build(m, &[("bin/a", &e), ("res/strings.txt", b"hello = Hello\n"), ("res/strings/de.txt", b"hello = Hallo\n"), ("res/l10n/de/flag.txt", b"DE"), ("res/flag.txt", b"EN")]);
    let p = Package::parse(&good).unwrap();
    assert_eq!(p.manifest.default_locale, "en");
    assert_eq!(Package::parse(&build(m, &[("bin/a", &e), ("res/strings/de.txt", b"hello Hallo")])).unwrap_err(), Error::BadResource("a strings line without ="));
    assert_eq!(Package::parse(&build(m, &[("bin/a", &e), ("res/strings/DE.txt", b"")])).unwrap_err(), Error::BadResource("a translation named with a bad locale"));
    assert_eq!(Package::parse(&build(m, &[("bin/a", &e), ("res/strings/de.json", b"")])).unwrap_err(), Error::BadResource("a file in res/strings that is not <locale>.txt"));
    let big = std::vec![0u8; MAX_RESOURCE_BYTES + 1];
    assert_eq!(Package::parse(&build(m, &[("bin/a", &e), ("res/big.bin", &big)])).unwrap_err(), Error::BadResource("the resources are larger than 256 KiB"));
    assert!(parse_manifest("id = a\nversion = 1\ndefault_locale = EN\nability = main ui bin/a\n").is_err());
    // the bundle the manager makes from it
    let files: Vec<(&str, &[u8])> = p.files().iter().filter_map(|f| f.path.strip_prefix("res/").map(|r| (r, f.data))).collect();
    let mut buf = std::vec![0u8; bundle_len(&files)];
    build_bundle(&mut buf, &files, "en-GB", "de-CH,fr");
    let b = Bundle::parse(&buf).unwrap();
    assert_eq!(b.default_locale(), "en-GB");
    assert_eq!(b.len(), 4);
    let c = chain("de-CH,fr");
    assert_eq!(find_asset(&b, &c, "flag.txt"), Some(&b"DE"[..]));
    assert_eq!(find_asset(&b, &chain("fr"), "flag.txt"), Some(&b"EN"[..]));
    let t = tables(&b, &c);
    assert_eq!(t.len(), 2);
    assert_eq!((t[0].0.as_deref(), t[0].1[0].1.as_str(), t[1].0.as_deref()), (Some("de"), "Hallo", None));
    assert_eq!(&buf[B_LOCALES..B_LOCALES + 8], b"de-CH,fr");
    buf[B_TABLE] = 0xFF; // (an entry pointing outside)
    buf[B_TABLE + 1] = 0xFF;
    assert!(Bundle::parse(&buf).is_none());
}

#[test]
fn version_order() {
    use crate::update::version_cmp;
    use core::cmp::Ordering::*;
    assert_eq!(version_cmp("1.10.0", "1.9.9"), Greater);
    assert_eq!(version_cmp("2", "2.0.0"), Equal);
    assert_eq!(version_cmp("0.9.0", "1.0.0"), Less);
    assert_eq!(version_cmp("1.0.1", "1.0"), Greater);
}

/// The files of one program as a model: versions are numbers, data is a label. Applying a step changes the model as the program manager's file operations would.
mod upd_model {
    use crate::update::*;
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct M {
        pub o: Obs<u8>,
        pub data: Option<char>,
        pub snap: Option<char>,
        pub incoming: u8,
    }
    pub fn apply(m: &mut M, s: Step) {
        let o = &mut m.o;
        match s {
            Step::Snapshot => m.snap = Some(m.data.unwrap_or('0')), // ('0': an empty directory)
            Step::WriteTrial => o.trial = Some(m.incoming),
            Step::WriteNew => o.new = Some(m.incoming),
            Step::RemoveNew => o.new = None,
            Step::NewToMap => {
                assert!(o.map.is_none());
                o.map = o.new.take();
            }
            Step::MapToOld => {
                assert!(o.old.is_none());
                o.old = o.map.take();
            }
            Step::RemoveOld => o.old = None,
            Step::MapToBad => {
                assert!(!o.bad);
                o.map = None;
                o.bad = true;
            }
            Step::RemoveBad => o.bad = false,
            Step::OldToMap => {
                assert!(o.map.is_none());
                o.map = o.old.take();
            }
            Step::RemoveTrial => o.trial = None,
            Step::RemoveSnapshot => m.snap = None,
            Step::RemoveData => m.data = None,
            Step::SnapshotToData => {
                assert!(m.data.is_none());
                m.data = m.snap.take();
            }
            Step::RemoveRb => o.rb = None,
        }
        o.snapshot = m.snap.is_some();
        o.data = m.data.is_some();
    }
    /// Recover until consistent; panics if it does not end.
    pub fn recover(m: &mut M) {
        for _ in 0..32 {
            match recover_step(&m.o) {
                Some(s) => apply(m, s),
                None => return,
            }
        }
        panic!("recovery does not end: {m:?}");
    }
}

#[test]
fn an_update_cut_short_at_any_step_ends_old_or_new_and_a_rollback_always_ends() {
    use crate::update::*;
    use upd_model::*;
    // starting points: an installed package (with and without an older one kept), and a system program (with and without an update over it); with data and without
    for (map, old, sys) in [(Some(2u8), None, None), (Some(2), Some(1), None), (None, None, Some(1u8)), (Some(2), None, Some(1))] {
        for data in [Some('A'), None] {
            let start = M { o: Obs { map, new: None, old, bad: false, sys, trial: None, rb: None, snapshot: false, data: data.is_some() }, data, snap: None, incoming: 9 };
            let cur = start.o.current();
            assert_eq!(recover_step(&start.o), None);
            let plan = update_plan(&start.o);
            for cut in 0..=plan.len() {
                let mut m = start.clone();
                for &s in &plan[..cut] {
                    apply(&mut m, s);
                }
                recover(&mut m);
                let o = &m.o;
                assert!(o.new.is_none() && o.rb.is_none() && !o.bad, "{cut} {m:?}");
                assert_eq!(m.data, data, "the data is never touched by an update");
                if o.current() == Some(9) {
                    // the update is in place, on trial, with the data as it was kept aside and the version before it reachable
                    assert_eq!((o.trial, m.snap), (Some(9), Some(data.unwrap_or('0'))), "{cut} {m:?}");
                    assert!(can_roll_back(o), "{cut} {m:?}");
                    // now a rollback, cut short at any step (and a recovery that is itself cut short is just another state)
                    let mut r0 = m.clone();
                    r0.data = Some('B'); // (the new version wrote its own data, also where there was none)
                    r0.o.data = r0.data.is_some();
                    r0.o.rb = Some(9);
                    let mut steps = std::vec::Vec::new();
                    let mut probe = r0.clone();
                    while let Some(s) = recover_step(&probe.o) {
                        apply(&mut probe, s);
                        steps.push(s);
                    }
                    for rcut in 0..=steps.len() {
                        let mut r = r0.clone();
                        for &s in &steps[..rcut] {
                            apply(&mut r, s);
                        }
                        recover(&mut r);
                        assert_eq!(r.o.current(), cur, "back to the version before the update ({rcut} {r:?})");
                        assert!(r.o.trial.is_none() && r.o.rb.is_none() && !r.o.bad && r.snap.is_none(), "{rcut} {r:?}");
                        assert_eq!(r.data.filter(|&d| d != '0'), data, "the data is back as it was before the update ({rcut} {r:?})");
                    }
                } else {
                    // not in place: everything as before (an older kept version may have been let go early)
                    assert_eq!(o.current(), cur, "{cut} {m:?}");
                    assert!(o.trial.is_none() && m.snap.is_none(), "{cut} {m:?}");
                    assert!(o.old == start.o.old || o.old.is_none(), "{cut} {m:?}");
                }
            }
            // a complete update really is complete
            let mut m = start.clone();
            for &s in &plan {
                apply(&mut m, s);
            }
            assert_eq!(recover_step(&m.o), None);
            assert_eq!(m.o.current(), Some(9));
        }
    }
}

#[test]
fn media_permission() {
    let m = parse_manifest("id = gallery\nname = Gallery\nversion = 1\npermission = media\nability = main ui bin/gallery\n").unwrap();
    assert!(m.media && m.has(Permission::Media) && !m.camera);
    assert!(!parse_manifest("id = a\nname = A\nversion = 1\nability = main ui bin/a\n").unwrap().media);
}
