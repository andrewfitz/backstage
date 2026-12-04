//! Audio effects tied to a display app's process ownership.

use std::{
    collections::{BTreeMap, btree_map::Entry},
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU8, Ordering},
    },
};

use backstage_backend::{BackendError, BackendResult, ProcessAuthority, ProcessIdentity};
use backstage_launch::{AppOwnership, LaunchError, ReleaseEffects};
use windows_sys::Win32::{
    Foundation::{FILETIME, WAIT_TIMEOUT},
    System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        WaitForSingleObject,
    },
};

use super::{DisplayHost, ManagedAudio, State, launch_error};
use crate::{error, lock_error};

/// The initial members are discovery hints. The provider must use the
/// relevant authority to check the session's exact process before each write.
pub struct AudioScope {
    pub owner: ProcessIdentity,
    pub initial_members: Vec<ProcessIdentity>,
    /// Permits mute while the app is attached, including reapplying mute on rollback.
    pub authority: Arc<dyn ProcessAuthority>,
    /// Permits only restoring exact journaled sessions synchronously within
    /// release, including when an adopted window has closed.
    pub restore_authority: Arc<dyn ProcessAuthority>,
}

pub(super) struct AudioAttachment {
    scope: Arc<ScopeLifetime>,
    managed: Arc<Mutex<Box<dyn ManagedAudio>>>,
}

#[derive(Clone)]
pub(super) struct AudioUpdater {
    scope: Weak<ScopeLifetime>,
    managed: Weak<Mutex<Box<dyn ManagedAudio>>>,
}

/// Makes a suspended job's armed attachment visible to maintenance before
/// resume. The launch path still owns the attachment and the job.
pub(super) struct StartingAudio<'a> {
    state: &'a Mutex<State>,
    id: ProcessIdentity,
    attachment: Option<AudioAttachment>,
}

impl<'a> StartingAudio<'a> {
    pub(super) fn register(
        state: &'a Mutex<State>,
        id: ProcessIdentity,
        attachment: AudioAttachment,
    ) -> BackendResult<Self> {
        match state.lock().map_err(lock_error)?.starting_audio.entry(id) {
            Entry::Vacant(entry) => entry.insert(attachment.updater()),
            Entry::Occupied(_) => {
                return Err(BackendError::new("audio is already armed for this launch"));
            }
        };
        Ok(Self {
            state,
            id,
            attachment: Some(attachment),
        })
    }

    pub(super) fn refresh(&self) -> BackendResult<()> {
        self.attachment
            .as_ref()
            .expect("launch owns its audio")
            .updater()
            .refresh()
    }

    pub(super) fn publish(mut self, state: &mut State) -> AudioAttachment {
        state.starting_audio.remove(&self.id);
        self.attachment.take().expect("launch owns its audio")
    }

    pub(super) fn release(&mut self) -> Result<(), LaunchError> {
        let Some(mut attachment) = self.attachment.take() else {
            return Ok(());
        };
        if let Ok(mut state) = self.state.lock() {
            state.starting_audio.remove(&self.id);
        }
        attachment.release()
    }
}

impl Drop for StartingAudio<'_> {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

#[derive(Clone, Copy)]
#[repr(u8)]
enum Phase {
    Inactive,
    Attached,
    Releasing,
}

struct ScopeLifetime {
    phase: AtomicU8,
    ownership: AppOwnership,
    restore_grants: Mutex<BTreeMap<ProcessIdentity, PinnedProcess>>,
}

impl ScopeLifetime {
    fn permits(&self, phase: Phase) -> bool {
        self.phase.load(Ordering::Acquire) == phase as u8
    }

    fn set_phase(&self, phase: Phase) {
        self.phase.store(phase as u8, Ordering::Release);
    }

    fn members(&self) -> BackendResult<Vec<ProcessIdentity>> {
        Ok(self
            .ownership
            .members()
            .map_err(launch_error)?
            .into_iter()
            .map(|member| ProcessIdentity {
                pid: member.pid,
                birth: member.created_at,
            })
            .collect())
    }

