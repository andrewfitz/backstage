use std::{
    io,
    mem::size_of_val,
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_KEY_DELETED, ERROR_MORE_DATA,
        ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, ERROR_TRANSACTION_ALREADY_ABORTED,
        ERROR_TRANSACTION_NOT_ACTIVE, ERROR_TRANSACTIONAL_CONFLICT, HANDLE, INVALID_HANDLE_VALUE,
    },
    Storage::FileSystem::{CommitTransaction, CreateTransaction},
    System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_CREATED_NEW_KEY,
        REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyTransactedW, RegDeleteValueW,
        RegOpenKeyExW, RegOpenKeyTransactedW, RegQueryValueExW, RegSetValueExW,
    },
};

struct RunKey(HKEY);

impl Drop for RunKey {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

struct RunTransaction(HANDLE);

impl Drop for RunTransaction {
    fn drop(&mut self) {
        // Closing an uncommitted transaction rolls back the staged write.
        unsafe { CloseHandle(self.0) };
    }
}

#[derive(Debug, PartialEq, Eq)]
enum RunEntry {
    Missing,
    Owned(Vec<u16>),
    Other,
}

/// Toggle this executable's per-user Run registration. Returns whether it changed.
pub fn set_start_at_login(executable: &Path, enabled: bool) -> io::Result<bool> {
    let path: Vec<_> = r"Software\Microsoft\Windows\CurrentVersion\Run"
        .encode_utf16()
        .chain([0])
        .collect();
    let name: Vec<_> = "Backstage\0".encode_utf16().collect();
    update_run_entry(&path, &name, &quoted_command(executable), enabled)
}

fn quoted_command(executable: &Path) -> Vec<u16> {
    [u16::from(b'"')]
        .into_iter()
        .chain(executable.as_os_str().encode_wide())
        .chain([u16::from(b'"'), 0])
        .collect()
}

fn update_run_entry(
    path: &[u16],
    name: &[u16],
    expected: &[u16],
    enabled: bool,
) -> io::Result<bool> {
    let key = open_run_key(path)?;
    let original = match &key {
        Some(key) => read_run_entry(key, name, expected)?,
        None => RunEntry::Missing,
    };
    match (&original, enabled) {
        (RunEntry::Other, true) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "the invoking user's Backstage Run entry belongs to a different command",
            ));
        }
        (RunEntry::Missing, true) | (RunEntry::Owned(_), false) => {}
        _ => return Ok(false),
    }
    write_run_entry_if_unchanged(path, name, expected, enabled, key.as_ref(), &original)?;
    Ok(true)
}

fn write_run_entry_if_unchanged(
    path: &[u16],
    name: &[u16],
    expected: &[u16],
    enabled: bool,
    read_key: Option<&RunKey>,
    original: &RunEntry,
) -> io::Result<()> {
    let handle = unsafe { CreateTransaction(null_mut(), null_mut(), 0, 0, 0, 5_000, null()) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(run_transaction_error(io::Error::last_os_error()));
    }
    let transaction = RunTransaction(handle);
    let mut key = null_mut();
    let mut disposition = 0;
    let status = if read_key.is_none() {
        unsafe {
            RegCreateKeyTransactedW(
                HKEY_CURRENT_USER,
                path.as_ptr(),
                0,
                null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                null(),
                &mut key,
                &mut disposition,
                transaction.0,
                null(),
            )
        }
    } else {
        unsafe {
            RegOpenKeyTransactedW(
                HKEY_CURRENT_USER,
                path.as_ptr(),
                0,
                KEY_SET_VALUE,
                &mut key,
                transaction.0,
                null(),
            )
        }
    };
    run_write_status(status)?;
    let key = RunKey(key);
    if read_key.is_none() && disposition != REG_CREATED_NEW_KEY {
        return Err(run_entry_conflict());
    }
    let status = if enabled {
        unsafe {
            RegSetValueExW(
                key.0,
                name.as_ptr(),
                0,
                REG_SZ,
                expected.as_ptr().cast(),
                size_of_val(expected) as u32,
            )
        }
    } else {
        unsafe { RegDeleteValueW(key.0, name.as_ptr()) }
    };
    run_write_status(status)?;

    // TxR is read-committed. Check the committed value after staging our
    // write, while the change is private and competing writes conflict.
    if let Some(read_key) = read_key {
        if &read_run_entry(read_key, name, expected)? != original {
            return Err(run_entry_conflict());
        }
    }

    drop(key);
    if unsafe { CommitTransaction(transaction.0) } == 0 {
        return Err(run_transaction_error(io::Error::last_os_error()));
    }
    Ok(())
}

