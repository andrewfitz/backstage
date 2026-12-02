use backstage_core::registry::AppOwner;
use backstage_core::settings::BackendMode;

pub const DISPLAY_SLOTS: std::ops::RangeInclusive<u32> = 1..=8;
pub const DISPLAY_RESERVATION_SECS: u64 = 1800;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayRequest {
    New,
    Slot(u32),
}

impl std::str::FromStr for DisplayRequest {
    type Err = DisplayError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value == "new" {
            return Ok(Self::New);
        }
        match value
            .parse()
            .ok()
            .filter(|slot| DISPLAY_SLOTS.contains(slot))
        {
            Some(slot) => Ok(Self::Slot(slot)),
            None => Err(DisplayError::InvalidSlot),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct DisplayActor<'a> {
    owner: &'a AppOwner,
}

impl<'a> DisplayActor<'a> {
    /// The runtime resolves the owner from the authenticated caller.
    pub fn for_session(owner: &'a AppOwner) -> Option<Self> {
        (!matches!(owner, AppOwner::User)).then_some(Self { owner })
    }

    /// Only a trusted user action may select a user-owned app or override its reservation.
    pub fn trusted_user() -> Self {
        Self {
            owner: &AppOwner::User,
        }
    }

    fn owns(self, owner: &AppOwner) -> bool {
        self.owner == owner
    }

    fn can_force(self, owner: &AppOwner) -> bool {
        !matches!(owner, AppOwner::User) || self.owns(owner)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reservation<'a> {
    pub owner: &'a AppOwner,
    pub until_epoch: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct ExtraDisplay<'a> {
    pub slot: u32,
    pub reservation: Option<Reservation<'a>>,
    pub closing: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct DisplayApp<'a> {
    pub pid: u32,
    pub owner: &'a AppOwner,
    pub mode: BackendMode,
    /// Legacy primary placements are represented as None.
    pub slot: Option<u32>,
    pub live: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct DisplayPolicy<'a> {
    pub available: bool,
    pub primary: u32,
    /// Slots the provider can create. Slots occupied by another daemon are omitted.
    pub creatable: &'a [u32],
    pub extras: &'a [ExtraDisplay<'a>],
    pub apps: &'a [DisplayApp<'a>],
    pub pending_launches: &'a [u32],
    pub now_epoch: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayError {
    Unavailable,
    InvalidSlot,
    NoFreeSlot,
    SlotNotAvailable(u32),
    Closing(u32),
    Reserved(u32),
    PrimaryCannotClose(u32),
    NotRunning(u32),
    LaunchPending(u32),
    OtherOwners(u32),
    AppNotManaged(u32),
    AppNotOwned(u32),
    IsolatedApp(u32),
}

impl std::fmt::Display for DisplayError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable => formatter.write_str("hidden display mode is unavailable"),
            Self::InvalidSlot => formatter.write_str("display must be a number from 1 to 8 or new"),
            Self::NoFreeSlot => formatter.write_str("no free display slot"),
            Self::SlotNotAvailable(slot) => {
                write!(formatter, "this daemon cannot create display {slot}")
            }
            Self::Closing(slot) => write!(formatter, "display {slot} is closing"),
            Self::Reserved(slot) => {
                write!(formatter, "display {slot} is reserved by another owner")
            }
            Self::PrimaryCannotClose(slot) => {
                write!(formatter, "display {slot} is the primary display")
            }
            Self::NotRunning(slot) => write!(formatter, "display {slot} isn't running"),
            Self::LaunchPending(slot) => {
                write!(formatter, "a launch is putting an app on display {slot}")
            }
            Self::OtherOwners(slot) => {
                write!(formatter, "display {slot} contains apps owned by others")
            }
            Self::AppNotManaged(pid) => write!(formatter, "pid {pid} is no longer a managed app"),
            Self::AppNotOwned(pid) => write!(formatter, "pid {pid} belongs to another owner"),
            Self::IsolatedApp(pid) => write!(formatter, "pid {pid} runs on the isolated desktop"),
        }
    }
}

impl std::error::Error for DisplayError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayGrant<'a> {
    pub slot: u32,
    pub create: bool,
    /// Refresh the provider's idle grace period for a non-primary grant.
    pub refresh_idle_lease: bool,
    pub reservation: Option<Reservation<'a>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayMove<'a> {
    pub from: u32,
    pub grant: DisplayGrant<'a>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DisplayClose {
    AlreadyClosing,
    RehomeThenClose { primary: u32, pids: Vec<u32> },
}

