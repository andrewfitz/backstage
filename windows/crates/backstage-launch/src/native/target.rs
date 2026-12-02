use super::*;
use quick_xml::{Reader, XmlVersion, events::Event};
use std::env;
use windows_sys::Win32::Storage::FileSystem::GetBinaryTypeW;
use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
use windows_sys::Win32::System::LibraryLoader::*;
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;

const FORWARDERS: &[&str] = &[
    "arc",
    "brave",
    "chrome",
    "chromium",
    "code",
    "code-insiders",
    "cursor",
    "devenv",
    "excel",
    "firefox",
    "floorp",
    "librewolf",
    "microsoftedge",
    "msaccess",
    "msedge",
    "msedge_proxy",
    "msteams",
    "notion",
    "olk",
    "onenote",
    "opera",
    "outlook",
    "powerpnt",
    "safari",
    "seamonkey",
    "slack",
    "teams",
    "thunderbird",
    "tor",
    "vivaldi",
    "waterfox",
    "whatsapp",
    "winword",
    "zen",
];

pub fn resolve(
    target: &OsStr,
    cwd: &Path,
    caller_path: Option<&OsStr>,
) -> Result<Target, LaunchError> {
    wide(target)?;
    let spelling = target.to_string_lossy();
    if spelling.is_empty() {
        return Err(LaunchError::Invalid("empty launch target".into()));
    }
    let name = spelling.to_ascii_lowercase();
    if name.starts_with("shell:appsfolder")
        || name.starts_with("ms-appx:")
        || (!name.contains(['/', '\\', ':']) && name.contains('_') && name.contains('!'))
    {
        return Ok(Target::Packaged(target.to_owned()));
    }
    if name.split_once(':').is_some_and(|(scheme, _)| {
        scheme.len() > 1
            && scheme.bytes().enumerate().all(|(index, c)| {
                c.is_ascii_alphabetic()
                    || (index != 0 && (c.is_ascii_digit() || b"+-.".contains(&c)))
            })
    }) {
        return Ok(Target::Association(target.to_owned()));
    }

    let path = Path::new(target);
    let explicit = path.components().count() > 1 || spelling.contains(['/', '\\', ':']);
    if explicit
        && !path.is_absolute()
        && matches!(
            path.components().next(),
            Some(std::path::Component::Prefix(_) | std::path::Component::RootDir)
        )
    {
        return Err(LaunchError::Invalid(
            "use an absolute path with a drive letter or a path relative to the working directory"
                .into(),
        ));
    }
    let extension = path
        .extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase());
    if extension.as_ref().is_some_and(|ext| ext != "exe") {
        if matches!(
            extension.as_deref(),
            Some("appx" | "appxbundle" | "msix" | "msixbundle")
        ) {
            return Ok(Target::Packaged(cwd.join(path).into_os_string()));
        }
        return Ok(Target::Association(cwd.join(path).into_os_string()));
    }
    let try_path = |mut candidate: PathBuf| {
        if extension.is_none() {
            candidate.set_extension("exe");
        }
        if within_named_directory(&candidate, &["windowsapps", "modifiablewindowsapps"])
            && candidate.is_file()
        {
            return Some(candidate);
        }
        candidate.canonicalize().ok().filter(|path| path.is_file())
    };
    let found = if explicit {
        try_path(cwd.join(path))
    } else {
        caller_path
            .into_iter()
            .flat_map(env::split_paths)
            .filter(|directory| directory.is_absolute())
            .find_map(|directory| try_path(directory.join(path)))
            .or_else(|| app_paths(path))
    };
    if let Some(executable) = found {
        if within_named_directory(&executable, &["windowsapps", "modifiablewindowsapps"]) {
            return Ok(Target::Packaged(executable.into_os_string()));
        }
        return Ok(Target::Executable(executable));
    }
    if extension.is_none() && cwd.join(path).is_file() {
        return Ok(Target::Association(cwd.join(path).into_os_string()));
    }
    Err(LaunchError::Invalid(format!(
        "executable not found: {spelling}"
    )))
}

