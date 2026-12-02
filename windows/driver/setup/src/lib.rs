//! Exact root-device operations for the elevated setup process. The installer
//! stages and verifies the package, keeps its old package until commit, and
//! records the intended operation in its protected machine journal before
//! calling these functions. Windows owns package validation and installation.

use anyhow::{Result, ensure};

pub const INSTANCE_ID: &str = r"ROOT\BACKSTAGEDISPLAY\0000";
pub const HARDWARE_ID: &str = r"ROOT\BackstageDisplay";

/// A published filename returned by Windows when setup stages an INF.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedInf(String);

impl PublishedInf {
    pub fn new(name: &str) -> Result<Self> {
        let lower = name.to_ascii_lowercase();
        let digits = lower
            .strip_prefix("oem")
            .and_then(|s| s.strip_suffix(".inf"));
        ensure!(
            digits.is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())),
            "expected a published OEM INF filename, got {name:?}"
        );
        Ok(Self(lower))
    }

    pub fn name(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct NodeState {
    pub published_inf: Option<PublishedInf>,
    pub started: bool,
    pub problem: Option<u32>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct InstallOutcome {
    pub created: bool,
    pub previous_inf: Option<PublishedInf>,
    pub changed: bool,
    pub reboot_required: bool,
}

#[cfg(any(windows, test))]
fn check_binding(
    actual: Option<&PublishedInf>,
    intended: Option<&PublishedInf>,
    recorded: Option<&PublishedInf>,
) -> Result<()> {
    ensure!(
        actual.is_none() || actual == intended || actual == recorded,
        "the root device is bound to an unexpected package ({:?})",
        actual.map(PublishedInf::name)
    );
    Ok(())
}

#[cfg(windows)]
mod native;
#[cfg(windows)]
pub use native::RootDeviceSetup;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_accepts_windows_published_names() {
        assert_eq!(PublishedInf::new("OEM42.INF").unwrap().name(), "oem42.inf");
        for invalid in [
            "oem.inf",
            "oem−3.inf",
            "../oem7.inf",
            r"C:\Windows\INF\oem0.inf",
            "oem2.inf:extra",
            "oem2.inf\0",
            "BackstageDisplay.inf",
            "oem９.inf",
        ] {
            assert!(PublishedInf::new(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn recognizes_install_repair_and_interrupted_upgrade_only() {
        let old = PublishedInf::new("oem12.inf").unwrap();
        let new = PublishedInf::new("oem13.inf").unwrap();
        let foreign = PublishedInf::new("oem6.inf").unwrap();
        let (old, new, foreign) = (Some(&old), Some(&new), Some(&foreign));
        assert!(check_binding(None, new, old).is_ok());
        assert!(check_binding(old, new, old).is_ok());
        assert!(check_binding(new, new, old).is_ok());
        assert!(check_binding(foreign, new, old).is_err());
        assert!(check_binding(foreign, None, old).is_err());
    }
}
