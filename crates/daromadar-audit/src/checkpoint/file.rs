//! The checkpoint file: one JSON line per checkpoint in `<data>/checkpoints/audit/<workspace_id>.jsonl` (spec 08
//! §7.4 step 3), the [`CheckpointFileStore`] port the crate reaches it through, and [`MemCheckpointStore`].

use std::collections::BTreeMap;
use std::io;
use std::sync::{Mutex, MutexGuard, PoisonError};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use daromadar_types::WorkspaceId;
use daromadar_types::canon::CanonError;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{Checkpoint, CheckpointSig, HexDigest, HexKeyId};

/// The `format` value of a checkpoint line.
pub const LINE_FORMAT: u32 = 1;

/// The checkpoint files of one checkpoint directory (spec 08 §7.4). This crate does no file I/O itself (spec 00
/// row 18): the daemon and the CLI hand it `FsCheckpointStore` over `audit.checkpoint_dir` (by default
/// `<data>/checkpoints/audit`, spec 08 §19), tests a [`MemCheckpointStore`].
///
/// Error contract: [`read_all`](Self::read_all) fails with [`io::ErrorKind::NotFound`] exactly when the checkpoint
/// directory itself does not exist; a directory without a file for `ws` reads as no lines. The verifier tells the
/// two apart (spec 08 §8.3: a missing directory while a checkpoint exists is exit 12).
///
/// By milestone: the key-file methods of spec 08 §7.4 (`read_keys`, `append_key`, `replace_keys`) arrive with
/// signing at `m4-telemetry`, and `supersede` and `read_superseded` with the restore acceptance of §8.6. Adding them
/// is a spec 11 W5 change: this trait, `FsCheckpointStore` and [`MemCheckpointStore`] in one branch.
pub trait CheckpointFileStore: Send + Sync {
    /// Appends `line` (one JSON object, no newline) to the file of `ws`: opened `O_APPEND`, mode 0600, the file
    /// fsynced, the directory fsynced when the file was created.
    fn append(&self, ws: WorkspaceId, line: &str) -> io::Result<()>;
    /// Every line of the file of `ws`, in file order.
    fn read_all(&self, ws: WorkspaceId) -> io::Result<Vec<String>>;
}

/// The JSON object of one line, in the field order of spec 08 §7.4 step 3.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LineJson {
    format: u32,
    chain_id: Uuid,
    workspace_id: WorkspaceId,
    checkpoint_no: u64,
    seq: u64,
    entry_hash: HexDigest,
    entry_recorded_at_ms: i64,
    created_at_ms: i64,
    prev_digest: Option<HexDigest>,
    digest: HexDigest,
    public_key: Option<HexDigest>,
    key_id: Option<HexKeyId>,
    signed_at_ms: Option<i64>,
    sig: Option<String>,
}

/// Why a checkpoint line was not read. The message never quotes the line.
#[derive(Copy, Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum LineError {
    /// Not a JSON object with exactly the fields of a format-1 line.
    #[error("not a checkpoint line")]
    Malformed,
    /// A `format` this version does not know.
    #[error("unknown checkpoint line format {0}")]
    Format(u32),
    /// Some but not all of the four signature fields are set, or `sig` is not 64 bytes of base64.
    #[error("the signature fields of the checkpoint line are incomplete or invalid")]
    Signature,
}

/// One checkpoint as a line of the checkpoint file, with the `digest` the line states.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointLine {
    pub checkpoint: Checkpoint,
    /// The digest written in the line; the verifier recomputes it (spec 08 §8.2 step 6).
    pub digest: [u8; 32],
}

impl CheckpointLine {
    /// The line of `cp`, with its digest computed (spec 08 §7.1).
    pub fn new(cp: &Checkpoint) -> Result<CheckpointLine, CanonError> {
        Ok(CheckpointLine {
            digest: cp.digest()?,
            checkpoint: cp.clone(),
        })
    }

    /// The line text (spec 08 §7.4 step 3): one JSON object, no newline; absent values are `null`, the signature in
    /// standard base64.
    pub fn encode(&self) -> Result<String, serde_json::Error> {
        let cp = &self.checkpoint;
        let sig = cp.signature.as_ref();
        let json = LineJson {
            format: LINE_FORMAT,
            chain_id: cp.chain_id,
            workspace_id: cp.workspace_id,
            checkpoint_no: cp.checkpoint_no,
            seq: cp.seq,
            entry_hash: HexDigest(cp.entry_hash),
            entry_recorded_at_ms: cp.entry_recorded_at_ms,
            created_at_ms: cp.created_at_ms,
            prev_digest: cp.prev_digest.map(HexDigest),
            digest: HexDigest(self.digest),
            public_key: sig.map(|s| HexDigest(s.public_key)),
            key_id: sig.map(|s| HexKeyId(s.key_id)),
            signed_at_ms: sig.map(|s| s.signed_at_ms),
            sig: sig.map(|s| STANDARD.encode(s.sig)),
        };
        serde_json::to_string(&json)
    }

