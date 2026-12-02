use super::*;
use std::collections::HashMap;
use std::marker::PhantomData;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, S_FALSE, S_OK, WAIT_TIMEOUT};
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

struct Process(HANDLE);

impl Process {
    fn verify(expected: ProcessIdentity) -> Option<Self> {
        if expected.pid == 0 || expected.created_at == 0 {
            return None;
        }
        let handle = Self(
            unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    false,
                    expected.pid,
                )
            }
            .ok()?,
        );
        let mut created = FILETIME::default();
        let mut exited = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        unsafe { GetProcessTimes(handle.0, &mut created, &mut exited, &mut kernel, &mut user) }
            .ok()?;
        let birth = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        (birth == expected.created_at && handle.is_alive()).then_some(handle)
    }

    fn is_alive(&self) -> bool {
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_TIMEOUT }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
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

struct WasapiSession(IAudioSessionControl2);

impl WasapiSession {
    fn owner(&self, target: u32) -> Owner {
        let mut pid = 0;
        let status = unsafe { (self.0.vtable().GetProcessId)(self.0.as_raw(), &mut pid) };
        if pid == 0 || pid != target || unsafe { self.0.IsSystemSoundsSession() } != S_FALSE {
            return Owner::Other;
        }
        match status {
            S_OK => Owner::Single,
            _ if status.0 == NO_SINGLE_PROCESS => Owner::Shared,
            _ => Owner::Other,
        }
    }

    fn instance(&self) -> Result<String> {
        read_com_string(unsafe { self.0.GetSessionInstanceIdentifier()? }).map_err(Error::from)
    }

    fn is_current(&self) -> bool {
        unsafe { self.0.GetState() }.is_ok_and(|state| {
            state == AudioSessionStateActive || state == AudioSessionStateInactive
        })
    }

    fn eligible(
        &self,
        process: ProcessIdentity,
        instance: &str,
        authority: &impl Fn(ProcessIdentity) -> bool,
    ) -> bool {
        authority(process)
            && matches!(self.owner(process.pid), Owner::Single)
            && self.instance().is_ok_and(|current| current == instance)
            && self.is_current()
    }
}

impl Session for WasapiSession {
    fn current(
        &self,
        entry: &Entry,
        authority: &impl Fn(ProcessIdentity) -> bool,
    ) -> Result<Option<bool>> {
        let Some(process) = Process::verify(entry.process) else {
            return Ok(None);
        };
        if !self.eligible(entry.process, &entry.key.instance, authority) || !process.is_alive() {
            return Ok(None);
        }
        let volume: ISimpleAudioVolume = self.0.cast()?;
        Ok(Some(unsafe { volume.GetMute()? }.as_bool()))
    }

    fn change(
        &self,
        entry: &Entry,
        expected: bool,
        value: bool,
        authority: &impl Fn(ProcessIdentity) -> bool,
    ) -> Result<Change> {
        let Some(process) = Process::verify(entry.process) else {
            return Ok(Change::Unavailable);
        };
        if !self.eligible(entry.process, &entry.key.instance, authority) {
            return Ok(Change::Unavailable);
        }
        let volume: ISimpleAudioVolume = self.0.cast()?;
        if !self.eligible(entry.process, &entry.key.instance, authority) || !process.is_alive() {
            return Ok(Change::Unavailable);
        }
        if unsafe { volume.GetMute()? }.as_bool() != expected {
            return Ok(Change::Changed);
        }
        if !authority(entry.process) || !process.is_alive() {
            return Ok(Change::Unavailable);
        }
        unsafe { volume.SetMute(value, &MUTE_CONTEXT)? };
        Ok(Change::Applied)
    }
}

type NotificationItem = (String, AgileReference<IAudioSessionControl>);

#[implement(IAudioSessionNotification)]
struct Notification {
    endpoint: String,
    sender: SyncSender<NotificationItem>,
    lost: Arc<AtomicBool>,
}

impl IAudioSessionNotification_Impl for Notification_Impl {
    fn OnSessionCreated(&self, session: Ref<IAudioSessionControl>) -> windows::core::Result<()> {
        let queued = session
            .ok()
            .and_then(AgileReference::new)
            .is_ok_and(|session| {
                self.sender
                    .try_send((self.endpoint.clone(), session))
                    .is_ok()
            });
        if !queued {
            self.lost.store(true, Ordering::Relaxed);
        }
        Ok(())
    }
}

struct Endpoint {
    manager: IAudioSessionManager2,
    callback: IAudioSessionNotification,
    sessions: HashMap<String, WasapiSession>,
}

impl Endpoint {
    fn register(
        id: String,
        device: &IMMDevice,
        sender: SyncSender<NotificationItem>,
        lost: Arc<AtomicBool>,
    ) -> Result<Self> {
        let manager: IAudioSessionManager2 = unsafe { device.Activate(CLSCTX_ALL, None)? };
        let callback = Notification {
            endpoint: id,
            sender,
            lost,
        }
        .into();
        unsafe { manager.RegisterSessionNotification(&callback)? };
        let mut endpoint = Self {
            manager,
            callback,
            sessions: HashMap::new(),
        };
        endpoint.enumerate()?;
        Ok(endpoint)
    }

    fn enumerate(&mut self) -> Result<()> {
        let existing = unsafe { self.manager.GetSessionEnumerator()? };
        // GetCount enables notifications after registration.
        for at in 0..unsafe { existing.GetCount()? } {
            self.remember(unsafe { existing.GetSession(at)? })?;
        }
        Ok(())
    }

