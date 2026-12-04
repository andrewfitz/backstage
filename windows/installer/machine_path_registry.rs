use super::{Action, plan};
use std::io;
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{CommitTransaction, CreateTransaction};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_SET_VALUE, KEY_WOW64_64KEY, REG_EXPAND_SZ,
    REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegDeleteValueW, RegOpenKeyTransactedW, RegQueryValueExW,
    RegSetValueExW,
};

const ENVIRONMENT_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";
const APP_FILES_KEY: &str = r"Software\Backstage\AppFiles";
const OWNERSHIP_VALUE: &str = "PathOwner";

fn utf16z(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn registry_status(result: u32) -> io::Result<()> {
    if result == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(result as i32))
    }
}

struct Transaction(HANDLE);

impl Transaction {
    fn open() -> io::Result<Self> {
        let handle = unsafe { CreateTransaction(null_mut(), null_mut(), 0, 0, 0, 5_000, null()) };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(handle))
    }

    fn commit(self) -> io::Result<()> {
        if unsafe { CommitTransaction(self.0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        // An uncommitted registry transaction rolls back when its last handle closes.
        unsafe { CloseHandle(self.0) };
    }
}

struct Key<'a> {
    handle: HKEY,
    _transaction: &'a Transaction,
}

impl<'a> Key<'a> {
    fn open(name: &str, transaction: &'a Transaction) -> io::Result<Self> {
        let mut key = null_mut();
        registry_status(unsafe {
            RegOpenKeyTransactedW(
                HKEY_LOCAL_MACHINE,
                utf16z(name).as_ptr(),
                0,
                KEY_QUERY_VALUE | KEY_SET_VALUE | KEY_WOW64_64KEY,
                &mut key,
                transaction.0,
                null(),
            )
        })?;
        Ok(Self {
            handle: key,
            _transaction: transaction,
        })
    }

    fn read(&self, name: &str) -> io::Result<Option<(String, REG_VALUE_TYPE)>> {
        let mut kind = 0;
        let mut buffer = vec![0u16; 32_767];
        let mut length = (buffer.len() * 2) as u32;
        let status = unsafe {
            RegQueryValueExW(
                self.handle,
                utf16z(name).as_ptr(),
                null(),
                &mut kind,
                buffer.as_mut_ptr().cast(),
                &mut length,
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        registry_status(status)?;
        if !matches!(kind, REG_SZ | REG_EXPAND_SZ) || length < 2 || length % 2 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid registry string type",
            ));
        }
        let data = &buffer[..length as usize / 2];
        let Some(value) = data.strip_suffix(&[0]) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unterminated registry string",
            ));
        };
        if value.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "embedded NUL in registry string",
            ));
        }
        let value = String::from_utf16(value).map_err(io::Error::other)?;
        Ok(Some((value, kind)))
    }

    fn write(&self, name: &str, value: &str, kind: REG_VALUE_TYPE) -> io::Result<()> {
        let data = utf16z(value);
        registry_status(unsafe {
            RegSetValueExW(
                self.handle,
                utf16z(name).as_ptr(),
                0,
                kind,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
            )
        })
    }
}

impl Drop for Key<'_> {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.handle) };
    }
}

/// Change the registry value and ownership receipt atomically. The caller must
/// hold the machine setup lease and supply the validated native install directory.
/// A false result means no PATH text changed.
pub fn update(action: Action, install_root: &Path) -> io::Result<bool> {
    let installed = install_root.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid native install directory",
        )
    })?;
    let tx = Transaction::open()?;
    let app_files = Key::open(APP_FILES_KEY, &tx)?;
    let environment = Key::open(ENVIRONMENT_KEY, &tx)?;
    let Some((current, kind)) = environment.read("Path")? else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "machine PATH does not exist",
        ));
    };
    if matches!(action, Action::Register) && app_files.read("Version")?.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Backstage app files are not registered",
        ));
    }
    let owner = app_files.read(OWNERSHIP_VALUE)?;
    if let Some((value, marker_kind)) = &owner {
        if value != installed || *marker_kind != REG_SZ {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected Backstage PATH owner",
            ));
        }
    }
    let change = plan(
        action,
        &current,
        installed,
        kind == REG_EXPAND_SZ,
        owner.is_some(),
    )
    .map_err(|message| io::Error::new(io::ErrorKind::InvalidData, message))?;
    let changed = change.path != current;
    if changed {
        environment.write("Path", &change.path, kind)?;
    }
    match (owner.is_some(), change.owned) {
        (false, true) => app_files.write(OWNERSHIP_VALUE, installed, REG_SZ)?,
        (true, false) => registry_status(unsafe {
            RegDeleteValueW(app_files.handle, utf16z(OWNERSHIP_VALUE).as_ptr())
        })?,
        _ => {}
    }
    drop(environment);
    drop(app_files);
    tx.commit()?;
    Ok(changed)
}
