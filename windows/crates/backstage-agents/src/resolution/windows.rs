use super::pe_subsystem;
use crate::classifier::{Executable, Shell};
use std::cell::RefCell;
use std::collections::HashMap;
use std::env;
use std::fs::{self, Metadata, OpenOptions};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::{Duration, Instant};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, GetDriveTypeW,
};

const SEARCH_BUDGET: Duration = Duration::from_millis(12);
const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD;.VBS;.VBE;.JS;.JSE;.WSF;.WSH;.MSC";

pub(crate) struct Resolver {
    cwd: Option<PathBuf>,
    current_binary: Option<PathBuf>,
    path: Vec<PathBuf>,
    extensions: Vec<String>,
    search_cwd: bool,
    deadline: Instant,
    directories: RefCell<HashMap<PathBuf, bool>>,
}

impl Resolver {
    pub(crate) fn new() -> Self {
        Self {
            cwd: env::current_dir().ok(),
            current_binary: env::current_exe().ok(),
            path: env::var_os("PATH")
                .map(|value| env::split_paths(&value).collect())
                .unwrap_or_default(),
            extensions: env::var("PATHEXT")
                .unwrap_or_else(|_| DEFAULT_PATHEXT.to_owned())
                .split(';')
                .filter(|part| {
                    part.starts_with('.') && part[1..].chars().all(|c| c.is_ascii_alphanumeric())
                })
                .map(str::to_owned)
                .collect(),
            search_cwd: env::var_os("NoDefaultCurrentDirectoryInExePath").is_none(),
            deadline: Instant::now() + SEARCH_BUDGET,
            directories: RefCell::new(HashMap::new()),
        }
    }

    pub(crate) fn resolve(
        &self,
        word: &str,
        shell: Shell,
        cwd: Option<&Path>,
    ) -> Option<Executable> {
        let checked = word.strip_prefix(r"\\?\").unwrap_or(word);
        if expired(self.deadline)
            || checked.is_empty()
            || checked.len() > 32_767
            || checked.contains(['\0', '*', '?', '"', '<', '>', '|'])
        {
            return None;
        }
        let path = if shell == Shell::Posix {
            windows_path(word)
        } else {
            PathBuf::from(word)
        };
        let cwd = cwd
            .filter(|directory| directory.is_absolute())
            .or(self.cwd.as_deref());
        if path.is_absolute() {
            return self.probe(&path, shell).flatten();
        }
        if word.contains(['\\', '/', ':']) {
            return self.probe(&cwd?.join(path), shell).flatten();
        }
        if builtin(word, shell) {
            return None;
        }
        let local = cwd.filter(|_| self.search_cwd && shell == Shell::Cmd);
        local
            .into_iter()
            .chain(self.path.iter().map(PathBuf::as_path))
            .find_map(|directory| {
                let directory = if directory.is_absolute() {
                    directory.to_owned()
                } else {
                    cwd?.join(directory)
                };
                self.probe(&directory.join(&path), shell)
            })
            .flatten()
    }

    // The outer option signals a match even if the file is a script or unreadable as PE.
    fn probe(&self, path: &Path, shell: Shell) -> Option<Option<Executable>> {
        let parent = path.parent()?;
        let name = path.file_name()?.to_str()?;
        if !self.local_directory(parent) || !valid_name(name) {
            return None;
        }
        let has_extension = path.extension().is_some();
        if (has_extension || shell == Shell::Posix)
            && let Some(matched) = self.existing_file(path)
        {
            return Some(matched);
        }
        if has_extension && shell != Shell::PowerShell {
            return None;
        }
        let shell_extensions: &[&str] = match shell {
            Shell::Posix => &[".exe"],
            Shell::PowerShell => &[".ps1"],
            Shell::Cmd => &[],
        };
        shell_extensions
            .iter()
            .copied()
            .chain(
                self.extensions
                    .iter()
                    .map(String::as_str)
                    .filter(|_| shell != Shell::Posix),
            )
            .find_map(|extension| {
                self.existing_file(&path.with_file_name(format!("{name}{extension}")))
            })
            .or_else(|| {
                if shell == Shell::PowerShell && !has_extension {
                    self.existing_file(path)
                } else {
                    None
                }
            })
    }

    fn existing_file(&self, path: &Path) -> Option<Option<Executable>> {
        if expired(self.deadline) {
            return None;
        }
        let metadata = fs::symlink_metadata(path).ok()?;
        if !metadata.is_file() && is_regular(&metadata) {
            return None;
        }
        let extension = path.extension().and_then(|part| part.to_str());
        if extension.is_some_and(|part| {
            !part.eq_ignore_ascii_case("exe") && !part.eq_ignore_ascii_case("com")
        }) {
            return Some(None);
        }
        let executable = if is_regular(&metadata) {
            self.classify_file(path)
        } else {
            self.local_link_target(path, metadata)
                .and_then(|target| self.classify_file(&target))
        };
        Some(executable)
    }

    fn local_link_target(&self, path: &Path, mut metadata: Metadata) -> Option<PathBuf> {
        let mut target = path.to_owned();
        // Read a file symlink itself before considering its target. Junctions,
        // app aliases and remote filesystem paths stay outside the search.
        for _ in 0..4 {
            if expired(self.deadline) || !metadata.file_type().is_symlink() {
                return None;
            }
            let link = fs::read_link(&target).ok()?;
            let resolved = if link.is_absolute() {
                link
            } else {
                target.parent()?.join(link)
            };
            if !self.local_directory(resolved.parent()?)
                || !valid_name(resolved.file_name()?.to_str()?)
            {
                return None;
            }
            metadata = fs::symlink_metadata(&resolved).ok()?;
            if is_regular(&metadata) {
                return metadata.is_file().then_some(resolved);
            }
            target = resolved;
        }
        None
    }

    fn classify_file(&self, path: &Path) -> Option<Executable> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .ok()?;
        if !file
            .metadata()
            .is_ok_and(|meta| is_regular(&meta) && meta.is_file())
        {
            return None;
        }
        let subsystem = pe_subsystem(&file)?;
        if subsystem == Executable::Gui && self.is_installed(path) {
            return Some(Executable::InstalledBackstage);
        }
        Some(subsystem)
    }

