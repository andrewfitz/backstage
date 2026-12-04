use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

mod support;

const VERSION: &str = "65535.65535.65535";

struct Bundle {
    root: TempDir,
    key: SigningKey,
    manifest: Value,
}

impl Bundle {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let key = ephemeral_key();
        fs::write(
            root.path().join("trusted-key.pub"),
            STANDARD.encode(key.verifying_key().as_bytes()),
        )
        .unwrap();
        let mut installers = Vec::new();
        for architecture in ["x64", "arm64"] {
            let bytes = executable(architecture);
            fs::write(
                root.path()
                    .join(format!("Backstage-{VERSION}-{architecture}.exe")),
                &bytes,
            )
            .unwrap();
            installers.push(json!({
                "architecture": architecture,
                "size": bytes.len(),
                "sha256": digest(&bytes),
                "ed_signature": STANDARD.encode(key.sign(&bytes).to_bytes()),
            }));
        }
        fs::create_dir(root.path().join("stage")).unwrap();
        let bundle = Self {
            root,
            key,
            manifest: json!({"schema": 1, "version": VERSION, "installers": installers}),
        };
        bundle.sign_manifest();
        bundle
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn installer_name(&self) -> String {
        format!("Backstage-{VERSION}-{}.exe", architecture())
    }

    fn replace_installer(&mut self, bytes: &[u8]) {
        fs::write(self.path(&self.installer_name()), bytes).unwrap();
        let signature = STANDARD.encode(self.key.sign(bytes).to_bytes());
        let entry = self.entry();
        entry["size"] = json!(bytes.len());
        entry["sha256"] = json!(digest(bytes));
        entry["ed_signature"] = json!(signature);
        self.sign_manifest();
    }

    fn entry(&mut self) -> &mut Value {
        self.manifest["installers"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|entry| entry["architecture"] == architecture())
            .unwrap()
    }

    fn sign_manifest(&self) {
        let bytes = serde_json::to_vec(&self.manifest).unwrap();
        fs::write(self.path("manifest.json"), &bytes).unwrap();
        fs::write(
            self.path("manifest.json.sig"),
            STANDARD.encode(self.key.sign(&bytes).to_bytes()),
        )
        .unwrap();
        fs::write(self.path("appcast-windows.xml"), self.appcast()).unwrap();
    }

    fn appcast(&self) -> String {
        let mut feed = String::from(
            r#"<rss version="2.0" xmlns:s="http://www.andymatuschak.org/xml-namespaces/sparkle"><channel>"#,
        );
        let version = self.manifest["version"].as_str().unwrap();
        for entry in self.manifest["installers"].as_array().unwrap() {
            let architecture = entry["architecture"].as_str().unwrap();
            let length = entry["size"].as_u64().unwrap();
            let signature = entry["ed_signature"].as_str().unwrap();
            feed.push_str(&format!(
                r#"<item><s:version>{version}</s:version><enclosure s:os="windows-{architecture}" s:edSignature="{signature}" length="{length}" url="https://example.invalid/ignored.exe" type="application/octet-stream" s:installerArguments="/APPFILES=1" /></item>"#,
            ));
        }
        feed.push_str("</channel></rss>");
        feed
    }

    fn run(&self) -> Output {
        self.run_for(architecture())
    }

    fn run_for(&self, architecture: &str) -> Output {
        self.run_command("stage-fixture", architecture)
    }

    fn run_command(&self, mode: &str, _architecture: &str) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_backstage-update"));
        command.arg(mode);
        if mode == "stage-fixture" {
            command.arg(self.path("trusted-key.pub"));
        }
        command.arg(self.root.path()).arg(self.path("stage"));
        #[cfg(not(windows))]
        command.arg(_architecture);
        command.output().unwrap()
    }

    fn refused(&self, reason: &str) {
        let result = self.run();
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success(), "{error}");
        assert!(error.contains(reason), "{error}");
        assert_eq!(fs::read_dir(self.path("stage")).unwrap().count(), 0);
    }
}

