use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::{Edits, FileId, InstallError, Manifest, Result, error, path_error};

const STATE_LOCK: &str = "agent-install.lock";
const PENDING: &str = "agent-install.pending.json";

#[cfg(not(windows))]
const PROFILE_LOCK: &str = ".backstage-agent-install.lock";

pub(super) struct Paths {
    pub profile: PathBuf,
    state: PathBuf,
}

pub(super) struct Locks {
    _profile: ProfileLock,
    _state: File,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Change {
    pub file: FileId,
    pub target: PathBuf,
    pub before: Option<Vec<u8>>,
    pub after: Option<Vec<u8>>,
}

#[derive(Deserialize, Serialize)]
struct Journal {
    version: u8,
    profile: PathBuf,
    created: Vec<PathBuf>,
    attempted: usize,
    changes: Vec<Change>,
}

impl Paths {
    pub fn open(profile: &Path, state: &Path, create: bool) -> Result<Option<(Self, Locks)>> {
        if create {
            fs::create_dir_all(state).map_err(|cause| path_error(state, cause))?;
        } else if metadata(&state.join(FileId::Manifest.relative()))?.is_none()
            && metadata(&state.join(PENDING))?.is_none()
        {
            return Ok(None);
        }
        let profile = canonical(profile)?;
        let state = canonical(state)?;
        let profile_lock = profile_lock(&profile)?;
        let state_lock = lock(&state.join(STATE_LOCK))?;
        let paths = Self { profile, state };
        paths.recover()?;
        Ok(Some((
            paths,
            Locks {
                _profile: profile_lock,
                _state: state_lock,
            },
        )))
    }

    pub fn target(&self, file: FileId) -> Result<PathBuf> {
        let root = if file == FileId::Manifest {
            &self.state
        } else {
            &self.profile
        };
        let relative = Path::new(file.relative());
        let path = checked_parents(root, relative)?;
        let Some(meta) = metadata(&path)? else {
            return Ok(path);
        };
        if is_reparse(&meta) && (!file.merged() || !meta.is_symlink()) {
            return Err(path_error(
                &path,
                "this link or reparse point is under the user's control",
            ));
        }
        let target = canonical(&path)?;
        let meta = fs::metadata(&target).map_err(|cause| path_error(&target, cause))?;
        if !meta.is_file() || is_reparse(&meta) {
            return Err(path_error(&target, "expected a regular file"));
        }
        let state_file = [FileId::Manifest.relative(), PENDING, STATE_LOCK]
            .iter()
            .any(|name| self.state.join(name) == target);
        #[cfg(not(windows))]
        let state_file = state_file || self.profile.join(PROFILE_LOCK) == target;
        if file != FileId::Manifest && state_file {
            return Err(path_error(
                &path,
                "cannot use a Backstage state file as an agent config",
            ));
        }
        Ok(target)
    }

    pub fn read_manifest(&self) -> Result<(Edits<'_>, Option<Vec<u8>>)> {
        let path = self.target(FileId::Manifest)?;
        let bytes = read_regular(&path)?;
        let manifest = match bytes.as_deref() {
            Some(bytes) => {
                let manifest: Manifest =
                    serde_json::from_slice(bytes).map_err(|cause| path_error(&path, cause))?;
                if manifest.version != 1 || manifest.profile != self.profile {
                    return Err(path_error(
                        &path,
                        "ownership belongs to another profile or version",
                    ));
                }
                let invalid = manifest
                    .files
                    .iter()
                    .any(|(key, file)| *key == FileId::Manifest || !key.accepts(&file.content));
                if invalid
                    || !manifest
                        .directories
                        .iter()
                        .all(|dir| self.is_agent_directory(dir))
                {
                    return Err(path_error(&path, "invalid installation ownership"));
                }
                manifest
            }
            None => Manifest {
                version: 1,
                profile: self.profile.clone(),
                files: BTreeMap::new(),
                directories: BTreeSet::new(),
            },
        };
        Ok((
            Edits {
                paths: self,
                manifest,
                changes: Vec::new(),
            },
            bytes,
        ))
    }

