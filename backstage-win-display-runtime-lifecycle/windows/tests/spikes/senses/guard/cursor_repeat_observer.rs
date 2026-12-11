use super::cursor_repeat_protocol::{Mode, ORIGIN};
use super::*;
use std::sync::mpsc;
use std::time::{Duration, Instant};

const MEDIUM_INTEGRITY: u32 = 0x2000;
const WAIT_TIMEOUT: u32 = 258;
const MONITORINFOF_PRIMARY: u32 = 1;
const CONSOLE: Rect = Rect {
    left: 0,
    top: 0,
    right: 1024,
    bottom: 768,
};
const LEASE: Rect = Rect {
    left: -1920,
    top: -1016,
    right: 0,
    bottom: 64,
};

#[link(name = "user32")]
unsafe extern "system" {
    fn GetPhysicalCursorPos(point: *mut Point) -> i32;
    fn IsWindowVisible(window: Window) -> i32;
    fn IsIconic(window: Window) -> i32;
    fn GetWindowRect(window: Window, bounds: *mut Rect) -> i32;
    fn OpenInputDesktop(flags: u32, inherit: i32, access: u32) -> Handle;
    fn GetUserObjectInformationW(
        object: Handle,
        index: i32,
        data: *mut c_void,
        size: u32,
        needed: *mut u32,
    ) -> i32;
    fn CloseDesktop(desktop: Handle) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcessId() -> u32;
    fn GetProcessTimes(
        process: Handle,
        created: *mut [u32; 2],
        exited: *mut [u32; 2],
        kernel: *mut [u32; 2],
        user: *mut [u32; 2],
    ) -> i32;
    fn ProcessIdToSessionId(pid: u32, session: *mut u32) -> i32;
    fn WTSGetActiveConsoleSessionId() -> u32;
    fn WaitForSingleObject(handle: Handle, millis: u32) -> u32;
    fn QueryPerformanceCounter(stamp: *mut i64) -> i32;
    fn QueryPerformanceFrequency(frequency: *mut i64) -> i32;
}

struct Fixture {
    pid: u32,
    birth: u64,
    window: Window,
    thread: u32,
    process: OwnedHandle,
    monitor: Monitor,
    class: &'static str,
}

fn decimal<T: std::str::FromStr>(value: &str) -> io::Result<T> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(bail("fixture identities must be decimal integers"));
    }
    value
        .parse()
        .map_err(|_| bail("fixture identity is out of range"))
}

fn active_console(pid: u32) -> io::Result<()> {
    let mut session = 0;
    if unsafe { ProcessIdToSessionId(pid, &mut session) } == 0
        || session == 0
        || unsafe { WTSGetActiveConsoleSessionId() } != session
    {
        return Err(bail(
            "the observer and fixtures require the same active console",
        ));
    }
    Ok(())
}

fn default_input_desktop() -> io::Result<()> {
    const DESKTOP_READOBJECTS: u32 = 1;
    const UOI_NAME: i32 = 2;
    const DEFAULT: [u16; 8] = [68, 101, 102, 97, 117, 108, 116, 0];
    let desktop = unsafe { OpenInputDesktop(0, 0, DESKTOP_READOBJECTS) };
    if desktop.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut name = [0u16; 32];
    let mut needed = 0;
    let read = unsafe {
        GetUserObjectInformationW(
            desktop,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            size_of::<[u16; 32]>() as u32,
            &mut needed,
        )
    };
    let closed = unsafe { CloseDesktop(desktop) };
    if read == 0 || closed == 0 || name[..8] != DEFAULT {
        return Err(bail("the observer requires the Default input desktop"));
    }
    Ok(())
}

