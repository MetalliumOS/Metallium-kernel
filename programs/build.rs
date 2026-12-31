fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    // METALLIUM_PIE=1: the position-independent build (see the Makefile's `programs`); each program carries its own name (-soname)
    let pie = std::env::var_os("METALLIUM_PIE").is_some();
    println!("cargo:rustc-link-arg=-T{dir}/{}", if pie { "link-pie.ld" } else { "link.ld" });
    if pie {
        for e in std::fs::read_dir(format!("{dir}/src/bin")).unwrap().flatten() {
            if let Some(n) = e.file_name().to_str().and_then(|n| n.strip_suffix(".rs")) {
                println!("cargo:rustc-link-arg-bin={n}=-soname={n}");
            }
        }
        // (the network programs are built from the networking repository, see Cargo.toml)
        for n in ["nettest", "netcheck", "fetch", "tlstest"] {
            println!("cargo:rustc-link-arg-bin={n}=-soname={n}");
        }
    }
    // the client API's modules (`src/lib.rs` includes this): from the networking repository as Cargo has it, the checkout here or a fetched copy
    let client = std::env::var("DEP_METALLIUM_NET_CLIENT_DIR").expect("metallium-net-client says where its sources are");
    let mods: String = ["net", "tls", "http"].iter().map(|m| format!("#[path = \"{client}/{m}.rs\"]\npub mod {m};\n")).collect();
    std::fs::write(format!("{}/net_client.rs", std::env::var("OUT_DIR").unwrap()), mods).unwrap();
    println!("cargo:rerun-if-changed=link.ld");
    println!("cargo:rerun-if-changed=link-pie.ld");
    println!("cargo:rerun-if-changed=src/bin");
    // (only where it is: a missing path would have Cargo run this again on every build)
    if std::path::Path::new(&format!("{dir}/../../Metallium-networking/programs")).exists() {
        println!("cargo:rerun-if-changed=../../Metallium-networking/programs");
    }
    println!("cargo:rerun-if-env-changed=METALLIUM_PIE");
}
