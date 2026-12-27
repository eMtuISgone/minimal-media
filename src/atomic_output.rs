//! Shared sibling-file staging for image saves and media exports.

use crate::library::FileVersion;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tracing::warn;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Reserve room for the suffix and extension even for names near NAME_MAX.
/// Only shorten the generated suggestion, never a user-entered destination.
pub(crate) fn copy_name(stem: &OsStr, suffix: &str, extension: Option<&OsStr>) -> OsString {
    let mut tail = OsString::from(suffix);
    if let Some(ext) = extension {
        tail.push(".");
        tail.push(ext);
    }
    let limit = 255usize.saturating_sub(tail.len());
    let mut name = if stem.len() > limit {
        let text = stem.to_string_lossy();
        OsString::from(&text[..text.floor_char_boundary(limit)])
    } else {
        stem.to_owned()
    };
    name.push(tail);
    name
}

pub(crate) fn temporary_path(destination: &Path) -> Result<PathBuf, String> {
    destination
        .file_name()
        .ok_or_else(|| "Destination path does not contain a filename.".to_string())?;
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    Ok(destination.with_file_name(format!(".mm-tmp-{}-{id}", std::process::id())))
}

pub(crate) struct TempFileGuard(Option<PathBuf>);

impl TempFileGuard {
    pub(crate) fn reserve(path: &Path) -> Result<Self, String> {
        Self::reserve_open(path).map(|(guard, _)| guard)
    }

    pub(crate) fn reserve_open(path: &Path) -> Result<(Self, fs::File), String> {
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options
            .open(path)
            .map_err(|error| format!("Could not reserve temporary output: {error}"))?;
        Ok((Self(Some(path.to_owned())), file))
    }

    pub(crate) fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            if let Err(error) = fs::remove_file(&path) {
                if error.kind() != io::ErrorKind::NotFound {
                    warn!(path = %path.display(), %error, "Could not remove temporary output");
                }
            }
        }
    }
}

pub(crate) fn commit(temp: &Path, destination: &Path, overwrite: bool) -> Result<(), String> {
    let expected = if overwrite {
        FileVersion::destination(destination)?
    } else {
        None
    };
    commit_if(temp, destination, expected, || Ok(()))
}

/// Decide cancellation only after the potentially long data sync. Once the
/// caller authorizes publication, cancellation can no longer win.
pub(crate) fn commit_if(
    temp: &Path,
    destination: &Path,
    expected: Option<FileVersion>,
    begin_publish: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let output = fs::OpenOptions::new()
        .write(true)
        .open(temp)
        .map_err(|error| format!("Could not open temporary output: {error}"))?;
    if output.metadata().map_err(|e| e.to_string())?.len() == 0 {
        return Err("Empty output. No file was replaced.".into());
    }
    output
        .sync_all()
        .map_err(|error| format!("Could not sync temporary output: {error}"))?;
    let existing = if expected.is_some() {
        match fs::symlink_metadata(destination) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(
                    "Cannot replace a symbolic link. Choose a regular file or a new name.".into(),
                )
            }
            Ok(meta) if meta.is_file() => Some(meta),
            Ok(_) => return Err("Destination must be a regular file.".into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(format!("Could not inspect destination: {error}")),
        }
    } else {
        None
    };
    begin_publish()?;
    #[cfg(unix)]
    if let Some(meta) = &existing {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        output
            .set_permissions(fs::Permissions::from_mode(mode))
            .and_then(|()| output.sync_all())
            .map_err(|error| format!("Could not preserve file permissions: {error}"))?;
    }
    drop(output);
    // Compare as late as possible. A concurrent rename after this check is
    // still possible on filesystems without conditional replacement.
    if expected.is_some() && FileVersion::destination(destination)? != expected {
        return Err(
            "Destination changed since confirmation. Choose a new name or confirm again.".into(),
        );
    }
    if existing.is_some() {
        fs::rename(temp, destination)
    } else {
        publish_new(temp, destination)
    }
    .map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            "Destination file already exists; overwrite was not confirmed.".to_string()
        } else {
            format!("Could not publish output: {error}")
        }
    })?;

    #[cfg(unix)]
    {
        let parent = destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        // The rename has already succeeded. Retrying it could replace a later save.
        if let Err(error) = fs::File::open(parent).and_then(|dir| dir.sync_all()) {
            warn!(%error, "Output saved but directory sync failed");
        }
    }
    Ok(())
}

