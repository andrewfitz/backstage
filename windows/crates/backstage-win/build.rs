use std::env;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        // UAC installer detection elevates unmanifested executables whose names contain
        // "install", "setup" or "update". These start unelevated on purpose (and so do their
        // unit-test executables), so declare asInvoker.
        println!("cargo::rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo::rustc-link-arg=/MANIFESTUAC:level='asInvoker' uiAccess='false'");
    }
}
