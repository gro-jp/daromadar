//! Production implementations of the injected traits (spec 04 §3): the only module of `tijori-core` that reads
//! the OS clock or random source (spec 00 §5), and, under feature `fs`, the file checkpoint store. Excluded from
//! the fast coverage gate and measured in the merged report (spec 11 §6.1).

use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::TijoriError;
use crate::inject::{Clock, EntropySource, IdGen};

/// The OS wall clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    // SYSTEM: the production clock is the one place that reads the OS wall clock.
    #[allow(clippy::disallowed_methods)]
    fn now_ms(&self) -> i64 {
        match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
            Err(e) => i64::try_from(e.duration().as_millis()).map_or(i64::MIN, |ms| -ms),
        }
    }
}

/// The OS CSPRNG (`getrandom`).
#[derive(Debug, Clone, Copy, Default)]
pub struct OsEntropy;

impl EntropySource for OsEntropy {
    // SYSTEM: key material comes from the OS CSPRNG (spec 00 §11.2).
    #[allow(clippy::disallowed_methods)]
    fn fill(&self, buf: &mut [u8]) -> Result<(), TijoriError> {
        getrandom::fill(buf).map_err(|_| TijoriError::Entropy)
    }
}

/// UUIDv7 from the OS clock and random source.
#[derive(Debug, Clone, Copy, Default)]
pub struct UuidV7Gen;

impl IdGen for UuidV7Gen {
    // SYSTEM: production ids read the OS clock and CSPRNG through uuid's v7 constructor.
    #[allow(clippy::disallowed_methods)]
    fn new_id(&self) -> uuid::Uuid {
        uuid::Uuid::now_v7()
    }
}

#[cfg(feature = "fs")]
pub use file::FileCheckpointStore;

#[cfg(feature = "fs")]
mod file {
    use std::fs::{self, File, OpenOptions};
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::PathBuf;

    use crate::error::StoreError;
    use crate::ids::VaultId;
    use crate::records::checkpoint_counter;
    use crate::store::CheckpointStore;

    /// Checkpoint files `<dir>/tijori-<vault_id>.ckpt`, written through a temp file, fsync, rename and directory
    /// fsync, mode 0600; a file whose decoded counter is higher is never replaced. The directory must be outside
    /// the database's write and restore authority.
    #[derive(Debug, Clone)]
    pub struct FileCheckpointStore {
        dir: PathBuf,
    }

    fn io(e: &std::io::Error) -> StoreError {
        StoreError::Backend(format!("checkpoint file: {:?}", e.kind()))
    }

    impl FileCheckpointStore {
        /// A store in `dir` (created with mode 0700 when missing).
        ///
        /// # Errors
        ///
        /// `Backend` with the I/O error kind.
        pub fn new(dir: impl Into<PathBuf>) -> Result<Self, StoreError> {
            let dir = dir.into();
            if !dir.exists() {
                fs::create_dir_all(&dir).map_err(|e| io(&e))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
                        .map_err(|e| io(&e))?;
                }
            }
            Ok(FileCheckpointStore { dir })
        }

        fn path(&self, vault: VaultId) -> PathBuf {
            self.dir.join(format!("tijori-{vault}.ckpt"))
        }
    }

    impl CheckpointStore for FileCheckpointStore {
        fn read(&self, vault: VaultId) -> Result<Option<Vec<u8>>, StoreError> {
            match fs::read(self.path(vault)) {
                Ok(b) => Ok(Some(b)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(io(&e)),
            }
        }

        fn write(&self, vault: VaultId, bytes: &[u8]) -> Result<(), StoreError> {
            let path = self.path(vault);
            if let (Some(old), Some(new)) = (
                self.read(vault)?.as_deref().and_then(checkpoint_counter),
                checkpoint_counter(bytes),
            ) && old > new
            {
                return Ok(());
            }
            let tmp = self.dir.join(format!(".tijori-{vault}.ckpt.tmp"));
            let mut f = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)
                .map_err(|e| io(&e))?;
            f.write_all(bytes).map_err(|e| io(&e))?;
            f.sync_all().map_err(|e| io(&e))?;
            drop(f);
            fs::rename(&tmp, &path).map_err(|e| io(&e))?;
            File::open(&self.dir)
                .and_then(|d| d.sync_all())
                .map_err(|e| io(&e))?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_sources_produce_plausible_values() {
        assert!(SystemClock.now_ms() > 1_577_836_800_000);
        let a = UuidV7Gen.new_id();
        assert_eq!(a.get_version_num(), 7);
        let mut x = [0u8; 32];
        let mut y = [0u8; 32];
        OsEntropy.fill(&mut x).unwrap();
        OsEntropy.fill(&mut y).unwrap();
        assert_ne!(x, y);
    }
}
