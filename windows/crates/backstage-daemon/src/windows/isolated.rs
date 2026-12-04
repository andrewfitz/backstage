//! Routes daemon requests to its authenticated, viewer-owned child stage.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Mutex, MutexGuard, TryLockError},
    thread,
    time::{Duration, Instant},
};

use backstage_backend::{
    AppTarget, Audio, Availability, Backend, BackendError, BackendMode, BackendResult,
    Cancellation, CommandRequest, Containment, LaunchCommit, LaunchOutcome, LaunchProfile,
    LaunchRequest, LaunchTier, RequestedMode, Strictness,
};
use backstage_core::args::Args;
use backstage_ipc::{StageParent, StageQueryReply};
use backstage_launch::ProcessIdentity;
use backstage_stage::Request;
use serde_json::Value;

use crate::{error, lock_error};

const OPERATION_BUDGET: Duration = Duration::from_secs(20);
const INVENTORY_PERIOD: Duration = Duration::from_secs(1);
const INVENTORY_BUDGET: Duration = Duration::from_secs(2);
const UNAVAILABLE: &str = "verified isolated stage is unavailable";

pub(super) struct IsolatedBackend {
    stage: Mutex<Option<StageParent>>,
    peer_is_current: Box<dyn Fn() -> bool + Send + Sync>,
    owned_window_capture: bool,
    inventory: Mutex<Inventory>,
}

#[derive(Default)]
struct Inventory {
    owners: BTreeMap<(u32, u64), String>,
    checked: Option<Instant>,
}

impl IsolatedBackend {
    pub(super) fn new(stage: StageParent) -> Self {
        Self {
            peer_is_current: Box::new(stage.peer_check()),
            owned_window_capture: stage.owned_window_capture_qualified(),
            stage: Mutex::new(Some(stage)),
            inventory: Mutex::default(),
        }
    }

    fn stage(
        &self,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<MutexGuard<'_, Option<StageParent>>> {
        loop {
            cancellation.check()?;
            match self.stage.try_lock() {
                Ok(stage) => return Ok(stage),
                Err(TryLockError::Poisoned(failure)) => return Err(lock_error(failure)),
                Err(TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(20)),
            }
        }
    }

    fn exchange(
        stage: &mut Option<StageParent>,
        request: &Request,
        budget: Duration,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value> {
        cancellation.check()?;
        let peer = stage.as_ref().ok_or_else(unavailable)?;
        let deadline = Instant::now()
            .checked_add(budget)
            .ok_or_else(|| BackendError::new("invalid isolated operation timeout"))?;
        let sent = peer.send(request);
        if let Err(failure) = &sent
            && failure.kind() == std::io::ErrorKind::InvalidData
            && failure.raw_os_error().is_none()
        {
            // The shared frame encoder rejects oversize requests before it
            // writes a byte. The current exchange boundary is still valid.
            return Err(error(failure));
        }
        let reply = sent.and_then(|()| {
            if matches!(request, Request::Query { .. }) {
                peer.receive_query(
                    deadline,
                    || cancellation.is_cancelled(),
                    &Request::CancelQuery {},
                )
            } else {
                // Effectful operations need their receipt even if the caller
                // cancels so the daemon can compensate a completed launch.
                peer.receive(budget).map(StageQueryReply::Complete)
            }
        });
        match reply {
            Ok(StageQueryReply::Complete(response)) => response,
            Ok(StageQueryReply::Cancelled) => Err(BackendError::new("command cancelled")),
            Ok(StageQueryReply::TimedOut) => Err(BackendError::new("isolated query timed out")),
            Err(failure) => {
                // A partial write or a late reply's boundary is ambiguous.
                // Closing this connection also revokes the stage's job custody.
                stage.take();
                Err(BackendError::new(format!("{UNAVAILABLE}: {failure}")).needs("isolated"))
            }
        }
    }
}

impl Backend for IsolatedBackend {
    fn mode(&self) -> BackendMode {
        BackendMode::Isolated
    }

    fn health(&self) -> Availability {
        if (self.peer_is_current)() {
            Availability::ready()
        } else {
            Availability::unavailable(UNAVAILABLE)
        }
    }

    fn assess_launch(&self, request: &LaunchRequest) -> BackendResult<LaunchProfile> {
        if !self.health().available {
            return Err(unavailable());
        }
        if !agent(&request.context.session) {
            return Err(BackendError::new(
                "isolated launch requires an agent session",
            ));
        }
        if request.mode == RequestedMode::Display || request.display.is_some() {
            return Err(
                BackendError::new("display placement requires display mode").needs("display")
            );
        }
        if request.strictness != Strictness::BestEffort {
            return Err(
                BackendError::new("required containment is unavailable").needs("containment")
            );
        }
        if request.inaudible {
            return Err(BackendError::new("inaudible launch is unavailable").needs("inaudible"));
        }
        if request.measure_audio {
            return Err(BackendError::new("audio measurement is unavailable").needs("audio"));
        }
        Ok(LaunchProfile {
            tier: LaunchTier::Isolated,
            containment: Containment::BestEffort,
            audio: Audio::Unsupported,
            audio_measurement: false,
            requires_real_input: false,
        })
    }

