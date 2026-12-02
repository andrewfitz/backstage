use backstage_core::session::{ProcessIdentity, ProcessSnapshot};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use windows_sys::Win32::{
    Foundation::{ERROR_NO_MORE_FILES, FILETIME, INVALID_HANDLE_VALUE},
    System::{
        Console::GetConsoleProcessList,
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    },
};

pub const SESSION_VARIABLES: &[&str] = &[
    "BACKSTAGE_SESSION",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_PID",
    "CODEX_THREAD_ID",
    "GROK_SESSION_ID",
    "OPENCODE_SESSION_ID",
];

pub struct Ancestors {
    pub caller: ProcessIdentity,
    pub snapshots: BTreeMap<u32, ProcessSnapshot>,
    pub console: Option<ProcessIdentity>,
}

pub fn snapshot(pid: u32) -> io::Result<Ancestors> {
    let processes = process_tree()?;
    let members = console_processes();
    let mut chain = Vec::new();
    let mut next_pid = Some(pid);
    let mut child_birth = u64::MAX;
    for _ in 0..=32 {
        let Some(pid) = next_pid else { break };
        let Some((parent, name)) = processes.get(&pid) else {
            break;
        };
        let Ok(birth) = birth(pid) else { break };
        if birth >= child_birth {
            break;
        }
        chain.push(ProcessSnapshot {
            identity: ProcessIdentity { pid, birth },
            parent_pid: (*parent != 0).then_some(*parent),
            name: name.clone(),
            args: Vec::new(),
            environment: BTreeMap::new(),
        });
        next_pid = (*parent != 0).then_some(*parent);
        child_birth = birth;
    }
    let caller = chain
        .first()
        .ok_or_else(|| io::Error::other("could not identify the calling process"))?
        .identity;
    let console = chain
        .iter()
        .skip(1)
        .rev()
        .find(|process| {
            members.contains(&process.identity.pid)
                && matches!(
                    process.name.to_ascii_lowercase().as_str(),
                    "cmd.exe"
                        | "powershell.exe"
                        | "pwsh.exe"
                        | "bash.exe"
                        | "sh.exe"
                        | "zsh.exe"
                        | "fish.exe"
                )
        })
        .map(|shell| shell.identity);

    // Only inspect argv and environment for birth-checked parents. The environment used
    // by the resolver is restricted to the named session variables.
    let pids: Vec<_> = chain
        .iter()
        .skip(1)
        .map(|process| Pid::from_u32(process.identity.pid))
        .collect();
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        false,
        ProcessRefreshKind::nothing()
            .with_cmd(UpdateKind::Always)
            .with_environ(UpdateKind::Always),
    );
    let snapshots = chain
        .into_iter()
        .map(|mut snapshot| {
            let pid = snapshot.identity.pid;
            if let Some(process) = system.process(Pid::from_u32(pid)) {
                // A process may have exited during sysinfo's independent snapshot.
                if birth(pid).is_ok_and(|current| current == snapshot.identity.birth) {
                    snapshot.args = process
                        .cmd()
                        .iter()
                        .map(|arg| arg.to_string_lossy().into_owned())
                        .collect();
                    snapshot.environment = process
                        .environ()
                        .iter()
                        .filter_map(|entry| {
                            let entry = entry.to_str()?;
                            let (name, value) = entry.split_once('=')?;
                            let key = SESSION_VARIABLES
                                .iter()
                                .find(|key| key.eq_ignore_ascii_case(name))?;
                            Some(((*key).to_owned(), value.to_owned()))
                        })
                        .collect();
                }
            }
            (pid, snapshot)
        })
        .collect();
    Ok(Ancestors {
        caller,
        snapshots,
        console,
    })
}

fn birth(pid: u32) -> io::Result<u64> {
    // SAFETY: OpenProcess returns an owned handle, or null on failure.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return Err(io::Error::last_os_error());
    }
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    let (mut created, mut exited, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: all output pointers reference writable FILETIMEs and the handle is live.
    if unsafe {
        GetProcessTimes(
            process.as_raw_handle(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

fn process_tree() -> io::Result<BTreeMap<u32, (u32, String)>> {
    // SAFETY: TH32CS_SNAPPROCESS captures system process metadata and ignores the second argument.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: the buffer points to a correctly sized PROCESSENTRY32W and the handle is live.
    if unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut processes = BTreeMap::new();
    loop {
        let length = entry
            .szExeFile
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..length]);
        processes.insert(entry.th32ProcessID, (entry.th32ParentProcessID, name));
        // SAFETY: same writable entry and snapshot as Process32FirstW.
        if unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) } == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                return Ok(processes);
            }
            return Err(error);
        }
    }
}

fn console_processes() -> BTreeSet<u32> {
    let mut pids = vec![0; 32];
    loop {
        // SAFETY: pids points to pids.len() writable process IDs.
        let count = unsafe { GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32) } as usize;
        if count <= pids.len() {
            pids.truncate(count);
            return pids.into_iter().collect();
        }
        pids.resize(count, 0);
    }
}
