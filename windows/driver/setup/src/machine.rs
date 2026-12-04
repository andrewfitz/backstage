use crate::{INSTANCE_ID, NodeState, PublishedInf};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Result of applying an installer-owned device transaction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DriverProgress {
    Complete,
    RebootRequired,
}

/// The installer holds this lock across journal writes and device changes.
/// Supply the protected ProgramData directory with an installer-managed ACL.
#[cfg(windows)]
pub struct DriverMachineSetup {
    machine: Machine<crate::RootDeviceSetup>,
}

#[cfg(windows)]
impl DriverMachineSetup {
    pub fn lock(protected_machine_directory: &Path) -> Result<Self> {
        let device = crate::RootDeviceSetup::lock(protected_machine_directory)?;
        Ok(Self {
            machine: Machine {
                journal: protected_machine_directory.join("machine.json"),
                device,
            },
        })
    }

    /// Start installation of a verified, staged driver.
    /// Retain both staged packages until this returns Complete.
    pub fn install_or_repair(&self, requested: &PublishedInf) -> Result<DriverProgress> {
        self.machine.install_or_repair(requested)
    }

    /// Start removal of the recorded driver. Retain the staged
    /// package until this returns Complete.
    pub fn remove(&self) -> Result<DriverProgress> {
        self.machine.remove()
    }

    pub fn remove_exact(&self, expected: &PublishedInf) -> Result<DriverProgress> {
        let record = self.machine.read()?;
        if let Some(driver) = record.driver.as_ref() {
            if driver.installed.is_none() && driver.pending.is_none() {
                self.machine.verify_binding(None, None)?;
                return Ok(DriverProgress::Complete);
            }
            ensure!(
                driver.installed.as_ref() == Some(expected),
                "the requested package is not the installed driver"
            );
            if driver.pending == Some(Intent::Remove) {
                return self.machine.apply(record);
            }
        } else {
            self.machine.verify_binding(None, None)?;
            return Ok(DriverProgress::Complete);
        }
        self.machine.remove()
    }

    /// Replay the exact durable intent after an interruption or required
    /// restart. After RebootRequired, call this once Windows has restarted.
    pub fn resume(&self) -> Result<DriverProgress> {
        self.machine.resume()
    }

    pub fn resume_install(&self, expected: &PublishedInf) -> Result<DriverProgress> {
        let record = self.machine.read()?;
        if let Some(driver) = record.driver.as_ref() {
            if let Some(pending) = driver.pending.as_ref() {
                ensure!(
                    matches!(pending, Intent::Install { requested } if requested == expected),
                    "the pending operation does not install the expected package"
                );
                return self.machine.apply(record);
            }
        }
        self.machine.install_or_repair(expected)
    }

    /// Cancel only the exact failed request after the previous binding was restored.
    pub fn cancel_failed_install(&self, requested: &PublishedInf) -> Result<()> {
        self.machine.cancel_failed_install(requested)
    }

    pub fn committed_package(&self, require_started: bool) -> Result<Option<PublishedInf>> {
        self.machine.committed_package(require_started)
    }
}

#[derive(Default, Deserialize, Serialize)]
struct MachineRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    driver: Option<DriverRecord>,
    #[serde(flatten)]
    other: BTreeMap<String, serde_json::Value>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DriverRecord {
    instance_id: String,
    installed: Option<PublishedInf>,
    pending: Option<Intent>,
}

impl Default for DriverRecord {
    fn default() -> Self {
        Self {
            instance_id: INSTANCE_ID.to_owned(),
            installed: None,
            pending: None,
        }
    }
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum Intent {
    Install { requested: PublishedInf },
    Remove,
}

trait Device {
    fn state(&self) -> Result<Option<NodeState>>;
    fn install(&self, requested: &PublishedInf, previous: Option<&PublishedInf>) -> Result<bool>;
    fn remove(&self, expected: &PublishedInf) -> Result<bool>;
}

#[cfg(windows)]
impl Device for crate::RootDeviceSetup {
    fn state(&self) -> Result<Option<NodeState>> {
        self.state()
    }

    fn install(&self, requested: &PublishedInf, previous: Option<&PublishedInf>) -> Result<bool> {
        Ok(self.install_or_repair(requested, previous)?.reboot_required)
    }

    fn remove(&self, expected: &PublishedInf) -> Result<bool> {
        Ok(self.remove(expected)?.unwrap_or(false))
    }
}

struct Machine<D> {
    journal: PathBuf,
    device: D,
}

impl<D: Device> Machine<D> {
    fn install_or_repair(&self, requested: &PublishedInf) -> Result<DriverProgress> {
        self.start(Intent::Install {
            requested: requested.clone(),
        })
    }

    fn remove(&self) -> Result<DriverProgress> {
        self.start(Intent::Remove)
    }

    fn resume(&self) -> Result<DriverProgress> {
        self.apply(self.read()?)
    }

    fn committed_package(&self, require_started: bool) -> Result<Option<PublishedInf>> {
        let driver = self.read()?.driver.unwrap_or_default();
        ensure!(
            driver.pending.is_none(),
            "the driver journal has a pending operation"
        );
        if require_started {
            ensure!(
                driver.installed.is_some()
                    && self.device.state()?.is_some_and(|node| {
                        node.started
                            && node.problem.is_none()
                            && node.published_inf == driver.installed
                    }),
                "the committed driver is not bound and started"
            );
        } else {
            self.verify_binding(driver.installed.as_ref(), None)?;
        }
        Ok(driver.installed)
    }