    /// Reads one line. The digest is taken as written, not checked.
    pub fn parse(text: &str) -> Result<CheckpointLine, LineError> {
        let json: LineJson = serde_json::from_str(text).map_err(|_| LineError::Malformed)?;
        if json.format != LINE_FORMAT {
            return Err(LineError::Format(json.format));
        }
        let signature = match (json.public_key, json.key_id, json.signed_at_ms, json.sig) {
            (None, None, None, None) => None,
            (Some(public_key), Some(key_id), Some(signed_at_ms), Some(sig)) => {
                let sig: [u8; 64] = STANDARD
                    .decode(sig)
                    .ok()
                    .and_then(|b| b.try_into().ok())
                    .ok_or(LineError::Signature)?;
                Some(CheckpointSig {
                    public_key: public_key.0,
                    key_id: key_id.0,
                    signed_at_ms,
                    sig,
                })
            }
            _ => return Err(LineError::Signature),
        };
        Ok(CheckpointLine {
            checkpoint: Checkpoint {
                chain_id: json.chain_id,
                workspace_id: json.workspace_id,
                checkpoint_no: json.checkpoint_no,
                seq: json.seq,
                entry_hash: json.entry_hash.0,
                entry_recorded_at_ms: json.entry_recorded_at_ms,
                created_at_ms: json.created_at_ms,
                prev_digest: json.prev_digest.map(|d| d.0),
                signature,
            },
            digest: json.digest.0,
        })
    }
}

/// An in-memory [`CheckpointFileStore`] for tests (spec 08 §7.4). It starts with its directory present. Under
/// `cfg(test)` and feature `test-util` (spec 00 §3.4) it can also start without the directory, lose it, have its
/// lines replaced (spec 14 ADV-04b) and fail appends on request.
#[derive(Debug)]
pub struct MemCheckpointStore {
    state: Mutex<MemFiles>,
}

#[derive(Debug)]
struct MemFiles {
    dir_present: bool,
    files: BTreeMap<WorkspaceId, Vec<String>>,
    fail_appends: u32,
}

impl Default for MemCheckpointStore {
    fn default() -> Self {
        MemCheckpointStore::new()
    }
}

impl MemCheckpointStore {
    /// An empty store whose directory exists.
    pub fn new() -> MemCheckpointStore {
        MemCheckpointStore {
            state: Mutex::new(MemFiles {
                dir_present: true,
                files: BTreeMap::new(),
                fail_appends: 0,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, MemFiles> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The lines of `ws`'s file.
    pub fn lines(&self, ws: WorkspaceId) -> Vec<String> {
        self.lock().files.get(&ws).cloned().unwrap_or_default()
    }
}

/// The test hooks: compiled only under `cfg(test)` and feature `test-util`, like `MemAuditLog`'s (spec 08 §10).
#[cfg(any(test, feature = "test-util"))]
impl MemCheckpointStore {
    /// A store whose checkpoint directory does not exist: reads fail with `NotFound`, and so do appends.
    pub fn without_directory() -> MemCheckpointStore {
        let store = MemCheckpointStore::new();
        store.lock().dir_present = false;
        store
    }

    /// Replaces the lines of `ws`'s file, as a writer of `<data>/checkpoints/` would (spec 14 ADV-04b).
    pub fn set_lines(&self, ws: WorkspaceId, lines: Vec<String>) {
        self.lock().files.insert(ws, lines);
    }

    /// Removes or restores the whole directory with its files.
    pub fn set_directory_present(&self, present: bool) {
        let mut s = self.lock();
        s.dir_present = present;
        if !present {
            s.files.clear();
        }
    }

    /// The next `n` appends fail with an I/O error and write nothing.
    pub fn fail_next_appends(&self, n: u32) {
        self.lock().fail_appends = n;
    }
}

fn no_directory() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "checkpoint directory not found")
}

impl CheckpointFileStore for MemCheckpointStore {
    fn append(&self, ws: WorkspaceId, line: &str) -> io::Result<()> {
        let mut s = self.lock();
        if s.fail_appends > 0 {
            s.fail_appends -= 1;
            return Err(io::Error::other("injected append failure"));
        }
        if !s.dir_present {
            return Err(no_directory());
        }
        if line.contains('\n') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a checkpoint line holds no newline",
            ));
        }
        s.files.entry(ws).or_default().push(line.to_owned());
        Ok(())
    }

    fn read_all(&self, ws: WorkspaceId) -> io::Result<Vec<String>> {
        let s = self.lock();
        if !s.dir_present {
            return Err(no_directory());
        }
        Ok(s.files.get(&ws).cloned().unwrap_or_default())
    }
}