    fn is_agent_directory(&self, dir: &Path) -> bool {
        dir != self.profile
            && dir.starts_with(&self.profile)
            && super::SURFACES.iter().any(|surface| {
                let skill = self.profile.join(surface.skill().relative());
                let hook = surface
                    .hook()
                    .map(|hook| self.profile.join(hook.relative()));
                skill.starts_with(dir) && skill != dir
                    || hook.is_some_and(|hook| hook.starts_with(dir) && hook != dir)
            })
            || dir == self.profile.join(".codex/rules")
    }

    pub fn commit(&self, mut edits: Edits<'_>, manifest_before: Option<Vec<u8>>) -> Result<()> {
        let mut created = BTreeSet::new();
        for change in &edits.changes {
            if change.after.is_none() {
                continue;
            }
            let mut parent = change.target.parent();
            while let Some(dir) = parent {
                if metadata(dir)?.is_some() {
                    break;
                }
                if !self.is_agent_directory(dir) {
                    return Err(path_error(dir, "the configuration parent no longer exists"));
                }
                created.insert(dir.to_owned());
                parent = dir.parent();
            }
        }
        edits.manifest.directories.extend(created.iter().cloned());
        let mut abandoned = Vec::new();
        edits.manifest.directories.retain(|dir| {
            let owned = edits
                .manifest
                .files
                .keys()
                .any(|file| self.profile.join(file.relative()).starts_with(dir));
            if !owned {
                abandoned.push(dir.clone());
            }
            owned
        });
        let manifest_after =
            if edits.manifest.files.is_empty() && edits.manifest.directories.is_empty() {
                None
            } else {
                Some(json_bytes(&edits.manifest)?)
            };
        if manifest_before != manifest_after {
            let file = FileId::Manifest;
            edits.changes.push(Change {
                file,
                target: self.target(file)?,
                before: manifest_before,
                after: manifest_after,
            });
        }
        if edits.changes.is_empty() {
            return Ok(());
        }

        self.validate_changes(&edits.changes, true)?;
        let mut planned_directories: Vec<_> = created.into_iter().collect();
        planned_directories.sort_by_key(|dir| dir.components().count());
        let mut journal = Journal {
            version: 1,
            profile: self.profile.clone(),
            created: Vec::new(),
            attempted: 0,
            changes: edits.changes,
        };
        let pending = self.state.join(PENDING);
        replace(&pending, false, Some(&json_bytes(&journal)?))?;

        let result = self.apply(&mut journal, &pending, planned_directories);
        if let Err(cause) = result {
            return match self.rollback(&journal, &pending) {
                Ok(()) => Err(cause),
                Err(rollback) => Err(error(format!(
                    "{cause}; installation recovery is pending: {rollback}"
                ))),
            };
        }
        abandoned.sort_by_key(|dir| std::cmp::Reverse(dir.components().count()));
        for dir in abandoned {
            self.remove_agent_directory(&dir);
        }
        Ok(())
    }

    fn apply(
        &self,
        journal: &mut Journal,
        pending: &Path,
        planned_directories: Vec<PathBuf>,
    ) -> Result<()> {
        for dir in planned_directories {
            let relative = dir
                .strip_prefix(&self.profile)
                .expect("validated directory path");
            checked_parents(&self.profile, relative)?;
            fs::create_dir(&dir).map_err(|cause| path_error(&dir, cause))?;
            journal.created.push(dir);
            replace(pending, true, Some(&json_bytes(journal)?))?;
        }
        for (index, change) in journal.changes.iter().enumerate() {
            let verify = || self.verify_change(change, &change.before);
            verify()?;
            // A crash can occur inside the filesystem call. Include this file in
            // recovery before attempting it, without enlisting untouched later files.
            journal.attempted = index + 1;
            if let Err(cause) = replace(pending, true, Some(&json_bytes(journal)?)) {
                journal.attempted = index;
                return Err(cause);
            }
            let result = replace_checked(
                &change.target,
                change.before.is_some(),
                change.before.as_deref(),
                change.after.as_deref(),
                verify,
            );
            if let Err(failure) = result {
                if failure.unchanged {
                    journal.attempted = index;
                    // The target was preserved. Keep it out of recovery even if
                    // reversing an earlier change needs another attempt.
                    if let Ok(bytes) = json_bytes(journal) {
                        let _ = replace(pending, true, Some(&bytes));
                    }
                }
                return Err(failure.cause);
            }
        }
        fs::remove_file(pending).map_err(|cause| path_error(pending, cause))
    }

