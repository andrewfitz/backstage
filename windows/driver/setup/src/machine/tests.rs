use super::*;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture {
    directory: PathBuf,
    machine: Machine<MockDevice>,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let directory = loop {
            let directory = std::env::temp_dir().join(format!(
                "backstage-driver-journal-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            match fs::create_dir(&directory) {
                Ok(()) => break directory,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create test directory: {error}"),
            }
        };
        let journal = directory.join("machine.json");
        let device = MockDevice {
            journal: journal.clone(),
            node: RefCell::new(None),
            effects: Cell::new(0),
            reboot: Cell::new(false),
            verify: Cell::new(true),
            interrupt_commit: Cell::new(false),
        };
        Self {
            directory,
            machine: Machine { journal, device },
        }
    }

    fn raw(&self) -> Vec<u8> {
        fs::read(&self.machine.journal).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

struct MockDevice {
    journal: PathBuf,
    node: RefCell<Option<NodeState>>,
    effects: Cell<usize>,
    reboot: Cell<bool>,
    verify: Cell<bool>,
    interrupt_commit: Cell<bool>,
}

impl MockDevice {
    fn durable_driver(&self) -> DriverRecord {
        let record: MachineRecord =
            serde_json::from_reader(File::open(&self.journal).unwrap()).unwrap();
        record.driver.unwrap()
    }
}

impl Device for MockDevice {
    fn state(&self) -> Result<Option<NodeState>> {
        Ok(self.node.borrow().as_ref().map(|node| NodeState {
            published_inf: node.published_inf.clone(),
            started: node.started,
            problem: node.problem,
        }))
    }

    fn install(&self, requested: &PublishedInf, previous: Option<&PublishedInf>) -> Result<bool> {
        let record = self.durable_driver();
        assert_eq!(
            record.pending,
            Some(Intent::Install {
                requested: requested.clone()
            })
        );
        assert_eq!(record.installed.as_ref(), previous);
        self.effects.set(self.effects.get() + 1);
        if !self.reboot.get() {
            self.node.replace(Some(bound(requested, self.verify.get())));
        }
        if self.interrupt_commit.get() {
            fs::create_dir(self.journal.with_file_name("machine.json.driver-tmp"))?;
        }
        Ok(self.reboot.get())
    }

    fn remove(&self, expected: &PublishedInf) -> Result<bool> {
        let record = self.durable_driver();
        assert_eq!(record.pending, Some(Intent::Remove));
        assert_eq!(record.installed.as_ref(), Some(expected));
        self.effects.set(self.effects.get() + 1);
        if !self.reboot.get() {
            self.node.replace(None);
        }
        Ok(self.reboot.get())
    }
}

fn inf(number: u32) -> PublishedInf {
    PublishedInf::new(&format!("oem{number}.inf")).unwrap()
}

fn bound(inf: &PublishedInf, started: bool) -> NodeState {
    NodeState {
        published_inf: Some(inf.clone()),
        started,
        problem: None,
    }
}

#[test]
fn preserves_other_machine_fields_and_commits_only_a_started_binding() {
    let fixture = Fixture::new();
    let machine = &fixture.machine;
    fs::write(&machine.journal, br#"{"components":{"isolated":true}}"#).unwrap();
    machine.device.verify.set(false);
    assert!(machine.install_or_repair(&inf(1)).is_err());
    let pending = fixture.raw();
    assert!(machine.resume().is_err());
    assert_eq!(fixture.raw(), pending);

    machine.device.verify.set(true);
    assert_eq!(machine.resume().unwrap(), DriverProgress::Complete);
    let record = machine.read().unwrap();
    assert_eq!(record.other["components"]["isolated"], true);
    let driver = record.driver.unwrap();
    assert_eq!(driver.installed, Some(inf(1)));
    assert_eq!(driver.pending, None);
}

#[test]
fn retains_both_bindings_after_a_reboot_request_and_replays_the_exact_upgrade() {
    let fixture = Fixture::new();
    let machine = &fixture.machine;
    machine.install_or_repair(&inf(1)).unwrap();
    machine.device.reboot.set(true);
    assert_eq!(
        machine.install_or_repair(&inf(2)).unwrap(),
        DriverProgress::RebootRequired
    );
    let pending = fixture.raw();
    let record = machine.device.durable_driver();
    assert_eq!(record.installed, Some(inf(1)));
    assert_eq!(record.pending, Some(Intent::Install { requested: inf(2) }));

    assert!(machine.install_or_repair(&inf(3)).is_err());
    assert!(machine.remove().is_err());
    assert_eq!(fixture.raw(), pending);

    machine.device.reboot.set(false);
    machine.device.node.replace(Some(bound(&inf(2), true)));
    assert_eq!(machine.resume().unwrap(), DriverProgress::Complete);
    assert_eq!(machine.device.durable_driver().installed, Some(inf(2)));
}

#[test]
fn refuses_foreign_or_unbound_nodes_before_and_during_replay() {
    let fixture = Fixture::new();
    let machine = &fixture.machine;
    machine.device.node.replace(Some(bound(&inf(1), true)));
    assert!(machine.install_or_repair(&inf(1)).is_err());
    assert!(machine.remove().is_err());
    assert!(!machine.journal.exists());
    assert_eq!(machine.device.effects.get(), 0);

    machine.device.node.replace(None);
    machine.device.reboot.set(true);
    machine.install_or_repair(&inf(1)).unwrap();
    let pending = fixture.raw();
    for published_inf in [Some(inf(9)), None] {
        machine.device.node.replace(Some(NodeState {
            published_inf,
            started: false,
            problem: None,
        }));
        assert!(machine.resume().is_err());
        assert_eq!(fixture.raw(), pending);
        assert_eq!(machine.device.effects.get(), 1);
    }
}

#[test]
fn interrupted_removal_can_commit_after_the_device_has_gone() {
    let fixture = Fixture::new();
    let machine = &fixture.machine;
    machine.install_or_repair(&inf(1)).unwrap();
    machine.device.reboot.set(true);
    assert_eq!(machine.remove().unwrap(), DriverProgress::RebootRequired);
    let pending = fixture.raw();
    machine.device.node.replace(Some(bound(&inf(3), true)));
    assert!(machine.resume().is_err());
    assert_eq!(fixture.raw(), pending);

    machine.device.reboot.set(false);
    machine.device.node.replace(None);
    assert_eq!(machine.resume().unwrap(), DriverProgress::Complete);
    assert_eq!(machine.device.durable_driver().installed, None);
    let effects = machine.device.effects.get();
    assert_eq!(machine.remove().unwrap(), DriverProgress::Complete);
    assert_eq!(machine.resume().unwrap(), DriverProgress::Complete);
    assert_eq!(machine.device.effects.get(), effects);
}

#[test]
fn invalid_journal_never_reaches_device_mutation() {
    let fixture = Fixture::new();
    let machine = &fixture.machine;
    for record in [
        br#"{"driver":{"instance_id":"other","installed":null,"pending":null}}"#.as_slice(),
        br#"{"driver":{"instance_id":"ROOT\\BACKSTAGEDISPLAY\\0000","installed":"../oem1.inf","pending":null}}"#,
        br#"{"driver":{"instance_id":"ROOT\\BACKSTAGEDISPLAY\\0000","installed":null,"pending":{"operation":"remove"}}}"#,
    ] {
        fs::write(&machine.journal, record).unwrap();
        assert!(machine.resume().is_err());
        assert!(machine.install_or_repair(&inf(1)).is_err());
        assert_eq!(fixture.raw(), record);
    }
    assert_eq!(machine.device.effects.get(), 0);
}

#[test]
fn journal_write_failure_leaves_device_untouched_or_recoverable() {
    let fixture = Fixture::new();
    let machine = &fixture.machine;
    let temp = machine.journal.with_file_name("machine.json.driver-tmp");
    fs::create_dir(&temp).unwrap();
    assert!(machine.install_or_repair(&inf(1)).is_err());
    assert!(!machine.journal.exists());
    assert_eq!(machine.device.effects.get(), 0);
    fs::remove_dir(&temp).unwrap();

    machine.device.interrupt_commit.set(true);
    assert!(machine.install_or_repair(&inf(1)).is_err());
    assert_eq!(machine.device.durable_driver().installed, None);
    assert_eq!(
        machine.device.durable_driver().pending,
        Some(Intent::Install { requested: inf(1) })
    );
    assert!(machine.device.state().unwrap().unwrap().started);

    machine.device.interrupt_commit.set(false);
    fs::remove_dir(&temp).unwrap();
    assert_eq!(machine.resume().unwrap(), DriverProgress::Complete);
    assert_eq!(machine.device.durable_driver().installed, Some(inf(1)));
}

#[test]
fn failed_upgrade_cancels_only_the_exact_request_after_old_binding_restores() {
    let fixture = Fixture::new();
    let machine = &fixture.machine;
    machine.install_or_repair(&inf(1)).unwrap();
    machine.device.verify.set(false);
    assert!(machine.install_or_repair(&inf(2)).is_err());
    let pending = fixture.raw();
    assert!(machine.cancel_failed_install(&inf(2)).is_err());
    assert!(machine.cancel_failed_install(&inf(3)).is_err());
    assert_eq!(pending, fixture.raw());

    machine.device.node.replace(Some(bound(&inf(1), true)));
    machine.cancel_failed_install(&inf(2)).unwrap();
    assert_eq!(machine.device.durable_driver().installed, Some(inf(1)));
    assert_eq!(machine.device.durable_driver().pending, None);
    assert!(machine.cancel_failed_install(&inf(1)).is_err());
}

#[test]
fn retirement_requires_a_committed_started_replacement() {
    let fixture = Fixture::new();
    let machine = &fixture.machine;
    assert!(machine.committed_package(true).is_err());
    machine.install_or_repair(&inf(1)).unwrap();
    assert_eq!(machine.committed_package(true).unwrap(), Some(inf(1)));

    machine.device.reboot.set(true);
    machine.install_or_repair(&inf(2)).unwrap();
    assert!(machine.committed_package(true).is_err());
    machine.device.reboot.set(false);
    machine.resume().unwrap();
    machine.device.node.replace(Some(bound(&inf(2), false)));
    assert!(machine.committed_package(true).is_err());
    assert_eq!(machine.committed_package(false).unwrap(), Some(inf(2)));
    machine.device.node.replace(Some(bound(&inf(3), true)));
    assert!(machine.committed_package(true).is_err());
}
