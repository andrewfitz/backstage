use sha2::{Digest, Sha256};
use std::{env, fs, path::PathBuf};

mod version_resource;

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
    for name in [
        "BACKSTAGE_INNO_DIR",
        "BACKSTAGE_INNO_SHA256",
        "BACKSTAGE_GUARD_PATH",
        "BACKSTAGE_GUARD_SHA256",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        let resource = output.join("backstage-version.res");
        fs::write(&resource, version_resource::res(env!("CARGO_PKG_VERSION")))
            .expect("write launcher VERSIONINFO resource");
        println!(
            "cargo:rustc-link-arg-bin=backstage-installer={}",
            resource.display()
        );
    }
    let (installer, guard) = match (
        env::var_os("BACKSTAGE_INNO_DIR"),
        env::var_os("BACKSTAGE_INNO_SHA256"),
        env::var_os("BACKSTAGE_GUARD_PATH"),
        env::var_os("BACKSTAGE_GUARD_SHA256"),
    ) {
        // Ordinary workspace builds produce an inert launcher.
        (None, None, None, None) => (Vec::new(), Vec::new()),
        (Some(directory), Some(expected), Some(guard), Some(guard_digest)) => {
            let architecture = match env::var("TARGET").unwrap().as_str() {
                "x86_64-pc-windows-msvc" => "x64",
                "aarch64-pc-windows-msvc" => "arm64",
                _ => panic!("bundled installation requires an x64 or ARM64 MSVC target"),
            };
            let version = env!("CARGO_PKG_VERSION");
            let inner = PathBuf::from(directory)
                .join(format!("Backstage-app-files-{version}-{architecture}.exe"));
            (
                read_pinned(inner, expected, "Inno output"),
                read_pinned(guard.into(), guard_digest, "machine guard"),
            )
        }
        _ => panic!("the Inno output and native guard paths and pinned digests are required"),
    };
    fs::write(output.join("installer.exe"), installer).expect("embed the pinned Inno output");
    fs::write(output.join("guard.exe"), guard).expect("embed the pinned machine guard");
}

fn read_pinned(path: PathBuf, expected: std::ffi::OsString, component: &str) -> Vec<u8> {
    println!("cargo:rerun-if-changed={}", path.display());
    let data = fs::read(path).unwrap_or_else(|error| panic!("read {component}: {error}"));
    assert!(data.starts_with(b"MZ"), "{component} has no DOS header");
    assert_eq!(
        expected.to_str(),
        Some(format!("{:x}", Sha256::digest(&data)).as_str()),
        "{component} differs from the pinned build digest"
    );
    data
}