fn ephemeral_key() -> SigningKey {
    let mut seed = [0; 32];
    getrandom::fill(&mut seed).unwrap();
    SigningKey::from_bytes(&seed)
}

#[cfg(windows)]
fn architecture() -> &'static str {
    use windows_sys::Win32::System::{
        SystemInformation::{IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64},
        Threading::{GetCurrentProcess, IsWow64Process2},
    };

    let mut process_machine = 0;
    let mut native_machine = 0;
    assert_ne!(
        unsafe {
            IsWow64Process2(
                GetCurrentProcess(),
                &mut process_machine,
                &mut native_machine,
            )
        },
        0,
    );
    match native_machine {
        IMAGE_FILE_MACHINE_AMD64 => "x64",
        IMAGE_FILE_MACHINE_ARM64 => "arm64",
        _ => panic!("unsupported native Windows architecture"),
    }
}

#[cfg(not(windows))]
fn architecture() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    }
}

fn executable(architecture: &str) -> Vec<u8> {
    support::installer(machine(architecture), [65535, 65535, 65535])
}

fn machine(architecture: &str) -> u16 {
    match architecture {
        "x64" => 0x8664,
        "arm64" => 0xaa64,
        _ => panic!("unsupported fixture architecture"),
    }
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[test]
fn selects_native_entry_and_stages_exact_bytes_without_replacing_files() {
    #[cfg(windows)]
    let architectures = [architecture()];
    #[cfg(not(windows))]
    let architectures = ["x64", "arm64"];

    for architecture in architectures {
        let bundle = Bundle::new();
        let installer = format!("Backstage-{VERSION}-{architecture}.exe");
        let result = bundle.run_for(architecture);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let report: Value = serde_json::from_slice(&result.stdout).unwrap();
        let staged = Path::new(report["path"].as_str().unwrap());
        let source = fs::read(bundle.path(&installer)).unwrap();
        assert_eq!(staged.file_name().unwrap(), installer.as_str());
        assert_eq!(report["architecture"], architecture);
        assert_eq!(report["version"], VERSION);
        assert_eq!(report["sha256"], digest(&source));
        assert_eq!(fs::read(staged).unwrap(), source);

        fs::write(staged, b"existing file").unwrap();
        assert!(!bundle.run_for(architecture).status.success());
        assert_eq!(fs::read(staged).unwrap(), b"existing file");
        assert_eq!(fs::read_dir(bundle.path("stage")).unwrap().count(), 1);
    }
}

#[test]
fn verifies_exact_manifest_bytes_and_refuses_wrong_trust_root() {
    let bundle = Bundle::new();
    let mut bytes = fs::read(bundle.path("manifest.json")).unwrap();
    bytes.push(b'\n');
    fs::write(bundle.path("manifest.json"), bytes).unwrap();
    bundle.refused("manifest signature is invalid");

    bundle.sign_manifest();
    let mut signature = STANDARD
        .decode(fs::read(bundle.path("manifest.json.sig")).unwrap())
        .unwrap();
    signature[0] ^= 1;
    fs::write(bundle.path("manifest.json.sig"), STANDARD.encode(signature)).unwrap();
    bundle.refused("manifest signature is invalid");

    bundle.sign_manifest();
    fs::write(
        bundle.path("trusted-key.pub"),
        STANDARD.encode(ephemeral_key().verifying_key().as_bytes()),
    )
    .unwrap();
    bundle.refused("manifest signature is invalid");
}

#[test]
fn refuses_downgrades_same_version_and_noncanonical_versions() {
    let mut bundle = Bundle::new();
    for version in ["0.0.0", env!("CARGO_PKG_VERSION")] {
        bundle.manifest["version"] = json!(version);
        bundle.sign_manifest();
        bundle.refused("must be newer");
    }
    bundle.manifest["version"] = json!("01.0.0");
    bundle.sign_manifest();
    bundle.refused("canonical decimal components");
}

#[test]
fn refuses_missing_duplicate_or_mismatched_architecture() {
    let mut bundle = Bundle::new();
    let mut duplicate = bundle.manifest.clone();
    let entry = bundle.entry().clone();
    duplicate["installers"].as_array_mut().unwrap().push(entry);
    let original = std::mem::replace(&mut bundle.manifest, duplicate);
    bundle.sign_manifest();
    bundle.refused("duplicate architecture entries");

    bundle.manifest = original.clone();
    bundle.manifest["installers"]
        .as_array_mut()
        .unwrap()
        .retain(|entry| entry["architecture"] != architecture());
    bundle.sign_manifest();
    bundle.refused("no installer for this architecture");

    bundle.manifest = original;
    let other = if architecture() == "x64" {
        "arm64"
    } else {
        "x64"
    };
    bundle.replace_installer(&executable(other));
    bundle.refused("PE architecture does not match");
}

#[test]
fn refuses_installer_length_hash_and_signature_mismatch() {
    let mut bundle = Bundle::new();
    let installer = bundle.path(&bundle.installer_name());
    let bytes = fs::read(&installer).unwrap();
    fs::write(&installer, &bytes[..bytes.len() - 1]).unwrap();
    bundle.refused("size does not match the manifest");
    let mut oversized = bytes.clone();
    oversized.push(0);
    fs::write(&installer, oversized).unwrap();
    bundle.refused("exceeds its size limit");
    let mut tampered = bytes.clone();
    tampered[100] ^= 1;
    fs::write(&installer, tampered).unwrap();
    bundle.refused("SHA-256 does not match");

    fs::write(&installer, &bytes).unwrap();
    let wrong_signature = ephemeral_key().sign(&bytes);
    bundle.entry()["ed_signature"] = json!(STANDARD.encode(wrong_signature.to_bytes()));
    bundle.sign_manifest();
    bundle.refused("installer signature is invalid");

    bundle.entry()["size"] = json!(129 * 1024 * 1024);
    bundle.sign_manifest();
    bundle.refused("size is out of range");
}

#[test]
fn release_route_uses_the_tracked_sparkle_public_key() {
    let script = include_str!("../../../../Tools/make-app.sh");
    let key = env!("BACKSTAGE_SPARKLE_PUBLIC_KEY");
    assert!(script.contains(&format!("<key>SUPublicEDKey</key><string>{key}</string>")));

    let bundle = Bundle::new();
    let result = bundle.run_command("stage", architecture());
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("manifest signature is invalid"));
    assert_eq!(fs::read_dir(bundle.path("stage")).unwrap().count(), 0);
}

