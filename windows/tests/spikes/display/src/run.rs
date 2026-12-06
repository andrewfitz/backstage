use crate::device::{Device, DevicePin, GuestPin, Handle, Lease, Plug, Session, SlotState};
use crate::topology::Snapshot;
use crate::windows_topology::{Config, place_smallest_edge, scale, window_dpi};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::env;
use std::io::{self, BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateMutexW, ReleaseMutex, WaitForSingleObject,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::core::w;

const DRIVER_LINGER: u32 = 15;
const EXPIRY_LINGER: u32 = 3;
const DISPLAY_WAIT: Duration = Duration::from_secs(10);

#[cfg(feature = "e1-frames")]
fn read_q35_console_proof(proof: &str) -> Result<crate::topology::Q35ConsoleProof> {
    ensure!(
        cfg!(target_arch = "x86_64"),
        "Q35 E1 proof requires native x64"
    );
    let proof = std::path::Path::new(proof);
    ensure!(
        proof.is_absolute() && proof.metadata()?.len() <= 4096,
        "Invalid Q35 proof path or length"
    );
    let bytes = std::fs::read(proof)?;
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
    serde_json::from_slice(bytes).context("Read the Q35 console proof")
}

pub(crate) fn emit(event: &str, data: Value) -> Result<()> {
    let elapsed_ms = unsafe { GetTickCount64() };
    let mut output = io::stdout().lock();
    writeln!(
        output,
        "{}",
        json!({"event":event, "ms":elapsed_ms, "data":data})
    )?;
    output.flush()?;
    Ok(())
}

pub(crate) struct ExperimentLock {
    handle: Handle,
}

impl ExperimentLock {
    fn acquire() -> Result<Self> {
        Self::named(w!("Local\\BackstageDisplayProbeE2"))
    }

    #[cfg(feature = "e3-probe")]
    pub(crate) fn topology_write() -> Result<Self> {
        Self::named(w!(
            r"Local\BackstageDisplay-75af3b33-656e-4d8b-b70a-2b58b93ebb38"
        ))
    }

    fn named(name: windows::core::PCWSTR) -> Result<Self> {
        let handle = Handle(unsafe { CreateMutexW(None, false, name)? });
        let status = unsafe { WaitForSingleObject(handle.0, 0) };
        ensure!(
            status == WAIT_OBJECT_0 || status == WAIT_ABANDONED,
            "Another E2 experiment holds the console lock, or the lock could not be read"
        );
        Ok(Self { handle })
    }
}

impl Drop for ExperimentLock {
    fn drop(&mut self) {
        let _ = unsafe { ReleaseMutex(self.handle.0) };
    }
}

fn snapshot() -> Result<Snapshot> {
    Config::active()?.snapshot()
}

fn poll<T>(duration: Duration, mut check: impl FnMut() -> Result<Option<T>>) -> Result<Option<T>> {
    let start = Instant::now();
    loop {
        if let Some(value) = check()? {
            return Ok(Some(value));
        }
        if start.elapsed() >= duration {
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(125));
    }
}

fn check_plugged(state: SlotState, plug: Plug, session: u32) -> Result<()> {
    ensure!(
        state.state == 1
            && state.owned_by_caller == 1
            && state.owner_session_id == session
            && (state.width, state.height, state.scale_percent)
                == (plug.width, plug.height, plug.scale_percent),
        "GET_STATE did not report the expected owned display"
    );
    Ok(())
}

fn all_free(device: &Device) -> Result<bool> {
    Ok(device.state()?.slots.iter().all(|slot| slot.state == 0))
}

#[derive(Deserialize, Serialize)]
struct OwnerArgs {
    guest: GuestPin,
    pin: DevicePin,
    plug: Plug,
    baseline: Snapshot,
    saved_baseline: Snapshot,
}

fn check_baseline(baseline: &Snapshot, pin: &DevicePin) -> Result<()> {
    ensure!(
        !baseline.paths.is_empty()
            && baseline.originals(&pin.instance).len() == baseline.paths.len()
            && baseline
                .paths
                .iter()
                .all(|path| !path.monitor_path.is_empty()),
        "E2 needs identifiable original console monitors and no active Backstage targets"
    );
    Ok(())
}

fn require_console_driver(device: &Device) -> Result<u32> {
    let session = Session::read()?;
    session.require_console()?;
    ensure!(
        device.state()?.active_console_session_id == session.console,
        "Driver and Windows console sessions disagree"
    );
    Ok(session.console)
}

fn owner_worker() -> Result<()> {
    let mut input = io::stdin().lock();
    let mut line = String::new();
    input.read_line(&mut line)?;
    let args: OwnerArgs = serde_json::from_str(&line).context("Read owner configuration")?;
    args.guest.verify()?;
    let session = Session::read()?;
    session.require_console()?;
    args.plug.check()?;
    let device = Device::open(&args.pin, true)?;
    check_baseline(&args.baseline, &args.pin)?;
    let console = require_console_driver(&device)?;
    ensure!(
        all_free(&device)?
            && snapshot()? == args.baseline
            && Config::saved()?.snapshot()? == args.saved_baseline,
        "Slot or topology changed before PLUG"
    );
    let lease = device.plug(args.plug)?;
    device.linger(args.plug, 0)?;
    check_plugged(device.state()?.at(args.plug), args.plug, console)?;
    {
        let mut output = io::stdout().lock();
        serde_json::to_writer(&mut output, &lease)?;
        writeln!(output)?;
        output.flush()?;
    }
    line.clear();
    input.read_line(&mut line)?;
    if line.trim_end() == "linger" {
        require_console_driver(&device)?;
        device.linger(args.plug, DRIVER_LINGER)?;
        check_plugged(device.state()?.at(args.plug), args.plug, console)?;
        // The owner's process exits and its handle closes before replacement.
        return Ok(());
    }
    device.unplug(args.plug)?;
    ensure!(
        device.state()?.at(args.plug).state == 0,
        "Owner cleanup did not free its slot"
    );
    Ok(())
}

struct Owner {
    child: Child,
    input: Option<ChildStdin>,
}

impl Owner {
    fn start(args: &OwnerArgs) -> Result<(Self, Lease)> {
        let mut child = Command::new(env::current_exe()?)
            .arg("owner-worker")
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("Start the initial unelevated owner process")?;
        let input = child.stdin.take();
        let output = child.stdout.take();
        let mut owner = Self { child, input };
        let input = owner
            .input
            .as_mut()
            .context("Open the owner command pipe")?;
        serde_json::to_writer(&mut *input, args)?;
        writeln!(input)?;
        input.flush()?;
        let output = output.context("Open the owner's private reply pipe")?;
        let (sender, receiver) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut line = String::new();
            let reply = BufReader::new(output)
                .read_line(&mut line)
                .context("Read the owner's reply")
                .and_then(|_| {
                    serde_json::from_str(&line)
                        .map_err(|_| anyhow::anyhow!("Owner did not supply a complete lease"))
                });
            let _ = sender.send(reply);
        });
        let lease = receiver
            .recv_timeout(DISPLAY_WAIT)
            .context("Wait for the owner process")??;
        Ok((owner, lease))
    }

    fn close_with_linger(&mut self) -> Result<u32> {
        let mut input = self
            .input
            .take()
            .context("Owner control pipe is already closed")?;
        writeln!(input, "linger")?;
        input.flush()?;
        drop(input);
        let status = poll(DISPLAY_WAIT, || Ok(self.child.try_wait()?))
            .context("Wait for owner exit")?
            .context("Owner process did not exit")?;
        ensure!(status.success(), "Owner process failed with {status}");
        Ok(self.child.id())
    }

    fn unplug_and_join(mut self) -> Result<()> {
        // EOF tells the existing owner worker to unplug with zero linger.
        drop(self.input.take());
        let status = poll(DISPLAY_WAIT, || Ok(self.child.try_wait()?))?
            .context("The scale trial owner did not exit after unplug")?;
        ensure!(
            status.success(),
            "The scale trial owner failed with {status}"
        );
        Ok(())
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        drop(self.input.take());
        if !matches!(
            poll(Duration::from_secs(3), || Ok(self.child.try_wait()?)),
            Ok(Some(_))
        ) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn wait_for_originals(device: &Device, args: &OwnerArgs) -> Result<()> {
    let mut last = None;
    let mut last_saved = None;
    let mut last_difference = None;
    let restored = poll(Duration::from_secs(u64::from(DRIVER_LINGER) + 8), || {
        let current = snapshot()?;
        let saved = Config::saved()?.snapshot()?;
        let difference = current
            .check_restored(&saved, &args.baseline, &args.saved_baseline)
            .err();
        let matches = difference.is_none() && all_free(device)?;
        last = Some(current);
        last_saved = Some(saved);
        last_difference = difference;
        Ok(matches.then_some(()))
    });
    emit(
        "cleanup",
        json!({"snapshot":last, "savedSnapshot":last_saved, "driver":device.state()?}),
    )?;
    if restored?.is_some() {
        return Ok(());
    }
    Err(last_difference.unwrap_or_else(|| anyhow::anyhow!("Free driver state did not return")))
}

fn observe_default(args: &OwnerArgs) -> Result<Snapshot> {
    let mut previous = None;
    let active = poll(DISPLAY_WAIT, || {
        let current = snapshot()?;
        let has_hidden = current.originals(&args.pin.instance).len() < current.paths.len();
        let stable = has_hidden && previous.as_ref() == Some(&current);
        previous = Some(current.clone());
        Ok(stable.then_some(current))
    })?;
    let observed = match active {
        Some(active) => active,
        None => previous.context("No CCD observation")?,
    };
    let layout = observed.layout_target(&args.pin.instance);
    emit(
        "default-topology",
        json!({
            "snapshot": observed,
            "connectedHidden": Config::available_hidden(&args.pin.instance)?,
            "safeExtension": layout.is_ok(),
            "classification": layout.err().map(|error| error.to_string()),
        }),
    )?;
    Ok(observed)
}

struct ObservedPlacement {
    active: Snapshot,
    persisted: bool,
}

fn observe_layout(args: &OwnerArgs, observed: &Snapshot) -> Result<Option<ObservedPlacement>> {
    let instance = &args.pin.instance;
    let hidden = match observed.layout_target(instance) {
        Ok(path) => path,
        Err(_) => return Ok(None),
    };
    observed.check_originals(&args.baseline, instance)?;
    ensure!(
        !hidden.monitor_path.is_empty(),
        "The hidden monitor has no persistent device path"
    );
    ensure!(
        (hidden.bounds.width, hidden.bounds.height) == (args.plug.width, args.plug.height),
        "Windows picked a different source size"
    );
    let default_scale = scale(hidden)?;
    let dpi = window_dpi(hidden);
    emit(
        "default-scale",
        json!({
            "requested":args.plug.scale_percent,
            "actual":default_scale,
            "effectiveDpi":dpi.as_ref().ok(),
            "dpiError":dpi.as_ref().err().map(|error| format!("{error:#}")),
        }),
    )?;
    let placement = place_smallest_edge(observed, &args.saved_baseline, instance)?;
    let wait_placed = poll(DISPLAY_WAIT, || {
        let current = snapshot()?;
        current.check_originals(&args.baseline, instance)?;
        Ok(current
            .layout_target(instance)
            .is_ok_and(|path| {
                path.monitor_path == hidden.monitor_path
                    && (path.bounds.x, path.bounds.y) == placement.position
                    && (path.bounds.width, path.bounds.height)
                        == (hidden.bounds.width, hidden.bounds.height)
                    && path.mode == hidden.mode
            })
            .then_some(current))
    })?
    .context("The hidden target did not take the validated placement")?;
    let saved = Config::saved()?.snapshot()?;
    if placement.persisted {
        saved.check_originals(&args.saved_baseline, instance)?;
        let saved_hidden = saved.layout_target(instance)?;
        ensure!(
            saved_hidden.monitor_path == hidden.monitor_path
                && (saved_hidden.bounds.x, saved_hidden.bounds.y) == placement.position,
            "CCD database did not save the hidden display position"
        );
    } else {
        ensure!(
            saved == placement.saved_before_write,
            "Temporary placement changed the saved CCD topology"
        );
    }
    emit(
        if placement.persisted {
            "saved-layout"
        } else {
            "temporary-layout"
        },
        json!({
            "edgePixels":placement.shared,
            "persisted":placement.persisted,
            "active":wait_placed,
            "saved":saved,
        }),
    )?;
    Ok(Some(ObservedPlacement {
        active: wait_placed,
        persisted: placement.persisted,
    }))
}

fn exercise(inspector: &Device, args: &OwnerArgs) -> Result<()> {
    let (mut owner, original_lease) = Owner::start(args)?;
    let state = inspector.state()?.at(args.plug);
    ensure!(
        state.state == 1 && state.owned_by_caller == 0,
        "The inspector is not a separate, read-only handle"
    );
    emit("plug", json!({"ownerPid":owner.child.id(), "driver":state}))?;
    let observed = observe_default(args)?;
    observed.check_originals(&args.baseline, &args.pin.instance)?;
    ensure!(
        observed.paths.len() == args.baseline.paths.len()
            || observed.layout_target(&args.pin.instance).is_ok(),
        "The default topology did not create a dedicated extended display"
    );
    let layout = observe_layout(args, &observed)?;
    let owner_pid = owner.close_with_linger()?;
    let lingering = inspector.state()?.at(args.plug);
    ensure!(
        lingering.state == 2
            && lingering.owned_by_caller == 0
            && (1..=DRIVER_LINGER * 1000).contains(&lingering.linger_remaining_ms),
        "Closing the original owner did not leave a claimable lingering slot"
    );
    emit(
        "linger",
        json!({"closedOwnerPid":owner_pid, "ownerExit":0, "driver":lingering}),
    )?;

    args.guest.verify()?;
    let replacement = Device::open(&args.pin, true)?;
    let console = require_console_driver(&replacement)?;
    let _replacement_lease = replacement.claim(args.plug, &original_lease)?;
    replacement.linger(args.plug, 0)?;
    let claimed = replacement.state()?.at(args.plug);
    check_plugged(claimed, args.plug, console)?;
    emit(
        "claimed",
        json!({"replacementPid":std::process::id(), "driver":claimed}),
    )?;
    if let Some(placed) = &layout {
        ensure!(
            snapshot()? == placed.active,
            "Claim changed the active monitor layout"
        );
    }
    replacement.unplug(args.plug)?;
    ensure!(
        replacement.state()?.at(args.plug).state == 0,
        "UNPLUG did not release the claimed slot"
    );
    emit(
        "unplug",
        json!({"driver":replacement.state()?.at(args.plug)}),
    )?;
    wait_for_originals(inspector, args)?;
    drop(replacement);

    let expiration_owner = Device::open(&args.pin, true)?;
    require_console_driver(&expiration_owner)?;
    ensure!(
        snapshot()? == args.baseline
            && Config::saved()?.snapshot()? == args.saved_baseline
            && all_free(inspector)?,
        "Slot or topology changed before replug"
    );
    let _lease = expiration_owner.plug(args.plug)?;
    expiration_owner.linger(args.plug, 0)?;
    let replugged = observe_default(args)?;
    replugged.check_originals(&args.baseline, &args.pin.instance)?;
    ensure!(
        replugged.paths.len() == args.baseline.paths.len()
            || replugged.layout_target(&args.pin.instance).is_ok(),
        "The replug topology did not create a dedicated extended display"
    );
    let persisted = layout.as_ref().filter(|placed| placed.persisted);
    if let Some(placed) = persisted {
        let hidden = replugged.layout_target(&args.pin.instance)?;
        let original = placed.active.layout_target(&args.pin.instance)?;
        ensure!(
            hidden.monitor_path == original.monitor_path && hidden.bounds == original.bounds,
            "Windows did not restore the saved hidden display after replug"
        );
    }
    emit(
        "replugged",
        json!({"snapshot":replugged, "restoredSavedPlacement":persisted.is_some()}),
    )?;
    expiration_owner.linger(args.plug, EXPIRY_LINGER)?;
    drop(expiration_owner);
    let pending = inspector.state()?.at(args.plug);
    ensure!(
        pending.state == 2
            && pending.owned_by_caller == 0
            && (1..=EXPIRY_LINGER * 1000).contains(&pending.linger_remaining_ms),
        "A closed unclaimed slot did not enter the expected expiry window"
    );
    poll(Duration::from_secs(u64::from(EXPIRY_LINGER) + 4), || {
        Ok((inspector.state()?.at(args.plug).state == 0).then_some(()))
    })?
    .context("Unclaimed slot did not expire")?;
    emit(
        "expired",
        json!({"pending":pending, "driver":inspector.state()?.at(args.plug)}),
    )?;
    Ok(())
}

fn pin(args: &[String]) -> DevicePin {
    DevicePin {
        path: args[0].clone(),
        instance: args[1].clone(),
        class: args[2].clone(),
    }
}

fn inspect(pin: &DevicePin) -> Result<()> {
    let session = Session::read()?;
    let (display, driver) = (
        snapshot(),
        Device::open(pin, false)
            .and_then(|device| Ok(json!({"version":device.version, "state":device.state()?}))),
    );
    let display = match display {
        Ok(value) => json!({"ok":true, "snapshot":value}),
        Err(error) => json!({"ok":false, "error":format!("{error:#}")}),
    };
    let driver = match driver {
        Ok(value) => json!({"ok":true, "protocol":value}),
        Err(error) => json!({"ok":false, "error":format!("{error:#}")}),
    };
    emit(
        "observe",
        json!({"session":session, "display":display, "driver":driver, "device":pin}),
    )
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
struct MonitorScale {
    dpi: u32,
    shell_percent: i32,
}

fn monitor_scale(path: &crate::topology::Path) -> Result<MonitorScale> {
    Ok(MonitorScale {
        dpi: window_dpi(path)?,
        shell_percent: scale(path)?,
    })
}

fn check_observed_owner(device: &Device, plug: Plug) -> Result<()> {
    let session = Session::read()?;
    session.require_console()?;
    let state = device.state()?;
    let owner = state.at(plug);
    ensure!(
        state.active_console_session_id == session.console
            && state.slots.iter().filter(|slot| slot.state != 0).count() == 1
            && owner.state == 1
            && owner.owned_by_caller == 0
            && owner.owner_session_id == session.console
            && (owner.width, owner.height, owner.scale_percent)
                == (plug.width, plug.height, plug.scale_percent),
        "A single 1080p Backstage lease requested at 200% must remain owned by the console"
    );
    Ok(())
}

fn require_scale_device(pin: &DevicePin) -> Result<()> {
    use crate::device::parse_guid;

    ensure!(
        pin.instance
            .eq_ignore_ascii_case(backstage_driver_setup::INSTANCE_ID)
            && parse_guid(&pin.class)? == parse_guid("75af3b33-656e-4d8b-b70a-2b58b93ebb38")?,
        "Expected the exact Backstage trial device and interface"
    );
    Ok(())
}

fn observe_scale(guest: &GuestPin, pin: &DevicePin, slot: u32, seconds: u64) -> Result<()> {
    ensure!(
        (30..=600).contains(&seconds),
        "Use a 30 to 600 second observation window"
    );
    require_scale_device(pin)?;
    let plug = Plug {
        slot,
        width: 1920,
        height: 1080,
        scale_percent: 200,
    };
    plug.check()?;
    guest.verify()?;
    Session::read()?.require_console()?;
    let device = Device::open(pin, false)?;
    check_observed_owner(&device, plug)?;

    let config = Config::active()?;
    let active = config.snapshot()?;
    let saved = Config::saved()?.snapshot()?;
    let targets = config.target_inventory(&pin.instance)?;
    let hidden = active.layout_target(&pin.instance)?;
    let originals = active.originals(&pin.instance);
    ensure!(
        originals.len() == 1
            && (hidden.bounds.x, hidden.bounds.y) != (0, 0)
            && (hidden.bounds.width, hidden.bounds.height) == (plug.width, plug.height)
            && targets.len() == 1
            && targets[0]["edidIdsValid"] == true
            && matches!(
                targets[0]["edidManufactureId"].as_u64(),
                Some(0x0d24 | 0x240d)
            )
            && targets[0]["edidProductCodeId"].as_u64() == Some(0xb500 + u64::from(slot))
            && targets[0]["targetAvailable"] == true
            && targets[0]["monitorPath"] == hidden.monitor_path,
        "Cannot prove the exact Backstage display and its distinct original monitor"
    );
    let original = originals[0];
    let original_scale = monitor_scale(original)?;
    let baseline = monitor_scale(hidden)?;
    let sample = || -> Result<MonitorScale> {
        check_observed_owner(&device, plug)?;
        ensure!(
            monitor_scale(original)? == original_scale,
            "Original monitor scale changed"
        );
        let measured = monitor_scale(hidden)?;
        ensure!(
            snapshot()? == active && Config::saved()?.snapshot()? == saved,
            "Active or saved CCD topology changed during the scale observation"
        );
        check_observed_owner(&device, plug)?;
        Ok(measured)
    };
    ensure!(
        sample()? == baseline,
        "Backstage pre-selection scale changed during readback"
    );
    emit(
        "scale-before",
        json!({
            "slot":slot,"target":hidden.target,"monitorPath":hidden.monitor_path,
            "bounds":hidden.bounds,"scale":baseline,"originalScale":original_scale,
        }),
    )?;
    ensure!(
        baseline.dpi == 144,
        "Expected the 144 DPI R8 default before selecting a scale"
    );

    let started = Instant::now();
    let limit = Duration::from_secs(seconds);
    let mut previous = None;
    let selected = poll(limit, || {
        let current = sample()?;
        let established = current.dpi == 192 && previous == Some(current);
        previous = Some(current);
        Ok(established.then_some(current))
    })?
    .context("The leased monitor did not reach 192 DPI")?;
    emit(
        "scale-192-observed",
        json!({"slot":slot,"target":hidden.target,"scale":selected}),
    )?;

    previous = None;
    poll(limit.saturating_sub(started.elapsed()), || {
        let current = sample()?;
        let restored = current == baseline && previous == Some(current);
        previous = Some(current);
        Ok(restored.then_some(()))
    })?
    .context("The leased monitor did not return to its original scale")?;
    emit(
        "scale-restored",
        json!({
            "slot":slot,"target":hidden.target,"scale":baseline,"originalScale":original_scale,
            "activeTopologyUnchanged":true,"savedTopologyUnchanged":true,
        }),
    )
}

fn scale_settings_trial(guest: &GuestPin, pin: &DevicePin, seconds: u64) -> Result<()> {
    ensure!(
        (30..=600).contains(&seconds),
        "Use a 30 to 600 second observation window"
    );
    require_scale_device(pin)?;
    guest.verify()?;
    Session::read()?.require_console()?;
    let _lock = ExperimentLock::acquire()?;
    let inspector = Device::open(pin, false)?;
    require_console_driver(&inspector)?;
    ensure!(
        all_free(&inspector)?,
        "The scale trial needs all Backstage slots free"
    );
    let baseline = snapshot()?;
    check_baseline(&baseline, pin)?;
    let args = OwnerArgs {
        guest: guest.clone(),
        pin: pin.clone(),
        plug: Plug {
            slot: 7,
            width: 1920,
            height: 1080,
            scale_percent: 200,
        },
        baseline,
        saved_baseline: Config::saved()?.snapshot()?,
    };
    let trial = (|| -> Result<()> {
        let (owner, _lease) = Owner::start(&args)?;
        let observation = (|| -> Result<()> {
            let observed = observe_default(&args)?;
            observed.check_originals(&args.baseline, &pin.instance)?;
            Config::saved()?
                .snapshot()?
                .check_originals(&args.saved_baseline, &pin.instance)?;
            observe_scale(guest, pin, args.plug.slot, seconds)
        })();
        match (observation, owner.unplug_and_join()) {
            (Err(observation), Err(release)) => {
                bail!("{observation:#}; owner release failed: {release:#}")
            }
            (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
            (Ok(()), Ok(())) => Ok(()),
        }
    })();
    match (trial, wait_for_originals(&inspector, &args)) {
        (Err(trial), Err(restore)) => bail!("{trial:#}; cleanup verification failed: {restore:#}"),
        (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
        (Ok(()), Ok(())) => emit("complete", json!({"ok":true})),
    }
}

pub fn execute() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.as_slice() {
        [mode, name, guid, mac, directory, package]
            if matches!(mode.as_str(), "node-create" | "node-remove") =>
        {
            let guest = GuestPin {
                name: name.clone(),
                machine_guid: guid.clone(),
                mac: mac.clone(),
            };
            return crate::root_node::exercise(mode, &guest, directory.as_ref(), package);
        }
        [mode, name, guid, mac, directory] if mode == "node-preflight" => {
            let guest = GuestPin {
                name: name.clone(),
                machine_guid: guid.clone(),
                mac: mac.clone(),
            };
            return emit(
                "node-preflight",
                crate::root_node::preflight(&guest, directory.as_ref())?,
            );
        }
        _ => {}
    }

    // The elevated PnP operations can run in an SSH session without a desktop.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
        .context("Set the display probe's per-monitor V2 DPI context")?;
    match args.as_slice() {
        [mode] if mode == "owner-worker" => owner_worker(),
        [mode, name, guid, mac] if mode == "console-topology" => {
            let guest = GuestPin {
                name: name.clone(),
                machine_guid: guid.clone(),
                mac: mac.clone(),
            };
            guest.verify()?;
            Session::read()?.require_console()?;
            let _lock = ExperimentLock::acquire()?;
            let active = snapshot()?;
            let saved = Config::saved()?.snapshot()?;
            ensure!(
                !active.paths.is_empty() && !saved.paths.is_empty(),
                "Console topology evidence requires active and saved paths"
            );
            ensure!(
                snapshot()? == active && Config::saved()?.snapshot()? == saved,
                "Console topology changed while collecting evidence"
            );
            Session::read()?.require_console()?;
            emit("console-topology", json!({"active":active,"saved":saved}))
        }
        [mode, name, guid, mac] if mode == "discover" => {
            let guest = GuestPin {
                name: name.clone(),
                machine_guid: guid.clone(),
                mac: mac.clone(),
            };
            guest.verify()?;
            Session::read()?.require_console()?;
            let device = backstage_display::DriverDevice::probe(None)?;
            emit(
                "interface",
                json!({
                    "devicePath": device.identity().interface_path(),
                    "instanceId": device.identity().instance_id(),
                    "interfaceGuid": "{75af3b33-656e-4d8b-b70a-2b58b93ebb38}"
                }),
            )
        }
        [mode, device @ ..] if mode == "inspect" && device.len() == 3 => inspect(&pin(device)),
        #[cfg(feature = "e1-frames")]
        [
            mode,
            name,
            guid,
            mac,
            path,
            instance,
            class,
            home,
            script,
            capture,
            first,
            second,
            mailbox,
            extra @ ..,
        ] if mode == "e1-firstparty" || mode == "e1-firstparty-q35" => {
            let (q35, extra) = if mode == "e1-firstparty-q35" {
                let [proof] = extra else {
                    bail!("Expected the independently pinned Q35 proof file");
                };
                (Some(read_q35_console_proof(proof)?), &[][..])
            } else {
                (None, extra)
            };
            #[cfg(feature = "e1-doctor")]
            if extra.len() == 2 {
                emit("e1-doctor-lifecycle", json!({"state":"not-started"}))?;
            }
            ensure!(
                instance.eq_ignore_ascii_case(backstage_driver_setup::INSTANCE_ID),
                "E1 requires the exact Backstage trial devnode"
            );
            let guest = GuestPin {
                name: name.clone(),
                machine_guid: guid.clone(),
                mac: mac.clone(),
            };
            guest.verify()?;
            Session::read()?.require_console()?;
            let _lock = ExperimentLock::acquire()?;
            let device = DevicePin {
                path: path.clone(),
                instance: instance.clone(),
                class: class.clone(),
            };
            let capture = crate::e1_frames::Capture {
                script: script.as_ref(),
                directory: capture.as_ref(),
                mailbox: mailbox.as_ref(),
                triggers: [first.parse()?, second.parse()?],
                q35: q35.is_some(),
                #[cfg(feature = "e1-doctor")]
                doctor: match extra {
                    [] => None,
                    [cli, tray] => Some(crate::e1_doctor::Binaries {
                        cli: cli.as_ref(),
                        tray: tray.as_ref(),
                    }),
                    _ => {
                        bail!("Expected the exact CLI and tray paths for the E1 doctor rendezvous")
                    }
                },
            };
            #[cfg(not(feature = "e1-doctor"))]
            ensure!(extra.is_empty(), "The E1 doctor feature is not compiled in");
            crate::production::e1_firstparty(&guest, &device, home.as_ref(), &capture, q35.as_ref())
        }
        #[cfg(feature = "e1-frames")]
        [mode, name, guid, mac, path, instance, class, home, proof]
            if mode == "e1-q35-default-lease" =>
        {
            ensure!(
                instance.eq_ignore_ascii_case(backstage_driver_setup::INSTANCE_ID),
                "E1 requires the exact Backstage trial devnode"
            );
            let proof = read_q35_console_proof(proof)?;
            let _lock = ExperimentLock::acquire()?;
            let guest = GuestPin {
                name: name.clone(),
                machine_guid: guid.clone(),
                mac: mac.clone(),
            };
            let device = DevicePin {
                path: path.clone(),
                instance: instance.clone(),
                class: class.clone(),
            };
            crate::production::q35_default_lease(&guest, &device, home.as_ref(), &proof)
        }
        [mode, name, guid, mac, path, instance, class, slot, seconds]
            if mode == "e2-observe-scale" =>
        {
            let guest = GuestPin {
                name: name.clone(),
                machine_guid: guid.clone(),
                mac: mac.clone(),
            };
            let device = DevicePin {
                path: path.clone(),
                instance: instance.clone(),
                class: class.clone(),
            };
            observe_scale(&guest, &device, slot.parse()?, seconds.parse()?)
        }
        [mode, name, guid, mac, path, instance, class, seconds] if mode == "e2-scale-settings" => {
            let guest = GuestPin {
                name: name.clone(),
                machine_guid: guid.clone(),
                mac: mac.clone(),
            };
            let device = DevicePin {
                path: path.clone(),
                instance: instance.clone(),
                class: class.clone(),
            };
            scale_settings_trial(&guest, &device, seconds.parse()?)
        }
        #[cfg(feature = "e4-signals")]
        [mode, name, guid, mac, adapter, nonce, seconds] if mode == "e4-signals" => {
            let guest = GuestPin {
                name: name.clone(),
                machine_guid: guid.clone(),
                mac: mac.clone(),
            };
            guest.verify()?;
            let session = Session::read()?;
            session.require_console()?;
            ensure!(
                !adapter.eq_ignore_ascii_case(backstage_driver_setup::INSTANCE_ID)
                    && snapshot()?
                        .paths
                        .iter()
                        .any(|path| path.adapter_instance.eq_ignore_ascii_case(adapter)),
                "The pinned original adapter must be present in the active CCD topology"
            );
            crate::e4_signals::run(adapter, nonce, seconds.parse()?, session.process)
        }
        #[cfg(feature = "e3-probe")]
        [
            mode,
            name,
            guid,
            mac,
            path,
            instance,
            class,
            directory,
            case,
            phase,
        ] if mode == "e3-owned" => {
            ensure!(
                instance.eq_ignore_ascii_case(backstage_driver_setup::INSTANCE_ID),
                "E3 requires the exact Backstage trial devnode"
            );
            let guest = GuestPin {
                name: name.clone(),
                machine_guid: guid.clone(),
                mac: mac.clone(),
            };
            guest.verify()?;
            Session::read()?.require_console()?;
            crate::e3::verify_stage()?;
            let _lock = ExperimentLock::acquire()?;
            let device = DevicePin {
                path: path.clone(),
                instance: instance.clone(),
                class: class.clone(),
            };
            crate::production::e3_owned(&guest, &device, directory.as_ref(), case, phase)
        }
        #[cfg(feature = "e3-probe")]
        [mode, name, guid, mac, path, instance, class, directory] if mode == "e8-pre-show" => {
            ensure!(
                instance.eq_ignore_ascii_case(backstage_driver_setup::INSTANCE_ID),
                "E8 requires the exact Backstage trial devnode"
            );
            let guest = GuestPin {
                name: name.clone(),
                machine_guid: guid.clone(),
                mac: mac.clone(),
            };
            let device = DevicePin {
                path: path.clone(),
                instance: instance.clone(),
                class: class.clone(),
            };
            guest.verify()?;
            Session::read()?.require_console()?;
            crate::e3::verify_pre_show_stage()?;
            let _lock = ExperimentLock::acquire()?;
            crate::production::e8_pre_show(&guest, &device, directory.as_ref())
        }
        [mode, rest @ ..]
            if (mode == "e2" && rest.len() == 10)
                || (mode == "production-e2" && rest.len() == 11) =>
        {
            let device = pin(&rest[3..6]);
            let guest = GuestPin {
                name: rest[0].clone(),
                machine_guid: rest[1].clone(),
                mac: rest[2].clone(),
            };
            let plug = Plug {
                slot: rest[6].parse()?,
                width: rest[7].parse()?,
                height: rest[8].parse()?,
                scale_percent: rest[9].parse()?,
            };
            plug.check()?;
            guest.verify()?;
            let session = Session::read()?;
            session.require_console()?;
            let _lock = ExperimentLock::acquire()?;
            if mode == "production-e2" {
                return crate::production::execute(&guest, &device, rest[10].as_ref(), plug);
            }
            let inspector = Device::open(&device, false)?;
            require_console_driver(&inspector)?;
            ensure!(
                all_free(&inspector)?,
                "The Backstage adapter already has live or lingering slots"
            );
            let baseline = snapshot()?;
            check_baseline(&baseline, &device)?;
            let run = OwnerArgs {
                guest,
                pin: device,
                plug,
                baseline,
                saved_baseline: Config::saved()?.snapshot()?,
            };
            emit(
                "baseline",
                json!({"session":session, "requested":plug, "version":inspector.version, "snapshot":run.baseline, "savedSnapshot":run.saved_baseline}),
            )?;
            let exercise = exercise(&inspector, &run);
            let cleanup = wait_for_originals(&inspector, &run);
            match (exercise, cleanup) {
                (Err(error), Err(cleanup)) => {
                    bail!("{error:#}; cleanup verification failed: {cleanup:#}")
                }
                (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
                (Ok(()), Ok(())) => emit("complete", json!({"ok":true})),
            }
        }
        _ => bail!(
            "Usage: backstage-display-probe inspect DEVICE_PATH ROOT_INSTANCE INTERFACE_GUID\n       backstage-display-probe console-topology COMPUTER MACHINE_GUID MAC\n       backstage-display-probe node-preflight COMPUTER MACHINE_GUID MAC PROTECTED_DIRECTORY\n       backstage-display-probe e2 COMPUTER MACHINE_GUID MAC DEVICE_PATH ROOT_INSTANCE INTERFACE_GUID SLOT WIDTH HEIGHT SCALE\n       backstage-display-probe e2-observe-scale COMPUTER MACHINE_GUID MAC DEVICE_PATH ROOT_INSTANCE INTERFACE_GUID SLOT SECONDS\n       backstage-display-probe e2-scale-settings COMPUTER MACHINE_GUID MAC DEVICE_PATH ROOT_INSTANCE INTERFACE_GUID SECONDS"
        ),
    }
}
