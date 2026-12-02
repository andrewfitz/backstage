use backstage_win::quote_argument;
use std::{
    ffi::OsStr,
    fs::File,
    io,
    mem::{size_of, size_of_val},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE},
    System::Threading::{
        CREATE_NEW_PROCESS_GROUP, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DETACHED_PROCESS,
        DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
        InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
        PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, STARTF_USESTDHANDLES,
        STARTUPINFOEXW, STARTUPINFOW, UpdateProcThreadAttribute,
    },
};

pub(super) fn spawn_detached(
    executable: &Path,
    directory: &Path,
    arguments: &[&OsStr],
    environment: &[u16],
) -> io::Result<OwnedHandle> {
    let image = wide(executable.as_os_str())?;
    let directory = wide(directory.as_os_str())?;
    let mut command = Vec::new();
    for argument in std::iter::once(executable.as_os_str()).chain(arguments.iter().copied()) {
        if !command.is_empty() {
            command.push(u16::from(b' '));
        }
        let argument = wide(argument)?;
        quote_argument(&argument[..argument.len() - 1], &mut command);
    }
    command.push(0);
    if command.len() > 32767 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the Windows command line exceeds 32767 UTF-16 units",
        ));
    }

    let nul = inheritable_nul()?;
    let handles = [nul.as_raw_handle()];
    let attributes = HandleList::new(&handles)?;
    let startup = STARTUPINFOEXW {
        StartupInfo: STARTUPINFOW {
            cb: size_of::<STARTUPINFOEXW>() as u32,
            dwFlags: STARTF_USESTDHANDLES,
            hStdInput: handles[0],
            hStdOutput: handles[0],
            hStdError: handles[0],
            ..Default::default()
        },
        lpAttributeList: attributes.raw,
    };
    let mut child = PROCESS_INFORMATION::default();
    // Windows requires bInheritHandles for an explicit handle list. Only our
    // NUL handle is in that list. Other inheritable handles can include the
    // caller's stdout/stderr writers even though our child redirects stdio.
    checked(unsafe {
        CreateProcessW(
            image.as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            1,
            DETACHED_PROCESS
                | CREATE_NEW_PROCESS_GROUP
                | CREATE_UNICODE_ENVIRONMENT
                | EXTENDED_STARTUPINFO_PRESENT,
            environment.as_ptr().cast(),
            directory.as_ptr(),
            &startup.StartupInfo,
            &mut child,
        )
    })?;
    // Successful CreateProcessW transfers both valid handles.
    let process = unsafe { OwnedHandle::from_raw_handle(child.hProcess) };
    drop(unsafe { OwnedHandle::from_raw_handle(child.hThread) });
    Ok(process)
}

fn wide(value: &OsStr) -> io::Result<Vec<u16>> {
    let mut units: Vec<_> = value.encode_wide().collect();
    if units.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "embedded NUL in startup argument",
        ));
    }
    units.push(0);
    Ok(units)
}

fn checked(result: i32) -> io::Result<()> {
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn inheritable_nul() -> io::Result<OwnedHandle> {
    let nul = File::options().read(true).write(true).open(r"\\.\NUL")?;
    let current = unsafe { GetCurrentProcess() };
    let mut handle = null_mut();
    checked(unsafe {
        DuplicateHandle(
            current,
            nul.as_raw_handle(),
            current,
            &mut handle,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    })?;
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

struct HandleList<'a> {
    raw: LPPROC_THREAD_ATTRIBUTE_LIST,
    _storage: Vec<usize>,
    _handles: &'a [HANDLE; 1],
}

impl<'a> HandleList<'a> {
    fn new(handles: &'a [HANDLE; 1]) -> io::Result<Self> {
        let mut bytes = 0;
        // The first call returns the allocation size via its output parameter.
        unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut bytes) };
        if bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        let raw = storage.as_mut_ptr().cast();
        checked(unsafe { InitializeProcThreadAttributeList(raw, 1, 0, &mut bytes) })?;
        let list = Self {
            raw,
            _storage: storage,
            _handles: handles,
        };
        checked(unsafe {
            UpdateProcThreadAttribute(
                list.raw,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                handles.as_ptr().cast(),
                size_of_val(handles),
                null_mut(),
                null_mut(),
            )
        })?;
        Ok(list)
    }
}

impl Drop for HandleList<'_> {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.raw) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use windows_sys::Win32::{
        Foundation::{ERROR_BROKEN_PIPE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Security::SECURITY_ATTRIBUTES,
        System::{
            Pipes::{CreatePipe, PeekNamedPipe},
            Threading::{TerminateProcess, WaitForSingleObject},
        },
    };

    #[test]
    #[ignore = "spawned with an exact filter by the detached process handle inheritance test"]
    fn detached_child_fixture() {
        std::thread::sleep(Duration::from_secs(10));
    }

    #[test]
    fn detached_child_does_not_keep_an_ambient_capture_writer_open() {
        let parent_token = super::super::current_token().unwrap();
        let environment = super::super::UserEnvironment::new(parent_token.as_raw_handle())
            .unwrap()
            .filtered_block();
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: null_mut(),
            bInheritHandle: 1,
        };
        let (mut reader, mut writer) = (null_mut(), null_mut());
        checked(unsafe { CreatePipe(&mut reader, &mut writer, &attributes, 0) }).unwrap();
        let reader = unsafe { OwnedHandle::from_raw_handle(reader) };
        let writer = unsafe { OwnedHandle::from_raw_handle(writer) };
        let image = std::env::current_exe().unwrap();
        let child = spawn_detached(
            &image,
            image.parent().unwrap(),
            &[
                OsStr::new("--exact"),
                OsStr::new(
                    concat!(module_path!(), "::detached_child_fixture")
                        .split_once("::")
                        .unwrap()
                        .1,
                ),
                OsStr::new("--ignored"),
            ],
            &environment,
        )
        .unwrap();
        drop(writer);

        let peeked = unsafe {
            PeekNamedPipe(
                reader.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        let pipe_error = io::Error::last_os_error();
        let running = unsafe { WaitForSingleObject(child.as_raw_handle(), 0) } == WAIT_TIMEOUT;
        if running {
            checked(unsafe { TerminateProcess(child.as_raw_handle(), 0) }).unwrap();
            assert_eq!(
                unsafe { WaitForSingleObject(child.as_raw_handle(), 5000) },
                WAIT_OBJECT_0
            );
        }

        assert!(
            running,
            "the exact detached fixture must remain alive during the EOF check"
        );
        assert_eq!(
            peeked, 0,
            "the detached child retained the ambient capture writer"
        );
        assert_eq!(pipe_error.raw_os_error(), Some(ERROR_BROKEN_PIPE as i32));
    }
}