#[test]
fn rejects_appcast_fields_that_disagree_with_the_signed_manifest() {
    let mut bundle = Bundle::new();
    let feed = bundle.appcast();
    let appcast_path = bundle.path("appcast-windows.xml");

    fs::write(&appcast_path, feed.replace(VERSION, "3.2.1")).unwrap();
    bundle.refused("no enclosure for the signed version and architecture");
    let native_platform = format!("windows-{}", architecture());
    fs::write(&appcast_path, feed.replace(&native_platform, "macos")).unwrap();
    bundle.refused("no enclosure for the signed version and architecture");

    let length = bundle.entry()["size"].as_u64().unwrap();
    fs::write(
        &appcast_path,
        feed.replace(
            &format!("length=\"{length}\""),
            &format!("length=\"{}\"", length + 1),
        ),
    )
    .unwrap();
    bundle.refused("size or signature differs");
    let signature = bundle.entry()["ed_signature"].as_str().unwrap();
    fs::write(&appcast_path, feed.replace(signature, &"A".repeat(88))).unwrap();
    bundle.refused("size or signature differs");

    let item_start = feed.find("<item>").unwrap();
    let item_end = feed.rfind("</item>").unwrap() + "</item>".len();
    fs::write(
        &appcast_path,
        feed.replace(
            "</channel>",
            &format!("{}</channel>", &feed[item_start..item_end]),
        ),
    )
    .unwrap();
    bundle.refused("duplicate enclosures");
    fs::write(&appcast_path, format!("<!DOCTYPE rss>{feed}")).unwrap();
    bundle.refused("document types are unsupported");
}