    fn verify_change(&self, change: &Change, expected: &Option<Vec<u8>>) -> Result<()> {
        if self.target(change.file)? != change.target || read_regular(&change.target)? != *expected
        {
            return Err(path_error(
                &change.target,
                "configuration changed while Backstage was preparing the edit",
            ));
        }
        Ok(())
    }

    fn recover(&self) -> Result<()> {
        let pending = self.state.join(PENDING);
        if let Some(bytes) = read_regular(&pending)? {
            let journal: Journal =
                serde_json::from_slice(&bytes).map_err(|cause| path_error(&pending, cause))?;
            if journal.version != 1
                || journal.profile != self.profile
                || journal.attempted > journal.changes.len()
                || !journal
                    .created
                    .iter()
                    .all(|dir| self.is_agent_directory(dir))
            {
                return Err(path_error(&pending, "invalid installation journal"));
            }
            self.validate_changes(&journal.changes, false)?;
            self.rollback(&journal, &pending)?;
        }
        Ok(())
    }

    fn validate_changes(&self, changes: &[Change], confirm_targets: bool) -> Result<()> {
        let mut targets = BTreeSet::new();
        let mut files = BTreeSet::new();
        for change in changes {
            if (confirm_targets && self.target(change.file)? != change.target)
                || !files.insert(change.file)
                || !targets.insert(&change.target)
            {
                return Err(path_error(
                    &change.target,
                    "conflicting agent configuration path",
                ));
            }
        }
        Ok(())
    }

    fn rollback(&self, journal: &Journal, pending: &Path) -> Result<()> {
        let mut first_error = None;
        for change in journal.changes[..journal.attempted].iter().rev() {
            if let Err(cause) = self.rollback_change(change) {
                first_error.get_or_insert(cause);
            }
        }
        if let Some(cause) = first_error {
            return Err(cause);
        }
        for dir in journal.created.iter().rev() {
            self.remove_agent_directory(dir);
        }
        fs::remove_file(pending).map_err(|cause| path_error(pending, cause))
    }

    fn rollback_change(&self, change: &Change) -> Result<()> {
        if self.target(change.file)? != change.target {
            return Err(path_error(
                &change.target,
                "the configuration path changed during installation recovery",
            ));
        }
        let current = read_regular(&change.target)?;
        if current == change.before {
            return Ok(());
        }
        if current != change.after {
            return Err(path_error(
                &change.target,
                "configuration changed during installation recovery",
            ));
        }
        replace_checked(
            &change.target,
            current.is_some(),
            current.as_deref(),
            change.before.as_deref(),
            || self.verify_change(change, &current),
        )
        .map_err(|failure| failure.cause)
    }

    fn remove_agent_directory(&self, path: &Path) {
        if let Ok(relative) = path.strip_prefix(&self.profile)
            && checked_parents(&self.profile, relative).is_ok()
            && let Ok(Some(meta)) = metadata(path)
            && meta.is_dir()
            && !is_reparse(&meta)
        {
            let _ = fs::remove_dir(path);
        }
    }
}

fn checked_parents(root: &Path, relative: &Path) -> Result<PathBuf> {
    let mut path = root.to_owned();
    if let Some(parent) = relative.parent() {
        for item in parent.components() {
            path.push(item);
            if let Some(meta) = metadata(&path)?
                && (!meta.is_dir() || is_reparse(&meta))
            {
                return Err(path_error(
                    &path,
                    "expected a regular configuration directory",
                ));
            }
        }
    }
    path.push(
        relative
            .file_name()
            .expect("known config file has a leaf name"),
    );
    Ok(path)
}

fn canonical(path: &Path) -> Result<PathBuf> {
    fs::canonicalize(path).map_err(|cause| path_error(path, cause))
}

fn metadata(path: &Path) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(cause) if cause.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(cause) => Err(path_error(path, cause)),
    }
}

fn is_reparse(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        meta.is_symlink()
    }
}

pub(super) fn read_regular(path: &Path) -> Result<Option<Vec<u8>>> {
    let Some(meta) = metadata(path)? else {
        return Ok(None);
    };
    if !meta.is_file() || is_reparse(&meta) {
        return Err(path_error(path, "expected a regular file"));
    }
    fs::read(path)
        .map(Some)
        .map_err(|cause| path_error(path, cause))
}

