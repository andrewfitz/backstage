use std::{
    io,
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};

use backstage_fixture_hook::wire::{Phase, REQUEST_LEN, RESPONSE_LEN, Response};
use windows_sys::Win32::{
    Foundation::{ERROR_BROKEN_PIPE, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation},
    Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom},
    Storage::FileSystem::{ReadFile, WriteFile},
    System::Pipes::{CreatePipe, PeekNamedPipe},
};

use super::super::HOOK_WAIT_OPERATION;
use super::{Handle, LaunchError, checked, running, wire_error};

const ACK_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(5);
const BUFFER_BYTES: u32 = 4096;

pub(super) struct ChildEnds {
    command: Handle,
    acknowledgment: Handle,
}

impl ChildEnds {
    pub(super) fn handles(&self) -> [usize; 2] {
        [
            self.command.raw() as usize,
            self.acknowledgment.raw() as usize,
        ]
    }
}

pub(super) struct Controller {
    command: Handle,
    acknowledgment: Handle,
}

impl Controller {
    pub(super) fn new() -> Result<(Self, ChildEnds), LaunchError> {
        let (command_in, command_out) = pipe()?;
        let (ack_in, ack_out) = pipe()?;
        for child in [&command_in, &ack_out] {
            checked(
                unsafe {
                    SetHandleInformation(child.raw(), HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT)
                },
                "enable inheritance for fixture pipe endpoint",
            )?;
        }
        Ok((
            Self {
                command: command_out,
                acknowledgment: ack_in,
            },
            ChildEnds {
                command: command_in,
                acknowledgment: ack_out,
            },
        ))
    }

    pub(super) fn send(&self, bytes: &[u8]) -> Result<(), LaunchError> {
        // The only writes are one request into an empty pipe and one release byte after
        // the child has read that request and acknowledged it.
        debug_assert!(matches!(bytes.len(), REQUEST_LEN | 1));
        let mut written = 0;
        checked(
            unsafe {
                WriteFile(
                    self.command.raw(),
                    bytes.as_ptr(),
                    bytes.len() as u32,
                    &mut written,
                    null_mut(),
                )
            },
            "send fixture command",
        )?;
        if written as usize != bytes.len() {
            return Err(LaunchError::System {
                operation: "send fixture command",
                source: io::Error::new(io::ErrorKind::WriteZero, "incomplete fixture command"),
            });
        }
        Ok(())
    }

    pub(super) fn receive(
        &self,
        process: HANDLE,
        verify: &dyn Fn() -> Result<(), LaunchError>,
    ) -> Result<Response, LaunchError> {
        let deadline = Instant::now() + ACK_TIMEOUT;
        loop {
            verify()?;
            running(process)?;
            let now = Instant::now();
            if now >= deadline {
                return Err(LaunchError::System {
                    operation: HOOK_WAIT_OPERATION,
                    source: io::Error::new(io::ErrorKind::TimedOut, "fixture did not acknowledge"),
                });
            }
            let available = self.available()?;
            if available > RESPONSE_LEN {
                return Err(malformed("unexpected data after fixture acknowledgment"));
            }
            if available == RESPONSE_LEN {
                let mut bytes = [0; RESPONSE_LEN];
                let mut size = 0;
                checked(
                    unsafe {
                        ReadFile(
                            self.acknowledgment.raw(),
                            bytes.as_mut_ptr(),
                            RESPONSE_LEN as u32,
                            &mut size,
                            null_mut(),
                        )
                    },
                    "read fixture acknowledgment",
                )?;
                if size as usize != RESPONSE_LEN {
                    return Err(malformed("incomplete fixture acknowledgment"));
                }
                let response = Response::decode(&bytes).map_err(wire_error)?;
                match self.available() {
                    Ok(0) => return Ok(response),
                    Ok(_) => return Err(malformed("unexpected data after fixture acknowledgment")),
                    Err(LaunchError::System { source, .. })
                        if response.phase == Phase::Released
                            && source.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) =>
                    {
                        // After acknowledging release the fixture may close its writer.
                        return Ok(response);
                    }
                    Err(error) => return Err(error),
                }
            }
            thread::sleep(POLL_INTERVAL.min(deadline.duration_since(now)));
        }
    }

    fn available(&self) -> Result<usize, LaunchError> {
        // Each session serializes access to this private reader. A ReadFile only starts
        // after PeekNamedPipe observes the full frame, and no other reader consumes it.
        let mut size = 0;
        checked(
            unsafe {
                PeekNamedPipe(
                    self.acknowledgment.raw(),
                    null_mut(),
                    0,
                    null_mut(),
                    &mut size,
                    null_mut(),
                )
            },
            "inspect fixture acknowledgment pipe",
        )?;
        Ok(size as usize)
    }
}

fn malformed(reason: &'static str) -> LaunchError {
    LaunchError::System {
        operation: "read fixture acknowledgment",
        source: io::Error::new(io::ErrorKind::InvalidData, reason),
    }
}

pub(super) fn timed_out(error: &LaunchError) -> bool {
    matches!(
        error,
        LaunchError::System { operation: HOOK_WAIT_OPERATION, source }
            if source.kind() == io::ErrorKind::TimedOut
    )
}

fn pipe() -> Result<(Handle, Handle), LaunchError> {
    let mut read = null_mut();
    let mut write = null_mut();
    checked(
        unsafe { CreatePipe(&mut read, &mut write, null(), BUFFER_BYTES) },
        "create fixture pipe",
    )?;
    Ok((
        Handle::new(read, "retain fixture pipe reader")?,
        Handle::new(write, "retain fixture pipe writer")?,
    ))
}

pub(super) fn capability() -> Result<[u8; 16], LaunchError> {
    let mut bytes = [0; 16];
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status < 0 || bytes == [0; 16] {
        return Err(LaunchError::System {
            operation: "create fixture capability",
            source: io::Error::other("system randomness unavailable"),
        });
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use backstage_fixture_hook::wire::Machine;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    fn ready_frame() -> [u8; RESPONSE_LEN] {
        Response {
            capability: [1; 16],
            pid: 5,
            machine: Machine::X64,
            phase: Phase::Ready,
            birth: 1,
            qpc: 3,
        }
        .encode()
        .unwrap()
    }

    fn write_response(child: &ChildEnds, bytes: &[u8]) {
        let mut written = 0;
        checked(
            unsafe {
                WriteFile(
                    child.acknowledgment.raw(),
                    bytes.as_ptr(),
                    bytes.len() as u32,
                    &mut written,
                    null_mut(),
                )
            },
            "write test response",
        )
        .unwrap();
        assert_eq!(written as usize, bytes.len());
    }

    #[test]
    fn cancellation_prevents_consuming_a_ready_response() {
        let (controller, child) = Controller::new().unwrap();
        write_response(&child, &ready_frame());
        let process = unsafe { GetCurrentProcess() };
        let result = controller.receive(process, &|| Err(LaunchError::Refused("cancelled")));
        assert!(matches!(result, Err(LaunchError::Refused("cancelled"))));
        assert_eq!(
            controller.receive(process, &|| Ok(())).unwrap().phase,
            Phase::Ready
        );
    }

    #[test]
    fn rejects_two_frames_at_one_phase() {
        let (controller, child) = Controller::new().unwrap();
        write_response(&child, &ready_frame());
        write_response(&child, &ready_frame());
        let result = controller.receive(unsafe { GetCurrentProcess() }, &|| Ok(()));
        assert!(matches!(
            result,
            Err(LaunchError::System { source, .. }) if source.kind() == io::ErrorKind::InvalidData
        ));
    }
}