fn app_paths(name: &Path) -> Option<PathBuf> {
    use windows_sys::Win32::System::Registry::*;
    let mut name = name.to_path_buf();
    name.set_extension("exe");
    let mut subkey = OsString::from(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\");
    subkey.push(name.as_os_str());
    let subkey = wide(&subkey).ok()?;
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let mut value = vec![0u16; 32768];
        let mut bytes = (value.len() * size_of::<u16>()) as u32;
        let status = unsafe {
            RegGetValueW(
                root,
                subkey.as_ptr(),
                null(),
                RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
                null_mut(),
                value.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if status != ERROR_SUCCESS {
            continue;
        }
        let candidate = PathBuf::from(OsString::from_wide(nul_trim(&value)));
        if candidate.is_absolute()
            && let Ok(path) = candidate.canonicalize()
            && path.is_file()
        {
            return Some(path);
        }
    }
    None
}

pub fn classify(
    executable: &Path,
    project_root: Option<&Path>,
    hook_allowed: bool,
    hook: Option<&dyn Hook>,
) -> Result<Eligibility, LaunchError> {
    preflight(executable)?;
    if hook_allowed
        && project_root.is_some_and(|root| is_dev_path(executable, root))
        && let Some(hook) = hook
        && hook.eligible(executable)?
    {
        return Ok(Eligibility::Hooked);
    }
    if same_executable_running(executable, None)? {
        return Ok(Eligibility::IsolatedOnly(
            "another instance of this executable is already running",
        ));
    }
    Ok(Eligibility::BestEffort)
}

pub fn preflight(executable: &Path) -> Result<(), LaunchError> {
    let name = executable
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    if within_named_directory(executable, &["windowsapps", "modifiablewindowsapps"]) {
        return Err(LaunchError::Refused("packaged apps require isolated mode"));
    }
    if FORWARDERS.contains(&name.as_str()) {
        return Err(LaunchError::Refused(
            "this application is known to forward to another instance",
        ));
    }
    let image = wide(executable.as_os_str())?;
    let mut kind = 0;
    checked(
        unsafe { GetBinaryTypeW(image.as_ptr(), &mut kind) },
        "read executable format",
    )?;
    if ![0, 6].contains(&kind) {
        return Err(LaunchError::Refused(
            "this executable format requires isolated mode",
        ));
    }
    if requires_elevation(&image)? {
        return Err(LaunchError::Refused(
            "elevated or UIAccess applications require isolated mode",
        ));
    }
    Ok(())
}

fn within_named_directory(path: &Path, names: &[&str]) -> bool {
    path.parent().is_some_and(|parent| {
        parent.components().any(|component| {
            names
                .iter()
                .any(|name| component.as_os_str().eq_ignore_ascii_case(name))
        })
    })
}

pub fn is_dev_path(executable: &Path, project_root: &Path) -> bool {
    let Ok(root) = project_root.canonicalize() else {
        return false;
    };
    executable.strip_prefix(root).is_ok_and(|relative| {
        !within_named_directory(
            relative,
            &[
                ".cache",
                ".cargo",
                ".git",
                ".gradle",
                ".nuget",
                ".pnpm",
                ".pnpm-store",
                ".tox",
                ".venv",
                ".yarn",
                "node_modules",
                "packages",
                "site-packages",
                "vendor",
                "venv",
            ],
        )
    })
}

fn requires_elevation(image: &[u16]) -> Result<bool, LaunchError> {
    // Loading an image resource maps bytes without running code, resolving imports or calling DllMain.
    let module = unsafe {
        LoadLibraryExW(
            image.as_ptr(),
            null_mut(),
            LOAD_LIBRARY_AS_IMAGE_RESOURCE | LOAD_LIBRARY_AS_DATAFILE_EXCLUSIVE,
        )
    };
    if module.is_null() {
        return Err(system("read executable manifest"));
    }
    let result = executable_manifest_elevation(module);
    unsafe { FreeLibrary(module) };
    result
}

fn executable_manifest_elevation(module: HMODULE) -> Result<bool, LaunchError> {
    let resource = unsafe { FindResourceW(module, 1 as _, RT_MANIFEST) };
    if resource.is_null() {
        let source = io::Error::last_os_error();
        return match source.raw_os_error() {
            Some(code) if (1812..=1815).contains(&code) => Ok(false),
            _ => Err(LaunchError::System {
                operation: "find executable manifest",
                source,
            }),
        };
    }
    let size = unsafe { SizeofResource(module, resource) };
    let loaded = unsafe { LoadResource(module, resource) };
    let manifest = unsafe { LockResource(loaded) };
    if size == 0 || manifest.is_null() {
        return Err(LaunchError::Refused(
            "the executable manifest cannot be inspected",
        ));
    }
    let bytes = unsafe { std::slice::from_raw_parts(manifest.cast::<u8>(), size as usize) };
    let refused = || LaunchError::Refused("the executable manifest cannot be inspected");
    let document = if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        let mut pairs = bytes[2..].chunks_exact(2);
        let units: Vec<_> = pairs
            .by_ref()
            .map(|chunk| {
                let pair = [chunk[0], chunk[1]];
                if bytes[0] == 0xff {
                    u16::from_le_bytes(pair)
                } else {
                    u16::from_be_bytes(pair)
                }
            })
            .collect();
        if !pairs.remainder().is_empty() {
            return Err(refused());
        }
        String::from_utf16(&units).map_err(|_| refused())?
    } else {
        std::str::from_utf8(bytes)
            .map_err(|_| refused())?
            .to_owned()
    };
    let mut reader = Reader::from_str(document.trim_end_matches('\0'));
    loop {
        match reader.read_event().map_err(|_| refused())? {
            Event::Eof => return Ok(false),
            Event::Start(element) | Event::Empty(element)
                if element.local_name().as_ref() == b"requestedExecutionLevel" =>
            {
                let mut as_invoker = false;
                for attr in element.attributes() {
                    let attr = attr.map_err(|_| refused())?;
                    let value = attr
                        .decoded_and_normalized_value(XmlVersion::Implicit1_0, reader.decoder())
                        .map_err(|_| refused())?;
                    match attr.key.local_name().as_ref() {
                        b"level" => as_invoker = value == "asInvoker",
                        b"uiAccess" if !value.eq_ignore_ascii_case("false") => return Ok(true),
                        _ => {}
                    }
                }
                if !as_invoker {
                    return Ok(true);
                }
            }
            _ => {}
        }
    }
}

pub fn same_executable_running(
    executable: &Path,
    managed_job: Option<HANDLE>,
) -> Result<bool, LaunchError> {
    // A differently cased path or hard link can refer to the same image.
    let file = std::fs::File::open(executable).map_err(|source| LaunchError::System {
        operation: "open executable",
        source,
    })?;
    let identity = file_identity(&file)?;
    let snapshot = Handle::new(
        unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) },
        "enumerate processes",
    )?;
    let mut session = 0;
    checked(
        unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) },
        "identify launch session",
    )?;
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    checked(
        unsafe { Process32FirstW(snapshot.raw(), &mut entry) },
        "read process snapshot",
    )?;
    loop {
        let basename = OsString::from_wide(nul_trim(&entry.szExeFile));
        let matching_name = executable
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(&basename));
        let mut candidate_session = 0;
        let same_session = entry.th32ProcessID != 0
            && unsafe { ProcessIdToSessionId(entry.th32ProcessID, &mut candidate_session) } != 0
            && candidate_session == session;
        if same_session {
            let process =
                unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, entry.th32ProcessID) };
            if let Ok(process) = Handle::new(process, "open candidate process") {
                let mut path = vec![0; 32768];
                let mut size = path.len() as u32;
                if unsafe {
                    QueryFullProcessImageNameW(process.raw(), 0, path.as_mut_ptr(), &mut size)
                } != 0
                {
                    let candidate = PathBuf::from(OsString::from_wide(&path[..size as usize]));
                    let same = std::fs::File::open(&candidate)
                        .ok()
                        .and_then(|file| file_identity(&file).ok())
                        .map_or(matching_name, |other| other == identity);
                    if same {
                        let mut member = 0;
                        if let Some(job) = managed_job {
                            checked(
                                unsafe { IsProcessInJob(process.raw(), job, &mut member) },
                                "check launch job membership",
                            )?;
                        }
                        if member == 0 {
                            return Ok(true);
                        }
                    }
                } else if matching_name {
                    return Ok(true);
                }
            } else if matching_name {
                return Ok(true);
            }
        }
        if unsafe { Process32NextW(snapshot.raw(), &mut entry) } == 0 {
            let error = system("continue process snapshot");
            if matches!(&error, LaunchError::System { source, .. } if source.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32))
            {
                return Ok(false);
            }
            return Err(error);
        }
    }
}

