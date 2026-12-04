use super::*;
use std::collections::HashMap;
use std::marker::PhantomData;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, SyncSender};
use windows::Win32::Foundation::{FILETIME, HANDLE, S_FALSE, S_OK, WAIT_TIMEOUT};
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    WaitForSingleObject,
};
use windows::core::{AgileReference, GUID, Interface, PWSTR, Ref, implement};

// audioclient.h: AUDCLNT_SUCCESS(0x00d). The projected GetProcessId method
// would treat this successful HRESULT as a verified single-process session.
const NO_SINGLE_PROCESS: i32 = 0x0889000d;
const QUEUE_CAPACITY: usize = 1024;
const MUTE_CONTEXT: GUID = GUID::from_u128(0xdcde0b56_914b_479a_b3cd_1aa535bd198d);

struct Apartment(PhantomData<Rc<()>>);

impl Apartment {
    fn new() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        Ok(Self(PhantomData))
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

struct Process {
    identity: ProcessIdentity,
    handle: OwnedHandle,
}

impl Process {
    fn verify(expected: ProcessIdentity) -> Option<Self> {
        if expected.pid == 0 || expected.created_at == 0 {
            return None;
        }
        let raw = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                false,
                expected.pid,
            )
        }
        .ok()?;
        let process = Self {
            identity: expected,
            handle: unsafe { OwnedHandle::from_raw_handle(raw.0) },
        };
        let mut created = FILETIME::default();
        let mut exited = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        unsafe {
            GetProcessTimes(
                process.raw(),
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
        }
        .ok()?;
        let birth = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        (birth == expected.created_at && process.is_alive()).then_some(process)
    }

    fn raw(&self) -> HANDLE {
        HANDLE(self.handle.as_raw_handle())
    }

    fn is_alive(&self) -> bool {
        unsafe { WaitForSingleObject(self.raw(), 0) == WAIT_TIMEOUT }
    }
}

fn read_com_string(value: PWSTR) -> std::result::Result<String, windows::core::Error> {
    let result = unsafe { value.to_string() };
    unsafe { CoTaskMemFree(Some(value.0.cast())) };
    Ok(result?)
}

enum Owner {
    Single,
    Shared,
    Other,
}

#[derive(Clone)]
struct WasapiSession {
    control: IAudioSessionControl2,
    creator: Arc<Process>,
    // A cross-process observation cannot later be promoted to a private session.
    shared: bool,
}

impl WasapiSession {
    fn owner(control: &IAudioSessionControl2, target: u32) -> Owner {
        let mut pid = 0;
        let status = unsafe { (control.vtable().GetProcessId)(control.as_raw(), &mut pid) };
        if pid == 0 || pid != target || unsafe { control.IsSystemSoundsSession() } != S_FALSE {
            return Owner::Other;
        }
        match status {
            S_OK => Owner::Single,
            _ if status.0 == NO_SINGLE_PROCESS => Owner::Shared,
            _ => Owner::Other,
        }
    }

    fn instance(control: &IAudioSessionControl2) -> Result<String> {
        read_com_string(unsafe { control.GetSessionInstanceIdentifier()? }).map_err(Error::from)
    }

    fn is_current(&self) -> bool {
        unsafe { self.control.GetState() }.is_ok_and(|state| {
            state == AudioSessionStateActive || state == AudioSessionStateInactive
        })
    }

    fn eligible(
        &self,
        process: ProcessIdentity,
        instance: &str,
        authority: &impl Fn(ProcessIdentity) -> bool,
    ) -> bool {
        self.creator.identity == process
            && self.creator.is_alive()
            && !self.shared
            && authority(process)
            && matches!(Self::owner(&self.control, process.pid), Owner::Single)
            && Self::instance(&self.control).is_ok_and(|current| current == instance)
            && self.is_current()
    }
}

impl Session for WasapiSession {
    fn creator(&self) -> ProcessIdentity {
        self.creator.identity
    }

    fn current(
        &self,
        entry: &Entry,
        authority: &impl Fn(ProcessIdentity) -> bool,
    ) -> Result<Option<bool>> {
        if !self.eligible(entry.process, &entry.key.instance, authority) {
            return Ok(None);
        }
        let volume: ISimpleAudioVolume = self.control.cast()?;
        Ok(Some(unsafe { volume.GetMute()? }.as_bool()))
    }

