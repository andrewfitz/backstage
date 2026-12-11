//! Read-only wire observations from the E1 probe, independent of the doctor daemon.

use serde_json::{Value, json};

const SLOT_COUNT: usize = 8;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct WireSlot {
    generation: u64,
    completed_frames: u64,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct WireState {
    slots: [WireSlot; SLOT_COUNT],
}

const _: () = {
    assert!(size_of::<WireSlot>() == 16);
    assert!(size_of::<WireState>() == 128);
};

impl WireState {
    fn report(self, started_ms: u64, finished_ms: u64) -> Value {
        let slots: Vec<_> = self
            .slots
            .into_iter()
            .enumerate()
            .map(|(index, frame)| {
                json!({
                    "slot": index + 1,
                    "generation": frame.generation.to_string(),
                    "completedFrames": frame.completed_frames,
                })
            })
            .collect();
        json!({"ok": true, "startedMs": started_ms, "finishedMs": finished_ms, "slots": slots})
    }
}

#[cfg(windows)]
pub(crate) use native::DirectFrameReader;

#[cfg(windows)]
mod native {
    use std::{
        sync::mpsc::{self, SyncSender},
        thread,
        time::{Duration, Instant},
    };

    use anyhow::{Context, Result};
    use backstage_display::DriverIdentity;
    use serde_json::{Value, json};
    use windows::Win32::System::SystemInformation::GetTickCount64;

    use crate::device::{Device, DevicePin};

    const DEADLINE: Duration = Duration::from_secs(2);
    const CLASS: &str = "75af3b33-656e-4d8b-b70a-2b58b93ebb38";

    struct Request {
        deadline: Instant,
        reply: SyncSender<Value>,
    }

    pub(crate) struct DirectFrameReader {
        requests: SyncSender<Request>,
    }

    impl DirectFrameReader {
        pub(crate) fn open(driver: &DriverIdentity) -> Result<Self> {
            let pin = DevicePin {
                instance: driver.instance_id().into(),
                path: driver.interface_path().into(),
                class: CLASS.into(),
            };
            let (started, ready) = mpsc::sync_channel(1);
            let (requests, incoming) = mpsc::sync_channel::<Request>(1);
            // The probe Device uses synchronous I/O. A timed-out read keeps
            // its handle and buffer alive on this isolated thread.
            thread::Builder::new()
                .name("e1-direct-frame-read".into())
                .spawn(move || {
                    let device = match Device::open(&pin, false) {
                        Ok(device) => device,
                        Err(error) => {
                            let _ = started.send(Err(error));
                            return;
                        }
                    };
                    if started.send(Ok(())).is_err() {
                        return;
                    }
                    while let Ok(request) = incoming.recv() {
                        if Instant::now() >= request.deadline {
                            continue;
                        }
                        let started_ms = unsafe { GetTickCount64() };
                        let result = device.direct_frame_state();
                        let finished_ms = unsafe { GetTickCount64() };
                        let sample = match result {
                            Ok(state) => state.report(started_ms, finished_ms),
                            Err(error) => failure(started_ms, finished_ms, format!("{error:#}")),
                        };
                        let _ = request.reply.send(sample);
                    }
                })
                .context("Start direct frame query observer")?;
            ready
                .recv_timeout(DEADLINE)
                .context("Open the separate read-only frame query handle")??;
            Ok(Self { requests })
        }

        pub(crate) fn snapshot(&self) -> Value {
            let started_ms = unsafe { GetTickCount64() };
            let (reply, response) = mpsc::sync_channel(1);
            let request = Request {
                deadline: Instant::now() + DEADLINE,
                reply,
            };
            if let Err(error) = self.requests.try_send(request) {
                return failure(started_ms, unsafe { GetTickCount64() }, error.to_string());
            }
            match response.recv_timeout(DEADLINE) {
                Ok(sample) => sample,
                Err(error) => failure(started_ms, unsafe { GetTickCount64() }, error.to_string()),
            }
        }
    }

    fn failure(started_ms: u64, finished_ms: u64, error: String) -> Value {
        json!({"ok": false, "startedMs": started_ms, "finishedMs": finished_ms, "error": error})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_report_keeps_all_raw_slots_and_full_assignment_identity() {
        let mut state = WireState::default();
        state.slots[0] = WireSlot {
            generation: u64::MAX,
            completed_frames: 12,
        };
        state.slots[7] = WireSlot {
            generation: 5,
            completed_frames: 19,
        };

        let sample = state.report(10, 11);
        assert_eq!(sample["startedMs"], 10);
        assert_eq!(sample["finishedMs"], 11);
        let slots = sample["slots"].as_array().unwrap();
        assert_eq!(slots.len(), SLOT_COUNT);
        assert_eq!(
            slots[0],
            json!({"slot": 1, "generation": u64::MAX.to_string(), "completedFrames": 12})
        );
        assert_eq!(
            slots[1],
            json!({"slot": 2, "generation": "0", "completedFrames": 0})
        );
        assert_eq!(
            slots[7],
            json!({"slot": 8, "generation": "5", "completedFrames": 19})
        );
    }
}