impl DisplayPolicy<'_> {
    /// The runtime may renew idle leases and apply reservations after the slot exists.
    /// Apply a decision under the same serialization boundary as its state snapshot.
    pub fn grant<'a>(
        &self,
        request: DisplayRequest,
        actor: DisplayActor<'a>,
    ) -> Result<DisplayGrant<'a>, DisplayError> {
        if !self.available {
            return Err(DisplayError::Unavailable);
        }
        if request == DisplayRequest::New {
            return self.grant_new(actor);
        }
        let DisplayRequest::Slot(slot) = request else {
            unreachable!()
        };
        if !DISPLAY_SLOTS.contains(&slot) {
            return Err(DisplayError::InvalidSlot);
        }
        if slot == self.primary {
            return Ok(DisplayGrant {
                slot,
                create: false,
                refresh_idle_lease: false,
                reservation: None,
            });
        }
        let extra = self.extras.iter().find(|extra| extra.slot == slot);
        if let Some(extra) = extra {
            if extra.closing {
                return Err(DisplayError::Closing(slot));
            }
            if !actor.owns(&AppOwner::User) && self.reserved_by_other(extra, actor).is_some() {
                return Err(DisplayError::Reserved(slot));
            }
        } else if !self.creatable.contains(&slot) {
            return Err(DisplayError::SlotNotAvailable(slot));
        }
        Ok(DisplayGrant {
            slot,
            create: extra.is_none(),
            refresh_idle_lease: true,
            reservation: None,
        })
    }

    fn grant_new<'a>(&self, actor: DisplayActor<'a>) -> Result<DisplayGrant<'a>, DisplayError> {
        let reusable = self
            .extras
            .iter()
            .filter(|extra| {
                !extra.closing
                    && self.reserved_by_other(extra, actor).is_none()
                    && !self.pending_launches.contains(&extra.slot)
                    && self.apps_on(extra.slot).next().is_none()
            })
            .map(|extra| extra.slot)
            .min();
        let (slot, create) = if let Some(slot) = reusable {
            (slot, false)
        } else {
            let slot = self
                .creatable
                .iter()
                .copied()
                .filter(|slot| {
                    DISPLAY_SLOTS.contains(slot)
                        && *slot != self.primary
                        && !self.pending_launches.contains(slot)
                        && !self.extras.iter().any(|extra| extra.slot == *slot)
                })
                .min()
                .ok_or(DisplayError::NoFreeSlot)?;
            (slot, true)
        };
        Ok(DisplayGrant {
            slot,
            create,
            refresh_idle_lease: true,
            reservation: Some(Reservation {
                owner: actor.owner,
                until_epoch: self.now_epoch.saturating_add(DISPLAY_RESERVATION_SECS),
            }),
        })
    }

    pub fn move_app<'a>(
        &self,
        pid: u32,
        request: DisplayRequest,
        actor: DisplayActor<'a>,
    ) -> Result<DisplayMove<'a>, DisplayError> {
        let app = self
            .apps
            .iter()
            .find(|app| app.pid == pid && app.live)
            .ok_or(DisplayError::AppNotManaged(pid))?;
        if !actor.owns(app.owner) {
            return Err(DisplayError::AppNotOwned(pid));
        }
        if app.mode != BackendMode::Display {
            return Err(DisplayError::IsolatedApp(pid));
        }
        Ok(DisplayMove {
            from: app.slot.unwrap_or(self.primary),
            grant: self.grant(request, actor)?,
        })
    }

    /// Rehoming app windows preserves their ownership and never terminates them. The runtime
    /// must complete rehoming before it removes the display.
    pub fn close(
        &self,
        slot: u32,
        actor: DisplayActor<'_>,
        force: bool,
    ) -> Result<DisplayClose, DisplayError> {
        if !self.available {
            return Err(DisplayError::Unavailable);
        }
        if !DISPLAY_SLOTS.contains(&slot) {
            return Err(DisplayError::InvalidSlot);
        }
        if slot == self.primary {
            return Err(DisplayError::PrimaryCannotClose(slot));
        }
        let extra = self
            .extras
            .iter()
            .find(|extra| extra.slot == slot)
            .ok_or(DisplayError::NotRunning(slot))?;
        if extra.closing {
            return Ok(DisplayClose::AlreadyClosing);
        }
        if self.pending_launches.contains(&slot) {
            return Err(DisplayError::LaunchPending(slot));
        }
        if let Some(reservation) = self.reserved_by_other(extra, actor)
            && (!force || !actor.can_force(reservation.owner))
        {
            return Err(DisplayError::Reserved(slot));
        }
        let mut pids = Vec::new();
        for app in self.apps_on(slot) {
            if !(actor.owns(app.owner) || force && actor.can_force(app.owner)) {
                return Err(DisplayError::OtherOwners(slot));
            }
            pids.push(app.pid);
        }
        Ok(DisplayClose::RehomeThenClose {
            primary: self.primary,
            pids,
        })
    }

    fn reserved_by_other<'a>(
        &self,
        extra: &ExtraDisplay<'a>,
        actor: DisplayActor<'_>,
    ) -> Option<Reservation<'a>> {
        extra.reservation.filter(|reservation| {
            reservation.until_epoch > self.now_epoch && !actor.owns(reservation.owner)
        })
    }

    fn apps_on(&self, slot: u32) -> impl Iterator<Item = &DisplayApp<'_>> {
        self.apps.iter().filter(move |app| {
            app.live && app.mode == BackendMode::Display && app.slot.unwrap_or(self.primary) == slot
        })
    }
}