fn run_entry_conflict() -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        "the invoking user's Backstage Run entry changed during the operation. Retry the operation",
    )
}

fn run_write_status(status: u32) -> io::Result<()> {
    if matches!(status, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
        return Err(run_entry_conflict());
    }
    run_registry_status(status)
}

fn run_registry_status(status: u32) -> io::Result<()> {
    match status {
        ERROR_SUCCESS => Ok(()),
        code => Err(run_transaction_error(io::Error::from_raw_os_error(
            code as i32,
        ))),
    }
}

fn run_transaction_error(error: io::Error) -> io::Error {
    match error.raw_os_error().map(|code| code as u32) {
        Some(
            ERROR_TRANSACTIONAL_CONFLICT
            | ERROR_TRANSACTION_ALREADY_ABORTED
            | ERROR_TRANSACTION_NOT_ACTIVE
            | ERROR_KEY_DELETED,
        ) => io::Error::new(
            io::ErrorKind::WouldBlock,
            format!("Backstage Run entry transaction failed. Retry the operation ({error})"),
        ),
        _ => error,
    }
}

fn open_run_key(path: &[u16]) -> io::Result<Option<RunKey>> {
    let mut key = null_mut();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            path.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut key,
        )
    };
    if matches!(status, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
        return Ok(None);
    }
    run_registry_status(status)?;
    Ok(Some(RunKey(key)))
}

fn read_run_entry(key: &RunKey, name: &[u16], expected: &[u16]) -> io::Result<RunEntry> {
    let mut actual = vec![0u16; expected.len()];
    let mut length = size_of_val(actual.as_slice()) as u32;
    let mut kind = 0;
    let status = unsafe {
        RegQueryValueExW(
            key.0,
            name.as_ptr(),
            null(),
            &mut kind,
            actual.as_mut_ptr().cast(),
            &mut length,
        )
    };
    match status {
        ERROR_FILE_NOT_FOUND => Ok(RunEntry::Missing),
        ERROR_MORE_DATA => Ok(RunEntry::Other),
        _ => {
            run_registry_status(status)?;
            if matches_run_entry(kind, length as usize, &actual, expected) {
                Ok(RunEntry::Owned(actual))
            } else {
                Ok(RunEntry::Other)
            }
        }
    }
}

