use sha2::{Digest, Sha256};
use std::{env, fs, path::PathBuf};

fn main() {
    for name in ["BACKSTAGE_INNO_DIR", "BACKSTAGE_INNO_SHA256"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("installer.exe");
    let data = match (
        env::var_os("BACKSTAGE_INNO_DIR"),
        env::var_os("BACKSTAGE_INNO_SHA256"),
    ) {
        // Ordinary workspace builds produce an inert launcher.
        (None, None) => Vec::new(),
        (Some(directory), Some(expected)) => {
            let architecture = match env::var("TARGET").unwrap().as_str() {
                "x86_64-pc-windows-msvc" => "x64",
                "aarch64-pc-windows-msvc" => "arm64",
                _ => panic!("bundled installation requires an x64 or ARM64 MSVC target"),
            };
            let version = env!("CARGO_PKG_VERSION");
            let inner = PathBuf::from(directory)
                .join(format!("Backstage-app-files-{version}-{architecture}.exe"));
            println!("cargo:rerun-if-changed={}", inner.display());
            let data = fs::read(inner).expect("read the native Inno output");
            assert!(data.starts_with(b"MZ"), "Inno output has no DOS header");
            assert_eq!(
                expected.to_str(),
                Some(format!("{:x}", Sha256::digest(&data)).as_str()),
                "Inno output differs from the pinned build digest"
            );
            data
        }
        _ => panic!("both the Inno output directory and its pinned digest are required"),
    };
    fs::write(output, data).expect("embed the pinned Inno output");
}
