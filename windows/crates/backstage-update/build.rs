use std::env;
use std::fs;
use std::path::Path;

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        // UAC installer detection elevates unmanifested executables whose names contain
        // "install", "setup" or "update". These start unelevated on purpose (and so do their
        // unit-test executables), so declare asInvoker.
        println!("cargo::rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo::rustc-link-arg=/MANIFESTUAC:level='asInvoker' uiAccess='false'");
    }
    let mac_packager = Path::new("../../../Tools/make-app.sh");
    println!("cargo:rerun-if-changed={}", mac_packager.display());
    let script = fs::read_to_string(mac_packager).expect("read tracked Mac app packaging script");
    let mut keys = script.lines().filter_map(|line| {
        line.trim()
            .strip_prefix("<key>SUPublicEDKey</key><string>")?
            .strip_suffix("</string>")
    });
    let key = keys.next().expect("Mac app must declare SUPublicEDKey");
    assert!(
        keys.next().is_none(),
        "multiple Mac app SUPublicEDKey values"
    );
    assert!(
        key.len() == 44
            && key.ends_with('=')
            && key.as_bytes()[..43]
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || b"+/".contains(byte)),
        "SUPublicEDKey must be a padded Base64 Ed25519 public key"
    );
    println!("cargo:rustc-env=BACKSTAGE_SPARKLE_PUBLIC_KEY={key}");
}