    fn admit_mute(&self, process: ProcessIdentity) -> BackendResult<bool> {
        if !self
            .ownership
            .owns_process(backstage_launch::ProcessIdentity {
                pid: process.pid,
                created_at: process.birth,
            })
            .map_err(launch_error)?
        {
            return Ok(false);
        }
        let mut grants = self.restore_grants.lock().map_err(lock_error)?;
        if let Some(pin) = grants.get(&process) {
            return Ok(pin.is_live());
        }
        let Some(pin) = PinnedProcess::open(process)? else {
            return Ok(false);
        };
        grants.retain(|_, pin| pin.is_live());
        grants.insert(process, pin);
        Ok(true)
    }

    fn admit_release(&self, process: ProcessIdentity) -> BackendResult<bool> {
        let grants = self.restore_grants.lock().map_err(lock_error)?;
        Ok(grants.get(&process).is_some_and(PinnedProcess::is_live))
    }
}

// Holds the exact kernel process object without owning its lifetime or its
// windows. Only an active ownership check can create a journal restore grant.
struct PinnedProcess(OwnedHandle);

impl PinnedProcess {
    fn open(identity: ProcessIdentity) -> BackendResult<Option<Self>> {
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                identity.pid,
            )
        };
        if handle.is_null() {
            return Err(error(io::Error::last_os_error()));
        }
        let pin = Self(unsafe { OwnedHandle::from_raw_handle(handle) });
        let (mut birth, mut exit, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        if unsafe {
            GetProcessTimes(
                pin.0.as_raw_handle(),
                &mut birth,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        } == 0
        {
            return Err(error(io::Error::last_os_error()));
        }
        let birth = (u64::from(birth.dwHighDateTime) << 32) | u64::from(birth.dwLowDateTime);
        Ok((birth == identity.birth && pin.is_live()).then_some(pin))
    }

    fn is_live(&self) -> bool {
        (unsafe { WaitForSingleObject(self.0.as_raw_handle(), 0) }) == WAIT_TIMEOUT
    }
}

struct ScopedAuthority {
    scope: Weak<ScopeLifetime>,
    phase: Phase,
}

impl ProcessAuthority for ScopedAuthority {
    fn check_process(&self, process: ProcessIdentity) -> BackendResult<()> {
        let expired = || BackendError::new("the audio scope is inactive");
        let scope = self.scope.upgrade().ok_or_else(expired)?;
        if !scope.permits(self.phase) {
            return Err(expired());
        }
        let owned = match self.phase {
            Phase::Attached => scope.admit_mute(process)?,
            Phase::Releasing => scope.admit_release(process)?,
            Phase::Inactive => false,
        };
        if !owned {
            return Err(BackendError::new(
                "the process does not belong to the audio scope",
            ));
        }
        if !scope.permits(self.phase) {
            return Err(expired());
        }
        Ok(())
    }
}

impl AudioAttachment {
    pub(super) fn attach(
        host: &dyn DisplayHost,
        owner: ProcessIdentity,
        ownership: AppOwnership,
    ) -> BackendResult<Self> {
        let scope = Arc::new(ScopeLifetime {
            phase: AtomicU8::new(Phase::Attached as u8),
            ownership,
            restore_grants: Mutex::default(),
        });
        let authority = |phase| {
            Arc::new(ScopedAuthority {
                scope: Arc::downgrade(&scope),
                phase,
            })
        };
        let result = host.mute(AudioScope {
            owner,
            initial_members: scope.members()?,
            authority: authority(Phase::Attached),
            restore_authority: authority(Phase::Releasing),
        });
        if result.is_err() {
            scope.set_phase(Phase::Inactive);
        }
        Ok(Self {
            scope,
            managed: Arc::new(Mutex::new(result?)),
        })
    }

    pub(super) fn updater(&self) -> AudioUpdater {
        AudioUpdater {
            scope: Arc::downgrade(&self.scope),
            managed: Arc::downgrade(&self.managed),
        }
    }

    pub(super) fn arm_startup(&mut self, owner: ProcessIdentity) -> BackendResult<()> {
        if !self.scope.permits(Phase::Attached) || !self.scope.admit_mute(owner)? {
            return Err(BackendError::new(
                "the suspended process does not belong to the audio scope",
            ));
        }
        self.managed.lock().map_err(lock_error)?.arm(owner)
    }
}

