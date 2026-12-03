fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rustc-link-arg=-T{dir}/link.ld");
    for a in ["-pie", "--no-dynamic-linker", "-znorelro"] {
        println!("cargo:rustc-link-arg={a}");
    }
    println!("cargo:rerun-if-changed=link.ld");
    println!("cargo:rerun-if-env-changed=METALLIUM_SCREEN");
}