#[test]
fn rejects_missing_and_unusable_enclosure_urls() {
    let bundle = Bundle::new();
    let appcast_path = bundle.path("appcast-windows.xml");
    let feed = bundle.appcast();
    let fixture_url = "https://example.invalid/ignored.exe";
    fs::write(
        &appcast_path,
        feed.replace(&format!(" url=\"{fixture_url}\""), ""),
    )
    .unwrap();
    bundle.refused("appcast enclosure URL is missing");

    for unusable in [
        "",
        "http://example.invalid/setup.exe",
        "https:///setup.exe",
        "https://example.invalid:65536/setup.exe",
        "https://user@example.invalid/setup.exe",
        "https://example.invalid/setup%2.exe",
        "https://example.invalid/setup.exe#fragment",
        "https://example.invalid/setup&#10;.exe",
        "file:///setup.exe",
        "../setup.exe",
    ] {
        fs::write(&appcast_path, feed.replace(fixture_url, unusable)).unwrap();
        bundle.refused("appcast enclosure URL must be HTTPS or the fixture filename");
    }
}

#[test]
fn accepts_exact_fixture_filename_or_https_without_opening_url() {
    for url in [
        format!("Backstage-{VERSION}-{}.exe", architecture()),
        "https://example.invalid/path%20name.exe?q=one&amp;p=two".into(),
    ] {
        let bundle = Bundle::new();
        let feed = bundle
            .appcast()
            .replace("https://example.invalid/ignored.exe", &url);
        fs::write(bundle.path("appcast-windows.xml"), feed).unwrap();
        let result = bundle.run();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
}

#[test]
fn requires_one_rss_channel_and_refuses_content_outside_the_root() {
    let bundle = Bundle::new();
    let appcast_path = bundle.path("appcast-windows.xml");
    let feed = bundle.appcast();
    fs::write(&appcast_path, feed.replace("</rss>", "<channel /></rss>")).unwrap();
    bundle.refused("appcast must have one RSS channel");

    fs::write(&appcast_path, "<rss version=\"2.0\"/>").unwrap();
    bundle.refused("appcast must have one RSS channel");

    for surrounded in [format!("junk{feed}"), format!("{feed}junk")] {
        fs::write(&appcast_path, surrounded).unwrap();
        bundle.refused("appcast has text outside its RSS root");
    }
}

#[test]
fn refuses_to_relabel_an_older_signed_installer_as_a_newer_version() {
    let mut bundle = Bundle::new();
    let older = support::installer(machine(architecture()), [0, 1, 1]);
    bundle.replace_installer(&older);
    bundle.refused("installer VERSIONINFO version does not match the signed manifest");

    // Only the product version differs. Both fixed versions must match.
    let mut product_mismatch = executable(architecture());
    product_mismatch[512 + 88 + 56] ^= 1;
    bundle.replace_installer(&product_mismatch);
    bundle.refused("installer VERSIONINFO version does not match the signed manifest");
}

#[test]
fn refuses_missing_ambiguous_or_truncated_installer_version_resources() {
    let mut bundle = Bundle::new();
    let valid = executable(architecture());
    let mut missing = valid.clone();
    missing[216..224].fill(0);
    bundle.replace_installer(&missing);
    bundle.refused("missing its VERSIONINFO resource");

    let mut duplicate = valid.clone();
    duplicate[512 + 48 + 14] = 2;
    bundle.replace_installer(&duplicate);
    bundle.refused("exactly one VERSIONINFO ID and language");

    let mut truncated = valid;
    truncated[512 + 76] = 91;
    bundle.replace_installer(&truncated);
    bundle.refused("malformed VERSIONINFO");
}