    fn remember(&mut self, control: IAudioSessionControl) -> Result<()> {
        let session = WasapiSession(control.cast()?);
        let instance = session.instance()?;
        if !instance.is_empty() {
            self.sessions.insert(instance, session);
        }
        Ok(())
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = unsafe { self.manager.UnregisterSessionNotification(&self.callback) };
    }
}

/// One controller per journal. Use on the dedicated MTA thread on which it
/// was opened. The caller supplies a per-app authority predicate and schedules
/// guard passes while the app is owned.
pub struct Audio {
    endpoints: HashMap<String, Endpoint>,
    enumerator: IMMDeviceEnumerator,
    sender: SyncSender<NotificationItem>,
    receiver: Receiver<NotificationItem>,
    lost: Arc<AtomicBool>,
    journal: Journal,
    // Drop COM interface fields before releasing the calling thread's apartment.
    _apartment: Apartment,
}

impl Audio {
    /// Open a journal in the daemon's private state directory and subscribe to
    /// active render endpoints. The parent directory must already exist.
    /// The caller should attempt recovery before starting new guard passes.
    pub fn open(journal_path: impl AsRef<Path>) -> Result<Self> {
        let journal = Journal::open(journal_path.as_ref())?;
        let apartment = Apartment::new()?;
        let enumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
        let (sender, receiver) = mpsc::sync_channel(QUEUE_CAPACITY);
        let mut audio = Self {
            endpoints: HashMap::new(),
            enumerator,
            sender,
            receiver,
            lost: Arc::new(AtomicBool::new(false)),
            journal,
            _apartment: apartment,
        };
        audio.refresh()?;
        Ok(audio)
    }

    /// Enumerate active endpoints, consume session notifications, and apply
    /// session mute to the exact live process when authorized.
    pub fn guard(
        &mut self,
        process: ProcessIdentity,
        authority: impl Fn(ProcessIdentity) -> bool,
    ) -> Result<Coverage> {
        let mut report = Coverage::default();
        if !authority(process) || Process::verify(process).is_none() {
            return Ok(report);
        }
        self.refresh()?;
        report.notifications_lost = self.lost.load(Ordering::Relaxed);
        for (endpoint, sessions) in &self.endpoints {
            for (instance, session) in &sessions.sessions {
                match session.owner(process.pid) {
                    Owner::Shared => report.shared += 1,
                    Owner::Single => guard_session(
                        &mut self.journal,
                        session,
                        Key {
                            endpoint: endpoint.clone(),
                            instance: instance.clone(),
                        },
                        process,
                        &authority,
                        &mut report,
                    )?,
                    Owner::Other => {}
                }
            }
        }
        Ok(report)
    }

    /// Restore eligible entries for one process, or all entries when the
    /// process is omitted. A pending entry can be retried without an audio
    /// write until both the exact session and its owner can be revalidated.
    pub fn restore(
        &mut self,
        process: Option<ProcessIdentity>,
        authority: impl Fn(ProcessIdentity) -> bool,
    ) -> Result<RestoreReport> {
        let mut report = RestoreReport::default();
        let entries = self
            .journal
            .entries()
            .iter()
            .filter(|entry| process.is_none_or(|process| process == entry.process))
            .cloned()
            .collect::<Vec<_>>();
        if entries.is_empty() {
            return Ok(report);
        }
        self.refresh()?;
        for entry in entries {
            let session = self
                .endpoints
                .get(&entry.key.endpoint)
                .and_then(|endpoint| endpoint.sessions.get(&entry.key.instance));
            restore_session(&mut self.journal, &entry, session, &authority, &mut report)?;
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
        let Some(owner) = Process::verify(process).filter(|_| authority(process)) else {
            return Ok(Peak::Unavailable);
        };
        self.refresh()?;
        let mut sessions = 0;
        let mut maximum = 0.0_f32;
        for (instance, session) in self
            .endpoints
            .values()
            .flat_map(|endpoint| endpoint.sessions.iter())
        {
            if !session.eligible(process, instance, &authority)
                || unsafe { session.0.GetState()? } != AudioSessionStateActive
            {
                continue;
            }
            let Ok(meter) = session.0.cast::<IAudioMeterInformation>() else {
                continue;
            };
            if !owner.is_alive() || !session.eligible(process, instance, &authority) {
                continue;
            }
            let peak = unsafe { meter.GetPeakValue()? };
            if (0.0..=1.0).contains(&peak)
                && session.eligible(process, instance, &authority)
                && owner.is_alive()
            {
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
                let endpoint = Endpoint::register(
                    id.clone(),
                    &device,
                    self.sender.clone(),
                    self.lost.clone(),
                )?;
                self.endpoints.insert(id.clone(), endpoint);
            }
            seen.insert(id);
        }
        self.endpoints.retain(|id, _| seen.contains(id));

        for (id, session) in self.receiver.try_iter().take(QUEUE_CAPACITY) {
            let Some(endpoint) = self.endpoints.get_mut(&id) else {
                continue;
            };
            if session
                .resolve()
                .map_err(Error::from)
                .and_then(|session| endpoint.remember(session))
                .is_err()
            {
                self.lost.store(true, Ordering::Relaxed);
            }
        }
        let lost = self.lost.load(Ordering::Relaxed);
        for endpoint in self.endpoints.values_mut() {
            if lost {
                endpoint.enumerate()?;
            }
            endpoint.sessions.retain(|_, session| session.is_current());
        }
        Ok(())
    }
}