    fn change(
        &self,
        entry: &Entry,
        expected: bool,
        value: bool,
        authority: &impl Fn(ProcessIdentity) -> bool,
    ) -> Result<Change> {
        if !self.eligible(entry.process, &entry.key.instance, authority) {
            return Ok(Change::Unavailable);
        }
        let volume: ISimpleAudioVolume = self.control.cast()?;
        if !self.eligible(entry.process, &entry.key.instance, authority) || !self.creator.is_alive()
        {
            return Ok(Change::Unavailable);
        }
        if unsafe { volume.GetMute()? }.as_bool() != expected {
            return Ok(Change::Changed);
        }
        if !self.eligible(entry.process, &entry.key.instance, authority) || !self.creator.is_alive()
        {
            return Ok(Change::Unavailable);
        }
        unsafe { volume.SetMute(value, &MUTE_CONTEXT)? };
        Ok(Change::Applied)
    }
}

type NotificationQueue = Arc<super::NotificationQueue<NotificationItem>>;

struct NotificationItem {
    endpoint: String,
    creator: Arc<Process>,
    instance: String,
    control: AgileReference<IAudioSessionControl2>,
    shared: bool,
}

#[implement(IAudioSessionNotification)]
struct Notification {
    endpoint: String,
    creator: Arc<Process>,
    sender: NotificationQueue,
}

impl IAudioSessionNotification_Impl for Notification_Impl {
    fn OnSessionCreated(&self, session: Ref<IAudioSessionControl>) -> windows::core::Result<()> {
        if self.creator.is_alive() && self.queue(session).is_err() {
            self.sender.lost.store(true, Ordering::Relaxed);
        }
        Ok(())
    }
}

impl Notification {
    fn queue(&self, session: Ref<IAudioSessionControl>) -> Result<()> {
        let control = session.ok()?.cast()?;
        let shared = match WasapiSession::owner(&control, self.creator.identity.pid) {
            Owner::Other => return Ok(()),
            Owner::Shared => true,
            Owner::Single => false,
        };
        let item = NotificationItem {
            endpoint: self.endpoint.clone(),
            creator: self.creator.clone(),
            instance: WasapiSession::instance(&control)?,
            control: AgileReference::new(&control)?,
            shared,
        };
        self.sender.queue(item, !shared);
        Ok(())
    }
}

struct Registration {
    manager: IAudioSessionManager2,
    callback: IAudioSessionNotification,
    creator: Arc<Process>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let _ = unsafe { self.manager.UnregisterSessionNotification(&self.callback) };
    }
}

struct Endpoint {
    manager: IAudioSessionManager2,
    registrations: HashMap<u32, Registration>,
    sessions: HashMap<String, WasapiSession>,
}

impl Endpoint {
    fn open(device: &IMMDevice) -> Result<Self> {
        Ok(Self {
            manager: unsafe { device.Activate(CLSCTX_ALL, None)? },
            registrations: HashMap::new(),
            sessions: HashMap::new(),
        })
    }

    fn subscribe(
        &mut self,
        id: &str,
        process: ProcessIdentity,
        sender: &NotificationQueue,
    ) -> Result<bool> {
        if let Some(registration) = self.registrations.get(&process.pid) {
            return Ok(registration.creator.identity == process && registration.creator.is_alive());
        }
        // Hold the verified process object before subscribing. Windows cannot
        // recycle its PID while this handle (also carried by queued events) is open.
        let Some(creator) = Process::verify(process).map(Arc::new) else {
            return Ok(false);
        };
        let callback = Notification {
            endpoint: id.to_owned(),
            creator: creator.clone(),
            sender: sender.clone(),
        }
        .into();
        unsafe { self.manager.RegisterSessionNotification(&callback)? };
        let registration = Registration {
            manager: self.manager.clone(),
            callback,
            creator,
        };
        // GetCount enables notifications. Enumeration alone cannot establish
        // when an existing session was created, so it never arms a guard.
        let existing = unsafe { self.manager.GetSessionEnumerator()? };
        unsafe { existing.GetCount()? };
        self.registrations.insert(process.pid, registration);
        Ok(true)
    }

    fn remember(&mut self, item: NotificationItem) -> Result<()> {
        let NotificationItem {
            creator,
            instance,
            control,
            shared,
            ..
        } = item;
        if !creator.is_alive()
            || !self
                .registrations
                .get(&creator.identity.pid)
                .is_some_and(|registration| Arc::ptr_eq(&registration.creator, &creator))
        {
            return Ok(());
        }
        let control = control.resolve()?;
        if !instance.is_empty() && WasapiSession::instance(&control)? == instance {
            self.sessions
                .entry(instance)
                .and_modify(|known| {
                    known.shared |= shared || known.creator.identity != creator.identity
                })
                .or_insert(WasapiSession {
                    control,
                    creator,
                    shared,
                });
        }
        Ok(())
    }

