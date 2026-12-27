//! OS file locks that end when their guard is dropped.
use std::fs::{File, TryLockError};

/// A held lock. Closing the file is not enough to release it: a process forked meanwhile holds a
/// copy of the file until it runs its program, and would keep the lock that long.
pub(super) struct FileLock(File);

impl FileLock {
    pub(super) fn try_new(file: File) -> Result<Self, TryLockError> {
        file.try_lock()?;
        Ok(Self(file))
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_copy_of_the_file_does_not_keep_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let open = || File::options().create(true).truncate(false).write(true).open(dir.path().join("lock")).unwrap();
        let file = open();
        // Shares the lock like the copy that a forked process holds.
        let _copy = file.try_clone().unwrap();
        let lock = FileLock::try_new(file).unwrap();
        assert!(matches!(FileLock::try_new(open()), Err(TryLockError::WouldBlock)));
        drop(lock);
        FileLock::try_new(open()).unwrap();
    }
}