    fn is_installed(&self, path: &Path) -> bool {
        let Some(binary) = self.current_binary.as_deref() else {
            return false;
        };
        let Some(name) = path.file_name().and_then(|part| part.to_str()) else {
            return false;
        };
        if !matches!(
            name.to_ascii_lowercase().as_str(),
            "backstage.exe"
                | "backstage-tray.exe"
                | "backstage-viewer.exe"
                | "backstage-stage.exe"
                | "backstage-setup.exe"
        ) {
            return false;
        }
        if !binary
            .parent()
            .is_some_and(|parent| self.local_directory(parent))
        {
            return false;
        }
        let resolved = fs::canonicalize(path).ok();
        let binary = fs::canonicalize(binary).ok();
        resolved
            .as_deref()
            .zip(binary.as_deref())
            .is_some_and(|(path, binary)| path.parent() == binary.parent())
    }

    fn local_directory(&self, path: &Path) -> bool {
        let mut pending = Vec::new();
        let mut directories = self.directories.borrow_mut();
        let mut safe = false;
        for directory in path.ancestors() {
            if expired(self.deadline) {
                return false;
            }
            if let Some(checked) = directories.get(directory) {
                safe = *checked;
                break;
            }
            pending.push(directory);
        }
        for directory in pending.into_iter().rev() {
            safe = if directory.parent().is_some() {
                safe && !expired(self.deadline)
                    && directory
                        .file_name()
                        .is_none_or(|name| name.to_str().is_some_and(valid_name))
                    && fs::symlink_metadata(directory)
                        .is_ok_and(|meta| is_regular(&meta) && meta.is_dir())
            } else {
                local_drive(directory)
            };
            directories.insert(directory.to_owned(), safe);
        }
        safe
    }
}

fn expired(deadline: Instant) -> bool {
    Instant::now() >= deadline
}

fn is_regular(meta: &Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
}

fn local_drive(path: &Path) -> bool {
    let mut components = path.components();
    let drive = match components.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => drive,
            _ => return false,
        },
        _ => return false,
    };
    if components.next() != Some(Component::RootDir) || components.next().is_some() {
        return false;
    }
    let root = [u16::from(drive), b':' as u16, b'\\' as u16, 0];
    // SAFETY: root is a NUL-terminated, drive-qualified local root string.
    matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3 | 5 | 6)
}