fn lock(path: &Path) -> Result<File> {
    if let Some(meta) = metadata(path)?
        && (!meta.is_file() || is_reparse(&meta))
    {
        return Err(path_error(
            path,
            "expected a regular installation lock file",
        ));
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|cause| path_error(path, cause))?;
    file.lock().map_err(|cause| path_error(path, cause))?;
    Ok(file)
}

#[cfg(not(windows))]
type ProfileLock = File;

#[cfg(not(windows))]
fn profile_lock(profile: &Path) -> Result<ProfileLock> {
    lock(&profile.join(PROFILE_LOCK))
}

#[cfg(windows)]
struct ProfileLock(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for ProfileLock {
    fn drop(&mut self) {
        use windows_sys::Win32::{Foundation::CloseHandle, System::Threading::ReleaseMutex};
        // The guard stays on the thread that acquired the mutex.
        unsafe {
            ReleaseMutex(self.0);
            CloseHandle(self.0);
        }
    }
}

#[cfg(windows)]
fn profile_lock(profile: &Path) -> Result<ProfileLock> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0},
        System::Threading::{CreateMutexW, INFINITE, WaitForSingleObject},
    };

    // Name the mutex by canonical profile so multiple Backstage state directories and
    // Windows sessions serialize edits to the same profile without leaving a file in it.
    let hash = profile
        .to_string_lossy()
        .to_lowercase()
        .encode_utf16()
        .fold(0xcbf29ce484222325_u64, |hash, unit| {
            (hash ^ u64::from(unit)).wrapping_mul(0x100000001b3)
        });
    let name: Vec<_> = format!("Global\\BackstageAgentInstall-{hash:016x}")
        .encode_utf16()
        .chain([0])
        .collect();
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    if handle.is_null() {
        return Err(path_error(profile, io::Error::last_os_error()));
    }
    match unsafe { WaitForSingleObject(handle, INFINITE) } {
        WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(ProfileLock(handle)),
        _ => {
            let cause = io::Error::last_os_error();
            unsafe { CloseHandle(handle) };
            Err(path_error(profile, cause))
        }
    }
}

fn json_bytes(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(|cause| error(cause.to_string()))?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn replace(path: &Path, existed: bool, bytes: Option<&[u8]>) -> Result<()> {
    replace_checked(path, existed, None, bytes, || Ok(())).map_err(|failure| failure.cause)
}

#[derive(Debug)]
struct MutationError {
    cause: InstallError,
    unchanged: bool,
}

type MutationResult = std::result::Result<(), MutationError>;

fn unchanged(cause: InstallError) -> MutationError {
    MutationError {
        cause,
        unchanged: true,
    }
}

fn replace_checked(
    path: &Path,
    existed: bool,
    expected: Option<&[u8]>,
    bytes: Option<&[u8]>,
    verify: impl FnOnce() -> Result<()>,
) -> MutationResult {
    let Some(bytes) = bytes else {
        verify().map_err(unchanged)?;
        return remove_checked(path, expected);
    };
    let temporary = temporary_path(path, "tmp");
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temporary)
        .map_err(|cause| unchanged(path_error(&temporary, cause)))?;
    let staged = (|| {
        file.write_all(bytes)?;
        #[cfg(unix)]
        if existed {
            file.set_permissions(fs::metadata(path)?.permissions())?;
        }
        file.sync_all()
    })();
    drop(file);
    let result = staged
        .map_err(|cause| unchanged(path_error(path, cause)))
        .and_then(|()| verify().map_err(unchanged))
        .and_then(|()| replace_staged(&temporary, path, existed, expected, bytes));
    let _ = fs::remove_file(&temporary);
    result
}

