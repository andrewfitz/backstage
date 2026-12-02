use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

pub const MAX_SLOTS: u32 = 8;
#[cfg(windows)]
pub(crate) const VERSION: u32 = 1;

pub(crate) fn check_slot(slot: u32) -> Result<()> {
    ensure!(
        (1..=MAX_SLOTS).contains(&slot),
        "display slot must be 1 through {MAX_SLOTS}"
    );
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayMode {
    pub width: u32,
    pub height: u32,
    pub scale_percent: u32,
}

#[cfg(any(windows, test))]
impl DisplayMode {
    pub(crate) fn check(self) -> Result<()> {
        ensure!(
            (800..=3840).contains(&self.width),
            "display width must be 800 through 3840"
        );
        ensure!(
            (600..=2160).contains(&self.height),
            "display height must be 600 through 2160"
        );
        ensure!(
            matches!(self.scale_percent, 100 | 200),
            "display scale must be 100 or 200 percent"
        );
        Ok(())
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct DriverVersion {
    pub interface_version: u32,
    pub driver_version: u32,
    pub max_slots: u32,
}

#[cfg(any(windows, test))]
#[repr(C)]
#[derive(Clone, Copy, Default, Deserialize, Serialize)]
pub(crate) struct Lease(pub [u8; 16]);

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct SlotState {
    state: u32,
    pub owner_session_id: u32,
    owned_by_caller: u32,
    width: u32,
    height: u32,
    scale_percent: u32,
    pub linger_remaining_ms: u32,
}

impl SlotState {
    pub fn is_free(self) -> bool {
        self.state == 0
    }

    pub fn is_lingering(self) -> bool {
        self.state == 2
    }

    pub fn is_owned(self) -> bool {
        self.state == 1 && self.owned_by_caller == 1
    }

    pub fn mode(self) -> Option<DisplayMode> {
        (!self.is_free()).then_some(DisplayMode {
            width: self.width,
            height: self.height,
            scale_percent: self.scale_percent,
        })
    }
}

#[repr(C)]
#[derive(Clone, Debug, Default, Serialize)]
pub struct DriverState {
    pub active_console_session_id: u32,
    pub slots: [SlotState; MAX_SLOTS as usize],
}

impl DriverState {
    pub fn slot(&self, slot: u32) -> Result<SlotState> {
        check_slot(slot)?;
        Ok(self.slots[(slot - 1) as usize])
    }

    #[cfg(any(windows, test))]
    pub(crate) fn check(&self) -> Result<()> {
        for slot in self.slots {
            ensure!(
                slot.state <= 2
                    && slot.owned_by_caller <= 1
                    && (slot.owned_by_caller == 0 || slot.state == 1),
                "GET_STATE returned an invalid slot state or ownership"
            );
            if let Some(mode) = slot.mode() {
                mode.check()?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
impl SlotState {
    pub(crate) fn occupied(mode: DisplayMode, session: u32, owned: bool, lingering: bool) -> Self {
        Self {
            state: if lingering { 2 } else { 1 },
            owner_session_id: session,
            owned_by_caller: u32::from(owned),
            width: mode.width,
            height: mode.height,
            scale_percent: mode.scale_percent,
            linger_remaining_ms: 0,
        }
    }
}

#[cfg(windows)]
pub(crate) mod wire {
    use super::{DriverState, DriverVersion, Lease};
    use crate::frames::{FrameSlot, FrameState};

    const fn ioctl(function: u32, access: u32) -> u32 {
        (0x22 << 16) | (access << 14) | (function << 2)
    }

    pub const GET_VERSION: u32 = ioctl(0x800, 1);
    pub const GET_STATE: u32 = ioctl(0x801, 1);
    pub const PLUG: u32 = ioctl(0x802, 2);
    pub const UNPLUG: u32 = ioctl(0x803, 2);
    pub const CLAIM: u32 = ioctl(0x804, 2);
    pub const SET_LINGER: u32 = ioctl(0x805, 2);
    pub const GET_FRAME_STATE: u32 = ioctl(0x806, 1);

    #[repr(C)]
    pub struct Plug {
        pub slot: u32,
        pub width: u32,
        pub height: u32,
        pub scale_percent: u32,
    }

    #[repr(C)]
    pub struct Claim {
        pub slot: u32,
        pub lease: Lease,
    }

    #[repr(C)]
    pub struct Linger {
        pub slot: u32,
        pub seconds: u32,
    }

    const _: () = {
        assert!(size_of::<DriverVersion>() == 12);
        assert!(size_of::<DriverState>() == 228);
        assert!(size_of::<FrameSlot>() == 16);
        assert!(size_of::<FrameState>() == 128);
        assert!(size_of::<Lease>() == 16);
        assert!(size_of::<Plug>() == 16);
        assert!(size_of::<Claim>() == 20);
        assert!(size_of::<Linger>() == 8);
        assert!(GET_VERSION == 0x0022_6000);
        assert!(SET_LINGER == 0x0022_a014);
        assert!(GET_FRAME_STATE == 0x0022_6018);
    };
}
