//! Shared sibling-file staging for image saves and media exports.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tracing::warn;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn temporary_path(destination: &Path) -> Result<PathBuf, String> {
    let name = destination
        .file_name()
        .ok_or_else(|| "Destination path does not contain a filename.".to_string())?;
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let mut temp = OsString::from(".");
    temp.push(name);
    temp.push(format!(".mm-tmp-{}-{id}", std::process::id()));
    Ok(destination.with_file_name(temp))
}

pub(crate) struct TempFileGuard(Option<PathBuf>);

impl TempFileGuard {
    pub(crate) fn reserve(path: &Path) -> Result<Self, String> {
        Self::reserve_open(path).map(|(guard, _)| guard)
    }

    pub(crate) fn reserve_open(path: &Path) -> Result<(Self, fs::File), String> {
        let file = fs::File::create_new(path)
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
    fs::OpenOptions::new()
        .write(true)
        .open(temp)
        .and_then(|file| file.sync_all())
        .map_err(|error| format!("Could not sync temporary output: {error}"))?;

    if overwrite {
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
    })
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