fn temporary_path(path: &Path, extension: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    path.with_file_name(format!(
        ".backstage-install-{}-{seed:x}-{}.{extension}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

#[cfg(not(windows))]
fn replace_staged(
    source: &Path,
    target: &Path,
    existed: bool,
    _expected: Option<&[u8]>,
    _replacement: &[u8],
) -> MutationResult {
    let result = if existed {
        fs::rename(source, target)
    } else {
        fs::hard_link(source, target)
    };
    result.map_err(|cause| unchanged(path_error(target, cause)))
}

#[cfg(not(windows))]
fn remove_checked(path: &Path, _expected: Option<&[u8]>) -> MutationResult {
    fs::remove_file(path).map_err(|cause| unchanged(path_error(path, cause)))
}

#[cfg(windows)]
fn replace_staged(
    source: &Path,
    target: &Path,
    existed: bool,
    expected: Option<&[u8]>,
    replacement: &[u8],
) -> MutationResult {
    use std::ptr::null;
    use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;
    if !existed {
        return move_no_replace(source, target)
            .map_err(|cause| unchanged(path_error(target, cause)));
    }

    // ReplaceFile carries over the original ACL and file attributes. Supplying a backup
    // name captures the exact file replaced, including an edit after our last read.
    let backup = source.with_extension("previous");
    if metadata(&backup).map_err(unchanged)?.is_some() {
        return Err(unchanged(path_error(
            &backup,
            "replacement backup path is occupied",
        )));
    }
    let ok = unsafe {
        ReplaceFileW(
            wide_path(target).as_ptr(),
            wide_path(source).as_ptr(),
            wide_path(&backup).as_ptr(),
            0,
            null(),
            null(),
        )
    };
    if ok == 0 {
        let cause = path_error(target, io::Error::last_os_error());
        if backup.exists() {
            restore(&backup, target)?;
        }
        return Err(unchanged(cause));
    }

    if let Some(expected) = expected
        && let Err(cause) = verify_saved(target, &backup, expected)
    {
        let displaced = source.with_extension("displaced");
        move_no_replace(target, &displaced).map_err(|e| retained(target, &backup, e))?;
        if let Err(edit) = verify_saved(target, &displaced, replacement) {
            restore(&displaced, target)?;
            return Err(retained(target, &backup, edit));
        }
        restore(&backup, target)?;
        let _ = fs::remove_file(&displaced);
        return Err(unchanged(cause));
    }
    let _ = fs::remove_file(&backup);
    Ok(())
}

#[cfg(windows)]
fn remove_checked(path: &Path, expected: Option<&[u8]>) -> MutationResult {
    let saved = temporary_path(path, "deleted");
    move_no_replace(path, &saved).map_err(|cause| unchanged(path_error(path, cause)))?;
    let result = expected
        .map_or(Ok(()), |bytes| verify_saved(path, &saved, bytes))
        .and_then(|()| fs::remove_file(&saved).map_err(|cause| path_error(path, cause)));
    if let Err(cause) = result {
        restore(&saved, path)?;
        return Err(unchanged(cause));
    }
    Ok(())
}

#[cfg(windows)]
fn verify_saved(path: &Path, saved: &Path, expected: &[u8]) -> Result<()> {
    let actual = fs::read(saved).map_err(|cause| path_error(saved, cause))?;
    if actual == expected {
        Ok(())
    } else {
        Err(path_error(
            path,
            "configuration changed immediately before the edit",
        ))
    }
}

#[cfg(windows)]
fn restore(saved: &Path, target: &Path) -> MutationResult {
    move_no_replace(saved, target).map_err(|cause| retained(target, saved, cause))
}

#[cfg(windows)]
fn retained(target: &Path, saved: &Path, cause: impl std::fmt::Display) -> MutationError {
    MutationError {
        cause: path_error(
            target,
            format!("{cause}. The original was retained at {}", saved.display()),
        ),
        unchanged: false,
    }
}

#[cfg(windows)]
fn move_no_replace(source: &Path, target: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
    let ok = unsafe {
        MoveFileExW(
            wide_path(source).as_ptr(),
            wide_path(target).as_ptr(),
            MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(windows)]
fn wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

#[cfg(all(test, windows))]
#[test]
fn windows_edit_preserves_contents_changed_since_verification() {
    let fixture = super::tests::Fixture::new();
    let path = fixture.root.join("config.json");
    let concurrent_edit = b"external edit";
    fs::write(&path, concurrent_edit).unwrap();
    for replacement in [Some(b"new configuration".as_slice()), None] {
        let err = replace_checked(
            &path,
            true,
            Some(b"prior configuration"),
            replacement,
            || Ok(()),
        )
        .unwrap_err();
        assert!(err.unchanged, "{}", err.cause);
        assert!(err.cause.to_string().contains("configuration changed"));
        assert_eq!(fs::read(&path).unwrap(), concurrent_edit);
    }
}
