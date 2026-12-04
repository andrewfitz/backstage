use super::{Endpoint, Path, Snapshot};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path as FsPath;

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Repair {
    observed: Vec<Path>,
    pub destination: (i32, i32),
}

impl Repair {
    pub fn path(&self) -> &Path {
        &self.observed[0]
    }

    pub fn source(&self) -> Endpoint {
        self.path().source
    }

    fn matches(&self, current: &Snapshot, instance: &str) -> bool {
        !self.observed.is_empty()
            && self.observed.iter().all(|path| {
                path.physical() && !path.adapter_instance.eq_ignore_ascii_case(instance)
            })
            && current
                .source_group(self.source())
                .into_iter()
                .eq(&self.observed)
    }
}

pub(super) fn plug_repairs(
    before: &Snapshot,
    after: &Snapshot,
    instance: &str,
    leased_targets: &BTreeSet<Endpoint>,
) -> Result<Vec<Repair>> {
    let originals: Vec<_> = before.protected(leased_targets).collect();
    let current: Vec<_> = after.protected(leased_targets).collect();
    ensure!(
        originals.len() == current.len(),
        "Unowned CCD paths changed during plug"
    );
    let mut repairs = Vec::<Repair>::new();
    for (original, observed) in originals.into_iter().zip(current) {
        if original == observed {
            continue;
        }
        let origin = (original.bounds.x, original.bounds.y);
        let mut without_displacement = observed.clone();
        without_displacement.bounds.x = origin.0;
        without_displacement.bounds.y = origin.1;
        ensure!(
            without_displacement == *original,
            "Unowned CCD path or mode changed during plug"
        );

        if repairs
            .iter()
            .any(|repair| repair.source() == observed.source)
        {
            continue;
        }
        let group = after.source_group(observed.source);
        ensure!(
            group.iter().all(|path| {
                path.physical() && !path.adapter_instance.eq_ignore_ascii_case(instance)
            }),
            "Plug displaced a source shared with an unowned virtual or Backstage path"
        );
        repairs.push(Repair {
            observed: group.into_iter().cloned().collect(),
            destination: origin,
        });
    }
    Ok(repairs)
}

#[derive(Deserialize, Serialize)]
struct Record {
    version: u8,
    adapter_instance: String,
    leased_slots: Vec<u8>,
    sibling_paths: Vec<Path>,
    repairs: Vec<Repair>,
}

pub(super) struct Guard<'a> {
    path: &'a FsPath,
    _lock: File,
}

impl<'a> Guard<'a> {
    pub fn open(path: &'a FsPath) -> Result<Self> {
        let parent = parent(path);
        fs::create_dir_all(parent).context("Create layout journal directory")?;
        let mut lock_path = path.as_os_str().to_os_string();
        lock_path.push(".lock");
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)
            .context("Open layout journal lock")?;
        lock.try_lock().context("Lock layout journal")?;
        Ok(Self { path, _lock: lock })
    }

    pub fn has_pending(&self) -> Result<bool> {
        self.path.try_exists().context("Check layout journal")
    }

    pub fn require_clear(&self) -> Result<()> {
        ensure!(
            !self.has_pending()?,
            "An interrupted layout transaction needs recovery"
        );
        Ok(())
    }

    pub fn prepare(
        &mut self,
        instance: &str,
        slots: &[u8],
        current: &Snapshot,
        repairs: &[Repair],
    ) -> Result<()> {
        self.require_clear()?;
        #[derive(Serialize)]
        struct Pending<'a> {
            version: u8,
            adapter_instance: &'a str,
            leased_slots: &'a [u8],
            sibling_paths: Vec<&'a Path>,
            repairs: &'a [Repair],
        }
        let mut file = tempfile::NamedTempFile::new_in(parent(self.path))?;
        serde_json::to_writer(
            &mut file,
            &Pending {
                version: 2,
                adapter_instance: instance,
                leased_slots: slots,
                sibling_paths: current
                    .adapter_slots(instance)?
                    .into_iter()
                    .filter(|(slot, _)| !slots.contains(slot))
                    .map(|(_, path)| path)
                    .collect(),
                repairs,
            },
        )?;
        file.flush()?;
        file.as_file().sync_all()?;
        file.persist_noclobber(self.path)
            .context("Persist layout journal before applying CCD changes")?;
        Ok(())
    }

    pub fn applicable(&self, instance: &str, current: &Snapshot) -> Result<Vec<Repair>> {
        let file = match File::open(self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error).context("Open layout journal"),
        };
        let record: Record = serde_json::from_reader(file).context("Read layout journal")?;
        ensure!(
            record.version == 2 && record.adapter_instance.eq_ignore_ascii_case(instance),
            "Layout journal belongs to another version or adapter instance"
        );
        let active_slots = current.adapter_slots(instance)?;
        ensure!(
            record
                .leased_slots
                .iter()
                .all(|slot| !active_slots.contains_key(slot)),
            "Unplug this home's Backstage displays before layout recovery"
        );
        if active_slots.into_values().ne(&record.sibling_paths) {
            return Ok(Vec::new());
        }
        Ok(record
            .repairs
            .into_iter()
            .filter(|repair| repair.matches(current, instance))
            .collect())
    }

    pub fn finish(&mut self) -> Result<()> {
        match fs::remove_file(self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).context("Remove completed layout journal"),
        }
    }
}

fn parent(path: &FsPath) -> &FsPath {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| FsPath::new("."))
}