    fn launch(
        &self,
        request: &LaunchRequest,
        _profile: &LaunchProfile,
        cancellation: &dyn Cancellation,
        _commit: LaunchCommit,
    ) -> BackendResult<LaunchOutcome> {
        self.assess_launch(request)?;
        let mut stage = self.stage(cancellation)?;
        let value = Self::exchange(
            &mut stage,
            &Request::Launch {
                request: Box::new(request.clone()),
            },
            OPERATION_BUDGET,
            cancellation,
        )?;
        let outcome: LaunchOutcome = serde_json::from_value(value)
            .inspect_err(|_| {
                stage.take();
            })
            .map_err(error)?;
        self.inventory.lock().map_err(lock_error)?.owners.insert(
            (outcome.app.pid, outcome.app.birth),
            request.context.session.clone(),
        );
        Ok(outcome)
    }

    fn execute(
        &self,
        request: &CommandRequest,
        cancellation: &dyn Cancellation,
    ) -> BackendResult<Value> {
        let owner = &request.context.session;
        let [target] = request.targets.as_slice() else {
            return Err(BackendError::new(
                "isolated operations require one managed app",
            ));
        };
        if !agent(owner)
            || target.user_owned
            || target.display.is_some()
            || request.display.is_some()
        {
            return Err(BackendError::new(
                "isolated operations require one agent-owned child app",
            ));
        }
        let args = Args::parse(&request.argv).map_err(error)?;
        let app = ProcessIdentity {
            pid: target.pid,
            created_at: target.birth,
        };
        let owner = owner.clone();
        let mut budget = OPERATION_BUDGET;
        let command = match request.command.as_str() {
            "windows" => Request::Windows { owner, app },
            "quit" => Request::Quit {
                owner,
                app,
                force: args.has("force"),
            },
            "tree" | "find" | "wait" if !args.has("sound") => {
                if request.command == "wait" {
                    let timeout =
                        Duration::try_from_secs_f64(args.double("timeout").unwrap_or(10.0))
                            .ok()
                            .and_then(|wait| wait.checked_add(OPERATION_BUDGET))
                            .filter(|&wait| Instant::now().checked_add(wait).is_some())
                            .ok_or_else(|| BackendError::new("invalid --timeout"))?;
                    budget = timeout;
                }
                Request::Query {
                    owner,
                    app,
                    argv: request.argv.clone(),
                }
            }
            "screenshot" if self.owned_window_capture && !args.has("full") => Request::Screenshot {
                owner,
                app,
                cwd: request.context.cwd.clone(),
                argv: request.argv.clone(),
            },
            "screenshot" => {
                return Err(BackendError::new(
                    "isolated capture requires qualified owned-window capture",
                )
                .needs("capture"));
            }
            _ => {
                return Err(BackendError::new(
                    "this operation is unavailable in isolated mode",
                ));
            }
        };
        let mut stage = self.stage(cancellation)?;
        let result = Self::exchange(&mut stage, &command, budget, cancellation)?;
        if request.command != "quit" {
            cancellation.check()?;
        }
        Ok(result)
    }

    fn is_live(&self, target: &AppTarget) -> bool {
        self.health().available
            && self
                .inventory
                .lock()
                .is_ok_and(|inventory| inventory.owners.contains_key(&(target.pid, target.birth)))
    }

    fn maintain(&self) -> BackendResult<()> {
        let mut stage = match self.stage.try_lock() {
            Ok(stage) => stage,
            Err(TryLockError::WouldBlock) => return Ok(()),
            Err(TryLockError::Poisoned(failure)) => return Err(lock_error(failure)),
        };
        if !(self.peer_is_current)() {
            stage.take();
            return Ok(());
        }
        let owners: BTreeSet<_> = {
            let mut inventory = self.inventory.lock().map_err(lock_error)?;
            if inventory
                .checked
                .is_some_and(|last| last.elapsed() < INVENTORY_PERIOD)
            {
                return Ok(());
            }
            inventory.checked = Some(Instant::now());
            inventory.owners.values().cloned().collect()
        };
        for owner in owners {
            let reply = Self::exchange(
                &mut stage,
                &Request::List {
                    owner: owner.clone(),
                },
                INVENTORY_BUDGET,
                &|| false,
            )?;
            let live: Vec<AppTarget> =
                serde_json::from_value(reply["apps"].clone()).map_err(error)?;
            let identities: BTreeSet<_> =
                live.into_iter().map(|app| (app.pid, app.birth)).collect();
            self.inventory
                .lock()
                .map_err(lock_error)?
                .owners
                .retain(|id, tracked_owner| *tracked_owner != owner || identities.contains(id));
        }
        Ok(())
    }

    fn shutdown(&self) -> BackendResult<()> {
        let mut stage = self.stage(&|| false)?;
        if !(self.peer_is_current)() {
            stage.take();
            return Ok(());
        }
        Self::exchange(&mut stage, &Request::Shutdown {}, OPERATION_BUDGET, &|| {
            false
        })?;
        stage.take();
        Ok(())
    }
}

fn agent(owner: &str) -> bool {
    !owner.is_empty() && owner != "user"
}

fn unavailable() -> BackendError {
    BackendError::new(UNAVAILABLE).needs("isolated")
}