// The existence check and publication must be a single filesystem operation.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn publish_new(temp: &Path, destination: &Path) -> io::Result<()> {
    use std::ffi::{c_char, c_int, c_uint, CString};
    use std::os::unix::ffi::OsStrExt;

    const AT_FDCWD: c_int = -100;
    const RENAME_NOREPLACE: c_uint = 1;
    unsafe extern "C" {
        fn renameat2(
            olddir: c_int,
            old: *const c_char,
            newdir: c_int,
            new: *const c_char,
            flags: c_uint,
        ) -> c_int;
    }
    let old = CString::new(temp.as_os_str().as_bytes())?;
    let new = CString::new(destination.as_os_str().as_bytes())?;
    // SAFETY: Both C strings live through this synchronous call, and both
    // directory arguments refer to the process working directory.
    let rc = unsafe {
        renameat2(
            AT_FDCWD,
            old.as_ptr(),
            AT_FDCWD,
            new.as_ptr(),
            RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn publish_new(temp: &Path, destination: &Path) -> io::Result<()> {
    // Fail safely on filesystems without hard links. A check followed by
    // rename could overwrite a file created while the encoder was running.
    fs::hard_link(temp, destination)?;
    if let Err(error) = fs::remove_file(temp) {
        warn!(%error, "Output saved but temporary link could not be removed");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_names_keep_complete_unicode_and_extension() {
        let stem = "ğ".repeat(125);
        let suggested = copy_name(OsStr::new(&stem), "_private_10", Some(OsStr::new("jpg")));
        assert!(suggested.len() <= 255);
        assert!(suggested.to_str().unwrap().ends_with("_private_10.jpg"));
        let target = PathBuf::from(format!("{stem}.jpg"));
        assert!(temporary_path(&target).unwrap().as_os_str().len() < 64);
    }

    #[test]
    fn empty_or_cancelled_publication_keeps_original() {
        let target = temporary_path(&std::env::temp_dir().join("target")).unwrap();
        let _target = TempFileGuard::reserve(&target).unwrap();
        fs::write(&target, b"original").unwrap();
        let temp = temporary_path(&target).unwrap();
        let _temp = TempFileGuard::reserve(&temp).unwrap();
        assert!(commit(&temp, &target, true).is_err());
        fs::write(&temp, b"replacement").unwrap();
        let result = commit_if(
            &temp,
            &target,
            FileVersion::destination(&target).unwrap(),
            || Err("cancel".into()),
        );
        assert_eq!(result.unwrap_err(), "cancel");
        assert_eq!(fs::read(target).unwrap(), b"original");
    }

    #[test]
    fn stale_overwrite_preserves_the_newer_file() {
        let path = temporary_path(&std::env::temp_dir().join("target")).unwrap();
        let _guard = TempFileGuard::reserve(&path).unwrap();
        fs::write(&path, b"approved").unwrap();
        let approved = FileVersion::destination(&path).unwrap();
        let tmp = temporary_path(&path).unwrap();
        let _temp = TempFileGuard::reserve(&tmp).unwrap();
        fs::write(&tmp, b"new").unwrap();
        fs::write(&path, b"concurrent save").unwrap();
        assert!(commit_if(&tmp, &path, approved, || Ok(())).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"concurrent save");
        fs::remove_file(&path).unwrap();
        assert!(commit_if(&tmp, &path, approved, || Ok(())).is_err());
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn private_staging_preserves_mode_and_refuses_symlink_overwrite() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let target = temporary_path(&std::env::temp_dir().join("target")).unwrap();
        let _target = TempFileGuard::reserve(&target).unwrap();
        fs::write(&target, b"original").unwrap();
        let link = temporary_path(&target).unwrap();
        symlink(&target, &link).unwrap();
        let _link = TempFileGuard(Some(link.clone()));
        for mode in [0o600, 0o640] {
            fs::set_permissions(&target, fs::Permissions::from_mode(mode)).unwrap();
            let temp = temporary_path(&target).unwrap();
            let mut guard = TempFileGuard::reserve(&temp).unwrap();
            assert_eq!(fs::metadata(&temp).unwrap().permissions().mode() & 0o077, 0);
            fs::write(&temp, b"new").unwrap();
            assert!(commit(&temp, &link, true).is_err());
            assert!(link.is_symlink());
            commit(&temp, &target, true).unwrap();
            guard.disarm();
            assert_eq!(
                fs::metadata(&target).unwrap().permissions().mode() & 0o777,
                mode
            );
        }
    }

    #[test]
    fn reservation_never_claims_or_deletes_an_existing_file() {
        let path = temporary_path(&std::env::temp_dir().join("mm-reserved.png")).unwrap();
        let guard = TempFileGuard::reserve(&path).unwrap();
        fs::write(&path, b"original").unwrap();
        assert!(TempFileGuard::reserve(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"original");
        drop(guard);
        assert!(!path.exists());
    }

    #[test]
    fn concurrent_publishers_cannot_replace_each_other() {
        let dest = temporary_path(&std::env::temp_dir().join("mm-concurrent.mp4")).unwrap();
        let _cleanup = TempFileGuard::reserve(&dest).unwrap();
        fs::remove_file(&dest).unwrap();
        let publish = |byte: u8| {
            let tmp = temporary_path(&dest).unwrap();
            let mut guard = TempFileGuard::reserve(&tmp).unwrap();
            fs::write(&tmp, [byte]).unwrap();
            if commit(&tmp, &dest, false).is_ok() {
                guard.disarm();
                Some(byte)
            } else {
                None
            }
        };
        let (a, b) = std::thread::scope(|scope| {
            let a = scope.spawn(|| publish(1));
            let b = scope.spawn(|| publish(2));
            (a.join().unwrap(), b.join().unwrap())
        });
        assert_ne!(a.is_some(), b.is_some());
        assert_eq!(fs::read(&dest).unwrap(), [a.or(b).unwrap()]);
    }
}