impl AudioUpdater {
    pub(super) fn refresh(&self) -> BackendResult<()> {
        let (Some(scope), Some(managed)) = (self.scope.upgrade(), self.managed.upgrade()) else {
            return Ok(());
        };
        let mut managed = managed.lock().map_err(lock_error)?;
        if scope.permits(Phase::Attached) {
            managed.update(&scope.members()?)?;
        }
        Ok(())
    }
}

struct RevokeOnDrop<'a>(&'a ScopeLifetime);

impl Drop for RevokeOnDrop<'_> {
    fn drop(&mut self) {
        self.0.set_phase(Phase::Inactive);
    }
}

impl ReleaseEffects for AudioAttachment {
    fn release(&mut self) -> Result<(), LaunchError> {
        let mut managed = self
            .managed
            .lock()
            .map_err(|_| LaunchError::Refused("the audio attachment is unavailable"))?;
        self.scope.set_phase(Phase::Releasing);
        let _revoke = RevokeOnDrop(&self.scope);
        managed.release()
    }

    fn restore(&mut self) -> Result<(), LaunchError> {
        let mut managed = self
            .managed
            .lock()
            .map_err(|_| LaunchError::Refused("the audio attachment is unavailable"))?;
        self.scope.set_phase(Phase::Attached);
        if let Err(error) = managed.restore() {
            self.scope.set_phase(Phase::Inactive);
            return Err(error);
        }
        Ok(())
    }
}

impl Drop for AudioAttachment {
    fn drop(&mut self) {
        self.scope.set_phase(Phase::Inactive);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::null_mut;
    use windows_sys::{
        Win32::{
            Foundation::HWND,
            UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, WS_CAPTION, WS_EX_NOACTIVATE, WS_POPUP, WS_VISIBLE,
            },
        },
        core::w,
    };

    struct TestWindow(HWND);

