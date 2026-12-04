use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::core::{GUID, Interface, PWSTR, Ref, implement};

use crate::{ATTENUATION, Result};

pub struct Apartment;

impl Apartment {
    pub fn new() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

pub fn qpc() -> windows::core::Result<i64> {
    let mut tick = 0;
    unsafe { QueryPerformanceCounter(&mut tick)? };
    Ok(tick)
}

pub fn qpc_frequency() -> Result<i64> {
    let mut frequency = 0;
    unsafe { QueryPerformanceFrequency(&mut frequency)? };
    Ok(frequency)
}

fn owned_by(control: &IAudioSessionControl2, target: u32) -> bool {
    let mut process = 0;
    // The safe projection accepts success HRESULTs including NO_SINGLE_PROCESS.
    // Only S_OK establishes single-process ownership for this experiment.
    let status = unsafe { (control.vtable().GetProcessId)(control.as_raw(), &mut process) };
    status.0 == 0 && process == target
}

fn read_owned_string(value: PWSTR) -> windows::core::Result<String> {
    let string = unsafe { value.to_string() };
    unsafe { CoTaskMemFree(Some(value.0.cast())) };
    string.map_err(Into::into)
}

#[implement(IAudioSessionNotification)]
struct Notification {
    target: u32,
    index: usize,
    sender: Sender<SessionNotice>,
}

impl IAudioSessionNotification_Impl for Notification_Impl {
    fn OnSessionCreated(&self, session: Ref<IAudioSessionControl>) -> windows::core::Result<()> {
        let tick = qpc()?;
        let control = session.ok()?.cast::<IAudioSessionControl2>()?;
        if owned_by(&control, self.target) {
            let instance = read_owned_string(unsafe { control.GetSessionInstanceIdentifier()? })?;
            let _ = self.sender.send(SessionNotice {
                endpoint_index: self.index,
                tick,
                instance,
            });
        }
        Ok(())
    }
}

struct Registration {
    manager: IAudioSessionManager2,
    callback: IAudioSessionNotification,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let _ = unsafe { self.manager.UnregisterSessionNotification(&self.callback) };
    }
}

pub struct SessionNotice {
    pub endpoint_index: usize,
    pub tick: i64,
    pub instance: String,
}

pub struct Notifications {
    _registrations: Vec<Registration>,
    pub receiver: Receiver<SessionNotice>,
}

struct Endpoint {
    id: String,
    manager: IAudioSessionManager2,
}

pub struct Sessions {
    enumerator: IMMDeviceEnumerator,
    endpoints: Vec<Endpoint>,
}

fn render_endpoints(enumerator: &IMMDeviceEnumerator) -> Result<Vec<(String, IMMDevice)>> {
    let endpoints = unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)? };
    let mut result = Vec::new();
    for index in 0..unsafe { endpoints.GetCount()? } {
        let device = unsafe { endpoints.Item(index)? };
        let id = read_owned_string(unsafe { device.GetId()? })?;
        result.push((id, device));
    }
    Ok(result)
}

impl Sessions {
    pub fn new() -> Result<Self> {
        let enumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
        let mut endpoints = Vec::new();
        for (id, device) in render_endpoints(&enumerator)? {
            let manager = unsafe { device.Activate(CLSCTX_ALL, None)? };
            endpoints.push(Endpoint { id, manager });
        }
        if endpoints.is_empty() {
            return Err("no active render endpoints".into());
        }
        Ok(Self {
            enumerator,
            endpoints,
        })
    }

    pub fn len(&self) -> usize {
        self.endpoints.len()
    }

    pub fn endpoint_ids(&self) -> impl Iterator<Item = &str> {
        self.endpoints.iter().map(|endpoint| endpoint.id.as_str())
    }

    pub fn require_sole_endpoint(&self, approved: &str) -> Result<()> {
        if self.len() != 1 || self.endpoints[0].id != approved {
            return Err(
                "the approved silent test route is not the sole active render endpoint".into(),
            );
        }
        self.assert_same_endpoints()
    }

    pub fn assert_same_endpoints(&self) -> Result<()> {
        let current = render_endpoints(&self.enumerator)?;
        if !current
            .iter()
            .map(|(id, _)| id)
            .eq(self.endpoints.iter().map(|item| &item.id))
        {
            return Err(
                "active endpoint inventory or enumeration order changed during the run".into(),
            );
        }
        Ok(())
    }

    pub fn register(&self, target: u32) -> Result<Notifications> {
        let (sender, receiver) = mpsc::channel();
        let mut registrations = Vec::new();
        for (index, endpoint) in self.endpoints.iter().enumerate() {
            let callback = Notification {
                target,
                index,
                sender: sender.clone(),
            }
            .into();
            unsafe { endpoint.manager.RegisterSessionNotification(&callback)? };
            registrations.push(Registration {
                manager: endpoint.manager.clone(),
                callback,
            });
            let initial = unsafe { endpoint.manager.GetSessionEnumerator()? };
            unsafe { initial.GetCount()? }; // Enables callback delivery for new sessions.
        }
        Ok(Notifications {
            _registrations: registrations,
            receiver,
        })
    }