fn valid_name(name: &str) -> bool {
    if name.contains(':') || name.ends_with([' ', '.']) {
        return false;
    }
    // Device names can open a stream instead of a file, even with an extension.
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "CONIN$" | "CONOUT$" | "PRN" | "AUX" | "NUL"
    ) && !["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    })
}

fn windows_path(word: &str) -> PathBuf {
    // Git Bash uses /c/ as a spelling of C:\. Preserve Windows paths and relative paths.
    let bytes = word.as_bytes();
    if matches!(bytes, [b'/', letter, b'/', ..] if letter.is_ascii_alphabetic()) {
        return PathBuf::from(format!(
            "{}:\\{}",
            char::from(bytes[1]),
            word[3..].replace('/', "\\")
        ));
    }
    PathBuf::from(word)
}

fn builtin(word: &str, shell: Shell) -> bool {
    match shell {
        Shell::Cmd => matches!(
            word.to_ascii_lowercase().as_str(),
            "call"
                | "cd"
                | "chdir"
                | "cls"
                | "copy"
                | "del"
                | "dir"
                | "echo"
                | "exit"
                | "for"
                | "if"
                | "md"
                | "mkdir"
                | "move"
                | "popd"
                | "pushd"
                | "rd"
                | "rem"
                | "ren"
                | "set"
                | "setlocal"
                | "type"
        ),
        Shell::PowerShell => matches!(
            word.to_ascii_lowercase().as_str(),
            "cd" | "cls"
                | "copy"
                | "del"
                | "dir"
                | "echo"
                | "exit"
                | "ls"
                | "md"
                | "mkdir"
                | "move"
                | "popd"
                | "pushd"
                | "pwd"
                | "rd"
                | "rm"
                | "type"
        ),
        Shell::Posix => matches!(
            word,
            "." | ":"
                | "cd"
                | "echo"
                | "exit"
                | "false"
                | "printf"
                | "pwd"
                | "read"
                | "set"
                | "test"
                | "true"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolution::tests::pe;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root =
                env::temp_dir().join(format!("backstage-pe-{}-{timestamp}", std::process::id()));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn filesystem_resolution_uses_shell_search_order_and_real_pe_headers() {
        let root = Scratch::new();
        let project = root.0.join("Project");
        let path = root.0.join("Path");
        fs::create_dir(&project).unwrap();
        fs::create_dir(&path).unwrap();
        fs::write(project.join("Fixture.exe"), pe(0x20b, 2)).unwrap();
        fs::write(project.join("backstage-tray.exe"), pe(0x20b, 2)).unwrap();
        fs::write(path.join("Fixture.exe"), pe(0x20b, 3)).unwrap();
        let resolve = Resolver {
            cwd: Some(project.clone()),
            current_binary: None,
            path: vec![path],
            extensions: vec![".EXE".to_owned(), ".CMD".to_owned()],
            search_cwd: true,
            deadline: Instant::now() + Duration::from_secs(2),
            directories: RefCell::new(HashMap::new()),
        };
        assert_eq!(
            resolve.resolve("FIXTURE", Shell::Cmd, None),
            Some(Executable::Gui)
        );
        assert_eq!(
            resolve.resolve("FIXTURE", Shell::PowerShell, None),
            Some(Executable::Console)
        );
        assert_eq!(
            resolve.resolve("FIXTURE", Shell::Posix, None),
            Some(Executable::Console)
        );
        assert_eq!(
            resolve.resolve(r".\Fixture.exe", Shell::PowerShell, None),
            Some(Executable::Gui)
        );
        assert_eq!(
            resolve.resolve(r".\backstage-tray.exe", Shell::PowerShell, None),
            Some(Executable::Gui)
        );
        assert_eq!(
            resolve.resolve(r"\\fixture.invalid\share\Fixture.exe", Shell::Cmd, None),
            None
        );
    }

    #[test]
    fn local_disk_spellings_and_device_names() {
        assert_eq!(
            windows_path("/c/Program Files/Fixture.exe"),
            Path::new(r"c:\Program Files\Fixture.exe")
        );
        assert!(valid_name("Fixture App.exe"));
        for name in ["NUL.exe", "COM1.exe", "LPT²", "AUX", "Fixture.exe:Stream"] {
            assert!(!valid_name(name));
        }
    }
}
