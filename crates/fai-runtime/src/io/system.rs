//! Operating-system operations that do not fit the default runtime bundle.

use super::*;
use std::io::IsTerminal;
use std::sync::atomic::{AtomicI32, Ordering};

static EXIT_CODE: AtomicI32 = AtomicI32::new(0);

pub(crate) fn take_exit_code() -> i32 {
    EXIT_CODE.swap(0, Ordering::Relaxed)
}

pub(super) fn finish<T>(answer: Result<T>, encode: impl FnOnce(T) -> Value) -> Value {
    match answer {
        Ok(value) => crate::ok_result(encode(value)),
        Err(error) => crate::err_result(&error.message),
    }
}

pub(super) fn location(value: Value) -> Result<PathBuf> {
    let path = decode_path(value);
    crate::fai_drop(value);
    path
}

/// The current program's native executable path.
#[unsafe(no_mangle)]
pub extern "C" fn fai_system_executable(unit: Value) -> Value {
    crate::fai_drop(unit);
    finish(std::env::current_exe().map_err(Into::into), |path| {
        crate::make_bytes(&crate::path::encode(path.as_os_str()))
    })
}

/// The target triple of this runtime.
#[unsafe(no_mangle)]
pub extern "C" fn fai_system_host(unit: Value) -> Value {
    crate::fai_drop(unit);
    crate::make_string(target_lexicon::HOST.to_string().as_bytes())
}

/// Current process identifier.
#[unsafe(no_mangle)]
pub extern "C" fn fai_system_pid(unit: Value) -> Value {
    crate::fai_drop(unit);
    crate::imm_int(i64::from(std::process::id()))
}

/// Process-relative elapsed nanoseconds, unaffected by wall-clock adjustments.
#[unsafe(no_mangle)]
pub extern "C" fn fai_system_nanos(unit: Value) -> Value {
    use std::sync::OnceLock;
    use std::time::Instant;
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    crate::fai_drop(unit);
    let nanos = ORIGIN.get_or_init(Instant::now).elapsed().as_nanos();
    crate::fai_box_int(i64::try_from(nanos).unwrap_or(i64::MAX))
}

/// Whether the caller's standard output is attached to a terminal.
#[unsafe(no_mangle)]
pub extern "C" fn fai_system_terminal(unit: Value) -> Value {
    crate::fai_drop(unit);
    crate::from_bool(std::io::stdout().is_terminal())
}

/// Set the process result for normal completion, preserving cleanup and leak checks.
#[unsafe(no_mangle)]
pub extern "C" fn fai_system_exit_code(status: Value) -> Value {
    let value = crate::unbox_int(status);
    crate::fai_drop(status);
    if let Ok(code) = u8::try_from(value) {
        EXIT_CODE.store(i32::from(code), Ordering::Relaxed);
        crate::ok_result(crate::FAI_UNIT)
    } else {
        crate::err_result("exit code must be in 0..255")
    }
}

