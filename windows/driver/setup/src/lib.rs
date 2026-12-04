//! Exact root-device operations for the elevated setup process. The installer
//! stages and verifies the package, keeps its old package until commit, and
//! records the intended operation in its protected machine journal before
//! calling these functions. Windows owns package validation and installation.

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

pub const INSTANCE_ID: &str = r"ROOT\BACKSTAGEDISPLAY\0000";
pub const HARDWARE_ID: &str = r"ROOT\BackstageDisplay";

/// A published filename returned by Windows when setup stages an INF.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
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

impl TryFrom<String> for PublishedInf {
    type Error = anyhow::Error;

    fn try_from(name: String) -> Result<Self> {
        Self::new(&name)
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

// The rollback receives only the SetupAPI element returned by a successful,
// identity-checked registration. A failed or ambiguous registration has no
// capability to remove a device found later at the same instance name.
#[cfg(any(windows, test))]
fn apply_to_registered<T>(
    selected: Result<T>,
    bind: impl FnOnce(&mut T) -> Result<bool>,
    rollback: impl FnOnce(&T) -> Result<bool>,
) -> Result<bool> {
    let mut device = selected?;
    match bind(&mut device) {
        Ok(reboot) => Ok(reboot),
        Err(failure) => match rollback(&device) {
            Ok(false) => Err(failure),
            Ok(true) => {
                Err(failure.context("restoring the previous device state requires a reboot"))
            }
            Err(rollback) => {
                Err(failure.context(format!("device rollback also failed: {rollback:#}")))
            }
        },
    }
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

#[cfg(any(windows, test))]
mod machine;
#[cfg(windows)]
pub use machine::{DriverMachineSetup, DriverProgress};

#[cfg(windows)]
mod native;
#[cfg(windows)]
pub use native::RootDeviceSetup;

#[cfg(windows)]
pub use native::{published_store_inf, stage_fresh_package};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ambiguous_registration_never_removes_an_unbound_same_name_device() {
        let foreign_unbound = (INSTANCE_ID, None::<PublishedInf>);
        let mut removed = Vec::new();
        let result = apply_to_registered(
            Err(anyhow::anyhow!(
                "registration of {} failed",
                foreign_unbound.0
            )),
            |_: &mut &str| panic!("unconfirmed registration cannot bind"),
            |node| {
                removed.push((*node).to_owned());
                Ok(false)
            },
        );
        assert!(result.is_err());
        assert!(removed.is_empty());
    }

    #[test]
    fn rollback_receives_the_original_registered_element() {
        let mut removed = Vec::new();
        let result = apply_to_registered(
            Ok(42),
            |_| anyhow::bail!("driver failed to start"),
            |node| {
                removed.push(*node);
                Ok(false)
            },
        );
        assert!(result.is_err());
        assert_eq!(removed, [42]);
    }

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
