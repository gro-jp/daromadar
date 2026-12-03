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
    /// fsync, mode 0600; a file whose decoded counter is higher is never replaced. Several processes may write
    /// one vault's file: each write holds an exclusive lock on `<dir>/tijori-<vault_id>.lock` from the counter
    /// check to the rename, so the check and the replacement are one step. The directory must be outside the
    /// database's write and restore authority.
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
            // Held until it drops at the end of this call: another writer of this vault (in any process) waits
            // here, so it can neither replace a higher file between our check and our rename nor use our temp
            // file.
            let lock = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(self.dir.join(format!("tijori-{vault}.lock")))
                .map_err(|e| io(&e))?;
            lock.lock().map_err(|e| io(&e))?;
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

    /// A fresh directory for one fs test under the workspace's build output (no temp-dir lookup through the
    /// environment).
    #[cfg(feature = "fs")]
    fn test_dir(name: &str) -> std::path::PathBuf {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tijori-core-tests")
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        base
    }

    /// The file form of a checkpoint with `counter` (unsigned: the store only decodes the counter).
    #[cfg(feature = "fs")]
    fn ckpt(vault: crate::ids::VaultId, counter: u64) -> Vec<u8> {
        let v = crate::records::VaultRecord {
            vault_id: vault,
            format_version: 1,
            counter,
            heads_digest: [0; 32],
            slots_digest: [0; 32],
            checkpoint_pubkey: [0; 32],
            checkpoint_prev_pubkey: [0; 32],
            checkpoint_key_since: 1,
            host_root_nonce: [0; 24],
            host_root_ct: Vec::new(),
            created_at_ms: 0,
            updated_at_ms: 0,
            mac: [0; 32],
        };
        crate::records::checkpoint_file(&crate::records::checkpoint_body(&v, 0), &[0; 64])
    }

    #[cfg(feature = "fs")]
    fn mode(p: &std::path::Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[cfg(feature = "fs")]
    const VID: crate::ids::VaultId = crate::ids::VaultId(uuid::Uuid::from_bytes([7; 16]));

    /// spec 04 §9.5 on files: a missing directory is created 0700 and a missing file reads as `None`; a write over
    /// a lower file replaces it with a 0600 file, leaves no temp file and a 0600 lock file. One synced write (each
    /// fsync is a full flush on macOS).
    #[cfg(feature = "fs")]
    #[test]
    fn file_checkpoint_store_writes_private_files() {
        use crate::store::CheckpointStore;

        let base = test_dir("ckpt-files");
        let dir = base.join("checkpoints");
        let files = FileCheckpointStore::new(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(files.read(VID).unwrap(), None);
        // The lower file is placed directly, without the store's fsyncs.
        let path = dir.join(format!("tijori-{VID}.ckpt"));
        std::fs::write(&path, ckpt(VID, 1)).unwrap();
        files.write(VID, &ckpt(VID, 2)).unwrap();
        assert_eq!(files.read(VID).unwrap(), Some(ckpt(VID, 2)));
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&dir.join(format!("tijori-{VID}.lock"))), 0o600);
        assert!(!dir.join(format!(".tijori-{VID}.ckpt.tmp")).exists());
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// `checkpoint_never_lowered` (spec 04 Tests, §9.5): a lower checkpoint never replaces a higher file. No synced
    /// write.
    #[cfg(feature = "fs")]
    #[test]
    fn file_checkpoint_store_never_lowered() {
        use crate::store::CheckpointStore;

        let base = test_dir("ckpt-lower");
        let files = FileCheckpointStore::new(&base).unwrap();
        std::fs::write(base.join(format!("tijori-{VID}.ckpt")), ckpt(VID, 2)).unwrap();
        files.write(VID, &ckpt(VID, 1)).unwrap();
        assert_eq!(files.read(VID).unwrap(), Some(ckpt(VID, 2)));
        assert!(!base.join(format!(".tijori-{VID}.ckpt.tmp")).exists());
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// I/O failures are `Backend` errors that carry only the error kind; none of these paths syncs a file.
    #[cfg(feature = "fs")]
    #[test]
    fn file_checkpoint_store_reports_io_errors() {
        use crate::error::StoreError;
        use crate::store::CheckpointStore;

        let backend = |r: Result<(), StoreError>| matches!(r, Err(StoreError::Backend(m)) if m.starts_with("checkpoint file: "));
        let base = test_dir("ckpt-errors");
        std::fs::create_dir_all(&base).unwrap();
        // A directory that cannot be created (its parent is a file).
        let plain = base.join("plain-file");
        std::fs::write(&plain, b"x").unwrap();
        assert!(backend(
            FileCheckpointStore::new(plain.join("sub")).map(|_| ())
        ));
        // A "directory" that is a file: reads and writes fail.
        let on_file = FileCheckpointStore::new(&plain).unwrap();
        assert!(backend(on_file.read(VID).map(|_| ())));
        assert!(backend(on_file.write(VID, &ckpt(VID, 1))));
        // The checkpoint path is a directory: the read inside the write fails.
        let ok = base.join("ok");
        let store = FileCheckpointStore::new(&ok).unwrap();
        std::fs::create_dir(ok.join(format!("tijori-{VID}.ckpt"))).unwrap();
        assert!(backend(store.read(VID).map(|_| ())));
        assert!(backend(store.write(VID, &ckpt(VID, 1))));
        // The temp path is a directory: the temp file cannot be opened.
        let other = crate::ids::VaultId(uuid::Uuid::from_bytes([8; 16]));
        std::fs::create_dir(ok.join(format!(".tijori-{other}.ckpt.tmp"))).unwrap();
        assert!(backend(store.write(other, &ckpt(other, 1))));
        assert_eq!(store.read(other).unwrap(), None);
        std::fs::remove_dir_all(&base).unwrap();
    }
}