fn try_lock(path: &Path, shared: bool) -> Result<Option<File>> {
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
    match if shared { file.try_lock_shared() } else { file.try_lock() } {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

/// Attempt a shared or exclusive file lock without truncating or blocking on contention.
#[unsafe(no_mangle)]
pub extern "C" fn fai_system_try_lock(path: Value, shared: Value) -> Value {
    let read = crate::unbox_int(shared) != 0;
    crate::fai_drop(shared);
    let answer =
        location(path).and_then(|path| run_io(move |_| Ok((try_lock(&path, read)?, path))));
    finish(answer, |(file, path)| {
        some(file.map(|file| file_handle_value(path, FileState::Lock(Some(file)))))
    })
}

/// Expire a lock and every alias, including on an unlock error.
#[unsafe(no_mangle)]
pub extern "C" fn fai_system_unlock(value: Value) -> Value {
    let handle = file_arc(value);
    crate::fai_drop(value);
    let result = close_state(&mut handle.state.lock().expect("lock state"));
    finish(result, |_| crate::FAI_UNIT)
}

fn digest(path: &Path, probe: &CancellationProbe) -> Result<ring::digest::Digest> {
    let mut file = File::open(path)?;
    let mut state = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = vec![0; 65536];
    loop {
        check(probe)?;
        let count = file.read(&mut buffer)?;
        if count == 0 {
            return Ok(state.finish());
        }
        state.update(&buffer[..count]);
    }
}

/// Inspect the permission bits of a regular file, without following links.
#[unsafe(no_mangle)]
pub extern "C" fn fai_system_mode(path: Value) -> Value {
    let result = location(path).and_then(|path| {
        run_io(move |_| {
            let metadata = std::fs::symlink_metadata(path)?;
            if !metadata.is_file() {
                return Err(Error::new(Kind::InvalidArgument, "expected a regular file"));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                Ok(i64::from(metadata.permissions().mode() & 0o777))
            }
            #[cfg(windows)]
            {
                Ok(if metadata.permissions().readonly() { 0o444 } else { 0o666 })
            }
        })
    });
    finish(result, crate::imm_int)
}

/// Stream a file through the same SHA-256 provider used by the Bytes operation.
#[unsafe(no_mangle)]
pub extern "C" fn fai_system_sha256_file(path: Value) -> Value {
    let result = location(path).and_then(|path| run_io(move |probe| digest(&path, &probe)));
    finish(result, |hash| crate::make_bytes(hash.as_ref()))
}

/// Set portable owner/group/other permissions on a regular file.
#[unsafe(no_mangle)]
pub extern "C" fn fai_system_permissions(path: Value, mode: Value) -> Value {
    let bits = crate::unbox_int(mode);
    crate::fai_drop(mode);
    let result = location(path).and_then(|path| {
        run_io(move |_| {
            if !(0..=0o777).contains(&bits) {
                return Err(Error::new(Kind::InvalidArgument, "invalid file permissions"));
            }
            let mut options = OpenOptions::new();
            options.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                use windows_sys::Win32::Storage::FileSystem::{
                    FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_WRITE_ATTRIBUTES,
                };
                options
                    .access_mode(FILE_WRITE_ATTRIBUTES | FILE_READ_ATTRIBUTES)
                    .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
            }
            let file = options.open(path)?;
            let metadata = file.metadata()?;
            if !metadata.is_file() {
                return Err(Error::new(Kind::InvalidArgument, "expected a regular file"));
            }
            let mut permissions = metadata.permissions();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                permissions.set_mode(bits as u32);
            }
            #[cfg(windows)]
            permissions.set_readonly(bits & 0o222 == 0);
            Ok(file.set_permissions(permissions)?)
        })
    });
    finish(result, |_| crate::FAI_UNIT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_locks_block_exclusive_access_until_every_reader_releases() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("lock");
        std::fs::write(&path, b"kept").unwrap();
        let first = try_lock(&path, true).unwrap().unwrap();
        let second = try_lock(&path, true).unwrap().unwrap();
        assert!(try_lock(&path, false).unwrap().is_none());
        drop(first);
        assert!(try_lock(&path, false).unwrap().is_none());
        drop(second);
        let exclusive = try_lock(&path, false).unwrap().unwrap();
        assert!(try_lock(&path, true).unwrap().is_none());
        drop(exclusive);
        assert_eq!(std::fs::read(path).unwrap(), b"kept");
    }

    #[test]
    fn missing_directory_is_an_error_not_contention() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("absent/lock");
        assert!(try_lock(&path, false).is_err());
    }

    #[test]
    fn digest_includes_the_last_short_read() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("large");
        let contents = vec![42; 65537];
        std::fs::write(&path, &contents).unwrap();
        let expected = ring::digest::digest(&ring::digest::SHA256, &contents);
        assert_eq!(digest(&path, &cancellation_probe()).unwrap().as_ref(), expected.as_ref());
    }
}