    fn cancel_failed_install(&self, requested: &PublishedInf) -> Result<()> {
        let mut record = self.read()?;
        let Some(driver) = record.driver.as_mut() else {
            self.verify_binding(None, None)?;
            return Ok(());
        };
        ensure!(
            driver.installed.as_ref() != Some(requested),
            "the requested package is the committed installed driver"
        );
        ensure!(
            driver.pending.is_none()
                || matches!(&driver.pending, Some(Intent::Install { requested: pending }) if pending == requested),
            "the pending driver operation differs from the failed install"
        );
        match (driver.installed.as_ref(), self.device.state()?) {
            (None, None) => {}
            (Some(previous), Some(node))
                if node.started
                    && node.problem.is_none()
                    && node.published_inf.as_ref() == Some(previous) => {}
            _ => anyhow::bail!("the previous device binding has not been verified after rollback"),
        }
        if driver.pending.take().is_some() {
            self.write(&record)
                .context("cancel rolled-back driver intent")?;
        }
        Ok(())
    }

    fn start(&self, intent: Intent) -> Result<DriverProgress> {
        let mut record = self.read()?;
        let driver = record.driver.get_or_insert_with(DriverRecord::default);
        ensure!(
            driver.pending.is_none(),
            "resume the pending driver operation"
        );
        self.verify_binding(driver.installed.as_ref(), None)?;
        if intent == Intent::Remove && driver.installed.is_none() {
            return Ok(DriverProgress::Complete);
        }
        driver.pending = Some(intent);
        self.write(&record).context("record driver intent")?;
        self.apply(record)
    }

    fn apply(&self, mut record: MachineRecord) -> Result<DriverProgress> {
        let Some(driver) = record.driver.as_mut() else {
            return Ok(DriverProgress::Complete);
        };
        let installed = match &driver.pending {
            Some(Intent::Install { requested }) => {
                self.verify_binding(driver.installed.as_ref(), Some(requested))?;
                if self.device.install(requested, driver.installed.as_ref())? {
                    return Ok(DriverProgress::RebootRequired);
                }
                ensure!(
                    self.device.state()?.is_some_and(|node| {
                        node.started
                            && node.problem.is_none()
                            && node.published_inf.as_ref() == Some(requested)
                    }),
                    "the requested driver binding did not verify as started"
                );
                Some(requested.clone())
            }
            Some(Intent::Remove) => {
                let expected = driver
                    .installed
                    .as_ref()
                    .context("missing recorded driver")?;
                self.verify_binding(Some(expected), None)?;
                if self.device.remove(expected)? {
                    return Ok(DriverProgress::RebootRequired);
                }
                ensure!(
                    self.device.state()?.is_none(),
                    "the recorded driver node remains after removal"
                );
                None
            }
            None => return Ok(DriverProgress::Complete),
        };
        driver.installed = installed;
        driver.pending = None;
        self.write(&record)
            .context("commit verified driver state")?;
        Ok(DriverProgress::Complete)
    }

    fn verify_binding(
        &self,
        installed: Option<&PublishedInf>,
        requested: Option<&PublishedInf>,
    ) -> Result<()> {
        if let Some(node) = self.device.state()? {
            let actual = node.published_inf.as_ref();
            ensure!(
                actual.is_some() && (actual == installed || actual == requested),
                "the root device has an unrecorded or unbound driver"
            );
        }
        Ok(())
    }

    fn read(&self) -> Result<MachineRecord> {
        let file = match File::open(&self.journal) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(MachineRecord::default());
            }
            Err(error) => return Err(error).context("open machine.json"),
        };
        let record: MachineRecord = serde_json::from_reader(file).context("read machine.json")?;
        if let Some(driver) = &record.driver {
            ensure!(
                driver.instance_id == INSTANCE_ID,
                "machine.json has a different driver instance ID"
            );
            ensure!(
                driver.pending != Some(Intent::Remove) || driver.installed.is_some(),
                "machine.json has a removal without a recorded driver"
            );
        }
        Ok(record)
    }

    fn write(&self, record: &MachineRecord) -> Result<()> {
        let temp = self.journal.with_file_name("machine.json.driver-tmp");
        // A process interrupted before replacement may leave this file.
        match fs::remove_file(&temp) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("discard interrupted journal write"),
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        serde_json::to_writer_pretty(&mut file, record)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        replace(&temp, &self.journal)?;
        Ok(())
    }
}

#[cfg(windows)]
fn replace(source: &Path, destination: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    use windows::core::PCWSTR;

    let source: Vec<u16> = source.as_os_str().encode_wide().chain([0]).collect();
    let destination: Vec<u16> = destination.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        MoveFileExW(
            PCWSTR(source.as_ptr()),
            PCWSTR(destination.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .context("replace machine.json")
}

#[cfg(all(test, not(windows)))]
fn replace(source: &Path, destination: &Path) -> Result<()> {
    fs::rename(source, destination).context("replace machine.json")
}

#[cfg(test)]
mod tests;