fn matches_run_entry(kind: u32, length: usize, actual: &[u16], expected: &[u16]) -> bool {
    kind == REG_SZ
        && length == size_of_val(expected)
        && String::from_utf16(actual).is_ok_and(|actual| {
            String::from_utf16(expected)
                .is_ok_and(|expected| actual.eq_ignore_ascii_case(&expected))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        process,
        time::{SystemTime, UNIX_EPOCH},
    };
    use windows_sys::Win32::System::Registry::{
        REG_CREATED_NEW_KEY, REG_OPTION_NON_VOLATILE, RegCreateKeyExW, RegDeleteKeyW,
        RegSetValueExW,
    };

    struct TestRunKey {
        key: RunKey,
        path: Vec<u16>,
    }

    impl TestRunKey {
        fn create() -> io::Result<Self> {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path: Vec<_> = format!(r"Software\BackstageRunEntryTest-{}-{stamp}", process::id())
                .encode_utf16()
                .chain([0])
                .collect();
            let mut key = null_mut();
            let mut disposition = 0;
            run_registry_status(unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    path.as_ptr(),
                    0,
                    null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_QUERY_VALUE | KEY_SET_VALUE,
                    null(),
                    &mut key,
                    &mut disposition,
                )
            })?;
            let key = RunKey(key);
            assert_eq!(disposition, REG_CREATED_NEW_KEY);
            Ok(Self { key, path })
        }

        fn write(&self, name: &[u16], data: &[u16]) -> io::Result<()> {
            run_registry_status(unsafe {
                RegSetValueExW(
                    self.key.0,
                    name.as_ptr(),
                    0,
                    REG_SZ,
                    data.as_ptr().cast(),
                    size_of_val(data) as u32,
                )
            })
        }
    }

    impl Drop for TestRunKey {
        fn drop(&mut self) {
            unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, self.path.as_ptr()) };
        }
    }

    #[test]
    fn toggle_changes_only_the_quoted_owned_registration() -> io::Result<()> {
        let fixture = TestRunKey::create()?;
        let name: Vec<_> = "Backstage\0".encode_utf16().collect();
        let expected = quoted_command(Path::new(r"C:\Backstage\backstage-tray.exe"));
        let replacement = quoted_command(Path::new(r"C:\Backstage\user-replace00.exe"));

        fixture.write(&name, &replacement)?;
        assert_eq!(
            update_run_entry(&fixture.path, &name, &expected, true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert!(!update_run_entry(&fixture.path, &name, &expected, false)?);
        assert_eq!(
            read_run_entry(&fixture.key, &name, &replacement)?,
            RunEntry::Owned(replacement)
        );

        let case = quoted_command(Path::new(r"c:\backstage\BACKSTAGE-TRAY.EXE"));
        fixture.write(&name, &case)?;
        assert!(!update_run_entry(&fixture.path, &name, &expected, true)?);
        assert_eq!(
            read_run_entry(&fixture.key, &name, &expected)?,
            RunEntry::Owned(case)
        );
        assert!(update_run_entry(&fixture.path, &name, &expected, false)?);
        assert!(!update_run_entry(&fixture.path, &name, &expected, false)?);
        assert!(update_run_entry(&fixture.path, &name, &expected, true)?);
        assert_eq!(
            read_run_entry(&fixture.key, &name, &expected)?,
            RunEntry::Owned(expected)
        );
        Ok(())
    }

    #[test]
    fn staged_writes_preserve_intervening_edits() -> io::Result<()> {
        let fixture = TestRunKey::create()?;
        let name: Vec<_> = "Backstage\0".encode_utf16().collect();
        let expected = quoted_command(Path::new(r"C:\Backstage\backstage-tray.exe"));
        let replacement = quoted_command(Path::new(r"C:\Backstage\user-replace00.exe"));

        let missing = read_run_entry(&fixture.key, &name, &expected)?;
        assert_eq!(missing, RunEntry::Missing);
        fixture.write(&name, &replacement)?;
        let error = write_run_entry_if_unchanged(
            &fixture.path,
            &name,
            &expected,
            true,
            Some(&fixture.key),
            &missing,
        )
        .expect_err("enabling must preserve an intervening write");
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);

        fixture.write(&name, &expected)?;
        let owned = read_run_entry(&fixture.key, &name, &expected)?;
        fixture.write(&name, &replacement)?;
        let error = write_run_entry_if_unchanged(
            &fixture.path,
            &name,
            &expected,
            false,
            Some(&fixture.key),
            &owned,
        )
        .expect_err("disabling must preserve an intervening edit");
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(
            read_run_entry(&fixture.key, &name, &replacement)?,
            RunEntry::Owned(replacement)
        );
        Ok(())
    }

    #[test]
    fn matches_only_the_exact_owned_reg_sz() {
        let expected: Vec<_> = "\"C:\\Program Files\\Backstage\\backstage-tray.exe\"\0"
            .encode_utf16()
            .collect();
        let case: Vec<_> = "\"c:\\program files\\backstage\\BACKSTAGE-TRAY.exe\"\0"
            .encode_utf16()
            .collect();
        let extra: Vec<_> =
            "\"C:\\Program Files\\Backstage\\backstage-tray.exe\" --home elsewhere\0"
                .encode_utf16()
                .collect();
        assert!(matches_run_entry(
            REG_SZ,
            size_of_val(case.as_slice()),
            &case,
            &expected
        ));
        assert!(!matches_run_entry(
            REG_SZ,
            size_of_val(extra.as_slice()),
            &extra,
            &expected
        ));
        assert!(!matches_run_entry(
            REG_SZ,
            size_of_val(case.as_slice()) - 2,
            &case,
            &expected
        ));
        assert!(!matches_run_entry(
            2,
            size_of_val(case.as_slice()),
            &case,
            &expected
        ));
        assert!(!matches_run_entry(
            REG_SZ,
            size_of_val(case.as_slice()),
            &[0xd800],
            &expected
        ));
    }
}