impl Fixture {
    fn open(pid: &str, birth: &str, hwnd: &str, class: &'static str) -> io::Result<Self> {
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        const SYNCHRONIZE: u32 = 0x0010_0000;
        let pid = pid_arg(pid)?;
        let birth = decimal(birth)?;
        let hwnd = decimal::<usize>(hwnd)?;
        let window = fixture_window(pid, class)?;
        let mut owner = 0;
        let thread = unsafe { GetWindowThreadProcessId(window, &mut owner) };
        if window as usize != hwnd || owner != pid || birth == 0 || thread == 0 {
            return Err(bail(
                "the observed fixture window or creation time differs from the receipt",
            ));
        }
        let process = OwnedHandle::checked(unsafe {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, pid)
        })?;
        let [mut born, mut exited, mut kernel, mut user] = [[0u32; 2]; 4];
        if unsafe {
            GetProcessTimes(
                process.0.as_ptr(),
                &mut born,
                &mut exited,
                &mut kernel,
                &mut user,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let observed_birth = (u64::from(born[1]) << 32) | u64::from(born[0]);
        if observed_birth != birth || integrity(process.0.as_ptr())? != MEDIUM_INTEGRITY {
            return Err(bail(
                "the process receipt requires the exact ordinary fixture",
            ));
        }
        Ok(Self {
            pid,
            birth,
            window,
            thread,
            process,
            monitor: monitor_info(window)?.0,
            class,
        })
    }

    fn check(&self, expected: &Rect, primary: bool) -> io::Result<()> {
        active_console(self.pid)?;
        let (monitor, info) = monitor_info(self.window)?;
        let mut bounds = Rect::default();
        let mut owner = 0;
        if unsafe { WaitForSingleObject(self.process.0.as_ptr(), 0) } != WAIT_TIMEOUT
            || fixture_window(self.pid, self.class)? != self.window
            || unsafe { GetWindowThreadProcessId(self.window, &mut owner) } != self.thread
            || owner != self.pid
            || monitor != self.monitor
            || info.bounds != *expected
            || (info.flags & MONITORINFOF_PRIMARY != 0) != primary
            || unsafe { IsWindowVisible(self.window) } == 0
            || unsafe { IsIconic(self.window) } != 0
            || unsafe { GetWindowRect(self.window, &mut bounds) } == 0
            || bounds.left >= bounds.right
            || bounds.top >= bounds.bottom
            || bounds.left < expected.left
            || bounds.right > expected.right
            || bounds.top < expected.top
            || bounds.bottom > expected.bottom
        {
            return Err(bail(
                "the observer lost the exact fixture or its monitor bounds",
            ));
        }
        Ok(())
    }
}

struct Observations {
    sink: Fixture,
    challenger: Fixture,
    frequency: i64,
    previous: i64,
}

impl Observations {
    fn read(&mut self) -> io::Result<(i64, Point)> {
        active_console(unsafe { GetCurrentProcessId() })?;
        default_input_desktop()?;
        self.sink.check(&CONSOLE, true)?;
        self.challenger.check(&LEASE, false)?;
        let mut point = Point::default();
        let mut stamp = 0i64;
        if unsafe { GetForegroundWindow() } != self.sink.window
            || unsafe { GetPhysicalCursorPos(&mut point) } == 0
            || unsafe { QueryPerformanceCounter(&mut stamp) } == 0
            || unsafe { GetForegroundWindow() } != self.sink.window
            || stamp <= self.previous
        {
            return Err(bail(
                "unable to sample the physical pointer under the exact foreground",
            ));
        }
        self.previous = stamp;
        Ok((stamp, point))
    }
}

struct Commands(mpsc::Receiver<io::Result<String>>, Instant);

impl Commands {
    fn run(mode: Mode) -> io::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("cursor-observer-input".into())
            .spawn(move || {
                for line in io::stdin().lock().lines() {
                    if sender.send(line).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self(
            receiver,
            Instant::now() + Duration::from_secs(mode.budget_secs()),
        ))
    }

    fn expect(&self, expected: &str) -> io::Result<()> {
        let now = Instant::now();
        if now >= self.1 {
            return Err(bail("cursor observer deadline expired"));
        }
        let line = self
            .0
            .recv_timeout((self.1 - now).min(Duration::from_secs(30)))
            .map_err(|_| bail("cursor observer command did not arrive in time"))??;
        if line != expected || Instant::now() >= self.1 {
            return Err(bail("unexpected or expired cursor observer command"));
        }
        Ok(())
    }
}

fn check_origin(point: (i32, i32)) -> bool {
    point == ORIGIN
}

pub(super) fn run(args: &[String]) -> io::Result<()> {
    let [
        mode,
        sink_pid,
        sink_birth,
        sink_window,
        fixture_pid,
        fixture_birth,
        fixture_window,
        nonce,
    ] = args
    else {
        return Err(bail(
            "usage: guard-observe --e3-cursor-repeat MODE SINK_PID SINK_BIRTH SINK_HWND FIXTURE_PID FIXTURE_BIRTH FIXTURE_HWND RUN_NONCE",
        ));
    };
    let mode = Mode::parse(mode).ok_or_else(|| bail("invalid ordinary cursor observer mode"))?;
    if nonce.len() != 32
        || !nonce
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(bail("invalid cursor observer nonce"));
    }
    if unsafe { SetProcessDpiAwarenessContext(-4) } == 0
        || integrity(unsafe { GetCurrentProcess() })? != MEDIUM_INTEGRITY
    {
        return Err(bail(
            "cursor observer requires a DPI-aware ordinary interactive process",
        ));
    }
    let sink = Fixture::open(sink_pid, sink_birth, sink_window, "BackstageTestKeySink")?;
    let challenger = Fixture::open(
        fixture_pid,
        fixture_birth,
        fixture_window,
        "BackstageE8Challenger",
    )?;
    if sink.pid == challenger.pid || sink.monitor == challenger.monitor {
        return Err(bail("the owned fixtures must be on separate monitors"));
    }
    let mut frequency = 0i64;
    if unsafe { QueryPerformanceFrequency(&mut frequency) } == 0 || frequency <= 0 {
        return Err(bail("the guest performance frequency is unavailable"));
    }
    let mut records = Observations {
        sink,
        challenger,
        frequency,
        previous: 0,
    };
    let public_fields = format!(
        "\"run_nonce\":\"{nonce}\",\"qpc_frequency\":{},\"cursor_mode\":\"{}\",\"trial_count\":{},\
         \"front_integrity\":{MEDIUM_INTEGRITY},\"probe_integrity\":{MEDIUM_INTEGRITY},\
         \"sink_pid\":{},\"sink_birth_100ns\":{},\"sink_window\":{},\"sink_thread\":{},\
         \"fixture_pid\":{},\"fixture_birth_100ns\":{},\"fixture_window\":{},\"fixture_thread\":{}",
        records.frequency,
        mode.label(),
        mode.count(),
        records.sink.pid,
        records.sink.birth,
        records.sink.window as usize,
        records.sink.thread,
        records.challenger.pid,
        records.challenger.birth,
        records.challenger.window as usize,
        records.challenger.thread,
    );
    let mut out = io::stdout().lock();
    let mut sample = |event: &str, trial: Option<u32>, check: &dyn Fn((i32, i32)) -> bool| {
        let (stamp, cursor) = records.read()?;
        if !check((cursor.x, cursor.y)) {
            return Err(bail(
                "the physical outcome did not match the cursor observer phase",
            ));
        }
        let number = trial.map_or_else(String::new, |trial| format!(",\"trial\":{trial}"));
        let inside = LEASE.contains(&cursor);
        writeln!(
            out,
            "{{\"event\":\"{event}\",\"qpc\":{stamp},\"x\":{},\"y\":{},\
            \"inside_hidden\":{inside},\"foreground_is_sink\":true,{public_fields}{number}}}",
            cursor.x, cursor.y
        )?;
        out.flush()
    };
    let commands = Commands::run(mode)?;
    sample("ready", None, &check_origin)?;
    for trial in 1..=mode.count() {
        commands.expect(&format!("arm {trial}"))?;
        sample("cursor-origin", Some(trial), &check_origin)?;
        commands.expect(&format!("crossing {trial}"))?;
        sample("crossing", Some(trial), &|point| {
            mode.position_matches(point)
        })?;
        if !mode.guarded() {
            commands.expect(&format!("returned {trial}"))?;
            sample("cursor-reset-observed", Some(trial), &check_origin)?;
        }
    }
    commands.expect("done")?;
    sample("done", None, &check_origin)
}
