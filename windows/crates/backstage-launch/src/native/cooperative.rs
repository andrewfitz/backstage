//! The WS5 v1 fixture protocol. The fixture loads its own DLL before creating windows.

mod selection;
mod transport;

use std::{
    io,
    path::{Path, PathBuf},
    ptr::null_mut,
};

use backstage_fixture_hook::{
    RELEASE,
    wire::{Bounds, FLAG_TASKBAR, Machine, Phase, Request},
};
use windows_sys::Win32::{
    Foundation::{DuplicateHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{
        GetCurrentProcess, GetProcessId, IsWow64Process2, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, WaitForSingleObject,
    },
};

use super::{
    Handle, Hook, HookSession, LaunchError, Monitor, PreparedHook, ProcessIdentity, checked,
    process_identity, process_image_for_handle, system,
};
use selection::VerifiedFixture;
use transport::{ChildEnds, Controller, capability};

pub struct CooperativeHook {
    home: PathBuf,
    qualified: bool,
}

impl CooperativeHook {
    /// Native evidence has not qualified the fixture for production launch claims.
    pub fn pending(home: &Path) -> Self {
        Self {
            home: home.to_path_buf(),
            qualified: false,
        }
    }
}

impl Hook for CooperativeHook {
    fn eligible(&self, executable: &Path, project_root: &Path) -> Result<bool, LaunchError> {
        if !self.qualified {
            return Ok(false);
        }
        Ok(selection::verify(&self.home, executable, project_root)?.is_some())
    }

    fn prepare(
        &self,
        executable: &Path,
        project_root: &Path,
        monitor: Monitor,
        taskbar: bool,
    ) -> Result<Box<dyn PreparedHook>, LaunchError> {
        if !self.qualified {
            return Err(LaunchError::Refused("the fixture hook is not qualified"));
        }
        let fixture = selection::verify(&self.home, executable, project_root)?.ok_or(
            LaunchError::Refused("the fixture hook artifacts are not verified"),
        )?;
        let capability = capability()?;
        let (controller, child) = Controller::new()?;
        Ok(Box::new(Prepared {
            fixture,
            capability,
            monitor,
            taskbar,
            controller,
            child,
        }))
    }
}

struct Prepared {
    fixture: VerifiedFixture,
    capability: [u8; 16],
    monitor: Monitor,
    taskbar: bool,
    controller: Controller,
    child: ChildEnds,
}

impl PreparedHook for Prepared {
    fn inherited_handles(&self) -> [usize; 2] {
        self.child.handles()
    }

    fn bind(
        self: Box<Self>,
        identity: ProcessIdentity,
        process_handle: usize,
    ) -> Result<Box<dyn HookSession>, LaunchError> {
        let Self {
            fixture,
            capability,
            monitor,
            taskbar,
            controller,
            child,
        } = *self;
        // CreateProcess already copied these handles into the suspended child.
        drop(child);
        let process = own_process(process_handle as HANDLE)?;
        verify_process(&process, identity, &fixture)?;
        let request = Request {
            capability,
            pid: identity.pid,
            machine: fixture.machine,
            flags: if taskbar { FLAG_TASKBAR } else { 0 },
            birth: identity.created_at,
            bounds: Bounds {
                left: monitor.left,
                top: monitor.top,
                right: monitor.right,
                bottom: monitor.bottom,
            },
        };
        controller.send(&request.encode().map_err(wire_error)?)?;
        Ok(Box::new(Session {
            fixture,
            identity,
            process,
            controller,
            request,
            state: ProtocolState::AwaitingReady,
        }))
    }
}

#[derive(Clone, Copy)]
enum ProtocolState {
    AwaitingReady,
    Ready(u64),
    AwaitingRelease(u64),
    Released,
    Rejected,
}

struct Session {
    fixture: VerifiedFixture,
    identity: ProcessIdentity,
    process: Handle,
    controller: Controller,
    request: Request,
    state: ProtocolState,
}

impl Session {
    fn verify_process(&self) -> Result<(), LaunchError> {
        verify_process(&self.process, self.identity, &self.fixture)
    }

    fn receive(
        &self,
        phase: Phase,
        verify: &dyn Fn() -> Result<(), LaunchError>,
    ) -> Result<u64, LaunchError> {
        self.verify_process()?;
        let response = self.controller.receive(self.process.raw(), verify)?;
        response
            .correlate(&self.request, phase)
            .map_err(wire_error)?;
        self.verify_process()?;
        verify()?;
        Ok(response.qpc)
    }
}

impl HookSession for Session {
    fn wait_ready(
        &mut self,
        verify: &dyn Fn() -> Result<(), LaunchError>,
    ) -> Result<(), LaunchError> {
        match self.state {
            ProtocolState::Ready(_) => {
                self.verify_process()?;
                return verify();
            }
            ProtocolState::AwaitingReady => {}
            _ => {
                return Err(LaunchError::Refused(
                    "the fixture is past the ready handshake",
                ));
            }
        }
        match self.receive(Phase::Ready, verify) {
            Ok(qpc) => {
                self.state = ProtocolState::Ready(qpc);
                Ok(())
            }
            Err(error) => {
                if !transport::timed_out(&error) {
                    self.state = ProtocolState::Rejected;
                }
                Err(error)
            }
        }
    }

    fn release(&mut self) -> Result<(), LaunchError> {
        if matches!(self.state, ProtocolState::AwaitingReady) {
            self.wait_ready(&|| Ok(()))?;
        }
        let ready_qpc = match self.state {
            ProtocolState::Ready(qpc) => {
                self.verify_process()?;
                // A failed write can leave the child in an unknown state. Never write twice.
                self.state = ProtocolState::Rejected;
                self.controller.send(&[RELEASE])?;
                self.state = ProtocolState::AwaitingRelease(qpc);
                qpc
            }
            ProtocolState::AwaitingRelease(qpc) => qpc,
            ProtocolState::Released => return Ok(()),
            _ => {
                return Err(LaunchError::Refused(
                    "the fixture release channel is invalid",
                ));
            }
        };
        match self.receive(Phase::Released, &|| Ok(())) {
            Ok(qpc) if qpc >= ready_qpc => {
                self.state = ProtocolState::Released;
                Ok(())
            }
            Ok(_) => {
                self.state = ProtocolState::Rejected;
                Err(LaunchError::Refused("fixture release predates readiness"))
            }
            Err(error) => {
                if !transport::timed_out(&error) {
                    self.state = ProtocolState::Rejected;
                }
                Err(error)
            }
        }
    }
}

fn own_process(process: HANDLE) -> Result<Handle, LaunchError> {
    let current = unsafe { GetCurrentProcess() };
    let mut owned = null_mut();
    checked(
        unsafe {
            DuplicateHandle(
                current,
                process,
                current,
                &mut owned,
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                0,
            )
        },
        "retain fixture process handle",
    )?;
    Handle::new(owned, "retain fixture process handle")
}

fn verify_process(
    process: &Handle,
    identity: ProcessIdentity,
    fixture: &VerifiedFixture,
) -> Result<(), LaunchError> {
    let pid = unsafe { GetProcessId(process.raw()) };
    if pid == 0 {
        return Err(system("verify fixture process ID"));
    }
    if pid != identity.pid || process_identity(process.raw(), pid)? != identity {
        return Err(LaunchError::Refused("fixture process identity changed"));
    }
    let mut process_machine = 0;
    let mut native_machine = 0;
    checked(
        unsafe { IsWow64Process2(process.raw(), &mut process_machine, &mut native_machine) },
        "query fixture process architecture",
    )?;
    if Machine::from_windows_machines(process_machine, native_machine).ok() != Some(fixture.machine)
    {
        return Err(LaunchError::Refused("fixture process architecture changed"));
    }
    let observed_path = canonical(&process_image_for_handle(process)?)?;
    if observed_path != fixture.executable {
        return Err(LaunchError::Refused("fixture process image changed"));
    }
    running(process.raw())
}

fn running(process: HANDLE) -> Result<(), LaunchError> {
    match unsafe { WaitForSingleObject(process, 0) } {
        WAIT_TIMEOUT => Ok(()),
        WAIT_OBJECT_0 => Err(LaunchError::Refused("fixture process exited")),
        _ => Err(system("check fixture process lifetime")),
    }
}

fn canonical(path: &Path) -> Result<PathBuf, LaunchError> {
    path.canonicalize().map_err(|source| LaunchError::System {
        operation: "resolve fixture process image",
        source,
    })
}

fn wire_error(error: backstage_fixture_hook::wire::Error) -> LaunchError {
    LaunchError::System {
        operation: "check fixture protocol record",
        source: io::Error::new(io::ErrorKind::InvalidData, error),
    }
}