    pub fn await_owned(&self, target: u32) -> Result<Session> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            if let Some(session) = self.find_owned(target)? {
                return Ok(session);
            }
            std::thread::sleep(Duration::from_millis(4));
        }
        Err("no enumerable, unambiguous single-process fixture session".into())
    }

    pub fn assert_same_session(&self, expected: &Session) -> Result<()> {
        self.exact_current_session(expected)?;
        Ok(())
    }

    fn exact_current_session(&self, expected: &Session) -> Result<Session> {
        let actual = self
            .find_owned(expected.target)?
            .ok_or("owned audio session disappeared during the run")?;
        if actual.endpoint != expected.endpoint || actual.instance != expected.instance {
            return Err("fixture audio session changed during the run".into());
        }
        Ok(actual)
    }

    pub fn find_owned(&self, target: u32) -> Result<Option<Session>> {
        let mut owned = None;
        for (index, endpoint) in self.endpoints.iter().enumerate() {
            let sessions = unsafe { endpoint.manager.GetSessionEnumerator()? };
            for at in 0..unsafe { sessions.GetCount()? } {
                let control =
                    unsafe { sessions.GetSession(at)? }.cast::<IAudioSessionControl2>()?;
                if !owned_by(&control, target) {
                    continue;
                }
                if owned.is_some() {
                    return Err(
                        "more than one owned audio session; fixture route is ambiguous".into(),
                    );
                }
                let instance =
                    read_owned_string(unsafe { control.GetSessionInstanceIdentifier()? })?;
                let volume = control.cast()?;
                owned = Some(Session {
                    index,
                    endpoint: endpoint.id.clone(),
                    instance,
                    control,
                    volume,
                    target,
                });
            }
        }
        Ok(owned)
    }
}

pub struct Session {
    pub index: usize,
    pub endpoint: String,
    pub instance: String,
    pub control: IAudioSessionControl2,
    volume: ISimpleAudioVolume,
    target: u32,
}

impl Session {
    pub fn muted(&self) -> Result<bool> {
        Ok(unsafe { self.volume.GetMute()? }.as_bool())
    }

    pub fn volume(&self) -> Result<f32> {
        Ok(unsafe { self.volume.GetMasterVolume()? })
    }

    pub fn set_mute(&self, value: bool) -> Result<()> {
        if !owned_by(&self.control, self.target) {
            return Err("refusing to write mute after the session ownership changed".into());
        }
        unsafe { self.volume.SetMute(value, &GUID::zeroed())? };
        Ok(())
    }

    fn compare_and_restore_mute(&self, written: bool, original: bool) -> Result<()> {
        if !owned_by(&self.control, self.target) || self.muted()? != written {
            return Err("fixture mute or ownership changed before compare-and-restore".into());
        }
        unsafe { self.volume.SetMute(original, &GUID::zeroed())? };
        if self.muted()? != original {
            return Err("the original fixture mute did not read back".into());
        }
        Ok(())
    }

    pub fn set_volume(&self, value: f32) -> Result<()> {
        if !owned_by(&self.control, self.target) {
            return Err("refusing to write volume after the session ownership changed".into());
        }
        unsafe { self.volume.SetMasterVolume(value, &GUID::zeroed())? };
        Ok(())
    }
}

pub struct Restore<'a> {
    sessions: &'a Sessions,
    session: &'a Session,
    mute: bool,
    volume: f32,
    pub mute_written: bool,
    pub volume_written: bool,
}

impl<'a> Restore<'a> {
    pub fn new(sessions: &'a Sessions, session: &'a Session, mute: bool, volume: f32) -> Self {
        Self {
            sessions,
            session,
            mute,
            volume,
            mute_written: false,
            volume_written: false,
        }
    }

    pub fn restore_mute(&mut self, sessions: &Sessions) -> Result<()> {
        // Consume the token before checking. A rejected comparison must not
        // be repeated during Drop after another actor updates the mute again.
        if std::mem::take(&mut self.mute_written) {
            sessions.require_sole_endpoint(&self.session.endpoint)?;
            sessions
                .exact_current_session(self.session)?
                .compare_and_restore_mute(true, self.mute)?;
        }
        Ok(())
    }

    pub fn restore(&mut self) -> Result<()> {
        self.restore_mute(self.sessions)?;
        if self.volume_written {
            if (self.session.volume()? - ATTENUATION).abs() > f32::EPSILON {
                return Err("fixture volume changed before compare-and-restore".into());
            }
            self.session.set_volume(self.volume)?;
            if self.session.volume()? != self.volume {
                return Err("the original fixture volume did not read back".into());
            }
            self.volume_written = false;
        }
        Ok(())
    }
}

impl Drop for Restore<'_> {
    fn drop(&mut self) {
        if let Err(error) = self.restore() {
            eprintln!("E11 cleanup failed: {error}");
        }
    }
}