    impl Drop for TestWindow {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { DestroyWindow(self.0) };
            }
        }
    }

    fn fixture_window() -> TestWindow {
        let window = TestWindow(unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("Backstage audio restoration test"),
                WS_CAPTION | WS_POPUP | WS_VISIBLE,
                0,
                0,
                240,
                80,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        });
        assert!(!window.0.is_null(), "{}", io::Error::last_os_error());
        window
    }

    #[test]
    #[ignore = "requires an unelevated interactive Windows desktop"]
    fn adopted_window_close_keeps_only_the_exact_audio_restore_grant() {
        let mut window = fixture_window();
        let adopted = backstage_launch::AdoptedWindow::prepare(window.0 as usize).unwrap();
        let native = adopted.identity();
        let process = ProcessIdentity {
            pid: native.pid,
            birth: native.created_at,
        };
        let scope = Arc::new(ScopeLifetime {
            phase: AtomicU8::new(Phase::Attached as u8),
            ownership: adopted.ownership(),
            restore_grants: Mutex::default(),
        });
        let mute = ScopedAuthority {
            scope: Arc::downgrade(&scope),
            phase: Phase::Attached,
        };
        let restore = ScopedAuthority {
            scope: Arc::downgrade(&scope),
            phase: Phase::Releasing,
        };
        mute.check_process(process).unwrap();
        assert!(restore.check_process(process).is_err());
        assert_ne!(unsafe { DestroyWindow(window.0) }, 0);
        window.0 = null_mut();
        assert!(!adopted.is_live().unwrap());
        assert!(mute.check_process(process).is_err());

        scope.set_phase(Phase::Releasing);
        restore.check_process(process).unwrap();
        assert!(
            restore
                .check_process(ProcessIdentity {
                    birth: process.birth ^ 1,
                    ..process
                })
                .is_err()
        );
        scope.set_phase(Phase::Inactive);
        assert!(restore.check_process(process).is_err());
    }

    #[derive(Debug, Eq, PartialEq)]
    enum Event {
        Armed,
        NotificationHandled,
        Released,
    }

    struct TestAudio {
        process: ProcessIdentity,
        mute: ScopedAuthority,
        restore: ScopedAuthority,
        notifications: std::sync::mpsc::Receiver<()>,
        events: Arc<Mutex<Vec<Event>>>,
    }

    impl ManagedAudio for TestAudio {
        fn arm(&mut self, process: ProcessIdentity) -> BackendResult<()> {
            assert_eq!(process, self.process);
            self.mute.check_process(process)?;
            self.events.lock().unwrap().push(Event::Armed);
            Ok(())
        }

        fn update(&mut self, members: &[ProcessIdentity]) -> BackendResult<()> {
            assert_eq!(members, [self.process]);
            self.mute.check_process(self.process)?;
            if self.notifications.try_recv().is_ok() {
                self.events.lock().unwrap().push(Event::NotificationHandled);
            }
            Ok(())
        }
    }

    impl ReleaseEffects for TestAudio {
        fn release(&mut self) -> Result<(), LaunchError> {
            self.restore
                .check_process(self.process)
                .map_err(|error| LaunchError::Invalid(error.error))?;
            assert!(self.mute.check_process(self.process).is_err());
            self.events.lock().unwrap().push(Event::Released);
            Ok(())
        }

        fn restore(&mut self) -> Result<(), LaunchError> {
            unreachable!()
        }
    }

    #[test]
    #[ignore = "requires an unelevated interactive Windows desktop"]
    fn startup_notification_is_handled_before_app_publication_and_rollback() {
        use super::super::{DisplayApp, NativeApp, effects};
        use backstage_core::registry::AppOwner;

        for publish in [true, false] {
            let state = Mutex::new(State::default());
            let window = fixture_window();
            let adopted = backstage_launch::AdoptedWindow::prepare(window.0 as usize).unwrap();
            let native = adopted.identity();
            let id = ProcessIdentity {
                pid: native.pid,
                birth: native.created_at,
            };
            let scope = Arc::new(ScopeLifetime {
                phase: AtomicU8::new(Phase::Attached as u8),
                ownership: adopted.ownership(),
                restore_grants: Mutex::default(),
            });
            let authority = |phase| ScopedAuthority {
                scope: Arc::downgrade(&scope),
                phase,
            };
            let (notify, notifications) = std::sync::mpsc::sync_channel(1);
            let events = Arc::new(Mutex::new(Vec::new()));
            let mut attachment = AudioAttachment {
                managed: Arc::new(Mutex::new(Box::new(TestAudio {
                    process: id,
                    mute: authority(Phase::Attached),
                    restore: authority(Phase::Releasing),
                    notifications,
                    events: events.clone(),
                }))),
                scope,
            };
            attachment.arm_startup(id).unwrap();
            let starting = StartingAudio::register(&state, id, attachment).unwrap();

            // Simulate the first wake after resume and a second wake between
            // the synchronous launch refresh and publication.
            for count in 1..=2 {
                notify.try_send(()).unwrap();
                let updaters = {
                    let state = state.lock().unwrap();
                    assert!(state.apps.is_empty());
                    state.audio_updaters()
                };
                assert_eq!(updaters.len(), 1);
                updaters[0].refresh().unwrap();
                assert_eq!(events.lock().unwrap().len(), count + 1);
                starting.refresh().unwrap();
            }

            // A maintenance pass can already hold a snapshot when launch
            // either publishes or fails. Both paths handle that snapshot.
            let stale = state.lock().unwrap().audio_updaters().pop().unwrap();
            notify.try_send(()).unwrap();
            if publish {
                {
                    let mut state = state.lock().unwrap();
                    let attachment = starting.publish(&mut state);
                    state.apps.insert(
                        id,
                        DisplayApp {
                            owner: AppOwner::User,
                            slot: 1,
                            registered: std::time::Instant::now(),
                            native: NativeApp::User(effects::UserWindow::for_scope_test(adopted)),
                            audio: Some(attachment),
                        },
                    );
                }
                stale.refresh().unwrap();
                let mut state = state.lock().unwrap();
                assert!(state.starting_audio.is_empty());
                assert_eq!(state.audio_updaters().len(), 1);
                assert_eq!(events.lock().unwrap().len(), 4);
                let mut app = state.apps.remove(&id).unwrap();
                drop(state);
                app.audio.as_mut().unwrap().release().unwrap();
            } else {
                drop(starting);
                stale.refresh().unwrap();
                assert!(state.lock().unwrap().audio_updaters().is_empty());
                assert_eq!(events.lock().unwrap().len(), 4);
            }
            assert_eq!(events.lock().unwrap().last(), Some(&Event::Released));
        }
    }
}