    fn find_recovery_session(&self, entry: &Entry) -> Result<Option<WasapiSession>> {
        if let Some(session) = self.sessions.get(&entry.key.instance) {
            return Ok(Some(session.clone()));
        }
        // A durable entry from a pinned notification is the attribution proof
        // after a controller restart. Reopen only its original live process.
        let Some(creator) = Process::verify(entry.process).map(Arc::new) else {
            return Ok(None);
        };
        let existing = unsafe { self.manager.GetSessionEnumerator()? };
        for at in 0..unsafe { existing.GetCount()? } {
            let control = unsafe { existing.GetSession(at)? }.cast()?;
            if WasapiSession::instance(&control)? == entry.key.instance {
                return Ok(Some(WasapiSession {
                    control,
                    creator,
                    shared: false,
                }));
            }
        }
        Ok(None)
    }
}

/// One controller per journal. Use on the dedicated MTA thread on which it
/// was opened. The caller supplies a per-app authority predicate and schedules
/// guard passes while the app is owned.
pub struct Audio {
    endpoints: HashMap<String, Endpoint>,
    enumerator: IMMDeviceEnumerator,
    sender: NotificationQueue,
    receiver: Receiver<NotificationItem>,
    journal: Journal,
    // Drop COM interface fields before releasing the calling thread's apartment.
    _apartment: Apartment,
}

impl Audio {
    /// Open a journal in the daemon's private state directory and discover
    /// active render endpoints. The parent directory must already exist.
    /// The caller should start replaying historical entries with
    /// `recover_pending` before running new guard passes.
    pub fn open(journal_path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_session_wake(journal_path, None)
    }

    /// Optionally signal a caller's maintenance loop after queueing a
    /// notification for a single-process session. Use a capacity-one
    /// channel to coalesce wakes. Keep periodic guard passes as a fallback.
    pub fn open_with_session_wake(
        journal_path: impl AsRef<Path>,
        wake: Option<SyncSender<()>>,
    ) -> Result<Self> {
        let journal = Journal::open(journal_path.as_ref())?;
        let apartment = Apartment::new()?;
        let enumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
        let (sender, receiver) = mpsc::sync_channel(QUEUE_CAPACITY);
        let mut audio = Self {
            endpoints: HashMap::new(),
            enumerator,
            sender: Arc::new(super::NotificationQueue::new(sender, wake)),
            receiver,
            journal,
            _apartment: apartment,
        };
        audio.refresh()?;
        Ok(audio)
    }

    /// Replay at most `limit` exact mute records opened from the previous
    /// controller. Entries admitted by this controller cannot enter this pass.
    /// Unavailable processes, sessions, or endpoints remain in the journal.
    pub fn recover_pending(&mut self, limit: usize) -> Result<RestoreReport> {
        if limit == 0 || self.journal.recovery_count() == 0 {
            return Ok(RestoreReport::default());
        }
        self.refresh()?;
        let endpoints = &self.endpoints;
        recover_batch(&mut self.journal, limit, |entry| {
            endpoints
                .get(&entry.key.endpoint)
                .map_or(Ok(None), |endpoint| endpoint.find_recovery_session(entry))
        })
    }

    /// Retire subscriptions after an exact process exits, even if a
    /// failed startup left no mute journal and no app to refresh.
    pub fn retire_exited(&mut self) {
        self.drain_notifications();
        for endpoint in self.endpoints.values_mut() {
            endpoint
                .registrations
                .retain(|_, registration| registration.creator.is_alive());
            endpoint
                .sessions
                .retain(|_, session| session.creator.is_alive());
        }
    }

    /// Subscribe the exact suspended process on every currently active
    /// render endpoint. This stage makes no session setting changes.
    pub fn arm(
        &mut self,
        process: ProcessIdentity,
        authority: impl Fn(ProcessIdentity) -> bool,
    ) -> Result<bool> {
        if !authority(process) {
            return Ok(false);
        }
        let armed = (|| {
            self.refresh()?;
            for (id, endpoint) in &mut self.endpoints {
                if !authority(process) || !endpoint.subscribe(id, process, &self.sender)? {
                    return Ok(false);
                }
            }
            Ok(authority(process))
        })();
        if !matches!(armed, Ok(true)) {
            self.unregister(process);
        }
        armed
    }

    /// Enumerate active endpoints, consume session notifications, and apply
    /// session mute to the exact live process when authorized. The first call
    /// pins the process and subscribes before future session creation. Sessions
    /// that already exist when subscribing are outside this coverage.
    pub fn guard(
        &mut self,
        process: ProcessIdentity,
        authority: impl Fn(ProcessIdentity) -> bool,
    ) -> Result<Coverage> {
        let mut report = Coverage::default();
        if !authority(process) {
            return Ok(report);
        }
        self.refresh()?;
        for (id, endpoint) in &mut self.endpoints {
            if authority(process) {
                endpoint.subscribe(id, process, &self.sender)?;
            }
        }
        self.drain_notifications();
        report.notifications_lost = self.sender.lost.load(Ordering::Relaxed);
        for (id, endpoint) in &mut self.endpoints {
            for (instance, session) in &mut endpoint.sessions {
                if session.creator.identity != process {
                    continue;
                }
                session.shared |= matches!(
                    WasapiSession::owner(&session.control, process.pid),
                    Owner::Shared
                );
                if session.shared {
                    report.shared += 1;
                    continue;
                }
                guard_session(
                    &mut self.journal,
                    session,
                    Key {
                        endpoint: id.clone(),
                        instance: instance.clone(),
                    },
                    process,
                    &authority,
                    &mut report,
                )?;
            }
        }
        Ok(report)
    }

