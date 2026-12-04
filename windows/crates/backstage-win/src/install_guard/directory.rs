use std::{
    ffi::{OsStr, OsString, c_void},
    fs, io,
    os::windows::ffi::{OsStrExt, OsStringExt},
    os::windows::{fs::MetadataExt, io::AsRawHandle},
    path::{Path, PathBuf},
    ptr::null_mut,
};

use windows_sys::{
    Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, GENERIC_EXECUTE, GENERIC_READ, LocalFree},
        Security::{
            ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW,
                GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
            },
            DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetSecurityDescriptorControl,
            GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, INHERIT_ONLY_ACE,
            IsWellKnownSid, OWNER_SECURITY_INFORMATION, PSID, SE_DACL_PROTECTED,
            SECURITY_ATTRIBUTES, WinBuiltinAdministratorsSid, WinLocalSystemSid,
        },
        Storage::FileSystem::{
            CreateDirectoryW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ,
        },
        System::{
            Com::CoTaskMemFree,
            SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE},
        },
        UI::Shell::SHGetKnownFolderPath,
    },
    core::GUID,
};

// Administrators own the directory. Users can traverse and read the gate;
// only administrators and SYSTEM can create, rename, replace or remove files.
const DIRECTORY_SDDL: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)";

pub(super) fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain([0]).collect()
}

pub fn known_folder(id: &GUID) -> io::Result<PathBuf> {
    let mut pointer = null_mut();
    let status = unsafe { SHGetKnownFolderPath(id, 0, null_mut(), &mut pointer) };
    if status < 0 || pointer.is_null() {
        return Err(io::Error::other(format!(
            "could not resolve Windows known folder (0x{status:08x})"
        )));
    }
    let length = (0..)
        .find(|&index| unsafe { *pointer.add(index) } == 0)
        .unwrap();
    let path = OsString::from_wide(unsafe { std::slice::from_raw_parts(pointer, length) });
    unsafe { CoTaskMemFree(pointer.cast()) };
    Ok(PathBuf::from(path))
}

struct Descriptor(*mut c_void);

impl Drop for Descriptor {
    fn drop(&mut self) {
        unsafe { LocalFree(self.0) };
    }
}

impl Descriptor {
    fn expected() -> io::Result<Self> {
        let mut desc = Self(null_mut());
        let sddl = wide(OsStr::new(DIRECTORY_SDDL));
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut desc.0,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(desc)
    }
}

pub(super) fn validate_plain(path: &Path, directory: bool) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (directory && !metadata.is_dir())
        || (!directory && !metadata.is_file())
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "invalid Backstage installation object at {}",
                path.display()
            ),
        ));
    }
    Ok(())
}

fn create(path: &Path, allow_existing: bool) -> io::Result<()> {
    let expected = Descriptor::expected()?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: expected.0,
        bInheritHandle: 0,
    };
    let name = wide(path.as_os_str());
    if unsafe { CreateDirectoryW(name.as_ptr(), &attributes) } == 0 {
        let error = io::Error::last_os_error();
        if !allow_existing || error.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
            return Err(error);
        }
    }
    validate(path)
}

pub(super) fn provision(path: &Path) -> io::Result<()> {
    create(path, true)
}

pub(super) fn create_new(path: &Path) -> io::Result<()> {
    create(path, false)
}

pub(super) fn validate(path: &Path) -> io::Result<()> {
    validate_plain(path, true)?;
    let expected = Descriptor::expected()?;
    let mut expected_owner = null_mut();
    let mut owner_defaulted = 0;
    let mut acl_present = 0;
    let mut acl_defaulted = 0;
    let mut expected_acl = null_mut();
    if unsafe {
        GetSecurityDescriptorOwner(expected.0, &mut expected_owner, &mut owner_defaulted) == 0
            || GetSecurityDescriptorDacl(
                expected.0,
                &mut acl_present,
                &mut expected_acl,
                &mut acl_defaulted,
            ) == 0
    } {
        return Err(io::Error::last_os_error());
    }

    let mut actual = Descriptor(null_mut());
    let mut owner = null_mut();
    let mut acl = null_mut();
    let name = wide(path.as_os_str());
    let error = unsafe {
        GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut actual.0,
        )
    };
    if error != 0 {
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    let mut control = 0;
    let mut revision = 0;
    if unsafe { GetSecurityDescriptorControl(actual.0, &mut control, &mut revision) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if owner.is_null()
        || unsafe { EqualSid(owner, expected_owner) == 0 }
        || control & SE_DACL_PROTECTED == 0
        || !same_acl(expected_acl, acl)?
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "Backstage directory has unexpected ownership or permissions at {}",
                path.display()
            ),
        ));
    }
    Ok(())
}

/// The file is opened without following a reparse point and with no other
/// writer or delete access sharing. Inspect the locked object itself.
pub(super) fn validate_image(file: &fs::File) -> io::Result<()> {
    let denied = || {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Backstage executable is not a protected plain file",
        )
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(denied());
    }
    let mut descriptor = Descriptor(null_mut());
    let mut owner = null_mut();
    let mut acl = null_mut();
    let error = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut descriptor.0,
        )
    };
    if error != 0 {
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    if !machine_principal(owner) || acl.is_null() {
        return Err(denied());
    }
    const READ_EXECUTE: u32 =
        FILE_GENERIC_READ | FILE_GENERIC_EXECUTE | GENERIC_READ | GENERIC_EXECUTE;
    for index in 0..u32::from(unsafe { (*acl).AceCount }) {
        let mut raw = null_mut();
        if unsafe { GetAce(acl, index, &mut raw) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let header = unsafe { &*raw.cast::<ACE_HEADER>() };
        match u32::from(header.AceType) {
            ACCESS_DENIED_ACE_TYPE => {}
            ACCESS_ALLOWED_ACE_TYPE => {
                if usize::from(header.AceSize) < size_of::<ACCESS_ALLOWED_ACE>() {
                    return Err(denied());
                }
                let ace = unsafe { &*raw.cast::<ACCESS_ALLOWED_ACE>() };
                let sid = (&raw const ace.SidStart).cast_mut().cast();
                if u32::from(header.AceFlags) & INHERIT_ONLY_ACE == 0
                    && ace.Mask & !READ_EXECUTE != 0
                    && !machine_principal(sid)
                {
                    return Err(denied());
                }
            }
            _ => return Err(denied()),
        }
    }
    Ok(())
}

fn machine_principal(sid: PSID) -> bool {
    !sid.is_null()
        && unsafe {
            IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
                || IsWellKnownSid(sid, WinLocalSystemSid) != 0
        }
}

fn same_acl(expected: *const ACL, actual: *const ACL) -> io::Result<bool> {
    if actual.is_null() || unsafe { (*actual).AceCount != (*expected).AceCount } {
        return Ok(false);
    }
    for index in 0..u32::from(unsafe { (*expected).AceCount }) {
        let mut reference = null_mut();
        let mut current = null_mut();
        if unsafe {
            GetAce(expected, index, &mut reference) == 0 || GetAce(actual, index, &mut current) == 0
        } {
            return Err(io::Error::last_os_error());
        }
        let bytes = |ace: *const c_void| {
            let size = unsafe { (*ace.cast::<ACE_HEADER>()).AceSize };
            unsafe { std::slice::from_raw_parts(ace.cast::<u8>(), usize::from(size)) }
        };
        if bytes(reference) != bytes(current) {
            return Ok(false);
        }
    }
    Ok(true)
}