fn file_identity(file: &std::fs::File) -> Result<(u32, u64), LaunchError> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    checked(
        unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) },
        "identify executable",
    )?;
    Ok((
        info.dwVolumeSerialNumber,
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_each_bare_name_using_the_callers_path() {
        let directory =
            env::temp_dir().join(format!("backstage-resolve-test-{}", std::process::id()));
        let first = directory.join("first");
        let second = directory.join("second");
        let workspace = directory.join("cwd");
        for directory in [&first, &second, &workspace] {
            std::fs::create_dir_all(directory).unwrap();
            std::fs::write(directory.join("backstage-path-fixture.exe"), b"").unwrap();
        }
        let name = OsStr::new("backstage-path-fixture");
        for root in [&first, &second] {
            let path = root
                .join("backstage-path-fixture.exe")
                .canonicalize()
                .unwrap();
            assert_eq!(
                resolve(name, &workspace, Some(root.as_os_str())).unwrap(),
                Target::Executable(path)
            );
        }
        assert_eq!(
            resolve(
                OsStr::new(r".\backstage-path-fixture"),
                &workspace,
                Some(first.as_os_str())
            )
            .unwrap(),
            Target::Executable(
                workspace
                    .join("backstage-path-fixture.exe")
                    .canonicalize()
                    .unwrap()
            )
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn known_forwarder_is_ineligible_without_a_process_or_file_lookup() {
        assert!(matches!(
            crate::classify(
                &Target::Executable(PathBuf::from(r"C:\Missing\Chrome.exe")),
                None,
                false,
                None
            ),
            Ok(Eligibility::IsolatedOnly(_))
        ));
    }
}