    /// Restore eligible entries created by this controller for one process,
    /// or all such entries when the process is omitted. A pending entry can
    /// be retried until both the exact session and its owner can be revalidated.
    /// The release authority can cover previously owned process identities
    /// after their window disappears. It authorizes only journaled undo.
    pub fn restore(
        &mut self,
        process: Option<ProcessIdentity>,
        authority: impl Fn(ProcessIdentity) -> bool,
    ) -> Result<RestoreReport> {
        let mut report = RestoreReport::default();
        if let Some(process) = process {
            self.drain_notifications();
            self.unregister(process);
        }
        let entries = self
            .journal
            .entries()
            .iter()
            .filter(|entry| {
                !self.journal.is_historical(&entry.key)
                    && process.is_none_or(|process| process == entry.process)
            })
            .cloned()
            .collect::<Vec<_>>();
        if entries.is_empty() {
            return Ok(report);
        }
        self.refresh()?;
        for entry in entries {
            let session = match self.endpoints.get(&entry.key.endpoint) {
                Some(endpoint) if entry.pinned_creator && authority(entry.process) => {
                    endpoint.find_recovery_session(&entry)?
                }
                _ => None,
            };
            restore_session(
                &mut self.journal,
                &entry,
                session.as_ref(),
                &authority,
                &mut report,
            )?;
        }
        Ok(report)
    }

    /// Return an opt-in instantaneous peak reading from active sessions with
    /// the exact live owner. This reads only the session meter interface.
    pub fn peak(
        &mut self,
        process: ProcessIdentity,
        authority: impl Fn(ProcessIdentity) -> bool,
        policy: PeakPolicy,
    ) -> Result<Peak> {
        if policy == PeakPolicy::Disabled {
            return Ok(Peak::Disabled);
        }
        if !authority(process) {
            return Ok(Peak::Unavailable);
        }
        self.refresh()?;
        let mut sessions = 0;
        let mut maximum = 0.0_f32;
        for (instance, session) in self
            .endpoints
            .values()
            .flat_map(|endpoint| endpoint.sessions.iter())
        {
            if !session.eligible(process, instance, &authority)
                || unsafe { session.control.GetState()? } != AudioSessionStateActive
            {
                continue;
            }
            let Ok(meter) = session.control.cast::<IAudioMeterInformation>() else {
                continue;
            };
            if !session.eligible(process, instance, &authority) {
                continue;
            }
            let peak = unsafe { meter.GetPeakValue()? };
            if (0.0..=1.0).contains(&peak) && session.eligible(process, instance, &authority) {
                sessions += 1;
                maximum = maximum.max(peak);
            }
        }
        if sessions == 0 {
            Ok(Peak::Unavailable)
        } else {
            Ok(Peak::Unverified { maximum, sessions })
        }
    }

    fn refresh(&mut self) -> Result<()> {
        let active = unsafe {
            self.enumerator
                .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?
        };
        let mut seen = std::collections::HashSet::new();
        for index in 0..unsafe { active.GetCount()? } {
            let device = unsafe { active.Item(index)? };
            let id = read_com_string(unsafe { device.GetId()? })?;
            if !self.endpoints.contains_key(&id) {
                self.endpoints.insert(id.clone(), Endpoint::open(&device)?);
            }
            seen.insert(id);
        }
        self.endpoints.retain(|id, _| seen.contains(id));

        self.retire_exited();
        for endpoint in self.endpoints.values_mut() {
            endpoint.sessions.retain(|_, session| session.is_current());
        }
        Ok(())
    }

    fn unregister(&mut self, process: ProcessIdentity) {
        for endpoint in self.endpoints.values_mut() {
            if endpoint
                .registrations
                .get(&process.pid)
                .is_some_and(|registration| registration.creator.identity == process)
            {
                endpoint.registrations.remove(&process.pid);
            }
        }
    }

    fn drain_notifications(&mut self) {
        for item in self.receiver.try_iter().take(QUEUE_CAPACITY) {
            if let Some(endpoint) = self.endpoints.get_mut(&item.endpoint)
                && endpoint.remember(item).is_err()
            {
                self.sender.lost.store(true, Ordering::Relaxed);
            }
        }
    }
}
